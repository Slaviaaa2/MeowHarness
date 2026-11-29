//! Local CLI detection for the `/login` modal.
//!
//! Only scans `PATH` and the known install directories for executable files. It never
//! spawns a process, so it is cheap enough to run when the modal opens.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Which provider CLIs are installed on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CliAvailability {
    pub claude: bool,
    pub codex: bool,
    pub opencode: bool,
}

/// Detects installed CLIs using the current process environment.
pub fn detect() -> CliAvailability {
    let path = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    detect_with(path.as_deref(), home.as_deref())
}

/// Detects installed CLIs from an explicit `PATH` and home directory.
///
/// - `claude`: `claude` on `PATH`, or `~/.claude/local/claude`.
/// - `codex`: `codex` on `PATH`.
/// - `opencode`: `opencode` on `PATH`, or `~/.opencode/bin/opencode` (the same places the
///   OpenCode adapter looks).
pub fn detect_with(path: Option<&OsStr>, home: Option<&Path>) -> CliAvailability {
    let in_home = |relative: &str| home.is_some_and(|home| is_executable(&home.join(relative)));
    CliAvailability {
        claude: in_home(".claude/local/claude") || find_on_path("claude", path).is_some(),
        codex: find_on_path("codex", path).is_some(),
        opencode: find_on_path("opencode", path).is_some() || in_home(".opencode/bin/opencode"),
    }
}

fn find_on_path(name: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    let path = path?;
    std::env::split_paths(path)
        .map(|dir| dir.join(executable_name(name)))
        .find(|candidate| is_executable(candidate))
}

fn executable_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    }
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    /// Creates an executable file (or a plain file when `executable` is false).
    fn write_file(path: &Path, executable: bool) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = executable;
    }

    fn path_env(dirs: &[PathBuf]) -> OsString {
        std::env::join_paths(dirs).unwrap()
    }

    #[test]
    fn nothing_installed_reports_all_missing() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty-bin");
        std::fs::create_dir_all(&empty).unwrap();
        let path = path_env(&[empty]);
        assert_eq!(
            detect_with(Some(path.as_os_str()), Some(dir.path())),
            CliAvailability::default()
        );
        assert_eq!(detect_with(None, None), CliAvailability::default());
    }

    #[test]
    fn finds_each_cli_on_path() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        write_file(&bin.join("claude"), true);
        write_file(&bin.join("codex"), true);
        write_file(&bin.join("opencode"), true);
        let path = path_env(&[bin]);
        assert_eq!(
            detect_with(Some(path.as_os_str()), Some(dir.path())),
            CliAvailability {
                claude: true,
                codex: true,
                opencode: true,
            }
        );
    }

    #[test]
    fn finds_claude_and_opencode_in_home_install_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        write_file(&home.join(".claude/local/claude"), true);
        write_file(&home.join(".opencode/bin/opencode"), true);
        let empty = dir.path().join("empty-bin");
        std::fs::create_dir_all(&empty).unwrap();
        let path = path_env(&[empty]);
        assert_eq!(
            detect_with(Some(path.as_os_str()), Some(home.as_path())),
            CliAvailability {
                claude: true,
                codex: false,
                opencode: true,
            }
        );
    }

    #[test]
    fn codex_is_only_detected_on_path() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        write_file(&home.join(".local/bin/codex"), true);
        assert!(!detect_with(None, Some(home.as_path())).codex);
    }

    #[cfg(unix)]
    #[test]
    fn non_executable_files_are_not_counted() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        write_file(&bin.join("claude"), false);
        write_file(&bin.join("codex"), false);
        write_file(&dir.path().join("home/.opencode/bin/opencode"), false);
        let path = path_env(&[bin]);
        assert_eq!(
            detect_with(
                Some(path.as_os_str()),
                Some(dir.path().join("home").as_path())
            ),
            CliAvailability::default()
        );
    }

    #[test]
    fn directories_named_like_clis_are_not_counted() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(bin.join("codex")).unwrap();
        let path = path_env(&[bin]);
        assert!(!detect_with(Some(path.as_os_str()), None).codex);
    }
}

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};
pub fn detect_runtime(bin: &str) -> Option<PathBuf> {
    detect_runtime_in(bin, &std::env::var_os("PATH")?)
}
pub fn detect_runtime_in(bin: &str, path_var: &OsStr) -> Option<PathBuf> {
    if bin.is_empty() || bin.contains(['/', '\\']) {
        return None;
    }
    for dir in std::env::split_paths(path_var) {
        #[cfg(windows)]
        let names: Vec<String> = std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .map(|ext| format!("{bin}{ext}"))
            .chain(std::iter::once(bin.to_owned()))
            .collect();
        #[cfg(not(windows))]
        let names = [bin.to_owned()];
        for name in names {
            let candidate = dir.join(name);
            if let Ok(meta) = candidate.metadata() {
                if !meta.is_file() {
                    continue;
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if meta.permissions().mode() & 0o111 == 0 {
                        continue;
                    }
                }
                return Some(candidate);
            }
        }
    }
    None
}
pub fn mcp_config_paths(
    global_meh_dir: &Path,
    project_root: Option<&Path>,
) -> (PathBuf, Option<PathBuf>) {
    (
        global_meh_dir.join("mcp.json"),
        project_root.map(|root| root.join(".meh/mcp.json")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn detects_only_executable_files_on_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("uvx");
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let plain = dir.path().join("npx");
        std::fs::write(&plain, "not executable").unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::create_dir(dir.path().join("blender")).unwrap();
        let path_var = std::env::join_paths([dir.path()]).unwrap();
        assert_eq!(detect_runtime_in("uvx", &path_var), Some(exe));
        assert_eq!(detect_runtime_in("npx", &path_var), None);
        assert_eq!(detect_runtime_in("blender", &path_var), None);
        assert_eq!(detect_runtime_in("../uvx", &path_var), None);
        assert_eq!(detect_runtime_in("", &path_var), None);
    }

    #[test]
    fn mcp_config_paths_resolve_global_and_project() {
        let (global, project) =
            mcp_config_paths(Path::new("/g/.meh"), Some(Path::new("/work/proj")));
        assert_eq!(global, Path::new("/g/.meh/mcp.json"));
        assert_eq!(project.unwrap(), Path::new("/work/proj/.meh/mcp.json"));
        assert!(mcp_config_paths(Path::new("/g"), None).1.is_none());
    }
}

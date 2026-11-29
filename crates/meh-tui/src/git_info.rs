//! Lightweight git status readers for the footer and `/status`.
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Current branch (or short commit for a detached HEAD) and number of dirty paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitInfo {
    pub branch: Option<String>,
    pub dirty_count: usize,
}

/// Count entries in `git status --porcelain` output.
pub fn parse_porcelain_count(output: &str) -> usize {
    output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
}

/// Run `git <args>` in `cwd` with a 2s timeout. stdout is drained on a helper thread so
/// large outputs can never fill the pipe and stall the child.
fn run_git(cwd: &Path, args: &[&str]) -> Option<String> {
    let mut child = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < Duration::from_secs(2) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let output = reader.join().ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&output).trim().to_string())
}

/// Read branch + dirty count by spawning `git` (bounded by short timeouts).
pub fn read_git_info(cwd: &Path) -> Option<GitInfo> {
    let mut branch = run_git(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    if branch == "HEAD" {
        branch = run_git(cwd, &["rev-parse", "--short", "HEAD"])?;
    }
    let dirty_count = run_git(cwd, &["status", "--porcelain"])
        .map(|out| parse_porcelain_count(&out))
        .unwrap_or(0);
    Some(GitInfo {
        branch: Some(branch),
        dirty_count,
    })
}

/// Branch name from `HEAD` contents: `ref: refs/heads/x` → `x`; a detached sha → 7 chars.
pub fn parse_head(contents: &str) -> Option<String> {
    let head = contents.trim();
    if let Some(reference) = head.strip_prefix("ref: ") {
        let name = reference.strip_prefix("refs/heads/").unwrap_or(reference);
        return (!name.is_empty()).then(|| name.to_string());
    }
    (head.len() >= 7 && head.chars().all(|c| c.is_ascii_hexdigit())).then(|| head[..7].to_string())
}

/// Read the branch without spawning a process by locating `.git` (a directory, or a
/// `gitdir:` file for worktrees/submodules) in `cwd` or any ancestor.
pub fn read_branch_fast(cwd: &Path) -> Option<String> {
    let mut dir = cwd;
    loop {
        let dot_git = dir.join(".git");
        let git_dir: Option<PathBuf> = if dot_git.is_dir() {
            Some(dot_git)
        } else if dot_git.is_file() {
            let pointer = std::fs::read_to_string(&dot_git).ok()?;
            let target = Path::new(pointer.trim().strip_prefix("gitdir:")?.trim());
            Some(if target.is_absolute() {
                target.to_path_buf()
            } else {
                dir.join(target)
            })
        } else {
            None
        };
        if let Some(git_dir) = git_dir {
            return parse_head(&std::fs::read_to_string(git_dir.join("HEAD")).ok()?);
        }
        dir = dir.parent()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_and_head_parsing() {
        assert_eq!(parse_porcelain_count(""), 0);
        assert_eq!(parse_porcelain_count(" M a.rs\n?? b.rs\n\n"), 2);
        assert_eq!(
            parse_head("ref: refs/heads/main\n").as_deref(),
            Some("main")
        );
        assert_eq!(
            parse_head("ref: refs/heads/feat/x").as_deref(),
            Some("feat/x")
        );
        assert_eq!(
            parse_head("8e9b79d0123456789abcdef\n").as_deref(),
            Some("8e9b79d")
        );
        assert_eq!(parse_head("garbage"), None);
    }

    #[test]
    fn fast_branch_reads_dirs_and_gitdir_files() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("crates/x")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/dev\n").unwrap();
        assert_eq!(
            read_branch_fast(&repo.join("crates/x")).as_deref(),
            Some("dev")
        );

        let worktree = dir.path().join("wt");
        let real = dir.path().join("gitdirs/wt");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("HEAD"), "ref: refs/heads/topic\n").unwrap();
        std::fs::write(worktree.join(".git"), "gitdir: ../gitdirs/wt\n").unwrap();
        assert_eq!(read_branch_fast(&worktree).as_deref(), Some("topic"));
    }
}

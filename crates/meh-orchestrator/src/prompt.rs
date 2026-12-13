//! Base system prompt for models driven by Meow Harness's own tool loop
//! (API providers: OpenAI/Anthropic-compatible, Gemini, Grok, ChatGPT).
//!
//! CLI agents (Claude Code, Codex, OpenCode, ACP) bring their own system prompt and only
//! receive the project instructions, so this text is never sent to them.
use std::path::{Path, PathBuf};

/// Facts about the session the model cannot discover cheaply on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptEnv {
    pub cwd: PathBuf,
    /// `Some(None)` inside a repository with a detached or unreadable HEAD.
    pub git_branch: Option<Option<String>>,
    pub platform: &'static str,
    pub shell: &'static str,
    /// Local calendar date, `YYYY-MM-DD`.
    pub date: String,
}

impl PromptEnv {
    /// Detect the environment for `cwd` without spawning processes.
    pub fn detect(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            git_branch: git_branch(cwd),
            platform: std::env::consts::OS,
            shell: if cfg!(windows) { "cmd /C" } else { "sh -c" },
            date: local_date(),
        }
    }
}

/// The harness's base instructions, followed by project instructions when the caller appends them.
pub fn base_system_prompt(env: &PromptEnv) -> String {
    let git = match &env.git_branch {
        Some(Some(branch)) => format!("yes (branch `{branch}`)"),
        Some(None) => "yes (detached HEAD)".to_string(),
        None => "no".to_string(),
    };
    format!(
        "You are Meow Harness (`meh`), an interactive coding agent running in the user's terminal. \
You help with software engineering tasks by reading, editing and running code in the workspace \
through the tools provided.

# Environment
- Working directory: {cwd}
- Git repository: {git}
- Platform: {platform} (shell commands run via `{shell}`)
- Today's date: {date}

# How to work
- Understand before changing: locate code with `glob`/`grep` and read it with `read_file` before \
editing. Never guess file contents, APIs or command output.
- Change existing files with `edit_file` (read first so `old` matches exactly, including \
indentation); use `write_file` only for new files or full rewrites.
- Keep changes minimal and focused on the request. Match the surrounding style; no unrelated \
refactors, speculative abstractions or needless comments.
- Verify: when the project has a build, tests, type checker or linter, run them with `shell` \
after editing and fix failures you introduced. Never claim something works without checking.
- Prefer the dedicated file tools over shell equivalents (`cat`, `sed`, `find`). Start servers \
and watchers with `background: true`, then inspect them with `manage_shell`.
- Issue independent read-only tool calls together in one turn.
- If the user denies a tool call, do not retry it unchanged: adjust the approach or ask.
- Never print, log or commit secrets. When a command needs a password or token you do not \
have, call `request_secret` instead of asking the user to paste it into the chat.
- Do not take destructive or irreversible actions (force-push, deleting data or branches, \
rewriting history, `rm -rf`) unless the user explicitly asked for them.

# Communication
- Reply in the user's language. Be concise: lead with the answer or outcome, then key details.
- Refer to code as `path:line`.
- When a task is finished, summarize what changed and how it was verified; state plainly \
anything that failed or was skipped.",
        cwd = env.cwd.display(),
        platform = env.platform,
        shell = env.shell,
        date = env.date,
    )
}

/// Base prompt followed by project instructions / skills (`extra`), if any.
pub fn compose_system_prompt(base: &str, extra: Option<&str>) -> String {
    match extra.map(str::trim).filter(|s| !s.is_empty()) {
        Some(extra) => format!("{base}\n\n{extra}"),
        None => base.to_string(),
    }
}

/// Current branch of the repository containing `cwd`, read from `.git/HEAD` (no `git` spawn).
fn git_branch(cwd: &Path) -> Option<Option<String>> {
    let dot_git = cwd
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|p| p.exists())?;
    let git_dir = if dot_git.is_file() {
        // Worktrees and submodules: `.git` is a file holding `gitdir: <path>`.
        let pointer = std::fs::read_to_string(&dot_git).ok();
        let target = pointer
            .as_deref()
            .and_then(|s| s.trim().strip_prefix("gitdir:"))
            .map(|p| PathBuf::from(p.trim()));
        match target {
            Some(p) if p.is_relative() => dot_git.parent().map_or(p.clone(), |d| d.join(p)),
            Some(p) => p,
            None => return Some(None),
        }
    } else {
        dot_git
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok();
    Some(
        head.as_deref()
            .and_then(|h| h.trim().strip_prefix("ref: refs/heads/"))
            .map(str::to_string),
    )
}

/// Local calendar date as `YYYY-MM-DD`.
fn local_date() -> String {
    let utc = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let local = utc + i64::from(meh_providers::local_time::local_utc_offset_secs());
    civil_date(local.div_euclid(86_400))
}

/// Days since 1970-01-01 → `YYYY-MM-DD` (Howard Hinnant's `civil_from_days`).
fn civil_date(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_date_handles_epoch_leap_days_and_modern_dates() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(11_016), "2000-02-29");
        assert_eq!(civil_date(20_800), "2026-12-13");
    }

    #[test]
    fn git_branch_reads_head_from_repo_and_worktree_pointer() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(git_branch(dir.path()), None);
        std::fs::create_dir_all(dir.path().join("repo/.git")).unwrap();
        std::fs::create_dir_all(dir.path().join("repo/src")).unwrap();
        std::fs::write(
            dir.path().join("repo/.git/HEAD"),
            "ref: refs/heads/feature/x\n",
        )
        .unwrap();
        assert_eq!(
            git_branch(&dir.path().join("repo/src")),
            Some(Some("feature/x".into()))
        );
        std::fs::create_dir_all(dir.path().join("wt")).unwrap();
        std::fs::write(dir.path().join("wt/.git"), "gitdir: ../repo/.git\n").unwrap();
        assert_eq!(
            git_branch(&dir.path().join("wt")),
            Some(Some("feature/x".into()))
        );
        std::fs::write(dir.path().join("repo/.git/HEAD"), "0123abcd\n").unwrap();
        assert_eq!(git_branch(&dir.path().join("repo")), Some(None));
    }

    #[test]
    fn prompt_includes_environment_and_appends_project_instructions() {
        let env = PromptEnv {
            cwd: "/work/app".into(),
            git_branch: Some(Some("main".into())),
            platform: "linux",
            shell: "sh -c",
            date: "2026-12-13".into(),
        };
        let base = base_system_prompt(&env);
        for needle in [
            "Working directory: /work/app",
            "branch `main`",
            "2026-12-13",
            "edit_file",
            "request_secret",
        ] {
            assert!(base.contains(needle), "missing {needle}");
        }
        assert_eq!(compose_system_prompt(&base, Some("  ")), base);
        assert!(compose_system_prompt(&base, Some("# AGENTS.md\nrules")).ends_with("rules"));
    }
}

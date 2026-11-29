//! Safe workspace file discovery and `@file` prompt attachments.
//!
//! The composer offers `@path` completions (see `completion.rs`); on submit,
//! [`expand_file_mentions`] inlines referenced workspace files as
//! `<attached_file path="...">` blocks. Every attachment is canonicalized and
//! must stay inside the workspace root, secret-looking files are never read,
//! binary files are skipped, and sizes are capped per file and per prompt.
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

/// Whether a (workspace-relative) path looks like it holds secrets and must never be
/// offered for completion or attached to a prompt.
pub fn is_sensitive_path(path: &Path) -> bool {
    if path
        .components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case(".ssh"))
    {
        return true;
    }
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    name == ".env"
        || name.starts_with(".env.")
        || [".pem", ".key", ".p12", ".pfx"]
            .iter()
            .any(|ext| name.ends_with(ext))
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_ecdsa")
        || matches!(
            name.as_str(),
            "credentials.json" | ".netrc" | ".npmrc" | ".pypirc" | ".git-credentials"
        )
}

/// Directory names never descended into for file completion.
pub fn is_skipped_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "target"
            | "node_modules"
            | ".meh"
            | ".dev-routine"
            | "dist"
            | "build"
            | ".venv"
            | "__pycache__"
    )
}

/// A flat, sorted list of non-sensitive workspace-relative file paths (`/`-separated).
#[derive(Debug, Clone, Default)]
pub struct WorkspaceFileIndex {
    pub root: PathBuf,
    pub files: Vec<String>,
}

impl WorkspaceFileIndex {
    /// Walk `root` without following symlinks, skipping [`is_skipped_dir`] directories
    /// and [`is_sensitive_path`] files, stopping after `max_files` entries.
    pub fn scan(root: &Path, max_files: usize) -> Self {
        let mut files = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        'walk: while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if kind.is_dir() {
                    if !is_skipped_dir(&entry.file_name().to_string_lossy()) {
                        stack.push(path);
                    }
                } else if kind.is_file() {
                    let Ok(relative) = path.strip_prefix(root) else {
                        continue;
                    };
                    if is_sensitive_path(relative) {
                        continue;
                    }
                    files.push(relative.to_string_lossy().replace('\\', "/"));
                    if files.len() >= max_files {
                        break 'walk;
                    }
                }
            }
        }
        files.sort();
        Self {
            root: root.into(),
            files,
        }
    }

    /// Case-insensitive fuzzy ranking: path prefix > basename prefix > substring >
    /// subsequence; ties prefer shorter paths, then lexical order.
    pub fn matches(&self, query: &str, limit: usize) -> Vec<String> {
        let query = query.to_lowercase();
        let mut ranked: Vec<_> = self
            .files
            .iter()
            .filter_map(|path| {
                let lower = path.to_lowercase();
                let base = lower.rsplit('/').next().unwrap_or(&lower);
                let rank = if lower.starts_with(&query) {
                    0
                } else if base.starts_with(&query) {
                    1
                } else if lower.contains(&query) {
                    2
                } else if is_subsequence(&lower, &query) {
                    3
                } else {
                    return None;
                };
                Some((rank, path.len(), path))
            })
            .collect();
        ranked.sort();
        ranked
            .into_iter()
            .take(limit)
            .map(|(_, _, path)| path.clone())
            .collect()
    }
}

fn is_subsequence(haystack: &str, needle: &str) -> bool {
    let mut chars = haystack.chars();
    needle.chars().all(|c| chars.any(|h| h == c))
}

/// Detect an `@token` ending at `cursor_byte`. The `@` must start the input or follow
/// whitespace, so e-mail addresses like `a@b.c` never trigger completion.
/// Returns the byte offset of `@` and the query text after it.
pub fn mention_at_cursor(input: &str, cursor_byte: usize) -> Option<(usize, &str)> {
    if cursor_byte > input.len() || !input.is_char_boundary(cursor_byte) {
        return None;
    }
    let left = &input[..cursor_byte];
    let start = left.rfind('@')?;
    if start > 0 && !left[..start].ends_with(char::is_whitespace) {
        return None;
    }
    let query = &left[start + 1..];
    if query.contains(char::is_whitespace) && !query.starts_with('"') {
        return None;
    }
    Some((start, query))
}

/// Extract `@path` and `@"quoted path"` mentions (the quoted form escapes `\` and `"`
/// with a backslash, matching the completion popup's replacement). Trailing sentence
/// punctuation is stripped from unquoted mentions.
pub fn extract_mentions(prompt: &str) -> Vec<String> {
    let mut mentions = Vec::new();
    let mut rest = prompt;
    let mut at_word_start = true;
    while let Some(ch) = rest.chars().next() {
        if ch == '@' && at_word_start {
            let body = &rest[1..];
            if let Some(quoted) = body.strip_prefix('"') {
                let mut value = String::new();
                let mut chars = quoted.char_indices();
                let mut consumed = quoted.len();
                while let Some((index, c)) = chars.next() {
                    match c {
                        '"' => {
                            consumed = index + 1;
                            break;
                        }
                        '\\' => {
                            if let Some((_, escaped)) = chars.next() {
                                value.push(escaped);
                            }
                        }
                        _ => value.push(c),
                    }
                }
                if !value.is_empty() {
                    mentions.push(value);
                }
                rest = &quoted[consumed..];
            } else {
                let end = body.find(char::is_whitespace).unwrap_or(body.len());
                let token = body[..end].trim_end_matches([',', '.', ';', ':', ')', '!', '?']);
                if !token.is_empty() {
                    mentions.push(token.to_string());
                }
                rest = &body[end..];
            }
            at_word_start = false;
            continue;
        }
        at_word_start = ch.is_whitespace();
        rest = &rest[ch.len_utf8()..];
    }
    mentions
}

/// Size caps for inlined attachments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttachmentLimits {
    /// Maximum bytes inlined from one file (default 32 KiB).
    pub per_file: usize,
    /// Maximum bytes inlined across all files in one prompt (default 96 KiB).
    pub total: usize,
}

impl Default for AttachmentLimits {
    fn default() -> Self {
        Self {
            per_file: 32 * 1024,
            total: 96 * 1024,
        }
    }
}

/// Result of [`expand_file_mentions`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExpandedPrompt {
    /// Attachment blocks followed by the original prompt (unchanged if nothing attached).
    pub text: String,
    /// Workspace-relative mentions that were attached.
    pub attached: Vec<String>,
    /// Existing files that were refused, with a human-readable reason.
    pub skipped: Vec<(String, String)>,
}

/// Inline every `@mention` that resolves to a regular, UTF-8, non-sensitive file strictly
/// inside `cwd` (after canonicalization, so `../` and symlink escapes are rejected).
/// Mentions that do not resolve to files (handles, e-mails, globs) are left untouched.
pub fn expand_file_mentions(prompt: &str, cwd: &Path, limits: AttachmentLimits) -> ExpandedPrompt {
    let mut out = ExpandedPrompt::default();
    let Ok(root) = fs::canonicalize(cwd) else {
        out.text = prompt.to_string();
        return out;
    };
    let mut blocks = String::new();
    let mut seen = HashSet::new();
    let mut total = 0usize;
    for mention in extract_mentions(prompt) {
        if !seen.insert(mention.clone()) {
            continue;
        }
        let Ok(canonical) = fs::canonicalize(cwd.join(&mention)) else {
            continue;
        };
        if !canonical.is_file() {
            continue;
        }
        let Ok(relative) = canonical.strip_prefix(&root) else {
            out.skipped.push((mention, "outside workspace".into()));
            continue;
        };
        if is_sensitive_path(Path::new(&mention)) || is_sensitive_path(relative) {
            out.skipped.push((mention, "sensitive file".into()));
            continue;
        }
        if total >= limits.total {
            out.skipped
                .push((mention, "total attachment limit reached".into()));
            continue;
        }
        let Ok(data) = fs::read(&canonical) else {
            out.skipped.push((mention, "unreadable".into()));
            continue;
        };
        if data.iter().take(8192).any(|b| *b == 0) {
            out.skipped.push((mention, "binary file".into()));
            continue;
        }
        let Ok(text) = std::str::from_utf8(&data) else {
            out.skipped.push((mention, "binary file".into()));
            continue;
        };
        let mut cut = text.len().min(limits.per_file).min(limits.total - total);
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        let truncated = cut < text.len();
        blocks.push_str(&format!(
            "<attached_file path=\"{}\">\n{}{}\n</attached_file>\n\n",
            mention.replace('&', "&amp;").replace('"', "&quot;"),
            &text[..cut],
            if truncated { "\n…[truncated]" } else { "" }
        ));
        total += cut;
        out.attached.push(mention);
    }
    out.text = format!("{blocks}{prompt}");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, body: &[u8]) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    #[test]
    fn sensitive_and_skipped_names() {
        for p in [
            ".env",
            ".env.local",
            "conf/server.pem",
            "tls.key",
            "home/.ssh/config",
            "id_rsa.pub",
            "credentials.json",
        ] {
            assert!(is_sensitive_path(Path::new(p)), "{p}");
        }
        for p in ["src/main.rs", "env.rs", "keyboard.rs", "docs/.envrc.md"] {
            assert!(!is_sensitive_path(Path::new(p)), "{p}");
        }
        assert!(is_skipped_dir("target") && is_skipped_dir(".git") && !is_skipped_dir("src"));
    }

    #[test]
    fn mention_detection_and_extraction() {
        assert_eq!(mention_at_cursor("see @src/ma", 11), Some((4, "src/ma")));
        assert_eq!(mention_at_cursor("@x", 2), Some((0, "x")));
        assert_eq!(mention_at_cursor("mail a@b.c", 10), None);
        assert_eq!(mention_at_cursor("@done now", 9), None);
        assert_eq!(
            extract_mentions(
                "read @src/lib.rs, then @\"my dir/a \\\"b\\\".txt\" and a@b.c (@x.rs)"
            ),
            vec!["src/lib.rs", "my dir/a \"b\".txt"]
        );
        assert_eq!(extract_mentions("check @README.md."), vec!["README.md"]);
    }

    #[test]
    fn scan_skips_dirs_and_secrets_and_ranks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "src/main.rs", b"fn main() {}");
        write(root, "src/lib.rs", b"");
        write(root, "docs/main_guide.md", b"");
        write(root, "target/debug/main", b"");
        write(root, ".git/HEAD", b"");
        write(root, ".env", b"SECRET=1");
        write(root, "keys/server.pem", b"");
        let index = WorkspaceFileIndex::scan(root, 100);
        assert_eq!(
            index.files,
            vec!["docs/main_guide.md", "src/lib.rs", "src/main.rs"]
        );
        assert_eq!(
            index.matches("main", 10),
            vec!["src/main.rs", "docs/main_guide.md"]
        );
        assert_eq!(index.matches("src/", 10), vec!["src/lib.rs", "src/main.rs"]);
        assert_eq!(index.matches("slr", 10), vec!["src/lib.rs"]);
        assert_eq!(WorkspaceFileIndex::scan(root, 1).files.len(), 1);
    }

    #[test]
    fn expansion_is_contained_filtered_and_capped() {
        let outer = tempfile::tempdir().unwrap();
        let root = outer.path().join("ws");
        fs::create_dir_all(&root).unwrap();
        write(outer.path(), "outside.txt", b"nope");
        write(&root, "a.txt", b"alpha");
        write(&root, ".env", b"SECRET=1");
        write(&root, "bin.dat", b"\0\x01\x02");
        write(&root, "big.txt", "é".repeat(40).as_bytes());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outer.path().join("outside.txt"), root.join("link.txt"))
                .unwrap();
            std::os::unix::fs::symlink(root.join(".env"), root.join("innocent.txt")).unwrap();
        }
        let prompt = "use @a.txt @a.txt @../outside.txt @.env @bin.dat @big.txt @missing.rs @link.txt @innocent.txt";
        let limits = AttachmentLimits {
            per_file: 15,
            total: 1024,
        };
        let out = expand_file_mentions(prompt, &root, limits);
        assert_eq!(out.attached, vec!["a.txt", "big.txt"]);
        assert!(out
            .text
            .starts_with("<attached_file path=\"a.txt\">\nalpha\n</attached_file>\n\n"));
        assert!(out.text.contains("…[truncated]"));
        assert!(out.text.ends_with(prompt));
        assert!(!out.text.contains("SECRET") && !out.text.contains("nope"));
        let reasons: Vec<_> = out
            .skipped
            .iter()
            .map(|(m, r)| (m.as_str(), r.as_str()))
            .collect();
        assert!(reasons.contains(&("../outside.txt", "outside workspace")));
        assert!(reasons.contains(&(".env", "sensitive file")));
        assert!(reasons.contains(&("bin.dat", "binary file")));
        #[cfg(unix)]
        {
            assert!(reasons.contains(&("link.txt", "outside workspace")));
            assert!(reasons.contains(&("innocent.txt", "sensitive file")));
        }

        let capped = expand_file_mentions(
            "@a.txt @big.txt",
            &root,
            AttachmentLimits {
                per_file: 100,
                total: 5,
            },
        );
        assert_eq!(capped.attached, vec!["a.txt"]);
        assert_eq!(
            capped.skipped,
            vec![("big.txt".into(), "total attachment limit reached".into())]
        );
        let untouched = expand_file_mentions("hello @nobody", &root, AttachmentLimits::default());
        assert_eq!(untouched.text, "hello @nobody");
        assert!(untouched.attached.is_empty() && untouched.skipped.is_empty());
    }
}

use crate::commands::{match_commands, match_rank};
use std::{
    collections::VecDeque,
    fs,
    ops::Range,
    path::{Path, PathBuf},
};

const MAX_ENTRIES: usize = 4_096;
const MAX_DEPTH: usize = 6;
const MAX_MATCHES: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompletionKind {
    Command,
    File,
}

pub(crate) struct Suggestion {
    pub label: String,
    pub summary: &'static str,
}

pub(crate) struct Completion {
    pub kind: CompletionKind,
    pub range: Range<usize>,
    pub suggestions: Vec<Suggestion>,
    pub selected: usize,
}

impl Completion {
    pub fn move_selection(&mut self, down: bool) {
        let count = self.suggestions.len();
        self.selected = if down {
            (self.selected + 1) % count
        } else {
            (self.selected + count - 1) % count
        };
    }

    pub fn replacement(&self) -> String {
        let label = &self.suggestions[self.selected].label;
        match self.kind {
            CompletionKind::Command => label.clone(),
            CompletionKind::File if needs_quotes(label) => {
                format!("@\"{}\"", label.replace('\\', "\\\\").replace('"', "\\\""))
            }
            CompletionKind::File => format!("@{label}"),
        }
    }
}

#[derive(Default)]
pub(crate) struct CompletionState {
    pub popup: Option<Completion>,
    files: Option<Vec<String>>,
}

impl CompletionState {
    pub fn close(&mut self) {
        self.popup = None;
        self.files = None;
    }

    pub fn refresh(&mut self, input: &str, cursor: usize, cwd: &Path) {
        let (kind, range) = match completion_token(input, cursor) {
            Some(token) => token,
            None => {
                self.close();
                return;
            }
        };
        let query = &input[range.start..cursor];
        let suggestions: Vec<_> = match kind {
            CompletionKind::Command => {
                self.files = None;
                match_commands(query)
                    .into_iter()
                    .map(|command| Suggestion {
                        label: command.name.into(),
                        summary: command.summary,
                    })
                    .collect()
            }
            CompletionKind::File => {
                let files = self.files.get_or_insert_with(|| scan_files(cwd));
                let query = file_query(&query[1..]).to_lowercase();
                let mut hits: Vec<_> = files
                    .iter()
                    .filter_map(|path| {
                        let candidate = path.to_lowercase();
                        let rank = match_rank(&candidate, &query)?;
                        let basename = candidate.rsplit('/').next().unwrap_or(&candidate);
                        let rank = rank.min(match_rank(basename, &query).unwrap_or(rank));
                        Some((rank, path))
                    })
                    .collect();
                hits.sort_unstable();
                hits.into_iter()
                    .take(MAX_MATCHES)
                    .map(|(_, path)| Suggestion {
                        label: path.clone(),
                        summary: "",
                    })
                    .collect()
            }
        };
        self.popup = (!suggestions.is_empty()).then_some(Completion {
            kind,
            range,
            suggestions,
            selected: 0,
        });
    }
}

fn completion_token(input: &str, cursor: usize) -> Option<(CompletionKind, Range<usize>)> {
    let prefix = &input[..cursor];
    for (start, _) in prefix.match_indices("@\"") {
        if start != 0 && !input[..start].ends_with(char::is_whitespace) {
            continue;
        }
        let body = start + 2;
        let end = unescaped_chars(&input[body..])
            .find_map(|(index, ch)| (ch == '"').then_some(body + index + 1))
            .unwrap_or(input.len());
        if cursor <= end {
            return Some((CompletionKind::File, start..end));
        }
    }
    let start = cursor
        - prefix
            .rsplit(char::is_whitespace)
            .next()
            .unwrap_or("")
            .len();
    let query = &input[start..cursor];
    let kind = match query.as_bytes().first() {
        Some(b'/') if input[..start].trim().is_empty() => CompletionKind::Command,
        Some(b'@') => CompletionKind::File,
        _ => return None,
    };
    let end = input[cursor..]
        .find(char::is_whitespace)
        .map_or(input.len(), |index| cursor + index);
    Some((kind, start..end))
}

fn file_query(query: &str) -> String {
    if let Some(quoted) = query.strip_prefix('"') {
        let mut query = String::new();
        let mut chars = quoted.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '"' => break,
                '\\' => query.push(chars.next().unwrap_or('\\')),
                _ => query.push(ch),
            }
        }
        query
    } else {
        query.to_string()
    }
}

fn unescaped_chars(input: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut escaped = false;
    input.char_indices().filter(move |(_, ch)| {
        let was_escaped = escaped;
        escaped = !escaped && *ch == '\\';
        !was_escaped && !escaped
    })
}

fn needs_quotes(path: &str) -> bool {
    path.contains(|ch: char| ch.is_whitespace() || ch == '"' || ch == '\\')
}

fn scan_files(root: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    let mut directories = VecDeque::from([(PathBuf::from(root), 0)]);
    let mut remaining = MAX_ENTRIES;
    while let Some((directory, depth)) = directories.pop_front() {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.take(remaining) {
            remaining -= 1;
            let Ok(entry) = entry else { continue };
            let filename = entry.file_name();
            let Some(name) = filename.to_str() else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && depth < MAX_DEPTH {
                if !name.starts_with('.') && !matches!(name, "target" | "node_modules") {
                    directories.push_back((entry.path(), depth + 1));
                }
            } else if kind.is_file() {
                let path = entry.path();
                let relative = path.strip_prefix(root).unwrap_or(&path);
                if let Some(path) = relative.to_str().filter(|p| !p.contains(char::is_control)) {
                    paths.push(path.replace(std::path::MAIN_SEPARATOR, "/"));
                }
            }
        }
        if remaining == 0 {
            break;
        }
    }
    paths
}

//! Shared editing behaviour for the single-line text fields inside modals
//! (`/login`, `/secrets`, `/providers`, `/connect`, `/config`, …).

/// Normalise pasted text for a single-line field: line breaks become spaces, other control
/// characters are dropped and surrounding whitespace (the usual trailing newline when copying
/// an API key) is trimmed.
pub(crate) fn single_line(text: &str) -> String {
    let flat: String = text
        .chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    flat.trim().to_string()
}

/// Delete the word before the end of `field` (Ctrl+W), including trailing spaces.
pub(crate) fn delete_word(field: &mut String) {
    let trimmed = field.trim_end().len();
    if trimmed == 0 {
        field.clear();
        return;
    }
    let start = field[..trimmed]
        .rfind(|c: char| c.is_whitespace() || matches!(c, '/' | ':' | '.' | '-' | '_'))
        .map_or(0, |i| i + 1);
    let start = if start == trimmed { start - 1 } else { start };
    field.truncate(start);
}

/// Masked rendering of a hidden value that still confirms a paste landed.
pub(crate) fn masked(value: &str) -> String {
    match value.chars().count() {
        0 => "(empty — type or paste; Ctrl+V reads the clipboard)".to_string(),
        n => format!("{}  ({n} chars)", "•".repeat(n.min(24))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_line_strips_newlines_and_controls() {
        assert_eq!(single_line("  sk-abc123\r\n"), "sk-abc123");
        assert_eq!(single_line("a\nb\x1b[0mc"), "a b[0mc");
    }

    #[test]
    fn delete_word_stops_at_separators() {
        let mut s = "https://api.example.com/v1".to_string();
        delete_word(&mut s);
        assert_eq!(s, "https://api.example.com/");
        delete_word(&mut s);
        assert_eq!(s, "https://api.example.com");
        let mut s = "foo bar  ".to_string();
        delete_word(&mut s);
        assert_eq!(s, "foo ");
        let mut s = "x".to_string();
        delete_word(&mut s);
        assert_eq!(s, "");
    }

    #[test]
    fn masked_reports_length_without_revealing_value() {
        assert!(masked("").contains("paste"));
        let m = masked("sk-secret");
        assert!(m.contains("9 chars") && !m.contains("sk-"));
    }
}

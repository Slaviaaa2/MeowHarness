use crate::theme::UiPalette;
use meh_core::UiDensity;
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

/// Messages, tool cards, and application notices in display order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineEntry {
    User(String),
    Assistant(String),
    ToolCall { name: String, detail: String },
    System(String),
    Error(String),
}

/// Rendering options derived from `ThemeConfig` and `AppState`.
#[derive(Debug, Clone)]
pub(crate) struct TimelineStyle {
    pub density: meh_core::UiDensity,
    pub user_label: String,
    pub assistant_label: String,
    pub tools_expanded: bool,
}

impl Default for TimelineStyle {
    fn default() -> Self {
        let theme = meh_core::ThemeConfig::default();
        Self {
            density: theme.density,
            user_label: theme.user_label,
            assistant_label: theme.assistant_label,
            tools_expanded: false,
        }
    }
}

/// Tool-card detail lines shown in compact mode before the expand hint.
const COMPACT_DETAIL_LINES: usize = 2;

/// Rows of the timeline, already wrapped to the viewport width.
pub(crate) struct TimelineView<'a> {
    lines: Vec<Line<'a>>,
}

impl<'a> TimelineView<'a> {
    pub fn new(
        entries: &'a [TimelineEntry],
        width: u16,
        palette: &UiPalette,
        style: &TimelineStyle,
    ) -> Self {
        let width = usize::from(width);
        let spaced = style.density == UiDensity::Spacious;
        let mut lines = Vec::new();
        for entry in entries {
            if !lines.is_empty() && style.density != UiDensity::Compact {
                lines.push(Line::default());
            }
            match entry {
                TimelineEntry::User(text) => {
                    let header = format!("❯ {}", terminal_text(&style.user_label));
                    let accent = Style::default().fg(palette.accent_glow);
                    wrap_into(&mut lines, heading(header, accent), width, &[], &[]);
                    if spaced {
                        lines.push(Line::default());
                    }
                    let rail = [Span::styled("▎ ", accent)];
                    let body = Style::default()
                        .fg(palette.text_primary)
                        .bg(palette.code_bg);
                    for line in text.lines() {
                        let line = Line::styled(terminal_text(line), body);
                        wrap_into(&mut lines, line, width, &rail, &rail);
                    }
                }
                TimelineEntry::Assistant(text) => {
                    let header = format!("● {}", terminal_text(&style.assistant_label));
                    let accent = Style::default().fg(palette.accent);
                    wrap_into(&mut lines, heading(header, accent), width, &[], &[]);
                    if spaced {
                        lines.push(Line::default());
                    }
                    lines.extend(markdown_lines(text, palette, width));
                }
                TimelineEntry::ToolCall { name, detail } => {
                    tool_card(&mut lines, name, detail, width, palette, style, spaced);
                }
                TimelineEntry::System(text) => {
                    let muted = Style::default().fg(palette.text_muted);
                    plain_lines(&mut lines, text, muted, width);
                }
                TimelineEntry::Error(text) => {
                    let error = Style::default().fg(palette.error);
                    plain_lines(&mut lines, text, error, width);
                }
            }
        }
        Self { lines }
    }

    /// Total number of wrapped rows in the timeline.
    pub fn row_count(&self) -> usize {
        self.lines.len()
    }

    pub fn max_offset(&self, height: u16) -> usize {
        self.row_count().saturating_sub(usize::from(height))
    }

    pub fn draw(self, frame: &mut Frame, area: Rect, offset: usize) {
        if area.is_empty() {
            return;
        }
        let start = self.max_offset(area.height).saturating_sub(offset);
        let rows: Vec<Line<'a>> = self
            .lines
            .into_iter()
            .skip(start)
            .take(usize::from(area.height))
            .collect();
        frame.render_widget(Paragraph::new(rows), area);
    }
}

/// Renders a tool card: `⏺ Display(summary)`, then the pretty-printed arguments.
///
/// Compact mode shows at most [`COMPACT_DETAIL_LINES`] argument lines and a hint for the rest.
fn tool_card<'a>(
    lines: &mut Vec<Line<'a>>,
    name: &str,
    detail: &str,
    width: usize,
    palette: &UiPalette,
    style: &TimelineStyle,
    spaced: bool,
) {
    let mut detail_lines = detail.lines().map(terminal_text);
    let summary = detail_lines.next().unwrap_or_default();
    let body: Vec<String> = detail_lines.collect();

    let display = tool_display(name);
    let room = width
        .saturating_sub(4)
        .saturating_sub(display.chars().count() + 4);
    let header = format!("⏺ {display}({})", truncate(&summary, room));
    let accent = Style::default().fg(palette.accent_soft);
    wrap_into(lines, heading(header, accent), width, &[], &[]);

    if body.is_empty() {
        return;
    }
    if spaced {
        lines.push(Line::default());
    }
    let muted = Style::default().fg(palette.text_muted);
    let connector = [Span::styled("  ⎿ ", muted)];
    let indent = [Span::styled("    ", muted)];
    let hidden = if style.tools_expanded {
        0
    } else {
        body.len().saturating_sub(COMPACT_DETAIL_LINES)
    };
    let shown = body.len() - hidden;
    for (index, line) in body.into_iter().take(shown).enumerate() {
        let first: &[Span<'a>] = if index == 0 { &connector } else { &indent };
        wrap_into(lines, Line::styled(line, muted), width, first, &indent);
    }
    if hidden > 0 {
        let hint = format!("    … +{hidden} lines (ctrl+o to expand)");
        wrap_into(lines, Line::styled(hint, muted), width, &[], &[]);
    }
}

fn tool_display(name: &str) -> String {
    let display = match name {
        "shell" => "Shell",
        "read_file" => "Read",
        "write_file" => "Write",
        "edit_file" => "Edit",
        "glob" => "Glob",
        "grep" => "Grep",
        "web_search" => "WebSearch",
        "update_ui_style" => "Style",
        "request_secret" => "Secret",
        _ => return terminal_text(name),
    };
    display.to_string()
}

/// Shortens `text` to at most `max` characters, ending with `…` when cut.
fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

fn heading<'a>(text: impl Into<std::borrow::Cow<'a, str>>, style: Style) -> Line<'a> {
    Line::styled(text, style.add_modifier(Modifier::BOLD))
}

fn plain_lines<'a>(lines: &mut Vec<Line<'a>>, text: &str, style: Style, width: usize) {
    for line in text.lines() {
        let line = Line::styled(terminal_text(line), style);
        wrap_into(lines, line, width, &[], &[]);
    }
}

/// Appends `line` to `out` as one or more rows no wider than `width` cells.
///
/// Breaks at spaces when possible, otherwise between characters. `first` prefixes the first
/// row and `rest` every continuation row, so rails and indents repeat on wrapped lines.
fn wrap_into<'a>(
    out: &mut Vec<Line<'a>>,
    line: Line<'a>,
    width: usize,
    first: &[Span<'a>],
    rest: &[Span<'a>],
) {
    if width == 0 {
        return;
    }
    let base = line.style;
    let items: Vec<(char, Style)> = line
        .spans
        .iter()
        .flat_map(|span| {
            let style = base.patch(span.style);
            span.content.chars().map(move |ch| (ch, style))
        })
        .collect();

    let mut prefix = first;
    let mut available = width.saturating_sub(spans_width(prefix));
    let mut current: Vec<(char, Style)> = Vec::new();
    let mut used = 0;
    let mut last_space = None;
    for (ch, style) in items {
        let cell = char_width(ch);
        if used + cell > available && !current.is_empty() {
            // Overflowing on a space ends the row here; otherwise move the unfinished word down.
            let mut carry = Vec::new();
            if let Some(index) = last_space.take().filter(|_| ch != ' ') {
                carry = current.split_off(index);
                carry.remove(0);
            }
            out.push(build_row(prefix, &current));
            prefix = rest;
            available = width.saturating_sub(spans_width(prefix));
            current = carry;
            used = current.iter().map(|(ch, _)| char_width(*ch)).sum();
            if ch == ' ' {
                // The space that caused the break is dropped rather than starting the next row.
                continue;
            }
        }
        if ch == ' ' {
            last_space = Some(current.len());
        }
        current.push((ch, style));
        used += cell;
    }
    out.push(build_row(prefix, &current));
}

fn build_row<'a>(prefix: &[Span<'a>], items: &[(char, Style)]) -> Line<'a> {
    let mut spans = prefix.to_vec();
    let mut text = String::new();
    let mut style: Option<Style> = None;
    for &(ch, next) in items {
        if style != Some(next) {
            if let Some(previous) = style {
                spans.push(Span::styled(std::mem::take(&mut text), previous));
            }
            style = Some(next);
        }
        text.push(ch);
    }
    if let Some(previous) = style {
        spans.push(Span::styled(text, previous));
    }
    Line::from(spans)
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

fn char_width(ch: char) -> usize {
    let mut buf = [0; 4];
    Span::raw(&*ch.encode_utf8(&mut buf)).width()
}

/// Incremental markdown-to-rows renderer; every emitted line is already wrapped to `width`.
struct Markdown<'p> {
    palette: &'p UiPalette,
    width: usize,
    lines: Vec<Line<'static>>,
    current: Vec<Span<'static>>,
    quote: usize,
    hang: usize,
    in_code: bool,
}

impl Markdown<'_> {
    fn flush(&mut self) {
        if !self.current.is_empty() {
            let spans = std::mem::take(&mut self.current);
            self.emit(spans);
        }
    }

    fn emit(&mut self, spans: Vec<Span<'static>>) {
        let (first, rest) = self.prefixes();
        wrap_into(
            &mut self.lines,
            Line::from(spans),
            self.width,
            &first,
            &rest,
        );
    }

    /// Rails for the current context: code-block frame, blockquote bars and list hanging indent.
    fn prefixes(&self) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
        if self.in_code {
            let rail = Span::styled(
                "│ ",
                Style::default()
                    .fg(self.palette.border)
                    .bg(self.palette.code_bg),
            );
            return (vec![rail.clone()], vec![rail]);
        }
        let mut first = Vec::new();
        let mut rest = Vec::new();
        if self.quote > 0 {
            let bar = Span::styled(
                "▎ ".repeat(self.quote),
                Style::default()
                    .fg(self.palette.text_muted)
                    .add_modifier(Modifier::ITALIC),
            );
            first.push(bar.clone());
            rest.push(bar);
        }
        if self.hang > 0 {
            rest.push(Span::raw(" ".repeat(self.hang)));
        }
        (first, rest)
    }
}

fn markdown_lines(text: &str, palette: &UiPalette, width: usize) -> Vec<Line<'static>> {
    let body = Style::default().fg(palette.text_primary);
    let code = Style::default().fg(palette.accent_soft).bg(palette.code_bg);
    let frame = Style::default().fg(palette.border);
    let mut md = Markdown {
        palette,
        width,
        lines: Vec::new(),
        current: Vec::new(),
        quote: 0,
        hang: 0,
        in_code: false,
    };
    let mut styles = vec![body];
    let mut lists = Vec::<Option<u64>>::new();

    for event in Parser::new(text) {
        let style = *styles.last().unwrap_or(&body);
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                md.flush();
                let label = match kind {
                    CodeBlockKind::Fenced(language) if !language.is_empty() => {
                        terminal_text(&language)
                    }
                    _ => "code".into(),
                };
                md.emit(vec![Span::styled(format!("╭─ {label}"), frame)]);
                md.in_code = true;
            }
            Event::End(TagEnd::CodeBlock) => {
                md.flush();
                md.in_code = false;
                md.emit(vec![Span::styled("╰─", frame)]);
            }
            Event::Start(Tag::Heading { .. }) => {
                let accent = Style::default().fg(md.palette.accent);
                styles.push(style.patch(accent).add_modifier(Modifier::BOLD));
            }
            Event::Start(Tag::Strong) => styles.push(style.add_modifier(Modifier::BOLD)),
            Event::Start(Tag::Emphasis) => styles.push(style.add_modifier(Modifier::ITALIC)),
            Event::Start(Tag::Link { .. }) => {
                styles.push(
                    style
                        .fg(md.palette.accent_soft)
                        .add_modifier(Modifier::UNDERLINED),
                );
            }
            Event::End(TagEnd::Strong | TagEnd::Emphasis | TagEnd::Link) => {
                styles.pop();
            }
            Event::End(TagEnd::Heading(_)) => {
                styles.pop();
                md.flush();
            }
            Event::Start(Tag::BlockQuote(_)) => {
                md.flush();
                md.quote += 1;
                styles.push(
                    style
                        .fg(md.palette.text_muted)
                        .add_modifier(Modifier::ITALIC),
                );
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                md.flush();
                md.quote = md.quote.saturating_sub(1);
                styles.pop();
            }
            Event::Start(Tag::List(number)) => lists.push(number),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                md.flush();
                let indent = "  ".repeat(lists.len().saturating_sub(1));
                let marker = match lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}.");
                        *number = number.saturating_add(1);
                        marker
                    }
                    _ => "•".to_string(),
                };
                let marker = format!("{indent}{marker} ");
                md.hang = marker.chars().count();
                md.current.push(Span::styled(marker, style));
            }
            Event::End(TagEnd::Item) => {
                md.flush();
                md.hang = 0;
            }
            Event::End(TagEnd::Paragraph) => md.flush(),
            Event::Text(text) if md.in_code => {
                for part in text.split_inclusive('\n') {
                    let content = part.strip_suffix('\n').unwrap_or(part);
                    if !content.is_empty() {
                        md.current.push(Span::styled(terminal_text(content), code));
                    }
                    if part.ends_with('\n') {
                        if md.current.is_empty() {
                            md.emit(Vec::new());
                        } else {
                            md.flush();
                        }
                    }
                }
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                md.current.push(Span::styled(terminal_text(&text), style));
            }
            Event::Code(text) => md.current.push(Span::styled(terminal_text(&text), code)),
            Event::SoftBreak => md.current.push(Span::styled(" ", style)),
            Event::HardBreak => md.flush(),
            Event::Rule => {
                md.flush();
                md.emit(vec![Span::styled(
                    "────────",
                    Style::default().fg(md.palette.border),
                )]);
            }
            _ => {}
        }
    }
    md.flush();
    md.lines
}

pub(crate) fn terminal_text(text: &str) -> String {
    text.replace('\t', "    ")
        .chars()
        .filter(|ch| !ch.is_control())
        .collect()
}

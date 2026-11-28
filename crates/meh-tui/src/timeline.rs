use crate::theme::UiPalette;
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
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

pub(crate) struct TimelineView<'a> {
    lines: Vec<(Line<'a>, usize)>,
    rows: usize,
}

impl<'a> TimelineView<'a> {
    pub fn new(entries: &'a [TimelineEntry], width: u16, palette: &UiPalette) -> Self {
        let mut lines = Vec::new();
        for entry in entries {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            match entry {
                TimelineEntry::User(text) => {
                    lines.push(heading("You", Style::default().fg(palette.accent_glow)));
                    lines.extend(plain_lines(text, Style::default().fg(palette.text_primary)));
                }
                TimelineEntry::Assistant(text) => {
                    lines.push(heading("Assistant", Style::default().fg(palette.accent)));
                    lines.extend(markdown_lines(text, palette));
                }
                TimelineEntry::ToolCall { name, detail } => {
                    let style = Style::default().fg(palette.accent_soft).bg(palette.surface);
                    lines.push(heading(format!("╭ Tool · {}", terminal_text(name)), style));
                    lines.extend(
                        detail
                            .lines()
                            .map(|line| Line::styled(format!("│ {}", terminal_text(line)), style)),
                    );
                    lines.push(Line::styled("╰", style));
                }
                TimelineEntry::System(text) => {
                    lines.extend(plain_lines(text, Style::default().fg(palette.text_muted)));
                }
                TimelineEntry::Error(text) => {
                    lines.extend(plain_lines(text, Style::default().fg(palette.error)));
                }
            }
        }
        let mut rows = 0;
        let lines = lines
            .into_iter()
            .map(|line| {
                let height = if width == 0 {
                    0
                } else if line.width() <= usize::from(width) {
                    1
                } else {
                    Paragraph::new(line.clone())
                        .wrap(Wrap { trim: false })
                        .line_count(width)
                };
                rows += height;
                (line, height)
            })
            .collect();
        Self { lines, rows }
    }

    pub fn max_offset(&self, height: u16) -> usize {
        self.rows.saturating_sub(usize::from(height))
    }

    pub fn draw(self, frame: &mut Frame, area: Rect, offset: usize) {
        if area.is_empty() {
            return;
        }
        let mut skip = self.max_offset(area.height).saturating_sub(offset);
        let mut y = area.y;
        for (line, height) in self.lines {
            if skip >= height {
                skip -= height;
                continue;
            }
            let visible = (height - skip).min(usize::from(area.bottom() - y)) as u16;
            let paragraph = Paragraph::new(line)
                .wrap(Wrap { trim: false })
                .scroll((skip.min(usize::from(u16::MAX)) as u16, 0));
            frame.render_widget(paragraph, Rect::new(area.x, y, area.width, visible));
            y += visible;
            skip = 0;
            if y == area.bottom() {
                break;
            }
        }
    }
}

fn heading<'a>(text: impl Into<std::borrow::Cow<'a, str>>, style: Style) -> Line<'a> {
    Line::styled(text, style.add_modifier(Modifier::BOLD))
}

fn plain_lines(text: &str, style: Style) -> impl Iterator<Item = Line<'_>> {
    text.lines()
        .map(move |line| Line::styled(terminal_text(line), style))
}

fn markdown_lines(text: &str, palette: &UiPalette) -> Vec<Line<'static>> {
    let body = Style::default().fg(palette.text_primary);
    let code = Style::default().fg(palette.accent_soft).bg(palette.code_bg);
    let mut lines = Vec::new();
    let mut current = Vec::new();
    let mut styles = vec![body];
    let mut lists = Vec::<Option<u64>>::new();
    let mut in_code = false;

    for event in Parser::new(text) {
        let style = *styles.last().unwrap_or(&body);
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                flush_line(&mut lines, &mut current);
                let label = match kind {
                    CodeBlockKind::Fenced(language) if !language.is_empty() => {
                        terminal_text(&language)
                    }
                    _ => "Code".into(),
                };
                lines.push(heading(label, code));
                in_code = true;
            }
            Event::End(TagEnd::CodeBlock) => {
                flush_line(&mut lines, &mut current);
                in_code = false;
            }
            Event::Start(Tag::Heading { .. }) => {
                styles.push(style.fg(palette.accent_glow).add_modifier(Modifier::BOLD));
            }
            Event::Start(Tag::Strong) => styles.push(style.add_modifier(Modifier::BOLD)),
            Event::Start(Tag::Emphasis) => styles.push(style.add_modifier(Modifier::ITALIC)),
            Event::Start(Tag::Link { .. }) => {
                styles.push(
                    style
                        .fg(palette.accent_soft)
                        .add_modifier(Modifier::UNDERLINED),
                );
            }
            Event::End(TagEnd::Strong | TagEnd::Emphasis | TagEnd::Link) => {
                styles.pop();
            }
            Event::End(TagEnd::Heading(_)) => {
                styles.pop();
                flush_line(&mut lines, &mut current);
            }
            Event::Start(Tag::BlockQuote(_)) => {
                flush_line(&mut lines, &mut current);
                styles.push(style.fg(palette.text_muted).add_modifier(Modifier::ITALIC));
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                styles.pop();
                flush_line(&mut lines, &mut current);
            }
            Event::Start(Tag::List(number)) => lists.push(number),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                flush_line(&mut lines, &mut current);
                let indent = "  ".repeat(lists.len().saturating_sub(1));
                let marker = match lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}.");
                        *number = number.saturating_add(1);
                        marker
                    }
                    _ => "•".to_string(),
                };
                current.push(Span::styled(format!("{indent}{marker} "), style));
            }
            Event::End(TagEnd::Item | TagEnd::Paragraph) => {
                flush_line(&mut lines, &mut current);
            }
            Event::Text(text) if in_code => {
                for part in text.split_inclusive('\n') {
                    let content = part.strip_suffix('\n').unwrap_or(part);
                    current.push(Span::styled(terminal_text(content), code));
                    if part.ends_with('\n') {
                        flush_line(&mut lines, &mut current);
                    }
                }
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                current.push(Span::styled(terminal_text(&text), style));
            }
            Event::Code(text) => current.push(Span::styled(terminal_text(&text), code)),
            Event::SoftBreak => current.push(Span::styled(" ", style)),
            Event::HardBreak => flush_line(&mut lines, &mut current),
            Event::Rule => {
                flush_line(&mut lines, &mut current);
                lines.push(Line::styled(
                    "────────",
                    Style::default().fg(palette.border),
                ));
            }
            _ => {}
        }
    }
    flush_line(&mut lines, &mut current);
    lines
}

fn flush_line(lines: &mut Vec<Line<'static>>, current: &mut Vec<Span<'static>>) {
    if !current.is_empty() {
        lines.push(Line::from(std::mem::take(current)));
    }
}

pub(crate) fn terminal_text(text: &str) -> String {
    text.replace('\t', "    ")
        .chars()
        .filter(|ch| !ch.is_control())
        .collect()
}

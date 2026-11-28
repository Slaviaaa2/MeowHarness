//! Plain-text session summary printed after the interactive TUI exits.
//!
//! The caller gathers the data; this module only lays it out. Output has no ANSI
//! escapes so it stays readable in logs and when piped.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use meh_core::format_model_ref;
use meh_storage::{ModelStats, SessionUsageSummary, UsageTotals};

/// Everything the exit summary needs, gathered after the TUI has returned.
pub struct ExitSummaryInput {
    pub session_id: String,
    pub cwd: String,
    /// Active model as `provider:model`.
    pub active_model: Option<String>,
    pub duration: Duration,
    /// `None` when the usage query failed or the session record is missing.
    pub summary: Option<SessionUsageSummary>,
    /// `None` when checkpoints are not tracked for this exit.
    pub checkpoints: Option<usize>,
}

const LABEL_WIDTH: usize = 12;
const MODEL_WIDTH: usize = 24;
const MISSING: &str = "—";

/// Render the exit summary as plain text, ending with a newline.
///
/// Reads `$HOME` (falling back to `%USERPROFILE%`) only to shorten the directory.
pub fn format_exit_summary(input: &ExitSummaryInput) -> String {
    let home = home_dir();
    format_exit_summary_with_home(input, home.as_deref())
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

fn format_exit_summary_with_home(input: &ExitSummaryInput, home: Option<&Path>) -> String {
    let mut out = String::from("✻ Meow Harness session summary\n");
    push_row(&mut out, "Session", &input.session_id);
    push_row(&mut out, "Duration", &format_duration(input.duration));
    push_row(&mut out, "Directory", &shorten_home(&input.cwd, home));
    push_row(
        &mut out,
        "Model",
        input.active_model.as_deref().unwrap_or(MISSING),
    );

    let summary = input.summary.as_ref();
    let requests = summary.map_or(0, |summary| summary.requests);
    push_row(&mut out, "Turns", &grouped(requests));
    match summary.filter(|summary| summary.requests > 0) {
        Some(summary) => {
            push_row(&mut out, "Tokens", &format_tokens(&summary.totals));
            push_row(&mut out, "Cost", &format_cost(&summary.totals));
            if summary.by_model.len() > 1 {
                push_by_model(&mut out, &summary.by_model);
            }
        }
        None => push_row(&mut out, "Tokens", MISSING),
    }

    let resets = grouped(summary.map_or(0, |summary| summary.reset_events));
    let resets = match input.checkpoints {
        Some(checkpoints) => format!("{resets} · Checkpoints {checkpoints}"),
        None => resets,
    };
    push_row(&mut out, "Resets", &resets);
    out
}

fn push_row(out: &mut String, label: &str, value: &str) {
    out.push_str(&format!(
        "  {:<width$}{}\n",
        label,
        value,
        width = LABEL_WIDTH
    ));
}

fn push_by_model(out: &mut String, models: &[ModelStats]) {
    for (index, model) in models.iter().enumerate() {
        let label = if index == 0 { "By model" } else { "" };
        let name = fit(
            &format_model_ref(&model.provider_id, &model.model_id),
            MODEL_WIDTH,
        );
        let usage = &model.usage;
        let value = format!(
            "{name}  {:>3} turns  {:>9} tok  {}",
            usage.requests,
            grouped(usage.tokens.total()),
            model_cost(usage),
        );
        push_row(out, label, &value);
    }
}

fn format_tokens(totals: &UsageTotals) -> String {
    let tokens = &totals.tokens;
    format!(
        "{} total · in {} · out {} · cache read {} · cache write {} · reasoning {}",
        grouped(tokens.total()),
        grouped(tokens.input_tokens),
        grouped(tokens.output_tokens),
        grouped(tokens.cache_read_tokens),
        grouped(tokens.cache_write_tokens),
        grouped(tokens.reasoning_tokens),
    )
}

/// Overall cost line. Callers only reach this with at least one request.
fn format_cost(totals: &UsageTotals) -> String {
    let usd = format_usd(totals.estimated_cost_usd);
    match totals.plan_covered_requests {
        covered if covered >= totals.requests => "Covered by plan".to_owned(),
        0 => format!("~{usd} (est.)"),
        covered => format!(
            "~{usd} (est.) · {covered} {} plan-covered",
            plural(covered, "request", "requests"),
        ),
    }
}

/// Per-model cost cell. Shorter than the overall line because the column is narrow.
fn model_cost(usage: &UsageTotals) -> String {
    let usd = format_usd(usage.estimated_cost_usd);
    match usage.plan_covered_requests {
        covered if covered >= usage.requests => "plan".to_owned(),
        0 => format!("~{usd}"),
        covered => format!("~{usd} · {covered} plan"),
    }
}

fn format_usd(amount: f64) -> String {
    if amount.abs() < 1.0 {
        format!("${amount:.4}")
    } else {
        format!("${amount:.2}")
    }
}

/// `45s`, `12m 04s`, or `1h 02m`.
fn format_duration(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3_600, (secs % 3_600) / 60)
    }
}

/// Insert thousands separators, e.g. `12345` → `12,345`.
fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn plural<'a>(count: u64, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 {
        singular
    } else {
        plural
    }
}

/// Pad to `width` columns, or truncate with an ellipsis when longer.
fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        format!("{text:<width$}")
    } else {
        let mut truncated: String = text.chars().take(width - 1).collect();
        truncated.push('…');
        truncated
    }
}

/// Replace a leading `home` with `~`. Matches whole path components only, so
/// `/home/user2` is not shortened when home is `/home/user`.
fn shorten_home(cwd: &str, home: Option<&Path>) -> String {
    let Some(home) = home else {
        return cwd.to_owned();
    };
    if home.parent().is_none() {
        // Never shorten relative to the filesystem root.
        return cwd.to_owned();
    }
    match Path::new(cwd).strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => cwd.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meh_core::TokenUsage;
    use meh_storage::SessionRecord;

    const SESSION_ID: &str = "0b9f5a3e-6c1d-4f2a-9e8b-7d6c5b4a3f21";

    fn record() -> SessionRecord {
        SessionRecord {
            id: SESSION_ID.into(),
            started_at_unix: 1_000,
            ended_at_unix: Some(1_724),
            cwd: "/home/user/proj".into(),
            default_provider: "openai".into(),
            default_model: "gpt-5".into(),
            title: "Interactive session".into(),
        }
    }

    fn usage(input: u64, output: u64) -> TokenUsage {
        TokenUsage {
            input_tokens: input,
            output_tokens: output,
            ..TokenUsage::default()
        }
    }

    fn model(
        provider: &str,
        model: &str,
        requests: u64,
        tokens: u64,
        cost: f64,
        covered: u64,
    ) -> ModelStats {
        ModelStats {
            provider_id: provider.into(),
            model_id: model.into(),
            usage: UsageTotals {
                requests,
                tokens: usage(tokens, 0),
                estimated_cost_usd: cost,
                plan_covered_requests: covered,
            },
        }
    }

    fn summary(by_model: Vec<ModelStats>, resets: u64) -> SessionUsageSummary {
        let totals = by_model
            .iter()
            .fold(UsageTotals::default(), |mut acc, model| {
                acc.requests += model.usage.requests;
                acc.tokens.add_assign(&model.usage.tokens);
                acc.estimated_cost_usd += model.usage.estimated_cost_usd;
                acc.plan_covered_requests += model.usage.plan_covered_requests;
                acc
            });
        SessionUsageSummary {
            session: record(),
            requests: totals.requests,
            totals,
            by_model,
            reset_events: resets,
        }
    }

    fn input(summary: Option<SessionUsageSummary>) -> ExitSummaryInput {
        ExitSummaryInput {
            session_id: SESSION_ID.into(),
            cwd: "/home/user/proj".into(),
            active_model: Some("openai:gpt-5".into()),
            duration: Duration::from_secs(12 * 60 + 4),
            summary,
            checkpoints: None,
        }
    }

    fn render(input: &ExitSummaryInput) -> String {
        format_exit_summary_with_home(input, Some(Path::new("/home/user")))
    }

    fn line_with<'a>(text: &'a str, label: &str) -> &'a str {
        text.lines()
            .find(|line| line.trim_start().starts_with(label))
            .unwrap_or_else(|| panic!("no line starting with {label:?} in:\n{text}"))
    }

    #[test]
    fn single_model_summary_has_no_by_model_section() {
        let mut data = input(Some(summary(
            vec![model("openai", "gpt-5", 7, 12_345, 0.0421, 0)],
            0,
        )));
        data.summary.as_mut().unwrap().totals.tokens = TokenUsage {
            input_tokens: 9_000,
            output_tokens: 3_000,
            cache_read_tokens: 300,
            cache_write_tokens: 45,
            reasoning_tokens: 0,
        };
        let text = render(&data);
        assert_eq!(
            text,
            "✻ Meow Harness session summary\n\
             \x20 Session     0b9f5a3e-6c1d-4f2a-9e8b-7d6c5b4a3f21\n\
             \x20 Duration    12m 04s\n\
             \x20 Directory   ~/proj\n\
             \x20 Model       openai:gpt-5\n\
             \x20 Turns       7\n\
             \x20 Tokens      12,345 total · in 9,000 · out 3,000 · cache read 300 · cache write 45 · reasoning 0\n\
             \x20 Cost        ~$0.0421 (est.)\n\
             \x20 Resets      0\n"
        );
    }

    #[test]
    fn multi_model_summary_lists_each_model() {
        let data = input(Some(summary(
            vec![
                model("anthropic", "claude-x", 2, 2_345, 0.0, 2),
                model("openai", "gpt-5", 5, 10_000, 0.03, 0),
            ],
            1,
        )));
        let text = render(&data);
        assert!(text.contains("  Turns       7\n"), "{text}");
        assert_eq!(
            line_with(&text, "Cost"),
            "  Cost        ~$0.0300 (est.) · 2 requests plan-covered"
        );
        let rows: Vec<&str> = text
            .lines()
            .skip_while(|line| !line.starts_with("  By model"))
            .take(2)
            .collect();
        assert_eq!(rows.len(), 2, "{text}");
        assert!(
            rows[0].starts_with("  By model    anthropic:claude-x"),
            "{text}"
        );
        assert!(rows[0].ends_with("2 turns      2,345 tok  plan"), "{text}");
        assert!(rows[1].starts_with("              openai:gpt-5"), "{text}");
        assert!(
            rows[1].ends_with("5 turns     10,000 tok  ~$0.0300"),
            "{text}"
        );
        // Value columns line up: "turns" and "tok" start at the same offsets in both rows.
        assert_eq!(rows[0].find("turns"), rows[1].find("turns"), "{text}");
        assert_eq!(rows[0].find("tok"), rows[1].find("tok"), "{text}");
        assert!(text.ends_with("  Resets      1\n"), "{text}");
    }

    #[test]
    fn long_model_names_are_truncated_to_column_width() {
        let name = "a-very-long-model-identifier-that-keeps-going";
        let cell = fit(name, MODEL_WIDTH);
        assert_eq!(cell.chars().count(), MODEL_WIDTH);
        assert!(cell.ends_with('…'));
        assert_eq!(fit("short", MODEL_WIDTH), format!("{:<24}", "short"));
    }

    #[test]
    fn missing_summary_reports_zero_turns_and_no_cost() {
        let text = render(&input(None));
        assert!(text.contains("  Turns       0\n"), "{text}");
        assert!(text.contains("  Tokens      —\n"), "{text}");
        assert!(!text.contains("Cost"), "{text}");
        assert!(!text.contains("By model"), "{text}");
        assert!(text.ends_with("  Resets      0\n"), "{text}");
    }

    #[test]
    fn session_without_requests_behaves_like_missing_summary() {
        let text = render(&input(Some(summary(Vec::new(), 0))));
        assert!(text.contains("  Turns       0\n"), "{text}");
        assert!(text.contains("  Tokens      —\n"), "{text}");
        assert!(!text.contains("Cost"), "{text}");
    }

    #[test]
    fn fully_plan_covered_session_reports_covered_by_plan() {
        let text = render(&input(Some(summary(
            vec![model("anthropic", "claude-x", 3, 500, 1.25, 3)],
            0,
        ))));
        assert_eq!(line_with(&text, "Cost"), "  Cost        Covered by plan");
    }

    #[test]
    fn mixed_plan_session_reports_estimate_and_covered_count() {
        let text = render(&input(Some(summary(
            vec![
                model("openai", "gpt-5", 2, 1_000, 0.5, 0),
                model("anthropic", "claude-x", 1, 200, 0.25, 1),
            ],
            0,
        ))));
        assert_eq!(
            line_with(&text, "Cost"),
            "  Cost        ~$0.7500 (est.) · 1 request plan-covered"
        );
        let plan_only = render(&input(Some(summary(
            vec![model("anthropic", "claude-x", 2, 200, 0.25, 2)],
            0,
        ))));
        assert!(!plan_only.contains("~$"), "{plan_only}");
        let mixed = render(&input(Some(summary(
            vec![
                model("openai", "gpt-5", 1, 1, 0.1, 0),
                model("anthropic", "claude-x", 2, 1, 0.2, 2),
            ],
            0,
        ))));
        assert!(
            mixed.contains("  Cost        ~$0.3000 (est.) · 2 requests plan-covered\n"),
            "{mixed}"
        );
    }

    #[test]
    fn checkpoints_appear_only_when_known() {
        let mut data = input(Some(summary(
            vec![model("openai", "gpt-5", 1, 1, 0.0, 0)],
            2,
        )));
        assert!(render(&data).ends_with("  Resets      2\n"));
        data.checkpoints = Some(3);
        assert!(render(&data).ends_with("  Resets      2 · Checkpoints 3\n"));
    }

    #[test]
    fn duration_formats_by_magnitude() {
        assert_eq!(format_duration(Duration::from_secs(0)), "0s");
        assert_eq!(format_duration(Duration::from_secs(45)), "45s");
        assert_eq!(format_duration(Duration::from_secs(59)), "59s");
        assert_eq!(format_duration(Duration::from_secs(60)), "1m 00s");
        assert_eq!(format_duration(Duration::from_secs(12 * 60 + 4)), "12m 04s");
        assert_eq!(format_duration(Duration::from_secs(3_599)), "59m 59s");
        assert_eq!(format_duration(Duration::from_secs(3_600)), "1h 00m");
        assert_eq!(format_duration(Duration::from_secs(3_725)), "1h 02m");
    }

    #[test]
    fn numbers_get_thousands_separators() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(12_345), "12,345");
        assert_eq!(grouped(1_000_000), "1,000,000");
        assert_eq!(grouped(u64::MAX), "18,446,744,073,709,551,615");
    }

    #[test]
    fn usd_uses_four_decimals_below_one_dollar() {
        assert_eq!(format_usd(0.0421), "$0.0421");
        assert_eq!(format_usd(0.0), "$0.0000");
        assert_eq!(format_usd(0.999_99), "$1.0000");
        assert_eq!(format_usd(1.5), "$1.50");
        assert_eq!(format_usd(1234.567), "$1234.57");
    }

    #[test]
    fn home_directory_is_shortened_on_whole_components_only() {
        let home = Some(Path::new("/home/user"));
        assert_eq!(shorten_home("/home/user", home), "~");
        assert_eq!(shorten_home("/home/user/proj", home), "~/proj");
        assert_eq!(shorten_home("/home/user2/proj", home), "/home/user2/proj");
        assert_eq!(shorten_home("/srv/proj", home), "/srv/proj");
        assert_eq!(shorten_home("/home/user/proj", None), "/home/user/proj");
        assert_eq!(shorten_home("/etc", Some(Path::new("/"))), "/etc");
    }

    #[test]
    fn rows_stay_within_100_columns_for_typical_sessions() {
        let text = render(&input(Some(summary(
            vec![
                model("openai", "gpt-5", 5, 10_000, 0.03, 0),
                model("anthropic", "claude-x", 2, 2_345, 0.0, 2),
            ],
            0,
        ))));
        for line in text.lines() {
            assert!(line.chars().count() <= 100, "too wide: {line}");
        }
    }
}

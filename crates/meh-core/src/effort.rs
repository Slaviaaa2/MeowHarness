use serde::{Deserialize, Serialize};
use std::fmt;

/// Reasoning / thinking effort level requested for model turns (`/effort`, `--effort`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    /// Let the model / provider use its own default effort.
    #[default]
    #[serde(alias = "default", alias = "none", alias = "off")]
    Auto,
    Low,
    #[serde(alias = "med")]
    Medium,
    High,
    #[serde(alias = "xhigh", alias = "extra_high", alias = "extra-high")]
    Max,
}

impl ReasoningEffort {
    pub const ALL: [Self; 5] = [Self::Auto, Self::Low, Self::Medium, Self::High, Self::Max];

    pub fn canonical_name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Max => "Max",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Auto => "Use each provider and model's default reasoning effort",
            Self::Low => "Fast, minimal reasoning for simple or routine requests",
            Self::Medium => "Balanced reasoning depth and speed for everyday coding",
            Self::High => "Deep multi-step reasoning for complex engineering tasks",
            Self::Max => "Maximum reasoning budget (Claude `max`, Codex `xhigh`)",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "default" | "none" | "off" => Some(Self::Auto),
            "low" => Some(Self::Low),
            "medium" | "med" => Some(Self::Medium),
            "high" => Some(Self::High),
            "max" | "xhigh" | "extra-high" | "extra_high" => Some(Self::Max),
            _ => None,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Low,
            2 => Self::Medium,
            3 => Self::High,
            4 => Self::Max,
            _ => Self::Auto,
        }
    }

    pub fn as_u8(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::Low => 1,
            Self::Medium => 2,
            Self::High => 3,
            Self::Max => 4,
        }
    }

    pub fn cycle_next(self) -> Self {
        match self {
            Self::Auto => Self::Low,
            Self::Low => Self::Medium,
            Self::Medium => Self::High,
            Self::High => Self::Max,
            Self::Max => Self::Auto,
        }
    }

    /// Value passed to `claude --effort <level>` (`None` when `Auto`).
    pub fn claude_cli_value(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::Max => Some("max"),
        }
    }

    /// Value passed to `codex -c model_reasoning_effort="<level>"` (`None` when `Auto`).
    pub fn codex_cli_value(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::Max => Some("xhigh"),
        }
    }

    /// Value sent in OpenAI Chat Completions / Responses `reasoning_effort` (`None` when `Auto`).
    pub fn openai_api_value(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High | Self::Max => Some("high"),
        }
    }

    /// Thinking token budget for Anthropic Messages API (`None` when `Auto`).
    pub fn anthropic_budget_tokens(self) -> Option<u32> {
        match self {
            Self::Auto => None,
            Self::Low => Some(2_048),
            Self::Medium => Some(8_192),
            Self::High => Some(16_384),
            Self::Max => Some(32_768),
        }
    }
}

impl fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.canonical_name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_round_trips_and_maps_per_provider() {
        for effort in ReasoningEffort::ALL {
            assert_eq!(
                ReasoningEffort::parse(effort.canonical_name()),
                Some(effort)
            );
            assert_eq!(ReasoningEffort::from_u8(effort.as_u8()), effort);
        }
        assert_eq!(ReasoningEffort::parse("xhigh"), Some(ReasoningEffort::Max));
        assert_eq!(
            ReasoningEffort::parse("default"),
            Some(ReasoningEffort::Auto)
        );
        assert_eq!(ReasoningEffort::parse("med"), Some(ReasoningEffort::Medium));
        assert_eq!(ReasoningEffort::parse("bogus"), None);

        assert_eq!(ReasoningEffort::Auto.claude_cli_value(), None);
        assert_eq!(ReasoningEffort::Max.claude_cli_value(), Some("max"));
        assert_eq!(ReasoningEffort::Max.codex_cli_value(), Some("xhigh"));
        assert_eq!(ReasoningEffort::High.openai_api_value(), Some("high"));
        assert_eq!(
            ReasoningEffort::High.anthropic_budget_tokens(),
            Some(16_384)
        );
    }
}

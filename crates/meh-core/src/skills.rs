use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Origin of a discovered skill or instruction markdown file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    GlobalAgents,
    GlobalClaudeCompat,
    GlobalMeh,
    ProjectCompat,
    ProjectMeh,
}

/// Parsed skill metadata (`SKILL.md` frontmatter).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillMetadata {
    pub name: String,
    pub description: String,
    pub source: SkillSource,
    pub path: PathBuf,
    pub preferred_provider: Option<String>,
    pub preferred_model: Option<String>,
}

/// Loaded markdown instruction document (`MEOW.md`, `AGENTS.md`, `CLAUDE.md`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstructionDoc {
    pub title: String,
    pub source: SkillSource,
    pub path: PathBuf,
    pub content: String,
}

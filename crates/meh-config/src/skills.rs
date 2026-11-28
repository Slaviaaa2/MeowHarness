use crate::SkillsConfig;
use meh_core::{InstructionDoc, SkillMetadata, SkillSource};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A skill's metadata and the Markdown that follows its YAML frontmatter.
#[derive(Debug, Clone)]
pub struct SkillDocument {
    pub metadata: SkillMetadata,
    pub allowed_tools: Vec<String>,
    pub body: String,
}

/// A custom slash command defined by a Markdown file.
#[derive(Debug, Clone)]
pub struct CustomCommandDef {
    /// Command name without the leading slash, taken from the Markdown filename.
    pub name: String,
    pub description: String,
    pub preferred_provider: Option<String>,
    pub preferred_model: Option<String>,
    pub allowed_tools: Vec<String>,
    pub source: SkillSource,
    pub path: PathBuf,
    pub body: String,
}

/// Discovered skills, custom commands, and instruction documents.
#[derive(Debug, Default)]
pub struct SkillRegistry {
    pub skills: BTreeMap<String, SkillDocument>,
    pub commands: BTreeMap<String, CustomCommandDef>,
    pub instruction_docs: Vec<InstructionDoc>,
}

impl SkillRegistry {
    pub fn discover(project_root: Option<&Path>, config: &SkillsConfig) -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        Self::discover_from(&home, project_root, config)
    }

    /// Discover from an explicit home directory. Later sources replace matching names.
    pub fn discover_from(home: &Path, project_root: Option<&Path>, config: &SkillsConfig) -> Self {
        let mut registry = Self::default();
        let global_meh = home.join(".meh");
        let project_meh = project_root.map(|root| root.join(".meh"));

        if config.load_global_agents_dir {
            scan_skills_dir(
                &home.join(".agents/skills"),
                SkillSource::GlobalAgents,
                &mut registry.skills,
            );
        }
        if config.load_compat_files {
            scan_skills_dir(
                &home.join(".claude/skills"),
                SkillSource::GlobalClaudeCompat,
                &mut registry.skills,
            );
        }
        if config.load_global_meh_dir {
            registry.scan_meh_dir(&global_meh, SkillSource::GlobalMeh);
        }
        if let Some(dir) = project_meh.filter(|_| config.load_project_meh_dir) {
            registry.scan_meh_dir(&dir, SkillSource::ProjectMeh);
        }
        registry.instruction_docs = collect_instruction_docs(
            config.load_global_meh_dir.then_some(global_meh.as_path()),
            project_root,
            config.load_compat_files,
            config.load_project_meh_dir,
        );
        registry
    }

    fn scan_meh_dir(&mut self, dir: &Path, source: SkillSource) {
        scan_skills_dir(&dir.join("skills"), source, &mut self.skills);
        for path in sorted_entries(&dir.join("commands")) {
            if path.extension().and_then(|extension| extension.to_str()) != Some("md") {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Some(command) = CustomCommandDef::parse(&raw, source, &path) {
                    self.commands.insert(command.name.clone(), command);
                }
            }
        }
    }
}

/// Discover skill metadata from the supplied `.agents`, global Meow, and project roots.
pub fn discover_skills(
    global_agents_dir: Option<&Path>,
    global_meh_dir: Option<&Path>,
    project_root: Option<&Path>,
) -> Vec<SkillMetadata> {
    let mut skills = BTreeMap::new();
    if let Some(dir) = global_agents_dir {
        scan_skills_dir(&dir.join("skills"), SkillSource::GlobalAgents, &mut skills);
    }
    if let Some(dir) = global_meh_dir {
        scan_skills_dir(&dir.join("skills"), SkillSource::GlobalMeh, &mut skills);
    }
    if let Some(root) = project_root {
        scan_skills_dir(
            &root.join(".meh/skills"),
            SkillSource::ProjectMeh,
            &mut skills,
        );
    }
    skills.into_values().map(|skill| skill.metadata).collect()
}

/// Discover `MEOW.md`, `AGENTS.md`, and `CLAUDE.md` documents in precedence order.
pub fn discover_instruction_docs(
    global_meh_dir: Option<&Path>,
    project_root: Option<&Path>,
) -> Vec<InstructionDoc> {
    collect_instruction_docs(global_meh_dir, project_root, true, true)
}

fn collect_instruction_docs(
    global_meh_dir: Option<&Path>,
    project_root: Option<&Path>,
    load_compat_files: bool,
    load_project_meh_dir: bool,
) -> Vec<InstructionDoc> {
    let mut docs = Vec::new();
    if let Some(dir) = global_meh_dir {
        try_push_doc(
            &dir.join("MEOW.md"),
            "Global MEOW.md",
            SkillSource::GlobalMeh,
            &mut docs,
        );
    }
    if let Some(root) = project_root {
        if load_compat_files {
            for (filename, title) in [
                ("AGENTS.md", "Project AGENTS.md"),
                ("CLAUDE.md", "Project CLAUDE.md"),
            ] {
                try_push_doc(
                    &root.join(filename),
                    title,
                    SkillSource::ProjectCompat,
                    &mut docs,
                );
            }
        }
        if load_project_meh_dir {
            try_push_doc(
                &root.join(".meh/MEOW.md"),
                "Project .meh/MEOW.md",
                SkillSource::ProjectMeh,
                &mut docs,
            );
        }
    }
    docs
}

fn try_push_doc(path: &Path, title: &str, source: SkillSource, out: &mut Vec<InstructionDoc>) {
    if let Ok(content) = std::fs::read_to_string(path) {
        out.push(InstructionDoc {
            title: title.to_string(),
            source,
            path: path.to_path_buf(),
            content,
        });
    }
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort_unstable();
    paths
}

fn scan_skills_dir(dir: &Path, source: SkillSource, out: &mut BTreeMap<String, SkillDocument>) {
    for entry in sorted_entries(dir) {
        let path = entry.join("SKILL.md");
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Some(skill) = SkillDocument::parse(&raw, source, &path) {
                out.insert(skill.metadata.name.clone(), skill);
            }
        }
    }
}

/// Parse skill metadata from YAML frontmatter.
pub fn parse_skill_frontmatter(
    raw: &str,
    source: SkillSource,
    path: &Path,
) -> Option<SkillMetadata> {
    let (frontmatter, _) = parse_markdown(raw)?;
    frontmatter?.into_skill_metadata(source, path)
}

impl SkillDocument {
    pub fn parse(raw: &str, source: SkillSource, path: &Path) -> Option<Self> {
        let (frontmatter, body) = parse_markdown(raw)?;
        let mut frontmatter = frontmatter?;
        let allowed_tools = std::mem::take(&mut frontmatter.allowed_tools).into_names();
        Some(Self {
            metadata: frontmatter.into_skill_metadata(source, path)?,
            allowed_tools,
            body: body.to_owned(),
        })
    }
}

impl CustomCommandDef {
    pub fn parse(raw: &str, source: SkillSource, path: &Path) -> Option<Self> {
        let (frontmatter, body) = parse_markdown(raw)?;
        let frontmatter = frontmatter.unwrap_or_default();
        let name = path.file_stem()?.to_str()?;
        Some(Self {
            name: name.to_owned(),
            description: frontmatter.description,
            preferred_provider: frontmatter.preferred_provider,
            preferred_model: frontmatter.preferred_model,
            allowed_tools: frontmatter.allowed_tools.into_names(),
            source,
            path: path.to_path_buf(),
            body: body.to_owned(),
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Frontmatter {
    name: Option<String>,
    description: String,
    preferred_provider: Option<String>,
    preferred_model: Option<String>,
    #[serde(alias = "allowed-tools")]
    allowed_tools: AllowedTools,
}

impl Frontmatter {
    fn into_skill_metadata(self, source: SkillSource, path: &Path) -> Option<SkillMetadata> {
        let name = self.name?.trim().to_owned();
        if name.is_empty() {
            return None;
        }
        Some(SkillMetadata {
            name,
            description: self.description,
            source,
            path: path.to_path_buf(),
            preferred_provider: self.preferred_provider,
            preferred_model: self.preferred_model,
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(untagged)]
enum AllowedTools {
    #[default]
    None,
    List(Vec<String>),
    CommaSeparated(String),
}

impl AllowedTools {
    fn into_names(self) -> Vec<String> {
        match self {
            Self::None => Vec::new(),
            Self::List(names) => names,
            Self::CommaSeparated(names) => names
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }
}

/// Return the optional YAML header and the body with its original line endings.
/// A present but malformed or unclosed header rejects the document.
fn parse_markdown(raw: &str) -> Option<(Option<Frontmatter>, &str)> {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let header = content.trim_start();
    let mut lines = header.split_inclusive('\n');
    let Some(opening) = lines.next().filter(|line| line.trim_end() == "---") else {
        return Some((None, content));
    };

    let yaml_start = opening.len();
    let mut offset = yaml_start;
    for line in lines {
        if line.trim_end() == "---" {
            let yaml = &header[yaml_start..offset];
            let frontmatter = if yaml.trim().is_empty() {
                Frontmatter::default()
            } else {
                serde_saphyr::from_str(yaml).ok()?
            };
            return Some((Some(frontmatter), &header[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn parses_yaml_and_preserves_markdown_body() {
        let raw = concat!(
            "\u{feff}---\r\n",
            "name: example\r\n",
            "description: >-\r\n",
            "  A skill with: punctuation\r\n",
            "  and multiline text.\r\n",
            "preferred_provider: 'claude-cli' # inline comment\r\n",
            "preferred_model: \"model:variant\"\r\n",
            "allowed_tools: [Read, 'Bash(git status)']\r\n",
            "ignored: {a: true}\r\n",
            "---\r\n",
            "\r\n# Body\r\n---\r\nText\r\n",
        );
        let path = Path::new("example/SKILL.md");
        let document = SkillDocument::parse(raw, SkillSource::ProjectMeh, path).unwrap();
        let metadata = parse_skill_frontmatter(raw, SkillSource::ProjectMeh, path).unwrap();
        assert_eq!(document.body, "\r\n# Body\r\n---\r\nText\r\n");
        assert_eq!(document.allowed_tools, ["Read", "Bash(git status)"]);
        assert_eq!(
            metadata.description,
            "A skill with: punctuation and multiline text."
        );
        assert_eq!(metadata.name, "example");
        assert_eq!(metadata.preferred_provider.as_deref(), Some("claude-cli"));
        assert_eq!(metadata.preferred_model.as_deref(), Some("model:variant"));
        assert_eq!(metadata.path, path);
        assert_eq!(metadata.source, SkillSource::ProjectMeh);
    }

    #[test]
    fn rejects_malformed_or_unnamed_skills() {
        for raw in [
            "# Body",
            "----\nname: example\n---",
            "---\nname: example\n---not-a-delimiter",
            "---\nname: [broken\n---",
            "---\nname: ' '\n---",
            "---\ndescription: Missing name\n---",
        ] {
            assert!(
                SkillDocument::parse(raw, SkillSource::GlobalMeh, Path::new("SKILL.md")).is_none()
            );
        }
    }

    #[test]
    fn discovers_and_overrides_skills_commands_and_instruction_docs() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let project = temp.path().join("project");
        for (root, relative, name, body) in [
            (&home, ".agents/skills/shared/SKILL.md", "shared", "agents"),
            (
                &home,
                ".agents/skills/only/SKILL.md",
                "agents-only",
                "agents",
            ),
            (&home, ".claude/skills/shared/SKILL.md", "shared", "claude"),
            (
                &home,
                ".claude/skills/only/SKILL.md",
                "claude-only",
                "claude",
            ),
            (&home, ".meh/skills/shared/SKILL.md", "shared", "global"),
            (&home, ".meh/skills/only/SKILL.md", "meh-only", "global"),
            (
                &project,
                ".meh/skills/renamed/SKILL.md",
                "shared",
                "project",
            ),
        ] {
            write(root, relative, &format!("---\nname: {name}\n---\n{body}"));
        }

        write(&home, ".meh/commands/build.md", "Global command");
        write(&home, ".meh/commands/global.md", "Global only command");
        write(
            &project,
            ".meh/commands/build.md",
            "---\ndescription: Build the project\nallowed-tools: Read, Write\n---\nProject command",
        );
        write(&project, ".meh/commands/broken.md", "---\nbroken: [\n---\n");
        write(
            &project,
            ".meh/commands/ignored.txt",
            "Not a Markdown command",
        );
        write(&home, ".meh/MEOW.md", "global instructions");
        write(&project, "AGENTS.md", "agents instructions");
        write(&project, "CLAUDE.md", "claude instructions");
        write(&project, ".meh/MEOW.md", "project instructions");

        let mut config = SkillsConfig::default();
        let registry = SkillRegistry::discover_from(&home, Some(&project), &config);
        assert_eq!(registry.skills.len(), 4);
        assert_eq!(registry.skills["shared"].body, "project");
        assert_eq!(
            registry.skills["claude-only"].metadata.source,
            SkillSource::GlobalClaudeCompat
        );
        assert_eq!(
            registry.skills["agents-only"].metadata.source,
            SkillSource::GlobalAgents
        );
        assert_eq!(
            registry.skills["meh-only"].metadata.source,
            SkillSource::GlobalMeh
        );
        assert_eq!(registry.commands.len(), 2);
        assert_eq!(registry.commands["build"].source, SkillSource::ProjectMeh);
        assert_eq!(registry.commands["build"].description, "Build the project");
        assert_eq!(registry.commands["build"].allowed_tools, ["Read", "Write"]);
        assert_eq!(registry.commands["build"].body, "Project command");
        assert_eq!(registry.commands["global"].body, "Global only command");
        let docs: Vec<_> = registry
            .instruction_docs
            .iter()
            .map(|doc| doc.content.as_str())
            .collect();
        assert_eq!(
            docs,
            [
                "global instructions",
                "agents instructions",
                "claude instructions",
                "project instructions"
            ]
        );

        config.load_project_meh_dir = false;
        let registry = SkillRegistry::discover_from(&home, Some(&project), &config);
        assert_eq!(registry.skills["shared"].body, "global");
        assert_eq!(registry.commands["build"].body, "Global command");
        assert_eq!(registry.instruction_docs.len(), 3);

        config.load_global_meh_dir = false;
        let registry = SkillRegistry::discover_from(&home, Some(&project), &config);
        assert_eq!(registry.skills["shared"].body, "claude");
        assert!(registry.commands.is_empty());
        assert_eq!(registry.instruction_docs.len(), 2);

        config.load_compat_files = false;
        let registry = SkillRegistry::discover_from(&home, Some(&project), &config);
        assert_eq!(registry.skills["shared"].body, "agents");
        assert!(!registry.skills.contains_key("claude-only"));
        assert!(registry.instruction_docs.is_empty());

        config.load_global_agents_dir = false;
        let registry = SkillRegistry::discover_from(&home, Some(&project), &config);
        assert!(registry.skills.is_empty());
        assert!(registry.commands.is_empty());
        assert!(registry.instruction_docs.is_empty());

        let legacy = discover_skills(
            Some(&home.join(".agents")),
            Some(&home.join(".meh")),
            Some(&project),
        );
        assert_eq!(legacy.len(), 3);
        assert_eq!(
            legacy
                .iter()
                .find(|skill| skill.name == "shared")
                .unwrap()
                .source,
            SkillSource::ProjectMeh
        );
        assert_eq!(
            discover_instruction_docs(Some(&home.join(".meh")), Some(&project)).len(),
            4
        );
    }
}

impl SkillRegistry {
    /// Build the base instruction context. Skill bodies are intentionally loaded
    /// separately on invocation; only their metadata is advertised here.
    pub fn system_context(&self) -> String {
        let mut sections = Vec::new();
        for doc in &self.instruction_docs {
            sections.push(format!("# {}\n\n{}", doc.title, doc.content));
        }
        if !self.skills.is_empty() {
            let mut listing = String::from("# Available skills\n\n");
            for skill in self.skills.values() {
                listing.push_str(&format!(
                    "- {}: {} (file: {})\n",
                    skill.metadata.name,
                    skill.metadata.description,
                    skill.metadata.path.display()
                ));
            }
            sections.push(listing);
        }
        sections.join("\n\n")
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;
    #[test]
    fn instructions_and_skill_metadata_exclude_skill_body() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join(".meh/skills/example")).unwrap();
        std::fs::write(root.join(".meh/MEOW.md"), "Project rules").unwrap();
        std::fs::write(
            root.join(".meh/skills/example/SKILL.md"),
            "---\nname: example\ndescription: Example skill\n---\nPrivate body for invocation\n",
        )
        .unwrap();
        let registry = SkillRegistry::discover_from(
            root,
            Some(root),
            &SkillsConfig {
                load_global_agents_dir: false,
                load_global_meh_dir: false,
                load_compat_files: false,
                load_project_meh_dir: true,
            },
        );
        let context = registry.system_context();
        assert!(context.contains("Project rules"));
        assert!(context.contains("example: Example skill"));
        assert!(!context.contains("Private body for invocation"));
    }
}

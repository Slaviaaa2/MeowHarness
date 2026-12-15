//! On-disk ACP sessions (`~/.meh/acp-sessions/<id>.json`), so a client can load or resume a
//! conversation after either side restarts.
use meh_orchestrator::tools::TodoItem;
use meh_providers::ConversationMessage;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Bumped when the record format changes incompatibly.
const RECORD_VERSION: u32 = 1;
/// `session/list` reports at most this many sessions, most recent first.
const LIST_LIMIT: usize = 100;

/// Everything needed to rebuild a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SessionRecord {
    pub version: u32,
    pub id: String,
    pub cwd: PathBuf,
    #[serde(default)]
    pub additional_roots: Vec<PathBuf>,
    #[serde(default)]
    pub title: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub provider_id: String,
    pub model: String,
    pub effort: String,
    pub mode: String,
    #[serde(default)]
    pub client_instructions: Option<String>,
    #[serde(default)]
    pub todos: Vec<TodoItem>,
    #[serde(default)]
    pub history: Vec<ConversationMessage>,
}

impl SessionRecord {
    pub fn version() -> u32 {
        RECORD_VERSION
    }
}

/// The fields `session/list` needs; the history is skipped while parsing.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct SessionHeader {
    pub id: String,
    pub cwd: PathBuf,
    #[serde(default)]
    pub additional_roots: Vec<PathBuf>,
    #[serde(default)]
    pub title: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub(super) struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn default_dir() -> PathBuf {
        meh_config::global_meh_dir().join("acp-sessions")
    }

    /// Session ids come from the client; only ids this host could have created are valid,
    /// which also keeps them from naming files outside the store.
    pub fn valid_id(id: &str) -> bool {
        !id.is_empty()
            && id.len() <= 64
            && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    }

    fn path(&self, id: &str) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(Self::valid_id(id), "invalid session id");
        Ok(self.dir.join(format!("{id}.json")))
    }

    /// Write atomically (temporary file, then rename), readable only by the user.
    pub fn save(&self, record: &SessionRecord) -> anyhow::Result<()> {
        let path = self.path(&record.id)?;
        std::fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700));
        }
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        serde_json::to_writer(&mut file, record)?;
        file.as_file().sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.persist(&path).map_err(|e| e.error)?;
        Ok(())
    }

    pub fn load(&self, id: &str) -> anyhow::Result<Option<SessionRecord>> {
        let path = self.path(id)?;
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let record: SessionRecord = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(
            record.version == RECORD_VERSION,
            "session {id} was saved by an incompatible meh version"
        );
        Ok(Some(record))
    }

    /// Stored sessions, most recently updated first, optionally only those in `cwd`.
    pub fn list(&self, cwd: Option<&Path>) -> Vec<SessionHeader> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
            .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
            .collect();
        files.sort_by_key(|f| std::cmp::Reverse(f.0));
        let mut headers = Vec::new();
        for (_, path) in files {
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Ok(header) = serde_json::from_slice::<SessionHeader>(&bytes) else {
                continue;
            };
            if cwd.is_some_and(|cwd| header.cwd != cwd) {
                continue;
            }
            headers.push(header);
            if headers.len() >= LIST_LIMIT {
                break;
            }
        }
        headers.sort_by_key(|h| std::cmp::Reverse(h.updated_at));
        headers
    }
}

/// `unix` seconds as an ISO 8601 UTC timestamp (`2026-12-15T07:31:00Z`).
pub(super) fn iso8601(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    // Howard Hinnant's `civil_from_days`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, cwd: &str, updated_at: i64) -> SessionRecord {
        SessionRecord {
            version: RECORD_VERSION,
            id: id.into(),
            cwd: cwd.into(),
            additional_roots: vec![],
            title: Some(format!("title {id}")),
            created_at: 1,
            updated_at,
            provider_id: "p".into(),
            model: "m".into(),
            effort: "auto".into(),
            mode: "default".into(),
            client_instructions: None,
            todos: vec![],
            history: vec![ConversationMessage::User { text: "hi".into() }],
        }
    }

    #[test]
    fn saves_loads_and_lists_by_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("sessions"));
        store.save(&record("a", "/w/one", 10)).unwrap();
        store.save(&record("b", "/w/two", 20)).unwrap();
        store.save(&record("c", "/w/one", 30)).unwrap();
        let loaded = store.load("a").unwrap().unwrap();
        assert_eq!(loaded.history, record("a", "/w/one", 10).history);
        assert!(store.load("missing").unwrap().is_none());
        let ids: Vec<_> = store.list(None).into_iter().map(|h| h.id).collect();
        assert_eq!(ids, ["c", "b", "a"]);
        let ids: Vec<_> = store
            .list(Some(Path::new("/w/one")))
            .into_iter()
            .map(|h| h.id)
            .collect();
        assert_eq!(ids, ["c", "a"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("sessions/a.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn rejects_ids_that_could_escape_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());
        for id in ["../x", "a/b", "", "a.json", &"x".repeat(65)] {
            assert!(store.load(id).is_err(), "{id}");
        }
    }

    #[test]
    fn formats_utc_timestamps() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_797_319_860), "2026-12-15T07:31:00Z");
    }
}

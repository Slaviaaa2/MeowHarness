//! Durable goal state in SQLite and a project-local JSON snapshot.
use meh_core::{GoalState, MehError, Result};
use meh_storage::SqliteHistoryStore;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub struct GoalStore {
    database: SqliteHistoryStore,
    directory: PathBuf,
}
impl GoalStore {
    pub fn new(database: SqliteHistoryStore, project_root: impl AsRef<Path>) -> Self {
        Self {
            database,
            directory: project_root.as_ref().join(".meh/goals"),
        }
    }
    pub fn save(&self, session_id: &str, goal: &GoalState) -> Result<()> {
        fs::create_dir_all(&self.directory)?;
        let data = serde_json::to_vec_pretty(goal).map_err(|e| MehError::Storage(e.to_string()))?;
        let temporary = self
            .directory
            .join(format!(".{}.{}.tmp", goal.id, uuid::Uuid::new_v4()));
        fs::write(&temporary, data)?;
        if let Err(error) = self.database.upsert_goal(session_id, goal) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        fs::rename(&temporary, self.directory.join(format!("{}.json", goal.id)))?;
        Ok(())
    }
    /// Hold an exclusive lock for the full duration of a goal run.
    pub fn lock(&self, id: uuid::Uuid) -> Result<fs::File> {
        fs::create_dir_all(&self.directory)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.directory.join(format!(".{id}.lock")))?;
        file.try_lock().map_err(|e| {
            MehError::Storage(format!(
                "goal is already running or its lock is unavailable: {e}"
            ))
        })?;
        Ok(file)
    }
    /// Only resume goals that have a snapshot in the current project.
    pub fn get_for_project(&self, id: uuid::Uuid) -> Result<Option<GoalState>> {
        let snapshot = self.directory.join(format!("{id}.json"));
        let bytes = match fs::read(snapshot) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let local: GoalState = serde_json::from_slice(&bytes)
            .map_err(|e| MehError::Storage(format!("invalid project goal snapshot: {e}")))?;
        if local.id != id {
            return Err(MehError::Storage(
                "project goal snapshot ID mismatch".into(),
            ));
        }
        self.database.get_goal(id)
    }
    pub fn session_id(&self, id: uuid::Uuid) -> Result<Option<String>> {
        self.database.goal_session_id(id)
    }
    pub fn get(&self, id: uuid::Uuid) -> Result<Option<GoalState>> {
        self.database.get_goal(id)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resume_requires_project_snapshot_and_exclusive_lock() {
        let root = tempfile_dir();
        let other = tempfile_dir();
        let db_path = root.join("db.sqlite");
        let store = GoalStore::new(SqliteHistoryStore::open(&db_path).unwrap(), &root);
        let other_store = GoalStore::new(SqliteHistoryStore::open(&db_path).unwrap(), &other);
        let goal = GoalState::new("preserve", 10);
        let guard = store.lock(goal.id).unwrap();
        assert!(store.lock(goal.id).is_err());
        store.save("original-session", &goal).unwrap();
        assert!(other_store.get_for_project(goal.id).unwrap().is_none());
        assert_eq!(
            store.get_for_project(goal.id).unwrap().unwrap().objective,
            "preserve"
        );
        assert_eq!(
            store.session_id(goal.id).unwrap().as_deref(),
            Some("original-session")
        );
        drop(guard);
        // A concurrently forked test child (e.g. a shell tool test) can briefly hold an
        // inherited copy of the lock fd until it execs, so allow a short grace period.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while store.lock(goal.id).is_err() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(store.lock(goal.id).is_ok());
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(other).unwrap();
    }
    fn tempfile_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!("meh-goal-resume-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        path
    }
    #[test]
    fn saves_database_and_project_snapshot() {
        let root = std::env::temp_dir().join(format!("meh-goals-{}", uuid::Uuid::new_v4()));
        let store = GoalStore::new(SqliteHistoryStore::open_in_memory().unwrap(), &root);
        let goal = GoalState::new("objective", 1);
        store.save("session", &goal).unwrap();
        assert_eq!(store.get(goal.id).unwrap().unwrap().objective, "objective");
        let saved: GoalState = serde_json::from_slice(
            &fs::read(root.join(".meh/goals").join(format!("{}.json", goal.id))).unwrap(),
        )
        .unwrap();
        assert_eq!(saved.id, goal.id);
        fs::remove_dir_all(root).unwrap();
    }
}

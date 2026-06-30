use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use agent_terminal_core::error::ApiError;
use agent_terminal_core::snapshot::ScreenState;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedSnapshotRecord {
    pub session_id: String,
    pub session_name: Option<String>,
    pub workspace_root: String,
    pub anchor_cwd: String,
    pub captured_at: DateTime<Utc>,
    pub content_hash: Option<u64>,
    pub snapshot: ScreenState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSnapshotRef {
    pub path: PathBuf,
    pub captured_at: DateTime<Utc>,
    pub content_hash: Option<u64>,
    pub deduped: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadedSnapshot {
    pub path: PathBuf,
    pub record: SavedSnapshotRecord,
}

pub struct SnapshotHistory {
    root: PathBuf,
    retention: usize,
}

impl SnapshotHistory {
    pub fn new(root: PathBuf, retention: usize) -> Self {
        Self { root, retention }
    }

    pub fn save(&self, record: SavedSnapshotRecord) -> Result<SavedSnapshotRef, ApiError> {
        fs::create_dir_all(&self.root).map_err(|error| {
            ApiError::command_failed_with_suggestion(
                format!(
                    "Failed to create snapshot history directory '{}': {}",
                    self.root.display(),
                    error
                ),
                "Check workspace permissions or choose a writable --workspace directory",
            )
        })?;

        let session_dir = self.session_dir_for(&record.session_id, record.session_name.as_deref());
        fs::create_dir_all(&session_dir).map_err(|error| {
            ApiError::command_failed_with_suggestion(
                format!(
                    "Failed to create session snapshot directory '{}': {}",
                    session_dir.display(),
                    error
                ),
                "Check workspace permissions or choose a writable --workspace directory",
            )
        })?;

        if let Some(existing) = self.latest_for_session_dir(&session_dir)? {
            if let (Some(existing_hash), Some(record_hash)) =
                (existing.content_hash, record.content_hash)
            {
                if existing_hash == record_hash {
                    return Ok(SavedSnapshotRef {
                        path: existing.path,
                        captured_at: existing.captured_at,
                        content_hash: existing.content_hash,
                        deduped: true,
                    });
                }
            }
        }

        let filename = format!(
            "{}-{}.json",
            record.captured_at.format("%Y%m%dT%H%M%S%.fZ"),
            record.snapshot.snapshot_id
        );
        let path = session_dir.join(filename);
        let json = serde_json::to_vec_pretty(&record).map_err(|error| {
            ApiError::internal(format!("Failed to serialize snapshot record: {}", error))
        })?;
        fs::write(&path, json).map_err(|error| {
            ApiError::command_failed_with_suggestion(
                format!(
                    "Failed to write snapshot history file '{}': {}",
                    path.display(),
                    error
                ),
                "Check workspace permissions or choose a writable --workspace directory",
            )
        })?;

        self.prune_oldest(&session_dir)?;

        Ok(SavedSnapshotRef {
            path,
            captured_at: record.captured_at,
            content_hash: record.content_hash,
            deduped: false,
        })
    }

    fn session_dir_for(&self, session_id: &str, session_name: Option<&str>) -> PathBuf {
        let session_key = session_name.unwrap_or(session_id);
        self.root.join(history_session_dir_name(session_key))
    }

    pub fn latest_for_session(
        &self,
        session_key: &str,
    ) -> Result<Option<LoadedSnapshot>, ApiError> {
        let session_dir = self.root.join(history_session_dir_name(session_key));
        self.nth_latest_for_session_dir(&session_dir, 0)
    }

    pub fn load_file(&self, path: &Path) -> Result<LoadedSnapshot, ApiError> {
        let bytes =
            fs::read(path).map_err(|error| {
                ApiError::invalid_input_with_suggestion(
                format!("Snapshot file '{}' could not be read: {}", path.display(), error),
                "Provide a valid snapshot JSON file produced by agent-terminal snapshot history",
            )
            })?;
        let record: SavedSnapshotRecord = serde_json::from_slice(&bytes).map_err(|error| {
            ApiError::invalid_input_with_suggestion(
                format!(
                    "Snapshot file '{}' is not valid snapshot history JSON: {}",
                    path.display(),
                    error
                ),
                "Use a saved snapshot JSON file produced by agent-terminal",
            )
        })?;

        Ok(LoadedSnapshot {
            path: path.to_path_buf(),
            record,
        })
    }

    fn latest_for_session_dir(
        &self,
        session_dir: &Path,
    ) -> Result<Option<SavedSnapshotRef>, ApiError> {
        let Some(path) = self.nth_latest_path_for_session_dir(session_dir, 0)? else {
            return Ok(None);
        };
        let record = self.read_record(&path)?;

        Ok(Some(SavedSnapshotRef {
            path,
            captured_at: record.captured_at,
            content_hash: record.content_hash,
            deduped: false,
        }))
    }

    fn nth_latest_for_session_dir(
        &self,
        session_dir: &Path,
        nth: usize,
    ) -> Result<Option<LoadedSnapshot>, ApiError> {
        let Some(path) = self.nth_latest_path_for_session_dir(session_dir, nth)? else {
            return Ok(None);
        };
        let record = self.read_record(&path)?;
        Ok(Some(LoadedSnapshot { path, record }))
    }

    fn nth_latest_path_for_session_dir(
        &self,
        session_dir: &Path,
        nth: usize,
    ) -> Result<Option<PathBuf>, ApiError> {
        if !session_dir.exists() {
            return Ok(None);
        }

        let mut entries: Vec<PathBuf> = fs::read_dir(session_dir)
            .map_err(|error| {
                ApiError::internal(format!("Failed to read session history dir: {}", error))
            })?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        entries.sort();

        if entries.len() <= nth {
            return Ok(None);
        }

        Ok(entries.into_iter().rev().nth(nth))
    }

    fn prune_oldest(&self, session_dir: &Path) -> Result<(), ApiError> {
        let mut entries: Vec<PathBuf> = fs::read_dir(session_dir)
            .map_err(|error| {
                ApiError::internal(format!("Failed to read session history dir: {}", error))
            })?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        if entries.len() <= self.retention {
            return Ok(());
        }

        entries.sort();
        let prune_count = entries.len().saturating_sub(self.retention);
        for old_path in entries.into_iter().take(prune_count) {
            fs::remove_file(&old_path).map_err(|error| {
                ApiError::internal(format!(
                    "Failed to prune snapshot history file '{}': {}",
                    old_path.display(),
                    error
                ))
            })?;
        }

        Ok(())
    }

    fn read_record(&self, path: &Path) -> Result<SavedSnapshotRecord, ApiError> {
        let bytes = fs::read(path).map_err(|error| {
            ApiError::internal(format!(
                "Failed to read snapshot history file '{}': {}",
                path.display(),
                error
            ))
        })?;
        serde_json::from_slice(&bytes).map_err(|error| {
            ApiError::internal(format!(
                "Failed to deserialize snapshot history file '{}': {}",
                path.display(),
                error
            ))
        })
    }
}

pub(crate) fn history_session_dir_name(session_key: &str) -> String {
    let mut encoded = String::with_capacity(session_key.len() * 3 + 2);
    encoded.push_str("s_");
    for byte in session_key.bytes() {
        encoded.push_str(&format!("{:02x}_", byte));
    }
    encoded.pop();
    encoded
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use tempfile::tempdir;

    use super::*;

    fn record_for(
        session_id: &str,
        session_name: Option<&str>,
        root: &std::path::Path,
        snapshot_id: u64,
        text: &str,
        content_hash: Option<u64>,
    ) -> SavedSnapshotRecord {
        SavedSnapshotRecord {
            session_id: session_id.to_string(),
            session_name: session_name.map(str::to_string),
            workspace_root: root.display().to_string(),
            anchor_cwd: root.display().to_string(),
            captured_at: Utc::now(),
            content_hash,
            snapshot: agent_terminal_core::snapshot::ScreenState {
                snapshot_id,
                size: agent_terminal_core::snapshot::TerminalSize { cols: 80, rows: 24 },
                term: "xterm-256color".to_string(),
                cursor: agent_terminal_core::snapshot::CursorState {
                    row: 0,
                    col: 0,
                    visible: true,
                },
                rows: Some(vec![agent_terminal_core::snapshot::RowEntry {
                    r: 0,
                    t: text.to_string(),
                    spans: vec![],
                }]),
                text: None,
                elements: Some(vec![]),
                content_hash,
                style_map: None,
                color_map: None,
            },
        }
    }

    #[test]
    fn latest_hash_match_skips_duplicate_write() {
        let temp = tempdir().expect("tempdir");
        let store = SnapshotHistory::new(temp.path().to_path_buf(), 100);
        let record = record_for("editor", Some("editor"), temp.path(), 1, "same", Some(42));

        let first = store
            .save(record.clone())
            .expect("first save should succeed");
        let second = store.save(record).expect("second save should succeed");

        assert_eq!(first.path, second.path);
        assert!(second.deduped);
    }

    #[test]
    fn missing_hash_does_not_dedupe_changed_snapshots() {
        let temp = tempdir().expect("tempdir");
        let store = SnapshotHistory::new(temp.path().to_path_buf(), 100);

        let first = store
            .save(record_for(
                "editor",
                Some("editor"),
                temp.path(),
                1,
                "first",
                None,
            ))
            .expect("first save should succeed");
        let second = store
            .save(record_for(
                "editor",
                Some("editor"),
                temp.path(),
                2,
                "second",
                None,
            ))
            .expect("second save should succeed");

        assert_ne!(first.path, second.path);
        assert!(!second.deduped);
    }

    #[test]
    fn invalid_session_name_does_not_alias_default_history_directory() {
        let temp = tempdir().expect("tempdir");
        let store = SnapshotHistory::new(temp.path().to_path_buf(), 100);

        store
            .save(record_for(
                "default-id",
                Some("default"),
                temp.path(),
                1,
                "default",
                Some(1),
            ))
            .expect("default save should succeed");
        store
            .save(record_for(
                "invalid-id",
                Some("../bad session"),
                temp.path(),
                2,
                "invalid",
                Some(2),
            ))
            .expect("invalid-name save should succeed");

        let default_dir = store.session_dir_for("default-id", Some("default"));
        let invalid_dir = store.session_dir_for("invalid-id", Some("../bad session"));

        assert_ne!(default_dir, invalid_dir);
        assert_eq!(
            std::fs::read_dir(&default_dir)
                .expect("read default dir")
                .count(),
            1
        );
        assert_eq!(
            std::fs::read_dir(&invalid_dir)
                .expect("read invalid dir")
                .count(),
            1
        );
    }

    #[test]
    fn history_session_dir_name_is_collision_free_for_literal_and_encoded_like_values() {
        let literal = history_session_dir_name("_2e");
        let encoded = history_session_dir_name(".");

        assert_ne!(literal, encoded);
    }
}

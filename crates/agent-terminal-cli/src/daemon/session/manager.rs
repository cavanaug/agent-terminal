//! [`SessionManager`]: owns every session, names them and resolves
//! identifiers.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use agent_terminal_core::error::ApiError;
use agent_terminal_core::protocol::SessionInfo;

use super::actor::lock;
use super::lifecycle::EXITED_SESSION_TTL;
use super::{Session, SessionId, SpawnOptions};

/// Maximum number of sessions (running + exited) to prevent resource exhaustion.
const MAX_SESSIONS: usize = 100;

/// Name given to a session spawned without `--name` while it is free.
pub const DEFAULT_SESSION_NAME: &str = "default";

/// Maximum length of a session name.
const MAX_SESSION_NAME_LEN: usize = 64;

/// Session names: `[A-Za-z0-9_-]{1,64}`, not starting with `-`.
pub fn validate_session_name(name: &str) -> Result<(), ApiError> {
    let valid = !name.is_empty()
        && name.len() <= MAX_SESSION_NAME_LEN
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid {
        Ok(())
    } else {
        Err(ApiError::invalid_input_with_suggestion(
            format!("Invalid session name '{name}'"),
            "Use 1-64 characters from A-Z a-z 0-9 _ - (not starting with '-')",
        ))
    }
}

/// `default` if free, else the first free `sN` (N = 1, 2, …).
pub(super) fn default_session_name(taken: impl Fn(&str) -> bool) -> String {
    if !taken(DEFAULT_SESSION_NAME) {
        return DEFAULT_SESSION_NAME.to_string();
    }
    (1..)
        .map(|n| format!("s{n}"))
        .find(|name| !taken(name))
        .expect("an unbounded range always has a free name")
}

/// Releases a name claimed by [`SessionManager::reserve_name`].
struct Reservation<'a> {
    manager: &'a SessionManager,
    name: String,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        lock(&self.manager.reserved).remove(&self.name);
    }
}

/// Owns all sessions.
pub struct SessionManager {
    pub(super) sessions: RwLock<HashMap<SessionId, Arc<Session>>>,
    /// Names claimed by spawns in progress.
    pub(super) reserved: Mutex<std::collections::HashSet<String>>,
    /// Global snapshot counter for unique snapshot IDs.
    snapshot_counter: AtomicU64,
    pub(super) exited_ttl: Duration,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            reserved: Mutex::new(std::collections::HashSet::new()),
            snapshot_counter: AtomicU64::new(1),
            exited_ttl: EXITED_SESSION_TTL,
        }
    }

    pub(super) fn read_map(
        &self,
    ) -> std::sync::RwLockReadGuard<'_, HashMap<SessionId, Arc<Session>>> {
        self.sessions
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn write_map(
        &self,
    ) -> std::sync::RwLockWriteGuard<'_, HashMap<SessionId, Arc<Session>>> {
        self.sessions
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn all(&self) -> Vec<Arc<Session>> {
        self.read_map().values().cloned().collect()
    }

    /// Get the next snapshot ID (incrementing counter).
    pub fn next_snapshot_id(&self) -> u64 {
        self.snapshot_counter.fetch_add(1, Ordering::Relaxed)
    }

    /// Spawn a new session. Fails if the session limit is reached, the name
    /// is invalid or taken (by a running or exited session), or the spawn
    /// fails. Without a name the session is called `default` if that is
    /// free, else the first free of `s1`, `s2`, …
    pub async fn create_session(&self, opts: SpawnOptions) -> Result<SessionId, ApiError> {
        let mut opts = opts;
        if let Some(name) = &opts.name {
            validate_session_name(name)?;
        }
        let name = self.reserve_name(opts.name.take())?;
        let _reservation = Reservation {
            manager: self,
            name: name.clone(),
        };
        opts.name = Some(name);

        let id = SessionId::new();
        let spawn_id = id.clone();
        let session = tokio::task::spawn_blocking(move || Session::spawn(spawn_id, opts))
            .await
            .map_err(|e| ApiError::internal(format!("spawn task failed: {e}")))??;

        self.write_map().insert(id.clone(), session);
        Ok(id)
    }

    /// Check the session limit and claim a name (the requested one, or the
    /// next default name) until the spawn completes.
    fn reserve_name(&self, requested: Option<String>) -> Result<String, ApiError> {
        let map = self.read_map();
        let mut reserved = lock(&self.reserved);
        if map.len() + reserved.len() >= MAX_SESSIONS {
            return Err(ApiError::session_limit_reached(MAX_SESSIONS));
        }
        let holder = |name: &str| map.values().find(|s| s.name.as_deref() == Some(name));
        let taken = |name: &str| holder(name).is_some() || reserved.contains(name);
        let name = match requested {
            Some(name) => {
                if map.contains_key(&SessionId::from(name.as_str())) {
                    return Err(ApiError::invalid_input_with_suggestion(
                        format!("Session name '{name}' is the id of another session"),
                        "Choose a different --name",
                    ));
                }
                if let Some(existing) = holder(&name) {
                    return Err(ApiError::duplicate_session(&name, !existing.is_running()));
                }
                if reserved.contains(&name) {
                    return Err(ApiError::duplicate_session(&name, false));
                }
                name
            }
            None => default_session_name(taken),
        };
        reserved.insert(name.clone());
        Ok(name)
    }

    /// Look up a session by id.
    pub fn get(&self, id: &SessionId) -> Result<Arc<Session>, ApiError> {
        self.read_map()
            .get(id)
            .cloned()
            .ok_or_else(|| ApiError::session_not_found(&id.0))
    }

    /// Resolve a session by id or name.
    ///
    /// Without an identifier: the session named `default` if it exists, else
    /// the only session if exactly one exists, else `NO_SESSION` (none) or
    /// `AMBIGUOUS_SESSION` (several).
    pub fn resolve(&self, identifier: Option<&str>) -> Result<Arc<Session>, ApiError> {
        let map = self.read_map();
        let by_name = |name: &str| map.values().find(|s| s.name.as_deref() == Some(name));
        match identifier {
            Some(wanted) => map
                .get(&SessionId::from(wanted))
                .or_else(|| by_name(wanted))
                .cloned()
                .ok_or_else(|| ApiError::session_not_found(wanted)),
            None => {
                if let Some(session) = by_name(DEFAULT_SESSION_NAME) {
                    return Ok(session.clone());
                }
                let mut all = map.values();
                match (all.next(), all.next()) {
                    (None, _) => Err(ApiError::no_session()),
                    (Some(only), None) => Ok(only.clone()),
                    _ => {
                        let mut names: Vec<String> =
                            map.values().map(|s| s.display_name().to_string()).collect();
                        names.sort();
                        Err(ApiError::ambiguous_session(&names))
                    }
                }
            }
        }
    }

    /// Resolve to a session id (see [`SessionManager::resolve`]).
    pub fn resolve_id(&self, identifier: Option<&str>) -> Result<SessionId, ApiError> {
        self.resolve(identifier).map(|s| s.id.clone())
    }

    /// Info for every session (running and exited).
    pub fn list_sessions(&self) -> Vec<SessionInfo> {
        self.all().iter().map(|s| s.info()).collect()
    }

    /// (total sessions, running sessions).
    pub fn counts(&self) -> (usize, usize) {
        let all = self.all();
        let running = all.iter().filter(|s| s.is_running()).count();
        (all.len(), running)
    }
}

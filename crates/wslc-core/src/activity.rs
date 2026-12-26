use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use wslc_driver::{EngineEvent, SessionTarget};

use crate::error::CoreError;
use crate::paths::{AppPaths, atomic_write_str};

/// Maximum number of activity entries retained in memory and on disk.
pub const MAX_ACTIVITY_ENTRIES: usize = 500;

/// Allowlist of non-secret attribute keys preserved for `exec_*` events.
const EXEC_SAFE_ATTR_KEYS: &[&str] = &[
    "execID",
    "exec_id",
    "name",
    "image",
    "exitCode",
    "exit_code",
    "com.wslc-gui.compose.project",
    "com.wslc-gui.compose.service",
    "com.docker.compose.project",
    "com.docker.compose.service",
];

/// Category filter applied to [`ActivityStore::query`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActivityCategory {
    #[default]
    All,
    Engine,
    Container,
    Network,
    Image,
    Volume,
}

impl ActivityCategory {
    fn matches(self, event_type: &str) -> bool {
        let lower = event_type.trim().to_ascii_lowercase();
        match self {
            Self::All => true,
            Self::Engine => matches!(
                lower.as_str(),
                "daemon" | "engine" | "system" | "session" | "plugin"
            ),
            Self::Container => lower == "container",
            Self::Network => lower == "network",
            Self::Image => lower == "image",
            Self::Volume => lower == "volume",
        }
    }
}

/// Filter parameters for querying persisted engine activity entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityFilter {
    pub category: ActivityCategory,
    pub query: String,
    pub session: Option<SessionTarget>,
}

/// Sanitized activity event persisted as one JSONL line in `activity.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityEntry {
    pub session: SessionTarget,
    #[serde(
        default,
        serialize_with = "ser_opt_datetime",
        deserialize_with = "de_opt_datetime"
    )]
    pub timestamp: Option<DateTime<Utc>>,
    pub time_unix: Option<i64>,
    pub time_nano: Option<i64>,
    pub event_type: String,
    pub action: String,
    pub actor_id: String,
    pub actor_name: Option<String>,
    pub attributes: BTreeMap<String, String>,
    pub status: Option<String>,
    pub id: Option<String>,
    pub scope: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum EventTimeKey {
    Nano(i64),
    Sec(i64),
    Rfc3339Millis(i64),
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DedupKey {
    session: SessionTarget,
    time: EventTimeKey,
    event_type: String,
    action: String,
    actor_id: String,
    sorted_attrs: Vec<(String, String)>,
}

impl ActivityEntry {
    fn from_engine_event(session: SessionTarget, ev: EngineEvent) -> Self {
        let is_exec =
            is_exec_action(&ev.action) || ev.status.as_deref().is_some_and(is_exec_action);
        let action = if is_exec {
            sanitize_exec_action(&ev.action)
        } else {
            ev.action
        };
        let attributes = if is_exec {
            sanitize_exec_attributes(ev.actor.attributes)
        } else {
            ev.actor.attributes
        };
        let status = ev.status.and_then(|s| {
            if is_exec {
                sanitize_exec_status(&s)
            } else {
                Some(s)
            }
        });
        let actor_name = attributes.get("name").cloned();

        Self {
            session,
            timestamp: ev.timestamp,
            time_unix: ev.time_unix,
            time_nano: ev.time_nano,
            event_type: ev.event_type,
            action,
            actor_id: ev.actor.id,
            actor_name,
            attributes,
            status,
            id: ev.id,
            scope: ev.scope,
        }
    }

    fn sanitize(mut self) -> Self {
        let is_exec =
            is_exec_action(&self.action) || self.status.as_deref().is_some_and(is_exec_action);
        if is_exec {
            self.action = sanitize_exec_action(&self.action);
            self.attributes = sanitize_exec_attributes(self.attributes);
            self.status = self.status.and_then(|s| sanitize_exec_status(&s));
            self.actor_name = self.attributes.get("name").cloned();
        }
        self
    }

    fn dedup_key(&self) -> DedupKey {
        let time = self
            .time_nano
            .map(EventTimeKey::Nano)
            .or_else(|| self.time_unix.map(EventTimeKey::Sec))
            .or_else(|| {
                self.timestamp
                    .map(|dt| EventTimeKey::Rfc3339Millis(dt.timestamp_millis()))
            })
            .unwrap_or(EventTimeKey::None);
        let sorted_attrs: Vec<(String, String)> = self
            .attributes
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        DedupKey {
            session: self.session.clone(),
            time,
            event_type: self.event_type.clone(),
            action: self.action.clone(),
            actor_id: self.actor_id.clone(),
            sorted_attrs,
        }
    }

    fn matches_query(&self, needle_lower: &str) -> bool {
        if needle_lower.is_empty() {
            return true;
        }
        if self
            .session
            .display_name()
            .to_ascii_lowercase()
            .contains(needle_lower)
            || self.event_type.to_ascii_lowercase().contains(needle_lower)
            || self.action.to_ascii_lowercase().contains(needle_lower)
            || self.actor_id.to_ascii_lowercase().contains(needle_lower)
            || self
                .actor_name
                .as_deref()
                .is_some_and(|n| n.to_ascii_lowercase().contains(needle_lower))
            || self
                .status
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().contains(needle_lower))
            || self
                .id
                .as_deref()
                .is_some_and(|id| id.to_ascii_lowercase().contains(needle_lower))
        {
            return true;
        }
        self.attributes.iter().any(|(k, v)| {
            k.to_ascii_lowercase().contains(needle_lower)
                || v.to_ascii_lowercase().contains(needle_lower)
        })
    }
}

struct ActivityState {
    entries: VecDeque<ActivityEntry>,
    seen: HashSet<DedupKey>,
}

impl ActivityState {
    fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            seen: HashSet::new(),
        }
    }

    fn insert(&mut self, entry: ActivityEntry) -> bool {
        let key = entry.dedup_key();
        if !self.seen.insert(key) {
            return false;
        }
        self.entries.push_back(entry);
        while self.entries.len() > MAX_ACTIVITY_ENTRIES {
            if let Some(removed) = self.entries.pop_front() {
                self.seen.remove(&removed.dedup_key());
            }
        }
        true
    }

    fn serialize_jsonl(&self) -> Result<String, CoreError> {
        let mut out = String::new();
        for entry in &self.entries {
            let line =
                serde_json::to_string(entry).map_err(|err| CoreError::Json(err.to_string()))?;
            out.push_str(&line);
            out.push('\n');
        }
        Ok(out)
    }
}

/// Rolling 500-entry deduplicated activity log backed by `activity.jsonl`.
///
/// `exec_*` command payloads and non-allowlisted attributes are stripped before
/// insertion or persistence so secrets never enter the log or dedup cache.
pub struct ActivityStore {
    path: PathBuf,
    state: Mutex<ActivityState>,
}

impl ActivityStore {
    /// Opens or initializes an activity log at `path`, loading valid entries
    /// (sanitized, deduplicated, and trimmed to the most recent 500 rows).
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        let state = load_existing(&path);
        Self {
            path,
            state: Mutex::new(state),
        }
    }

    #[must_use]
    pub fn from_paths(paths: &AppPaths) -> Self {
        Self::new(paths.activity_file())
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.state.lock().entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.state.lock().entries.is_empty()
    }

    /// Sanitizes, deduplicates, appends, trims to 500 entries, and persists
    /// an engine event as JSONL while holding the state lock so concurrent
    /// pushes and `clear()` cannot overwrite newer snapshots on disk.
    pub fn push_engine_event(&self, session: SessionTarget, ev: EngineEvent) {
        let entry = ActivityEntry::from_engine_event(session, ev);
        let mut state = self.state.lock();
        if !state.insert(entry) {
            return;
        }
        match state.serialize_jsonl() {
            Ok(jsonl) => {
                if let Err(err) = atomic_write_str(&self.path, &jsonl) {
                    tracing::warn!(
                        path = %self.path.display(),
                        error = %err,
                        "failed to persist activity.jsonl"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to serialize activity entry");
            }
        }
    }

    /// Returns entries matching `filter`, ordered newest-first.
    #[must_use]
    pub fn query(&self, filter: &ActivityFilter) -> Vec<ActivityEntry> {
        let needle = filter.query.trim().to_ascii_lowercase();
        let state = self.state.lock();
        state
            .entries
            .iter()
            .rev()
            .filter(|entry| {
                if !filter.category.matches(&entry.event_type) {
                    return false;
                }
                if let Some(target) = &filter.session
                    && &entry.session != target
                {
                    return false;
                }
                entry.matches_query(&needle)
            })
            .cloned()
            .collect()
    }

    /// Clears all retained activity entries and atomically rewrites an empty JSONL file.
    pub fn clear(&self) -> Result<(), CoreError> {
        let mut state = self.state.lock();
        state.entries.clear();
        state.seen.clear();
        atomic_write_str(&self.path, "")
    }
}

fn load_existing(path: &Path) -> ActivityState {
    let mut state = ActivityState::new();
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return state,
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to read activity.jsonl; starting empty"
            );
            return state;
        }
    };

    for (line_idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<ActivityEntry>(trimmed) {
            Ok(entry) => {
                state.insert(entry.sanitize());
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    line = line_idx + 1,
                    error = %err,
                    "skipping malformed line in activity.jsonl"
                );
            }
        }
    }

    state
}

fn is_exec_action(action: &str) -> bool {
    let trimmed = action.trim();
    let prefix = trimmed.split(':').next().unwrap_or(trimmed).trim();
    let lower = prefix.to_ascii_lowercase();
    lower.starts_with("exec_") || lower == "exec"
}

fn sanitize_exec_action(action: &str) -> String {
    let trimmed = action.trim();
    let prefix = trimmed.split(':').next().unwrap_or(trimmed).trim();
    let token = prefix.split_whitespace().next().unwrap_or("exec");
    token.to_owned()
}

fn sanitize_exec_status(status: &str) -> Option<String> {
    let trimmed = status.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_exec_action(trimmed) {
        return Some(sanitize_exec_action(trimmed));
    }
    // Avoid persisting arbitrary command text placed in `status` on exec events.
    None
}

fn sanitize_exec_attributes(attrs: BTreeMap<String, String>) -> BTreeMap<String, String> {
    attrs
        .into_iter()
        .filter(|(key, _)| EXEC_SAFE_ATTR_KEYS.iter().any(|allowed| allowed == key))
        .collect()
}

fn ser_opt_datetime<S>(value: &Option<DateTime<Utc>>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match value {
        Some(dt) => serializer.serialize_str(&dt.to_rfc3339()),
        None => serializer.serialize_none(),
    }
}

fn de_opt_datetime<'de, D>(deserializer: D) -> Result<Option<DateTime<Utc>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    raw.map(|text| {
        DateTime::parse_from_rfc3339(&text)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(serde::de::Error::custom)
    })
    .transpose()
}

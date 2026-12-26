use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use wslc_driver::{EngineEvent, EventsOptions, SessionTarget, WslcDriver, parse_single_or_line};

use crate::activity::ActivityStore;

/// Shared callbacks and timing configuration passed to per-session event loops.
#[derive(Clone)]
pub(crate) struct EventLoopContext {
    pub driver: Arc<dyn WslcDriver>,
    pub activity: Arc<ActivityStore>,
    pub debounce_wake: Arc<Notify>,
    pub on_activity_updated: Arc<dyn Fn() + Send + Sync>,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
}

struct SessionStreamEntry {
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

/// Dynamically manages one reconnecting `events_stream` task per active WSLC session.
pub(crate) struct SessionEventManager {
    root_cancel: CancellationToken,
    streams: HashMap<SessionTarget, SessionStreamEntry>,
    retired_handles: Vec<JoinHandle<()>>,
}

impl SessionEventManager {
    pub fn new(root_cancel: CancellationToken) -> Self {
        Self {
            root_cancel,
            streams: HashMap::new(),
            retired_handles: Vec::new(),
        }
    }

    /// Starts streams for newly active sessions, stops streams for vanished sessions,
    /// and tears down all streams when `enabled` is `false` (e.g. engine lacks `--format`).
    pub fn reconcile(
        &mut self,
        active_sessions: &[SessionTarget],
        enabled: bool,
        ctx: &EventLoopContext,
    ) {
        // Reap completed handles so stopped streams can restart cleanly without leaking.
        self.retired_handles.retain(|handle| !handle.is_finished());
        self.streams.retain(|_, entry| !entry.handle.is_finished());

        if !enabled || self.root_cancel.is_cancelled() {
            self.cancel_all();
            return;
        }

        let desired: HashSet<&SessionTarget> = active_sessions.iter().collect();
        let to_remove: Vec<SessionTarget> = self
            .streams
            .keys()
            .filter(|session| !desired.contains(session))
            .cloned()
            .collect();

        for session in to_remove {
            if let Some(entry) = self.streams.remove(&session) {
                entry.cancel.cancel();
                self.retired_handles.push(entry.handle);
            }
        }

        for session in active_sessions {
            if self.streams.contains_key(session) {
                continue;
            }
            let child_cancel = self.root_cancel.child_token();
            let handle = tokio::spawn(run_session_event_loop(
                session.clone(),
                child_cancel.clone(),
                ctx.clone(),
            ));
            self.streams.insert(
                session.clone(),
                SessionStreamEntry {
                    cancel: child_cancel,
                    handle,
                },
            );
        }
    }

    /// Cancels all active per-session event stream tasks and retains their join handles
    /// until drained by [`Self::drain_and_cancel`].
    pub fn cancel_all(&mut self) {
        self.retired_handles.retain(|handle| !handle.is_finished());
        for (_, entry) in self.streams.drain() {
            entry.cancel.cancel();
            self.retired_handles.push(entry.handle);
        }
    }

    /// Cancels all active per-session event stream tasks and returns all active and
    /// previously retired join handles so `wait_stopped()` can await full unwind.
    pub fn drain_and_cancel(&mut self) -> Vec<JoinHandle<()>> {
        let mut handles = std::mem::take(&mut self.retired_handles);
        handles.extend(self.streams.drain().map(|(_, entry)| {
            entry.cancel.cancel();
            entry.handle
        }));
        handles
    }
}

async fn run_session_event_loop(
    session: SessionTarget,
    cancel: CancellationToken,
    ctx: EventLoopContext,
) {
    let min_backoff = ctx.backoff_min.max(Duration::from_millis(1));
    let max_backoff = ctx.backoff_max.max(min_backoff);
    let mut backoff = min_backoff;
    let mut last_epoch: Option<i64> = None;

    loop {
        if cancel.is_cancelled() {
            break;
        }

        let opts = EventsOptions {
            since: last_epoch.map(|epoch| epoch.to_string()),
            until: None,
            filters: Vec::new(),
        };

        let stream_result = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            res = ctx.driver.events_stream(&session, &opts) => res,
        };

        match stream_result {
            Ok(mut stream) => {
                let mut received_event = false;
                loop {
                    let next_line = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            stream.kill();
                            return;
                        }
                        line = stream.next_line() => line,
                    };

                    let Some(line) = next_line else {
                        if received_event {
                            tracing::debug!(
                                session = %session,
                                ?last_epoch,
                                "events stream reached EOF; reconnecting"
                            );
                        }
                        break;
                    };

                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }

                    match parse_single_or_line::<EngineEvent>(trimmed) {
                        Ok(ev) => {
                            received_event = true;
                            if let Some(epoch) = extract_event_epoch(&ev) {
                                last_epoch = Some(match last_epoch {
                                    Some(prev) => prev.max(epoch),
                                    None => epoch,
                                });
                            }
                            backoff = min_backoff;
                            if cancel.is_cancelled() {
                                stream.kill();
                                return;
                            }
                            let needs_refresh = is_inventory_relevant_event(&ev);
                            ctx.activity.push_engine_event(session.clone(), ev);
                            (ctx.on_activity_updated)();
                            if needs_refresh {
                                ctx.debounce_wake.notify_one();
                            }
                        }
                        Err(err) => {
                            tracing::debug!(
                                session = %session,
                                error = %err,
                                "ignoring unparseable event record"
                            );
                        }
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    session = %session,
                    error = %err,
                    backoff_ms = backoff.as_millis() as u64,
                    "events stream connection failed; backing off"
                );
            }
        }

        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = backoff.saturating_mul(2).min(max_backoff);
    }
}

/// Extracts the Unix epoch in seconds from an [`EngineEvent`] for `--since` resume.
#[must_use]
pub(crate) fn extract_event_epoch(ev: &EngineEvent) -> Option<i64> {
    ev.time_unix
        .or_else(|| ev.time_nano.map(|nanos| nanos.div_euclid(1_000_000_000)))
        .or_else(|| ev.timestamp.map(|dt| dt.timestamp()))
}

/// Returns `true` for events that can alter inventory (excluding noisy `exec_*` actions).
#[must_use]
pub(crate) fn is_inventory_relevant_event(ev: &EngineEvent) -> bool {
    !is_exec_action(&ev.action) && !ev.status.as_deref().is_some_and(is_exec_action)
}

fn is_exec_action(action: &str) -> bool {
    let prefix = action.trim().split(':').next().unwrap_or(action).trim();
    let lower = prefix.to_ascii_lowercase();
    lower.starts_with("exec_") || lower == "exec"
}

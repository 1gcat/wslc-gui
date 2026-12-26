//! Single-source-of-truth background monitor aggregating active WSLC sessions,
//! visibility-gated telemetry, debounced event streams, and notification diffing.

pub mod events;
pub mod snapshot;
pub mod sparkline;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use wslc_driver::{
    ContainerState, ContainerStats, ContainerSummary, EngineCapabilities, ImageSummary,
    ListContainersOptions, ListImagesOptions, NetworkSummary, ResourceKey, SessionInfo,
    SessionTarget, VolumeSummary, WslcDriver,
};

use crate::activity::{ActivityFilter, ActivityStore};
use crate::compose::ComposeEngine;
use crate::error::CoreError;
use crate::host::{NotifyCategory, PlatformHost, UiNotifier};
use crate::monitor::events::{EventLoopContext, SessionEventManager};
use crate::monitor::sparkline::{prune_sparklines, sample_from_stats};

pub use snapshot::{AppSnapshot, EndpointEntry, EngineHealth, PartialError};
pub use sparkline::{SPARKLINE_CAPACITY, SparklineHistory, SparklineSample};

/// Tunable cadence and notification thresholds for [`StatusMonitor`].
#[derive(Debug, Clone)]
pub struct MonitorConfig {
    pub stats_interval: Duration,
    pub fallback_poll_interval: Duration,
    pub event_debounce: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    pub self_stop_ttl: Duration,
    pub unexpected_stop_throttle: Duration,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            stats_interval: Duration::from_millis(2_500),
            fallback_poll_interval: Duration::from_secs(30),
            event_debounce: Duration::from_millis(300),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            self_stop_ttl: Duration::from_secs(30),
            unexpected_stop_throttle: Duration::from_secs(60),
        }
    }
}

struct RuntimeState {
    capabilities: EngineCapabilities,
    active_sessions: Vec<SessionTarget>,
    health: EngineHealth,
    initialized_sessions: HashSet<SessionTarget>,
    adopted_sessions: HashSet<SessionTarget>,
    prev_container_states: HashMap<ResourceKey, ContainerState>,
    self_initiated_stops: HashMap<ResourceKey, Instant>,
    last_stop_toast: HashMap<ResourceKey, Instant>,
    container_stats: BTreeMap<ResourceKey, ContainerStats>,
    sparklines: HashMap<ResourceKey, SparklineHistory>,
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self {
            capabilities: EngineCapabilities::default(),
            active_sessions: Vec::new(),
            health: EngineHealth::Idle,
            initialized_sessions: HashSet::new(),
            adopted_sessions: HashSet::new(),
            prev_container_states: HashMap::new(),
            self_initiated_stops: HashMap::new(),
            last_stop_toast: HashMap::new(),
            container_stats: BTreeMap::new(),
            sparklines: HashMap::new(),
        }
    }
}

struct MonitorInner {
    driver: Arc<dyn WslcDriver>,
    activity: Arc<ActivityStore>,
    compose: Option<ComposeEngine>,
    host: Arc<dyn PlatformHost>,
    notifier: Arc<dyn UiNotifier>,
    config: MonitorConfig,
    fallback_poll_ms: AtomicU64,
    cancel: CancellationToken,
    started: AtomicBool,
    ui_visible: AtomicBool,
    refresh_wake: Arc<Notify>,
    debounce_wake: Arc<Notify>,
    poll_interval_wake: Arc<Notify>,
    stats_wake: Arc<Notify>,
    refresh_lock: AsyncMutex<()>,
    runtime: Mutex<RuntimeState>,
    snapshot: RwLock<Arc<AppSnapshot>>,
    event_manager: Mutex<SessionEventManager>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl MonitorInner {
    fn publish_snapshot(&self, next: AppSnapshot) {
        *self.snapshot.write() = Arc::new(next);
    }

    fn sync_activity_snapshot(&self) {
        let activity = self.activity.query(&ActivityFilter::default());
        let now_ms = now_unix_ms();
        {
            let mut guard = self.snapshot.write();
            let mut updated = (**guard).clone();
            updated.activity = activity;
            updated.last_updated_ms = now_ms;
            *guard = Arc::new(updated);
        }
        self.notifier.wake();
    }

    fn event_context(self: &Arc<Self>) -> EventLoopContext {
        let weak = Arc::downgrade(self);
        EventLoopContext {
            driver: Arc::clone(&self.driver),
            activity: Arc::clone(&self.activity),
            debounce_wake: Arc::clone(&self.debounce_wake),
            on_activity_updated: Arc::new(move || {
                if let Some(inner) = weak.upgrade() {
                    inner.sync_activity_snapshot();
                }
            }),
            backoff_min: self.config.backoff_min,
            backoff_max: self.config.backoff_max,
        }
    }

    fn load_compose_projects(
        &self,
    ) -> (
        Vec<crate::compose::ComposeProjectRecord>,
        Option<PartialError>,
    ) {
        let Some(ref compose) = self.compose else {
            return (Vec::new(), None);
        };
        match compose.list_projects() {
            Ok(projects) => (projects, None),
            Err(err) => (
                Vec::new(),
                Some(PartialError {
                    session: SessionTarget::Default,
                    operation: "compose_projects".to_owned(),
                    message: err.to_string(),
                }),
            ),
        }
    }

    async fn refresh_inventory(self: &Arc<Self>) {
        let _guard = self.refresh_lock.lock().await;
        if self.cancel.is_cancelled() {
            return;
        }

        let mut partial_errors = Vec::new();
        let capabilities = match self.driver.capabilities().await {
            Ok(caps) => {
                if self.cancel.is_cancelled() {
                    return;
                }
                self.runtime.lock().capabilities = caps.clone();
                caps
            }
            Err(err) => {
                if self.cancel.is_cancelled() {
                    return;
                }
                tracing::debug!(error = %err, "capability probe failed during refresh");
                partial_errors.push(PartialError {
                    session: SessionTarget::Default,
                    operation: "capabilities".to_owned(),
                    message: err.to_string(),
                });
                self.runtime.lock().capabilities.clone()
            }
        };

        let now_ms = now_unix_ms();

        // Always query `session_list` FIRST so passive polls never wake an idle VM.
        let session_list_res = self.driver.session_list().await;
        if self.cancel.is_cancelled() {
            return;
        }
        let sessions = match session_list_res {
            Ok(list) => list,
            Err(err) => {
                tracing::warn!(error = %err, "session_list failed; marking engine unreachable");
                partial_errors.push(PartialError {
                    session: SessionTarget::Default,
                    operation: "session_list".to_owned(),
                    message: err.to_string(),
                });
                let (compose_projects, compose_err) = self.load_compose_projects();
                if let Some(err) = compose_err {
                    partial_errors.push(err);
                }
                let toasts = {
                    let mut runtime = self.runtime.lock();
                    let prev_health = runtime.health;
                    runtime.health = EngineHealth::Unreachable;
                    runtime.active_sessions.clear();
                    runtime.container_stats.clear();
                    runtime.sparklines.clear();
                    runtime.prev_container_states.clear();
                    runtime.initialized_sessions.clear();
                    runtime.adopted_sessions.clear();
                    collect_health_toast(prev_health, EngineHealth::Unreachable)
                        .into_iter()
                        .collect::<Vec<_>>()
                };
                let activity = self.activity.query(&ActivityFilter::default());
                self.publish_snapshot(AppSnapshot {
                    engine_health: EngineHealth::Unreachable,
                    capabilities,
                    compose_projects,
                    activity,
                    last_updated_ms: now_ms,
                    partial_errors,
                    ..AppSnapshot::default()
                });
                self.notifier.wake();
                emit_toasts(&*self.host, toasts);
                return;
            }
        };

        let active_targets = active_session_targets(&sessions);
        if active_targets.is_empty() {
            // Engine is idle (no active session): DO NOT call list/stats commands.
            let event_ctx = self.event_context();
            self.event_manager.lock().reconcile(&[], false, &event_ctx);
            {
                let mut runtime = self.runtime.lock();
                runtime.health = EngineHealth::Idle;
                runtime.active_sessions.clear();
                runtime.container_stats.clear();
                runtime.sparklines.clear();
                runtime.prev_container_states.clear();
                runtime.initialized_sessions.clear();
                runtime.adopted_sessions.clear();
            }
            let (compose_projects, compose_err) = self.load_compose_projects();
            if let Some(err) = compose_err {
                partial_errors.push(err);
            }
            let activity = self.activity.query(&ActivityFilter::default());
            self.publish_snapshot(AppSnapshot {
                engine_health: EngineHealth::Idle,
                capabilities,
                sessions,
                compose_projects,
                activity,
                last_updated_ms: now_ms,
                partial_errors,
                ..AppSnapshot::default()
            });
            self.notifier.wake();
            return;
        }

        // Reconcile per-session event streams only for active sessions.
        let event_ctx = self.event_context();
        self.event_manager.lock().reconcile(
            &active_targets,
            capabilities.supports_events_json(),
            &event_ctx,
        );

        let container_opts = ListContainersOptions {
            all: true,
            size: capabilities.supports_list_size(),
            filters: Vec::new(),
        };
        let image_opts = ListImagesOptions {
            all: false,
            digests: capabilities.supports_image_digests(),
            filters: Vec::new(),
        };

        let mut join_set = JoinSet::new();
        for session in active_targets.clone() {
            let driver = Arc::clone(&self.driver);
            let c_opts = container_opts.clone();
            let i_opts = image_opts.clone();
            join_set.spawn(async move {
                let (containers, images, volumes, networks) = tokio::join!(
                    driver.container_list(&session, &c_opts),
                    driver.image_list(&session, &i_opts),
                    driver.volume_list(&session),
                    driver.network_list(&session),
                );
                SessionFetchResult {
                    session,
                    containers,
                    images,
                    volumes,
                    networks,
                }
            });
        }

        let mut session_results = Vec::with_capacity(active_targets.len());
        while let Some(joined) = join_set.join_next().await {
            if self.cancel.is_cancelled() {
                return;
            }
            if let Ok(result) = joined {
                session_results.push(result);
            }
        }
        if self.cancel.is_cancelled() {
            return;
        }
        session_results.sort_by(|a, b| a.session.cmp(&b.session));

        let mut containers: BTreeMap<ResourceKey, ContainerSummary> = BTreeMap::new();
        let mut images: BTreeMap<ResourceKey, ImageSummary> = BTreeMap::new();
        let mut volumes: BTreeMap<ResourceKey, VolumeSummary> = BTreeMap::new();
        let mut networks: BTreeMap<ResourceKey, NetworkSummary> = BTreeMap::new();
        let mut volume_users: BTreeMap<ResourceKey, Vec<ResourceKey>> = BTreeMap::new();
        let mut network_users: BTreeMap<ResourceKey, Vec<ResourceKey>> = BTreeMap::new();
        let mut endpoints: Vec<EndpointEntry> = Vec::new();
        let mut container_ok_sessions: HashSet<SessionTarget> = HashSet::new();
        let mut session_containers_map: BTreeMap<SessionTarget, Vec<ContainerSummary>> =
            BTreeMap::new();
        let mut any_resource_ok = false;

        for fetched in session_results {
            let session = fetched.session;
            let mut session_volumes = HashSet::new();
            let mut session_network_lookup: HashMap<String, ResourceKey> = HashMap::new();

            match fetched.images {
                Ok(list) => {
                    any_resource_ok = true;
                    for img in list {
                        let id = image_resource_id(&img);
                        images.insert(ResourceKey::new(session.clone(), id), img);
                    }
                }
                Err(err) => {
                    tracing::warn!(session = %session, operation = "image_list", error = %err, "inventory query failed");
                    partial_errors.push(PartialError {
                        session: session.clone(),
                        operation: "image_list".to_owned(),
                        message: err.to_string(),
                    });
                }
            }

            match fetched.volumes {
                Ok(list) => {
                    any_resource_ok = true;
                    for vol in list {
                        session_volumes.insert(vol.name.clone());
                        volumes.insert(ResourceKey::new(session.clone(), vol.name.clone()), vol);
                    }
                }
                Err(err) => {
                    tracing::warn!(session = %session, operation = "volume_list", error = %err, "inventory query failed");
                    partial_errors.push(PartialError {
                        session: session.clone(),
                        operation: "volume_list".to_owned(),
                        message: err.to_string(),
                    });
                }
            }

            match fetched.networks {
                Ok(list) => {
                    any_resource_ok = true;
                    for net in list {
                        let net_id = if !net.id.is_empty() {
                            net.id.clone()
                        } else {
                            net.name.clone()
                        };
                        let key = ResourceKey::new(session.clone(), net_id.clone());
                        session_network_lookup.insert(net_id, key.clone());
                        if !net.name.is_empty() {
                            session_network_lookup.insert(net.name.clone(), key.clone());
                        }
                        networks.insert(key, net);
                    }
                }
                Err(err) => {
                    tracing::warn!(session = %session, operation = "network_list", error = %err, "inventory query failed");
                    partial_errors.push(PartialError {
                        session: session.clone(),
                        operation: "network_list".to_owned(),
                        message: err.to_string(),
                    });
                }
            }

            match fetched.containers {
                Ok(list) => {
                    any_resource_ok = true;
                    container_ok_sessions.insert(session.clone());
                    session_containers_map.insert(session.clone(), list.clone());
                    for container in list {
                        let c_id = if !container.id.is_empty() {
                            container.id.clone()
                        } else {
                            container.name.clone()
                        };
                        let c_key = ResourceKey::new(session.clone(), c_id);

                        if container.state.is_running() {
                            for port in &container.ports {
                                if let Some(host_port) = port.host_port
                                    && host_port > 0
                                {
                                    endpoints.push(EndpointEntry {
                                        key: c_key.clone(),
                                        container_name: container.name.clone(),
                                        image: container.image.clone(),
                                        host_ip: port.host_ip.clone(),
                                        host_port,
                                        container_port: port.container_port,
                                        protocol: port.protocol.clone(),
                                    });
                                }
                            }
                        }

                        for mount in &container.mounts {
                            if let Some(vol_name) = extract_named_volume(mount, &session_volumes) {
                                let v_key = ResourceKey::new(session.clone(), vol_name);
                                let users = volume_users.entry(v_key).or_default();
                                if !users.contains(&c_key) {
                                    users.push(c_key.clone());
                                }
                            }
                        }

                        for net_ref in &container.networks {
                            let trimmed = net_ref.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            let net_key = session_network_lookup
                                .get(trimmed)
                                .cloned()
                                .unwrap_or_else(|| {
                                    ResourceKey::new(session.clone(), trimmed.to_owned())
                                });
                            let users = network_users.entry(net_key).or_default();
                            if !users.contains(&c_key) {
                                users.push(c_key.clone());
                            }
                        }

                        containers.insert(c_key, container);
                    }
                }
                Err(err) => {
                    tracing::warn!(session = %session, operation = "container_list", error = %err, "inventory query failed");
                    partial_errors.push(PartialError {
                        session: session.clone(),
                        operation: "container_list".to_owned(),
                        message: err.to_string(),
                    });
                }
            }
        }

        endpoints.sort_by(|a, b| {
            a.key
                .session
                .cmp(&b.key.session)
                .then_with(|| a.host_port.cmp(&b.host_port))
                .then_with(|| a.container_name.cmp(&b.container_name))
                .then_with(|| a.protocol.to_string().cmp(&b.protocol.to_string()))
                .then_with(|| a.container_port.cmp(&b.container_port))
        });
        for users in volume_users.values_mut() {
            users.sort();
        }
        for users in network_users.values_mut() {
            users.sort();
        }

        let active_set: HashSet<SessionTarget> = active_targets.iter().cloned().collect();

        // Adopt pre-existing Compose-labeled containers once per newly discovered active session
        // before loading `compose_projects` into the published `AppSnapshot`.
        if let Some(ref compose) = self.compose {
            let sessions_to_adopt: Vec<SessionTarget> = {
                let mut runtime = self.runtime.lock();
                runtime
                    .adopted_sessions
                    .retain(|session| active_set.contains(session));
                session_containers_map
                    .keys()
                    .filter(|session| !runtime.adopted_sessions.contains(*session))
                    .cloned()
                    .collect()
            };
            for session in sessions_to_adopt {
                if let Some(live_list) = session_containers_map.get(&session) {
                    match compose.adopt_existing_from_containers(&session, live_list) {
                        Ok(_) => {
                            self.runtime.lock().adopted_sessions.insert(session);
                        }
                        Err(err) => {
                            tracing::debug!(
                                session = %session,
                                error = %err,
                                "failed to adopt existing Compose projects"
                            );
                            partial_errors.push(PartialError {
                                session,
                                operation: "compose_adopt".to_owned(),
                                message: err.to_string(),
                            });
                        }
                    }
                }
            }
        }

        let (compose_projects, compose_err) = self.load_compose_projects();
        if let Some(err) = compose_err {
            partial_errors.push(err);
        }

        let health = if !any_resource_ok {
            EngineHealth::Unreachable
        } else if !partial_errors.is_empty() {
            EngineHealth::Degraded
        } else {
            EngineHealth::Running
        };

        let now = Instant::now();
        let mut toasts = Vec::new();
        let should_wake_stats;
        let (stats_snapshot, sparklines_snapshot) = {
            let mut runtime = self.runtime.lock();
            let prev_health = runtime.health;
            let was_empty = runtime.active_sessions.is_empty();
            runtime.health = health;
            runtime.active_sessions = active_targets.clone();
            if prev_health != health {
                tracing::info!(
                    prev = ?prev_health,
                    next = ?health,
                    sessions = active_targets.len(),
                    partial_errors = partial_errors.len(),
                    "engine health changed"
                );
            }
            should_wake_stats =
                was_empty && !active_targets.is_empty() && self.ui_visible.load(Ordering::Acquire);

            if let Some(toast) = collect_health_toast(prev_health, health) {
                toasts.push(toast);
            }

            // Expire old self-initiated stop suppression entries.
            runtime.self_initiated_stops.retain(|_, exp| *exp > now);

            // Detect unexpected Running -> Exited/Dead transitions only on sessions
            // that had already completed an initial inventory and succeeded this cycle.
            for (key, summary) in &containers {
                if !container_ok_sessions.contains(&key.session) {
                    continue;
                }
                if !runtime.initialized_sessions.contains(&key.session) {
                    continue;
                }
                let prev = runtime.prev_container_states.get(key).copied();
                if prev == Some(ContainerState::Running)
                    && matches!(summary.state, ContainerState::Exited | ContainerState::Dead)
                {
                    let is_self_stop = runtime
                        .self_initiated_stops
                        .get(key)
                        .is_some_and(|exp| *exp > now);
                    if !is_self_stop {
                        let throttled = runtime.last_stop_toast.get(key).is_some_and(|last| {
                            now.duration_since(*last) < self.config.unexpected_stop_throttle
                        });
                        if !throttled {
                            runtime.last_stop_toast.insert(key.clone(), now);
                            toasts.push((
                                NotifyCategory::Container,
                                "Container stopped unexpectedly".to_owned(),
                                format!(
                                    "{} ({}) transitioned to {}",
                                    summary.name, key.session, summary.state
                                ),
                            ));
                        }
                    }
                }
            }

            // Rebuild live-key retention set: drop vanished sessions always, and drop
            // vanished containers for sessions whose `container_list` succeeded.
            let mut retained_keys: HashSet<ResourceKey> = containers.keys().cloned().collect();
            for existing_key in runtime.prev_container_states.keys() {
                if active_set.contains(&existing_key.session)
                    && !container_ok_sessions.contains(&existing_key.session)
                {
                    retained_keys.insert(existing_key.clone());
                }
            }

            for (key, summary) in &containers {
                runtime
                    .prev_container_states
                    .insert(key.clone(), summary.state);
            }
            runtime
                .prev_container_states
                .retain(|key, _| retained_keys.contains(key));
            runtime
                .last_stop_toast
                .retain(|key, _| retained_keys.contains(key));
            runtime
                .container_stats
                .retain(|key, _| retained_keys.contains(key));
            prune_sparklines(&mut runtime.sparklines, &retained_keys);

            runtime
                .initialized_sessions
                .retain(|session| active_set.contains(session));
            for session in container_ok_sessions {
                runtime.initialized_sessions.insert(session);
            }

            (runtime.container_stats.clone(), runtime.sparklines.clone())
        };

        let activity = self.activity.query(&ActivityFilter::default());
        if self.cancel.is_cancelled() {
            return;
        }
        self.publish_snapshot(AppSnapshot {
            engine_health: health,
            capabilities,
            sessions,
            containers,
            images,
            volumes,
            networks,
            endpoints,
            volume_users,
            network_users,
            container_stats: stats_snapshot,
            sparklines: sparklines_snapshot,
            compose_projects,
            activity,
            last_updated_ms: now_ms,
            partial_errors,
        });
        if should_wake_stats && !self.cancel.is_cancelled() {
            self.stats_wake.notify_one();
        }
        if !self.cancel.is_cancelled() {
            self.notifier.wake();
            emit_toasts(&*self.host, toasts);
        }
    }

    async fn poll_stats(self: &Arc<Self>, active_sessions: &[SessionTarget]) {
        if !self.ui_visible.load(Ordering::Acquire) || self.cancel.is_cancelled() {
            return;
        }

        let mut join_set = JoinSet::new();
        for session in active_sessions.iter().cloned() {
            let driver = Arc::clone(&self.driver);
            join_set.spawn(async move {
                let res = driver.container_stats(&session, false).await;
                (session, res)
            });
        }

        let mut results = Vec::with_capacity(active_sessions.len());
        while let Some(joined) = join_set.join_next().await {
            if let Ok(item) = joined {
                results.push(item);
            }
        }

        if !self.ui_visible.load(Ordering::Acquire) || self.cancel.is_cancelled() {
            return;
        }

        let current_containers = self.snapshot.read().containers.clone();
        let now_ms = now_unix_ms();
        let mut updated_any = false;

        let (stats_clone, sparklines_clone) = {
            let mut runtime = self.runtime.lock();
            let active_set: HashSet<SessionTarget> =
                runtime.active_sessions.iter().cloned().collect();

            for (session, res) in results {
                if !active_set.contains(&session) {
                    continue;
                }
                match res {
                    Ok(stats_list) => {
                        for stat in stats_list {
                            let key = resolve_stats_key(&session, &stat, &current_containers);
                            let sample = sample_from_stats(&stat, now_ms);
                            runtime
                                .sparklines
                                .entry(key.clone())
                                .or_default()
                                .push(sample);
                            runtime.container_stats.insert(key, stat);
                            updated_any = true;
                        }
                    }
                    Err(err) => {
                        tracing::debug!(
                            session = %session,
                            error = %err,
                            "container_stats poll failed"
                        );
                    }
                }
            }

            if !updated_any {
                return;
            }
            (runtime.container_stats.clone(), runtime.sparklines.clone())
        };

        {
            if self.cancel.is_cancelled() {
                return;
            }
            let mut guard = self.snapshot.write();
            let mut next = (**guard).clone();
            next.container_stats = stats_clone;
            next.sparklines = sparklines_clone;
            next.last_updated_ms = now_ms;
            *guard = Arc::new(next);
        }
        if !self.cancel.is_cancelled() {
            self.notifier.wake();
        }
    }
}

struct SessionFetchResult {
    session: SessionTarget,
    containers: Result<Vec<ContainerSummary>, wslc_driver::DriverError>,
    images: Result<Vec<ImageSummary>, wslc_driver::DriverError>,
    volumes: Result<Vec<VolumeSummary>, wslc_driver::DriverError>,
    networks: Result<Vec<NetworkSummary>, wslc_driver::DriverError>,
}

/// Coordinates passive observation, visibility-gated telemetry, multi-session
/// event streams, and explicit session lifecycle commands over [`WslcDriver`].
pub struct StatusMonitor {
    inner: Arc<MonitorInner>,
}

impl StatusMonitor {
    #[must_use]
    pub fn new(
        driver: Arc<dyn WslcDriver>,
        activity: Arc<ActivityStore>,
        host: Arc<dyn PlatformHost>,
        notifier: Arc<dyn UiNotifier>,
    ) -> Self {
        let cancel = CancellationToken::new();
        let initial_activity = activity.query(&ActivityFilter::default());
        let initial_snapshot = AppSnapshot {
            activity: initial_activity,
            ..AppSnapshot::default()
        };
        let default_config = MonitorConfig::default();
        let default_poll_ms = duration_to_nonzero_ms(default_config.fallback_poll_interval);
        Self {
            inner: Arc::new(MonitorInner {
                driver,
                activity,
                compose: None,
                host,
                notifier,
                config: default_config,
                fallback_poll_ms: AtomicU64::new(default_poll_ms),
                cancel: cancel.clone(),
                started: AtomicBool::new(false),
                ui_visible: AtomicBool::new(false),
                refresh_wake: Arc::new(Notify::new()),
                debounce_wake: Arc::new(Notify::new()),
                poll_interval_wake: Arc::new(Notify::new()),
                stats_wake: Arc::new(Notify::new()),
                refresh_lock: AsyncMutex::new(()),
                runtime: Mutex::new(RuntimeState::default()),
                snapshot: RwLock::new(Arc::new(initial_snapshot)),
                event_manager: Mutex::new(SessionEventManager::new(cancel)),
                tasks: Mutex::new(Vec::new()),
            }),
        }
    }

    #[must_use]
    pub fn with_config(mut self, config: MonitorConfig) -> Self {
        let inner = Arc::get_mut(&mut self.inner)
            .expect("with_config must be called before sharing StatusMonitor");
        let poll_ms = duration_to_nonzero_ms(config.fallback_poll_interval);
        inner.fallback_poll_ms.store(poll_ms, Ordering::Release);
        inner.config = config;
        self
    }

    #[must_use]
    pub fn with_compose_engine(mut self, compose: ComposeEngine) -> Self {
        let inner = Arc::get_mut(&mut self.inner)
            .expect("with_compose_engine must be called before sharing StatusMonitor");
        let projects = compose.list_projects().unwrap_or_default();
        inner.compose = Some(compose);
        let mut snap = (**inner.snapshot.read()).clone();
        snap.compose_projects = projects;
        *inner.snapshot.write() = Arc::new(snap);
        self
    }

    /// Starts the background inventory and visibility-gated stats tasks.
    /// Idempotent when called more than once.
    pub fn start(self: &Arc<Self>) {
        if self
            .inner
            .started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        let inv_inner = Arc::clone(&self.inner);
        let inv_handle = tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = inv_inner.cancel.cancelled() => return,
                _ = inv_inner.refresh_inventory() => {}
            }
            loop {
                if inv_inner.cancel.is_cancelled() {
                    break;
                }
                let poll_interval = Duration::from_millis(
                    inv_inner.fallback_poll_ms.load(Ordering::Acquire).max(1),
                );
                tokio::select! {
                    biased;
                    _ = inv_inner.cancel.cancelled() => break,
                    _ = inv_inner.refresh_wake.notified() => {
                        tokio::select! {
                            biased;
                            _ = inv_inner.cancel.cancelled() => break,
                            _ = inv_inner.refresh_inventory() => {}
                        }
                    }
                    _ = inv_inner.debounce_wake.notified() => {
                        if wait_debounce(
                            &inv_inner.cancel,
                            &inv_inner.debounce_wake,
                            &inv_inner.refresh_wake,
                            inv_inner.config.event_debounce,
                        ).await {
                            tokio::select! {
                                biased;
                                _ = inv_inner.cancel.cancelled() => break,
                                _ = inv_inner.refresh_inventory() => {}
                            }
                        }
                    }
                    _ = inv_inner.poll_interval_wake.notified() => {
                        continue;
                    }
                    _ = tokio::time::sleep(poll_interval) => {
                        tokio::select! {
                            biased;
                            _ = inv_inner.cancel.cancelled() => break,
                            _ = inv_inner.refresh_inventory() => {}
                        }
                    }
                }
            }
        });

        let stats_inner = Arc::clone(&self.inner);
        let stats_handle = tokio::spawn(async move {
            loop {
                if stats_inner.cancel.is_cancelled() {
                    break;
                }
                if !stats_inner.ui_visible.load(Ordering::Acquire) {
                    tokio::select! {
                        biased;
                        _ = stats_inner.cancel.cancelled() => break,
                        _ = stats_inner.stats_wake.notified() => continue,
                    }
                }
                let active_sessions = stats_inner.runtime.lock().active_sessions.clone();
                if active_sessions.is_empty() {
                    tokio::select! {
                        biased;
                        _ = stats_inner.cancel.cancelled() => break,
                        _ = stats_inner.stats_wake.notified() => continue,
                    }
                }

                tokio::select! {
                    biased;
                    _ = stats_inner.cancel.cancelled() => break,
                    _ = stats_inner.poll_stats(&active_sessions) => {}
                }

                if !stats_inner.ui_visible.load(Ordering::Acquire) {
                    continue;
                }
                tokio::select! {
                    biased;
                    _ = stats_inner.cancel.cancelled() => break,
                    _ = stats_inner.stats_wake.notified() => {}
                    _ = tokio::time::sleep(stats_inner.config.stats_interval) => {}
                }
            }
        });

        let mut tasks = self.inner.tasks.lock();
        tasks.push(inv_handle);
        tasks.push(stats_handle);
    }

    /// Returns the latest immutable [`AppSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> Arc<AppSnapshot> {
        Arc::clone(&self.inner.snapshot.read())
    }

    /// Publishes whether any viewing surface (main window or Mini Panel) is visible.
    /// High-frequency `container_stats` polling pauses when `false` and resumes immediately on `true`.
    pub fn set_ui_visible(&self, visible: bool) {
        let prev = self.inner.ui_visible.swap(visible, Ordering::AcqRel);
        if prev != visible {
            self.inner.stats_wake.notify_one();
        }
    }

    /// Requests an immediate inventory refresh on the background monitor loop.
    pub fn request_refresh(&self) {
        self.inner.refresh_wake.notify_one();
    }

    /// Updates the fallback inventory polling interval at runtime and immediately
    /// re-arms any pending fallback timer.
    pub fn set_fallback_poll_interval(&self, interval: Duration) {
        let next_ms = duration_to_nonzero_ms(interval);
        let prev_ms = self.inner.fallback_poll_ms.swap(next_ms, Ordering::AcqRel);
        if prev_ms != next_ms {
            self.inner.poll_interval_wake.notify_one();
        }
    }

    /// Suppresses unexpected-stop toast notifications for `key` during `self_stop_ttl`.
    pub fn record_self_initiated_stop(&self, key: &ResourceKey) {
        let expiry = Instant::now() + self.inner.config.self_stop_ttl;
        let mut runtime = self.inner.runtime.lock();
        let now = Instant::now();
        runtime.self_initiated_stops.retain(|_, exp| *exp > now);
        runtime.self_initiated_stops.insert(key.clone(), expiry);
    }

    /// Explicitly starts/boots `target` via `driver.session_start(&target)`,
    /// refreshes inventory, and verifies that `target` became active.
    pub async fn start_session(&self, target: SessionTarget) -> Result<(), CoreError> {
        self.inner.driver.session_start(&target).await?;
        self.inner.refresh_inventory().await;
        if !self.inner.cancel.is_cancelled() {
            let snapshot = self.snapshot();
            if !session_list_has_active_target(&snapshot.sessions, &target) {
                return Err(CoreError::Platform(format!(
                    "session `{}` did not become active after start",
                    target.display_name()
                )));
            }
        }
        Ok(())
    }

    /// Terminates only `target` via `driver.session_terminate(&target)` (never `wsl_shutdown_all`),
    /// then refreshes.
    pub async fn terminate_session(&self, target: SessionTarget) -> Result<(), CoreError> {
        self.inner.driver.session_terminate(&target).await?;
        {
            let mut runtime = self.inner.runtime.lock();
            runtime.initialized_sessions.remove(&target);
            runtime.adopted_sessions.remove(&target);
            runtime
                .prev_container_states
                .retain(|key, _| key.session != target);
        }
        self.inner.refresh_inventory().await;
        Ok(())
    }

    /// Shuts down all WSL distributions and container VMs via `driver.wsl_shutdown_all()`,
    /// then refreshes.
    pub async fn shutdown_all_wsl(&self) -> Result<(), CoreError> {
        self.inner.driver.wsl_shutdown_all().await?;
        {
            let mut runtime = self.inner.runtime.lock();
            runtime.initialized_sessions.clear();
            runtime.adopted_sessions.clear();
            runtime.prev_container_states.clear();
        }
        self.inner.refresh_inventory().await;
        Ok(())
    }

    /// Cancels the root [`CancellationToken`] and all active event-stream tasks while
    /// retaining their join handles for [`Self::wait_stopped`].
    pub fn shutdown(&self) {
        self.inner.cancel.cancel();
        self.inner.event_manager.lock().cancel_all();
    }

    /// Cancels all background tasks (if not already cancelled) and awaits their completion,
    /// including both active and previously retired event-stream tasks.
    pub async fn wait_stopped(&self) {
        self.shutdown();
        let poller_handles: Vec<JoinHandle<()>> = self.inner.tasks.lock().drain(..).collect();
        for handle in poller_handles {
            let _ = handle.await;
        }
        // Drain event-stream handles after `inv_loop` exits so no late `reconcile` handle escapes.
        let event_handles = self.inner.event_manager.lock().drain_and_cancel();
        for handle in event_handles {
            let _ = handle.await;
        }
    }
}

impl Drop for StatusMonitor {
    fn drop(&mut self) {
        self.inner.cancel.cancel();
    }
}

async fn wait_debounce(
    cancel: &CancellationToken,
    debounce_wake: &Notify,
    refresh_wake: &Notify,
    debounce: Duration,
) -> bool {
    let start = Instant::now();
    let max_deadline = start + debounce.saturating_mul(4);
    let mut deadline = start + debounce;
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return false,
            _ = refresh_wake.notified() => return true,
            _ = debounce_wake.notified() => {
                deadline = (Instant::now() + debounce).min(max_deadline);
            }
            _ = tokio::time::sleep_until(deadline) => return true,
        }
    }
}

fn active_session_targets(sessions: &[SessionInfo]) -> Vec<SessionTarget> {
    let mut seen = BTreeSet::new();
    let mut targets = Vec::new();
    for info in sessions {
        if !is_session_active(info) {
            continue;
        }
        let target = if info.is_default
            || info.name.trim().is_empty()
            || info.name.eq_ignore_ascii_case("default")
        {
            SessionTarget::Default
        } else {
            SessionTarget::Named(info.name.trim().to_owned())
        };
        if seen.insert(target.clone()) {
            targets.push(target);
        }
    }
    targets
}

fn is_session_active(info: &SessionInfo) -> bool {
    let state = info.state.trim().to_ascii_lowercase();
    if state.is_empty() {
        return true;
    }
    !matches!(
        state.as_str(),
        "stopped" | "terminated" | "exited" | "dead" | "inactive" | "offline"
    )
}

fn session_list_has_active_target(sessions: &[SessionInfo], target: &SessionTarget) -> bool {
    sessions.iter().any(|info| {
        if !is_session_active(info) {
            return false;
        }
        match target {
            SessionTarget::Default => {
                info.is_default
                    || info.name.trim().is_empty()
                    || info.name.eq_ignore_ascii_case("default")
            }
            SessionTarget::Named(name) => info.name.trim().eq_ignore_ascii_case(name.trim()),
        }
    })
}

fn image_resource_id(img: &ImageSummary) -> String {
    if !img.id.is_empty() {
        return img.id.clone();
    }
    if let Some(tag) = img.repo_tags.first()
        && !tag.is_empty()
    {
        return tag.clone();
    }
    format!("{}:{}", img.repository, img.tag)
}

fn extract_named_volume(mount: &str, known_volumes: &HashSet<String>) -> Option<String> {
    let trimmed = mount.trim();
    if trimmed.is_empty() {
        return None;
    }
    if known_volumes.contains(trimmed) {
        return Some(trimmed.to_owned());
    }
    if is_host_path_prefix(trimmed) {
        return None;
    }
    let source = trimmed.split(':').next()?.trim();
    if source.is_empty() || is_host_path_prefix(source) {
        return None;
    }
    if known_volumes.contains(source) || (!source.contains('/') && !source.contains('\\')) {
        Some(source.to_owned())
    } else {
        None
    }
}

fn is_host_path_prefix(value: &str) -> bool {
    if value.starts_with('/')
        || value.starts_with('\\')
        || value.starts_with("./")
        || value.starts_with("../")
        || value.starts_with(".\\")
        || value.starts_with("..\\")
        || value == "."
        || value == ".."
    {
        return true;
    }
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn resolve_stats_key(
    session: &SessionTarget,
    stat: &ContainerStats,
    containers: &BTreeMap<ResourceKey, ContainerSummary>,
) -> ResourceKey {
    if !stat.id.is_empty() {
        let exact = ResourceKey::new(session.clone(), stat.id.clone());
        if containers.contains_key(&exact) {
            return exact;
        }
        if stat.id.len() >= 6 {
            let mut prefix_matches = containers.keys().filter(|key| {
                &key.session == session
                    && (key.id.starts_with(&stat.id) || stat.id.starts_with(&key.id))
            });
            if let Some(first) = prefix_matches.next()
                && prefix_matches.next().is_none()
            {
                return first.clone();
            }
        }
    }
    if !stat.name.is_empty()
        && let Some((key, _)) = containers
            .iter()
            .find(|(key, summary)| &key.session == session && summary.name == stat.name)
    {
        return key.clone();
    }
    let fallback_id = if !stat.id.is_empty() {
        stat.id.clone()
    } else {
        stat.name.clone()
    };
    ResourceKey::new(session.clone(), fallback_id)
}

fn collect_health_toast(
    prev: EngineHealth,
    next: EngineHealth,
) -> Option<(NotifyCategory, String, String)> {
    match (prev, next) {
        (EngineHealth::Running | EngineHealth::Degraded, EngineHealth::Unreachable) => Some((
            NotifyCategory::Engine,
            "WSLC engine unreachable".to_owned(),
            "Unable to reach active WSLC sessions.".to_owned(),
        )),
        (EngineHealth::Unreachable, EngineHealth::Running) => Some((
            NotifyCategory::Engine,
            "WSLC engine recovered".to_owned(),
            "Active WSLC sessions are reachable again.".to_owned(),
        )),
        _ => None,
    }
}

fn emit_toasts(host: &dyn PlatformHost, toasts: Vec<(NotifyCategory, String, String)>) {
    for (category, title, body) in toasts {
        host.notify_toast(category, &title, &body);
    }
}

fn duration_to_nonzero_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis())
        .unwrap_or(u64::MAX)
        .max(1)
}

fn now_unix_ms() -> u64 {
    u64::try_from(Utc::now().timestamp_millis().max(0)).unwrap_or(0)
}

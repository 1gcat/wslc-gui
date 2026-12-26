use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use tempfile::TempDir;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep};
use wslc_core::{
    ActivityFilter, ActivityStore, AppPaths, ComposeEngine, CoreError, EngineHealth, MonitorConfig,
    NotifyCategory, PlatformHost, SPARKLINE_CAPACITY, SparklineHistory, SparklineSample,
    StatusMonitor, UiNotifier,
};
use wslc_driver::{
    BuildImageOptions, ChildLineStream, ConnectNetworkOptions, ContainerPort, ContainerState,
    ContainerStats, ContainerSummary, CopyFilesOptions, CreateNetworkOptions, CreateVolumeOptions,
    DiffEntry, DriverError, EngineCapabilities, EngineInfo, EventsOptions, ExecCommandOptions,
    ExecResult, ImageSummary, ListContainersOptions, ListImagesOptions, LogsOptions, MockDriver,
    MockFault, NetworkSummary, PortProtocol, PruneOptions, PullImageOptions, PushImageOptions,
    RegistryCredentials, ResourceKey, RunContainerOptions, SessionInfo, SessionTarget,
    VolumeSummary, WslcDriver,
};

#[derive(Default)]
struct CountingNotifier {
    wakes: AtomicUsize,
}

impl CountingNotifier {
    fn count(&self) -> usize {
        self.wakes.load(Ordering::Acquire)
    }
}

impl UiNotifier for CountingNotifier {
    fn wake(&self) {
        self.wakes.fetch_add(1, Ordering::AcqRel);
    }
}

#[derive(Default)]
struct RecordingHost {
    toasts: Mutex<Vec<(NotifyCategory, String, String)>>,
}

impl RecordingHost {
    fn toasts(&self) -> Vec<(NotifyCategory, String, String)> {
        self.toasts.lock().clone()
    }
}

impl PlatformHost for RecordingHost {
    fn notify_toast(&self, category: NotifyCategory, title: &str, body: &str) {
        self.toasts
            .lock()
            .push((category, title.to_owned(), body.to_owned()));
    }

    fn open_url(&self, _url: &str) -> Result<(), CoreError> {
        Ok(())
    }

    fn open_path(&self, _path: &Path) -> Result<(), CoreError> {
        Ok(())
    }

    fn host_total_memory_bytes(&self) -> Option<u64> {
        None
    }

    fn tray_set_update_available(&self, _version: Option<&str>) {}

    fn launch_installer_and_exit(&self, _installer_path: &Path) -> Result<(), CoreError> {
        Ok(())
    }
}

fn fast_config() -> MonitorConfig {
    MonitorConfig {
        stats_interval: Duration::from_millis(25),
        fallback_poll_interval: Duration::from_millis(250),
        event_debounce: Duration::from_millis(20),
        backoff_min: Duration::from_millis(20),
        backoff_max: Duration::from_millis(80),
        self_stop_ttl: Duration::from_secs(30),
        unexpected_stop_throttle: Duration::from_secs(60),
    }
}

fn caps_with_events() -> EngineCapabilities {
    let mut flags = BTreeMap::new();
    flags.insert("events".to_owned(), BTreeSet::from(["format".to_owned()]));
    EngineCapabilities {
        raw_version: "wslc 3.0.5.0".to_owned(),
        parsed_version: None,
        subcommands: BTreeMap::new(),
        flags,
    }
}

fn make_monitor(
    driver: Arc<MockDriver>,
    config: MonitorConfig,
) -> (
    TempDir,
    Arc<ActivityStore>,
    Arc<RecordingHost>,
    Arc<CountingNotifier>,
    Arc<StatusMonitor>,
) {
    let dir = TempDir::new().expect("tempdir");
    let activity = Arc::new(ActivityStore::new(dir.path().join("activity.jsonl")));
    let host = Arc::new(RecordingHost::default());
    let notifier = Arc::new(CountingNotifier::default());
    let monitor = Arc::new(
        StatusMonitor::new(driver, activity.clone(), host.clone(), notifier.clone())
            .with_config(config),
    );
    (dir, activity, host, notifier, monitor)
}

async fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert!(cond(), "condition not satisfied within {timeout:?}");
}

fn count_op(driver: &MockDriver, op: &str) -> usize {
    driver
        .recorded_calls()
        .into_iter()
        .filter(|c| c.op == op)
        .count()
}

#[tokio::test]
async fn passive_poll_does_not_wake_idle_vm_when_no_session_active() {
    let driver = Arc::new(MockDriver::new());
    driver.state().sessions.clear();

    let (_dir, _activity, _host, notifier, monitor) = make_monitor(driver.clone(), fast_config());
    monitor.set_ui_visible(true);
    monitor.start();

    wait_until(Duration::from_secs(2), || {
        count_op(&driver, "session_list") >= 2
    })
    .await;

    let snap = monitor.snapshot();
    assert_eq!(snap.engine_health, EngineHealth::Idle);
    assert!(snap.containers.is_empty());
    assert!(snap.images.is_empty());
    assert!(snap.volumes.is_empty());
    assert!(snap.networks.is_empty());
    assert!(snap.endpoints.is_empty());
    assert!(notifier.count() > 0);

    // Passive checks MUST NOT invoke any VM-waking command while idle.
    for forbidden in [
        "container_list",
        "image_list",
        "volume_list",
        "network_list",
        "container_stats",
    ] {
        assert_eq!(
            count_op(&driver, forbidden),
            0,
            "idle passive poll must not call {forbidden}"
        );
    }

    // Stopped-only sessions must also remain idle and avoid waking the VM.
    driver.clear_recorded();
    driver.state().sessions = vec![SessionInfo {
        name: "default".to_owned(),
        state: "stopped".to_owned(),
        is_default: true,
        ..Default::default()
    }];
    monitor.request_refresh();
    wait_until(Duration::from_secs(2), || {
        count_op(&driver, "session_list") >= 1
    })
    .await;
    sleep(Duration::from_millis(40)).await;
    assert_eq!(monitor.snapshot().engine_health, EngineHealth::Idle);
    assert_eq!(count_op(&driver, "container_list"), 0);
    assert_eq!(count_op(&driver, "container_stats"), 0);

    monitor.shutdown();
    monitor.wait_stopped().await;
}

#[tokio::test]
async fn visibility_gate_pauses_stats_polling_while_hidden_and_resumes_when_visible() {
    let driver = Arc::new(MockDriver::new());
    {
        let mut st = driver.state();
        st.sessions = vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..Default::default()
        }];
        st.containers.insert(
            SessionTarget::Default,
            vec![ContainerSummary {
                id: "c1-full-id".to_owned(),
                name: "web".to_owned(),
                image: "nginx:alpine".to_owned(),
                state: ContainerState::Running,
                ..Default::default()
            }],
        );
        st.container_stats.insert(
            SessionTarget::Default,
            vec![ContainerStats {
                id: "c1-full-id".to_owned(),
                name: "web".to_owned(),
                cpu_pct: 12.5,
                mem_usage_bytes: Some(64 * 1024 * 1024),
                ..Default::default()
            }],
        );
    }

    let (_dir, _activity, _host, _notifier, monitor) = make_monitor(driver.clone(), fast_config());
    monitor.start();

    // Wait for initial inventory while UI remains hidden (default = false).
    wait_until(Duration::from_secs(2), || {
        monitor.snapshot().engine_health == EngineHealth::Running
    })
    .await;
    sleep(Duration::from_millis(120)).await;
    assert_eq!(
        count_op(&driver, "container_stats"),
        0,
        "stats must not poll while UI is hidden"
    );

    // Making UI visible resumes stats immediately.
    monitor.set_ui_visible(true);
    wait_until(Duration::from_secs(1), || {
        count_op(&driver, "container_stats") >= 1
    })
    .await;

    let key = ResourceKey::new(SessionTarget::Default, "c1-full-id");
    wait_until(Duration::from_secs(1), || {
        monitor
            .snapshot()
            .sparklines
            .get(&key)
            .is_some_and(|h| !h.is_empty())
    })
    .await;

    let sample = monitor
        .snapshot()
        .sparklines
        .get(&key)
        .and_then(|h| h.latest().copied())
        .expect("latest sparkline sample");
    assert!((sample.cpu_pct - 12.5).abs() < 0.01);
    assert!((sample.mem_mib - 64.0).abs() < 0.01);

    // Hiding UI pauses further stats polling.
    monitor.set_ui_visible(false);
    sleep(Duration::from_millis(60)).await;
    let paused_count = count_op(&driver, "container_stats");
    sleep(Duration::from_millis(150)).await;
    assert_eq!(
        count_op(&driver, "container_stats"),
        paused_count,
        "stats must pause immediately when hidden"
    );

    monitor.shutdown();
    monitor.wait_stopped().await;
}

#[tokio::test]
async fn aggregates_multiple_active_sessions_with_composite_keys_and_sparkline_cap() {
    let mut history = SparklineHistory::new();
    for i in 0..75 {
        history.push(SparklineSample {
            cpu_pct: i as f32,
            mem_mib: (i * 2) as f32,
            timestamp_ms: i as u64 * 1000,
        });
    }
    assert_eq!(history.len(), SPARKLINE_CAPACITY);
    assert_eq!(history.capacity(), 60);
    let samples = history.samples();
    assert_eq!(samples.first().unwrap().cpu_pct, 15.0);
    assert_eq!(samples.last().unwrap().cpu_pct, 74.0);

    let dev = SessionTarget::Named("dev".to_owned());
    let driver = Arc::new(MockDriver::new());
    {
        let mut st = driver.state();
        st.sessions = vec![
            SessionInfo {
                name: "default".to_owned(),
                state: "running".to_owned(),
                is_default: true,
                ..Default::default()
            },
            SessionInfo {
                name: "dev".to_owned(),
                state: "running".to_owned(),
                is_default: false,
                ..Default::default()
            },
        ];
        // Intentionally collide IDs across sessions to verify composite keying.
        st.containers.insert(
            SessionTarget::Default,
            vec![
                ContainerSummary {
                    id: "c1".to_owned(),
                    name: "default-web".to_owned(),
                    image: "nginx:1".to_owned(),
                    state: ContainerState::Running,
                    ports: vec![ContainerPort {
                        host_ip: Some("127.0.0.1".to_owned()),
                        host_port: Some(8080),
                        container_port: Some(80),
                        protocol: PortProtocol::Tcp,
                    }],
                    networks: vec!["app-net".to_owned()],
                    mounts: vec![
                        "shared-vol:/data".to_owned(),
                        r"C:\host\dir:/mnt".to_owned(),
                    ],
                    ..Default::default()
                },
                ContainerSummary {
                    id: "stopped1".to_owned(),
                    name: "old-job".to_owned(),
                    image: "alpine:3".to_owned(),
                    state: ContainerState::Exited,
                    ports: vec![ContainerPort {
                        host_ip: Some("127.0.0.1".to_owned()),
                        host_port: Some(9999),
                        container_port: Some(9999),
                        protocol: PortProtocol::Tcp,
                    }],
                    ..Default::default()
                },
            ],
        );
        st.containers.insert(
            dev.clone(),
            vec![ContainerSummary {
                id: "c1".to_owned(),
                name: "dev-web".to_owned(),
                image: "nginx:2".to_owned(),
                state: ContainerState::Running,
                ports: vec![ContainerPort {
                    host_ip: Some("0.0.0.0".to_owned()),
                    host_port: Some(8081),
                    container_port: Some(80),
                    protocol: PortProtocol::Tcp,
                }],
                networks: vec!["app-net".to_owned()],
                mounts: vec!["shared-vol".to_owned()],
                ..Default::default()
            }],
        );
        st.images.insert(
            SessionTarget::Default,
            vec![ImageSummary {
                id: "img1".to_owned(),
                repository: "nginx".to_owned(),
                tag: "1".to_owned(),
                ..Default::default()
            }],
        );
        st.images.insert(
            dev.clone(),
            vec![ImageSummary {
                id: "img1".to_owned(),
                repository: "nginx".to_owned(),
                tag: "2".to_owned(),
                ..Default::default()
            }],
        );
        st.volumes.insert(
            SessionTarget::Default,
            vec![VolumeSummary {
                name: "shared-vol".to_owned(),
                driver: "guest".to_owned(),
                ..Default::default()
            }],
        );
        st.volumes.insert(
            dev.clone(),
            vec![VolumeSummary {
                name: "shared-vol".to_owned(),
                driver: "vhd".to_owned(),
                ..Default::default()
            }],
        );
        st.networks.insert(
            SessionTarget::Default,
            vec![NetworkSummary {
                id: "net1".to_owned(),
                name: "app-net".to_owned(),
                driver: "bridge".to_owned(),
                ..Default::default()
            }],
        );
        st.networks.insert(
            dev.clone(),
            vec![NetworkSummary {
                id: "net1".to_owned(),
                name: "app-net".to_owned(),
                driver: "bridge".to_owned(),
                ..Default::default()
            }],
        );
        st.container_stats.insert(
            SessionTarget::Default,
            vec![ContainerStats {
                id: "c1".to_owned(),
                name: "default-web".to_owned(),
                cpu_pct: 3.0,
                mem_usage_bytes: Some(16 * 1024 * 1024),
                ..Default::default()
            }],
        );
        st.container_stats.insert(
            dev.clone(),
            vec![ContainerStats {
                id: "c1".to_owned(),
                name: "dev-web".to_owned(),
                cpu_pct: 7.0,
                mem_usage_bytes: Some(32 * 1024 * 1024),
                ..Default::default()
            }],
        );
    }

    let dir = TempDir::new().expect("tempdir");
    let compose_path = dir.path().join("docker-compose.yml");
    std::fs::write(
        &compose_path,
        "services:\n  api:\n    image: alpine:latest\n",
    )
    .expect("write compose");
    let paths = AppPaths::for_root(dir.path().to_path_buf());
    let compose = ComposeEngine::new(paths, driver.clone());
    compose
        .import_file(&compose_path, Some("demo"), dev.clone())
        .expect("import compose");

    let activity = Arc::new(ActivityStore::new(dir.path().join("activity.jsonl")));
    let host = Arc::new(RecordingHost::default());
    let notifier = Arc::new(CountingNotifier::default());
    let monitor = Arc::new(
        StatusMonitor::new(driver.clone(), activity, host, notifier)
            .with_config(fast_config())
            .with_compose_engine(compose),
    );
    monitor.set_ui_visible(true);
    monitor.start();

    let default_c1 = ResourceKey::new(SessionTarget::Default, "c1");
    let dev_c1 = ResourceKey::new(dev.clone(), "c1");
    wait_until(Duration::from_secs(2), || {
        let s = monitor.snapshot();
        s.containers.len() == 3
            && s.sparklines.contains_key(&default_c1)
            && s.sparklines.contains_key(&dev_c1)
    })
    .await;

    let snap = monitor.snapshot();
    assert_eq!(snap.containers[&default_c1].name, "default-web");
    assert_eq!(snap.containers[&dev_c1].name, "dev-web");
    assert_eq!(snap.images.len(), 2);
    assert_eq!(
        snap.images[&ResourceKey::new(SessionTarget::Default, "img1")].tag,
        "1"
    );
    assert_eq!(snap.images[&ResourceKey::new(dev.clone(), "img1")].tag, "2");
    assert_eq!(snap.volumes.len(), 2);
    assert_eq!(snap.networks.len(), 2);
    assert_eq!(snap.compose_projects.len(), 1);
    assert_eq!(snap.compose_projects[0].name, "demo");

    // Endpoints include only running containers' published ports across both sessions.
    assert_eq!(snap.endpoints.len(), 2);
    assert!(snap.endpoints.iter().any(|e| e.host_port == 8080));
    assert!(snap.endpoints.iter().any(|e| e.host_port == 8081));
    assert!(snap.endpoints.iter().all(|e| e.host_port != 9999));

    // Volume/network users stay isolated per session; Windows bind mounts are ignored.
    let default_vol = ResourceKey::new(SessionTarget::Default, "shared-vol");
    let dev_vol = ResourceKey::new(dev.clone(), "shared-vol");
    assert_eq!(
        snap.volume_users.get(&default_vol),
        Some(&vec![default_c1.clone()])
    );
    assert_eq!(snap.volume_users.get(&dev_vol), Some(&vec![dev_c1.clone()]));
    assert_eq!(snap.volume_users.len(), 2);

    let default_net = ResourceKey::new(SessionTarget::Default, "net1");
    let dev_net = ResourceKey::new(dev.clone(), "net1");
    assert_eq!(
        snap.network_users.get(&default_net),
        Some(&vec![default_c1.clone()])
    );
    assert_eq!(
        snap.network_users.get(&dev_net),
        Some(&vec![dev_c1.clone()])
    );

    // Removing container from `dev` prunes its stale sparkline while keeping `default`.
    driver.state().containers.insert(dev.clone(), Vec::new());
    driver
        .state()
        .container_stats
        .insert(dev.clone(), Vec::new());
    monitor.request_refresh();
    wait_until(Duration::from_secs(2), || {
        !monitor.snapshot().sparklines.contains_key(&dev_c1)
    })
    .await;
    assert!(monitor.snapshot().sparklines.contains_key(&default_c1));

    monitor.shutdown();
    monitor.wait_stopped().await;
}

#[tokio::test]
async fn terminate_session_and_shutdown_all_wsl_call_distinct_driver_methods() {
    let dev = SessionTarget::Named("dev".to_owned());
    let driver = Arc::new(MockDriver::new());
    driver.state().sessions = vec![SessionInfo {
        name: "dev".to_owned(),
        state: "running".to_owned(),
        is_default: false,
        ..Default::default()
    }];

    let (_dir, _activity, _host, _notifier, monitor) = make_monitor(driver.clone(), fast_config());
    monitor.start();
    wait_until(Duration::from_secs(2), || {
        monitor.snapshot().engine_health == EngineHealth::Running
    })
    .await;

    driver.clear_recorded();
    monitor
        .start_session(dev.clone())
        .await
        .expect("start_session");
    let calls = driver.recorded_calls();
    assert!(
        calls
            .iter()
            .any(|c| c.op == "session_start" && c.session == dev),
        "start_session must call driver.session_start for target session"
    );

    driver.clear_recorded();
    monitor
        .terminate_session(dev.clone())
        .await
        .expect("terminate_session");
    let calls = driver.recorded_calls();
    assert!(
        calls
            .iter()
            .any(|c| c.op == "session_terminate" && c.session == dev),
        "terminate_session must call driver.session_terminate"
    );
    assert!(
        calls.iter().all(|c| c.op != "wsl_shutdown_all"),
        "terminate_session must NEVER call wsl_shutdown_all"
    );

    driver.clear_recorded();
    monitor.shutdown_all_wsl().await.expect("shutdown_all_wsl");
    let calls = driver.recorded_calls();
    assert!(
        calls.iter().any(|c| c.op == "wsl_shutdown_all"),
        "shutdown_all_wsl must call driver.wsl_shutdown_all"
    );

    monitor.shutdown();
    monitor.wait_stopped().await;
}

#[tokio::test]
async fn event_stream_per_session_reconnects_with_since_and_debounces_refresh() {
    let dev = SessionTarget::Named("dev".to_owned());
    let driver = Arc::new(MockDriver::new());
    {
        let mut st = driver.state();
        st.capabilities = caps_with_events();
        st.sessions = vec![
            SessionInfo {
                name: "default".to_owned(),
                state: "running".to_owned(),
                is_default: true,
                ..Default::default()
            },
            SessionInfo {
                name: "dev".to_owned(),
                state: "running".to_owned(),
                is_default: false,
                ..Default::default()
            },
        ];
        st.event_lines.push_back(vec![
            r#"{"Type":"container","Action":"start","time":1700000100,"Actor":{"ID":"c1","Attributes":{"name":"api"}}}"#.to_owned(),
            r#"{"Type":"container","Action":"exec_create: /bin/sh -c echo SUPER_SECRET_TOKEN","time":1700000101,"Actor":{"ID":"c1","Attributes":{"name":"api","command":"SECRET"}}}"#.to_owned(),
        ]);
        st.event_lines.push_back(vec![
            r#"{"Type":"network","Action":"create","time":1700000200,"Actor":{"ID":"n1","Attributes":{"name":"backend"}}}"#.to_owned(),
        ]);
    }

    let (_dir, activity, _host, _notifier, monitor) = make_monitor(driver.clone(), fast_config());
    monitor.start();

    wait_until(Duration::from_secs(2), || {
        activity.query(&ActivityFilter::default()).len() >= 3
            && driver
                .recorded_calls()
                .iter()
                .any(|c| c.op == "events_stream" && c.args == vec!["1700000101".to_owned()])
    })
    .await;

    let stream_calls: Vec<_> = driver
        .recorded_calls()
        .into_iter()
        .filter(|c| c.op == "events_stream")
        .collect();
    assert!(
        stream_calls
            .iter()
            .any(|c| c.session == SessionTarget::Default)
    );
    assert!(stream_calls.iter().any(|c| c.session == dev));

    // Confirm secret command payload was scrubbed before reaching snapshot activity.
    let entries = monitor.snapshot().activity.clone();
    assert!(!entries.is_empty());
    let serialized = serde_json::to_string(&entries).expect("serialize activity");
    assert!(!serialized.contains("SUPER_SECRET_TOKEN"));
    assert!(!serialized.contains("SECRET"));

    // Debounced refresh should have executed after events arrived.
    wait_until(Duration::from_secs(2), || {
        count_op(&driver, "container_list") >= 3
    })
    .await;

    monitor.shutdown();
    monitor.wait_stopped().await;
}

#[tokio::test]
async fn unexpected_stop_toast_respects_self_initiated_ttl_and_health_transitions() {
    let driver = Arc::new(MockDriver::new());
    {
        let mut st = driver.state();
        st.sessions = vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..Default::default()
        }];
        st.containers.insert(
            SessionTarget::Default,
            vec![
                ContainerSummary {
                    id: "c-self".to_owned(),
                    name: "planned".to_owned(),
                    state: ContainerState::Running,
                    ..Default::default()
                },
                ContainerSummary {
                    id: "c-crash".to_owned(),
                    name: "worker".to_owned(),
                    state: ContainerState::Running,
                    ..Default::default()
                },
            ],
        );
    }

    let (_dir, _activity, host, _notifier, monitor) = make_monitor(driver.clone(), fast_config());
    monitor.start();
    wait_until(Duration::from_secs(2), || {
        monitor.snapshot().containers.len() == 2
    })
    .await;

    // Record planned stop for c-self only; both transition to Exited.
    monitor.record_self_initiated_stop(&ResourceKey::new(SessionTarget::Default, "c-self"));
    driver.state().containers.insert(
        SessionTarget::Default,
        vec![
            ContainerSummary {
                id: "c-self".to_owned(),
                name: "planned".to_owned(),
                state: ContainerState::Exited,
                ..Default::default()
            },
            ContainerSummary {
                id: "c-crash".to_owned(),
                name: "worker".to_owned(),
                state: ContainerState::Exited,
                ..Default::default()
            },
        ],
    );
    monitor.request_refresh();
    wait_until(Duration::from_secs(2), || {
        host.toasts()
            .iter()
            .any(|(cat, _, body)| *cat == NotifyCategory::Container && body.contains("worker"))
    })
    .await;

    let container_toasts: Vec<_> = host
        .toasts()
        .into_iter()
        .filter(|(cat, _, _)| *cat == NotifyCategory::Container)
        .collect();
    assert_eq!(container_toasts.len(), 1);
    assert!(!container_toasts[0].2.contains("planned"));

    // Simulate Running -> Exited again within throttle window; still only 1 toast.
    driver.state().containers.insert(
        SessionTarget::Default,
        vec![ContainerSummary {
            id: "c-crash".to_owned(),
            name: "worker".to_owned(),
            state: ContainerState::Running,
            ..Default::default()
        }],
    );
    monitor.request_refresh();
    wait_until(Duration::from_secs(2), || {
        monitor
            .snapshot()
            .containers
            .get(&ResourceKey::new(SessionTarget::Default, "c-crash"))
            .is_some_and(|c| c.state == ContainerState::Running)
    })
    .await;
    driver.state().containers.insert(
        SessionTarget::Default,
        vec![ContainerSummary {
            id: "c-crash".to_owned(),
            name: "worker".to_owned(),
            state: ContainerState::Exited,
            ..Default::default()
        }],
    );
    monitor.request_refresh();
    wait_until(Duration::from_secs(2), || {
        monitor
            .snapshot()
            .containers
            .get(&ResourceKey::new(SessionTarget::Default, "c-crash"))
            .is_some_and(|c| c.state == ContainerState::Exited)
    })
    .await;
    assert_eq!(
        host.toasts()
            .into_iter()
            .filter(|(cat, _, _)| *cat == NotifyCategory::Container)
            .count(),
        1,
        "unexpected-stop toast must be throttled to at most once per minute"
    );

    // Health transitions: Running -> Unreachable -> Running emit Engine toasts.
    driver.inject_fault("session_list", MockFault::Timeout);
    monitor.request_refresh();
    wait_until(Duration::from_secs(2), || {
        monitor.snapshot().engine_health == EngineHealth::Unreachable
    })
    .await;
    assert!(
        host.toasts()
            .iter()
            .any(|(cat, title, _)| *cat == NotifyCategory::Engine && title.contains("unreachable"))
    );

    driver.clear_fault("session_list");
    monitor.request_refresh();
    wait_until(Duration::from_secs(2), || {
        monitor.snapshot().engine_health == EngineHealth::Running
    })
    .await;
    let engine_toasts: Vec<_> = host
        .toasts()
        .into_iter()
        .filter(|(cat, _, _)| *cat == NotifyCategory::Engine)
        .collect();
    assert_eq!(engine_toasts.len(), 2);

    monitor.shutdown();
    monitor.wait_stopped().await;
}

struct InFlightGuard(Arc<AtomicUsize>);

impl InFlightGuard {
    fn enter(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(counter))
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Default)]
struct OpGate {
    armed: Mutex<bool>,
    entered: AtomicUsize,
    in_flight: Arc<AtomicUsize>,
    release_notify: Notify,
}

impl OpGate {
    fn arm(&self) {
        *self.armed.lock() = true;
    }

    fn disarm(&self) {
        *self.armed.lock() = false;
        self.release_notify.notify_waiters();
    }

    fn entered_count(&self) -> usize {
        self.entered.load(Ordering::Acquire)
    }

    fn in_flight_count(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    async fn maybe_wait(&self) {
        if !*self.armed.lock() {
            return;
        }
        let _guard = InFlightGuard::enter(&self.in_flight);
        self.entered.fetch_add(1, Ordering::AcqRel);
        self.release_notify.notified().await;
    }
}

struct GatedDriver {
    inner: Arc<MockDriver>,
    events_gate: Arc<OpGate>,
    session_list_gate: Arc<OpGate>,
    container_list_gate: Arc<OpGate>,
    stats_gate: Arc<OpGate>,
    noop_session_start: bool,
}

impl GatedDriver {
    fn new(inner: Arc<MockDriver>) -> Self {
        Self {
            inner,
            events_gate: Arc::new(OpGate::default()),
            session_list_gate: Arc::new(OpGate::default()),
            container_list_gate: Arc::new(OpGate::default()),
            stats_gate: Arc::new(OpGate::default()),
            noop_session_start: false,
        }
    }

    fn with_noop_session_start(mut self) -> Self {
        self.noop_session_start = true;
        self
    }
}

#[async_trait]
impl WslcDriver for GatedDriver {
    async fn version(&self) -> Result<String, DriverError> {
        self.inner.version().await
    }
    async fn capabilities(&self) -> Result<EngineCapabilities, DriverError> {
        self.inner.capabilities().await
    }
    async fn info(&self, session: &SessionTarget) -> Result<EngineInfo, DriverError> {
        self.inner.info(session).await
    }
    async fn session_list(&self) -> Result<Vec<SessionInfo>, DriverError> {
        self.session_list_gate.maybe_wait().await;
        self.inner.session_list().await
    }
    async fn session_start(&self, session: &SessionTarget) -> Result<(), DriverError> {
        if self.noop_session_start {
            return Ok(());
        }
        self.inner.session_start(session).await
    }
    async fn session_terminate(&self, session: &SessionTarget) -> Result<(), DriverError> {
        self.inner.session_terminate(session).await
    }
    fn session_shell_interactive(&self, session: &SessionTarget) -> Result<(), DriverError> {
        self.inner.session_shell_interactive(session)
    }
    async fn events_stream(
        &self,
        session: &SessionTarget,
        opts: &EventsOptions,
    ) -> Result<ChildLineStream, DriverError> {
        self.events_gate.maybe_wait().await;
        self.inner.events_stream(session, opts).await
    }
    async fn settings_reset(&self) -> Result<(), DriverError> {
        self.inner.settings_reset().await
    }
    async fn wsl_shutdown_all(&self) -> Result<(), DriverError> {
        self.inner.wsl_shutdown_all().await
    }
    async fn container_list(
        &self,
        session: &SessionTarget,
        opts: &ListContainersOptions,
    ) -> Result<Vec<ContainerSummary>, DriverError> {
        self.container_list_gate.maybe_wait().await;
        self.inner.container_list(session, opts).await
    }
    async fn container_run(
        &self,
        session: &SessionTarget,
        opts: &RunContainerOptions,
    ) -> Result<String, DriverError> {
        self.inner.container_run(session, opts).await
    }
    async fn container_create(
        &self,
        session: &SessionTarget,
        opts: &RunContainerOptions,
    ) -> Result<String, DriverError> {
        self.inner.container_create(session, opts).await
    }
    async fn container_start(&self, session: &SessionTarget, id: &str) -> Result<(), DriverError> {
        self.inner.container_start(session, id).await
    }
    async fn container_stop(
        &self,
        session: &SessionTarget,
        id: &str,
        timeout_secs: Option<i64>,
    ) -> Result<(), DriverError> {
        self.inner.container_stop(session, id, timeout_secs).await
    }
    async fn container_restart(
        &self,
        session: &SessionTarget,
        id: &str,
        timeout_secs: Option<i64>,
    ) -> Result<(), DriverError> {
        self.inner
            .container_restart(session, id, timeout_secs)
            .await
    }
    async fn container_kill(
        &self,
        session: &SessionTarget,
        id: &str,
        signal: Option<&str>,
    ) -> Result<(), DriverError> {
        self.inner.container_kill(session, id, signal).await
    }
    async fn container_remove(
        &self,
        session: &SessionTarget,
        id: &str,
        force: bool,
        volumes: bool,
    ) -> Result<(), DriverError> {
        self.inner
            .container_remove(session, id, force, volumes)
            .await
    }
    async fn container_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError> {
        self.inner.container_prune(session, opts).await
    }
    async fn container_inspect(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<String, DriverError> {
        self.inner.container_inspect(session, id).await
    }
    async fn container_stats(
        &self,
        session: &SessionTarget,
        all: bool,
    ) -> Result<Vec<ContainerStats>, DriverError> {
        self.stats_gate.maybe_wait().await;
        self.inner.container_stats(session, all).await
    }
    async fn container_logs_stream(
        &self,
        session: &SessionTarget,
        opts: &LogsOptions,
    ) -> Result<ChildLineStream, DriverError> {
        self.inner.container_logs_stream(session, opts).await
    }
    async fn container_cp(
        &self,
        session: &SessionTarget,
        opts: &CopyFilesOptions,
    ) -> Result<(), DriverError> {
        self.inner.container_cp(session, opts).await
    }
    async fn container_export(
        &self,
        session: &SessionTarget,
        id: &str,
        output_path: &Path,
    ) -> Result<(), DriverError> {
        self.inner.container_export(session, id, output_path).await
    }
    async fn container_exec(
        &self,
        session: &SessionTarget,
        opts: &ExecCommandOptions,
    ) -> Result<ExecResult, DriverError> {
        self.inner.container_exec(session, opts).await
    }
    fn container_exec_interactive(
        &self,
        session: &SessionTarget,
        id: &str,
        shell_cmd: &[String],
    ) -> Result<(), DriverError> {
        self.inner
            .container_exec_interactive(session, id, shell_cmd)
    }
    fn container_attach_interactive(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<(), DriverError> {
        self.inner.container_attach_interactive(session, id)
    }
    async fn container_diff(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<Vec<DiffEntry>, DriverError> {
        self.inner.container_diff(session, id).await
    }
    async fn image_list(
        &self,
        session: &SessionTarget,
        opts: &ListImagesOptions,
    ) -> Result<Vec<ImageSummary>, DriverError> {
        self.inner.image_list(session, opts).await
    }
    async fn image_pull(
        &self,
        session: &SessionTarget,
        opts: &PullImageOptions,
    ) -> Result<ExecResult, DriverError> {
        self.inner.image_pull(session, opts).await
    }
    async fn image_build(
        &self,
        session: &SessionTarget,
        opts: &BuildImageOptions,
    ) -> Result<ExecResult, DriverError> {
        self.inner.image_build(session, opts).await
    }
    async fn image_tag(
        &self,
        session: &SessionTarget,
        source: &str,
        target: &str,
    ) -> Result<(), DriverError> {
        self.inner.image_tag(session, source, target).await
    }
    async fn image_push(
        &self,
        session: &SessionTarget,
        opts: &PushImageOptions,
    ) -> Result<ExecResult, DriverError> {
        self.inner.image_push(session, opts).await
    }
    async fn image_save(
        &self,
        session: &SessionTarget,
        images: &[String],
        output_path: &Path,
    ) -> Result<(), DriverError> {
        self.inner.image_save(session, images, output_path).await
    }
    async fn image_load(
        &self,
        session: &SessionTarget,
        input_path: &Path,
    ) -> Result<ExecResult, DriverError> {
        self.inner.image_load(session, input_path).await
    }
    async fn image_import(
        &self,
        session: &SessionTarget,
        tarball_path: &Path,
        image_ref: Option<&str>,
    ) -> Result<ExecResult, DriverError> {
        self.inner
            .image_import(session, tarball_path, image_ref)
            .await
    }
    async fn image_inspect(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<String, DriverError> {
        self.inner.image_inspect(session, id).await
    }
    async fn image_remove(
        &self,
        session: &SessionTarget,
        id: &str,
        force: bool,
        no_prune: bool,
    ) -> Result<(), DriverError> {
        self.inner.image_remove(session, id, force, no_prune).await
    }
    async fn image_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError> {
        self.inner.image_prune(session, opts).await
    }
    async fn volume_list(
        &self,
        session: &SessionTarget,
    ) -> Result<Vec<VolumeSummary>, DriverError> {
        self.inner.volume_list(session).await
    }
    async fn volume_create(
        &self,
        session: &SessionTarget,
        opts: &CreateVolumeOptions,
    ) -> Result<String, DriverError> {
        self.inner.volume_create(session, opts).await
    }
    async fn volume_inspect(
        &self,
        session: &SessionTarget,
        name: &str,
    ) -> Result<String, DriverError> {
        self.inner.volume_inspect(session, name).await
    }
    async fn volume_remove(
        &self,
        session: &SessionTarget,
        name: &str,
        force: bool,
    ) -> Result<(), DriverError> {
        self.inner.volume_remove(session, name, force).await
    }
    async fn volume_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError> {
        self.inner.volume_prune(session, opts).await
    }
    async fn network_list(
        &self,
        session: &SessionTarget,
    ) -> Result<Vec<NetworkSummary>, DriverError> {
        self.inner.network_list(session).await
    }
    async fn network_create(
        &self,
        session: &SessionTarget,
        opts: &CreateNetworkOptions,
    ) -> Result<String, DriverError> {
        self.inner.network_create(session, opts).await
    }
    async fn network_connect(
        &self,
        session: &SessionTarget,
        opts: &ConnectNetworkOptions,
    ) -> Result<(), DriverError> {
        self.inner.network_connect(session, opts).await
    }
    async fn network_disconnect(
        &self,
        session: &SessionTarget,
        network: &str,
        container: &str,
    ) -> Result<(), DriverError> {
        self.inner
            .network_disconnect(session, network, container)
            .await
    }
    async fn network_inspect(
        &self,
        session: &SessionTarget,
        name: &str,
    ) -> Result<String, DriverError> {
        self.inner.network_inspect(session, name).await
    }
    async fn network_remove(&self, session: &SessionTarget, name: &str) -> Result<(), DriverError> {
        self.inner.network_remove(session, name).await
    }
    async fn network_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError> {
        self.inner.network_prune(session, opts).await
    }
    async fn login_stdin(
        &self,
        session: &SessionTarget,
        creds: RegistryCredentials,
    ) -> Result<(), DriverError> {
        self.inner.login_stdin(session, creds).await
    }
    async fn logout(
        &self,
        session: &SessionTarget,
        server: Option<&str>,
    ) -> Result<(), DriverError> {
        self.inner.logout(session, server).await
    }
}

fn make_gated_monitor(
    driver: Arc<GatedDriver>,
) -> (
    TempDir,
    Arc<RecordingHost>,
    Arc<CountingNotifier>,
    Arc<StatusMonitor>,
) {
    let dir = TempDir::new().expect("tempdir");
    let activity = Arc::new(ActivityStore::new(dir.path().join("activity.jsonl")));
    let host = Arc::new(RecordingHost::default());
    let notifier = Arc::new(CountingNotifier::default());
    let monitor = Arc::new(
        StatusMonitor::new(driver, activity, host.clone(), notifier.clone())
            .with_config(fast_config()),
    );
    (dir, host, notifier, monitor)
}

#[tokio::test]
async fn shutdown_waits_for_event_stream_task_unwind_before_wait_stopped_returns() {
    let mock = Arc::new(MockDriver::new());
    {
        let mut st = mock.state();
        st.capabilities = caps_with_events();
        st.sessions = vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..Default::default()
        }];
    }

    let gated = Arc::new(GatedDriver::new(mock.clone()));
    gated.events_gate.arm();

    let (_dir, _host, _notifier, monitor) = make_gated_monitor(gated.clone());
    monitor.start();

    wait_until(Duration::from_secs(2), || {
        gated.events_gate.entered_count() >= 1 && gated.events_gate.in_flight_count() == 1
    })
    .await;

    // Call shutdown() BEFORE wait_stopped() — handles must be retained and awaited.
    monitor.shutdown();
    tokio::time::timeout(Duration::from_millis(500), monitor.wait_stopped())
        .await
        .expect("wait_stopped must return promptly after shutdown");
    assert_eq!(
        gated.events_gate.in_flight_count(),
        0,
        "event-stream task must be fully unwound before wait_stopped returns"
    );

    // Also verify retired handles when a session vanishes during reconcile.
    gated.events_gate.disarm();
    gated.events_gate.entered.store(0, Ordering::Release);
    gated.events_gate.arm();
    let (_dir2, _host2, _notifier2, monitor2) = make_gated_monitor(gated.clone());
    monitor2.start();
    wait_until(Duration::from_secs(2), || {
        gated.events_gate.in_flight_count() == 1
    })
    .await;
    mock.state().sessions.clear();
    monitor2.request_refresh();
    wait_until(Duration::from_secs(2), || {
        monitor2.snapshot().engine_health == EngineHealth::Idle
    })
    .await;
    tokio::time::timeout(Duration::from_millis(500), monitor2.wait_stopped())
        .await
        .expect("wait_stopped must complete promptly for retired stream");
    assert_eq!(
        gated.events_gate.in_flight_count(),
        0,
        "retired event-stream handle must be fully unwound before wait_stopped returns"
    );
}

#[tokio::test]
async fn shutdown_cancels_in_flight_inventory_and_stats_without_post_cancel_wake_or_toast() {
    // Part A: hung `session_list` during refresh_inventory.
    let mock_a = Arc::new(MockDriver::new());
    let gated_a = Arc::new(GatedDriver::new(mock_a.clone()));
    gated_a.session_list_gate.arm();
    let (_dir_a, host_a, notifier_a, monitor_a) = make_gated_monitor(gated_a.clone());
    monitor_a.start();
    wait_until(Duration::from_secs(2), || {
        gated_a.session_list_gate.in_flight_count() == 1
    })
    .await;
    let wakes_a = notifier_a.count();
    let toasts_a = host_a.toasts().len();

    monitor_a.shutdown();
    tokio::time::timeout(Duration::from_millis(500), monitor_a.wait_stopped())
        .await
        .expect("wait_stopped must cancel hung session_list promptly");
    assert_eq!(gated_a.session_list_gate.in_flight_count(), 0);
    gated_a.session_list_gate.disarm();
    sleep(Duration::from_millis(30)).await;
    assert_eq!(count_op(&mock_a, "container_list"), 0);
    assert_eq!(notifier_a.count(), wakes_a);
    assert_eq!(host_a.toasts().len(), toasts_a);

    // Part B: hung `container_stats` during poll_stats.
    let mock_b = Arc::new(MockDriver::new());
    {
        let mut st = mock_b.state();
        st.sessions = vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..Default::default()
        }];
        st.containers.insert(
            SessionTarget::Default,
            vec![ContainerSummary {
                id: "c1".to_owned(),
                name: "web".to_owned(),
                state: ContainerState::Running,
                ..Default::default()
            }],
        );
    }
    let gated_b = Arc::new(GatedDriver::new(mock_b));
    gated_b.stats_gate.arm();
    let (_dir_b, host_b, notifier_b, monitor_b) = make_gated_monitor(gated_b.clone());
    monitor_b.start();
    wait_until(Duration::from_secs(2), || {
        monitor_b.snapshot().engine_health == EngineHealth::Running
    })
    .await;
    monitor_b.set_ui_visible(true);
    wait_until(Duration::from_secs(2), || {
        gated_b.stats_gate.in_flight_count() == 1
    })
    .await;
    let wakes_b = notifier_b.count();
    let toasts_b = host_b.toasts().len();

    monitor_b.shutdown();
    tokio::time::timeout(Duration::from_millis(500), monitor_b.wait_stopped())
        .await
        .expect("wait_stopped must cancel hung container_stats promptly");
    assert_eq!(gated_b.stats_gate.in_flight_count(), 0);
    gated_b.stats_gate.disarm();
    sleep(Duration::from_millis(30)).await;
    assert_eq!(notifier_b.count(), wakes_b);
    assert_eq!(host_b.toasts().len(), toasts_b);

    // Part C: hung `container_list` after session_list succeeds must not publish/wake/toast.
    let mock_c = Arc::new(MockDriver::new());
    mock_c.state().sessions = vec![SessionInfo {
        name: "default".to_owned(),
        state: "running".to_owned(),
        is_default: true,
        ..Default::default()
    }];
    let gated_c = Arc::new(GatedDriver::new(mock_c));
    gated_c.container_list_gate.arm();
    let (_dir_c, host_c, notifier_c, monitor_c) = make_gated_monitor(gated_c.clone());
    monitor_c.start();
    wait_until(Duration::from_secs(2), || {
        gated_c.container_list_gate.in_flight_count() == 1
    })
    .await;
    let wakes_c = notifier_c.count();
    let toasts_c = host_c.toasts().len();

    monitor_c.shutdown();
    tokio::time::timeout(Duration::from_millis(500), monitor_c.wait_stopped())
        .await
        .expect("wait_stopped must cancel hung container_list promptly");
    assert_eq!(gated_c.container_list_gate.in_flight_count(), 0);
    gated_c.container_list_gate.disarm();
    sleep(Duration::from_millis(30)).await;
    assert_eq!(monitor_c.snapshot().engine_health, EngineHealth::Idle);
    assert_eq!(notifier_c.count(), wakes_c);
    assert_eq!(host_c.toasts().len(), toasts_c);
}

#[tokio::test]
async fn status_monitor_adopts_labeled_compose_projects_on_session_discovery() {
    let dir = TempDir::new().expect("tempdir");
    let paths = AppPaths::for_root(dir.path().to_path_buf());
    let driver = Arc::new(MockDriver::new());
    {
        let mut st = driver.state();
        st.sessions = vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..Default::default()
        }];
        let mut labels = BTreeMap::new();
        labels.insert(
            wslc_core::COMPOSE_PROJECT_LABEL.to_owned(),
            "adopted-stack".to_owned(),
        );
        labels.insert(
            wslc_core::COMPOSE_SERVICE_LABEL.to_owned(),
            "api".to_owned(),
        );
        st.containers.insert(
            SessionTarget::Default,
            vec![ContainerSummary {
                id: "c-adopted-1".to_owned(),
                name: "adopted-stack-api-1".to_owned(),
                image: "nginx:alpine".to_owned(),
                state: ContainerState::Running,
                labels,
                ..Default::default()
            }],
        );
    }

    let compose = ComposeEngine::new(paths, driver.clone());
    let activity = Arc::new(ActivityStore::new(dir.path().join("activity.jsonl")));
    let host = Arc::new(RecordingHost::default());
    let notifier = Arc::new(CountingNotifier::default());
    let monitor = Arc::new(
        StatusMonitor::new(driver.clone(), activity, host, notifier)
            .with_config(fast_config())
            .with_compose_engine(compose.clone()),
    );
    monitor.start();

    wait_until(Duration::from_secs(2), || {
        monitor
            .snapshot()
            .compose_projects
            .iter()
            .any(|p| p.name == "adopted-stack")
    })
    .await;

    let snap = monitor.snapshot();
    assert_eq!(snap.compose_projects.len(), 1);
    assert_eq!(snap.compose_projects[0].name, "adopted-stack");
    assert!(snap.compose_projects[0].spec.services.contains_key("api"));
    assert!(
        compose
            .get_project(&SessionTarget::Default, "adopted-stack")
            .expect("get adopted project")
            .is_some()
    );

    // Going idle and coming back with a second labeled stack adopts the new stack cleanly.
    driver.state().sessions.clear();
    monitor.request_refresh();
    wait_until(Duration::from_secs(2), || {
        monitor.snapshot().engine_health == EngineHealth::Idle
    })
    .await;

    {
        let mut st = driver.state();
        st.sessions = vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..Default::default()
        }];
        let mut labels = BTreeMap::new();
        labels.insert(
            wslc_core::COMPOSE_PROJECT_LABEL.to_owned(),
            "second-stack".to_owned(),
        );
        labels.insert(wslc_core::COMPOSE_SERVICE_LABEL.to_owned(), "db".to_owned());
        st.containers.insert(
            SessionTarget::Default,
            vec![ContainerSummary {
                id: "c-adopted-2".to_owned(),
                name: "second-stack-db-1".to_owned(),
                image: "postgres:16".to_owned(),
                state: ContainerState::Running,
                labels,
                ..Default::default()
            }],
        );
    }
    monitor.request_refresh();
    wait_until(Duration::from_secs(2), || {
        monitor
            .snapshot()
            .compose_projects
            .iter()
            .any(|p| p.name == "second-stack")
    })
    .await;

    monitor.shutdown();
    monitor.wait_stopped().await;
}

#[tokio::test]
async fn set_fallback_poll_interval_rearms_active_timer_at_runtime() {
    let driver = Arc::new(MockDriver::new());
    driver.state().sessions.clear();

    let mut slow = fast_config();
    slow.fallback_poll_interval = Duration::from_secs(60);
    let (_dir, _activity, _host, _notifier, monitor) = make_monitor(driver.clone(), slow);
    monitor.start();

    wait_until(Duration::from_secs(2), || {
        count_op(&driver, "session_list") >= 1
    })
    .await;
    let initial_polls = count_op(&driver, "session_list");

    // Shorten fallback poll interval dynamically from 60s to 40ms -> must wake & re-arm immediately!
    monitor.set_fallback_poll_interval(Duration::from_millis(40));
    wait_until(Duration::from_secs(1), || {
        count_op(&driver, "session_list") >= initial_polls + 3
    })
    .await;

    monitor.shutdown();
    monitor.wait_stopped().await;
}

#[tokio::test]
async fn start_session_after_terminate_restarts_idle_session_and_rejects_silent_noop() {
    // 1) After session termination leaves the engine idle, start_session must boot the session
    //    via `session_start` (not `info`) and transition the snapshot back to Running.
    let driver = Arc::new(MockDriver::new());
    driver.state().sessions = vec![SessionInfo {
        name: "default".to_owned(),
        state: "running".to_owned(),
        is_default: true,
        ..Default::default()
    }];

    let (_dir, _activity, _host, _notifier, monitor) = make_monitor(driver.clone(), fast_config());
    monitor.start();
    wait_until(Duration::from_secs(2), || {
        monitor.snapshot().engine_health == EngineHealth::Running
    })
    .await;

    // Simulate terminating the default session so `session_list` returns empty (Idle).
    driver.state().sessions.clear();
    monitor
        .terminate_session(SessionTarget::Default)
        .await
        .expect("terminate_session");
    assert_eq!(monitor.snapshot().engine_health, EngineHealth::Idle);
    assert!(monitor.snapshot().sessions.is_empty());

    // Starting the session must NOT call `info` (which does not boot sessions in wslc 3.0.5)
    // and must leave the engine Running with an active default session.
    driver.clear_recorded();
    monitor
        .start_session(SessionTarget::Default)
        .await
        .expect("start_session must succeed when driver activates default session");
    let calls = driver.recorded_calls();
    assert!(
        calls
            .iter()
            .any(|c| c.op == "session_start" && c.session == SessionTarget::Default),
        "start_session must invoke driver.session_start for default session, got: {calls:?}"
    );
    assert!(
        calls.iter().all(|c| c.op != "info"),
        "start_session must not rely on driver.info to boot a session, got: {calls:?}"
    );
    assert_eq!(monitor.snapshot().engine_health, EngineHealth::Running);
    assert!(
        monitor.snapshot().sessions.iter().any(|s| s.is_default),
        "default session must be active in refreshed snapshot"
    );

    monitor.shutdown();
    monitor.wait_stopped().await;
}

#[tokio::test]
async fn start_session_returns_error_when_session_remains_idle_after_noop_start() {
    let inner = Arc::new(MockDriver::new());
    inner.state().sessions.clear();
    let driver = Arc::new(GatedDriver::new(inner).with_noop_session_start());

    let dir = TempDir::new().expect("tempdir");
    let activity = Arc::new(ActivityStore::new(dir.path().join("activity.jsonl")));
    let host = Arc::new(RecordingHost::default());
    let notifier = Arc::new(CountingNotifier::default());
    let monitor =
        Arc::new(StatusMonitor::new(driver, activity, host, notifier).with_config(fast_config()));
    monitor.start();
    wait_until(Duration::from_secs(2), || {
        monitor.snapshot().engine_health == EngineHealth::Idle
    })
    .await;

    let err = monitor
        .start_session(SessionTarget::Default)
        .await
        .expect_err("start_session must NOT report Ok when session stays idle");
    assert!(
        err.to_string().contains("did not become active"),
        "unexpected error message: {err}"
    );
    assert_eq!(monitor.snapshot().engine_health, EngineHealth::Idle);

    monitor.shutdown();
    monitor.wait_stopped().await;
}

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use tempfile::tempdir;
use wslc_core::{
    AppPaths, COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL, ComposeEngine, CoreError,
    ReconcilePlan, ReviewSeverity, ServiceActionKind,
};
use wslc_driver::{
    BuildImageOptions, ConnectNetworkOptions, ContainerState, ContainerStats, ContainerSummary,
    CopyFilesOptions, CreateNetworkOptions, CreateVolumeOptions, DiffEntry, DriverError,
    EngineCapabilities, EngineInfo, EventsOptions, ExecCommandOptions, ExecResult, ImageSummary,
    ListContainersOptions, ListImagesOptions, LogsOptions, MockDriver, MockFault, NetworkSummary,
    PruneOptions, PullImageOptions, PushImageOptions, RegistryCredentials, RunContainerOptions,
    SessionInfo, SessionTarget, VolumeSummary, WslcDriver,
};

/// Test spy wrapping [`MockDriver`] so tests can inspect full typed options
/// (labels, mounts, network connects, pulls, builds) without altering `wslc-driver`.
#[derive(Clone)]
struct SpyDriver {
    inner: MockDriver,
    created: Arc<Mutex<Vec<RunContainerOptions>>>,
    networks_created: Arc<Mutex<Vec<CreateNetworkOptions>>>,
    networks_connected: Arc<Mutex<Vec<ConnectNetworkOptions>>>,
    volumes_created: Arc<Mutex<Vec<CreateVolumeOptions>>>,
    pulls: Arc<Mutex<Vec<PullImageOptions>>>,
    builds: Arc<Mutex<Vec<BuildImageOptions>>>,
    volumes_removed: Arc<Mutex<Vec<String>>>,
    networks_removed: Arc<Mutex<Vec<String>>>,
    containers_removed: Arc<Mutex<Vec<(String, bool)>>>,
}

impl SpyDriver {
    fn new(inner: MockDriver) -> Self {
        Self {
            inner,
            created: Arc::new(Mutex::new(Vec::new())),
            networks_created: Arc::new(Mutex::new(Vec::new())),
            networks_connected: Arc::new(Mutex::new(Vec::new())),
            volumes_created: Arc::new(Mutex::new(Vec::new())),
            pulls: Arc::new(Mutex::new(Vec::new())),
            builds: Arc::new(Mutex::new(Vec::new())),
            volumes_removed: Arc::new(Mutex::new(Vec::new())),
            networks_removed: Arc::new(Mutex::new(Vec::new())),
            containers_removed: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn clear_spy(&self) {
        self.inner.clear_recorded();
        self.created.lock().clear();
        self.networks_created.lock().clear();
        self.networks_connected.lock().clear();
        self.volumes_created.lock().clear();
        self.pulls.lock().clear();
        self.builds.lock().clear();
        self.volumes_removed.lock().clear();
        self.networks_removed.lock().clear();
        self.containers_removed.lock().clear();
    }
}

#[async_trait]
impl WslcDriver for SpyDriver {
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
        self.inner.session_list().await
    }
    async fn session_start(&self, session: &SessionTarget) -> Result<(), DriverError> {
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
    ) -> Result<wslc_driver::ChildLineStream, DriverError> {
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
        self.inner.container_list(session, opts).await
    }
    async fn container_run(
        &self,
        session: &SessionTarget,
        opts: &RunContainerOptions,
    ) -> Result<String, DriverError> {
        self.created.lock().push(opts.clone());
        self.inner.container_run(session, opts).await
    }
    async fn container_create(
        &self,
        session: &SessionTarget,
        opts: &RunContainerOptions,
    ) -> Result<String, DriverError> {
        self.created.lock().push(opts.clone());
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
        self.containers_removed
            .lock()
            .push((id.to_owned(), volumes));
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
        self.inner.container_stats(session, all).await
    }
    async fn container_logs_stream(
        &self,
        session: &SessionTarget,
        opts: &LogsOptions,
    ) -> Result<wslc_driver::ChildLineStream, DriverError> {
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
        self.pulls.lock().push(opts.clone());
        self.inner.image_pull(session, opts).await
    }
    async fn image_build(
        &self,
        session: &SessionTarget,
        opts: &BuildImageOptions,
    ) -> Result<ExecResult, DriverError> {
        self.builds.lock().push(opts.clone());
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
        self.volumes_created.lock().push(opts.clone());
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
        self.volumes_removed.lock().push(name.to_owned());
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
        self.networks_created.lock().push(opts.clone());
        self.inner.network_create(session, opts).await
    }
    async fn network_connect(
        &self,
        session: &SessionTarget,
        opts: &ConnectNetworkOptions,
    ) -> Result<(), DriverError> {
        self.networks_connected.lock().push(opts.clone());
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
        self.networks_removed.lock().push(name.to_owned());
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

fn full_caps() -> EngineCapabilities {
    let mut flags = BTreeMap::new();
    flags.insert(
        "container create".to_owned(),
        [
            "restart",
            "mount",
            "stop-timeout",
            "health-start-interval",
            "cap-add",
            "cap-drop",
            "cpus",
            "memory",
            "shm-size",
            "tmpfs",
            "ulimit",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>(),
    );
    flags.insert(
        "network create".to_owned(),
        ["ipv6"].into_iter().map(str::to_owned).collect(),
    );
    EngineCapabilities {
        raw_version: "wslc 3.1.0.0".to_owned(),
        parsed_version: None,
        subcommands: BTreeMap::new(),
        flags,
    }
}

fn compose_container(
    project: &str,
    service: &str,
    id: &str,
    state: ContainerState,
) -> ContainerSummary {
    let mut labels = BTreeMap::new();
    labels.insert(COMPOSE_PROJECT_LABEL.to_owned(), project.to_owned());
    labels.insert(COMPOSE_SERVICE_LABEL.to_owned(), service.to_owned());
    ContainerSummary {
        id: id.to_owned(),
        name: id.to_owned(),
        image: format!("{service}:latest"),
        state,
        status: state.to_string(),
        labels,
        ..ContainerSummary::default()
    }
}

fn action_for(plan: &ReconcilePlan, service: &str) -> ServiceActionKind {
    plan.actions
        .iter()
        .find(|a| a.service == service)
        .unwrap_or_else(|| panic!("missing action for service {service} in {plan:?}"))
        .kind
        .clone()
}

#[test]
fn parser_resolves_dotenv_interpolation_anchors_and_merge_keys_without_leaking_secrets() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().join("app"));
    let stack_dir = tmp.path().join("stack");
    fs::create_dir_all(&stack_dir).expect("mkdir");

    let secret_token = "SUPER_SECRET_TOKEN_DO_NOT_LEAK_9876";
    fs::write(
        stack_dir.join(".env"),
        format!("APP_ENV=staging\nEMPTY_VAL=\nOTHER_SECRET={secret_token}\nAPI_PORT=9090\n"),
    )
    .expect("write .env");

    // 1. Valid YAML exercising anchors, single & sequence << merge keys, and interpolation.
    let valid_yaml = r#"
x-defaults: &defaults
  restart: unless-stopped
  user: "1000:1000"
  environment:
    FROM_BASE: "base"

x-extra: &extra
  user: "2000:2000"
  shm_size: "128m"

services:
  api:
    <<: *defaults
    image: nginx:alpine
    user: "1001:1001"
    ports:
      - "${API_PORT:-8080}:80"
    environment:
      MODE: "${APP_ENV:-prod}"
      SIMPLE: "$APP_ENV"
      DEFAULT_EMPTY: "${EMPTY_VAL:-fallback}"
      KEEP_EMPTY: "${EMPTY_VAL-fallback}"
      ALT_SET: "${APP_ENV:+enabled}"
      ALT_UNSET: "${MISSING_VAR:+enabled}"
      ALT_EMPTY: "${EMPTY_VAL+present}"
      LITERAL: "$$100"
      EXPLICIT_ONLY: "ok"
  worker:
    <<: [*extra, *defaults]
    image: busybox:latest
"#;
    let compose_path = stack_dir.join("docker-compose.yml");
    fs::write(&compose_path, valid_yaml).expect("write compose");

    let driver = Arc::new(MockDriver::new());
    let engine = ComposeEngine::new(paths.clone(), driver.clone());
    let record = engine
        .import_file(&compose_path, Some("demo"), SessionTarget::Default)
        .expect("import valid compose");

    let api = record.spec.services.get("api").expect("api service");
    assert_eq!(api.restart.as_deref(), Some("unless-stopped"));
    // Explicit key overrides merged key.
    assert_eq!(api.user.as_deref(), Some("1001:1001"));
    assert_eq!(api.ports[0].published.as_deref(), Some("9090"));
    assert_eq!(api.ports[0].target, 80);
    assert_eq!(
        api.environment.get("MODE").map(String::as_str),
        Some("staging")
    );
    assert_eq!(
        api.environment.get("SIMPLE").map(String::as_str),
        Some("staging")
    );
    assert_eq!(
        api.environment.get("DEFAULT_EMPTY").map(String::as_str),
        Some("fallback")
    );
    assert_eq!(
        api.environment.get("KEEP_EMPTY").map(String::as_str),
        Some("")
    );
    assert_eq!(
        api.environment.get("ALT_SET").map(String::as_str),
        Some("enabled")
    );
    assert_eq!(
        api.environment.get("ALT_UNSET").map(String::as_str),
        Some("")
    );
    assert_eq!(
        api.environment.get("ALT_EMPTY").map(String::as_str),
        Some("present")
    );
    assert_eq!(
        api.environment.get("LITERAL").map(String::as_str),
        Some("$100")
    );

    let worker = record.spec.services.get("worker").expect("worker service");
    // Earlier element in sequence merge (*extra) takes precedence over later (*defaults).
    assert_eq!(worker.user.as_deref(), Some("2000:2000"));
    assert_eq!(worker.shm_size.as_deref(), Some("128m"));
    assert_eq!(worker.restart.as_deref(), Some("unless-stopped"));

    // 2. Missing required variable ${DB_PASS:?missing} must fail closed and never leak OTHER_SECRET.
    let missing_var_yaml = r#"
services:
  db:
    image: postgres:16
    environment:
      POSTGRES_PASSWORD: "${DB_PASS:?missing}"
      API_KEY: "${OTHER_SECRET}"
"#;
    let bad_path = stack_dir.join("missing.yml");
    fs::write(&bad_path, missing_var_yaml).expect("write missing.yml");
    let err = engine
        .import_file(&bad_path, Some("bad"), SessionTarget::Default)
        .expect_err("must fail on missing DB_PASS");
    let msg = err.to_string();
    assert!(
        msg.contains("DB_PASS"),
        "error should mention DB_PASS: {msg}"
    );
    assert!(
        !msg.contains(secret_token),
        "error must never leak OTHER_SECRET value: {msg}"
    );

    // 3. Malformed YAML fails closed.
    let malformed = stack_dir.join("malformed.yml");
    fs::write(&malformed, "services:\n  web: [unclosed\n").expect("write malformed");
    let err = engine
        .import_file(&malformed, Some("malformed"), SessionTarget::Default)
        .expect_err("malformed YAML must fail");
    assert!(!err.to_string().contains(secret_token));

    // 4. Unknown or recursive YAML alias fails closed.
    let unknown_alias = stack_dir.join("alias.yml");
    fs::write(
        &unknown_alias,
        "services:\n  web:\n    <<: *nonexistent\n    image: nginx\n",
    )
    .expect("write alias");
    let err = engine
        .import_file(&unknown_alias, Some("alias"), SessionTarget::Default)
        .expect_err("unknown alias must fail");
    assert!(!err.to_string().contains(secret_token));

    let recursive_alias = stack_dir.join("recursive.yml");
    fs::write(
        &recursive_alias,
        "x-loop: &loop\n  self: *loop\nservices:\n  web:\n    image: nginx\n",
    )
    .expect("write recursive alias");
    let err = engine
        .import_file(&recursive_alias, Some("recursive"), SessionTarget::Default)
        .expect_err("recursive alias must fail");
    assert!(!err.to_string().contains(secret_token));

    // 5. Persistence round-trip stores SessionTarget.
    let named_session = SessionTarget::Named("work".to_owned());
    engine
        .import_file(&compose_path, Some("work-demo"), named_session.clone())
        .expect("import named session");
    let loaded = engine
        .get_project(&named_session, "work-demo")
        .expect("get_project")
        .expect("record exists");
    assert_eq!(loaded.session, named_session);
    assert!(paths.compose_file().exists());
}

#[tokio::test]
async fn review_classifies_capabilities_and_relative_binds_and_blocks_cycles() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().join("app"));
    let stack_dir = tmp.path().join("stack");
    fs::create_dir_all(&stack_dir).expect("mkdir");

    let secret_env = "ULTRA_SECRET_ENV_VALUE_777";
    let yaml = format!(
        r#"
unknown_top_level: true
services:
  a:
    image: nginx:alpine
    restart: on-failure:3
    stop_grace_period: 15s
    cap_add: [NET_ADMIN]
    cap_drop: [ALL]
    cpus: "1.5"
    mem_limit: "512m"
    shm_size: "64m"
    mystery_field: 42
    profiles: [debug]
    environment:
      API_TOKEN: "{secret_env}"
    volumes:
      - "./data:/data:ro"
      - type: bind
        source: "../shared"
        target: "/shared"
        bind:
          create_host_path: false
      - type: volume
        source: "cache"
        target: "/cache"
        volume:
          nocopy: true
    networks:
      - missing_net
    depends_on:
      - b
  b:
    depends_on:
      - a
volumes:
  cache: {{}}
"#
    );
    let compose_path = stack_dir.join("compose.yml");
    fs::write(&compose_path, yaml).expect("write compose");

    let mock = MockDriver::new();
    let engine = ComposeEngine::new(paths, Arc::new(mock.clone()));
    let record = engine
        .import_file(&compose_path, Some("review-stack"), SessionTarget::Default)
        .expect("import");

    // Relative bind paths must resolve cleanly relative to compose file parent dir.
    let svc_a = record.spec.services.get("a").expect("service a");
    assert_eq!(
        svc_a.volumes[0].source.as_deref(),
        Some(stack_dir.join("data").to_string_lossy().as_ref())
    );
    assert_eq!(
        svc_a.volumes[1].source.as_deref(),
        Some(tmp.path().join("shared").to_string_lossy().as_ref())
    );

    // Review with full capabilities: restart is Supported.
    let review_full = engine.review(&record, &full_caps());
    assert!(review_full.has_blockers);
    assert!(
        review_full
            .items
            .iter()
            .any(|i| i.severity == ReviewSeverity::Blocked
                && i.message.to_lowercase().contains("cycle")),
        "expected cycle blocker: {:?}",
        review_full.items
    );
    assert!(
        review_full
            .items
            .iter()
            .any(|i| i.severity == ReviewSeverity::Blocked && i.message.contains("missing_net")),
        "expected missing network blocker: {:?}",
        review_full.items
    );
    assert!(
        review_full
            .items
            .iter()
            .any(|i| i.severity == ReviewSeverity::Blocked && i.scope.contains("b")),
        "expected missing image/build blocker for service b: {:?}",
        review_full.items
    );
    assert!(
        review_full
            .items
            .iter()
            .any(|i| i.severity == ReviewSeverity::Ignored
                && i.message.contains("bind.create_host_path")),
        "expected bind.create_host_path ignored warning: {:?}",
        review_full.items
    );
    assert!(
        review_full
            .items
            .iter()
            .any(|i| i.severity == ReviewSeverity::Ignored && i.message.contains("volume.nocopy")),
        "expected volume.nocopy ignored warning: {:?}",
        review_full.items
    );
    assert!(
        review_full
            .items
            .iter()
            .any(|i| i.severity == ReviewSeverity::Ignored && i.key.contains("unknown_top_level")),
        "expected unknown_top_level ignored warning: {:?}",
        review_full.items
    );
    assert!(
        review_full
            .items
            .iter()
            .any(|i| i.severity == ReviewSeverity::Ignored && i.key.contains("mystery_field")),
        "expected mystery_field ignored warning: {:?}",
        review_full.items
    );
    assert!(
        review_full
            .items
            .iter()
            .any(|i| i.severity == ReviewSeverity::Supported && i.key == "restart"),
        "expected restart Supported with full caps: {:?}",
        review_full.items
    );
    assert!(
        review_full.items.iter().any(|i| {
            i.severity == ReviewSeverity::Ignored
                && i.key == "profiles"
                && i.message.contains("unconditionally")
        }),
        "expected profiles Ignored warning: {:?}",
        review_full.items
    );

    // Flags advertised only on `container run` (not `container create`) must downgrade.
    let mut run_only_flags = BTreeMap::new();
    run_only_flags.insert(
        "container run".to_owned(),
        ["restart", "stop-timeout", "cpus", "memory", "shm-size"]
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>(),
    );
    let run_only_caps = EngineCapabilities {
        flags: run_only_flags,
        ..EngineCapabilities::default()
    };
    let review_run_only = engine.review(&record, &run_only_caps);
    for key in [
        "restart",
        "stop_grace_period",
        "cpus",
        "mem_limit",
        "shm_size",
    ] {
        assert!(
            review_run_only
                .items
                .iter()
                .any(|i| i.severity == ReviewSeverity::Approximated && i.key == key),
            "expected {key} Approximated when only `container run` advertises flag: {:?}",
            review_run_only.items
        );
    }

    // Review must NEVER leak environment values.
    let serialized = serde_json::to_string(&review_full).expect("serialize review");
    assert!(
        !serialized.contains(secret_env),
        "review leaked secret env value: {serialized}"
    );

    // Review with empty capabilities: restart & gated flags downgrade to Approximated.
    let review_empty = engine.review(&record, &EngineCapabilities::default());
    for key in [
        "restart",
        "stop_grace_period",
        "cap_add",
        "cap_drop",
        "cpus",
        "mem_limit",
        "shm_size",
    ] {
        assert!(
            review_empty
                .items
                .iter()
                .any(|i| i.severity == ReviewSeverity::Approximated && i.key == key),
            "expected {key} Approximated when cap absent: {:?}",
            review_empty.items
        );
    }

    // `up` must refuse to run when review has blockers.
    mock.state().capabilities = full_caps();
    let err = engine
        .up(&SessionTarget::Default, "review-stack", None)
        .await
        .expect_err("up must refuse blocked project");
    assert!(matches!(err, CoreError::Compose(_)));
    assert!(
        mock.recorded_calls()
            .iter()
            .all(|c| c.op != "container_create" && c.op != "container_run")
    );
}

#[tokio::test]
async fn reconcile_up_topologically_orders_dependencies_and_keeps_unchanged_services() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().join("app"));
    let stack_dir = tmp.path().join("stack");
    fs::create_dir_all(&stack_dir).expect("mkdir");

    let compose_path = stack_dir.join("compose.yml");
    let yaml_v1 = r#"
services:
  web:
    image: nginx:alpine
    depends_on:
      - api
  api:
    image: myorg/api:1
    environment:
      LOG_LEVEL: info
    depends_on:
      - db
  db:
    image: postgres:16
"#;
    fs::write(&compose_path, yaml_v1).expect("write v1");

    let mock = MockDriver::new();
    mock.state().capabilities = full_caps();
    let spy = SpyDriver::new(mock.clone());
    let engine = ComposeEngine::new(paths, Arc::new(spy.clone()));

    engine
        .import_file(&compose_path, Some("shop"), SessionTarget::Default)
        .expect("import v1");

    let plan1 = engine
        .up(&SessionTarget::Default, "shop", None)
        .await
        .expect("first up");
    assert_eq!(plan1.order, vec!["db", "api", "web"]);
    assert_eq!(action_for(&plan1, "db"), ServiceActionKind::Create);
    assert_eq!(action_for(&plan1, "api"), ServiceActionKind::Create);
    assert_eq!(action_for(&plan1, "web"), ServiceActionKind::Create);

    let created = spy.created.lock().clone();
    assert_eq!(created.len(), 3);
    assert_eq!(
        created[0]
            .labels
            .get(COMPOSE_SERVICE_LABEL)
            .map(String::as_str),
        Some("db")
    );
    assert_eq!(
        created[1]
            .labels
            .get(COMPOSE_SERVICE_LABEL)
            .map(String::as_str),
        Some("api")
    );
    assert_eq!(
        created[2]
            .labels
            .get(COMPOSE_SERVICE_LABEL)
            .map(String::as_str),
        Some("web")
    );
    for opts in &created {
        assert_eq!(
            opts.labels.get(COMPOSE_PROJECT_LABEL).map(String::as_str),
            Some("shop")
        );
    }

    // Populate live running containers matching what was created.
    mock.state().containers.insert(
        SessionTarget::Default,
        vec![
            compose_container("shop", "db", "shop-db-1", ContainerState::Running),
            compose_container("shop", "api", "shop-api-1", ContainerState::Running),
            compose_container("shop", "web", "shop-web-1", ContainerState::Running),
        ],
    );
    spy.clear_spy();

    // Second `up` unchanged: zero recreations.
    let plan2 = engine
        .up(&SessionTarget::Default, "shop", None)
        .await
        .expect("second up");
    assert_eq!(action_for(&plan2, "db"), ServiceActionKind::Keep);
    assert_eq!(action_for(&plan2, "api"), ServiceActionKind::Keep);
    assert_eq!(action_for(&plan2, "web"), ServiceActionKind::Keep);
    assert!(spy.created.lock().is_empty());
    assert!(spy.containers_removed.lock().is_empty());

    // Change only `api` env -> only `api` should be recreated.
    let yaml_v2 = yaml_v1.replace("LOG_LEVEL: info", "LOG_LEVEL: debug");
    fs::write(&compose_path, yaml_v2).expect("write v2");
    engine
        .import_file(&compose_path, Some("shop"), SessionTarget::Default)
        .expect("re-import v2");

    // Preserve applied_fingerprints across same-session re-import.
    let plan3 = engine
        .up(&SessionTarget::Default, "shop", None)
        .await
        .expect("third up");
    assert_eq!(action_for(&plan3, "db"), ServiceActionKind::Keep);
    assert_eq!(action_for(&plan3, "api"), ServiceActionKind::Recreate);
    assert_eq!(action_for(&plan3, "web"), ServiceActionKind::Keep);
    let created3 = spy.created.lock().clone();
    assert_eq!(created3.len(), 1);
    assert_eq!(
        created3[0]
            .labels
            .get(COMPOSE_SERVICE_LABEL)
            .map(String::as_str),
        Some("api")
    );
}

#[tokio::test]
async fn down_preserves_volumes_while_remove_respects_wslcr_guard() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().join("app"));
    let stack_dir = tmp.path().join("stack");
    fs::create_dir_all(&stack_dir).expect("mkdir");

    let compose_path = stack_dir.join("compose.yml");
    let yaml = r#"
services:
  db:
    image: postgres:16
    volumes:
      - data:/var/lib/postgresql/data
      - shared:/mnt/shared
    networks:
      - backend
networks:
  backend: {}
volumes:
  data: {}
  ext_shared:
    external: true
  shared:
    name: wslcr_shared_data
"#;
    fs::write(&compose_path, yaml).expect("write compose");

    let mock = MockDriver::new();
    mock.state().capabilities = full_caps();
    mock.state().containers.insert(
        SessionTarget::Default,
        vec![compose_container(
            "blog",
            "db",
            "blog-db-1",
            ContainerState::Running,
        )],
    );
    let mut net_labels = BTreeMap::new();
    net_labels.insert(COMPOSE_PROJECT_LABEL.to_owned(), "blog".to_owned());
    mock.state().networks.insert(
        SessionTarget::Default,
        vec![NetworkSummary {
            id: "net-1".to_owned(),
            name: "blog_backend".to_owned(),
            driver: "bridge".to_owned(),
            labels: net_labels.clone(),
            ..NetworkSummary::default()
        }],
    );
    mock.state().volumes.insert(
        SessionTarget::Default,
        vec![
            VolumeSummary {
                name: "blog_data".to_owned(),
                driver: "guest".to_owned(),
                labels: net_labels.clone(),
                ..VolumeSummary::default()
            },
            VolumeSummary {
                name: "ext_shared".to_owned(),
                driver: "guest".to_owned(),
                // Even if an external volume carries the project label, remove must skip it.
                labels: net_labels,
                ..VolumeSummary::default()
            },
            VolumeSummary {
                name: "wslcr_shared_data".to_owned(),
                driver: "guest".to_owned(),
                ..VolumeSummary::default()
            },
        ],
    );

    let spy = SpyDriver::new(mock.clone());
    let engine = ComposeEngine::new(paths, Arc::new(spy.clone()));
    engine
        .import_file(&compose_path, Some("blog"), SessionTarget::Default)
        .expect("import");

    // `down` removes containers and project networks without touching volumes.
    engine
        .down(&SessionTarget::Default, "blog")
        .await
        .expect("down");
    assert_eq!(spy.containers_removed.lock().len(), 1);
    assert!(
        !spy.containers_removed.lock()[0].1,
        "container_remove must not drop volumes"
    );
    assert_eq!(
        *spy.networks_removed.lock(),
        vec!["blog_backend".to_owned()]
    );
    assert!(
        spy.volumes_removed.lock().is_empty(),
        "down must preserve volumes"
    );

    // `remove(delete_volumes = true)` must skip external volumes even if labeled.
    spy.clear_spy();
    engine
        .remove(&SessionTarget::Default, "blog", true)
        .await
        .expect("remove succeeds without fault");
    let removed_vols = spy.volumes_removed.lock().clone();
    assert!(
        !removed_vols.iter().any(|v| v == "ext_shared"),
        "external volume must never be deleted: {removed_vols:?}"
    );
    assert_eq!(
        removed_vols,
        vec!["wslcr_shared_data".to_owned(), "blog_data".to_owned()]
    );

    // Re-import and verify `wslcr_*` safety guard propagates from driver.volume_remove.
    engine
        .import_file(&compose_path, Some("blog"), SessionTarget::Default)
        .expect("re-import");
    spy.clear_spy();
    mock.inject_fault(
        "volume_remove",
        MockFault::UnsafeRemoteVolumeOp {
            volume: "wslcr_shared_data".to_owned(),
            reason: "wslc-remote unavailable".to_owned(),
        },
    );
    let err = engine
        .remove(&SessionTarget::Default, "blog", true)
        .await
        .expect_err("wslcr_* safety guard must propagate error");
    assert!(matches!(
        err,
        CoreError::Driver(DriverError::UnsafeRemoteVolumeOp { .. })
    ));
    assert!(
        spy.volumes_removed
            .lock()
            .iter()
            .any(|v| v == "wslcr_shared_data"),
        "expected volume_remove delegation for wslcr_shared_data, got {:?}",
        *spy.volumes_removed.lock()
    );
}

#[tokio::test]
async fn up_waits_for_depends_on_conditions_and_applies_mirror_and_multi_network() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().join("app"));
    let stack_dir = tmp.path().join("stack");
    fs::create_dir_all(&stack_dir).expect("mkdir");

    let compose_path = stack_dir.join("compose.yml");
    let yaml = r#"
services:
  db:
    image: postgres:16
  migrate:
    image: busybox:latest
    depends_on:
      db:
        condition: service_healthy
  api:
    image: nginx:alpine
    depends_on:
      migrate:
        condition: service_completed_successfully
    networks:
      frontend:
        aliases: [gateway]
      backend:
        ipv4_address: 172.28.0.10
networks:
  frontend: {}
  backend: {}
"#;
    fs::write(&compose_path, yaml).expect("write compose");

    let mock = MockDriver::new();
    mock.state().capabilities = full_caps();
    // Simulate localized banner + array-wrapped inspect JSON (matches CliWslcDriver).
    let zh_banner = "版权所有 (C) Microsoft Corporation。\n隐私声明：https://aka.ms/privacy\n";
    mock.state().container_inspects.insert(
        wslc_driver::ResourceKey::new(SessionTarget::Default, "multi-db-1"),
        format!(
            "{zh_banner}[{{\"State\":{{\"Status\":\"running\",\"Health\":{{\"Status\":\"unhealthy\"}}}}}}]"
        ),
    );
    mock.state().container_inspects.insert(
        wslc_driver::ResourceKey::new(SessionTarget::Default, "multi-migrate-1"),
        format!("{zh_banner}[{{\"State\":{{\"Status\":\"exited\",\"ExitCode\":0}}}}]"),
    );

    let spy = SpyDriver::new(mock.clone());
    let engine = ComposeEngine::new(paths, Arc::new(spy.clone()));
    engine
        .import_file(&compose_path, Some("multi"), SessionTarget::Default)
        .expect("import");

    let err = engine
        .up(
            &SessionTarget::Default,
            "multi",
            Some("docker.m.daocloud.io"),
        )
        .await
        .expect_err("unhealthy dependency must fail up");
    assert!(matches!(err, CoreError::Compose(_)));

    // Empty inspect array must fail closed rather than silently succeeding.
    mock.state().container_inspects.insert(
        wslc_driver::ResourceKey::new(SessionTarget::Default, "multi-db-1"),
        format!("{zh_banner}[]"),
    );
    let err = engine
        .up(
            &SessionTarget::Default,
            "multi",
            Some("docker.m.daocloud.io"),
        )
        .await
        .expect_err("empty inspect array must fail closed");
    assert!(matches!(err, CoreError::Json(_)));

    // Now mark db healthy -> all three start, mirror rewrites image pulls, second network connects.
    spy.clear_spy();
    mock.state().container_inspects.insert(
        wslc_driver::ResourceKey::new(SessionTarget::Default, "multi-db-1"),
        format!(
            "{zh_banner}[{{\"State\":{{\"Status\":\"running\",\"Health\":{{\"Status\":\"healthy\"}}}}}}]"
        ),
    );
    engine
        .up(
            &SessionTarget::Default,
            "multi",
            Some("docker.m.daocloud.io"),
        )
        .await
        .expect("healthy up succeeds");

    let pulls = spy.pulls.lock().clone();
    assert!(
        pulls
            .iter()
            .any(|p| p.image == "docker.m.daocloud.io/library/postgres:16"),
        "expected mirrored pull, got {pulls:?}"
    );
    let connects = spy.networks_connected.lock().clone();
    assert_eq!(connects.len(), 1);
    assert_eq!(connects[0].network, "multi_frontend");
    assert_eq!(connects[0].aliases, vec!["gateway".to_owned()]);
}

#[tokio::test]
async fn adopt_existing_and_stop_restart_rebuild() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().join("app"));
    let stack_dir = tmp.path().join("stack");
    fs::create_dir_all(&stack_dir).expect("mkdir");

    let mock = MockDriver::new();
    mock.state().capabilities = full_caps();
    mock.state().containers.insert(
        SessionTarget::Default,
        vec![compose_container(
            "legacy",
            "web",
            "legacy-web-1",
            ContainerState::Running,
        )],
    );

    let spy = SpyDriver::new(mock.clone());
    let engine = ComposeEngine::new(paths, Arc::new(spy.clone()));

    let adopted = engine
        .adopt_existing(&SessionTarget::Default)
        .await
        .expect("adopt");
    assert_eq!(adopted.len(), 1);
    assert_eq!(adopted[0].name, "legacy");
    assert!(
        engine
            .get_project(&SessionTarget::Default, "legacy")
            .expect("get")
            .is_some()
    );

    engine
        .stop(&SessionTarget::Default, "legacy")
        .await
        .expect("stop");
    engine
        .restart(&SessionTarget::Default, "legacy")
        .await
        .expect("restart");
    let ops: Vec<String> = mock.recorded_calls().into_iter().map(|c| c.op).collect();
    assert!(ops.contains(&"container_stop".to_owned()));
    assert!(ops.contains(&"container_restart".to_owned()));

    // Test rebuild triggers image_build and recreates container.
    let compose_path = stack_dir.join("build.yml");
    fs::write(
        &compose_path,
        "services:\n  app:\n    build:\n      context: .\n      dockerfile: Dockerfile\n",
    )
    .expect("write build.yml");
    engine
        .import_file(&compose_path, Some("builder"), SessionTarget::Default)
        .expect("import builder");
    mock.state().containers.insert(
        SessionTarget::Default,
        vec![compose_container(
            "builder",
            "app",
            "builder-app-1",
            ContainerState::Running,
        )],
    );
    spy.clear_spy();
    engine
        .rebuild(&SessionTarget::Default, "builder", None)
        .await
        .expect("rebuild");
    assert_eq!(spy.builds.lock().len(), 1);
    assert_eq!(spy.created.lock().len(), 1);
}

#[tokio::test]
async fn exec_entrypoint_and_healthcheck_test_variants_preserve_args() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().join("app"));
    let stack_dir = tmp.path().join("stack");
    fs::create_dir_all(&stack_dir).expect("mkdir");

    let compose_path = stack_dir.join("compose.yml");
    let yaml = r#"
services:
  shell_hc:
    image: busybox:latest
    entrypoint: ["/bin/sh", "-c", "echo hi"]
    healthcheck:
      test: ["CMD-SHELL", "curl -f http://localhost"]
  cmd_hc:
    image: busybox:latest
    entrypoint: ["/app/bin"]
    command: ["--flag", "val"]
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost/a b"]
  disabled_hc:
    image: busybox:latest
    healthcheck:
      test: ["NONE"]
      start_interval: 5s
"#;
    fs::write(&compose_path, yaml).expect("write compose");

    let mock = MockDriver::new();
    mock.state().capabilities = full_caps();
    let spy = SpyDriver::new(mock);
    let engine = ComposeEngine::new(paths, Arc::new(spy.clone()));
    engine
        .import_file(&compose_path, Some("execform"), SessionTarget::Default)
        .expect("import");

    engine
        .up(&SessionTarget::Default, "execform", None)
        .await
        .expect("up");
    let created = spy.created.lock().clone();
    let by_svc = |name: &str| {
        created
            .iter()
            .find(|opts| opts.labels.get(COMPOSE_SERVICE_LABEL).map(String::as_str) == Some(name))
            .unwrap_or_else(|| panic!("missing created opts for {name}"))
    };

    let shell_hc = by_svc("shell_hc");
    assert_eq!(shell_hc.entrypoint.as_deref(), Some("/bin/sh"));
    assert_eq!(shell_hc.command, vec!["-c", "echo hi"]);
    assert_eq!(
        shell_hc.health_cmd.as_deref(),
        Some("curl -f http://localhost")
    );
    assert!(!shell_hc.no_healthcheck);

    let cmd_hc = by_svc("cmd_hc");
    assert_eq!(cmd_hc.entrypoint.as_deref(), Some("/app/bin"));
    assert_eq!(cmd_hc.command, vec!["--flag", "val"]);
    assert_eq!(
        cmd_hc.health_cmd.as_deref(),
        Some("'curl' '-f' 'http://localhost/a b'")
    );
    assert!(!cmd_hc.no_healthcheck);

    let disabled_hc = by_svc("disabled_hc");
    assert!(disabled_hc.no_healthcheck);
    assert!(disabled_hc.health_cmd.is_none());
    assert!(disabled_hc.health_start_interval.is_none());
}

#[tokio::test]
async fn multi_session_projects_with_same_name_stay_isolated() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().join("app"));
    let stack_dir = tmp.path().join("stack");
    fs::create_dir_all(&stack_dir).expect("mkdir");

    let compose_default = stack_dir.join("default.yml");
    let compose_dev = stack_dir.join("dev.yml");
    fs::write(
        &compose_default,
        "services:\n  web:\n    image: nginx:1.25\n",
    )
    .expect("write default");
    fs::write(&compose_dev, "services:\n  web:\n    image: nginx:1.27\n").expect("write dev");

    let dev = SessionTarget::Named("dev".to_owned());
    let mock = MockDriver::new();
    mock.state().capabilities = full_caps();
    mock.state().containers.insert(
        SessionTarget::Default,
        vec![compose_container(
            "shared-app",
            "api",
            "default-api-1",
            ContainerState::Running,
        )],
    );
    mock.state().containers.insert(
        dev.clone(),
        vec![compose_container(
            "shared-app",
            "api",
            "dev-api-1",
            ContainerState::Running,
        )],
    );

    let engine = ComposeEngine::new(paths, Arc::new(mock.clone()));
    engine
        .import_file(&compose_default, Some("app"), SessionTarget::Default)
        .expect("import default");
    engine
        .import_file(&compose_dev, Some("app"), dev.clone())
        .expect("import dev");

    let rec_default = engine
        .get_project(&SessionTarget::Default, "app")
        .expect("get default")
        .expect("default exists");
    let rec_dev = engine
        .get_project(&dev, "app")
        .expect("get dev")
        .expect("dev exists");
    assert_eq!(
        rec_default.spec.services["web"].image.as_deref(),
        Some("nginx:1.25")
    );
    assert_eq!(
        rec_dev.spec.services["web"].image.as_deref(),
        Some("nginx:1.27")
    );

    // Adopting `shared-app` in Default must not block adopting `shared-app` in `dev`.
    let adopted_default = engine
        .adopt_existing(&SessionTarget::Default)
        .await
        .expect("adopt default");
    let adopted_dev = engine.adopt_existing(&dev).await.expect("adopt dev");
    assert_eq!(adopted_default.len(), 1);
    assert_eq!(adopted_dev.len(), 1);
    assert_eq!(engine.list_projects().expect("list").len(), 4);

    // Removing `app` from `dev` must leave `app` in `Default` intact.
    engine
        .remove(&dev, "app", false)
        .await
        .expect("remove dev app");
    assert!(
        engine
            .get_project(&dev, "app")
            .expect("get dev after remove")
            .is_none()
    );
    assert!(
        engine
            .get_project(&SessionTarget::Default, "app")
            .expect("get default after remove")
            .is_some()
    );
}

#[tokio::test]
async fn partial_up_failure_persists_earlier_fingerprints_and_recreate_pulls_before_remove() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().join("app"));
    let stack_dir = tmp.path().join("stack");
    fs::create_dir_all(&stack_dir).expect("mkdir");

    let compose_path = stack_dir.join("compose.yml");
    fs::write(
        &compose_path,
        r#"
services:
  db:
    image: postgres:16
  api:
    image: myorg/api:1
    depends_on:
      - db
"#,
    )
    .expect("write v1");

    let mock = MockDriver::new();
    mock.state().capabilities = full_caps();
    // Simulate `db` succeeding and `api` failing on `container_create` via image_pull?
    // Use `image_pull` fault after `db` is already cached locally so `db` completes and `api` fails.
    mock.state().images.insert(
        SessionTarget::Default,
        vec![ImageSummary {
            id: "img-db".to_owned(),
            repository: "postgres".to_owned(),
            tag: "16".to_owned(),
            repo_tags: vec!["postgres:16".to_owned()],
            ..ImageSummary::default()
        }],
    );
    mock.inject_fault(
        "image_pull",
        MockFault::NonZeroExit {
            cmd: "wslc image pull".to_owned(),
            code: Some(1),
            stderr: "registry unreachable".to_owned(),
        },
    );

    let spy = SpyDriver::new(mock.clone());
    let engine = ComposeEngine::new(paths, Arc::new(spy.clone()));
    engine
        .import_file(&compose_path, Some("partial"), SessionTarget::Default)
        .expect("import");

    let err = engine
        .up(&SessionTarget::Default, "partial", None)
        .await
        .expect_err("api pull failure must fail up");
    assert!(matches!(
        err,
        CoreError::Driver(DriverError::NonZeroExit { .. })
    ));

    // `db` fingerprint must already be persisted despite `api` failing.
    let saved = engine
        .get_project(&SessionTarget::Default, "partial")
        .expect("get")
        .expect("exists");
    assert!(
        saved.applied_fingerprints.contains_key("db"),
        "expected db fingerprint to be persisted after partial failure"
    );
    assert!(!saved.applied_fingerprints.contains_key("api"));

    // Next `up` with `db` live and `image_pull` fixed keeps `db` and creates only `api`.
    mock.state().containers.insert(
        SessionTarget::Default,
        vec![compose_container(
            "partial",
            "db",
            "partial-db-1",
            ContainerState::Running,
        )],
    );
    mock.clear_fault("image_pull");
    spy.clear_spy();
    let plan_retry = engine
        .up(&SessionTarget::Default, "partial", None)
        .await
        .expect("retry up succeeds");
    assert_eq!(action_for(&plan_retry, "db"), ServiceActionKind::Keep);
    assert_eq!(action_for(&plan_retry, "api"), ServiceActionKind::Create);

    // Now test Recreate safety: pull failure for `api:2` must leave old `api` container untouched.
    mock.state().containers.insert(
        SessionTarget::Default,
        vec![
            compose_container("partial", "db", "partial-db-1", ContainerState::Running),
            compose_container("partial", "api", "partial-api-1", ContainerState::Running),
        ],
    );
    fs::write(
        &compose_path,
        r#"
services:
  db:
    image: postgres:16
  api:
    image: myorg/api:2
    depends_on:
      - db
"#,
    )
    .expect("write v2");
    engine
        .import_file(&compose_path, Some("partial"), SessionTarget::Default)
        .expect("re-import v2");
    mock.inject_fault(
        "image_pull",
        MockFault::NonZeroExit {
            cmd: "wslc image pull".to_owned(),
            code: Some(1),
            stderr: "manifest unknown".to_owned(),
        },
    );
    spy.clear_spy();
    let err = engine
        .up(&SessionTarget::Default, "partial", None)
        .await
        .expect_err("recreate pull failure must fail");
    assert!(matches!(
        err,
        CoreError::Driver(DriverError::NonZeroExit { .. })
    ));
    assert!(
        spy.containers_removed.lock().is_empty(),
        "old container must not be removed when image pull fails"
    );
    assert!(
        mock.recorded_calls()
            .iter()
            .all(|c| c.op != "container_stop"),
        "old container must not be stopped when image pull fails"
    );
}

#[tokio::test]
async fn compose_projects_json_never_persists_secrets_and_reparses_live_env() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().join("app"));
    let stack_dir = tmp.path().join("secret-stack");
    fs::create_dir_all(&stack_dir).expect("mkdir");

    let db_secret_v1 = "TOP_SECRET_DB_PASSWORD_V1_998877";
    let build_secret_v1 = "TOP_SECRET_BUILD_ARG_TOKEN_112233";
    fs::write(
        stack_dir.join(".env"),
        format!("DB_PASS={db_secret_v1}\nBUILD_TOKEN={build_secret_v1}\n"),
    )
    .expect("write .env v1");

    let compose_path = stack_dir.join("docker-compose.yml");
    fs::write(
        &compose_path,
        r#"
services:
  db:
    image: postgres:16
    environment:
      POSTGRES_PASSWORD: "${DB_PASS}"
      STATIC_KEY: "visible"
  app:
    build:
      context: .
      args:
        NPM_TOKEN: "${BUILD_TOKEN}"
    environment:
      DB_PASS: "${DB_PASS}"
"#,
    )
    .expect("write compose");

    let mock = MockDriver::new();
    mock.state().capabilities = full_caps();
    let spy = SpyDriver::new(mock.clone());
    let engine = ComposeEngine::new(paths.clone(), Arc::new(spy.clone()));

    engine
        .import_file(&compose_path, Some("vault"), SessionTarget::Default)
        .expect("import");

    // Immediately after import, compose-projects.json must not contain either secret.
    let disk_after_import =
        fs::read_to_string(paths.compose_file()).expect("read compose-projects.json");
    assert!(
        !disk_after_import.contains(db_secret_v1),
        "compose-projects.json leaked DB_PASS after import"
    );
    assert!(
        !disk_after_import.contains(build_secret_v1),
        "compose-projects.json leaked BUILD_TOKEN after import"
    );

    // `up` re-parses source_path + .env so runtime containers & builds receive the real secrets.
    engine
        .up(&SessionTarget::Default, "vault", None)
        .await
        .expect("up v1");
    let builds = spy.builds.lock().clone();
    assert_eq!(builds.len(), 1);
    assert!(
        builds[0]
            .build_args
            .contains(&("NPM_TOKEN".to_owned(), build_secret_v1.to_owned())),
        "image_build should receive live build arg from .env: {:?}",
        builds[0].build_args
    );
    let created = spy.created.lock().clone();
    let db_opts = created
        .iter()
        .find(|o| o.labels.get(COMPOSE_SERVICE_LABEL).map(String::as_str) == Some("db"))
        .expect("db created");
    assert!(
        db_opts
            .env
            .contains(&("POSTGRES_PASSWORD".to_owned(), db_secret_v1.to_owned())),
        "container_create should receive live env secret from .env: {:?}",
        db_opts.env
    );

    // After `up`, compose-projects.json STILL must not contain any plaintext secret.
    let disk_after_up =
        fs::read_to_string(paths.compose_file()).expect("read compose-projects.json after up");
    assert!(
        !disk_after_up.contains(db_secret_v1),
        "compose-projects.json leaked DB_PASS after up"
    );
    assert!(
        !disk_after_up.contains(build_secret_v1),
        "compose-projects.json leaked BUILD_TOKEN after up"
    );

    // Populate live containers and rotate DB_PASS in `.env` WITHOUT re-importing.
    mock.state().containers.insert(
        SessionTarget::Default,
        vec![
            compose_container("vault", "db", "vault-db-1", ContainerState::Running),
            compose_container("vault", "app", "vault-app-1", ContainerState::Running),
        ],
    );
    // Unchanged `.env` -> Keep both services.
    let unchanged_plan = engine
        .plan_up(&SessionTarget::Default, "vault")
        .await
        .expect("plan unchanged");
    assert_eq!(action_for(&unchanged_plan, "db"), ServiceActionKind::Keep);
    assert_eq!(action_for(&unchanged_plan, "app"), ServiceActionKind::Keep);

    // Rotate only DB_PASS in `.env` -> `plan_up` automatically detects drift via live re-parse.
    let db_secret_v2 = "ROTATED_SECRET_DB_PASSWORD_V2_445566";
    fs::write(
        stack_dir.join(".env"),
        format!("DB_PASS={db_secret_v2}\nBUILD_TOKEN={build_secret_v1}\n"),
    )
    .expect("write .env v2");
    let rotated_plan = engine
        .plan_up(&SessionTarget::Default, "vault")
        .await
        .expect("plan rotated");
    assert_eq!(action_for(&rotated_plan, "db"), ServiceActionKind::Recreate);
    assert_eq!(
        action_for(&rotated_plan, "app"),
        ServiceActionKind::Recreate
    );

    spy.clear_spy();
    engine
        .up(&SessionTarget::Default, "vault", None)
        .await
        .expect("up v2");
    let created_v2 = spy.created.lock().clone();
    let db_opts_v2 = created_v2
        .iter()
        .find(|o| o.labels.get(COMPOSE_SERVICE_LABEL).map(String::as_str) == Some("db"))
        .expect("db recreated");
    assert!(
        db_opts_v2
            .env
            .contains(&("POSTGRES_PASSWORD".to_owned(), db_secret_v2.to_owned()))
    );
    let disk_after_v2 = fs::read_to_string(paths.compose_file()).expect("read disk v2");
    assert!(!disk_after_v2.contains(db_secret_v2));
    assert!(!disk_after_v2.contains(build_secret_v1));
}

#[tokio::test]
async fn prepare_service_image_uses_local_unmirrored_image_when_present() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().join("app"));
    let stack_dir = tmp.path().join("mirror-local");
    fs::create_dir_all(&stack_dir).expect("mkdir");

    let compose_path = stack_dir.join("docker-compose.yml");
    fs::write(
        &compose_path,
        r#"
services:
  web:
    image: nginx:alpine
"#,
    )
    .expect("write compose");

    let mock = MockDriver::new();
    mock.state().capabilities = full_caps();
    // Local engine already has un-mirrored `nginx:alpine`.
    mock.state().images.insert(
        SessionTarget::Default,
        vec![ImageSummary {
            id: "sha256:localnginx".to_owned(),
            repository: "nginx".to_owned(),
            tag: "alpine".to_owned(),
            repo_tags: vec!["nginx:alpine".to_owned()],
            ..ImageSummary::default()
        }],
    );

    let spy = SpyDriver::new(mock);
    let engine = ComposeEngine::new(paths, Arc::new(spy.clone()));
    engine
        .import_file(&compose_path, Some("localimg"), SessionTarget::Default)
        .expect("import");

    engine
        .up(
            &SessionTarget::Default,
            "localimg",
            Some("docker.m.daocloud.io"),
        )
        .await
        .expect("up with local image and mirror");

    assert!(
        spy.pulls.lock().is_empty(),
        "must not pull when local un-mirrored image already exists: {:?}",
        *spy.pulls.lock()
    );
    let created = spy.created.lock().clone();
    assert_eq!(created.len(), 1);
    assert_eq!(
        created[0].image, "nginx:alpine",
        "must pass local un-mirrored image ref instead of rewritten mirror tag"
    );
}

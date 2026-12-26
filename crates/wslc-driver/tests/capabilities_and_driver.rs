use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use wslc_driver::model::{ContainerState, ContainerSummary, ExecResult};
use wslc_driver::{
    BuildImageOptions, CapabilityProbe, CliWslcDriver, CopyFilesOptions, CreateNetworkOptions,
    DEFAULT_MUTATION_TIMEOUT, DiffEntry, DiffKind, DriverError, EngineCapabilities, EventsOptions,
    ExecCommandOptions, HelpRunner, ListContainersOptions, ListImagesOptions, LogsOptions,
    MockDriver, MockFault, ProcessExecutor, PruneOptions, PullImageOptions, RegistryCredentials,
    RemoteLifecycleHook, ResourceKey, RunContainerOptions, SecretStdin, SessionTarget, WslcDriver,
    build_build_args, build_cp_args, build_create_network_args, build_events_args, build_exec_spec,
    build_list_containers_args, build_list_images_args, build_login_args, build_logs_args,
    build_pull_args, build_restart_args, build_run_args, build_session_start_args, build_stop_args,
    parse_diff_output, parse_session_list_output,
};

const CHINESE_ROOT_HELP_3_0_5: &str = r#"版权所有 (c) Microsoft Corporation。保留所有权利。
有关此产品的隐私信息，请访问 https://aka.ms/privacy。

WSLC 是适用于 Linux 的 Windows 子系统容器 CLI 工具。它通过命令行实现与 WSL 容器的管理和交互。

使用情况: wslc [全局选项] [<命令>] [选项]

命令:
  container  管理容器。
  image      管理映像。
  network    管理网络。
  registry   管理注册表凭据。
  settings   在默认编辑器中打开设置文件。
  system     系统级命令
  volume     管理卷。
  events     监视容器事件。
  info       显示系统信息。

选项:
  -v  --version  显示此工具的版本信息
  -?  --help     显示选定命令的帮助信息

'wslc' 的全局选项:
      --session  指定要使用的会话
"#;

const CHINESE_CONTAINER_HELP_3_0_5: &str = r#"版权所有 (c) Microsoft Corporation。保留所有权利。
有关此产品的隐私信息，请访问 https://aka.ms/privacy。

管理 WSL 容器的生命周期，包括创建、启动、停止和删除它们。

使用情况: wslc container [<命令>] [选项]

命令:
  attach   附加到容器。
  cp       在容器和本地文件系统之间复制文件。
  create   创建容器。
  exec     在正在运行的容器中执行命令。
  export   将容器的文件系统导出为 tar 存档。
  inspect  检查容器。
  kill     终止一个或多个正在运行的容器。
  logs     查看容器日志。
  list     列出容器。
  prune    移除所有已停止的容器。
  remove   移除容器。
  restart  重新启动容器。
  run      运行容器。
  start    启动容器。
  stats    显示容器资源使用统计信息。
  stop     停止容器。

选项:
  -?  --help     显示选定命令的帮助信息

'wslc' 的全局选项:
      --session  指定要使用的会话
"#;

const CHINESE_CONTAINER_HELP_FUTURE: &str = r#"版权所有 (c) Microsoft Corporation。保留所有权利。
有关此产品的隐私信息，请访问 https://aka.ms/privacy。

命令:
  attach   附加到容器。
  cp       在容器和本地文件系统之间复制文件。
  diff     检查容器文件系统上的更改。
  list     列出容器。
  run      运行容器。
"#;

const CHINESE_RUN_HELP_3_0_5: &str = r#"版权所有 (c) Microsoft Corporation。保留所有权利。
有关此产品的隐私信息，请访问 https://aka.ms/privacy。

运行容器。默认情况下，容器在前台启动；使用 --detach 在后台运行。

使用情况: wslc container run [选项] <image> [<command>] [<arguments>...]

选项:
      --cpus                 CPU 数(例如 0.5、1、2.5)
  -d  --detach               在分离模式下运行容器
  -e  --env                  环境变量的 Key=Value 对
  -l  --label                在对象上设置元数据
  -m  --memory               内存限制(例如 512M、1G)
      --mount                将文件系统挂载附加到容器
      --name                 容器的名称
      --network              将容器连接到网络
  -p  --publish              将端口从容器发布到主机
      --rm                   在容器停止后将其移除
      --restart              容器退出时应用的重启策略
      --stop-timeout         在终止容器前停止容器的超时时间(以秒为单位)(-1 表示无超时)
  -v  --volume               将装载卷绑定到容器
  -w  --workdir              容器内的工作目录
  -?  --help                 显示选定命令的帮助信息

'wslc' 的全局选项:
      --session              指定要使用的会话
"#;

struct ScriptedHelpRunner {
    version: Mutex<String>,
    responses: Mutex<HashMap<Vec<String>, String>>,
    transient_errors: Mutex<HashMap<Vec<String>, bool>>,
    calls: Mutex<Vec<Vec<String>>>,
    in_flight: AtomicUsize,
    peak_in_flight: AtomicUsize,
    delay: Duration,
}

impl ScriptedHelpRunner {
    fn new(version: &str, responses: HashMap<Vec<String>, String>) -> Self {
        Self {
            version: Mutex::new(version.to_owned()),
            responses: Mutex::new(responses),
            transient_errors: Mutex::new(HashMap::new()),
            calls: Mutex::new(Vec::new()),
            in_flight: AtomicUsize::new(0),
            peak_in_flight: AtomicUsize::new(0),
            delay: Duration::ZERO,
        }
    }

    fn set_transient_timeout(&self, args: Vec<String>, active: bool) {
        if active {
            self.transient_errors.lock().insert(args, true);
        } else {
            self.transient_errors.lock().remove(&args);
        }
    }

    fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    fn set_version(&self, version: &str) {
        *self.version.lock() = version.to_owned();
    }

    fn set_response(&self, args: Vec<String>, stdout: String) {
        self.responses.lock().insert(args, stdout);
    }

    fn call_count(&self) -> usize {
        self.calls.lock().len()
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().clone()
    }

    fn peak_concurrency(&self) -> usize {
        self.peak_in_flight.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl HelpRunner for ScriptedHelpRunner {
    async fn run(&self, _exe: &Path, args: &[String]) -> Result<ExecResult, DriverError> {
        let current = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak_in_flight.fetch_max(current, Ordering::SeqCst);
        self.calls.lock().push(args.to_vec());

        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }

        if self.transient_errors.lock().contains_key(args) {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            return Err(DriverError::Timeout);
        }

        let stdout = if args == ["--version"] {
            self.version.lock().clone()
        } else {
            self.responses.lock().get(args).cloned().unwrap_or_default()
        };

        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok(ExecResult {
            exit_code: Some(0),
            stdout,
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        })
    }
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn base_3_0_5_responses() -> HashMap<Vec<String>, String> {
    let mut map = HashMap::new();
    map.insert(svec(&["--help"]), CHINESE_ROOT_HELP_3_0_5.to_owned());
    map.insert(
        svec(&["container", "--help"]),
        CHINESE_CONTAINER_HELP_3_0_5.to_owned(),
    );
    map.insert(
        svec(&["container", "run", "--help"]),
        CHINESE_RUN_HELP_3_0_5.to_owned(),
    );
    map.insert(
        svec(&["container", "list", "--help"]),
        "选项:\n  -a  --all  所有\n  -s  --size  大小\n      --format  格式\n".to_owned(),
    );
    map.insert(
        svec(&["container", "stop", "--help"]),
        "选项:\n  -t  --time  秒\n".to_owned(),
    );
    map.insert(
        svec(&["container", "restart", "--help"]),
        "选项:\n  -t  --timeout  秒\n".to_owned(),
    );
    map.insert(
        svec(&["container", "cp", "--help"]),
        "选项:\n  -L  --follow-link  链接\n".to_owned(),
    );
    map.insert(
        svec(&["image", "list", "--help"]),
        "选项:\n      --digests  摘要\n      --format  格式\n".to_owned(),
    );
    map.insert(
        svec(&["image", "pull", "--help"]),
        "选项:\n  -a  --all-tags  全部\n".to_owned(),
    );
    map.insert(
        svec(&["network", "create", "--help"]),
        "选项:\n      --ipv6  IPv6\n".to_owned(),
    );
    map.insert(
        svec(&["events", "--help"]),
        "选项:\n      --format  格式\n".to_owned(),
    );
    map
}

#[tokio::test]
async fn extracts_canonical_ascii_flags_from_chinese_wslc_3_0_5_help() {
    let flags = CapabilityProbe::parse_help_flags(CHINESE_RUN_HELP_3_0_5);
    assert!(flags.contains("restart"));
    assert!(flags.contains("stop-timeout"));
    assert!(flags.contains("mount"));
    assert!(flags.contains("detach"));
    assert!(!flags.contains("health-start-interval"));

    let subs = CapabilityProbe::parse_help_subcommands(CHINESE_CONTAINER_HELP_3_0_5);
    assert!(subs.contains("run"));
    assert!(subs.contains("cp"));
    assert!(!subs.contains("diff"));

    let runner = Arc::new(ScriptedHelpRunner::new(
        "wslc 3.0.5.0",
        base_3_0_5_responses(),
    ));
    let probe = CapabilityProbe::with_runner(runner);
    let caps = probe.probe(Path::new("wslc.exe")).await.unwrap();

    assert_eq!(caps.raw_version, "wslc 3.0.5.0");
    assert_eq!(caps.parsed_version, Some(semver::Version::new(3, 0, 5)));
    assert!(caps.supports_run_restart());
    assert!(caps.supports_run_mount());
    assert!(caps.supports_run_stop_timeout());
    assert!(caps.supports_list_size());
    assert!(caps.supports_image_digests());
    assert!(caps.supports_image_all_tags());
    assert!(caps.supports_network_ipv6());
    assert!(caps.supports_events_json());
    assert!(caps.supports_cp_follow_link());
    assert!(!caps.supports_container_diff());
    assert!(caps.supports_flag("container run", "--restart"));
}

#[tokio::test]
async fn automatically_unlocks_container_diff_when_future_help_advertises_it() {
    let mut responses = base_3_0_5_responses();
    responses.insert(
        svec(&["container", "--help"]),
        CHINESE_CONTAINER_HELP_FUTURE.to_owned(),
    );

    // Same old version string proves zero hardcoded version gating.
    let runner = Arc::new(ScriptedHelpRunner::new("wslc 3.0.5.0", responses));
    let probe = CapabilityProbe::with_runner(runner);
    let caps = probe.probe(Path::new("wslc.exe")).await.unwrap();

    assert!(caps.supports_container_diff());
}

#[tokio::test]
async fn capability_cache_invalidates_when_version_string_changes() {
    let runner = Arc::new(ScriptedHelpRunner::new(
        "wslc 3.0.5.0",
        base_3_0_5_responses(),
    ));
    let probe = CapabilityProbe::with_runner(runner.clone());

    let caps1 = probe.probe(Path::new("wslc.exe")).await.unwrap();
    assert!(!caps1.supports_container_diff());
    let first_probe_calls = runner.call_count();
    assert_eq!(first_probe_calls, 21); // 1 --version + 1 root --help + 19 subcommand --help

    // Second call with identical version hits cache (only --version runs).
    let caps2 = probe.probe(Path::new("wslc.exe")).await.unwrap();
    assert_eq!(caps2, caps1);
    assert_eq!(runner.call_count(), first_probe_calls + 1);

    // Simulate `wsl --update` changing raw version string and adding `diff`.
    runner.set_version("wslc 3.0.5.1");
    runner.set_response(
        svec(&["container", "--help"]),
        CHINESE_CONTAINER_HELP_FUTURE.to_owned(),
    );

    let caps3 = probe.probe(Path::new("wslc.exe")).await.unwrap();
    assert!(caps3.supports_container_diff());
    assert_eq!(caps3.raw_version, "wslc 3.0.5.1");
    assert_eq!(runner.call_count(), first_probe_calls + 1 + 21);
}

#[tokio::test]
async fn capability_cache_invalidates_when_exe_file_changes() {
    let dir = tempfile::tempdir().unwrap();
    let exe_path = dir.path().join("wslc-fake.exe");
    std::fs::write(&exe_path, b"v1").unwrap();

    let runner = Arc::new(ScriptedHelpRunner::new(
        "wslc 3.0.5.0",
        base_3_0_5_responses(),
    ));
    let probe = CapabilityProbe::with_runner(runner.clone());

    let _ = probe.probe(&exe_path).await.unwrap();
    let after_first = runner.call_count();
    assert_eq!(after_first, 21);

    // Mutate file length while keeping raw_version identical.
    std::fs::write(&exe_path, b"v2-longer-binary").unwrap();
    let _ = probe.probe(&exe_path).await.unwrap();
    assert_eq!(runner.call_count(), after_first + 21);
}

#[tokio::test]
async fn capability_probe_runs_bounded_concurrency_of_six() {
    let runner = Arc::new(
        ScriptedHelpRunner::new("wslc 3.0.5.0", base_3_0_5_responses())
            .with_delay(Duration::from_millis(15)),
    );
    let probe = CapabilityProbe::with_runner(runner.clone());

    let _ = probe.probe(Path::new("wslc.exe")).await.unwrap();
    let recorded_calls = runner.calls();
    assert_eq!(recorded_calls.len(), 21);
    assert!(recorded_calls.contains(&svec(&["--version"])));
    assert!(recorded_calls.contains(&svec(&["--help"])));
    assert!(recorded_calls.contains(&svec(&["container", "--help"])));
    assert!(
        runner.peak_concurrency() <= 6,
        "expected peak concurrency <= 6, got {}",
        runner.peak_concurrency()
    );
    assert!(
        runner.peak_concurrency() >= 2,
        "expected parallel probing, got peak concurrency {}",
        runner.peak_concurrency()
    );
}

#[test]
fn run_arg_builder_omits_unsupported_flags_and_passes_supported_ones() {
    let opts = RunContainerOptions {
        image: "nginx:alpine".to_owned(),
        name: Some("web".to_owned()),
        detach: true,
        restart: Some("on-failure:3".to_owned()),
        mounts: vec!["type=bind,source=C:\\data,target=/data".to_owned()],
        stop_timeout: Some(15),
        health_start_interval: Some("5s".to_owned()),
        ..Default::default()
    };

    let mut caps_without = EngineCapabilities::default();
    caps_without
        .flags
        .entry("container run".to_owned())
        .or_default()
        .extend(["detach", "name"].into_iter().map(str::to_owned));

    let args_without = build_run_args(
        &SessionTarget::Named("dev".to_owned()),
        &opts,
        &caps_without,
    );
    assert_eq!(
        &args_without[..4],
        &["--session", "dev", "container", "run"]
    );
    assert!(!args_without.contains(&"--restart".to_owned()));
    assert!(!args_without.contains(&"--mount".to_owned()));
    assert!(!args_without.contains(&"--stop-timeout".to_owned()));
    assert!(!args_without.contains(&"--health-start-interval".to_owned()));
    assert_eq!(
        args_without.last().map(String::as_str),
        Some("nginx:alpine")
    );

    let mut caps_with = caps_without;
    caps_with
        .flags
        .entry("container run".to_owned())
        .or_default()
        .extend(
            ["restart", "mount", "stop-timeout", "health-start-interval"]
                .into_iter()
                .map(str::to_owned),
        );

    let args_with = build_run_args(&SessionTarget::Named("dev".to_owned()), &opts, &caps_with);
    assert_eq!(&args_with[..4], &["--session", "dev", "container", "run"]);
    let restart_idx = args_with.iter().position(|a| a == "--restart").unwrap();
    assert_eq!(args_with[restart_idx + 1], "on-failure:3");
    assert!(args_with.contains(&"--mount".to_owned()));
    assert!(args_with.contains(&"--stop-timeout".to_owned()));
    assert!(args_with.contains(&"--health-start-interval".to_owned()));
}

#[test]
fn build_image_rejects_stdin_sentinel_for_context_and_dockerfile() {
    let caps = EngineCapabilities::default();
    let bad_ctx = BuildImageOptions {
        context_dir: "-".to_owned(),
        ..Default::default()
    };
    assert!(build_build_args(&SessionTarget::Default, &bad_ctx, &caps).is_err());

    let bad_file = BuildImageOptions {
        context_dir: "C:\\proj".to_owned(),
        dockerfile: Some("-".to_owned()),
        ..Default::default()
    };
    assert!(build_build_args(&SessionTarget::Default, &bad_file, &caps).is_err());
}

#[test]
fn login_stdin_delivers_password_via_stdin_never_argv() {
    let creds = RegistryCredentials {
        server: Some("ghcr.io".to_owned()),
        username: "alice".to_owned(),
        password: SecretStdin::from_string("super-secret-token".to_owned()),
    };
    let args = build_login_args(&SessionTarget::Named("work".to_owned()), &creds);
    assert_eq!(
        args,
        vec![
            "--session",
            "work",
            "login",
            "--username",
            "alice",
            "--password-stdin",
            "ghcr.io"
        ]
    );
    assert!(!args.iter().any(|a| a.contains("super-secret-token")));
    assert!(!format!("{creds:?}").contains("super-secret-token"));
}

#[test]
fn stop_uses_time_and_restart_uses_timeout_and_cp_gates_follow_link() {
    let mut caps = EngineCapabilities::default();
    caps.flags
        .insert("container stop".to_owned(), ["time".to_owned()].into());
    caps.flags.insert(
        "container restart".to_owned(),
        ["timeout".to_owned()].into(),
    );

    let stop_args = build_stop_args(&SessionTarget::Default, "c1", Some(10), &caps);
    assert_eq!(stop_args, vec!["container", "stop", "--time", "10", "c1"]);

    let restart_args = build_restart_args(&SessionTarget::Default, "c1", Some(12), &caps);
    assert_eq!(
        restart_args,
        vec!["container", "restart", "--timeout", "12", "c1"]
    );

    let cp_opts = CopyFilesOptions {
        source: "c1:/etc/hosts".to_owned(),
        destination: "C:\\tmp\\hosts".to_owned(),
        archive: false,
        follow_link: true,
        quiet: false,
    };
    let cp_without = build_cp_args(&SessionTarget::Default, &cp_opts, &caps).unwrap();
    assert!(!cp_without.contains(&"--follow-link".to_owned()));

    caps.flags
        .insert("container cp".to_owned(), ["follow-link".to_owned()].into());
    let cp_with = build_cp_args(&SessionTarget::Default, &cp_opts, &caps).unwrap();
    assert!(cp_with.contains(&"--follow-link".to_owned()));
}

#[tokio::test]
async fn container_diff_returns_unsupported_capability_when_absent() {
    let runner = Arc::new(ScriptedHelpRunner::new(
        "wslc 3.0.5.0",
        base_3_0_5_responses(),
    ));
    let probe = CapabilityProbe::with_runner(runner);
    let driver = CliWslcDriver::new(PathBuf::from("wslc.exe"), ProcessExecutor::noop(), probe);

    let err = driver
        .container_diff(&SessionTarget::Default, "abc123")
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        DriverError::UnsupportedCapability("container diff")
    ));
}

#[tokio::test]
async fn mock_driver_records_ops_injects_faults_streams_lines_and_respects_diff_capability() {
    let mock = MockDriver::new();
    {
        let mut state = mock.state();
        state
            .capabilities
            .flags
            .insert("container list".to_owned(), ["format".to_owned()].into());
        state.containers.insert(
            SessionTarget::Default,
            vec![ContainerSummary {
                id: "c1".to_owned(),
                name: "web".to_owned(),
                state: ContainerState::Running,
                ..Default::default()
            }],
        );
        state.container_diffs.insert(
            ResourceKey::new(SessionTarget::Default, "c1"),
            vec![DiffEntry {
                kind: DiffKind::Modified,
                path: "/etc/nginx/nginx.conf".to_owned(),
            }],
        );
        state
            .event_lines
            .push_back(vec!["{\"Type\":\"container\"}".to_owned()]);
    }

    let list = mock
        .container_list(&SessionTarget::Default, &ListContainersOptions::default())
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "web");

    let diff_err = mock
        .container_diff(&SessionTarget::Default, "c1")
        .await
        .unwrap_err();
    assert!(matches!(
        diff_err,
        DriverError::UnsupportedCapability("container diff")
    ));

    mock.state()
        .capabilities
        .subcommands
        .insert("container".to_owned(), ["diff".to_owned()].into());
    let diffs = mock
        .container_diff(&SessionTarget::Default, "c1")
        .await
        .unwrap();
    assert_eq!(
        diffs,
        vec![DiffEntry {
            kind: DiffKind::Modified,
            path: "/etc/nginx/nginx.conf".to_owned(),
        }]
    );

    let mut stream = mock
        .events_stream(&SessionTarget::Default, &EventsOptions::default())
        .await
        .unwrap();
    assert_eq!(
        stream.next_line().await.as_deref(),
        Some("{\"Type\":\"container\"}")
    );
    assert_eq!(stream.next_line().await, None);

    mock.inject_fault("container_start", MockFault::Timeout);
    let err = mock
        .container_start(&SessionTarget::Default, "c1")
        .await
        .unwrap_err();
    assert!(matches!(err, DriverError::Timeout));

    let ops: Vec<String> = mock.recorded_calls().into_iter().map(|c| c.op).collect();
    assert!(ops.contains(&"container_list".to_owned()));
    assert!(ops.contains(&"container_diff".to_owned()));
    assert!(ops.contains(&"container_start".to_owned()));
}

struct BlockingRemoteHook;

#[async_trait]
impl RemoteLifecycleHook for BlockingRemoteHook {
    async fn container_start(
        &self,
        _session: &SessionTarget,
        _id: &str,
    ) -> Result<bool, DriverError> {
        Ok(true)
    }

    async fn container_restart(
        &self,
        _session: &SessionTarget,
        _args: &[String],
    ) -> Result<bool, DriverError> {
        Ok(true)
    }

    async fn restore_shares_for_exec(
        &self,
        _session: &SessionTarget,
        _id: &str,
    ) -> Result<(), DriverError> {
        Ok(())
    }

    async fn volume_remove(
        &self,
        _session: &SessionTarget,
        name: &str,
        _force: bool,
    ) -> Result<bool, DriverError> {
        Err(DriverError::UnsafeRemoteVolumeOp {
            volume: name.to_owned(),
            reason: "blocked by hook".to_owned(),
        })
    }

    async fn volume_prune(
        &self,
        _session: &SessionTarget,
        _opts: &PruneOptions,
        _has_remote_volumes: bool,
    ) -> Result<Option<ExecResult>, DriverError> {
        Ok(Some(ExecResult {
            exit_code: Some(0),
            stdout: "pruned via remote".to_owned(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        }))
    }
}

#[tokio::test]
async fn cli_driver_remote_hook_intercepts_and_blocks_unsafe_ops() {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(windows)]
    let wslc_exe = {
        let script = dir.path().join("fake-wslc.cmd");
        std::fs::write(&script, "@echo off\r\necho []\r\nexit /b 0\r\n").unwrap();
        script
    };
    #[cfg(not(windows))]
    let wslc_exe = PathBuf::from("wslc.exe");

    let runner = Arc::new(ScriptedHelpRunner::new(
        "wslc 3.0.5.0",
        base_3_0_5_responses(),
    ));
    let probe = CapabilityProbe::with_runner(runner);
    let driver = CliWslcDriver::new(wslc_exe, ProcessExecutor::noop(), probe)
        .with_remote_hook(Arc::new(BlockingRemoteHook));

    driver
        .container_start(&SessionTarget::Default, "c1")
        .await
        .unwrap();
    let err = driver
        .volume_remove(&SessionTarget::Default, "wslcr_data", false)
        .await
        .unwrap_err();
    assert!(matches!(err, DriverError::UnsafeRemoteVolumeOp { .. }));
    let pruned = driver
        .volume_prune(
            &SessionTarget::Default,
            &PruneOptions {
                all: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(pruned.stdout, "pruned via remote");
    let _ = dir;
}

#[test]
fn remaining_arg_builders_gate_capabilities_and_preserve_session_prefix() {
    let session = SessionTarget::Named("alt".to_owned());
    let empty_caps = EngineCapabilities::default();

    let list_c = ListContainersOptions {
        all: true,
        size: true,
        filters: vec!["status=running".to_owned()],
    };
    assert!(
        !build_list_containers_args(&session, &list_c, &empty_caps).contains(&"--size".to_owned())
    );

    let list_i = ListImagesOptions {
        all: true,
        digests: true,
        filters: Vec::new(),
    };
    assert!(
        !build_list_images_args(&session, &list_i, &empty_caps).contains(&"--digests".to_owned())
    );

    let pull = PullImageOptions {
        image: "alpine".to_owned(),
        all_tags: true,
        quiet: false,
    };
    assert!(!build_pull_args(&session, &pull, &empty_caps).contains(&"--all-tags".to_owned()));

    let net = CreateNetworkOptions {
        name: "app-net".to_owned(),
        ipv6: true,
        internal: true,
        ..Default::default()
    };
    let net_args_empty = build_create_network_args(&session, &net, &empty_caps);
    assert_eq!(
        &net_args_empty[..4],
        &["--session", "alt", "network", "create"]
    );
    assert!(!net_args_empty.contains(&"--ipv6".to_owned()));

    let mut full_caps = EngineCapabilities::default();
    full_caps
        .flags
        .insert("container list".to_owned(), ["size".to_owned()].into());
    full_caps
        .flags
        .insert("image list".to_owned(), ["digests".to_owned()].into());
    full_caps
        .flags
        .insert("image pull".to_owned(), ["all-tags".to_owned()].into());
    full_caps.flags.insert(
        "network create".to_owned(),
        ["ipv6".to_owned(), "internal".to_owned()].into(),
    );

    assert!(
        build_list_containers_args(&session, &list_c, &full_caps).contains(&"--size".to_owned())
    );
    assert!(
        build_list_images_args(&session, &list_i, &full_caps).contains(&"--digests".to_owned())
    );
    assert!(build_pull_args(&session, &pull, &full_caps).contains(&"--all-tags".to_owned()));
    assert!(build_create_network_args(&session, &net, &full_caps).contains(&"--ipv6".to_owned()));
    assert!(
        build_create_network_args(&session, &net, &full_caps).contains(&"--internal".to_owned())
    );
}

#[test]
fn parses_diff_and_session_list_json_and_table_outputs() {
    let diffs = parse_diff_output("A /app\nC /etc/config\nD /tmp/old\nX /weird\n\n");
    assert_eq!(
        diffs,
        vec![
            DiffEntry {
                kind: DiffKind::Added,
                path: "/app".to_owned(),
            },
            DiffEntry {
                kind: DiffKind::Modified,
                path: "/etc/config".to_owned(),
            },
            DiffEntry {
                kind: DiffKind::Deleted,
                path: "/tmp/old".to_owned(),
            },
            DiffEntry {
                kind: DiffKind::Unknown,
                path: "/weird".to_owned(),
            },
        ]
    );

    let json_sessions = parse_session_list_output(
        "版权所有 (c) Microsoft Corporation。\n[{\"Name\":\"default\",\"State\":\"running\",\"IsDefault\":true}]",
    )
    .unwrap();
    assert_eq!(json_sessions.len(), 1);
    assert_eq!(json_sessions[0].name, "default");
    assert!(json_sessions[0].is_default);

    let table_sessions = parse_session_list_output(
        "版权所有 (c) Microsoft Corporation。保留所有权利。\n有关此产品的隐私信息，请访问 https://aka.ms/privacy。\n\nNAME      STATE\n-------   -----\ndefault   running\ndev       stopped\n",
    )
    .unwrap();
    assert_eq!(table_sessions.len(), 2);
    assert_eq!(table_sessions[0].name, "default");
    assert!(table_sessions[0].is_default);
    assert_eq!(table_sessions[1].name, "dev");
    assert_eq!(table_sessions[1].state, "stopped");
    assert!(!table_sessions[1].is_default);
}

#[test]
fn container_exec_spec_uses_mutation_timeout_and_preserves_session_prefix() {
    let opts = ExecCommandOptions {
        container: "app".to_owned(),
        command: vec!["sh".to_owned(), "-c".to_owned(), "echo [y/N]".to_owned()],
        user: Some("root".to_owned()),
        workdir: Some("/work".to_owned()),
        env: vec![("FOO".to_owned(), "bar".to_owned())],
        interactive: false,
        tty: false,
    };
    let spec = build_exec_spec(
        Path::new("wslc.exe"),
        &SessionTarget::Named("dev".to_owned()),
        &opts,
    );
    assert_eq!(spec.timeout, DEFAULT_MUTATION_TIMEOUT);
    assert_eq!(
        spec.args,
        vec![
            "--session",
            "dev",
            "container",
            "exec",
            "--user",
            "root",
            "--workdir",
            "/work",
            "--env",
            "FOO=bar",
            "app",
            "sh",
            "-c",
            "echo [y/N]",
        ]
    );
}

#[test]
fn parse_diff_output_strips_localized_banners_and_prose() {
    let raw = "\u{feff}版权所有 (c) Microsoft Corporation。保留所有权利。\n有关此产品的隐私信息，请访问 https://aka.ms/privacy。\nCopyright (c) Microsoft Corporation. All rights reserved.\nFor privacy information, visit https://aka.ms/privacy.\nSome explanatory prose line\nA /app/new.txt\nC /etc/nginx/nginx.conf\nD /tmp/old\n";
    let diffs = parse_diff_output(raw);
    assert_eq!(
        diffs,
        vec![
            DiffEntry {
                kind: DiffKind::Added,
                path: "/app/new.txt".to_owned(),
            },
            DiffEntry {
                kind: DiffKind::Modified,
                path: "/etc/nginx/nginx.conf".to_owned(),
            },
            DiffEntry {
                kind: DiffKind::Deleted,
                path: "/tmp/old".to_owned(),
            },
        ]
    );
}

#[test]
fn parse_session_list_output_ignores_prose_bracket_lines_and_handles_headers() {
    assert!(
        parse_session_list_output("No active sessions.\nNo active sessions\n")
            .unwrap()
            .is_empty()
    );
    assert!(
        parse_session_list_output("版权所有 (c) Microsoft Corporation。\n没有正在运行的会话。\n")
            .unwrap()
            .is_empty()
    );
    assert!(
        parse_session_list_output("[INFO] session manager starting\n")
            .unwrap()
            .is_empty()
    );

    let session_header =
        parse_session_list_output("SESSION   STATE\n-------   -----\ndefault   running\n").unwrap();
    assert_eq!(session_header.len(), 1);
    assert_eq!(session_header[0].name, "default");
    assert!(session_header[0].is_default);

    let zh_header = parse_session_list_output("会话   状态\nwork   running\n").unwrap();
    assert_eq!(zh_header.len(), 1);
    assert_eq!(zh_header[0].name, "work");
    assert_eq!(zh_header[0].state, "running");

    let numeric_cols = parse_session_list_output("ID   PID   NAME\n1    42    default\n").unwrap();
    assert_eq!(numeric_cols.len(), 1);
    assert_eq!(numeric_cols[0].id.as_deref(), Some("1"));
    assert_eq!(numeric_cols[0].name, "default");
    assert!(numeric_cols[0].is_default);

    let bracket_then_table =
        parse_session_list_output("[WARN] retrying query\nSESSION   STATE\ndefault   running\n")
            .unwrap();
    assert_eq!(bracket_then_table.len(), 1);
    assert_eq!(bracket_then_table[0].name, "default");
}

#[test]
fn parse_session_list_output_handles_real_wslc_3_0_5_zh_en_and_other_locales() {
    let zh_raw = "ID        创建者 PID   显示名称\r\n1         3992      wslc-cli-jy317\r\n";
    let zh = parse_session_list_output(zh_raw).unwrap();
    assert_eq!(zh.len(), 1);
    assert_eq!(zh[0].id.as_deref(), Some("1"));
    assert_eq!(zh[0].name, "wslc-cli-jy317");
    assert_eq!(zh[0].state, "running");

    let en_raw = "ID        Creator PID   Display Name\r\n1         3992          wslc-cli-alice\r\n2         4012          dev\r\n";
    let en = parse_session_list_output(en_raw).unwrap();
    assert_eq!(en.len(), 2);
    assert_eq!(en[0].id.as_deref(), Some("1"));
    assert_eq!(en[0].name, "wslc-cli-alice");
    assert_eq!(en[1].id.as_deref(), Some("2"));
    assert_eq!(en[1].name, "dev");

    // Even in an unrecognized locale where only ID and PID match, never fall back to ID as name.
    let ja_raw = "ID        作成者 PID   表示名\n1         3992      wslc-cli-taro\n";
    let ja = parse_session_list_output(ja_raw).unwrap();
    assert_eq!(ja.len(), 1);
    assert_eq!(ja[0].id.as_deref(), Some("1"));
    assert_eq!(ja[0].name, "wslc-cli-taro");
}

#[cfg(windows)]
#[tokio::test]
async fn cli_driver_session_list_marks_current_user_default_session() {
    let username = std::env::var("USERNAME").unwrap_or_else(|_| "tester".to_owned());
    let default_name = format!("wslc-cli-{username}");

    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-wslc-sessions.cmd");
    std::fs::write(
        &script,
        format!(
            "@echo off\r\nchcp 65001 >nul\r\necho ID        创建者 PID   显示名称\r\necho 1         3992      {default_name}\r\necho 2         4012      dev\r\nexit /b 0\r\n"
        ),
    )
    .unwrap();

    let runner = Arc::new(ScriptedHelpRunner::new(
        "wslc 3.0.5.0",
        base_3_0_5_responses(),
    ));
    let probe = CapabilityProbe::with_runner(runner);
    let driver = CliWslcDriver::new(script, ProcessExecutor::noop(), probe);

    let sessions = driver.session_list().await.unwrap();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].name, default_name);
    assert!(
        sessions[0].is_default,
        "wslc-cli-<USERNAME> must be recognized as default session"
    );
    assert_eq!(sessions[1].name, "dev");
    assert!(!sessions[1].is_default);
}

#[tokio::test]
async fn cold_cli_driver_events_stream_checks_capabilities_and_gates_flags() {
    let mut responses = base_3_0_5_responses();
    responses.insert(
        svec(&["events", "--help"]),
        "选项:\n  -?  --help  帮助\n".to_owned(),
    );

    let runner = Arc::new(ScriptedHelpRunner::new("wslc 3.0.5.0", responses));
    let probe = CapabilityProbe::with_runner(runner);
    let driver = CliWslcDriver::new(PathBuf::from("wslc.exe"), ProcessExecutor::noop(), probe);

    let err = match driver
        .events_stream(&SessionTarget::Default, &EventsOptions::default())
        .await
    {
        Ok(_) => panic!("expected UnsupportedCapability on cold driver without events --format"),
        Err(err) => err,
    };
    assert!(matches!(
        err,
        DriverError::UnsupportedCapability("events --format json")
    ));

    let empty_caps = EngineCapabilities::default();
    let event_args = build_events_args(
        &SessionTarget::Named("alt".to_owned()),
        &EventsOptions {
            since: Some("100".to_owned()),
            until: Some("200".to_owned()),
            filters: vec!["type=container".to_owned()],
        },
        &empty_caps,
    );
    assert_eq!(event_args, vec!["--session", "alt", "events"]);

    let log_args = build_logs_args(
        &SessionTarget::Named("alt".to_owned()),
        &LogsOptions {
            container: "c1".to_owned(),
            follow: true,
            tail: Some("50".to_owned()),
            timestamps: true,
            details: true,
            since: Some("10".to_owned()),
            until: Some("20".to_owned()),
        },
        &empty_caps,
    );
    assert_eq!(
        log_args,
        vec!["--session", "alt", "container", "logs", "c1"]
    );
}

#[tokio::test]
async fn transient_probe_error_does_not_poison_capability_cache() {
    let mut responses = base_3_0_5_responses();
    responses.insert(
        svec(&["container", "--help"]),
        CHINESE_CONTAINER_HELP_FUTURE.to_owned(),
    );

    let runner = Arc::new(ScriptedHelpRunner::new("wslc 3.0.5.0", responses));
    runner.set_transient_timeout(svec(&["container", "--help"]), true);
    let probe = CapabilityProbe::with_runner(runner.clone());

    let first = probe.probe(Path::new("wslc.exe")).await.unwrap();
    assert!(!first.supports_container_diff());
    assert_eq!(runner.call_count(), 21);

    // Clearing transient timeout must cause the next probe to retry (not hit cache).
    runner.set_transient_timeout(svec(&["container", "--help"]), false);
    let second = probe.probe(Path::new("wslc.exe")).await.unwrap();
    assert!(second.supports_container_diff());
    assert_eq!(runner.call_count(), 42);

    // Successful probe is now cached (only --version executes).
    let third = probe.probe(Path::new("wslc.exe")).await.unwrap();
    assert!(third.supports_container_diff());
    assert_eq!(runner.call_count(), 43);
}

#[cfg(windows)]
#[tokio::test]
async fn inspect_commands_strip_localized_banners_across_all_resources() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-wslc-inspect.cmd");
    // Write UTF-8 Chinese copyright banner + privacy notice + JSON payload.
    std::fs::write(
        &script,
        "@echo off\r\nchcp 65001 >nul\r\necho 版权所有 (c) Microsoft Corporation。保留所有权利。\r\necho 有关此产品的隐私信息，请访问 https://aka.ms/privacy。\r\necho.\r\necho [{\"Id\":\"res-1\",\"Name\":\"/demo\"}]\r\nexit /b 0\r\n",
    )
    .unwrap();

    let runner = Arc::new(ScriptedHelpRunner::new(
        "wslc 3.0.5.0",
        base_3_0_5_responses(),
    ));
    let probe = CapabilityProbe::with_runner(runner);
    let driver = CliWslcDriver::new(script, ProcessExecutor::noop(), probe);

    for (label, raw) in [
        (
            "container_inspect",
            driver
                .container_inspect(&SessionTarget::Default, "res-1")
                .await
                .unwrap(),
        ),
        (
            "image_inspect",
            driver
                .image_inspect(&SessionTarget::Default, "res-1")
                .await
                .unwrap(),
        ),
        (
            "volume_inspect",
            driver
                .volume_inspect(&SessionTarget::Default, "res-1")
                .await
                .unwrap(),
        ),
        (
            "network_inspect",
            driver
                .network_inspect(&SessionTarget::Default, "res-1")
                .await
                .unwrap(),
        ),
    ] {
        assert!(
            !raw.contains("Microsoft Corporation"),
            "{label} leaked copyright banner: {raw:?}"
        );
        let parsed: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|err| panic!("{label} was not valid JSON ({err}): {raw:?}"));
        assert_eq!(parsed[0]["Id"], "res-1");
    }
}

#[cfg(windows)]
#[tokio::test]
async fn long_commands_allow_confirmation_text_in_output_while_prune_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-wslc-yn.cmd");
    std::fs::write(
        &script,
        "@echo off\r\necho Do you want to continue? [Y/n]\r\necho done-id\r\nexit /b 0\r\n",
    )
    .unwrap();

    let runner = Arc::new(ScriptedHelpRunner::new(
        "wslc 3.0.5.0",
        base_3_0_5_responses(),
    ));
    let probe = CapabilityProbe::with_runner(runner);
    let driver = CliWslcDriver::new(script, ProcessExecutor::noop(), probe);

    // `container_run` and `image_build` must NOT falsely fail when build/container output prints `[Y/n]`.
    let run_out = driver
        .container_run(
            &SessionTarget::Default,
            &RunContainerOptions {
                image: "ubuntu:24.04".to_owned(),
                ..Default::default()
            },
        )
        .await
        .expect("container_run must succeed when exit 0 output mentions [Y/n]");
    assert!(run_out.contains("done-id"));

    let build_out = driver
        .image_build(
            &SessionTarget::Default,
            &BuildImageOptions {
                context_dir: dir.path().to_string_lossy().into_owned(),
                ..Default::default()
            },
        )
        .await
        .expect("image_build must succeed when exit 0 output mentions [Y/n]");
    assert!(build_out.stdout.contains("Do you want to continue? [Y/n]"));

    // Destructive prompting mutations like `container_prune` MUST still fail closed on `[Y/n]`.
    let prune_err = driver
        .container_prune(&SessionTarget::Default, &PruneOptions::default())
        .await
        .expect_err("container_prune must still block on confirmation prompt");
    assert!(matches!(prune_err, DriverError::ConfirmationPromptBlocked));
}

#[test]
fn build_session_start_args_uses_container_list_with_quiet_or_json_fallback() {
    let mut caps_with_quiet = EngineCapabilities::default();
    caps_with_quiet
        .flags
        .entry("container list".to_owned())
        .or_default()
        .insert("quiet".to_owned());

    assert_eq!(
        build_session_start_args(&SessionTarget::Default, &caps_with_quiet),
        vec!["container", "list", "--quiet"]
    );
    assert_eq!(
        build_session_start_args(&SessionTarget::Named("dev".to_owned()), &caps_with_quiet),
        vec!["--session", "dev", "container", "list", "--quiet"]
    );

    let caps_without_quiet = EngineCapabilities::default();
    assert_eq!(
        build_session_start_args(&SessionTarget::Default, &caps_without_quiet),
        vec!["container", "list", "--format", "json"]
    );
}

#[cfg(windows)]
#[tokio::test]
async fn cli_driver_session_start_invokes_container_list_and_propagates_errors() {
    let dir = tempfile::tempdir().unwrap();
    let log_file = dir.path().join("invocations.log");
    let script = dir.path().join("fake-wslc-start.cmd");
    std::fs::write(
        &script,
        format!(
            "@echo off\r\necho %*>>\"{}\"\r\nif \"%1\"==\"--session\" (\r\n  >&2 echo WSLC_E_SESSION_NOT_FOUND\r\n  exit /b 1\r\n)\r\nexit /b 0\r\n",
            log_file.display()
        ),
    )
    .unwrap();

    let mut responses = base_3_0_5_responses();
    responses.insert(
        svec(&["container", "list", "--help"]),
        "选项:\n  -q  --quiet  仅输出容器 ID\n      --format  格式\n".to_owned(),
    );
    let runner = Arc::new(ScriptedHelpRunner::new("wslc 3.0.5.0", responses));
    let probe = CapabilityProbe::with_runner(runner);
    let driver = CliWslcDriver::new(script, ProcessExecutor::noop(), probe);

    driver
        .session_start(&SessionTarget::Default)
        .await
        .expect("default session_start must succeed");

    let err = driver
        .session_start(&SessionTarget::Named("missing".to_owned()))
        .await
        .expect_err("nonexistent named session_start must fail");
    assert!(
        matches!(err, DriverError::NonZeroExit { ref stderr, .. } if stderr.contains("WSLC_E_SESSION_NOT_FOUND")),
        "expected WSLC_E_SESSION_NOT_FOUND NonZeroExit, got: {err:?}"
    );

    let recorded = std::fs::read_to_string(&log_file).unwrap();
    let lines: Vec<&str> = recorded.lines().map(str::trim).collect();
    assert_eq!(
        lines,
        vec![
            "container list --quiet",
            "--session missing container list --quiet",
        ]
    );
}

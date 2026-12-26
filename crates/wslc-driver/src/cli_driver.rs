use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;

use crate::capabilities::{CapabilityProbe, EngineCapabilities};
use crate::codec::{parse_single_or_line, strip_banner, strip_banner_and_parse_list};
use crate::driver::{
    BuildImageOptions, ConnectNetworkOptions, CopyFilesOptions, CreateNetworkOptions,
    CreateVolumeOptions, DiffEntry, DiffKind, EventsOptions, ExecCommandOptions,
    ListContainersOptions, ListImagesOptions, LogsOptions, PruneOptions, PullImageOptions,
    PushImageOptions, RegistryCredentials, RunContainerOptions, WslcDriver,
};
use crate::error::DriverError;
use crate::exec::{
    ChildLineStream, CommandOutputStream, CommandSpec, DEFAULT_MUTATION_TIMEOUT,
    DEFAULT_READ_TIMEOUT, ProcessExecutor, format_command_for_log,
};
use crate::model::{
    ContainerStats, ContainerSummary, EngineInfo, ExecResult, ImageSummary, NetworkSummary,
    SessionInfo, SessionTarget, VolumeSummary,
};
use crate::remote::{RemoteBridge, is_remote_volume};

/// Extension hook installed by [`RemoteBridge`] so lifecycle-sensitive
/// default-session operations can route safely through `wslc-remote`.
#[async_trait]
pub trait RemoteLifecycleHook: Send + Sync {
    /// Returns `Ok(true)` if handled by `wslc-remote`, `Ok(false)` to run native `wslc.exe`.
    async fn container_start(&self, session: &SessionTarget, id: &str)
    -> Result<bool, DriverError>;

    /// Returns `Ok(true)` if handled by `wslc-remote`, `Ok(false)` to run native `wslc.exe`.
    /// `args` are capability-resolved subcommand arguments without a leading `--session` flag.
    async fn container_restart(
        &self,
        session: &SessionTarget,
        args: &[String],
    ) -> Result<bool, DriverError>;

    /// Ensures `wslc-remote` NFS shares are active before native `container exec`.
    async fn restore_shares_for_exec(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<(), DriverError>;

    /// Returns `true` when `container_exec_interactive` should invoke
    /// [`Self::restore_shares_for_exec`] before launching a terminal.
    fn should_restore_shares_for_exec(&self, session: &SessionTarget) -> bool {
        session.is_default()
    }

    /// Returns `Ok(true)` if handled by `wslc-remote`, `Ok(false)` to run native `wslc.exe`.
    async fn volume_remove(
        &self,
        session: &SessionTarget,
        name: &str,
        force: bool,
    ) -> Result<bool, DriverError>;

    /// Returns `Ok(Some(res))` if handled by `wslc-remote`, `Ok(None)` to run native `wslc.exe`.
    async fn volume_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
        has_remote_volumes: bool,
    ) -> Result<Option<ExecResult>, DriverError>;
}

/// Real CLI implementation of [`WslcDriver`] backed by [`CapabilityProbe`]
/// and [`ProcessExecutor`].
#[derive(Clone)]
pub struct CliWslcDriver {
    wslc_exe: PathBuf,
    wsl_exe: PathBuf,
    executor: ProcessExecutor,
    probe: CapabilityProbe,
    remote_hook: Option<Arc<dyn RemoteLifecycleHook>>,
}

impl CliWslcDriver {
    #[must_use]
    pub fn new(wslc_exe: PathBuf, executor: ProcessExecutor, probe: CapabilityProbe) -> Self {
        Self {
            wslc_exe,
            wsl_exe: PathBuf::from("wsl.exe"),
            executor,
            probe,
            remote_hook: None,
        }
    }

    #[must_use]
    pub fn with_wsl_exe(mut self, wsl_exe: PathBuf) -> Self {
        self.wsl_exe = wsl_exe;
        self
    }

    #[must_use]
    pub fn with_remote_hook(mut self, hook: Arc<dyn RemoteLifecycleHook>) -> Self {
        self.remote_hook = Some(hook);
        self
    }

    #[must_use]
    pub fn with_remote_bridge(self, bridge: RemoteBridge) -> Self {
        self.with_remote_hook(Arc::new(bridge))
    }

    async fn run_read(&self, args: Vec<String>) -> Result<ExecResult, DriverError> {
        let spec = CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_READ_TIMEOUT);
        let cmd_label = format_command_for_log(&spec);
        let res = self.executor.run(spec).await?;
        ensure_success(cmd_label, res)
    }

    async fn run_mutation(&self, spec: CommandSpec) -> Result<ExecResult, DriverError> {
        let cmd_label = format_command_for_log(&spec);
        let res = self.executor.run_non_interactive(spec).await?;
        ensure_success(cmd_label, res)
    }

    /// Runs a long-running non-prompting command (such as `image build`, `image pull`,
    /// `container run`, `container create`, or archive import/export) with closed stdin
    /// and without scanning container/build output for `[y/N]` text.
    async fn run_long_command(&self, spec: CommandSpec) -> Result<ExecResult, DriverError> {
        let cmd_label = format_command_for_log(&spec);
        let res = self.executor.run(spec).await?;
        ensure_success(cmd_label, res)
    }
}

fn clean_inspect_stdout(raw: String) -> String {
    let stripped = strip_banner(&raw).trim();
    if stripped.is_empty() {
        raw
    } else {
        stripped.to_owned()
    }
}

pub(crate) fn ensure_success(cmd: String, res: ExecResult) -> Result<ExecResult, DriverError> {
    if res.success() {
        Ok(res)
    } else {
        Err(DriverError::NonZeroExit {
            cmd,
            code: res.exit_code,
            stderr: res.stderr,
        })
    }
}

fn invalid_input(msg: &'static str) -> DriverError {
    DriverError::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, msg))
}

fn push_flag_val(args: &mut Vec<String>, flag: &str, value: &str) {
    args.push(flag.to_owned());
    args.push(value.to_owned());
}

fn push_opt_flag(
    args: &mut Vec<String>,
    caps: &EngineCapabilities,
    cmd_key: &str,
    flag: &str,
    value: Option<&str>,
) {
    if let Some(val) = value
        && !val.is_empty()
        && caps.supports_flag(cmd_key, flag)
    {
        args.push(format!("--{flag}"));
        args.push(val.to_owned());
    }
}

fn push_multi_flag(
    args: &mut Vec<String>,
    caps: &EngineCapabilities,
    cmd_key: &str,
    flag: &str,
    values: &[String],
) {
    if caps.supports_flag(cmd_key, flag) {
        let flag_arg = format!("--{flag}");
        for val in values {
            args.push(flag_arg.clone());
            args.push(val.clone());
        }
    }
}

fn push_bool_flag(
    args: &mut Vec<String>,
    caps: &EngineCapabilities,
    cmd_key: &str,
    flag: &str,
    enabled: bool,
) {
    if enabled && caps.supports_flag(cmd_key, flag) {
        args.push(format!("--{flag}"));
    }
}

fn push_kv_flag(
    args: &mut Vec<String>,
    caps: &EngineCapabilities,
    cmd_key: &str,
    flag: &str,
    pairs: &[(String, String)],
) {
    if caps.supports_flag(cmd_key, flag) {
        let flag_arg = format!("--{flag}");
        for (k, v) in pairs {
            args.push(flag_arg.clone());
            args.push(format!("{k}={v}"));
        }
    }
}

fn push_map_flag(
    args: &mut Vec<String>,
    caps: &EngineCapabilities,
    cmd_key: &str,
    flag: &str,
    map: &std::collections::BTreeMap<String, String>,
) {
    if caps.supports_flag(cmd_key, flag) {
        let flag_arg = format!("--{flag}");
        for (k, v) in map {
            args.push(flag_arg.clone());
            args.push(format!("{k}={v}"));
        }
    }
}

fn build_container_args(
    subcmd: &str,
    session: &SessionTarget,
    opts: &RunContainerOptions,
    caps: &EngineCapabilities,
) -> Vec<String> {
    let cmd_key = format!("container {subcmd}");
    let mut args = session.cli_args();
    args.push("container".to_owned());
    args.push(subcmd.to_owned());

    push_bool_flag(&mut args, caps, &cmd_key, "detach", opts.detach);
    push_bool_flag(&mut args, caps, &cmd_key, "rm", opts.remove_on_exit);
    push_bool_flag(&mut args, caps, &cmd_key, "interactive", opts.interactive);
    push_bool_flag(&mut args, caps, &cmd_key, "tty", opts.tty);
    push_bool_flag(&mut args, caps, &cmd_key, "publish-all", opts.publish_all);
    push_bool_flag(
        &mut args,
        caps,
        &cmd_key,
        "no-healthcheck",
        opts.no_healthcheck,
    );

    push_opt_flag(&mut args, caps, &cmd_key, "name", opts.name.as_deref());
    push_opt_flag(
        &mut args,
        caps,
        &cmd_key,
        "hostname",
        opts.hostname.as_deref(),
    );
    push_opt_flag(
        &mut args,
        caps,
        &cmd_key,
        "domainname",
        opts.domainname.as_deref(),
    );
    push_opt_flag(&mut args, caps, &cmd_key, "user", opts.user.as_deref());
    push_opt_flag(
        &mut args,
        caps,
        &cmd_key,
        "workdir",
        opts.workdir.as_deref(),
    );
    push_opt_flag(
        &mut args,
        caps,
        &cmd_key,
        "entrypoint",
        opts.entrypoint.as_deref(),
    );
    push_opt_flag(&mut args, caps, &cmd_key, "ip", opts.ip.as_deref());
    push_opt_flag(
        &mut args,
        caps,
        &cmd_key,
        "restart",
        opts.restart.as_deref(),
    );
    push_opt_flag(&mut args, caps, &cmd_key, "cpus", opts.cpus.as_deref());
    push_opt_flag(&mut args, caps, &cmd_key, "memory", opts.memory.as_deref());
    push_opt_flag(
        &mut args,
        caps,
        &cmd_key,
        "shm-size",
        opts.shm_size.as_deref(),
    );
    push_opt_flag(&mut args, caps, &cmd_key, "gpus", opts.gpus.as_deref());
    push_opt_flag(
        &mut args,
        caps,
        &cmd_key,
        "stop-signal",
        opts.stop_signal.as_deref(),
    );
    if let Some(timeout) = opts.stop_timeout
        && caps.supports_flag(&cmd_key, "stop-timeout")
    {
        push_flag_val(&mut args, "--stop-timeout", &timeout.to_string());
    }
    push_opt_flag(&mut args, caps, &cmd_key, "pull", opts.pull.as_deref());
    push_opt_flag(
        &mut args,
        caps,
        &cmd_key,
        "health-cmd",
        opts.health_cmd.as_deref(),
    );
    push_opt_flag(
        &mut args,
        caps,
        &cmd_key,
        "health-interval",
        opts.health_interval.as_deref(),
    );
    push_opt_flag(
        &mut args,
        caps,
        &cmd_key,
        "health-timeout",
        opts.health_timeout.as_deref(),
    );
    if let Some(retries) = opts.health_retries
        && caps.supports_flag(&cmd_key, "health-retries")
    {
        push_flag_val(&mut args, "--health-retries", &retries.to_string());
    }
    push_opt_flag(
        &mut args,
        caps,
        &cmd_key,
        "health-start-period",
        opts.health_start_period.as_deref(),
    );
    push_opt_flag(
        &mut args,
        caps,
        &cmd_key,
        "health-start-interval",
        opts.health_start_interval.as_deref(),
    );

    push_kv_flag(&mut args, caps, &cmd_key, "env", &opts.env);
    push_multi_flag(&mut args, caps, &cmd_key, "env-file", &opts.env_files);
    push_map_flag(&mut args, caps, &cmd_key, "label", &opts.labels);
    push_multi_flag(&mut args, caps, &cmd_key, "publish", &opts.ports);
    push_multi_flag(&mut args, caps, &cmd_key, "volume", &opts.volumes);
    push_multi_flag(&mut args, caps, &cmd_key, "mount", &opts.mounts);
    push_multi_flag(&mut args, caps, &cmd_key, "tmpfs", &opts.tmpfs);
    push_multi_flag(&mut args, caps, &cmd_key, "network", &opts.networks);
    push_multi_flag(
        &mut args,
        caps,
        &cmd_key,
        "network-alias",
        &opts.network_aliases,
    );
    push_multi_flag(&mut args, caps, &cmd_key, "dns", &opts.dns);
    push_multi_flag(&mut args, caps, &cmd_key, "dns-search", &opts.dns_search);
    push_multi_flag(&mut args, caps, &cmd_key, "dns-option", &opts.dns_options);
    push_multi_flag(&mut args, caps, &cmd_key, "cap-add", &opts.cap_add);
    push_multi_flag(&mut args, caps, &cmd_key, "cap-drop", &opts.cap_drop);
    push_multi_flag(&mut args, caps, &cmd_key, "ulimit", &opts.ulimits);

    args.extend(opts.extra_args.iter().cloned());
    args.push(opts.image.clone());
    args.extend(opts.command.iter().cloned());
    args
}

/// Builds capability-gated arguments for `wslc [--session <name>] container run`.
#[must_use]
pub fn build_run_args(
    session: &SessionTarget,
    opts: &RunContainerOptions,
    caps: &EngineCapabilities,
) -> Vec<String> {
    build_container_args("run", session, opts, caps)
}

/// Builds capability-gated arguments for `wslc [--session <name>] container create`.
#[must_use]
pub fn build_create_args(
    session: &SessionTarget,
    opts: &RunContainerOptions,
    caps: &EngineCapabilities,
) -> Vec<String> {
    build_container_args("create", session, opts, caps)
}

/// Builds capability-gated arguments for `wslc [--session <name>] container list`.
#[must_use]
pub fn build_list_containers_args(
    session: &SessionTarget,
    opts: &ListContainersOptions,
    caps: &EngineCapabilities,
) -> Vec<String> {
    let mut args = session.cli_args();
    args.extend(["container".to_owned(), "list".to_owned()]);
    if opts.all {
        args.push("--all".to_owned());
    }
    if opts.size && caps.supports_list_size() {
        args.push("--size".to_owned());
    }
    for filter in &opts.filters {
        push_flag_val(&mut args, "--filter", filter);
    }
    push_flag_val(&mut args, "--format", "json");
    args
}

/// Builds arguments for a session-scoped command that boots/wakes the target
/// WSLC session VM and ensures its container runtime is ready.
///
/// `wslc system info` only queries the host Session Manager service and does
/// NOT start an idle or terminated session in WSLC 3.0.5+.
#[must_use]
pub fn build_session_start_args(session: &SessionTarget, caps: &EngineCapabilities) -> Vec<String> {
    let mut args = session.cli_args();
    args.extend(["container".to_owned(), "list".to_owned()]);
    if caps.supports_flag("container list", "quiet") {
        args.push("--quiet".to_owned());
    } else {
        push_flag_val(&mut args, "--format", "json");
    }
    args
}

/// Builds arguments for `wslc [--session <name>] container stop`.
#[must_use]
pub fn build_stop_args(
    session: &SessionTarget,
    id: &str,
    timeout_secs: Option<i64>,
    caps: &EngineCapabilities,
) -> Vec<String> {
    let mut args = session.cli_args();
    args.extend(["container".to_owned(), "stop".to_owned()]);
    if let Some(secs) = timeout_secs {
        if caps.supports_flag("container stop", "time") {
            push_flag_val(&mut args, "--time", &secs.to_string());
        } else if caps.supports_flag("container stop", "timeout") {
            push_flag_val(&mut args, "--timeout", &secs.to_string());
        }
    }
    args.push(id.to_owned());
    args
}

/// Builds arguments for `wslc [--session <name>] container restart`.
#[must_use]
pub fn build_restart_args(
    session: &SessionTarget,
    id: &str,
    timeout_secs: Option<i64>,
    caps: &EngineCapabilities,
) -> Vec<String> {
    let mut args = session.cli_args();
    args.extend(["container".to_owned(), "restart".to_owned()]);
    if let Some(secs) = timeout_secs {
        if caps.supports_flag("container restart", "timeout") {
            push_flag_val(&mut args, "--timeout", &secs.to_string());
        } else if caps.supports_flag("container restart", "time") {
            push_flag_val(&mut args, "--time", &secs.to_string());
        }
    }
    args.push(id.to_owned());
    args
}

/// Builds capability-gated arguments for `wslc [--session <name>] container logs`.
#[must_use]
pub fn build_logs_args(
    session: &SessionTarget,
    opts: &LogsOptions,
    caps: &EngineCapabilities,
) -> Vec<String> {
    let mut args = session.cli_args();
    args.extend(["container".to_owned(), "logs".to_owned()]);
    push_bool_flag(&mut args, caps, "container logs", "follow", opts.follow);
    push_bool_flag(
        &mut args,
        caps,
        "container logs",
        "timestamps",
        opts.timestamps,
    );
    push_bool_flag(&mut args, caps, "container logs", "details", opts.details);
    push_opt_flag(
        &mut args,
        caps,
        "container logs",
        "tail",
        opts.tail.as_deref(),
    );
    push_opt_flag(
        &mut args,
        caps,
        "container logs",
        "since",
        opts.since.as_deref(),
    );
    push_opt_flag(
        &mut args,
        caps,
        "container logs",
        "until",
        opts.until.as_deref(),
    );
    args.push(opts.container.clone());
    args
}

/// Builds arguments for `wslc [--session <name>] container cp`, rejecting `"-"`
/// stdin sentinel and gating `--follow-link` on discovered capability.
pub fn build_cp_args(
    session: &SessionTarget,
    opts: &CopyFilesOptions,
    caps: &EngineCapabilities,
) -> Result<Vec<String>, DriverError> {
    if opts.source.trim() == "-" {
        return Err(invalid_input(
            "stdin '-' source is not supported for container cp",
        ));
    }
    let mut args = session.cli_args();
    args.extend(["container".to_owned(), "cp".to_owned()]);
    push_bool_flag(&mut args, caps, "container cp", "archive", opts.archive);
    if opts.follow_link && caps.supports_cp_follow_link() {
        args.push("--follow-link".to_owned());
    }
    push_bool_flag(&mut args, caps, "container cp", "quiet", opts.quiet);
    args.push(opts.source.clone());
    args.push(opts.destination.clone());
    Ok(args)
}

/// Builds capability-gated arguments for `wslc [--session <name>] image list`.
#[must_use]
pub fn build_list_images_args(
    session: &SessionTarget,
    opts: &ListImagesOptions,
    caps: &EngineCapabilities,
) -> Vec<String> {
    let mut args = session.cli_args();
    args.extend(["image".to_owned(), "list".to_owned()]);
    if opts.all {
        args.push("--all".to_owned());
    }
    if opts.digests && caps.supports_image_digests() {
        args.push("--digests".to_owned());
    }
    for filter in &opts.filters {
        push_flag_val(&mut args, "--filter", filter);
    }
    push_flag_val(&mut args, "--format", "json");
    args
}

/// Builds capability-gated arguments for `wslc [--session <name>] image pull`.
#[must_use]
pub fn build_pull_args(
    session: &SessionTarget,
    opts: &PullImageOptions,
    caps: &EngineCapabilities,
) -> Vec<String> {
    let mut args = session.cli_args();
    args.extend(["image".to_owned(), "pull".to_owned()]);
    if opts.all_tags && caps.supports_image_all_tags() {
        args.push("--all-tags".to_owned());
    }
    if opts.quiet && caps.supports_flag("image pull", "quiet") {
        args.push("--quiet".to_owned());
    }
    args.push(opts.image.clone());
    args
}

/// Builds capability-gated arguments for `wslc [--session <name>] image push`.
#[must_use]
pub fn build_push_args(
    session: &SessionTarget,
    opts: &PushImageOptions,
    caps: &EngineCapabilities,
) -> Vec<String> {
    let mut args = session.cli_args();
    args.extend(["image".to_owned(), "push".to_owned()]);
    if opts.all_tags && caps.supports_flag("image push", "all-tags") {
        args.push("--all-tags".to_owned());
    }
    if opts.quiet && caps.supports_flag("image push", "quiet") {
        args.push("--quiet".to_owned());
    }
    args.push(opts.image.clone());
    args
}

/// Builds arguments for `wslc [--session <name>] image build`, rejecting `"-"`
/// for both build context and Dockerfile.
pub fn build_build_args(
    session: &SessionTarget,
    opts: &BuildImageOptions,
    caps: &EngineCapabilities,
) -> Result<Vec<String>, DriverError> {
    if opts.context_dir.trim().is_empty() {
        return Err(invalid_input("build context directory must not be empty"));
    }
    if opts.context_dir.trim() == "-" {
        return Err(invalid_input("stdin '-' build context is not supported"));
    }
    if opts.dockerfile.as_deref().map(str::trim) == Some("-") {
        return Err(invalid_input("stdin '-' Dockerfile is not supported"));
    }

    let mut args = session.cli_args();
    args.extend(["image".to_owned(), "build".to_owned()]);
    let cmd_key = "image build";

    push_opt_flag(&mut args, caps, cmd_key, "file", opts.dockerfile.as_deref());
    push_multi_flag(&mut args, caps, cmd_key, "tag", &opts.tags);
    push_kv_flag(&mut args, caps, cmd_key, "build-arg", &opts.build_args);
    push_map_flag(&mut args, caps, cmd_key, "label", &opts.labels);
    push_opt_flag(&mut args, caps, cmd_key, "target", opts.target.as_deref());
    push_bool_flag(&mut args, caps, cmd_key, "no-cache", opts.no_cache);
    push_bool_flag(&mut args, caps, cmd_key, "pull", opts.pull);
    push_opt_flag(
        &mut args,
        caps,
        cmd_key,
        "progress",
        opts.progress.as_deref(),
    );

    args.push(opts.context_dir.clone());
    Ok(args)
}

/// Builds arguments for `wslc [--session <name>] volume create`.
#[must_use]
pub fn build_create_volume_args(
    session: &SessionTarget,
    opts: &CreateVolumeOptions,
    caps: &EngineCapabilities,
) -> Vec<String> {
    let mut args = session.cli_args();
    args.extend(["volume".to_owned(), "create".to_owned()]);
    push_opt_flag(
        &mut args,
        caps,
        "volume create",
        "driver",
        opts.driver.as_deref(),
    );
    push_map_flag(&mut args, caps, "volume create", "opt", &opts.driver_opts);
    push_map_flag(&mut args, caps, "volume create", "label", &opts.labels);
    if let Some(name) = opts.name.as_deref()
        && !name.is_empty()
    {
        args.push(name.to_owned());
    }
    args
}

/// Builds arguments for `wslc [--session <name>] network create`, gating `--ipv6`
/// on discovered capability.
#[must_use]
pub fn build_create_network_args(
    session: &SessionTarget,
    opts: &CreateNetworkOptions,
    caps: &EngineCapabilities,
) -> Vec<String> {
    let mut args = session.cli_args();
    args.extend(["network".to_owned(), "create".to_owned()]);
    push_opt_flag(
        &mut args,
        caps,
        "network create",
        "driver",
        opts.driver.as_deref(),
    );
    push_opt_flag(
        &mut args,
        caps,
        "network create",
        "subnet",
        opts.subnet.as_deref(),
    );
    push_opt_flag(
        &mut args,
        caps,
        "network create",
        "gateway",
        opts.gateway.as_deref(),
    );
    push_opt_flag(
        &mut args,
        caps,
        "network create",
        "ip-range",
        opts.ip_range.as_deref(),
    );
    push_bool_flag(&mut args, caps, "network create", "internal", opts.internal);
    if opts.ipv6 && caps.supports_network_ipv6() {
        args.push("--ipv6".to_owned());
    }
    push_map_flag(&mut args, caps, "network create", "opt", &opts.driver_opts);
    push_map_flag(&mut args, caps, "network create", "label", &opts.labels);
    args.push(opts.name.clone());
    args
}

/// Builds arguments for `wslc [--session <name>] network connect`.
#[must_use]
pub fn build_connect_network_args(
    session: &SessionTarget,
    opts: &ConnectNetworkOptions,
    caps: &EngineCapabilities,
) -> Vec<String> {
    let mut args = session.cli_args();
    args.extend(["network".to_owned(), "connect".to_owned()]);
    push_multi_flag(
        &mut args,
        caps,
        "network connect",
        "network-alias",
        &opts.aliases,
    );
    push_opt_flag(
        &mut args,
        caps,
        "network connect",
        "ip",
        opts.ipv4_address.as_deref(),
    );
    push_map_flag(
        &mut args,
        caps,
        "network connect",
        "driver-opt",
        &opts.driver_opts,
    );
    args.push(opts.network.clone());
    args.push(opts.container.clone());
    args
}

/// Builds capability-gated arguments for `wslc [--session <name>] events --format json`.
#[must_use]
pub fn build_events_args(
    session: &SessionTarget,
    opts: &EventsOptions,
    caps: &EngineCapabilities,
) -> Vec<String> {
    let mut args = session.cli_args();
    args.push("events".to_owned());
    push_opt_flag(&mut args, caps, "events", "since", opts.since.as_deref());
    push_opt_flag(&mut args, caps, "events", "until", opts.until.as_deref());
    push_multi_flag(&mut args, caps, "events", "filter", &opts.filters);
    if caps.supports_events_json() {
        push_flag_val(&mut args, "--format", "json");
    }
    args
}

/// Builds a [`CommandSpec`] for non-interactive `wslc container exec` using
/// [`DEFAULT_MUTATION_TIMEOUT`] so long-running commands do not prematurely time out.
#[must_use]
pub fn build_exec_spec(
    wslc_exe: &Path,
    session: &SessionTarget,
    opts: &ExecCommandOptions,
) -> CommandSpec {
    let mut args = session.cli_args();
    args.extend(["container".to_owned(), "exec".to_owned()]);
    if opts.interactive {
        args.push("--interactive".to_owned());
    }
    if opts.tty {
        args.push("--tty".to_owned());
    }
    if let Some(user) = opts.user.as_deref() {
        push_flag_val(&mut args, "--user", user);
    }
    if let Some(workdir) = opts.workdir.as_deref() {
        push_flag_val(&mut args, "--workdir", workdir);
    }
    for (k, v) in &opts.env {
        push_flag_val(&mut args, "--env", &format!("{k}={v}"));
    }
    args.push(opts.container.clone());
    args.extend(opts.command.iter().cloned());
    CommandSpec::new(wslc_exe.to_path_buf(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT)
}

/// Builds arguments for `wslc [--session <name>] login --password-stdin`.
/// Passwords are never placed in argv.
#[must_use]
pub fn build_login_args(session: &SessionTarget, creds: &RegistryCredentials) -> Vec<String> {
    let mut args = session.cli_args();
    args.push("login".to_owned());
    push_flag_val(&mut args, "--username", &creds.username);
    args.push("--password-stdin".to_owned());
    if let Some(server) = creds.server.as_deref()
        && !server.is_empty()
    {
        args.push(server.to_owned());
    }
    args
}

fn push_prune_flags(args: &mut Vec<String>, opts: &PruneOptions, allow_all: bool) {
    if allow_all && opts.all {
        args.push("--all".to_owned());
    }
    for filter in &opts.filters {
        push_flag_val(args, "--filter", filter);
    }
    if opts.force {
        args.push("--force".to_owned());
    }
}

fn is_banner_line(line: &str) -> bool {
    let cleaned = line.strip_prefix('\u{feff}').unwrap_or(line).trim();
    if cleaned.is_empty() {
        return true;
    }
    let lower = cleaned.to_ascii_lowercase();
    cleaned.starts_with("版权所有")
        || cleaned.starts_with("有关此产品的隐私")
        || lower.starts_with("copyright")
        || lower.starts_with("for privacy")
        || lower.starts_with("privacy information")
}

fn is_rule_line(line: &str) -> bool {
    !line.is_empty() && line.chars().all(|c| matches!(c, '-' | '─' | '=' | ' '))
}

fn is_prose_or_notice_line(line: &str) -> bool {
    line.starts_with('[') || line.ends_with('.') || line.ends_with('。')
}

fn split_table_columns(line: &str) -> Vec<&str> {
    let mut cols = Vec::new();
    let mut start: Option<usize> = None;
    let mut ws_run = 0usize;
    for (idx, ch) in line.char_indices() {
        if ch == '\t' {
            if let Some(s) = start.take() {
                let piece = line[s..idx].trim();
                if !piece.is_empty() {
                    cols.push(piece);
                }
            }
            ws_run = 0;
        } else if ch.is_whitespace() {
            ws_run += 1;
            if ws_run >= 2
                && let Some(s) = start.take()
            {
                let piece = line[s..idx].trim();
                if !piece.is_empty() {
                    cols.push(piece);
                }
            }
        } else {
            if start.is_none() {
                start = Some(idx);
            }
            ws_run = 0;
        }
    }
    if let Some(s) = start {
        let piece = line[s..].trim();
        if !piece.is_empty() {
            cols.push(piece);
        }
    }
    cols
}

#[derive(Default)]
struct SessionColumns {
    id_col: Option<usize>,
    pid_col: Option<usize>,
    name_col: Option<usize>,
    state_col: Option<usize>,
}

fn detect_session_header(cols: &[&str]) -> Option<SessionColumns> {
    let mut mapping = SessionColumns::default();
    let mut matched = false;
    for (idx, col) in cols.iter().enumerate() {
        let trimmed = col.trim();
        let upper = trimmed.to_ascii_uppercase();
        if matches!(
            upper.as_str(),
            "NAME" | "DISPLAY NAME" | "DISPLAY_NAME" | "SESSION" | "SESSION_NAME" | "SESSION NAME"
        ) || matches!(trimmed, "名称" | "显示名称" | "会话" | "会话名称")
        {
            mapping.name_col = Some(idx);
            matched = true;
        } else if matches!(upper.as_str(), "ID" | "SESSION_ID" | "SESSION ID")
            || matches!(trimmed, "会话ID" | "会话 ID")
        {
            mapping.id_col = Some(idx);
            matched = true;
        } else if matches!(upper.as_str(), "STATE" | "STATUS") || trimmed == "状态" {
            mapping.state_col = Some(idx);
            matched = true;
        } else if matches!(upper.as_str(), "PID" | "CREATOR PID" | "CREATOR_PID")
            || matches!(trimmed, "创建者 PID" | "创建者PID")
            || upper.ends_with(" PID")
            || upper.ends_with("-PID")
        {
            mapping.pid_col = Some(idx);
            matched = true;
        }
    }
    matched.then_some(mapping)
}

fn is_valid_session_token(value: &str) -> bool {
    !value.is_empty()
        && !value.chars().any(char::is_whitespace)
        && !value.starts_with('[')
        && !value.ends_with('.')
        && !value.ends_with('。')
}

/// Parses line-oriented Docker/OCI `container diff` output (`A /path`, `C /path`, `D /path`),
/// stripping localized copyright/privacy banner lines and ignoring non-entry prose.
#[must_use]
pub fn parse_diff_output(raw: &str) -> Vec<DiffEntry> {
    let mut entries = Vec::new();
    for line in raw.lines() {
        let trimmed = line.strip_prefix('\u{feff}').unwrap_or(line).trim();
        if is_banner_line(trimmed) {
            continue;
        }
        if let Some((code, path)) = trimmed.split_once(char::is_whitespace) {
            if code.len() != 1 || !code.chars().all(|c| c.is_ascii_alphabetic()) {
                continue;
            }
            let kind = match code {
                "A" => DiffKind::Added,
                "C" | "M" => DiffKind::Modified,
                "D" => DiffKind::Deleted,
                _ => DiffKind::Unknown,
            };
            let cleaned_path = path.trim();
            if !cleaned_path.is_empty() {
                entries.push(DiffEntry {
                    kind,
                    path: cleaned_path.to_owned(),
                });
            }
        }
    }
    entries
}

/// Parses `wslc system session list` output, accepting JSON when valid and
/// falling back cleanly to structured table rows while ignoring localized
/// copyright banners, empty-state notices, and `[`-prefixed log lines.
pub fn parse_session_list_output(raw: &str) -> Result<Vec<SessionInfo>, DriverError> {
    if !strip_banner(raw).trim().is_empty() {
        match strip_banner_and_parse_list::<SessionInfo>(raw) {
            Ok(parsed) => return Ok(parsed),
            Err(_) => {
                tracing::debug!(
                    "session list output started with '[' or '{{' but was not valid JSON; falling back to table parser"
                );
            }
        }
    }

    let mut sessions = Vec::new();
    let mut header_map: Option<SessionColumns> = None;

    for line in raw.lines() {
        let trimmed = line.strip_prefix('\u{feff}').unwrap_or(line).trim();
        if is_banner_line(trimmed) || is_rule_line(trimmed) || is_prose_or_notice_line(trimmed) {
            continue;
        }

        let wide_cols = split_table_columns(trimmed);
        let ws_cols: Vec<&str> = trimmed.split_whitespace().collect();
        if ws_cols.is_empty() {
            continue;
        }

        if header_map.is_none() {
            let header_cols = if wide_cols.len() >= 2 {
                &wide_cols
            } else {
                &ws_cols
            };
            if let Some(mapping) = detect_session_header(header_cols) {
                header_map = Some(mapping);
                continue;
            }
        }

        let cols = if wide_cols.len() >= 2 {
            wide_cols
        } else if header_map.is_some() && ws_cols.len() >= 2 {
            ws_cols
        } else {
            // Without a header or multi-space/tab column separation, ignore prose lines
            // such as "No active sessions" or "没有正在运行的会话".
            continue;
        };

        let (id, name, state) = if let Some(ref map) = header_map {
            let id = map
                .id_col
                .and_then(|idx| cols.get(idx))
                .copied()
                .map(str::to_owned);
            let name = map
                .name_col
                .and_then(|idx| cols.get(idx))
                .or_else(|| {
                    cols.iter().enumerate().find_map(|(idx, val)| {
                        let is_other_known = map.id_col == Some(idx)
                            || map.pid_col == Some(idx)
                            || map.state_col == Some(idx);
                        (!is_other_known).then_some(val)
                    })
                })
                .or_else(|| cols.first())
                .copied()
                .unwrap_or_default();
            let state = map
                .state_col
                .and_then(|idx| cols.get(idx))
                .copied()
                .unwrap_or("running");
            (id, name, state)
        } else if cols.len() >= 3
            && cols[0].chars().all(|c| c.is_ascii_digit())
            && cols[1].chars().all(|c| c.is_ascii_digit())
        {
            (Some(cols[0].to_owned()), cols[2], "running")
        } else {
            (None, cols[0], cols.get(1).copied().unwrap_or("running"))
        };

        if !is_valid_session_token(name) {
            continue;
        }

        let is_default = name.eq_ignore_ascii_case("default");
        sessions.push(SessionInfo {
            name: name.to_owned(),
            id,
            state: state.to_owned(),
            is_default,
            container_count: None,
        });
    }

    Ok(sessions)
}

#[async_trait]
impl WslcDriver for CliWslcDriver {
    async fn version(&self) -> Result<String, DriverError> {
        let res = self.run_read(vec!["--version".to_owned()]).await?;
        Ok(res.stdout.trim().to_owned())
    }

    async fn capabilities(&self) -> Result<EngineCapabilities, DriverError> {
        self.probe.probe(&self.wslc_exe).await
    }

    async fn info(&self, session: &SessionTarget) -> Result<EngineInfo, DriverError> {
        let mut args = session.cli_args();
        args.extend([
            "system".to_owned(),
            "info".to_owned(),
            "--format".to_owned(),
            "json".to_owned(),
        ]);
        let res = self.run_read(args).await?;
        parse_single_or_line(&res.stdout)
    }

    async fn session_list(&self) -> Result<Vec<SessionInfo>, DriverError> {
        let res = self
            .run_read(vec![
                "system".to_owned(),
                "session".to_owned(),
                "list".to_owned(),
            ])
            .await?;
        let mut sessions = parse_session_list_output(&res.stdout)?;
        mark_current_user_default_session(&mut sessions);
        Ok(sessions)
    }

    async fn session_start(&self, session: &SessionTarget) -> Result<(), DriverError> {
        let caps = self.capabilities().await?;
        let args = build_session_start_args(session, &caps);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_long_command(spec).await?;
        Ok(())
    }

    async fn session_terminate(&self, session: &SessionTarget) -> Result<(), DriverError> {
        let mut args = session.cli_args();
        args.extend([
            "system".to_owned(),
            "session".to_owned(),
            "terminate".to_owned(),
        ]);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    fn session_shell_interactive(&self, session: &SessionTarget) -> Result<(), DriverError> {
        let mut args = session.cli_args();
        args.extend([
            "system".to_owned(),
            "session".to_owned(),
            "shell".to_owned(),
        ]);
        self.executor
            .launch_interactive_terminal(&self.wslc_exe, &args)
    }

    async fn events_stream(
        &self,
        session: &SessionTarget,
        opts: &EventsOptions,
    ) -> Result<ChildLineStream, DriverError> {
        let caps = self.capabilities().await?;
        if !caps.supports_events_json() {
            return Err(DriverError::UnsupportedCapability("events --format json"));
        }
        let args = build_events_args(session, opts, &caps);
        let spec = CommandSpec::new(self.wslc_exe.clone(), args);
        self.executor.spawn_line_stream(spec)
    }

    async fn settings_reset(&self) -> Result<(), DriverError> {
        let spec = CommandSpec::new(
            self.wslc_exe.clone(),
            vec!["settings".to_owned(), "reset".to_owned()],
        )
        .with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn wsl_shutdown_all(&self) -> Result<(), DriverError> {
        let spec = CommandSpec::new(self.wsl_exe.clone(), vec!["--shutdown".to_owned()])
            .with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn container_list(
        &self,
        session: &SessionTarget,
        opts: &ListContainersOptions,
    ) -> Result<Vec<ContainerSummary>, DriverError> {
        let caps = self.capabilities().await?;
        let args = build_list_containers_args(session, opts, &caps);
        let res = self.run_read(args).await?;
        strip_banner_and_parse_list(&res.stdout)
    }

    async fn container_run(
        &self,
        session: &SessionTarget,
        opts: &RunContainerOptions,
    ) -> Result<String, DriverError> {
        let caps = self.capabilities().await?;
        let args = build_run_args(session, opts, &caps);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        let res = self.run_long_command(spec).await?;
        Ok(res.stdout.trim().to_owned())
    }

    async fn container_create(
        &self,
        session: &SessionTarget,
        opts: &RunContainerOptions,
    ) -> Result<String, DriverError> {
        let caps = self.capabilities().await?;
        let args = build_create_args(session, opts, &caps);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        let res = self.run_long_command(spec).await?;
        Ok(res.stdout.trim().to_owned())
    }

    async fn container_start(&self, session: &SessionTarget, id: &str) -> Result<(), DriverError> {
        if let Some(ref hook) = self.remote_hook
            && hook.container_start(session, id).await?
        {
            return Ok(());
        }
        let mut args = session.cli_args();
        args.extend(["container".to_owned(), "start".to_owned(), id.to_owned()]);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn container_stop(
        &self,
        session: &SessionTarget,
        id: &str,
        timeout_secs: Option<i64>,
    ) -> Result<(), DriverError> {
        let caps = self.capabilities().await?;
        let args = build_stop_args(session, id, timeout_secs, &caps);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn container_restart(
        &self,
        session: &SessionTarget,
        id: &str,
        timeout_secs: Option<i64>,
    ) -> Result<(), DriverError> {
        let caps = self.capabilities().await?;
        let sub_args = build_restart_args(&SessionTarget::Default, id, timeout_secs, &caps);
        if let Some(ref hook) = self.remote_hook
            && hook.container_restart(session, &sub_args).await?
        {
            return Ok(());
        }
        let mut args = session.cli_args();
        args.extend(sub_args);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn container_kill(
        &self,
        session: &SessionTarget,
        id: &str,
        signal: Option<&str>,
    ) -> Result<(), DriverError> {
        let mut args = session.cli_args();
        args.extend(["container".to_owned(), "kill".to_owned()]);
        if let Some(sig) = signal {
            push_flag_val(&mut args, "--signal", sig);
        }
        args.push(id.to_owned());
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn container_remove(
        &self,
        session: &SessionTarget,
        id: &str,
        force: bool,
        volumes: bool,
    ) -> Result<(), DriverError> {
        let mut args = session.cli_args();
        args.extend(["container".to_owned(), "remove".to_owned()]);
        if force {
            args.push("--force".to_owned());
        }
        if volumes {
            args.push("--volumes".to_owned());
        }
        args.push(id.to_owned());
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn container_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError> {
        let mut args = session.cli_args();
        args.extend(["container".to_owned(), "prune".to_owned()]);
        push_prune_flags(&mut args, opts, false);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await
    }

    async fn container_inspect(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<String, DriverError> {
        let mut args = session.cli_args();
        args.extend(["container".to_owned(), "inspect".to_owned(), id.to_owned()]);
        let res = self.run_read(args).await?;
        Ok(clean_inspect_stdout(res.stdout))
    }

    async fn container_stats(
        &self,
        session: &SessionTarget,
        all: bool,
    ) -> Result<Vec<ContainerStats>, DriverError> {
        let mut args = session.cli_args();
        args.extend(["container".to_owned(), "stats".to_owned()]);
        if all {
            args.push("--all".to_owned());
        }
        push_flag_val(&mut args, "--format", "json");
        let res = self.run_read(args).await?;
        strip_banner_and_parse_list(&res.stdout)
    }

    async fn container_logs_stream(
        &self,
        session: &SessionTarget,
        opts: &LogsOptions,
    ) -> Result<ChildLineStream, DriverError> {
        let caps = self.capabilities().await?;
        let args = build_logs_args(session, opts, &caps);
        let spec = CommandSpec::new(self.wslc_exe.clone(), args);
        self.executor.spawn_merged_line_stream(spec)
    }

    async fn container_cp(
        &self,
        session: &SessionTarget,
        opts: &CopyFilesOptions,
    ) -> Result<(), DriverError> {
        let caps = self.capabilities().await?;
        let args = build_cp_args(session, opts, &caps)?;
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn container_export(
        &self,
        session: &SessionTarget,
        id: &str,
        output_path: &Path,
    ) -> Result<(), DriverError> {
        let mut args = session.cli_args();
        args.extend(["container".to_owned(), "export".to_owned()]);
        push_flag_val(&mut args, "--output", &output_path.to_string_lossy());
        args.push(id.to_owned());
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_long_command(spec).await?;
        Ok(())
    }

    async fn container_exec(
        &self,
        session: &SessionTarget,
        opts: &ExecCommandOptions,
    ) -> Result<ExecResult, DriverError> {
        if let Some(ref hook) = self.remote_hook {
            hook.restore_shares_for_exec(session, &opts.container)
                .await?;
        }
        let spec = build_exec_spec(&self.wslc_exe, session, opts);
        let cmd_label = format_command_for_log(&spec);
        let res = self.executor.run(spec).await?;
        ensure_success(cmd_label, res)
    }

    fn container_exec_interactive(
        &self,
        session: &SessionTarget,
        id: &str,
        shell_cmd: &[String],
    ) -> Result<(), DriverError> {
        if let Some(ref hook) = self.remote_hook
            && hook.should_restore_shares_for_exec(session)
        {
            run_sync_remote_restore(Arc::clone(hook), session.clone(), id.to_owned())?;
        }
        let mut args = session.cli_args();
        args.extend([
            "container".to_owned(),
            "exec".to_owned(),
            "-it".to_owned(),
            id.to_owned(),
        ]);
        if shell_cmd.is_empty() {
            args.push("sh".to_owned());
        } else {
            args.extend(shell_cmd.iter().cloned());
        }
        self.executor
            .launch_interactive_terminal(&self.wslc_exe, &args)
    }

    fn container_attach_interactive(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<(), DriverError> {
        let mut args = session.cli_args();
        args.extend(["container".to_owned(), "attach".to_owned(), id.to_owned()]);
        self.executor
            .launch_interactive_terminal(&self.wslc_exe, &args)
    }

    async fn container_diff(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<Vec<DiffEntry>, DriverError> {
        let caps = self.capabilities().await?;
        if !caps.supports_container_diff() {
            return Err(DriverError::UnsupportedCapability("container diff"));
        }
        let mut args = session.cli_args();
        args.extend(["container".to_owned(), "diff".to_owned(), id.to_owned()]);
        let res = self.run_read(args).await?;
        Ok(parse_diff_output(&res.stdout))
    }

    async fn image_list(
        &self,
        session: &SessionTarget,
        opts: &ListImagesOptions,
    ) -> Result<Vec<ImageSummary>, DriverError> {
        let caps = self.capabilities().await?;
        let args = build_list_images_args(session, opts, &caps);
        let res = self.run_read(args).await?;
        strip_banner_and_parse_list(&res.stdout)
    }

    async fn image_pull(
        &self,
        session: &SessionTarget,
        opts: &PullImageOptions,
    ) -> Result<ExecResult, DriverError> {
        let caps = self.capabilities().await?;
        let args = build_pull_args(session, opts, &caps);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_long_command(spec).await
    }

    async fn image_pull_stream(
        &self,
        session: &SessionTarget,
        opts: &PullImageOptions,
    ) -> Result<CommandOutputStream, DriverError> {
        let caps = self.capabilities().await?;
        let args = build_pull_args(session, opts, &caps);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.executor.spawn_pty_output_stream(spec)
    }

    async fn image_build(
        &self,
        session: &SessionTarget,
        opts: &BuildImageOptions,
    ) -> Result<ExecResult, DriverError> {
        let caps = self.capabilities().await?;
        let args = build_build_args(session, opts, &caps)?;
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_long_command(spec).await
    }

    async fn image_tag(
        &self,
        session: &SessionTarget,
        source: &str,
        target: &str,
    ) -> Result<(), DriverError> {
        let mut args = session.cli_args();
        args.extend([
            "image".to_owned(),
            "tag".to_owned(),
            source.to_owned(),
            target.to_owned(),
        ]);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn image_push(
        &self,
        session: &SessionTarget,
        opts: &PushImageOptions,
    ) -> Result<ExecResult, DriverError> {
        let caps = self.capabilities().await?;
        let args = build_push_args(session, opts, &caps);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_long_command(spec).await
    }

    async fn image_save(
        &self,
        session: &SessionTarget,
        images: &[String],
        output_path: &Path,
    ) -> Result<(), DriverError> {
        let mut args = session.cli_args();
        args.extend(["image".to_owned(), "save".to_owned()]);
        push_flag_val(&mut args, "--output", &output_path.to_string_lossy());
        args.extend(images.iter().cloned());
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_long_command(spec).await?;
        Ok(())
    }

    async fn image_load(
        &self,
        session: &SessionTarget,
        input_path: &Path,
    ) -> Result<ExecResult, DriverError> {
        let mut args = session.cli_args();
        args.extend(["image".to_owned(), "load".to_owned()]);
        push_flag_val(&mut args, "--input", &input_path.to_string_lossy());
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_long_command(spec).await
    }

    async fn image_import(
        &self,
        session: &SessionTarget,
        tarball_path: &Path,
        image_ref: Option<&str>,
    ) -> Result<ExecResult, DriverError> {
        let mut args = session.cli_args();
        args.extend([
            "image".to_owned(),
            "import".to_owned(),
            tarball_path.to_string_lossy().into_owned(),
        ]);
        if let Some(target) = image_ref
            && !target.is_empty()
        {
            args.push(target.to_owned());
        }
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_long_command(spec).await
    }

    async fn image_inspect(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<String, DriverError> {
        let mut args = session.cli_args();
        args.extend(["image".to_owned(), "inspect".to_owned(), id.to_owned()]);
        let res = self.run_read(args).await?;
        Ok(clean_inspect_stdout(res.stdout))
    }

    async fn image_remove(
        &self,
        session: &SessionTarget,
        id: &str,
        force: bool,
        no_prune: bool,
    ) -> Result<(), DriverError> {
        let mut args = session.cli_args();
        args.extend(["image".to_owned(), "remove".to_owned()]);
        if force {
            args.push("--force".to_owned());
        }
        if no_prune {
            args.push("--no-prune".to_owned());
        }
        args.push(id.to_owned());
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn image_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError> {
        let mut args = session.cli_args();
        args.extend(["image".to_owned(), "prune".to_owned()]);
        push_prune_flags(&mut args, opts, true);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await
    }

    async fn volume_list(
        &self,
        session: &SessionTarget,
    ) -> Result<Vec<VolumeSummary>, DriverError> {
        let mut args = session.cli_args();
        args.extend([
            "volume".to_owned(),
            "list".to_owned(),
            "--format".to_owned(),
            "json".to_owned(),
        ]);
        let res = self.run_read(args).await?;
        strip_banner_and_parse_list(&res.stdout)
    }

    async fn volume_create(
        &self,
        session: &SessionTarget,
        opts: &CreateVolumeOptions,
    ) -> Result<String, DriverError> {
        let caps = self.capabilities().await?;
        let args = build_create_volume_args(session, opts, &caps);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        let res = self.run_mutation(spec).await?;
        Ok(res.stdout.trim().to_owned())
    }

    async fn volume_inspect(
        &self,
        session: &SessionTarget,
        name: &str,
    ) -> Result<String, DriverError> {
        let mut args = session.cli_args();
        args.extend(["volume".to_owned(), "inspect".to_owned(), name.to_owned()]);
        let res = self.run_read(args).await?;
        Ok(clean_inspect_stdout(res.stdout))
    }

    async fn volume_remove(
        &self,
        session: &SessionTarget,
        name: &str,
        force: bool,
    ) -> Result<(), DriverError> {
        if let Some(ref hook) = self.remote_hook
            && hook.volume_remove(session, name, force).await?
        {
            return Ok(());
        }
        let mut args = session.cli_args();
        args.extend(["volume".to_owned(), "remove".to_owned()]);
        if force {
            args.push("--force".to_owned());
        }
        args.push(name.to_owned());
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn volume_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError> {
        if opts.all
            && let Some(ref hook) = self.remote_hook
        {
            let has_remote_volumes = self
                .volume_list(session)
                .await?
                .iter()
                .any(|v| is_remote_volume(&v.name));
            if let Some(res) = hook.volume_prune(session, opts, has_remote_volumes).await? {
                return Ok(res);
            }
        }
        let mut args = session.cli_args();
        args.extend(["volume".to_owned(), "prune".to_owned()]);
        push_prune_flags(&mut args, opts, true);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await
    }

    async fn network_list(
        &self,
        session: &SessionTarget,
    ) -> Result<Vec<NetworkSummary>, DriverError> {
        let mut args = session.cli_args();
        args.extend([
            "network".to_owned(),
            "list".to_owned(),
            "--format".to_owned(),
            "json".to_owned(),
        ]);
        let res = self.run_read(args).await?;
        strip_banner_and_parse_list(&res.stdout)
    }

    async fn network_create(
        &self,
        session: &SessionTarget,
        opts: &CreateNetworkOptions,
    ) -> Result<String, DriverError> {
        let caps = self.capabilities().await?;
        let args = build_create_network_args(session, opts, &caps);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        let res = self.run_mutation(spec).await?;
        Ok(res.stdout.trim().to_owned())
    }

    async fn network_connect(
        &self,
        session: &SessionTarget,
        opts: &ConnectNetworkOptions,
    ) -> Result<(), DriverError> {
        let caps = self.capabilities().await?;
        let args = build_connect_network_args(session, opts, &caps);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn network_disconnect(
        &self,
        session: &SessionTarget,
        network: &str,
        container: &str,
    ) -> Result<(), DriverError> {
        let mut args = session.cli_args();
        args.extend([
            "network".to_owned(),
            "disconnect".to_owned(),
            network.to_owned(),
            container.to_owned(),
        ]);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn network_inspect(
        &self,
        session: &SessionTarget,
        name: &str,
    ) -> Result<String, DriverError> {
        let mut args = session.cli_args();
        args.extend(["network".to_owned(), "inspect".to_owned(), name.to_owned()]);
        let res = self.run_read(args).await?;
        Ok(clean_inspect_stdout(res.stdout))
    }

    async fn network_remove(&self, session: &SessionTarget, name: &str) -> Result<(), DriverError> {
        let mut args = session.cli_args();
        args.extend(["network".to_owned(), "remove".to_owned(), name.to_owned()]);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn network_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError> {
        let mut args = session.cli_args();
        args.extend(["network".to_owned(), "prune".to_owned()]);
        push_prune_flags(&mut args, opts, false);
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await
    }

    async fn login_stdin(
        &self,
        session: &SessionTarget,
        creds: RegistryCredentials,
    ) -> Result<(), DriverError> {
        let args = build_login_args(session, &creds);
        let spec = CommandSpec::new(self.wslc_exe.clone(), args)
            .with_stdin(creds.password)
            .with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }

    async fn logout(
        &self,
        session: &SessionTarget,
        server: Option<&str>,
    ) -> Result<(), DriverError> {
        let mut args = session.cli_args();
        args.push("logout".to_owned());
        if let Some(host) = server
            && !host.is_empty()
        {
            args.push(host.to_owned());
        }
        let spec =
            CommandSpec::new(self.wslc_exe.clone(), args).with_timeout(DEFAULT_MUTATION_TIMEOUT);
        self.run_mutation(spec).await?;
        Ok(())
    }
}

fn mark_current_user_default_session(sessions: &mut [SessionInfo]) {
    let Some(username) = std::env::var("USERNAME")
        .ok()
        .or_else(|| std::env::var("USER").ok())
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty())
    else {
        return;
    };
    let expected = format!("wslc-cli-{username}");
    for session in sessions {
        if !session.is_default && session.name.eq_ignore_ascii_case(&expected) {
            session.is_default = true;
        }
    }
}

fn run_sync_remote_restore(
    hook: Arc<dyn RemoteLifecycleHook>,
    session: SessionTarget,
    id: String,
) -> Result<(), DriverError> {
    std::thread::Builder::new()
        .name("wslc-remote-restore".to_owned())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(DriverError::Io)?;
            rt.block_on(hook.restore_shares_for_exec(&session, &id))
        })
        .map_err(DriverError::Io)?
        .join()
        .map_err(|_| {
            DriverError::RemoteProbeFailed(
                "pre-exec wslc-remote restore thread panicked".to_owned(),
            )
        })?
}

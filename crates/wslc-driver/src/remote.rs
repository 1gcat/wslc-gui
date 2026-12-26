use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;

use crate::cli_driver::{RemoteLifecycleHook, ensure_success};
use crate::driver::PruneOptions;
use crate::error::DriverError;
use crate::exec::{CommandSpec, DEFAULT_MUTATION_TIMEOUT, ProcessExecutor, format_command_for_log};
use crate::model::{ExecResult, SessionTarget};

/// Prefix identifying NFS-backed volumes managed by `wslc-remote`.
pub const REMOTE_VOLUME_PREFIX: &str = "wslcr_";

/// Environment variable disabling `wslc-remote` integration (`0|false|off|no`).
pub const ENV_REMOTE: &str = "WSLC_GUI_REMOTE";

/// Environment variable pinning `wslc-remote` probing and execution to a WSL distro.
pub const ENV_REMOTE_DISTRO: &str = "WSLC_GUI_REMOTE_DISTRO";

/// Timeout for the one-time `wslc-remote` availability probe.
pub const REMOTE_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// Timeout for lifecycle-sensitive commands routed through `wslc-remote`.
pub const REMOTE_START_TIMEOUT: Duration = Duration::from_secs(60);

const PROBE_SCRIPT: &str = "command -v wslc >/dev/null 2>&1 && wslc _help >/dev/null 2>&1";

/// User or environment configuration controlling `wslc-remote` integration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteMode {
    #[default]
    Auto,
    Disabled,
    Distro(String),
}

/// Cached probe status for `wslc-remote` in the current session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteStatus {
    #[default]
    Unprobed,
    Available {
        distro: Option<String>,
    },
    Unavailable,
    Disabled,
}

/// Injectable execution backend for [`RemoteBridge`] (`wsl.exe` and native `wslc.exe` fallback).
#[async_trait]
pub trait RemoteRunner: Send + Sync {
    async fn run(&self, spec: CommandSpec) -> Result<ExecResult, DriverError>;
}

#[async_trait]
impl RemoteRunner for ProcessExecutor {
    async fn run(&self, spec: CommandSpec) -> Result<ExecResult, DriverError> {
        self.run_non_interactive(spec).await
    }
}

/// Returns `true` if `name` is a `wslc-remote` NFS-backed volume (`wslcr_*`).
#[must_use]
pub fn is_remote_volume(name: &str) -> bool {
    name.starts_with(REMOTE_VOLUME_PREFIX)
}

/// POSIX single-quote escaping (`'` → `'\''`) for arguments passed to `bash -lc`.
#[must_use]
pub fn shell_quote(arg: &str) -> String {
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

/// Derives a [`RemoteMode`] from an environment lookup closure without mutating
/// process-global environment variables.
#[must_use]
pub fn mode_from_env<F>(get_env: F) -> RemoteMode
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(raw) = get_env(ENV_REMOTE) {
        let normalized = raw.trim().to_ascii_lowercase();
        if matches!(normalized.as_str(), "0" | "false" | "off" | "no") {
            return RemoteMode::Disabled;
        }
    }

    if let Some(distro) = get_env(ENV_REMOTE_DISTRO) {
        let trimmed = distro.trim();
        if !trimmed.is_empty() {
            return RemoteMode::Distro(trimmed.to_owned());
        }
    }

    RemoteMode::Auto
}

struct BridgeState {
    mode: RemoteMode,
    status: RemoteStatus,
    generation: u64,
}

struct BridgeInner {
    wslc_exe: PathBuf,
    wsl_exe: PathBuf,
    remote_runner: Arc<dyn RemoteRunner>,
    native_runner: Arc<dyn RemoteRunner>,
    state: Mutex<BridgeState>,
    probe_lock: AsyncMutex<()>,
}

/// Defensive `wslc-remote` router and `wslcr_*` host-data protection gate.
///
/// Only default-session `container start`, `container restart`, pre-`exec` NFS
/// share revival, `volume remove`, and `volume prune --all` may route through
/// `wslc-remote`. Container creation (`run` / `create`) always executes natively.
#[derive(Clone)]
pub struct RemoteBridge {
    inner: Arc<BridgeInner>,
}

impl RemoteBridge {
    /// Creates a bridge backed by `executor`, honoring `WSLC_GUI_REMOTE` and
    /// `WSLC_GUI_REMOTE_DISTRO` from the current process environment.
    #[must_use]
    pub fn new(wslc_exe: PathBuf, executor: ProcessExecutor) -> Self {
        let runner: Arc<dyn RemoteRunner> = Arc::new(executor);
        let mode = mode_from_env(|key| std::env::var(key).ok());
        Self::with_runners(
            wslc_exe,
            PathBuf::from("wsl.exe"),
            Arc::clone(&runner),
            runner,
            mode,
        )
    }

    /// Creates a bridge with explicit `wsl.exe` path, injectable runners, and mode.
    #[must_use]
    pub fn with_runners(
        wslc_exe: PathBuf,
        wsl_exe: PathBuf,
        remote_runner: Arc<dyn RemoteRunner>,
        native_runner: Arc<dyn RemoteRunner>,
        mode: RemoteMode,
    ) -> Self {
        let normalized_mode = normalize_mode(mode);
        let status = initial_status(&normalized_mode);
        Self {
            inner: Arc::new(BridgeInner {
                wslc_exe,
                wsl_exe,
                remote_runner,
                native_runner,
                state: Mutex::new(BridgeState {
                    mode: normalized_mode,
                    status,
                    generation: 0,
                }),
                probe_lock: AsyncMutex::new(()),
            }),
        }
    }

    /// Overrides the `wsl.exe` executable path used for probing and remote calls.
    #[must_use]
    pub fn with_wsl_exe(self, wsl_exe: PathBuf) -> Self {
        let state = self.inner.state.lock();
        let cloned_state = BridgeState {
            mode: state.mode.clone(),
            status: state.status.clone(),
            generation: state.generation,
        };
        drop(state);
        Self {
            inner: Arc::new(BridgeInner {
                wslc_exe: self.inner.wslc_exe.clone(),
                wsl_exe,
                remote_runner: Arc::clone(&self.inner.remote_runner),
                native_runner: Arc::clone(&self.inner.native_runner),
                state: Mutex::new(cloned_state),
                probe_lock: AsyncMutex::new(()),
            }),
        }
    }

    /// Replaces the current [`RemoteMode`] and returns `self` for chaining.
    #[must_use]
    pub fn with_mode(self, mode: RemoteMode) -> Self {
        self.set_mode(mode);
        self
    }

    /// Returns the currently cached [`RemoteStatus`].
    #[must_use]
    pub fn status(&self) -> RemoteStatus {
        self.inner.state.lock().status.clone()
    }

    /// Updates the configured [`RemoteMode`], clearing any cached probe result
    /// when the mode changes so the next lifecycle operation re-probes cleanly.
    pub fn set_mode(&self, mode: RemoteMode) {
        let normalized = normalize_mode(mode);
        let mut state = self.inner.state.lock();
        if state.mode != normalized {
            state.generation = state.generation.wrapping_add(1);
            state.status = initial_status(&normalized);
            state.mode = normalized;
        }
    }

    /// Routes strictly defensive default-session lifecycle operations through
    /// `wslc-remote` when available; all other commands execute natively.
    pub async fn run_lifecycle_aware(
        &self,
        session: &SessionTarget,
        args: &[String],
    ) -> Result<ExecResult, DriverError> {
        let (has_session_arg, sub_args) = strip_leading_session_flag(args);
        let effective_default = session.is_default() && !has_session_arg;

        if !effective_default {
            if let Some(remote_vol) = find_removed_remote_volume(sub_args) {
                return Err(unsafe_named_session_error(&remote_vol));
            }
            if is_volume_prune_all(sub_args) {
                return Err(unsafe_prune_all_error(true));
            }
            return self.run_native(session, args).await;
        }

        if !is_defensive_remote_args(sub_args) {
            return self.run_native(session, args).await;
        }

        match self.ensure_probed().await? {
            RemoteStatus::Available { distro } => {
                self.run_remote(distro.as_deref(), sub_args).await
            }
            RemoteStatus::Unavailable | RemoteStatus::Disabled => {
                if let Some(remote_vol) = find_removed_remote_volume(sub_args) {
                    return Err(unsafe_unavailable_error(&remote_vol));
                }
                if is_volume_prune_all(sub_args) {
                    return Err(unsafe_prune_all_error(false));
                }
                self.run_native(session, args).await
            }
            RemoteStatus::Unprobed => Err(DriverError::RemoteProbeFailed(
                "probe completed without conclusive status".to_owned(),
            )),
        }
    }

    /// Revives `wslc-remote` NFS shares before running native `container exec`
    /// on the default session.
    pub async fn restore_shares_for_exec(
        &self,
        session: &SessionTarget,
        container_id: &str,
    ) -> Result<(), DriverError> {
        if !session.is_default() {
            return Ok(());
        }
        if container_id.trim().is_empty() {
            return Err(DriverError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "container id must not be empty",
            )));
        }

        match self.ensure_probed().await? {
            RemoteStatus::Available { distro } => {
                let args = vec![
                    "container".to_owned(),
                    "start".to_owned(),
                    container_id.to_owned(),
                ];
                self.run_remote(distro.as_deref(), &args).await?;
                Ok(())
            }
            RemoteStatus::Unavailable | RemoteStatus::Disabled => Ok(()),
            RemoteStatus::Unprobed => Err(DriverError::RemoteProbeFailed(
                "probe completed without conclusive status".to_owned(),
            )),
        }
    }

    /// Safely removes a volume, blocking raw native deletion of `wslcr_*` volumes
    /// unless `force_unsafe_raw` is explicitly set.
    pub async fn remove_volume_safe(
        &self,
        session: &SessionTarget,
        name: &str,
        force_unsafe_raw: bool,
    ) -> Result<ExecResult, DriverError> {
        self.remove_volume_safe_with_force(session, name, false, force_unsafe_raw)
            .await
    }

    /// Safely removes a volume while preserving the CLI `--force` flag.
    pub async fn remove_volume_safe_with_force(
        &self,
        session: &SessionTarget,
        name: &str,
        force: bool,
        force_unsafe_raw: bool,
    ) -> Result<ExecResult, DriverError> {
        let args = build_volume_remove_args(name, force);
        match self
            .decide_volume_remove(session, name, force_unsafe_raw)
            .await?
        {
            Route::Remote(distro) => self.run_remote(distro.as_deref(), &args).await,
            Route::Native => self.run_native(session, &args).await,
        }
    }

    /// Safely prunes volumes, guarding `wslcr_*` volumes on `volume prune --all`
    /// unless `force_unsafe_raw` is explicitly set.
    pub async fn prune_volumes_safe(
        &self,
        session: &SessionTarget,
        all: bool,
        has_remote_volumes: bool,
        force_unsafe_raw: bool,
    ) -> Result<ExecResult, DriverError> {
        let opts = PruneOptions {
            all,
            filters: Vec::new(),
            force: false,
        };
        self.prune_volumes_safe_with_opts(session, &opts, has_remote_volumes, force_unsafe_raw)
            .await
    }

    /// Safely prunes volumes while preserving filters and `--force`.
    pub async fn prune_volumes_safe_with_opts(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
        has_remote_volumes: bool,
        force_unsafe_raw: bool,
    ) -> Result<ExecResult, DriverError> {
        let args = build_volume_prune_args(opts);
        match self
            .decide_volume_prune(session, opts.all, has_remote_volumes, force_unsafe_raw)
            .await?
        {
            Route::Remote(distro) => self.run_remote(distro.as_deref(), &args).await,
            Route::Native => self.run_native(session, &args).await,
        }
    }

    async fn decide_volume_remove(
        &self,
        session: &SessionTarget,
        name: &str,
        force_unsafe_raw: bool,
    ) -> Result<Route, DriverError> {
        let remote_vol = is_remote_volume(name);
        if !session.is_default() {
            if remote_vol && !force_unsafe_raw {
                return Err(unsafe_named_session_error(name));
            }
            return Ok(Route::Native);
        }

        match self.ensure_probed().await? {
            RemoteStatus::Available { distro } => Ok(Route::Remote(distro)),
            RemoteStatus::Unavailable | RemoteStatus::Disabled => {
                if remote_vol && !force_unsafe_raw {
                    return Err(unsafe_unavailable_error(name));
                }
                Ok(Route::Native)
            }
            RemoteStatus::Unprobed => Err(DriverError::RemoteProbeFailed(
                "probe completed without conclusive status".to_owned(),
            )),
        }
    }

    async fn decide_volume_prune(
        &self,
        session: &SessionTarget,
        all: bool,
        has_remote_volumes: bool,
        force_unsafe_raw: bool,
    ) -> Result<Route, DriverError> {
        if !all {
            return Ok(Route::Native);
        }

        if !session.is_default() {
            if has_remote_volumes && !force_unsafe_raw {
                return Err(unsafe_named_session_error("wslcr_*"));
            }
            return Ok(Route::Native);
        }

        match self.ensure_probed().await? {
            RemoteStatus::Available { distro } => Ok(Route::Remote(distro)),
            RemoteStatus::Unavailable | RemoteStatus::Disabled => {
                if has_remote_volumes && !force_unsafe_raw {
                    return Err(unsafe_unavailable_error("wslcr_*"));
                }
                Ok(Route::Native)
            }
            RemoteStatus::Unprobed => Err(DriverError::RemoteProbeFailed(
                "probe completed without conclusive status".to_owned(),
            )),
        }
    }

    async fn ensure_probed(&self) -> Result<RemoteStatus, DriverError> {
        loop {
            {
                let state = self.inner.state.lock();
                if !matches!(state.status, RemoteStatus::Unprobed) {
                    return Ok(state.status.clone());
                }
            }

            let _guard = self.inner.probe_lock.lock().await;
            let (generation, distro) = {
                let state = self.inner.state.lock();
                match &state.status {
                    RemoteStatus::Unprobed => {}
                    other => return Ok(other.clone()),
                }
                let distro = match &state.mode {
                    RemoteMode::Auto => None,
                    RemoteMode::Distro(name) => Some(name.clone()),
                    RemoteMode::Disabled => return Ok(RemoteStatus::Disabled),
                };
                (state.generation, distro)
            };

            let spec = CommandSpec::new(
                self.inner.wsl_exe.clone(),
                build_wsl_args(distro.as_deref(), PROBE_SCRIPT),
            )
            .with_timeout(REMOTE_PROBE_TIMEOUT);

            let exec = self
                .inner
                .remote_runner
                .run(spec)
                .await
                .map_err(|err| DriverError::RemoteProbeFailed(err.to_string()))?;

            let conclusive = if exec.success() {
                RemoteStatus::Available { distro }
            } else if exec.exit_code.is_some() {
                RemoteStatus::Unavailable
            } else {
                return Err(DriverError::RemoteProbeFailed(
                    "probe process terminated without an exit code".to_owned(),
                ));
            };

            let mut state = self.inner.state.lock();
            if state.generation == generation {
                state.status = conclusive.clone();
                return Ok(conclusive);
            }
            // Mode changed while probing; re-evaluate against the latest mode/status.
        }
    }

    async fn run_remote(
        &self,
        distro: Option<&str>,
        args: &[String],
    ) -> Result<ExecResult, DriverError> {
        let bash_cmd = build_remote_command(args);
        let spec = CommandSpec::new(
            self.inner.wsl_exe.clone(),
            build_wsl_args(distro, &bash_cmd),
        )
        .with_timeout(REMOTE_START_TIMEOUT);
        let cmd_label = format_command_for_log(&spec);
        let res = self.inner.remote_runner.run(spec).await?;
        ensure_success(cmd_label, res)
    }

    async fn run_native(
        &self,
        session: &SessionTarget,
        args: &[String],
    ) -> Result<ExecResult, DriverError> {
        let mut full_args = session.cli_args();
        full_args.extend(args.iter().cloned());
        let spec = CommandSpec::new(self.inner.wslc_exe.clone(), full_args)
            .with_timeout(DEFAULT_MUTATION_TIMEOUT);
        let cmd_label = format_command_for_log(&spec);
        let res = self.inner.native_runner.run(spec).await?;
        ensure_success(cmd_label, res)
    }
}

#[async_trait]
impl RemoteLifecycleHook for RemoteBridge {
    async fn container_start(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<bool, DriverError> {
        if !session.is_default() {
            return Ok(false);
        }
        match self.ensure_probed().await? {
            RemoteStatus::Available { distro } => {
                let args = vec!["container".to_owned(), "start".to_owned(), id.to_owned()];
                self.run_remote(distro.as_deref(), &args).await?;
                Ok(true)
            }
            RemoteStatus::Unavailable | RemoteStatus::Disabled => Ok(false),
            RemoteStatus::Unprobed => Err(DriverError::RemoteProbeFailed(
                "probe completed without conclusive status".to_owned(),
            )),
        }
    }

    async fn container_restart(
        &self,
        session: &SessionTarget,
        args: &[String],
    ) -> Result<bool, DriverError> {
        if !session.is_default() {
            return Ok(false);
        }
        match self.ensure_probed().await? {
            RemoteStatus::Available { distro } => {
                self.run_remote(distro.as_deref(), args).await?;
                Ok(true)
            }
            RemoteStatus::Unavailable | RemoteStatus::Disabled => Ok(false),
            RemoteStatus::Unprobed => Err(DriverError::RemoteProbeFailed(
                "probe completed without conclusive status".to_owned(),
            )),
        }
    }

    async fn restore_shares_for_exec(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<(), DriverError> {
        Self::restore_shares_for_exec(self, session, id).await
    }

    fn should_restore_shares_for_exec(&self, session: &SessionTarget) -> bool {
        session.is_default()
            && !matches!(
                self.status(),
                RemoteStatus::Disabled | RemoteStatus::Unavailable
            )
    }

    async fn volume_remove(
        &self,
        session: &SessionTarget,
        name: &str,
        force: bool,
    ) -> Result<bool, DriverError> {
        match self.decide_volume_remove(session, name, false).await? {
            Route::Remote(distro) => {
                let args = build_volume_remove_args(name, force);
                self.run_remote(distro.as_deref(), &args).await?;
                Ok(true)
            }
            Route::Native => Ok(false),
        }
    }

    async fn volume_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
        has_remote_volumes: bool,
    ) -> Result<Option<ExecResult>, DriverError> {
        match self
            .decide_volume_prune(session, opts.all, has_remote_volumes, false)
            .await?
        {
            Route::Remote(distro) => {
                let args = build_volume_prune_args(opts);
                let res = self.run_remote(distro.as_deref(), &args).await?;
                Ok(Some(res))
            }
            Route::Native => Ok(None),
        }
    }
}

enum Route {
    Remote(Option<String>),
    Native,
}

fn normalize_mode(mode: RemoteMode) -> RemoteMode {
    match mode {
        RemoteMode::Distro(name) => {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                RemoteMode::Auto
            } else {
                RemoteMode::Distro(trimmed.to_owned())
            }
        }
        other => other,
    }
}

const fn initial_status(mode: &RemoteMode) -> RemoteStatus {
    match mode {
        RemoteMode::Disabled => RemoteStatus::Disabled,
        RemoteMode::Auto | RemoteMode::Distro(_) => RemoteStatus::Unprobed,
    }
}

fn build_wsl_args(distro: Option<&str>, bash_cmd: &str) -> Vec<String> {
    let mut args = Vec::with_capacity(if distro.is_some() { 6 } else { 4 });
    if let Some(name) = distro {
        args.push("-d".to_owned());
        args.push(name.to_owned());
    }
    args.push("--".to_owned());
    args.push("bash".to_owned());
    args.push("-lc".to_owned());
    args.push(bash_cmd.to_owned());
    args
}

fn build_remote_command(args: &[String]) -> String {
    let mut cmd = String::from("exec wslc");
    for arg in args {
        cmd.push(' ');
        cmd.push_str(&shell_quote(arg));
    }
    cmd
}

fn build_volume_remove_args(name: &str, force: bool) -> Vec<String> {
    let mut args = vec!["volume".to_owned(), "remove".to_owned()];
    if force {
        args.push("--force".to_owned());
    }
    args.push(name.to_owned());
    args
}

fn build_volume_prune_args(opts: &PruneOptions) -> Vec<String> {
    let mut args = vec!["volume".to_owned(), "prune".to_owned()];
    if opts.all {
        args.push("--all".to_owned());
    }
    for filter in &opts.filters {
        args.push("--filter".to_owned());
        args.push(filter.clone());
    }
    if opts.force {
        args.push("--force".to_owned());
    }
    args
}

fn strip_leading_session_flag(args: &[String]) -> (bool, &[String]) {
    if let Some(first) = args.first() {
        if first == "--session" && args.len() >= 2 {
            return (true, &args[2..]);
        }
        if first.starts_with("--session=") {
            return (true, &args[1..]);
        }
    }
    (false, args)
}

fn is_volume_prune_all(args: &[String]) -> bool {
    if !matches!(
        (
            args.first().map(String::as_str),
            args.get(1).map(String::as_str),
        ),
        (Some("volume"), Some("prune"))
    ) {
        return false;
    }
    let mut iter = args[2..].iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if arg == "--filter" {
            let _ = iter.next();
            continue;
        }
        if arg == "--all"
            || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('a'))
        {
            return true;
        }
    }
    false
}

fn is_defensive_remote_args(args: &[String]) -> bool {
    let first = args.first().map(String::as_str);
    let second = args.get(1).map(String::as_str);
    match (first, second) {
        (Some("container"), Some("start" | "restart")) => true,
        (Some("volume"), Some("remove" | "rm")) => true,
        (Some("volume"), Some("prune")) => is_volume_prune_all(args),
        _ => false,
    }
}

fn find_removed_remote_volume(args: &[String]) -> Option<String> {
    let first = args.first().map(String::as_str);
    let second = args.get(1).map(String::as_str);
    if !matches!((first, second), (Some("volume"), Some("remove" | "rm"))) {
        return None;
    }
    args[2..]
        .iter()
        .find(|arg| !arg.starts_with('-') && is_remote_volume(arg))
        .cloned()
}

fn unsafe_unavailable_error(volume: &str) -> DriverError {
    DriverError::UnsafeRemoteVolumeOp {
        volume: volume.to_owned(),
        reason: "wslc-remote is unavailable or disabled; native wslc.exe deletion on a mounted wslcr_* NFS volume can delete host directory files".to_owned(),
    }
}

fn unsafe_named_session_error(volume: &str) -> DriverError {
    DriverError::UnsafeRemoteVolumeOp {
        volume: volume.to_owned(),
        reason: "global --session bypasses wslc-remote; native wslc.exe deletion on a mounted wslcr_* NFS volume can delete host directory files".to_owned(),
    }
}

fn unsafe_prune_all_error(named_session: bool) -> DriverError {
    let prefix = if named_session {
        "global --session bypasses wslc-remote"
    } else {
        "wslc-remote is unavailable or disabled"
    };
    DriverError::UnsafeRemoteVolumeOp {
        volume: "wslcr_*".to_owned(),
        reason: format!(
            "{prefix}; refusing unverified `volume prune --all` via run_lifecycle_aware because wslcr_* NFS volumes may exist — use prune_volumes_safe with has_remote_volumes and force_unsafe_raw"
        ),
    }
}

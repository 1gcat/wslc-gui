use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::{Mutex, MutexGuard};

use crate::capabilities::EngineCapabilities;
use crate::driver::{
    BuildImageOptions, ConnectNetworkOptions, CopyFilesOptions, CreateNetworkOptions,
    CreateVolumeOptions, DiffEntry, EventsOptions, ExecCommandOptions, ListContainersOptions,
    ListImagesOptions, LogsOptions, PruneOptions, PullImageOptions, PushImageOptions,
    RegistryCredentials, RunContainerOptions, WslcDriver,
};
use crate::error::DriverError;
use crate::exec::{ChildLineStream, CommandOutputStream, OutputChunk};
use crate::model::{
    ContainerStats, ContainerSummary, EngineInfo, ExecResult, ImageSummary, NetworkSummary,
    ResourceKey, SessionInfo, SessionTarget, VolumeSummary,
};

/// Cloneable fault specification injected into [`MockDriver`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockFault {
    NotFound,
    Timeout,
    NonZeroExit {
        cmd: String,
        code: Option<i32>,
        stderr: String,
    },
    ConfirmationPromptBlocked,
    ParseError,
    UnsupportedCapability(&'static str),
    UnsafeRemoteVolumeOp {
        volume: String,
        reason: String,
    },
    RemoteProbeFailed(String),
    Io {
        kind: std::io::ErrorKind,
        message: String,
    },
}

impl MockFault {
    fn into_error(self) -> DriverError {
        match self {
            Self::NotFound => DriverError::NotFound,
            Self::Timeout => DriverError::Timeout,
            Self::NonZeroExit { cmd, code, stderr } => {
                DriverError::NonZeroExit { cmd, code, stderr }
            }
            Self::ConfirmationPromptBlocked => DriverError::ConfirmationPromptBlocked,
            Self::ParseError => DriverError::ParseError,
            Self::UnsupportedCapability(cap) => DriverError::UnsupportedCapability(cap),
            Self::UnsafeRemoteVolumeOp { volume, reason } => {
                DriverError::UnsafeRemoteVolumeOp { volume, reason }
            }
            Self::RemoteProbeFailed(msg) => DriverError::RemoteProbeFailed(msg),
            Self::Io { kind, message } => DriverError::Io(std::io::Error::new(kind, message)),
        }
    }
}

/// Structured trace entry captured by [`MockDriver`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedCall {
    pub op: String,
    pub session: SessionTarget,
    pub args: Vec<String>,
}

/// Programmable snapshots, streams, fault map, and call recorder for [`MockDriver`].
#[derive(Debug)]
pub struct MockState {
    pub version: String,
    pub capabilities: EngineCapabilities,
    pub info: BTreeMap<SessionTarget, EngineInfo>,
    pub sessions: Vec<SessionInfo>,
    pub containers: BTreeMap<SessionTarget, Vec<ContainerSummary>>,
    pub container_stats: BTreeMap<SessionTarget, Vec<ContainerStats>>,
    pub container_inspects: BTreeMap<ResourceKey, String>,
    pub container_diffs: BTreeMap<ResourceKey, Vec<DiffEntry>>,
    pub images: BTreeMap<SessionTarget, Vec<ImageSummary>>,
    pub image_inspects: BTreeMap<ResourceKey, String>,
    pub volumes: BTreeMap<SessionTarget, Vec<VolumeSummary>>,
    pub volume_inspects: BTreeMap<ResourceKey, String>,
    pub networks: BTreeMap<SessionTarget, Vec<NetworkSummary>>,
    pub network_inspects: BTreeMap<ResourceKey, String>,
    pub event_lines: VecDeque<Vec<String>>,
    pub log_lines: VecDeque<Vec<String>>,
    pub pull_stream_chunks: VecDeque<Vec<OutputChunk>>,
    pub recorded: Vec<RecordedCall>,
    pub faults: HashMap<String, MockFault>,
    pub default_exec_result: ExecResult,
}

impl Default for MockState {
    fn default() -> Self {
        Self {
            version: "wslc 3.0.5.0".to_owned(),
            capabilities: EngineCapabilities::default(),
            info: BTreeMap::new(),
            sessions: Vec::new(),
            containers: BTreeMap::new(),
            container_stats: BTreeMap::new(),
            container_inspects: BTreeMap::new(),
            container_diffs: BTreeMap::new(),
            images: BTreeMap::new(),
            image_inspects: BTreeMap::new(),
            volumes: BTreeMap::new(),
            volume_inspects: BTreeMap::new(),
            networks: BTreeMap::new(),
            network_inspects: BTreeMap::new(),
            event_lines: VecDeque::new(),
            log_lines: VecDeque::new(),
            pull_stream_chunks: VecDeque::new(),
            recorded: Vec::new(),
            faults: HashMap::new(),
            default_exec_result: ExecResult {
                exit_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            },
        }
    }
}

impl MockState {
    fn record_and_check(
        &mut self,
        op: &str,
        session: &SessionTarget,
        args: Vec<String>,
    ) -> Result<(), DriverError> {
        self.recorded.push(RecordedCall {
            op: op.to_owned(),
            session: session.clone(),
            args,
        });
        if let Some(fault) = self.faults.get(op).cloned() {
            return Err(fault.into_error());
        }
        Ok(())
    }
}

/// Thread-safe mock implementation of [`WslcDriver`] for `wslc-core` and UI tests.
#[derive(Clone, Default)]
pub struct MockDriver {
    state: Arc<Mutex<MockState>>,
}

impl MockDriver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> MutexGuard<'_, MockState> {
        self.state.lock()
    }

    #[must_use]
    pub fn recorded_calls(&self) -> Vec<RecordedCall> {
        self.state.lock().recorded.clone()
    }

    pub fn clear_recorded(&self) {
        self.state.lock().recorded.clear();
    }

    pub fn inject_fault(&self, op: impl Into<String>, fault: MockFault) {
        self.state.lock().faults.insert(op.into(), fault);
    }

    pub fn clear_fault(&self, op: &str) {
        self.state.lock().faults.remove(op);
    }
}

#[async_trait]
impl WslcDriver for MockDriver {
    async fn version(&self) -> Result<String, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("version", &SessionTarget::Default, Vec::new())?;
        Ok(state.version.clone())
    }

    async fn capabilities(&self) -> Result<EngineCapabilities, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("capabilities", &SessionTarget::Default, Vec::new())?;
        Ok(state.capabilities.clone())
    }

    async fn info(&self, session: &SessionTarget) -> Result<EngineInfo, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("info", session, Vec::new())?;
        Ok(state.info.get(session).cloned().unwrap_or_default())
    }

    async fn session_list(&self) -> Result<Vec<SessionInfo>, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("session_list", &SessionTarget::Default, Vec::new())?;
        Ok(state.sessions.clone())
    }

    async fn session_start(&self, session: &SessionTarget) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("session_start", session, Vec::new())?;
        if let Some(existing) = state.sessions.iter_mut().find(|info| match session {
            SessionTarget::Default => {
                info.is_default
                    || info.name.trim().is_empty()
                    || info.name.eq_ignore_ascii_case("default")
            }
            SessionTarget::Named(name) => info.name.trim().eq_ignore_ascii_case(name.trim()),
        }) {
            existing.state = "running".to_owned();
        } else {
            state.sessions.push(SessionInfo {
                name: session.display_name().to_owned(),
                state: "running".to_owned(),
                is_default: session.is_default(),
                ..SessionInfo::default()
            });
        }
        Ok(())
    }

    async fn session_terminate(&self, session: &SessionTarget) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("session_terminate", session, Vec::new())
    }

    fn session_shell_interactive(&self, session: &SessionTarget) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("session_shell_interactive", session, Vec::new())
    }

    async fn events_stream(
        &self,
        session: &SessionTarget,
        opts: &EventsOptions,
    ) -> Result<ChildLineStream, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "events_stream",
            session,
            opts.since.iter().cloned().collect(),
        )?;
        let lines = state.event_lines.pop_front().unwrap_or_default();
        Ok(ChildLineStream::from_lines(lines))
    }

    async fn settings_reset(&self) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("settings_reset", &SessionTarget::Default, Vec::new())
    }

    async fn wsl_shutdown_all(&self) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("wsl_shutdown_all", &SessionTarget::Default, Vec::new())
    }

    async fn container_list(
        &self,
        session: &SessionTarget,
        opts: &ListContainersOptions,
    ) -> Result<Vec<ContainerSummary>, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "container_list",
            session,
            vec![format!("all={}", opts.all), format!("size={}", opts.size)],
        )?;
        Ok(state.containers.get(session).cloned().unwrap_or_default())
    }

    async fn container_run(
        &self,
        session: &SessionTarget,
        opts: &RunContainerOptions,
    ) -> Result<String, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("container_run", session, vec![opts.image.clone()])?;
        Ok(opts
            .name
            .clone()
            .unwrap_or_else(|| "mock-container-id".to_owned()))
    }

    async fn container_create(
        &self,
        session: &SessionTarget,
        opts: &RunContainerOptions,
    ) -> Result<String, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("container_create", session, vec![opts.image.clone()])?;
        Ok(opts
            .name
            .clone()
            .unwrap_or_else(|| "mock-container-id".to_owned()))
    }

    async fn container_start(&self, session: &SessionTarget, id: &str) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("container_start", session, vec![id.to_owned()])
    }

    async fn container_stop(
        &self,
        session: &SessionTarget,
        id: &str,
        timeout_secs: Option<i64>,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        let mut args = vec![id.to_owned()];
        if let Some(secs) = timeout_secs {
            args.push(secs.to_string());
        }
        state.record_and_check("container_stop", session, args)
    }

    async fn container_restart(
        &self,
        session: &SessionTarget,
        id: &str,
        timeout_secs: Option<i64>,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        let mut args = vec![id.to_owned()];
        if let Some(secs) = timeout_secs {
            args.push(secs.to_string());
        }
        state.record_and_check("container_restart", session, args)
    }

    async fn container_kill(
        &self,
        session: &SessionTarget,
        id: &str,
        signal: Option<&str>,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        let mut args = vec![id.to_owned()];
        if let Some(sig) = signal {
            args.push(sig.to_owned());
        }
        state.record_and_check("container_kill", session, args)
    }

    async fn container_remove(
        &self,
        session: &SessionTarget,
        id: &str,
        force: bool,
        volumes: bool,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "container_remove",
            session,
            vec![
                id.to_owned(),
                format!("force={force}"),
                format!("volumes={volumes}"),
            ],
        )
    }

    async fn container_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "container_prune",
            session,
            vec![format!("force={}", opts.force)],
        )?;
        Ok(state.default_exec_result.clone())
    }

    async fn container_inspect(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<String, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("container_inspect", session, vec![id.to_owned()])?;
        let key = ResourceKey::new(session.clone(), id);
        state
            .container_inspects
            .get(&key)
            .cloned()
            .ok_or(DriverError::NotFound)
    }

    async fn container_stats(
        &self,
        session: &SessionTarget,
        all: bool,
    ) -> Result<Vec<ContainerStats>, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("container_stats", session, vec![format!("all={all}")])?;
        Ok(state
            .container_stats
            .get(session)
            .cloned()
            .unwrap_or_default())
    }

    async fn container_logs_stream(
        &self,
        session: &SessionTarget,
        opts: &LogsOptions,
    ) -> Result<ChildLineStream, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "container_logs_stream",
            session,
            vec![opts.container.clone()],
        )?;
        let lines = state.log_lines.pop_front().unwrap_or_default();
        Ok(ChildLineStream::from_lines(lines))
    }

    async fn container_cp(
        &self,
        session: &SessionTarget,
        opts: &CopyFilesOptions,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "container_cp",
            session,
            vec![opts.source.clone(), opts.destination.clone()],
        )
    }

    async fn container_export(
        &self,
        session: &SessionTarget,
        id: &str,
        output_path: &Path,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "container_export",
            session,
            vec![id.to_owned(), output_path.display().to_string()],
        )
    }

    async fn container_exec(
        &self,
        session: &SessionTarget,
        opts: &ExecCommandOptions,
    ) -> Result<ExecResult, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("container_exec", session, vec![opts.container.clone()])?;
        Ok(state.default_exec_result.clone())
    }

    fn container_exec_interactive(
        &self,
        session: &SessionTarget,
        id: &str,
        shell_cmd: &[String],
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        let mut args = vec![id.to_owned()];
        args.extend(shell_cmd.iter().cloned());
        state.record_and_check("container_exec_interactive", session, args)
    }

    fn container_attach_interactive(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("container_attach_interactive", session, vec![id.to_owned()])
    }

    async fn container_diff(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<Vec<DiffEntry>, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("container_diff", session, vec![id.to_owned()])?;
        if !state.capabilities.supports_container_diff() {
            return Err(DriverError::UnsupportedCapability("container diff"));
        }
        let key = ResourceKey::new(session.clone(), id);
        Ok(state.container_diffs.get(&key).cloned().unwrap_or_default())
    }

    async fn image_list(
        &self,
        session: &SessionTarget,
        opts: &ListImagesOptions,
    ) -> Result<Vec<ImageSummary>, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "image_list",
            session,
            vec![
                format!("all={}", opts.all),
                format!("digests={}", opts.digests),
            ],
        )?;
        Ok(state.images.get(session).cloned().unwrap_or_default())
    }

    async fn image_pull(
        &self,
        session: &SessionTarget,
        opts: &PullImageOptions,
    ) -> Result<ExecResult, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("image_pull", session, vec![opts.image.clone()])?;
        Ok(state.default_exec_result.clone())
    }

    async fn image_pull_stream(
        &self,
        session: &SessionTarget,
        opts: &PullImageOptions,
    ) -> Result<CommandOutputStream, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("image_pull", session, vec![opts.image.clone()])?;
        let chunks = state.pull_stream_chunks.pop_front().unwrap_or_default();
        let outcome = Ok(state.default_exec_result.clone());
        Ok(CommandOutputStream::from_chunks(chunks, outcome))
    }

    async fn image_build(
        &self,
        session: &SessionTarget,
        opts: &BuildImageOptions,
    ) -> Result<ExecResult, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("image_build", session, vec![opts.context_dir.clone()])?;
        Ok(state.default_exec_result.clone())
    }

    async fn image_tag(
        &self,
        session: &SessionTarget,
        source: &str,
        target: &str,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "image_tag",
            session,
            vec![source.to_owned(), target.to_owned()],
        )
    }

    async fn image_push(
        &self,
        session: &SessionTarget,
        opts: &PushImageOptions,
    ) -> Result<ExecResult, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("image_push", session, vec![opts.image.clone()])?;
        Ok(state.default_exec_result.clone())
    }

    async fn image_save(
        &self,
        session: &SessionTarget,
        images: &[String],
        output_path: &Path,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        let mut args = images.to_vec();
        args.push(output_path.display().to_string());
        state.record_and_check("image_save", session, args)
    }

    async fn image_load(
        &self,
        session: &SessionTarget,
        input_path: &Path,
    ) -> Result<ExecResult, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "image_load",
            session,
            vec![input_path.display().to_string()],
        )?;
        Ok(state.default_exec_result.clone())
    }

    async fn image_import(
        &self,
        session: &SessionTarget,
        tarball_path: &Path,
        image_ref: Option<&str>,
    ) -> Result<ExecResult, DriverError> {
        let mut state = self.state.lock();
        let mut args = vec![tarball_path.display().to_string()];
        if let Some(target) = image_ref {
            args.push(target.to_owned());
        }
        state.record_and_check("image_import", session, args)?;
        Ok(state.default_exec_result.clone())
    }

    async fn image_inspect(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<String, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("image_inspect", session, vec![id.to_owned()])?;
        let key = ResourceKey::new(session.clone(), id);
        state
            .image_inspects
            .get(&key)
            .cloned()
            .ok_or(DriverError::NotFound)
    }

    async fn image_remove(
        &self,
        session: &SessionTarget,
        id: &str,
        force: bool,
        no_prune: bool,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "image_remove",
            session,
            vec![
                id.to_owned(),
                format!("force={force}"),
                format!("no_prune={no_prune}"),
            ],
        )
    }

    async fn image_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "image_prune",
            session,
            vec![format!("all={}", opts.all), format!("force={}", opts.force)],
        )?;
        Ok(state.default_exec_result.clone())
    }

    async fn volume_list(
        &self,
        session: &SessionTarget,
    ) -> Result<Vec<VolumeSummary>, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("volume_list", session, Vec::new())?;
        Ok(state.volumes.get(session).cloned().unwrap_or_default())
    }

    async fn volume_create(
        &self,
        session: &SessionTarget,
        opts: &CreateVolumeOptions,
    ) -> Result<String, DriverError> {
        let mut state = self.state.lock();
        let name = opts
            .name
            .clone()
            .unwrap_or_else(|| "mock-volume".to_owned());
        state.record_and_check("volume_create", session, vec![name.clone()])?;
        Ok(name)
    }

    async fn volume_inspect(
        &self,
        session: &SessionTarget,
        name: &str,
    ) -> Result<String, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("volume_inspect", session, vec![name.to_owned()])?;
        let key = ResourceKey::new(session.clone(), name);
        state
            .volume_inspects
            .get(&key)
            .cloned()
            .ok_or(DriverError::NotFound)
    }

    async fn volume_remove(
        &self,
        session: &SessionTarget,
        name: &str,
        force: bool,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "volume_remove",
            session,
            vec![name.to_owned(), format!("force={force}")],
        )
    }

    async fn volume_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "volume_prune",
            session,
            vec![format!("all={}", opts.all), format!("force={}", opts.force)],
        )?;
        Ok(state.default_exec_result.clone())
    }

    async fn network_list(
        &self,
        session: &SessionTarget,
    ) -> Result<Vec<NetworkSummary>, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("network_list", session, Vec::new())?;
        Ok(state.networks.get(session).cloned().unwrap_or_default())
    }

    async fn network_create(
        &self,
        session: &SessionTarget,
        opts: &CreateNetworkOptions,
    ) -> Result<String, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("network_create", session, vec![opts.name.clone()])?;
        Ok(opts.name.clone())
    }

    async fn network_connect(
        &self,
        session: &SessionTarget,
        opts: &ConnectNetworkOptions,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "network_connect",
            session,
            vec![opts.network.clone(), opts.container.clone()],
        )
    }

    async fn network_disconnect(
        &self,
        session: &SessionTarget,
        network: &str,
        container: &str,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "network_disconnect",
            session,
            vec![network.to_owned(), container.to_owned()],
        )
    }

    async fn network_inspect(
        &self,
        session: &SessionTarget,
        name: &str,
    ) -> Result<String, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("network_inspect", session, vec![name.to_owned()])?;
        let key = ResourceKey::new(session.clone(), name);
        state
            .network_inspects
            .get(&key)
            .cloned()
            .ok_or(DriverError::NotFound)
    }

    async fn network_remove(&self, session: &SessionTarget, name: &str) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.record_and_check("network_remove", session, vec![name.to_owned()])
    }

    async fn network_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError> {
        let mut state = self.state.lock();
        state.record_and_check(
            "network_prune",
            session,
            vec![format!("force={}", opts.force)],
        )?;
        Ok(state.default_exec_result.clone())
    }

    async fn login_stdin(
        &self,
        session: &SessionTarget,
        creds: RegistryCredentials,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        // Deliberately omit creds.password from recorded args.
        let mut args = vec![creds.username];
        if let Some(server) = creds.server {
            args.push(server);
        }
        state.record_and_check("login_stdin", session, args)
    }

    async fn logout(
        &self,
        session: &SessionTarget,
        server: Option<&str>,
    ) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        let args = server.map(|s| vec![s.to_owned()]).unwrap_or_default();
        state.record_and_check("logout", session, args)
    }
}

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::capabilities::EngineCapabilities;
use crate::error::DriverError;
use crate::exec::{ChildLineStream, CommandOutputStream, OutputChunk, SecretStdin, StreamChannel};
use crate::model::{
    ContainerStats, ContainerSummary, EngineInfo, ExecResult, ImageSummary, NetworkSummary,
    SessionInfo, SessionTarget, VolumeSummary,
};

/// Options for `wslc container list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListContainersOptions {
    pub all: bool,
    pub size: bool,
    pub filters: Vec<String>,
}

/// Options for `wslc image list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListImagesOptions {
    pub all: bool,
    pub digests: bool,
    pub filters: Vec<String>,
}

/// Options for `wslc image pull`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullImageOptions {
    pub image: String,
    pub all_tags: bool,
    pub quiet: bool,
}

/// Options for `wslc image push`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushImageOptions {
    pub image: String,
    pub all_tags: bool,
    pub quiet: bool,
}

/// Typed options for `wslc container run` and `wslc container create`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunContainerOptions {
    pub image: String,
    pub name: Option<String>,
    pub detach: bool,
    pub remove_on_exit: bool,
    pub interactive: bool,
    pub tty: bool,
    pub hostname: Option<String>,
    pub domainname: Option<String>,
    pub user: Option<String>,
    pub workdir: Option<String>,
    pub entrypoint: Option<String>,
    pub command: Vec<String>,
    pub env: Vec<(String, String)>,
    pub env_files: Vec<String>,
    pub labels: BTreeMap<String, String>,
    pub ports: Vec<String>,
    pub publish_all: bool,
    pub volumes: Vec<String>,
    pub mounts: Vec<String>,
    pub tmpfs: Vec<String>,
    pub networks: Vec<String>,
    pub network_aliases: Vec<String>,
    pub ip: Option<String>,
    pub dns: Vec<String>,
    pub dns_search: Vec<String>,
    pub dns_options: Vec<String>,
    pub restart: Option<String>,
    pub cpus: Option<String>,
    pub memory: Option<String>,
    pub shm_size: Option<String>,
    pub gpus: Option<String>,
    pub cap_add: Vec<String>,
    pub cap_drop: Vec<String>,
    pub ulimits: Vec<String>,
    pub stop_signal: Option<String>,
    pub stop_timeout: Option<i64>,
    pub pull: Option<String>,
    pub health_cmd: Option<String>,
    pub health_interval: Option<String>,
    pub health_timeout: Option<String>,
    pub health_retries: Option<u32>,
    pub health_start_period: Option<String>,
    pub health_start_interval: Option<String>,
    pub no_healthcheck: bool,
    /// Additional raw flags preserved for forward compatibility with newer `wslc` releases.
    pub extra_args: Vec<String>,
}

/// Typed options for `wslc image build`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildImageOptions {
    pub context_dir: String,
    pub dockerfile: Option<String>,
    pub tags: Vec<String>,
    pub build_args: Vec<(String, String)>,
    pub labels: BTreeMap<String, String>,
    pub target: Option<String>,
    pub no_cache: bool,
    pub pull: bool,
    pub progress: Option<String>,
}

/// Typed options for `wslc volume create`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateVolumeOptions {
    pub name: Option<String>,
    pub driver: Option<String>,
    pub driver_opts: BTreeMap<String, String>,
    pub labels: BTreeMap<String, String>,
}

/// Typed options for `wslc network create`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateNetworkOptions {
    pub name: String,
    pub driver: Option<String>,
    pub subnet: Option<String>,
    pub gateway: Option<String>,
    pub ip_range: Option<String>,
    pub internal: bool,
    pub ipv6: bool,
    pub driver_opts: BTreeMap<String, String>,
    pub labels: BTreeMap<String, String>,
}

/// Typed options for `wslc network connect`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectNetworkOptions {
    pub network: String,
    pub container: String,
    pub aliases: Vec<String>,
    pub ipv4_address: Option<String>,
    pub driver_opts: BTreeMap<String, String>,
}

/// Typed options for `wslc container logs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogsOptions {
    pub container: String,
    pub follow: bool,
    pub tail: Option<String>,
    pub timestamps: bool,
    pub details: bool,
    pub since: Option<String>,
    pub until: Option<String>,
}

/// Typed options for `wslc container cp`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyFilesOptions {
    pub source: String,
    pub destination: String,
    pub archive: bool,
    pub follow_link: bool,
    pub quiet: bool,
}

/// Typed options for `wslc events`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsOptions {
    pub since: Option<String>,
    pub until: Option<String>,
    pub filters: Vec<String>,
}

/// Typed options for non-interactive `wslc container exec`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecCommandOptions {
    pub container: String,
    pub command: Vec<String>,
    pub user: Option<String>,
    pub workdir: Option<String>,
    pub env: Vec<(String, String)>,
    pub interactive: bool,
    pub tty: bool,
}

/// Options for container, image, volume, and network prune operations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneOptions {
    pub all: bool,
    pub filters: Vec<String>,
    pub force: bool,
}

/// Change type emitted by `wslc container diff`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffKind {
    Added,
    Modified,
    Deleted,
    #[default]
    Unknown,
}

/// Single filesystem diff entry from `wslc container diff`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DiffEntry {
    pub kind: DiffKind,
    pub path: String,
}

/// Registry credentials delivered exclusively via `--password-stdin`.
pub struct RegistryCredentials {
    pub server: Option<String>,
    pub username: String,
    pub password: SecretStdin,
}

impl fmt::Debug for RegistryCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryCredentials")
            .field("server", &self.server)
            .field("username", &self.username)
            .field("password", &self.password)
            .finish()
    }
}

/// Version-agnostic async abstraction over `wslc.exe` and mock test doubles.
#[async_trait]
pub trait WslcDriver: Send + Sync {
    // System & sessions
    async fn version(&self) -> Result<String, DriverError>;
    async fn capabilities(&self) -> Result<EngineCapabilities, DriverError>;
    async fn info(&self, session: &SessionTarget) -> Result<EngineInfo, DriverError>;
    async fn session_list(&self) -> Result<Vec<SessionInfo>, DriverError>;
    async fn session_start(&self, session: &SessionTarget) -> Result<(), DriverError>;
    async fn session_terminate(&self, session: &SessionTarget) -> Result<(), DriverError>;
    fn session_shell_interactive(&self, session: &SessionTarget) -> Result<(), DriverError>;
    async fn events_stream(
        &self,
        session: &SessionTarget,
        opts: &EventsOptions,
    ) -> Result<ChildLineStream, DriverError>;
    async fn settings_reset(&self) -> Result<(), DriverError>;
    async fn wsl_shutdown_all(&self) -> Result<(), DriverError>;

    // Containers
    async fn container_list(
        &self,
        session: &SessionTarget,
        opts: &ListContainersOptions,
    ) -> Result<Vec<ContainerSummary>, DriverError>;
    async fn container_run(
        &self,
        session: &SessionTarget,
        opts: &RunContainerOptions,
    ) -> Result<String, DriverError>;
    async fn container_create(
        &self,
        session: &SessionTarget,
        opts: &RunContainerOptions,
    ) -> Result<String, DriverError>;
    async fn container_start(&self, session: &SessionTarget, id: &str) -> Result<(), DriverError>;
    async fn container_stop(
        &self,
        session: &SessionTarget,
        id: &str,
        timeout_secs: Option<i64>,
    ) -> Result<(), DriverError>;
    async fn container_restart(
        &self,
        session: &SessionTarget,
        id: &str,
        timeout_secs: Option<i64>,
    ) -> Result<(), DriverError>;
    async fn container_kill(
        &self,
        session: &SessionTarget,
        id: &str,
        signal: Option<&str>,
    ) -> Result<(), DriverError>;
    async fn container_remove(
        &self,
        session: &SessionTarget,
        id: &str,
        force: bool,
        volumes: bool,
    ) -> Result<(), DriverError>;
    async fn container_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError>;
    async fn container_inspect(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<String, DriverError>;
    async fn container_stats(
        &self,
        session: &SessionTarget,
        all: bool,
    ) -> Result<Vec<ContainerStats>, DriverError>;
    async fn container_logs_stream(
        &self,
        session: &SessionTarget,
        opts: &LogsOptions,
    ) -> Result<ChildLineStream, DriverError>;
    async fn container_cp(
        &self,
        session: &SessionTarget,
        opts: &CopyFilesOptions,
    ) -> Result<(), DriverError>;
    async fn container_export(
        &self,
        session: &SessionTarget,
        id: &str,
        output_path: &Path,
    ) -> Result<(), DriverError>;
    async fn container_exec(
        &self,
        session: &SessionTarget,
        opts: &ExecCommandOptions,
    ) -> Result<ExecResult, DriverError>;
    fn container_exec_interactive(
        &self,
        session: &SessionTarget,
        id: &str,
        shell_cmd: &[String],
    ) -> Result<(), DriverError>;
    fn container_attach_interactive(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<(), DriverError>;
    async fn container_diff(
        &self,
        session: &SessionTarget,
        id: &str,
    ) -> Result<Vec<DiffEntry>, DriverError>;

    // Images
    async fn image_list(
        &self,
        session: &SessionTarget,
        opts: &ListImagesOptions,
    ) -> Result<Vec<ImageSummary>, DriverError>;
    async fn image_pull(
        &self,
        session: &SessionTarget,
        opts: &PullImageOptions,
    ) -> Result<ExecResult, DriverError>;
    async fn image_pull_stream(
        &self,
        session: &SessionTarget,
        opts: &PullImageOptions,
    ) -> Result<CommandOutputStream, DriverError> {
        let res = self.image_pull(session, opts).await?;
        let mut chunks = Vec::new();
        for line in res.stdout.lines() {
            chunks.push(OutputChunk {
                channel: StreamChannel::Stdout,
                text: line.to_owned(),
                carriage_return: false,
            });
        }
        for line in res.stderr.lines() {
            chunks.push(OutputChunk {
                channel: StreamChannel::Stderr,
                text: line.to_owned(),
                carriage_return: false,
            });
        }
        Ok(CommandOutputStream::from_chunks(chunks, Ok(res)))
    }
    async fn image_build(
        &self,
        session: &SessionTarget,
        opts: &BuildImageOptions,
    ) -> Result<ExecResult, DriverError>;
    async fn image_tag(
        &self,
        session: &SessionTarget,
        source: &str,
        target: &str,
    ) -> Result<(), DriverError>;
    async fn image_push(
        &self,
        session: &SessionTarget,
        opts: &PushImageOptions,
    ) -> Result<ExecResult, DriverError>;
    async fn image_save(
        &self,
        session: &SessionTarget,
        images: &[String],
        output_path: &Path,
    ) -> Result<(), DriverError>;
    async fn image_load(
        &self,
        session: &SessionTarget,
        input_path: &Path,
    ) -> Result<ExecResult, DriverError>;
    async fn image_import(
        &self,
        session: &SessionTarget,
        tarball_path: &Path,
        image_ref: Option<&str>,
    ) -> Result<ExecResult, DriverError>;
    async fn image_inspect(&self, session: &SessionTarget, id: &str)
    -> Result<String, DriverError>;
    async fn image_remove(
        &self,
        session: &SessionTarget,
        id: &str,
        force: bool,
        no_prune: bool,
    ) -> Result<(), DriverError>;
    async fn image_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError>;

    // Volumes
    async fn volume_list(&self, session: &SessionTarget)
    -> Result<Vec<VolumeSummary>, DriverError>;
    async fn volume_create(
        &self,
        session: &SessionTarget,
        opts: &CreateVolumeOptions,
    ) -> Result<String, DriverError>;
    async fn volume_inspect(
        &self,
        session: &SessionTarget,
        name: &str,
    ) -> Result<String, DriverError>;
    async fn volume_remove(
        &self,
        session: &SessionTarget,
        name: &str,
        force: bool,
    ) -> Result<(), DriverError>;
    async fn volume_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError>;

    // Networks
    async fn network_list(
        &self,
        session: &SessionTarget,
    ) -> Result<Vec<NetworkSummary>, DriverError>;
    async fn network_create(
        &self,
        session: &SessionTarget,
        opts: &CreateNetworkOptions,
    ) -> Result<String, DriverError>;
    async fn network_connect(
        &self,
        session: &SessionTarget,
        opts: &ConnectNetworkOptions,
    ) -> Result<(), DriverError>;
    async fn network_disconnect(
        &self,
        session: &SessionTarget,
        network: &str,
        container: &str,
    ) -> Result<(), DriverError>;
    async fn network_inspect(
        &self,
        session: &SessionTarget,
        name: &str,
    ) -> Result<String, DriverError>;
    async fn network_remove(&self, session: &SessionTarget, name: &str) -> Result<(), DriverError>;
    async fn network_prune(
        &self,
        session: &SessionTarget,
        opts: &PruneOptions,
    ) -> Result<ExecResult, DriverError>;

    // Registries
    async fn login_stdin(
        &self,
        session: &SessionTarget,
        creds: RegistryCredentials,
    ) -> Result<(), DriverError>;
    async fn logout(
        &self,
        session: &SessionTarget,
        server: Option<&str>,
    ) -> Result<(), DriverError>;
}

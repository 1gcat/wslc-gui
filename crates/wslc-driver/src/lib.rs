//! Version-agnostic CLI driver, capability probing, tolerant JSON decoding,
//! and `wslc-remote` safety bridge.

pub mod capabilities;
pub mod cli_driver;
pub mod codec;
#[cfg(windows)]
mod conpty;
pub mod driver;
pub mod error;
pub mod exec;
pub mod mock;
pub mod model;
pub mod remote;

pub use capabilities::{CapabilityProbe, EngineCapabilities, HelpRunner, PROBE_TARGETS};
pub use cli_driver::{
    CliWslcDriver, RemoteLifecycleHook, build_build_args, build_connect_network_args,
    build_cp_args, build_create_args, build_create_network_args, build_create_volume_args,
    build_events_args, build_exec_spec, build_list_containers_args, build_list_images_args,
    build_login_args, build_logs_args, build_pull_args, build_push_args, build_restart_args,
    build_run_args, build_session_start_args, build_stop_args, parse_diff_output,
    parse_session_list_output,
};
pub use codec::{parse_single_or_line, strip_banner, strip_banner_and_parse_list};
pub use driver::{
    BuildImageOptions, ConnectNetworkOptions, CopyFilesOptions, CreateNetworkOptions,
    CreateVolumeOptions, DiffEntry, DiffKind, EventsOptions, ExecCommandOptions,
    ListContainersOptions, ListImagesOptions, LogsOptions, PruneOptions, PullImageOptions,
    PushImageOptions, RegistryCredentials, RunContainerOptions, WslcDriver,
};
pub use error::DriverError;
pub use exec::{
    CREATE_NO_WINDOW, ChildLineStream, CommandOutputStream, CommandSpec, DEFAULT_MAX_OUTPUT_BYTES,
    DEFAULT_MUTATION_TIMEOUT, DEFAULT_READ_TIMEOUT, NoopProcessJobHook, OutputChunk,
    ProcessExecutor, ProcessJobHook, SecretStdin, StreamChannel,
    detect_declined_confirmation_prompt, format_command_for_log,
};
pub use mock::{MockDriver, MockFault, MockState, RecordedCall};
pub use model::{
    ContainerPort, ContainerState, ContainerStats, ContainerSummary, EngineEvent, EngineEventActor,
    EngineInfo, ExecResult, ImageSummary, NetworkSummary, PortProtocol, ResourceKey, SessionInfo,
    SessionTarget, VolumeSummary,
};
pub use remote::{
    ENV_REMOTE, ENV_REMOTE_DISTRO, REMOTE_PROBE_TIMEOUT, REMOTE_START_TIMEOUT,
    REMOTE_VOLUME_PREFIX, RemoteBridge, RemoteMode, RemoteRunner, RemoteStatus, is_remote_volume,
    mode_from_env, shell_quote,
};

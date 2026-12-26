use std::collections::BTreeMap;
use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Target WSLC session for CLI commands and composite resource identity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SessionTarget {
    #[default]
    Default,
    Named(String),
}

impl SessionTarget {
    /// Returns the `--session <name>` prefix arguments placed before the subcommand.
    #[must_use]
    pub fn cli_args(&self) -> Vec<String> {
        match self {
            Self::Default => Vec::new(),
            Self::Named(name) => vec!["--session".to_owned(), name.clone()],
        }
    }

    /// Returns a human-readable session label (`"default"` for the default session).
    #[must_use]
    pub fn display_name(&self) -> &str {
        match self {
            Self::Default => "default",
            Self::Named(name) => name.as_str(),
        }
    }

    /// Returns `true` when targeting the default session.
    #[must_use]
    pub const fn is_default(&self) -> bool {
        matches!(self, Self::Default)
    }
}

impl fmt::Display for SessionTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

/// Composite resource key preventing ID collisions across active WSLC sessions.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ResourceKey {
    pub session: SessionTarget,
    pub id: String,
}

impl ResourceKey {
    #[must_use]
    pub fn new(session: SessionTarget, id: impl Into<String>) -> Self {
        Self {
            session,
            id: id.into(),
        }
    }
}

/// Captured output and exit metadata from a subprocess invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecResult {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

impl ExecResult {
    /// Returns `true` if the child exited normally with code `0`.
    #[must_use]
    pub const fn success(&self) -> bool {
        matches!(self.exit_code, Some(0))
    }
}

/// Forward-compatible container lifecycle state decoded from numeric or string values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContainerState {
    Created,
    Starting,
    Running,
    Restarting,
    Paused,
    Stopping,
    Exited,
    Removing,
    Dead,
    #[default]
    Unknown,
}

impl ContainerState {
    /// Returns `true` if the container is actively running.
    #[must_use]
    pub const fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }
}

impl fmt::Display for ContainerState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Created => "created",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Restarting => "restarting",
            Self::Paused => "paused",
            Self::Stopping => "stopping",
            Self::Exited => "exited",
            Self::Removing => "removing",
            Self::Dead => "dead",
            Self::Unknown => "unknown",
        };
        f.write_str(label)
    }
}

/// Transport protocol for a published or exposed container port.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum PortProtocol {
    #[default]
    Tcp,
    Udp,
    Sctp,
    Other(String),
}

impl Serialize for PortProtocol {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Tcp => serializer.serialize_str("tcp"),
            Self::Udp => serializer.serialize_str("udp"),
            Self::Sctp => serializer.serialize_str("sctp"),
            Self::Other(other) => serializer.serialize_str(other),
        }
    }
}

impl<'de> Deserialize<'de> for PortProtocol {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        crate::codec::de_port_protocol(deserializer)
    }
}

impl fmt::Display for PortProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp => f.write_str("tcp"),
            Self::Udp => f.write_str("udp"),
            Self::Sctp => f.write_str("sctp"),
            Self::Other(other) => f.write_str(other),
        }
    }
}

/// Published or exposed port mapping entry on a container.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerPort {
    #[serde(
        alias = "HostIp",
        alias = "HostIP",
        alias = "host_ip",
        alias = "IP",
        default
    )]
    pub host_ip: Option<String>,
    #[serde(
        alias = "HostPort",
        alias = "host_port",
        alias = "PublicPort",
        default,
        deserialize_with = "crate::codec::de_opt_u16"
    )]
    pub host_port: Option<u16>,
    #[serde(
        alias = "ContainerPort",
        alias = "container_port",
        alias = "PrivatePort",
        default,
        deserialize_with = "crate::codec::de_opt_u16"
    )]
    pub container_port: Option<u16>,
    #[serde(
        alias = "Protocol",
        alias = "protocol",
        alias = "Type",
        default,
        deserialize_with = "crate::codec::de_port_protocol"
    )]
    pub protocol: PortProtocol,
}

/// Forward-compatible summary row from `wslc container list --format json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerSummary {
    #[serde(
        alias = "ID",
        alias = "Id",
        alias = "Container",
        alias = "ContainerID",
        alias = "container_id",
        default
    )]
    pub id: String,
    #[serde(
        alias = "Name",
        alias = "Names",
        alias = "name",
        alias = "names",
        default,
        deserialize_with = "crate::codec::de_string_or_first_trimmed"
    )]
    pub name: String,
    #[serde(alias = "Image", alias = "image", default)]
    pub image: String,
    #[serde(alias = "Command", alias = "command", default)]
    pub command: Option<String>,
    #[serde(
        alias = "State",
        alias = "state",
        default,
        deserialize_with = "crate::codec::de_container_state"
    )]
    pub state: ContainerState,
    #[serde(alias = "Status", alias = "status", default)]
    pub status: String,
    #[serde(
        alias = "Created",
        alias = "CreatedAt",
        alias = "created_at",
        alias = "created",
        default,
        deserialize_with = "crate::codec::de_opt_datetime",
        serialize_with = "crate::codec::ser_opt_datetime"
    )]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(
        alias = "Ports",
        alias = "ports",
        default,
        deserialize_with = "crate::codec::de_container_ports"
    )]
    pub ports: Vec<ContainerPort>,
    #[serde(
        alias = "Labels",
        alias = "labels",
        default,
        deserialize_with = "crate::codec::de_labels"
    )]
    pub labels: BTreeMap<String, String>,
    #[serde(
        alias = "SizeRw",
        alias = "Size",
        alias = "size_bytes",
        alias = "WritableSize",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    pub size_bytes: Option<u64>,
    #[serde(
        alias = "Networks",
        alias = "networks",
        default,
        deserialize_with = "crate::codec::de_string_list"
    )]
    pub networks: Vec<String>,
    #[serde(
        alias = "Mounts",
        alias = "mounts",
        default,
        deserialize_with = "crate::codec::de_string_list"
    )]
    pub mounts: Vec<String>,
}

/// Forward-compatible telemetry sample from `wslc stats --format json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContainerStats {
    #[serde(
        alias = "ID",
        alias = "Id",
        alias = "Container",
        alias = "ContainerID",
        default
    )]
    pub id: String,
    #[serde(
        alias = "Name",
        alias = "name",
        default,
        deserialize_with = "crate::codec::de_string_or_first_trimmed"
    )]
    pub name: String,
    #[serde(
        alias = "CPUPerc",
        alias = "CpuPercent",
        alias = "cpu_pct",
        alias = "CpuUsagePercent",
        default,
        deserialize_with = "crate::codec::de_f64_lenient"
    )]
    pub cpu_pct: f64,
    #[serde(
        alias = "MemUsageBytes",
        alias = "MemoryUsageBytes",
        alias = "mem_usage_bytes",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    pub mem_usage_bytes: Option<u64>,
    #[serde(
        alias = "MemLimitBytes",
        alias = "MemoryLimitBytes",
        alias = "mem_limit_bytes",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    pub mem_limit_bytes: Option<u64>,
    #[serde(alias = "MemUsage", alias = "mem_usage", default)]
    pub mem_usage_raw: Option<String>,
    #[serde(
        alias = "MemPerc",
        alias = "MemoryPercent",
        alias = "mem_pct",
        default,
        deserialize_with = "crate::codec::de_f64_lenient"
    )]
    pub mem_pct: f64,
    #[serde(
        alias = "NetRxBytes",
        alias = "net_rx_bytes",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    pub net_rx_bytes: Option<u64>,
    #[serde(
        alias = "NetTxBytes",
        alias = "net_tx_bytes",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    pub net_tx_bytes: Option<u64>,
    #[serde(alias = "NetIO", alias = "net_io", default)]
    pub net_io_raw: Option<String>,
    #[serde(
        alias = "BlockReadBytes",
        alias = "block_read_bytes",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    pub block_read_bytes: Option<u64>,
    #[serde(
        alias = "BlockWriteBytes",
        alias = "block_write_bytes",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    pub block_write_bytes: Option<u64>,
    #[serde(alias = "BlockIO", alias = "block_io", default)]
    pub block_io_raw: Option<String>,
    #[serde(
        alias = "PIDs",
        alias = "Pids",
        alias = "pids",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    pub pids: Option<u64>,
}

/// Forward-compatible summary row from `wslc image list --format json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageSummary {
    #[serde(alias = "ID", alias = "Id", alias = "ImageID", default)]
    pub id: String,
    #[serde(alias = "Repository", alias = "repository", default)]
    pub repository: String,
    #[serde(alias = "Tag", alias = "tag", default)]
    pub tag: String,
    #[serde(
        alias = "RepoTags",
        alias = "repo_tags",
        default,
        deserialize_with = "crate::codec::de_string_list"
    )]
    pub repo_tags: Vec<String>,
    #[serde(alias = "Digest", alias = "digest", default)]
    pub digest: Option<String>,
    #[serde(
        alias = "Created",
        alias = "CreatedAt",
        alias = "created_at",
        default,
        deserialize_with = "crate::codec::de_opt_datetime",
        serialize_with = "crate::codec::ser_opt_datetime"
    )]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(
        alias = "Size",
        alias = "VirtualSize",
        alias = "size_bytes",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    pub size_bytes: Option<u64>,
    #[serde(
        alias = "Labels",
        alias = "labels",
        default,
        deserialize_with = "crate::codec::de_labels"
    )]
    pub labels: BTreeMap<String, String>,
}

/// Forward-compatible summary row from `wslc volume list --format json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeSummary {
    #[serde(alias = "Name", alias = "name", alias = "ID", alias = "Id", default)]
    pub name: String,
    #[serde(alias = "Driver", alias = "driver", default)]
    pub driver: String,
    #[serde(
        alias = "Mountpoint",
        alias = "MountPoint",
        alias = "mountpoint",
        default
    )]
    pub mountpoint: Option<String>,
    #[serde(alias = "Scope", alias = "scope", default)]
    pub scope: Option<String>,
    #[serde(
        alias = "Created",
        alias = "CreatedAt",
        alias = "created_at",
        default,
        deserialize_with = "crate::codec::de_opt_datetime",
        serialize_with = "crate::codec::ser_opt_datetime"
    )]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(
        alias = "Labels",
        alias = "labels",
        default,
        deserialize_with = "crate::codec::de_labels"
    )]
    pub labels: BTreeMap<String, String>,
    #[serde(
        alias = "Size",
        alias = "size_bytes",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    pub size_bytes: Option<u64>,
}

/// Forward-compatible summary row from `wslc network list --format json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSummary {
    #[serde(alias = "ID", alias = "Id", alias = "NetworkID", default)]
    pub id: String,
    #[serde(alias = "Name", alias = "name", default)]
    pub name: String,
    #[serde(alias = "Driver", alias = "driver", default)]
    pub driver: String,
    #[serde(alias = "Scope", alias = "scope", default)]
    pub scope: Option<String>,
    #[serde(
        alias = "Internal",
        alias = "internal",
        default,
        deserialize_with = "crate::codec::de_bool_lenient"
    )]
    pub internal: bool,
    #[serde(
        alias = "IPv6",
        alias = "EnableIPv6",
        alias = "ipv6",
        default,
        deserialize_with = "crate::codec::de_bool_lenient"
    )]
    pub ipv6: bool,
    #[serde(alias = "Subnet", alias = "subnet", default)]
    pub subnet: Option<String>,
    #[serde(alias = "Gateway", alias = "gateway", default)]
    pub gateway: Option<String>,
    #[serde(
        alias = "Created",
        alias = "CreatedAt",
        alias = "created_at",
        default,
        deserialize_with = "crate::codec::de_opt_datetime",
        serialize_with = "crate::codec::ser_opt_datetime"
    )]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(
        alias = "Labels",
        alias = "labels",
        default,
        deserialize_with = "crate::codec::de_labels"
    )]
    pub labels: BTreeMap<String, String>,
}

/// Forward-compatible entry from `wslc system session list --format json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    #[serde(alias = "Name", alias = "name", alias = "Session", default)]
    pub name: String,
    #[serde(alias = "ID", alias = "Id", alias = "id", default)]
    pub id: Option<String>,
    #[serde(
        alias = "State",
        alias = "Status",
        alias = "state",
        alias = "status",
        default
    )]
    pub state: String,
    #[serde(
        alias = "Default",
        alias = "IsDefault",
        alias = "is_default",
        default,
        deserialize_with = "crate::codec::de_bool_lenient"
    )]
    pub is_default: bool,
    #[serde(
        alias = "Containers",
        alias = "ContainerCount",
        alias = "containers",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    pub container_count: Option<u64>,
}

/// Forward-compatible metadata from `wslc info --format json` / `wslc system info --format json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct EngineInfo {
    pub version: Option<String>,
    pub kernel_version: Option<String>,
    pub operating_system: Option<String>,
    pub architecture: Option<String>,
    pub cpu_count: Option<u64>,
    pub mem_total_bytes: Option<u64>,
    pub containers: Option<u64>,
    pub containers_running: Option<u64>,
    pub containers_stopped: Option<u64>,
    pub images: Option<u64>,
    pub storage_driver: Option<String>,
    pub root_dir: Option<String>,
}

#[derive(Deserialize)]
struct EngineInfoClientWire {
    #[serde(alias = "Version", alias = "version", default)]
    version: Option<String>,
    #[serde(alias = "KernelVersion", alias = "kernel_version", default)]
    kernel_version: Option<String>,
    #[serde(alias = "WindowsVersion", alias = "windows_version", default)]
    windows_version: Option<String>,
}

#[derive(Deserialize)]
struct EngineInfoServerWire {
    #[serde(
        alias = "SessionManagerVersion",
        alias = "Version",
        alias = "version",
        default
    )]
    session_manager_version: Option<String>,
}

#[derive(Deserialize)]
struct EngineInfoWire {
    #[serde(alias = "ServerVersion", alias = "Version", alias = "version", default)]
    version: Option<String>,
    #[serde(alias = "KernelVersion", alias = "kernel_version", default)]
    kernel_version: Option<String>,
    #[serde(alias = "OperatingSystem", alias = "OS", alias = "os", default)]
    operating_system: Option<String>,
    #[serde(alias = "Architecture", alias = "Arch", alias = "arch", default)]
    architecture: Option<String>,
    #[serde(
        alias = "NCPU",
        alias = "CPUs",
        alias = "Cpus",
        alias = "cpu_count",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    cpu_count: Option<u64>,
    #[serde(
        alias = "MemTotal",
        alias = "MemoryTotal",
        alias = "mem_total_bytes",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    mem_total_bytes: Option<u64>,
    #[serde(
        alias = "Containers",
        alias = "containers",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    containers: Option<u64>,
    #[serde(
        alias = "ContainersRunning",
        alias = "containers_running",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    containers_running: Option<u64>,
    #[serde(
        alias = "ContainersStopped",
        alias = "containers_stopped",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    containers_stopped: Option<u64>,
    #[serde(
        alias = "Images",
        alias = "images",
        default,
        deserialize_with = "crate::codec::de_opt_u64"
    )]
    images: Option<u64>,
    #[serde(alias = "StorageDriver", alias = "storage_driver", default)]
    storage_driver: Option<String>,
    #[serde(
        alias = "RootDir",
        alias = "DockerRootDir",
        alias = "root_dir",
        default
    )]
    root_dir: Option<String>,
    #[serde(alias = "Client", alias = "client", default)]
    client: Option<EngineInfoClientWire>,
    #[serde(alias = "Server", alias = "server", default)]
    server: Option<EngineInfoServerWire>,
}

impl<'de> Deserialize<'de> for EngineInfo {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = EngineInfoWire::deserialize(deserializer)?;
        let client_version = wire.client.as_ref().and_then(|c| c.version.clone());
        let client_kernel = wire.client.as_ref().and_then(|c| c.kernel_version.clone());
        let client_os = wire
            .client
            .as_ref()
            .and_then(|c| c.windows_version.as_deref())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| {
                if v.to_ascii_lowercase().starts_with("windows") {
                    v.to_owned()
                } else {
                    format!("Windows {v}")
                }
            });
        let server_version = wire
            .server
            .as_ref()
            .and_then(|s| s.session_manager_version.clone());

        Ok(Self {
            version: wire.version.or(client_version).or(server_version),
            kernel_version: wire.kernel_version.or(client_kernel),
            operating_system: wire.operating_system.or(client_os),
            architecture: wire.architecture,
            cpu_count: wire.cpu_count,
            mem_total_bytes: wire.mem_total_bytes,
            containers: wire.containers,
            containers_running: wire.containers_running,
            containers_stopped: wire.containers_stopped,
            images: wire.images,
            storage_driver: wire.storage_driver,
            root_dir: wire.root_dir,
        })
    }
}

/// Actor metadata attached to an [`EngineEvent`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineEventActor {
    #[serde(alias = "ID", alias = "Id", alias = "id", default)]
    pub id: String,
    #[serde(
        alias = "Attributes",
        alias = "attributes",
        default,
        deserialize_with = "crate::codec::de_labels"
    )]
    pub attributes: BTreeMap<String, String>,
}

/// Forward-compatible event record from `wslc events --format json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineEvent {
    #[serde(alias = "Type", alias = "type", default)]
    pub event_type: String,
    #[serde(alias = "Action", alias = "action", default)]
    pub action: String,
    #[serde(alias = "Actor", alias = "actor", default)]
    pub actor: EngineEventActor,
    #[serde(
        alias = "Time",
        alias = "time",
        default,
        deserialize_with = "crate::codec::de_opt_i64"
    )]
    pub time_unix: Option<i64>,
    #[serde(
        alias = "TimeNano",
        alias = "timeNano",
        alias = "time_nano",
        default,
        deserialize_with = "crate::codec::de_opt_i64"
    )]
    pub time_nano: Option<i64>,
    #[serde(
        alias = "Timestamp",
        alias = "timestamp",
        default,
        deserialize_with = "crate::codec::de_opt_datetime",
        serialize_with = "crate::codec::ser_opt_datetime"
    )]
    pub timestamp: Option<DateTime<Utc>>,
    #[serde(alias = "Status", alias = "status", default)]
    pub status: Option<String>,
    #[serde(alias = "ID", alias = "Id", alias = "id", default)]
    pub id: Option<String>,
    #[serde(alias = "Scope", alias = "scope", default)]
    pub scope: Option<String>,
}

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use serde::{Deserialize, Serialize};
use wslc_driver::{
    ContainerStats, ContainerSummary, EngineCapabilities, ImageSummary, NetworkSummary,
    PortProtocol, ResourceKey, SessionInfo, SessionTarget, VolumeSummary,
};

use crate::activity::ActivityEntry;
use crate::compose::ComposeProjectRecord;
use crate::monitor::sparkline::SparklineHistory;

/// Aggregated lifecycle health of the WSLC engine observed by `StatusMonitor`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineHealth {
    Running,
    #[default]
    Idle,
    Degraded,
    Unreachable,
}

/// Published port entry aggregated across all running containers in active sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointEntry {
    pub key: ResourceKey,
    pub container_name: String,
    pub image: String,
    pub host_ip: Option<String>,
    pub host_port: u16,
    pub container_port: Option<u16>,
    pub protocol: PortProtocol,
}

impl EndpointEntry {
    /// Returns a URL-safe host string (`localhost` for wildcard/unspecified binds,
    /// bracketed IPv6 literals when needed).
    #[must_use]
    pub fn url_host(&self) -> String {
        match self.host_ip.as_deref().map(str::trim) {
            None | Some("") | Some("0.0.0.0") | Some("::") | Some("[::]") => "localhost".to_owned(),
            Some(ip) if ip.contains(':') && !ip.starts_with('[') => format!("[{ip}]"),
            Some(ip) => ip.to_owned(),
        }
    }

    /// Returns a display string formatted as `<host>:<port>`.
    #[must_use]
    pub fn display_addr(&self) -> String {
        format!("{}:{}", self.url_host(), self.host_port)
    }
}

/// Non-fatal per-session fetch error recorded during an inventory refresh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialError {
    pub session: SessionTarget,
    pub operation: String,
    pub message: String,
}

impl fmt::Display for PartialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}: {}", self.session, self.operation, self.message)
    }
}

/// Immutable single-source-of-truth snapshot shared by Dashboard, resource views,
/// sidebar footer, tray icon, and Mini Panel.
#[derive(Debug, Clone, Default)]
pub struct AppSnapshot {
    pub engine_health: EngineHealth,
    pub capabilities: EngineCapabilities,
    pub sessions: Vec<SessionInfo>,
    pub containers: BTreeMap<ResourceKey, ContainerSummary>,
    pub images: BTreeMap<ResourceKey, ImageSummary>,
    pub volumes: BTreeMap<ResourceKey, VolumeSummary>,
    pub networks: BTreeMap<ResourceKey, NetworkSummary>,
    pub endpoints: Vec<EndpointEntry>,
    pub volume_users: BTreeMap<ResourceKey, Vec<ResourceKey>>,
    pub network_users: BTreeMap<ResourceKey, Vec<ResourceKey>>,
    pub container_stats: BTreeMap<ResourceKey, ContainerStats>,
    pub sparklines: HashMap<ResourceKey, SparklineHistory>,
    pub compose_projects: Vec<ComposeProjectRecord>,
    pub activity: Vec<ActivityEntry>,
    pub last_updated_ms: u64,
    pub partial_errors: Vec<PartialError>,
}

//! Domain services for `wslc-gui`: status monitoring, compose orchestration,
//! settings management, persistence, and self-update state machine.

pub mod activity;
pub mod compose;
pub mod config;
pub mod diagnostics;
pub mod disk_usage;
pub mod error;
pub mod favicon;
pub mod files;
pub mod host;
pub mod mirror;
pub mod monitor;
pub mod paths;
pub mod profiles;
pub mod registries;
pub mod settings_yaml;
pub mod updater;

pub use activity::{
    ActivityCategory, ActivityEntry, ActivityFilter, ActivityStore, MAX_ACTIVITY_ENTRIES,
};
pub use compose::{
    COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL, CompatibilityReview, ComposeBuildSpec,
    ComposeCommand, ComposeDependsOn, ComposeEngine, ComposeHealthcheck, ComposeMountType,
    ComposeNetworkSpec, ComposePortSpec, ComposeProjectRecord, ComposeProjectSpec,
    ComposeServiceNetwork, ComposeServiceSpec, ComposeVolumeMount, ComposeVolumeSpec,
    ComposeWarning, DependsOnCondition, ReconcilePlan, ReviewItem, ReviewSeverity, ServiceAction,
    ServiceActionKind, is_builtin_network, parse_compose_file, parse_compose_str, parse_dotenv,
    parse_duration_secs, plan_reconcile, review_project, service_fingerprint, topological_order,
};
pub use config::{
    AppConfig, ConfigLoadOutcome, ConfigStore, LanguageMode, NotificationSettings, ThemeMode,
};
pub use diagnostics::{DiagnosticsExporter, DiagnosticsInput, MAX_DIAGNOSTIC_LOG_BYTES};
pub use disk_usage::{
    ContainerSizeEntry, DiskUsageAnalyzer, DiskUsageReport, ImageUsageEntry, ImageUsageStatus,
    ReclaimCategory, ReclaimItemResult, ReclaimRequest, ReclaimSummary, SessionDiskReport,
    VolumeUsageEntry, VolumeUsageStatus,
};
pub use error::CoreError;
pub use favicon::{FAVICON_TIMEOUT, FAVICON_TTL, FaviconCache, MAX_FAVICON_BYTES};
pub use files::{
    ContainerFilesService, FileEntry, FilePreview, FileTransferGuard, FilesBrowseResult,
    MAX_PREVIEW_BYTES, UnavailableReason,
};
pub use host::{NoopPlatformHost, NoopUiNotifier, NotifyCategory, PlatformHost, UiNotifier};
pub use mirror::{RegistryMirror, ResolvedImageRef};
pub use monitor::{
    AppSnapshot, EndpointEntry, EngineHealth, MonitorConfig, PartialError, SPARKLINE_CAPACITY,
    SparklineHistory, SparklineSample, StatusMonitor,
};
pub use paths::AppPaths;
pub use profiles::{ProfileStore, SavedRunProfile, parse_docker_run};
pub use registries::{DOCKER_HUB_HOST, RegistryEntry, RegistryStore};
pub use settings_yaml::{SessionSettings, SessionSettingsStore, WslcSettingsFile};
pub use updater::{
    CheckTrigger, DEFAULT_MANIFEST_URL, DownloadError, DownloadProgress, InstallKind,
    InstallerAsset, MANIFEST_SCHEMA_VERSION, ManifestAsset, ManifestCheckOutcome, ReleaseInfo,
    UpdateFailureStage, UpdateManager, UpdateManifest, UpdateState, current_arch_label,
    default_update_dir, download_verified_installer, evaluate_manifest,
    expected_windows_installer_name, fetch_latest_manifest, normalize_sha256_hex,
    trim_release_notes,
};

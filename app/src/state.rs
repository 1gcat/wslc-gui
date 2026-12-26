use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use cpui::{IconName, Waker};
use parking_lot::Mutex;
use wslc_core::{
    AppConfig, AppPaths, CompatibilityReview, ComposeProjectRecord, ConfigStore, DiskUsageReport,
    FilePreview, FilesBrowseResult, LanguageMode, PlatformHost, ReclaimRequest, ReclaimSummary,
    RegistryEntry, SavedRunProfile, StatusMonitor, ThemeMode, UiNotifier, UpdateManager,
    WslcSettingsFile,
};
use wslc_driver::{
    BuildImageOptions, ConnectNetworkOptions, CreateNetworkOptions, CreateVolumeOptions, DiffEntry,
    EngineInfo, PullImageOptions, PushImageOptions, RemoteStatus, ResourceKey, RunContainerOptions,
    SecretStdin, SessionTarget, StreamChannel, WslcDriver,
};
use wslc_platform::TrayHandle;

/// Zero-copy, redacted carrier for [`SecretStdin`] across `AppCommand`.
///
/// The inner secret is moved out via [`Self::take`] on execution and wiped on drop.
/// `Debug` always emits `[REDACTED]`, and `Clone` shares ownership without copying
/// secret bytes in heap memory.
#[derive(Clone)]
pub struct SecretArg(Arc<Mutex<Option<SecretStdin>>>);

impl SecretArg {
    #[must_use]
    pub fn new(secret: SecretStdin) -> Self {
        Self(Arc::new(Mutex::new(Some(secret))))
    }

    /// Consumes the secret payload once, leaving `None` behind.
    #[must_use]
    pub fn take(&self) -> Option<SecretStdin> {
        self.0.lock().take()
    }
}

impl fmt::Debug for SecretArg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl PartialEq for SecretArg {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SecretArg {}

/// Primary navigation destinations plus container detail drill-down.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NavPage {
    Dashboard,
    Containers,
    ContainerDetail(ResourceKey),
    Images,
    Volumes,
    Networks,
    Endpoints,
    Compose,
    Activity,
    Registries,
    Engine,
    DiskUsage,
    Settings,
}

impl NavPage {
    /// Core operational sidebar destinations (8 items).
    #[must_use]
    pub const fn core_items() -> &'static [NavPage] {
        &[
            NavPage::Dashboard,
            NavPage::Containers,
            NavPage::Images,
            NavPage::Volumes,
            NavPage::Networks,
            NavPage::Endpoints,
            NavPage::Compose,
            NavPage::Activity,
        ]
    }

    /// Secondary platform sidebar destinations (4 items).
    #[must_use]
    pub const fn platform_items() -> &'static [NavPage] {
        &[
            NavPage::Registries,
            NavPage::Engine,
            NavPage::DiskUsage,
            NavPage::Settings,
        ]
    }

    /// Fluent message key for this page's display title.
    #[must_use]
    pub const fn label_key(&self) -> &'static str {
        match self {
            Self::Dashboard => "nav-dashboard",
            Self::Containers => "nav-containers",
            Self::ContainerDetail(_) => "nav-container-detail",
            Self::Images => "nav-images",
            Self::Volumes => "nav-volumes",
            Self::Networks => "nav-networks",
            Self::Endpoints => "nav-endpoints",
            Self::Compose => "nav-compose",
            Self::Activity => "nav-activity",
            Self::Registries => "nav-registries",
            Self::Engine => "nav-engine",
            Self::DiskUsage => "nav-disk-usage",
            Self::Settings => "nav-settings",
        }
    }

    /// Sidebar icon for this destination.
    #[must_use]
    pub const fn icon(&self) -> IconName {
        match self {
            Self::Dashboard => IconName::Home,
            Self::Containers | Self::ContainerDetail(_) => IconName::Package,
            Self::Images => IconName::Layers,
            Self::Volumes => IconName::HardDrive,
            Self::Networks => IconName::Share,
            Self::Endpoints => IconName::Globe,
            Self::Compose => IconName::Cube,
            Self::Activity => IconName::Clock,
            Self::Registries => IconName::Key,
            Self::Engine => IconName::Server,
            Self::DiskUsage => IconName::Database,
            Self::Settings => IconName::Settings,
        }
    }

    /// Highlights the owning sidebar item when inside a drill-down view.
    #[must_use]
    pub fn sidebar_active_key(&self) -> NavPage {
        match self {
            Self::ContainerDetail(_) => Self::Containers,
            other => other.clone(),
        }
    }
}

/// Active session filter shown in the global header bar.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum SessionFilter {
    #[default]
    AllActive,
    Only(SessionTarget),
}

impl SessionFilter {
    /// Returns `true` when resources from `session` match the selected filter.
    #[must_use]
    pub fn matches(&self, session: &SessionTarget) -> bool {
        match self {
            Self::AllActive => true,
            Self::Only(target) => target == session,
        }
    }
}

/// Commands emitted from UI surfaces (Main Window, Mini Panel, Tray) and executed
/// asynchronously on Tokio workers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppCommand {
    Refresh,
    // Containers
    StartContainer(ResourceKey),
    StopContainer(ResourceKey),
    RestartContainer(ResourceKey),
    KillContainer(ResourceKey),
    RemoveContainer {
        key: ResourceKey,
        force: bool,
    },
    PruneContainers {
        session: SessionTarget,
    },
    RunContainer {
        session: SessionTarget,
        options: RunContainerOptions,
        bypass_mirror: bool,
    },
    SaveRunProfile(SavedRunProfile),
    DeleteRunProfile(String),
    ExecInteractive {
        key: ResourceKey,
        shell_cmd: Vec<String>,
    },
    AttachInteractive(ResourceKey),
    ExportContainer {
        key: ResourceKey,
        output_path: PathBuf,
    },
    FetchContainerLogs {
        key: ResourceKey,
        tail: Option<String>,
        since: Option<String>,
        until: Option<String>,
        timestamps: bool,
        follow: bool,
    },
    StopContainerLogs,
    FetchContainerInspect(ResourceKey),
    FetchContainerDiff(ResourceKey),
    ListContainerFiles {
        key: ResourceKey,
        path: String,
    },
    PreviewContainerFile {
        key: ResourceKey,
        path: String,
    },
    DownloadContainerFile {
        key: ResourceKey,
        container_path: String,
        dest_dir: PathBuf,
        relative_name: String,
        follow_link: bool,
    },
    UploadContainerFile {
        key: ResourceKey,
        host_source: PathBuf,
        container_dest: String,
        follow_link: bool,
    },
    // Images
    PullImage {
        task_id: Option<u64>,
        session: SessionTarget,
        options: PullImageOptions,
        bypass_mirror: bool,
    },
    CancelTask {
        task_id: u64,
    },
    BuildImage {
        session: SessionTarget,
        options: BuildImageOptions,
    },
    TagImage {
        session: SessionTarget,
        source: String,
        target: String,
    },
    PushImage {
        session: SessionTarget,
        options: PushImageOptions,
    },
    SaveImage {
        session: SessionTarget,
        images: Vec<String>,
        output_path: PathBuf,
    },
    LoadImage {
        session: SessionTarget,
        input_path: PathBuf,
    },
    ImportImage {
        session: SessionTarget,
        tarball_path: PathBuf,
        image_ref: Option<String>,
    },
    InspectImage(ResourceKey),
    RemoveImage {
        key: ResourceKey,
        force: bool,
        no_prune: bool,
    },
    PruneImages {
        session: SessionTarget,
        all: bool,
    },
    // Volumes
    CreateVolume {
        session: SessionTarget,
        options: CreateVolumeOptions,
    },
    InspectVolume(ResourceKey),
    RemoveVolume {
        key: ResourceKey,
        force: bool,
        force_unsafe_raw: bool,
    },
    PruneVolumes {
        session: SessionTarget,
        all: bool,
        force_unsafe_raw: bool,
    },
    // Networks
    CreateNetwork {
        session: SessionTarget,
        options: CreateNetworkOptions,
    },
    InspectNetwork(ResourceKey),
    RemoveNetwork(ResourceKey),
    PruneNetworks {
        session: SessionTarget,
    },
    ConnectNetwork {
        session: SessionTarget,
        options: ConnectNetworkOptions,
    },
    DisconnectNetwork {
        session: SessionTarget,
        network: String,
        container: String,
    },
    // Endpoints
    ResolveFavicon {
        url: String,
    },
    // Compose
    ComposeImportFile {
        path: PathBuf,
        project_name: Option<String>,
        session: SessionTarget,
    },
    ComposeReview {
        session: SessionTarget,
        name: String,
    },
    ComposeUp {
        session: SessionTarget,
        name: String,
    },
    ComposeStop {
        session: SessionTarget,
        name: String,
    },
    ComposeRestart {
        session: SessionTarget,
        name: String,
    },
    ComposeDown {
        session: SessionTarget,
        name: String,
    },
    ComposeRebuild {
        session: SessionTarget,
        name: String,
    },
    ComposeRemove {
        session: SessionTarget,
        name: String,
        delete_volumes: bool,
    },
    // Activity
    ClearActivity,
    // Registries
    RegistryAdd(RegistryEntry),
    RegistryRemove {
        host: String,
    },
    RegistryLogin {
        session: SessionTarget,
        server: Option<String>,
        username: String,
        password: SecretArg,
    },
    RegistryLogout {
        session: SessionTarget,
        server: Option<String>,
    },
    // WSL Engine & settings.yaml
    FetchEngineInfo(SessionTarget),
    SessionShellInteractive(SessionTarget),
    LoadSettingsYaml,
    SaveSettingsYaml(WslcSettingsFile),
    OpenSettingsYaml,
    ResetSettingsYaml,
    LoadHostEngineSummary,
    // Disk Usage
    AnalyzeDiskUsage {
        sessions: Vec<SessionTarget>,
    },
    ReclaimDiskUsage(ReclaimRequest),
    // Settings, Diagnostics & Platform
    TestWslcConnection {
        path: Option<PathBuf>,
    },
    ExportDiagnostics {
        copy_to_clipboard: bool,
        output_path: Option<PathBuf>,
    },
    OpenPath(PathBuf),
    StartSession(SessionTarget),
    TerminateSession(SessionTarget),
    ShutdownAllWsl,
    CheckUpdates {
        manual: bool,
    },
    DownloadAndInstallUpdate,
    CancelUpdateDownload,
    OpenUrl(String),
    SaveConfig(AppConfig),
    SetTheme(ThemeMode),
    SetLanguage(LanguageMode),
    SetCompactDensity(bool),
    SetMuteNotifications(bool),
    Quit,
}

use crate::error_ux::OperationKind;
use crate::tasks::TaskOutcome;

/// Visual severity for transient in-window toasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Warning,
    Error,
}

/// Typed, UI-localized toast payload evaluated on the UI thread with the active language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalizedNotice {
    /// Generic operation completed successfully (e.g. pull image, start container, remove registry).
    OperationSucceeded {
        op: OperationKind,
        target: Option<String>,
    },
    /// Long-running operation started in the background (paired with a dedup toast key).
    OperationStarted {
        op: OperationKind,
        target: Option<String>,
    },
    /// User configuration saved (`config.toml`).
    ConfigSaved,
    /// Registry mirror setting saved (with optional mirror host; `None` means cleared).
    MirrorSaved { mirror: Option<String> },
    /// `wslc.exe` path saved (includes restart notice).
    WslcPathSaved,
    /// Custom WSL distro name saved.
    RemoteDistroSaved,
    /// Inventory refreshed.
    Refreshed,
    /// Registry session was already signed out externally; local state was synced.
    RegistryAlreadySignedOut { host: String },
    /// Reclaim completed (optionally with partial warnings).
    ReclaimCompleted { with_warnings: bool },
    /// Diagnostics exported to a file path.
    DiagnosticsSaved { path: String },
    /// Background image pull was cancelled by the user.
    PullCancelled { image: String },
}

/// Feedback event pushed from background Tokio workers back to the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEvent {
    Toast {
        level: ToastLevel,
        message: String,
    },
    LocalizedToast {
        level: ToastLevel,
        notice: LocalizedNotice,
        toast_key: Option<String>,
        replace_toast_key: Option<String>,
    },
    OperationFailed {
        op: OperationKind,
        target: Option<String>,
        raw_error: String,
        mirror_used: bool,
        replace_toast_key: Option<String>,
    },
    CloseToast {
        key: String,
    },
    TaskOutput {
        task_id: u64,
        channel: StreamChannel,
        text: String,
        carriage_return: bool,
    },
    TaskFinished {
        task_id: u64,
        outcome: TaskOutcome,
    },
    ConfigSaved(Result<(), String>),
    CommandFinished {
        label: String,
        result: Result<(), String>,
    },
    ContainerInspectLoaded {
        key: ResourceKey,
        result: Result<String, String>,
    },
    ContainerLogsReset {
        key: ResourceKey,
    },
    ContainerLogLine {
        key: ResourceKey,
        line: String,
    },
    ContainerLogsEnded {
        key: ResourceKey,
        error: Option<String>,
    },
    ContainerDiffLoaded {
        key: ResourceKey,
        result: Result<Vec<DiffEntry>, String>,
    },
    ContainerFilesListed {
        key: ResourceKey,
        path: String,
        result: Result<FilesBrowseResult, String>,
    },
    ContainerFilePreviewLoaded {
        key: ResourceKey,
        path: String,
        result: Result<FilePreview, String>,
    },
    ImageInspectLoaded {
        key: ResourceKey,
        result: Result<String, String>,
    },
    VolumeInspectLoaded {
        key: ResourceKey,
        result: Result<String, String>,
    },
    NetworkInspectLoaded {
        key: ResourceKey,
        result: Result<String, String>,
    },
    ProfilesUpdated(Vec<SavedRunProfile>),
    FaviconLoaded {
        url: String,
        png: Option<Vec<u8>>,
    },
    RemoteStatusUpdated(RemoteStatus),
    ComposeProjectsUpdated(Vec<ComposeProjectRecord>),
    ComposeReviewReady {
        session: SessionTarget,
        name: String,
        result: Result<CompatibilityReview, String>,
    },
    ComposeActionFinished {
        session: SessionTarget,
        name: String,
        result: Result<(), String>,
    },
    ActivityCleared(Result<(), String>),
    RegistriesUpdated(Vec<RegistryEntry>),
    RegistryLoginFinished {
        host: String,
        result: Result<(), String>,
    },
    RegistryLogoutFinished {
        host: String,
        result: Result<(), String>,
    },
    EngineInfoLoaded {
        session: SessionTarget,
        result: Result<EngineInfo, String>,
    },
    SessionActionFinished {
        target: Option<SessionTarget>,
    },
    SettingsYamlLoaded(Result<WslcSettingsFile, String>),
    SettingsYamlSaved(Result<(), String>),
    HostEngineSummaryLoaded {
        total_memory_bytes: Option<u64>,
        wslconfig_summary: Option<String>,
    },
    DiskUsageLoaded(Result<DiskUsageReport, String>),
    ReclaimFinished(Result<ReclaimSummary, String>),
    ConnectionTestFinished(Result<String, String>),
    DiagnosticsExported {
        report: String,
        saved_path: Option<PathBuf>,
        copied: bool,
        error: Option<String>,
    },
}

/// Thread-safe bridge implementing [`wslc_core::UiNotifier`] via a lazily captured [`cpui::Waker`].
#[derive(Default)]
pub struct WakerUiNotifier {
    waker: Mutex<Option<Waker>>,
}

impl WakerUiNotifier {
    #[must_use]
    pub fn new() -> Self {
        Self {
            waker: Mutex::new(None),
        }
    }

    /// Stores or refreshes the live `cpui::Waker` obtained from `AppControl::waker` or `Ui::waker`.
    pub fn set_waker(&self, waker: Waker) {
        *self.waker.lock() = Some(waker);
    }
}

impl UiNotifier for WakerUiNotifier {
    fn wake(&self) {
        if let Some(waker) = self.waker.lock().clone() {
            waker.wake();
        }
    }
}

/// Shared runtime services wired into [`crate::shell::WslcGuiApp`] by `main.rs`.
pub struct AppServices {
    pub driver: Arc<dyn WslcDriver>,
    pub monitor: Arc<StatusMonitor>,
    pub updater: Arc<UpdateManager>,
    pub activity: Arc<wslc_core::ActivityStore>,
    pub paths: AppPaths,
    pub config_store: ConfigStore,
    pub host: Arc<dyn PlatformHost>,
    pub notifier: Arc<WakerUiNotifier>,
    pub tray_muted: Arc<AtomicBool>,
    pub tray_handle: Option<TrayHandle>,
    pub quit_requested: Arc<AtomicBool>,
}

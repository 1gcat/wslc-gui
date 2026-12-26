use std::collections::VecDeque;

use chrono::Local;
use cpui::{IconName, Side, Sizing, Ui};

use crate::state::NavPage;
use crate::theme::SemanticColors;
use crate::views::format_bytes;
use crate::widgets::badge_pill;

/// Dialog/sheet identifier for the right-side slide-over Error Inspector.
pub const ERROR_INSPECTOR_SHEET_ID: &str = "error-inspector-sheet";

const MAX_ERROR_HISTORY: usize = 20;
const MAX_SUMMARY_CHARS: usize = 140;

cpui::actions! {
    /// Action slots bound to error toast "View Details" buttons so clicking any
    /// visible toast in the stack opens that exact error in the diagnostic sheet.
    pub enum ErrorInspectAction {
        Slot0 = "error-inspect-0",
        Slot1 = "error-inspect-1",
        Slot2 = "error-inspect-2",
        Slot3 = "error-inspect-3",
        Slot4 = "error-inspect-4",
        Slot5 = "error-inspect-5",
        Slot6 = "error-inspect-6",
        Slot7 = "error-inspect-7",
    }
}

impl ErrorInspectAction {
    #[must_use]
    pub const fn from_slot(slot: usize) -> Self {
        match slot % 8 {
            0 => Self::Slot0,
            1 => Self::Slot1,
            2 => Self::Slot2,
            3 => Self::Slot3,
            4 => Self::Slot4,
            5 => Self::Slot5,
            6 => Self::Slot6,
            _ => Self::Slot7,
        }
    }
}

/// High-level operation type associated with a user-initiated command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationKind {
    // Images
    PullImage,
    BuildImage,
    TagImage,
    PushImage,
    SaveImage,
    LoadImage,
    ImportImage,
    RemoveImage,
    PruneImages,
    // Containers
    RunContainer,
    StartContainer,
    StopContainer,
    RestartContainer,
    KillContainer,
    RemoveContainer,
    PruneContainers,
    ExecContainer,
    AttachContainer,
    ExportContainer,
    DownloadFile,
    UploadFile,
    // Volumes
    CreateVolume,
    RemoveVolume,
    PruneVolumes,
    // Networks
    CreateNetwork,
    RemoveNetwork,
    PruneNetworks,
    ConnectNetwork,
    DisconnectNetwork,
    // Compose
    ComposeImport,
    ComposeUp,
    ComposeStop,
    ComposeRestart,
    ComposeDown,
    ComposeRebuild,
    ComposeRemove,
    // Registries
    RegistryAdd,
    RegistryRemove,
    RegistryLogin,
    RegistryLogout,
    // Engine / Sessions / Settings
    StartSession,
    TerminateSession,
    ShutdownAllWsl,
    SessionShell,
    SaveSettingsYaml,
    ResetSettingsYaml,
    OpenSettingsYaml,
    ReclaimDiskUsage,
    SaveConfig,
    SaveProfile,
    DeleteProfile,
    ClearActivity,
    ExportDiagnostics,
    OpenUrl,
    OpenPath,
    Other,
}

impl OperationKind {
    /// Fluent key for the localized failure headline of this operation.
    #[must_use]
    pub const fn failed_title_key(self) -> &'static str {
        match self {
            Self::PullImage => "err-title-pull-image",
            Self::BuildImage => "err-title-build-image",
            Self::TagImage => "err-title-tag-image",
            Self::PushImage => "err-title-push-image",
            Self::SaveImage => "err-title-save-image",
            Self::LoadImage => "err-title-load-image",
            Self::ImportImage => "err-title-import-image",
            Self::RemoveImage => "err-title-remove-image",
            Self::PruneImages => "err-title-prune-images",
            Self::RunContainer => "err-title-run-container",
            Self::StartContainer => "err-title-start-container",
            Self::StopContainer => "err-title-stop-container",
            Self::RestartContainer => "err-title-restart-container",
            Self::KillContainer => "err-title-kill-container",
            Self::RemoveContainer => "err-title-remove-container",
            Self::PruneContainers => "err-title-prune-containers",
            Self::ExecContainer => "err-title-exec-container",
            Self::AttachContainer => "err-title-attach-container",
            Self::ExportContainer => "err-title-export-container",
            Self::DownloadFile => "err-title-download-file",
            Self::UploadFile => "err-title-upload-file",
            Self::CreateVolume => "err-title-create-volume",
            Self::RemoveVolume => "err-title-remove-volume",
            Self::PruneVolumes => "err-title-prune-volumes",
            Self::CreateNetwork => "err-title-create-network",
            Self::RemoveNetwork => "err-title-remove-network",
            Self::PruneNetworks => "err-title-prune-networks",
            Self::ConnectNetwork => "err-title-connect-network",
            Self::DisconnectNetwork => "err-title-disconnect-network",
            Self::ComposeImport => "err-title-compose-import",
            Self::ComposeUp => "err-title-compose-up",
            Self::ComposeStop => "err-title-compose-stop",
            Self::ComposeRestart => "err-title-compose-restart",
            Self::ComposeDown => "err-title-compose-down",
            Self::ComposeRebuild => "err-title-compose-rebuild",
            Self::ComposeRemove => "err-title-compose-remove",
            Self::RegistryAdd => "err-title-registry-add",
            Self::RegistryRemove => "err-title-registry-remove",
            Self::RegistryLogin => "err-title-registry-login",
            Self::RegistryLogout => "err-title-registry-logout",
            Self::StartSession => "err-title-start-session",
            Self::TerminateSession => "err-title-terminate-session",
            Self::ShutdownAllWsl => "err-title-shutdown-all-wsl",
            Self::SessionShell => "err-title-session-shell",
            Self::SaveSettingsYaml => "err-title-save-settings-yaml",
            Self::ResetSettingsYaml => "err-title-reset-settings-yaml",
            Self::OpenSettingsYaml => "err-title-open-settings-yaml",
            Self::ReclaimDiskUsage => "err-title-reclaim-disk",
            Self::SaveConfig => "err-title-save-config",
            Self::SaveProfile => "err-title-save-profile",
            Self::DeleteProfile => "err-title-delete-profile",
            Self::ClearActivity => "err-title-clear-activity",
            Self::ExportDiagnostics => "err-title-export-diagnostics",
            Self::OpenUrl => "err-title-open-url",
            Self::OpenPath => "err-title-open-path",
            Self::Other => "err-title-generic",
        }
    }

    /// Fluent key for the localized success message of this operation.
    #[must_use]
    pub const fn completed_title_key(self) -> &'static str {
        match self {
            Self::PullImage => "toast-done-pull-image",
            Self::BuildImage => "toast-done-build-image",
            Self::TagImage => "toast-done-tag-image",
            Self::PushImage => "toast-done-push-image",
            Self::SaveImage => "toast-done-save-image",
            Self::LoadImage => "toast-done-load-image",
            Self::ImportImage => "toast-done-import-image",
            Self::RemoveImage => "toast-done-remove-image",
            Self::PruneImages => "toast-done-prune-images",
            Self::RunContainer => "toast-done-run-container",
            Self::StartContainer => "toast-done-start-container",
            Self::StopContainer => "toast-done-stop-container",
            Self::RestartContainer => "toast-done-restart-container",
            Self::KillContainer => "toast-done-kill-container",
            Self::RemoveContainer => "toast-done-remove-container",
            Self::PruneContainers => "toast-done-prune-containers",
            Self::ExportContainer => "toast-done-export-container",
            Self::DownloadFile => "toast-done-download-file",
            Self::UploadFile => "toast-done-upload-file",
            Self::CreateVolume => "toast-done-create-volume",
            Self::RemoveVolume => "toast-done-remove-volume",
            Self::PruneVolumes => "toast-done-prune-volumes",
            Self::CreateNetwork => "toast-done-create-network",
            Self::RemoveNetwork => "toast-done-remove-network",
            Self::PruneNetworks => "toast-done-prune-networks",
            Self::ConnectNetwork => "toast-done-connect-network",
            Self::DisconnectNetwork => "toast-done-disconnect-network",
            Self::ComposeImport => "toast-done-compose-import",
            Self::ComposeUp => "toast-done-compose-up",
            Self::ComposeStop => "toast-done-compose-stop",
            Self::ComposeRestart => "toast-done-compose-restart",
            Self::ComposeDown => "toast-done-compose-down",
            Self::ComposeRebuild => "toast-done-compose-rebuild",
            Self::ComposeRemove => "toast-done-compose-remove",
            Self::RegistryAdd => "toast-done-registry-add",
            Self::RegistryRemove => "toast-done-registry-remove",
            Self::RegistryLogin => "toast-done-registry-login",
            Self::RegistryLogout => "toast-done-registry-logout",
            Self::StartSession => "toast-done-start-session",
            Self::TerminateSession => "toast-done-terminate-session",
            Self::ShutdownAllWsl => "toast-done-shutdown-all-wsl",
            Self::SaveSettingsYaml => "toast-done-save-settings-yaml",
            Self::ResetSettingsYaml => "toast-done-reset-settings-yaml",
            Self::ReclaimDiskUsage => "toast-done-reclaim-disk",
            Self::SaveConfig => "toast-settings-saved",
            Self::SaveProfile => "toast-done-save-profile",
            Self::DeleteProfile => "toast-done-delete-profile",
            Self::ClearActivity => "toast-done-clear-activity",
            _ => "toast-done-generic",
        }
    }

    const fn is_registry_or_image_transfer(self) -> bool {
        matches!(
            self,
            Self::PullImage
                | Self::PushImage
                | Self::RunContainer
                | Self::BuildImage
                | Self::RegistryLogin
                | Self::RegistryLogout
                | Self::ComposeUp
                | Self::ComposeRebuild
        )
    }
}

/// High-level semantic category inferred from raw CLI/driver errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCategory {
    MirrorOrHtmlResponse,
    ImageNotFound,
    NotSignedIn,
    AuthenticationRequired,
    NetworkOrTimeout,
    ConflictOrInUse,
    PermissionDenied,
    NotFound,
    CommandFailed,
}

/// Optional contextual navigation shortcut presented inside the diagnostic sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorQuickAction {
    OpenEngineMirrorSettings,
    OpenRegistries,
}

/// Structured, human-friendly error diagnosis alongside full raw technical output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorDiagnosis {
    pub id: u64,
    pub op: OperationKind,
    pub category: ErrorCategory,
    pub title: String,
    pub summary: String,
    pub suggestion: Option<String>,
    pub quick_action: Option<ErrorQuickAction>,
    pub error_code: Option<String>,
    pub exit_code: Option<i32>,
    pub command: Option<String>,
    pub target: Option<String>,
    pub html_response_bytes: Option<usize>,
    pub raw_details: String,
    pub timestamp: String,
}

/// Session-scoped state backing the right-side Error Inspector sheet and recent history.
#[derive(Debug, Clone)]
pub struct ErrorInspectorState {
    next_id: u64,
    next_slot: usize,
    pub history: VecDeque<ErrorDiagnosis>,
    pub selected_id: Option<u64>,
    slot_ids: [Option<u64>; 8],
    pub raw_wrap: bool,
}

impl Default for ErrorInspectorState {
    fn default() -> Self {
        Self {
            next_id: 1,
            next_slot: 0,
            history: VecDeque::new(),
            selected_id: None,
            slot_ids: [None; 8],
            raw_wrap: true,
        }
    }
}

impl ErrorInspectorState {
    /// Allocates the next monotonically increasing error ID.
    pub fn allocate_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// Records a diagnosed error, binding it to a toast action slot and trimming
    /// history to [`MAX_ERROR_HISTORY`].
    pub fn record(&mut self, diagnosis: ErrorDiagnosis) -> (u64, ErrorInspectAction) {
        let id = diagnosis.id;
        let slot = self.next_slot % 8;
        self.next_slot = self.next_slot.wrapping_add(1);
        self.slot_ids[slot] = Some(id);
        self.history.push_front(diagnosis);
        while self.history.len() > MAX_ERROR_HISTORY {
            self.history.pop_back();
        }
        self.selected_id = Some(id);
        (id, ErrorInspectAction::from_slot(slot))
    }

    /// Selects the error bound to toast action `slot`, falling back to the most recent error.
    pub fn select_by_slot(&mut self, slot: usize) -> bool {
        if let Some(id) = self.slot_ids.get(slot % 8).copied().flatten()
            && self.history.iter().any(|e| e.id == id)
        {
            self.selected_id = Some(id);
            return true;
        }
        if let Some(latest) = self.history.front() {
            self.selected_id = Some(latest.id);
            return true;
        }
        false
    }

    /// Returns the currently selected diagnosis (or latest recorded diagnosis).
    #[must_use]
    pub fn selected(&self) -> Option<&ErrorDiagnosis> {
        if let Some(id) = self.selected_id
            && let Some(found) = self.history.iter().find(|e| e.id == id)
        {
            return Some(found);
        }
        self.history.front()
    }
}

/// Returns `true` when `raw` indicates the registry session is already signed out
/// (e.g. `wslc logout` reporting `未登录到 ...` / `not logged in` / `ERROR_NOT_FOUND`).
#[must_use]
pub fn is_not_logged_in_error(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    raw.contains("未登录")
        || lower.contains("not logged in")
        || lower.contains("not signed in")
        || (lower.contains("logout") && lower.contains("error_not_found"))
}

/// Diagnoses a raw CLI / driver / IO error into a localized, compact, actionable
/// [`ErrorDiagnosis`] suitable for both a concise toast and the full diagnostic sheet.
#[must_use]
pub fn diagnose_operation_error(
    id: u64,
    op: OperationKind,
    target: Option<String>,
    raw_error: &str,
    mirror_used: bool,
) -> ErrorDiagnosis {
    let parsed = parse_raw_error(raw_error);
    let category = classify_error(op, &parsed, raw_error);

    let title = cpui::t!(op.failed_title_key()).to_string();
    let (summary, suggestion, quick_action) = match category {
        ErrorCategory::MirrorOrHtmlResponse => {
            let summary = if mirror_used {
                cpui::t!("err-summary-mirror-html").to_string()
            } else {
                cpui::t!("err-summary-registry-html").to_string()
            };
            let suggestion = if mirror_used {
                cpui::t!("err-suggest-mirror-html").to_string()
            } else {
                cpui::t!("err-suggest-registry-html").to_string()
            };
            let quick_action = mirror_used.then_some(ErrorQuickAction::OpenEngineMirrorSettings);
            (summary, Some(suggestion), quick_action)
        }
        ErrorCategory::ImageNotFound => {
            let summary = cpui::t!("err-summary-image-not-found").to_string();
            let suggestion = if mirror_used {
                cpui::t!("err-suggest-image-not-found-mirror").to_string()
            } else {
                cpui::t!("err-suggest-image-not-found").to_string()
            };
            let quick_action = mirror_used.then_some(ErrorQuickAction::OpenEngineMirrorSettings);
            (summary, Some(suggestion), quick_action)
        }
        ErrorCategory::NotSignedIn => (
            cpui::t!("err-summary-not-signed-in").to_string(),
            Some(cpui::t!("err-suggest-not-signed-in").to_string()),
            None,
        ),
        ErrorCategory::AuthenticationRequired => (
            cpui::t!("err-summary-auth-required").to_string(),
            Some(cpui::t!("err-suggest-auth-required").to_string()),
            Some(ErrorQuickAction::OpenRegistries),
        ),
        ErrorCategory::NetworkOrTimeout => {
            let summary = cpui::t!("err-summary-network-timeout").to_string();
            let suggestion = if mirror_used {
                cpui::t!("err-suggest-network-mirror").to_string()
            } else {
                cpui::t!("err-suggest-network-timeout").to_string()
            };
            let quick_action = mirror_used.then_some(ErrorQuickAction::OpenEngineMirrorSettings);
            (summary, Some(suggestion), quick_action)
        }
        ErrorCategory::ConflictOrInUse => (
            cpui::t!("err-summary-conflict").to_string(),
            Some(cpui::t!("err-suggest-conflict").to_string()),
            None,
        ),
        ErrorCategory::PermissionDenied => (
            cpui::t!("err-summary-permission").to_string(),
            Some(cpui::t!("err-suggest-permission").to_string()),
            None,
        ),
        ErrorCategory::NotFound => (
            cpui::t!("err-summary-not-found").to_string(),
            Some(cpui::t!("err-suggest-not-found").to_string()),
            None,
        ),
        ErrorCategory::CommandFailed => {
            let summary = parsed
                .clean_first_line
                .clone()
                .unwrap_or_else(|| cpui::t!("err-summary-generic").to_string());
            let suggestion = Some(cpui::t!("err-suggest-generic").to_string());
            (summary, suggestion, None)
        }
    };

    ErrorDiagnosis {
        id,
        op,
        category,
        title,
        summary: truncate_chars(&summary, MAX_SUMMARY_CHARS),
        suggestion,
        quick_action,
        error_code: parsed.error_code,
        exit_code: parsed.exit_code,
        command: parsed.command,
        target: target.filter(|s| !s.trim().is_empty()),
        html_response_bytes: parsed.html_response_bytes,
        raw_details: raw_error.trim().to_owned(),
        timestamp: Local::now().format("%H:%M:%S").to_string(),
    }
}

/// Renders the right-side slide-over Error Inspector sheet for inspecting full error
/// diagnostics, suggestions, commands, and scrollable raw output.
pub fn render_error_inspector_sheet(
    ui: &mut Ui<'_>,
    inspector: &mut ErrorInspectorState,
    navigate_to: &mut Option<NavPage>,
) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();

    let Some(diag) = inspector.selected().cloned() else {
        return;
    };

    let mut close_sheet = false;
    let mut jump_to: Option<NavPage> = None;

    let sheet_title = diag.title.clone();
    let sheet_desc = match &diag.target {
        Some(target) => format!("{} · {}", diag.timestamp, target),
        None => diag.timestamp.clone(),
    };

    ui.sheet(ERROR_INSPECTOR_SHEET_ID)
        .title(sheet_title)
        .description(sheet_desc)
        .side(Side::Right)
        .size(520)
        .children(|ui| {
            // Single adaptive scrollable body so stacked diagnosis cards and raw output
            // never push the pinned footer past the bottom of the sheet on smaller windows.
            ui.scroll()
                .w_fill()
                .h(Sizing::FILL)
                .scrollbar_gutter()
                .children(|ui| {
                    ui.column().w_fill().gap(10).children(|ui| {
                        // Recent errors switcher when multiple failures occurred this session.
                        if inspector.history.len() > 1 {
                            let mut active_id = diag.id;
                            let options: Vec<(u64, String)> = inspector
                                .history
                                .iter()
                                .map(|item| {
                                    let label = match &item.target {
                                        Some(t) => {
                                            format!("{} · {} ({})", item.timestamp, item.title, t)
                                        }
                                        None => format!("{} · {}", item.timestamp, item.title),
                                    };
                                    (item.id, label)
                                })
                                .collect();
                            let muted = ui.theme().muted_foreground;
                            ui.row().w_fill().gap(8).items_center().children(|ui| {
                                ui.icon(IconName::History).size(14).text_color(muted);
                                ui.text(cpui::t!("err-sheet-recent")).text_sm().muted();
                                ui.select(&mut active_id, &options).small().w(Sizing::FILL);
                            });
                            if active_id != diag.id {
                                inspector.selected_id = Some(active_id);
                            }
                        }

                        // Metadata pills (error code, exit code, HTML payload marker).
                        let has_meta = diag.error_code.is_some()
                            || diag.exit_code.is_some()
                            || diag.html_response_bytes.is_some();
                        if has_meta {
                            ui.row().w_fill().gap(6).items_center().children(|ui| {
                                if let Some(code) = &diag.error_code {
                                    badge_pill(
                                        ui,
                                        code,
                                        SemanticColors::pill_bg(semantic.rose, is_dark),
                                        SemanticColors::pill_fg(semantic.rose, is_dark),
                                    );
                                }
                                if let Some(exit) = diag.exit_code {
                                    badge_pill(
                                        ui,
                                        cpui::t!("err-sheet-exit-code", code = exit),
                                        ui.theme().muted,
                                        ui.theme().muted_foreground,
                                    );
                                }
                                if let Some(bytes) = diag.html_response_bytes {
                                    badge_pill(
                                        ui,
                                        cpui::t!(
                                            "err-sheet-html-badge",
                                            size = format_bytes(bytes as u64)
                                        ),
                                        SemanticColors::pill_bg(semantic.amber, is_dark),
                                        SemanticColors::pill_fg(semantic.amber, is_dark),
                                    );
                                }
                            });
                        }

                        // Friendly diagnosis callout card.
                        ui.row()
                            .w_fill()
                            .p(12)
                            .gap(10)
                            .items_start()
                            .rounded_sm()
                            .bg(SemanticColors::pill_bg(semantic.rose, is_dark))
                            .border(1, semantic.rose.alpha(0.45))
                            .children(|ui| {
                                ui.icon(IconName::Error).size(16).text_color(semantic.rose);
                                ui.column().w(Sizing::FILL).gap(4).children(|ui| {
                                    ui.text(cpui::t!("err-sheet-diagnosis-label"))
                                        .text_sm()
                                        .font_semibold()
                                        .text_color(SemanticColors::pill_fg(
                                            semantic.rose,
                                            is_dark,
                                        ));
                                    ui.text(&diag.summary).text_sm().w_fill();
                                });
                            });

                        // Suggested next step + contextual quick action.
                        if let Some(suggestion) = &diag.suggestion {
                            ui.row()
                                .w_fill()
                                .p(12)
                                .gap(10)
                                .items_start()
                                .rounded_sm()
                                .bg(SemanticColors::pill_bg(semantic.cyan, is_dark))
                                .border(1, semantic.cyan.alpha(0.35))
                                .children(|ui| {
                                    ui.icon(IconName::Lightbulb)
                                        .size(16)
                                        .text_color(semantic.cyan);
                                    ui.column().w(Sizing::FILL).gap(8).children(|ui| {
                                        ui.text(cpui::t!("err-sheet-suggestion-label"))
                                            .text_sm()
                                            .font_semibold()
                                            .text_color(SemanticColors::pill_fg(
                                                semantic.cyan,
                                                is_dark,
                                            ));
                                        ui.text(suggestion).text_sm().w_fill();
                                        if let Some(action) = diag.quick_action {
                                            match action {
                                                ErrorQuickAction::OpenEngineMirrorSettings => {
                                                    if ui
                                                        .button(cpui::t!(
                                                            "err-action-open-mirror-settings"
                                                        ))
                                                        .outline()
                                                        .small()
                                                        .icon(IconName::Server)
                                                        .clicked()
                                                    {
                                                        jump_to = Some(NavPage::Engine);
                                                        close_sheet = true;
                                                    }
                                                }
                                                ErrorQuickAction::OpenRegistries => {
                                                    if ui
                                                        .button(cpui::t!(
                                                            "err-action-open-registries"
                                                        ))
                                                        .outline()
                                                        .small()
                                                        .icon(IconName::Key)
                                                        .clicked()
                                                    {
                                                        jump_to = Some(NavPage::Registries);
                                                        close_sheet = true;
                                                    }
                                                }
                                            }
                                        }
                                    });
                                });
                        }

                        // Executed command block (if present).
                        if let Some(cmd) = &diag.command {
                            let theme = ui.theme();
                            ui.column().w_fill().gap(4).children(|ui| {
                                ui.text(cpui::t!("err-sheet-command-label"))
                                    .text_sm()
                                    .font_medium()
                                    .muted();
                                ui.row()
                                    .w_fill()
                                    .px(10)
                                    .py(6)
                                    .gap(6)
                                    .items_start()
                                    .rounded_sm()
                                    .bg(theme.muted)
                                    .bordered()
                                    .children(|ui| {
                                        ui.text(cmd).mono().text_sm().w_fill().selectable();
                                        let copy_lbl = cpui::t!("action-copy").to_string();
                                        if ui
                                            .button("")
                                            .ghost()
                                            .small()
                                            .icon(IconName::Copy)
                                            .icon_only()
                                            .aria_label(&copy_lbl)
                                            .tooltip(&copy_lbl)
                                            .clicked()
                                        {
                                            ui.copy_text(cmd);
                                            ui.toast(cpui::t!("toast-copied")).success();
                                        }
                                    });
                            });
                        }

                        // Technical raw output viewport.
                        let muted = ui.theme().muted_foreground;
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            ui.icon(IconName::Code).size(14).text_color(muted);
                            ui.text(cpui::t!("err-sheet-raw-label"))
                                .text_sm()
                                .font_medium();
                            ui.spacer();
                            ui.switch(&mut inspector.raw_wrap, cpui::t!("logs-wrap"));
                        });

                        let muted_bg = ui.theme().muted;
                        let mut scroll = ui
                            .scroll()
                            .w_fill()
                            .h(200)
                            .scrollbar_gutter()
                            .p(10)
                            .rounded_sm()
                            .bg(muted_bg)
                            .bordered();
                        if !inspector.raw_wrap {
                            scroll = scroll.both_axes();
                        }
                        scroll.children(|ui| {
                            ui.text(&diag.raw_details)
                                .mono()
                                .text_sm()
                                .w_fill()
                                .selectable();
                        });
                    });
                });

            // Pinned footer buttons.
            ui.column().w_fill().gap(8).children(|ui| {
                ui.separator();
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if ui
                        .button(cpui::t!("err-sheet-copy-full"))
                        .outline()
                        .small()
                        .icon(IconName::Copy)
                        .clicked()
                    {
                        let report = format_copyable_error_report(&diag);
                        ui.copy_text(&report);
                        ui.toast(cpui::t!("toast-copied")).success();
                    }
                    ui.spacer();
                    if ui
                        .button(cpui::t!("action-close"))
                        .primary()
                        .small()
                        .clicked()
                    {
                        close_sheet = true;
                    }
                });
            });
        });

    if let Some(page) = jump_to {
        *navigate_to = Some(page);
    }
    if close_sheet {
        ui.close_dialog(ERROR_INSPECTOR_SHEET_ID);
    }
}

fn format_copyable_error_report(diag: &ErrorDiagnosis) -> String {
    let mut out = format!("{} ({})\n", diag.title, diag.timestamp);
    if let Some(target) = &diag.target {
        out.push_str(&format!("Target: {target}\n"));
    }
    if let Some(code) = &diag.error_code {
        out.push_str(&format!("Error Code: {code}\n"));
    }
    if let Some(exit) = diag.exit_code {
        out.push_str(&format!("Exit Code: {exit}\n"));
    }
    if let Some(cmd) = &diag.command {
        out.push_str(&format!("Command: {cmd}\n"));
    }
    out.push_str(&format!(
        "Summary: {}\n\nRaw Output:\n{}",
        diag.summary, diag.raw_details
    ));
    out
}

#[derive(Debug, Default)]
struct ParsedRawError {
    command: Option<String>,
    exit_code: Option<i32>,
    error_code: Option<String>,
    html_response_bytes: Option<usize>,
    clean_first_line: Option<String>,
}

fn parse_raw_error(raw: &str) -> ParsedRawError {
    let trimmed = raw.trim();
    let (command, exit_code, body) = extract_command_envelope(trimmed);
    let error_code = extract_error_code(body);
    let html_response_bytes = detect_html_payload_size(body);
    let clean_first_line = extract_clean_first_line(body, html_response_bytes.is_some());

    ParsedRawError {
        command: command.map(redact_command_secrets),
        exit_code,
        error_code,
        html_response_bytes,
        clean_first_line,
    }
}

fn extract_command_envelope(raw: &str) -> (Option<String>, Option<i32>, &str) {
    let Some(after_prefix) = raw.strip_prefix("command `") else {
        return (None, None, raw);
    };
    let Some(end_cmd) = after_prefix.find('`') else {
        return (None, None, raw);
    };
    let cmd = after_prefix[..end_cmd].trim().to_owned();
    let rest = after_prefix[end_cmd + 1..].trim_start();

    if let Some(after_exit) = rest.strip_prefix("exited with code ")
        && let Some((code_part, body)) = after_exit.split_once(':')
    {
        let code_str = code_part
            .trim()
            .strip_prefix("Some(")
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(code_part.trim());
        let exit_code = code_str.parse::<i32>().ok();
        return (Some(cmd), exit_code, body.trim());
    }

    (Some(cmd), None, rest)
}

fn redact_command_secrets(cmd: String) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut redact_next = false;
    for token in cmd.split_whitespace() {
        if redact_next {
            parts.push("[REDACTED]".to_owned());
            redact_next = false;
            continue;
        }
        if token == "--password" || token == "-p" {
            parts.push(token.to_owned());
            redact_next = true;
        } else if token.starts_with("--password=") {
            parts.push("--password=[REDACTED]".to_owned());
        } else {
            parts.push(token.to_owned());
        }
    }
    parts.join(" ")
}

fn extract_error_code(body: &str) -> Option<String> {
    for line in body.lines() {
        let t = line.trim();
        let remainder = t
            .strip_prefix("错误代码：")
            .or_else(|| t.strip_prefix("错误代码:"))
            .or_else(|| t.strip_prefix("Error code:"))
            .or_else(|| t.strip_prefix("Error Code:"))
            .or_else(|| t.strip_prefix("error code:"));
        if let Some(code_str) = remainder {
            let token = code_str.split_whitespace().next().unwrap_or("").trim();
            if !token.is_empty() {
                return Some(token.to_owned());
            }
        }
    }
    None
}

fn detect_html_payload_size(body: &str) -> Option<usize> {
    let lower = body.to_ascii_lowercase();
    let markers = [
        "<!doctype html",
        "<html",
        "</html>",
        "<body",
        "</body>",
        "<script",
        "cf-error",
        "cf-footer",
        "cf-wrapper",
        "<div ",
        "<span ",
    ];
    let hit_count = markers.iter().filter(|m| lower.contains(*m)).count();
    if hit_count >= 2 || lower.contains("<!doctype html") || lower.contains("</html>") {
        Some(body.len())
    } else {
        None
    }
}

fn is_boilerplate_line(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    t.starts_with("错误代码：")
        || t.starts_with("错误代码:")
        || lower.starts_with("error code:")
        || t.starts_with("如果此错误是意外错误")
        || t.starts_with("版权所有")
        || t.starts_with("有关此产品的隐私")
        || lower.starts_with("copyright")
        || lower.starts_with("for privacy")
        || lower.starts_with("if this error is unexpected")
        || lower.contains("github.com/microsoft/wsl/issues")
        || lower.starts_with("issues ")
        || t.ends_with("提交新问题。")
}

fn extract_clean_first_line(body: &str, has_html: bool) -> Option<String> {
    if has_html {
        return None;
    }
    for line in body.lines() {
        let trimmed = line.trim();
        if is_boilerplate_line(trimmed) {
            continue;
        }
        if trimmed.starts_with('<') && trimmed.ends_with('>') {
            continue;
        }
        return Some(truncate_chars(trimmed, MAX_SUMMARY_CHARS));
    }
    None
}

fn classify_error(op: OperationKind, parsed: &ParsedRawError, raw: &str) -> ErrorCategory {
    let lower = raw.to_ascii_lowercase();

    // 1. HTML / Cloudflare error pages MUST take precedence over trailing WSLC_E_IMAGE_NOT_FOUND.
    if parsed.html_response_bytes.is_some()
        || lower.contains("cloudflare")
        || lower.contains("502 bad gateway")
        || lower.contains("503 service unavailable")
        || lower.contains("504 gateway")
    {
        return ErrorCategory::MirrorOrHtmlResponse;
    }

    // 2. Not logged in (e.g. `wslc logout` when anonymous).
    if is_not_logged_in_error(raw) {
        return ErrorCategory::NotSignedIn;
    }

    // 3. Authentication / authorization errors on registry/image transfers.
    if lower.contains("unauthorized")
        || lower.contains("401 ")
        || lower.contains("authentication required")
        || lower.contains("pull access denied")
        || lower.contains("denied: requested access")
        || lower.contains("invalid username or password")
        || raw.contains("认证失败")
        || raw.contains("凭据无效")
    {
        return ErrorCategory::AuthenticationRequired;
    }

    // 4. Image not found.
    if parsed.error_code.as_deref() == Some("WSLC_E_IMAGE_NOT_FOUND")
        || lower.contains("manifest unknown")
        || lower.contains("repository does not exist")
        || (matches!(op, OperationKind::PullImage | OperationKind::RunContainer)
            && lower.contains("not found"))
    {
        return ErrorCategory::ImageNotFound;
    }

    // 5. Network / DNS / TLS / Timeout errors.
    if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("no such host")
        || lower.contains("dial tcp")
        || lower.contains("tls:")
        || lower.contains("x509:")
        || lower.contains("certificate")
        || lower.contains("network is unreachable")
        || lower.contains("unexpected eof")
        || raw.contains("超时")
        || raw.contains("无法连接")
    {
        return ErrorCategory::NetworkOrTimeout;
    }

    // 6. Port / Name / Resource conflict.
    if lower.contains("already in use")
        || lower.contains("already exists")
        || lower.contains("port is already allocated")
        || lower.contains("is being used")
        || lower.contains("conflict")
        || raw.contains("已被占用")
        || raw.contains("已存在")
    {
        return ErrorCategory::ConflictOrInUse;
    }

    // 7. Permission denied.
    if lower.contains("permission denied")
        || lower.contains("access is denied")
        || lower.contains("403 forbidden")
        || raw.contains("拒绝访问")
    {
        if op.is_registry_or_image_transfer() {
            return ErrorCategory::AuthenticationRequired;
        }
        return ErrorCategory::PermissionDenied;
    }

    // 8. Generic resource not found.
    if parsed.error_code.as_deref() == Some("ERROR_NOT_FOUND")
        || lower.contains("no such container")
        || lower.contains("no such image")
        || lower.contains("no such volume")
        || lower.contains("no such network")
        || lower.contains("resource not found")
    {
        return ErrorCategory::NotFound;
    }

    ErrorCategory::CommandFailed
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", collected.trim_end())
    } else {
        collected
    }
}

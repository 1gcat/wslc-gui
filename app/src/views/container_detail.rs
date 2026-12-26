use std::collections::BTreeSet;

use cpui::{FileDialog, IconName, Sizing, Ui};
use wslc_core::{FilePreview, FilesBrowseResult, UnavailableReason};
use wslc_driver::{ConnectNetworkOptions, DiffEntry, DiffKind, ResourceKey};

use crate::state::{AppCommand, NavPage};
use crate::theme::SemanticColors;
use crate::views::{ViewContext, ViewsState, form_row, format_bytes, state_tone};
use crate::widgets::{StatusTone, badge_pill, empty_state, info_tip, sparkline_values, status_dot};

const CONNECT_NETWORK_DIALOG: &str = "detail-connect-network-dialog";
const DISCONNECT_LAST_DIALOG: &str = "detail-disconnect-last-confirm";
const DETAIL_ATTACH_DIALOG: &str = "detail-attach-confirm";
const DETAIL_REMOVE_DIALOG: &str = "detail-remove-confirm";
const EXPORT_LOG_DIALOG: &str = "detail-export-log-file";
const EXPORT_TAR_DIALOG: &str = "detail-export-container-tar";
const UPLOAD_FILE_DIALOG: &str = "detail-upload-file";
const DOWNLOAD_DIR_DIALOG: &str = "detail-download-dir";

/// Maximum number of log lines retained in memory for a container detail session.
pub const MAX_DETAIL_LOG_LINES: usize = 5_000;

/// Active tab inside [`render_container_detail`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum DetailTab {
    #[default]
    Logs,
    Summary,
    Stats,
    Inspect,
    Files,
    Changes,
}

/// Ephemeral UI state for the Container Detail 5+1 tab view.
#[derive(Debug, Clone)]
pub struct ContainerDetailState {
    pub key: Option<ResourceKey>,
    pub active_tab: DetailTab,
    // Logs
    pub logs_lines: Vec<String>,
    pub logs_streaming: bool,
    pub logs_tail: String,
    pub logs_since: String,
    pub logs_until: String,
    pub logs_timestamps: bool,
    pub logs_wrap: bool,
    pub logs_search: String,
    pub logs_last_search: String,
    pub logs_filter_only: bool,
    pub logs_match_cursor: usize,
    pub logs_pending_scroll: bool,
    pub logs_last_tail: String,
    pub logs_last_timestamps: bool,
    pub logs_error: Option<String>,
    pub logs_requested: bool,
    // Summary
    pub reveal_all_env: bool,
    pub revealed_env_keys: BTreeSet<String>,
    pub connect_network_name: String,
    pub connect_aliases: String,
    pub connect_ipv4: String,
    pub pending_disconnect: Option<String>,
    // Inspect
    pub inspect_json: String,
    pub inspect_search: String,
    pub inspect_loading: bool,
    pub inspect_error: Option<String>,
    pub inspect_requested: bool,
    // Files
    pub files_path: String,
    pub files_result: Option<FilesBrowseResult>,
    pub files_loading: bool,
    pub files_error: Option<String>,
    pub files_requested: bool,
    pub preview_path: Option<String>,
    pub preview_result: Option<FilePreview>,
    pub preview_loading: bool,
    pub preview_error: Option<String>,
    pub transfer_container_path: String,
    pub transfer_relative_name: String,
    pub transfer_follow_link: bool,
    pub pending_download_dir_mode: bool,
    // Changes (strictly capability-gated)
    pub diff_entries: Vec<DiffEntry>,
    pub diff_loading: bool,
    pub diff_error: Option<String>,
    pub diff_requested: bool,
}

impl Default for ContainerDetailState {
    fn default() -> Self {
        Self {
            key: None,
            active_tab: DetailTab::Logs,
            logs_lines: Vec::new(),
            logs_streaming: false,
            logs_tail: "200".to_owned(),
            logs_since: String::new(),
            logs_until: String::new(),
            logs_timestamps: false,
            logs_wrap: true,
            logs_search: String::new(),
            logs_last_search: String::new(),
            logs_filter_only: false,
            logs_match_cursor: 0,
            logs_pending_scroll: false,
            logs_last_tail: "200".to_owned(),
            logs_last_timestamps: false,
            logs_error: None,
            logs_requested: false,
            reveal_all_env: false,
            revealed_env_keys: BTreeSet::new(),
            connect_network_name: String::new(),
            connect_aliases: String::new(),
            connect_ipv4: String::new(),
            pending_disconnect: None,
            inspect_json: String::new(),
            inspect_search: String::new(),
            inspect_loading: false,
            inspect_error: None,
            inspect_requested: false,
            files_path: "/".to_owned(),
            files_result: None,
            files_loading: false,
            files_error: None,
            files_requested: false,
            preview_path: None,
            preview_result: None,
            preview_loading: false,
            preview_error: None,
            transfer_container_path: "/etc/hostname".to_owned(),
            transfer_relative_name: "hostname".to_owned(),
            transfer_follow_link: false,
            pending_download_dir_mode: false,
            diff_entries: Vec::new(),
            diff_loading: false,
            diff_error: None,
            diff_requested: false,
        }
    }
}

impl ContainerDetailState {
    /// Switches detail view to `key`, clearing cached tab state when changing containers.
    pub fn select(&mut self, key: ResourceKey) {
        if self.key.as_ref() != Some(&key) {
            *self = Self {
                key: Some(key),
                ..Self::default()
            };
        }
    }

    /// Appends a streamed log line, capping in-memory retention at [`MAX_DETAIL_LOG_LINES`].
    pub fn push_log_line(&mut self, key: &ResourceKey, line: String) {
        if self.key.as_ref() == Some(key) {
            if self.logs_lines.len() >= MAX_DETAIL_LOG_LINES {
                let overflow = self.logs_lines.len() - MAX_DETAIL_LOG_LINES + 1;
                self.logs_lines.drain(..overflow);
            }
            self.logs_lines.push(line);
        }
    }
}

/// Renders the Container Detail view with header breadcrumb, context-aware quick actions,
/// and 5+1 tabs (`Changes` strictly gated on `caps.supports_container_diff()`).
pub fn render_container_detail(
    ui: &mut Ui<'_>,
    key: &ResourceKey,
    state: &mut ViewsState,
    ctx: &mut ViewContext<'_>,
) {
    state.detail.select(key.clone());

    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let diff_supported = ctx.snapshot.capabilities.supports_container_diff();

    // Never leave `Changes` active when capability is absent.
    if !diff_supported && state.detail.active_tab == DetailTab::Changes {
        state.detail.active_tab = DetailTab::Logs;
    }

    let container = ctx.snapshot.containers.get(key).cloned();
    let is_running = container.as_ref().is_some_and(|c| c.state.is_running());
    let display_name = container
        .as_ref()
        .map(|c| {
            if c.name.trim().is_empty() {
                c.id.chars().take(12).collect::<String>()
            } else {
                c.name.clone()
            }
        })
        .unwrap_or_else(|| key.id.clone());

    // Handle file dialog results.
    if let Some([path]) = ui.file_dialog_result(EXPORT_LOG_DIALOG) {
        let content = state.detail.logs_lines.join("\n");
        match std::fs::write(path, content) {
            Ok(()) => ui.toast(cpui::t!("toast-logs-exported")).success(),
            Err(err) => ui
                .toast(cpui::t!("toast-export-failed", error = err.to_string()))
                .danger(),
        };
    }
    if let Some([path]) = ui.file_dialog_result(EXPORT_TAR_DIALOG) {
        ctx.pending_cmds.push(AppCommand::ExportContainer {
            key: key.clone(),
            output_path: path.clone(),
        });
    }
    if let Some([path]) = ui.file_dialog_result(UPLOAD_FILE_DIALOG) {
        let dest = state.detail.transfer_container_path.trim().to_owned();
        if !dest.is_empty() {
            ctx.pending_cmds.push(AppCommand::UploadContainerFile {
                key: key.clone(),
                host_source: path.clone(),
                container_dest: dest,
                follow_link: state.detail.transfer_follow_link,
            });
        }
    }
    if let Some([dir]) = ui.file_dialog_result(DOWNLOAD_DIR_DIALOG) {
        let c_path = state.detail.transfer_container_path.trim().to_owned();
        let rel_name = state.detail.transfer_relative_name.trim().to_owned();
        let rel_fallback = c_path
            .rsplit('/')
            .find(|seg| !seg.is_empty())
            .unwrap_or("download")
            .to_owned();
        ctx.pending_cmds.push(AppCommand::DownloadContainerFile {
            key: key.clone(),
            container_path: c_path,
            dest_dir: dir.clone(),
            relative_name: if rel_name.is_empty() {
                rel_fallback
            } else {
                rel_name
            },
            follow_link: state.detail.transfer_follow_link,
        });
    }

    // Header breadcrumb + quick actions.
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        if ui
            .button(cpui::t!("detail-back-to-containers"))
            .ghost()
            .small()
            .icon(IconName::ArrowLeft)
            .clicked()
        {
            ctx.pending_cmds.push(AppCommand::StopContainerLogs);
            *ctx.navigate_to = Some(NavPage::Containers);
        }
        ui.text("/").muted();
        if let Some(ref c) = container {
            status_dot(ui, state_tone(c.state));
        }
        ui.heading(&display_name);
        if let Some(ref c) = container {
            let hue = match state_tone(c.state) {
                StatusTone::Running => semantic.emerald,
                StatusTone::Starting | StatusTone::Warning => semantic.amber,
                StatusTone::Error => semantic.rose,
                _ => semantic.slate_muted,
            };
            badge_pill(
                ui,
                c.state.to_string(),
                SemanticColors::pill_bg(hue, is_dark),
                SemanticColors::pill_fg(hue, is_dark),
            );
            ui.text(&c.image).text_sm().muted().truncate();
        }
        ui.spacer();

        if is_running {
            if ui
                .button(cpui::t!("action-stop"))
                .outline()
                .small()
                .icon(IconName::Stop)
                .clicked()
            {
                ctx.pending_cmds
                    .push(AppCommand::StopContainer(key.clone()));
            }
            if ui
                .button(cpui::t!("action-restart"))
                .outline()
                .small()
                .icon(IconName::Refresh)
                .clicked()
            {
                ctx.pending_cmds
                    .push(AppCommand::RestartContainer(key.clone()));
            }
            if ui
                .button(cpui::t!("action-terminal"))
                .outline()
                .small()
                .icon(IconName::Terminal)
                .clicked()
            {
                ctx.pending_cmds.push(AppCommand::ExecInteractive {
                    key: key.clone(),
                    shell_cmd: vec!["sh".to_owned()],
                });
            }
            if ui
                .button(cpui::t!("action-attach"))
                .outline()
                .small()
                .icon(IconName::Link)
                .clicked()
            {
                ui.open_dialog(DETAIL_ATTACH_DIALOG);
            }
        } else {
            if ui
                .button(cpui::t!("action-start"))
                .primary()
                .small()
                .icon(IconName::Play)
                .clicked()
            {
                ctx.pending_cmds
                    .push(AppCommand::StartContainer(key.clone()));
            }
        }

        if ui
            .button(cpui::t!("action-export"))
            .ghost()
            .small()
            .icon(IconName::Download)
            .clicked()
        {
            ui.show_file_dialog(
                EXPORT_TAR_DIALOG,
                FileDialog::save_file()
                    .title(cpui::t!("containers-export-title").to_string())
                    .file_name(format!("{display_name}.tar"))
                    .filter("TAR Archive", &["tar"]),
            );
        }

        if ui
            .button(cpui::t!("action-remove"))
            .danger()
            .small()
            .icon(IconName::Trash)
            .clicked()
        {
            ui.open_dialog(DETAIL_REMOVE_DIALOG);
        }
    });

    // 5+1 Tabs: strictly include `Changes` ONLY when `caps.supports_container_diff()` is true.
    let mut tabs = vec![
        (DetailTab::Logs, cpui::t!("detail-tab-logs").to_string()),
        (
            DetailTab::Summary,
            cpui::t!("detail-tab-summary").to_string(),
        ),
        (DetailTab::Stats, cpui::t!("detail-tab-stats").to_string()),
        (
            DetailTab::Inspect,
            cpui::t!("detail-tab-inspect").to_string(),
        ),
        (DetailTab::Files, cpui::t!("detail-tab-files").to_string()),
    ];
    if diff_supported {
        tabs.push((
            DetailTab::Changes,
            cpui::t!("detail-tab-changes").to_string(),
        ));
    }

    ui.tabs(&mut state.detail.active_tab, &tabs).line();

    // Tab body.
    match state.detail.active_tab {
        DetailTab::Logs => render_logs_tab(ui, key, &display_name, state, ctx),
        DetailTab::Summary => render_summary_tab(ui, key, container.as_ref(), state, ctx),
        DetailTab::Stats => render_stats_tab(ui, key, state, ctx),
        DetailTab::Inspect => render_inspect_tab(ui, key, state, ctx),
        DetailTab::Files => render_files_tab(ui, key, is_running, state, ctx),
        DetailTab::Changes => render_changes_tab(ui, key, state, ctx),
    }

    // Confirm attach dialog.
    if ui
        .alert_dialog(
            DETAIL_ATTACH_DIALOG,
            cpui::t!("containers-attach-title", name = display_name.as_str()),
        )
        .description(cpui::t!("containers-attach-desc"))
        .cancel(cpui::t!("action-cancel"))
        .confirm(cpui::t!("action-attach"))
        .confirmed()
    {
        ctx.pending_cmds
            .push(AppCommand::AttachInteractive(key.clone()));
    }

    // Confirm remove dialog.
    if ui
        .alert_dialog(
            DETAIL_REMOVE_DIALOG,
            cpui::t!("containers-remove-title", name = display_name.as_str()),
        )
        .description(cpui::t!("containers-remove-desc"))
        .cancel(cpui::t!("action-cancel"))
        .confirm(cpui::t!("action-remove"))
        .danger()
        .confirmed()
    {
        ctx.pending_cmds.push(AppCommand::StopContainerLogs);
        ctx.pending_cmds.push(AppCommand::RemoveContainer {
            key: key.clone(),
            force: is_running,
        });
        *ctx.navigate_to = Some(NavPage::Containers);
    }
}

fn render_logs_tab(
    ui: &mut Ui<'_>,
    key: &ResourceKey,
    display_name: &str,
    state: &mut ViewsState,
    ctx: &mut ViewContext<'_>,
) {
    let semantic = SemanticColors::palette();
    if !state.detail.logs_requested {
        state.detail.logs_requested = true;
        state.detail.logs_streaming = true;
        state.detail.logs_last_tail = state.detail.logs_tail.clone();
        state.detail.logs_last_timestamps = state.detail.logs_timestamps;
        ctx.pending_cmds.push(AppCommand::FetchContainerLogs {
            key: key.clone(),
            tail: non_empty(&state.detail.logs_tail),
            since: non_empty(&state.detail.logs_since),
            until: non_empty(&state.detail.logs_until),
            timestamps: state.detail.logs_timestamps,
            follow: true,
        });
    }

    let tail_opts = [
        ("100".to_owned(), "100".to_owned()),
        ("200".to_owned(), "200".to_owned()),
        ("500".to_owned(), "500".to_owned()),
        ("1000".to_owned(), "1000".to_owned()),
        ("all".to_owned(), cpui::t!("logs-tail-all").to_string()),
    ];

    let mut refetch_logs = false;

    ui.card().w_fill().p(12).gap(10).children(|ui| {
        // Controls row 1.
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text(cpui::t!("logs-tail-label")).text_sm().muted();
            ui.select(&mut state.detail.logs_tail, &tail_opts)
                .small()
                .w(88);
            if state.detail.logs_tail != state.detail.logs_last_tail {
                state.detail.logs_last_tail = state.detail.logs_tail.clone();
                refetch_logs = true;
            }
            if ui
                .text_input(&mut state.detail.logs_since)
                .placeholder(cpui::t!("logs-since-placeholder"))
                .mono()
                .small()
                .w(110)
                .submitted()
            {
                refetch_logs = true;
            }
            if ui
                .text_input(&mut state.detail.logs_until)
                .placeholder(cpui::t!("logs-until-placeholder"))
                .mono()
                .small()
                .w(110)
                .submitted()
            {
                refetch_logs = true;
            }
            ui.switch(
                &mut state.detail.logs_timestamps,
                cpui::t!("logs-timestamps"),
            );
            if state.detail.logs_timestamps != state.detail.logs_last_timestamps {
                state.detail.logs_last_timestamps = state.detail.logs_timestamps;
                refetch_logs = true;
            }
            ui.switch(&mut state.detail.logs_wrap, cpui::t!("logs-wrap"));
            ui.spacer();
            if state.detail.logs_streaming {
                if ui
                    .button(cpui::t!("logs-stop-stream"))
                    .outline()
                    .small()
                    .icon(IconName::Pause)
                    .clicked()
                {
                    state.detail.logs_streaming = false;
                    ctx.pending_cmds.push(AppCommand::StopContainerLogs);
                }
            } else if ui
                .button(cpui::t!("logs-start-stream"))
                .outline()
                .small()
                .icon(IconName::Play)
                .clicked()
            {
                state.detail.logs_streaming = true;
                state.detail.logs_error = None;
                ctx.pending_cmds.push(AppCommand::FetchContainerLogs {
                    key: key.clone(),
                    tail: non_empty(&state.detail.logs_tail),
                    since: non_empty(&state.detail.logs_since),
                    until: non_empty(&state.detail.logs_until),
                    timestamps: state.detail.logs_timestamps,
                    follow: true,
                });
            }
            if ui
                .button(cpui::t!("action-refresh"))
                .ghost()
                .small()
                .icon(IconName::Refresh)
                .clicked()
            {
                state.detail.logs_error = None;
                ctx.pending_cmds.push(AppCommand::FetchContainerLogs {
                    key: key.clone(),
                    tail: non_empty(&state.detail.logs_tail),
                    since: non_empty(&state.detail.logs_since),
                    until: non_empty(&state.detail.logs_until),
                    timestamps: state.detail.logs_timestamps,
                    follow: state.detail.logs_streaming,
                });
            }
            if ui
                .button(cpui::t!("action-export"))
                .outline()
                .small()
                .icon(IconName::Download)
                .clicked()
            {
                ui.show_file_dialog(
                    EXPORT_LOG_DIALOG,
                    FileDialog::save_file()
                        .title(cpui::t!("logs-export-title").to_string())
                        .file_name(format!("{display_name}.log"))
                        .filter("Log File", &["log", "txt"]),
                );
            }
            if ui
                .button(cpui::t!("action-clear"))
                .ghost()
                .small()
                .clicked()
            {
                state.detail.logs_lines.clear();
                state.detail.logs_match_cursor = 0;
            }
        });

        // Search row 2.
        let needle = state.detail.logs_search.trim().to_ascii_lowercase();
        let match_indices: Vec<usize> = if needle.is_empty() {
            Vec::new()
        } else {
            state
                .detail
                .logs_lines
                .iter()
                .enumerate()
                .filter(|(_, line)| line.to_ascii_lowercase().contains(&needle))
                .map(|(idx, _)| idx)
                .collect()
        };
        if !match_indices.is_empty() {
            state.detail.logs_match_cursor %= match_indices.len();
        } else {
            state.detail.logs_match_cursor = 0;
        }

        if state.detail.logs_search != state.detail.logs_last_search {
            state.detail.logs_last_search = state.detail.logs_search.clone();
            state.detail.logs_match_cursor = 0;
            state.detail.logs_pending_scroll = !match_indices.is_empty();
        }

        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text_input(&mut state.detail.logs_search)
                .placeholder(cpui::t!("logs-search-placeholder"))
                .icon(IconName::Search)
                .small()
                .w(260);
            if !needle.is_empty() {
                let count_label = if match_indices.is_empty() {
                    "0/0".to_owned()
                } else {
                    format!(
                        "{}/{}",
                        state.detail.logs_match_cursor + 1,
                        match_indices.len()
                    )
                };
                ui.text(count_label).mono().text_sm().muted();
                if ui
                    .button("")
                    .ghost()
                    .small()
                    .icon(IconName::ChevronUp)
                    .icon_only()
                    .aria_label(cpui::t!("logs-prev-match"))
                    .tooltip(cpui::t!("logs-prev-match"))
                    .disabled(match_indices.is_empty())
                    .clicked()
                {
                    let len = match_indices.len();
                    state.detail.logs_match_cursor =
                        (state.detail.logs_match_cursor + len - 1) % len;
                    state.detail.logs_pending_scroll = true;
                }
                if ui
                    .button("")
                    .ghost()
                    .small()
                    .icon(IconName::ChevronDown)
                    .icon_only()
                    .aria_label(cpui::t!("logs-next-match"))
                    .tooltip(cpui::t!("logs-next-match"))
                    .disabled(match_indices.is_empty())
                    .clicked()
                {
                    let len = match_indices.len();
                    state.detail.logs_match_cursor = (state.detail.logs_match_cursor + 1) % len;
                    state.detail.logs_pending_scroll = true;
                }
            }
            ui.switch(
                &mut state.detail.logs_filter_only,
                cpui::t!("logs-filter-only"),
            );
        });

        if let Some(err) = &state.detail.logs_error {
            ui.text(err).text_sm().text_color(semantic.rose);
        }

        // Log lines viewport with programmatic scroll-to-match.
        let theme = ui.theme();
        let mut scroll = ui
            .scroll()
            .w_fill()
            .h(400)
            .p(10)
            .rounded_sm()
            .bg(theme.muted)
            .bordered();
        if !state.detail.logs_wrap {
            scroll = scroll.both_axes();
        }
        if state.detail.logs_streaming && needle.is_empty() && !state.detail.logs_pending_scroll {
            scroll = scroll.stick_to_end();
        }
        let active_match_line = match_indices.get(state.detail.logs_match_cursor).copied();
        let (active_match_rect, scroll_resp) = scroll.children_with_response(|ui| {
            let inner_theme = ui.theme();
            let mut shown = 0_usize;
            let mut matched_rect: Option<cpui::Rect> = None;
            for (idx, line) in state.detail.logs_lines.iter().enumerate() {
                let lower = line.to_ascii_lowercase();
                let is_match = !needle.is_empty() && lower.contains(&needle);
                if state.detail.logs_filter_only && !needle.is_empty() && !is_match {
                    continue;
                }
                shown += 1;
                let color = if lower.contains("error")
                    || lower.contains("fatal")
                    || lower.contains("panic")
                {
                    semantic.rose
                } else if lower.contains("warn") {
                    semantic.amber
                } else {
                    inner_theme.foreground
                };
                let is_active_match = active_match_line == Some(idx);
                if is_active_match {
                    let match_bg = SemanticColors::pill_bg(semantic.cyan, inner_theme.is_dark());
                    let (_, row_resp) =
                        ui.row().w_fill().bg(match_bg).children_with_response(|ui| {
                            ui.text(line)
                                .mono()
                                .text_sm()
                                .text_color(color)
                                .selectable();
                        });
                    matched_rect = Some(row_resp.rect());
                } else {
                    ui.text(line)
                        .mono()
                        .text_sm()
                        .text_color(color)
                        .selectable();
                }
            }
            if shown == 0 {
                ui.text(cpui::t!("logs-empty")).text_sm().muted();
            }
            matched_rect
        });

        if state.detail.logs_pending_scroll
            && let Some(target_rect) = active_match_rect
            && target_rect.h > 0.0
            && scroll_resp.rect().h > 0.0
        {
            let current_offset = ui.scroll_offset(&scroll_resp);
            let viewport_rect = scroll_resp.rect();
            let target_offset = (current_offset + (target_rect.y - viewport_rect.y)
                - viewport_rect.h * 0.35)
                .max(0.0);
            ui.set_scroll_offset(&scroll_resp, target_offset);
            state.detail.logs_pending_scroll = false;
        }
    });

    if refetch_logs {
        state.detail.logs_error = None;
        ctx.pending_cmds.push(AppCommand::FetchContainerLogs {
            key: key.clone(),
            tail: non_empty(&state.detail.logs_tail),
            since: non_empty(&state.detail.logs_since),
            until: non_empty(&state.detail.logs_until),
            timestamps: state.detail.logs_timestamps,
            follow: state.detail.logs_streaming,
        });
    }
}

fn render_summary_tab(
    ui: &mut Ui<'_>,
    key: &ResourceKey,
    container: Option<&wslc_driver::ContainerSummary>,
    state: &mut ViewsState,
    ctx: &mut ViewContext<'_>,
) {
    let semantic = SemanticColors::palette();
    let Some(container) = container else {
        empty_state(
            ui,
            IconName::Package,
            cpui::t!("containers-empty-title"),
            cpui::t!("containers-empty-sub"),
        );
        return;
    };

    if !state.detail.inspect_requested {
        state.detail.inspect_requested = true;
        state.detail.inspect_loading = true;
        ctx.pending_cmds
            .push(AppCommand::FetchContainerInspect(key.clone()));
    }

    // Parse env vars and resource limits from inspect JSON when available.
    let parsed_inspect = serde_json::from_str::<serde_json::Value>(&state.detail.inspect_json).ok();
    let env_vars = extract_env_vars(parsed_inspect.as_ref());
    let resource_limits = extract_resource_limits(parsed_inspect.as_ref());

    ui.column().w_fill().gap(12).children(|ui| {
        // Basic metadata card.
        ui.card().w_fill().p(14).gap(8).children(|ui| {
            ui.text(cpui::t!("summary-overview-title")).font_semibold();
            kv_row(ui, cpui::t!("summary-id"), &container.id, true);
            kv_row(
                ui,
                cpui::t!("dashboard-col-session"),
                key.session.display_name(),
                true,
            );
            kv_row(ui, cpui::t!("summary-image"), &container.image, true);
            kv_row(
                ui,
                cpui::t!("dashboard-col-state"),
                format!("{} ({})", container.state, container.status),
                false,
            );
            if let Some(cmd) = &container.command {
                kv_row(ui, cpui::t!("summary-command"), cmd, true);
            }
            if let Some(size) = container.size_bytes {
                kv_row(ui, cpui::t!("summary-size"), format_bytes(size), true);
            }
            for (k, v) in resource_limits {
                kv_row(ui, k, v, true);
            }
        });

        // Ports card.
        ui.card().w_fill().p(14).gap(8).children(|ui| {
            ui.text(cpui::t!("summary-ports-title")).font_semibold();
            if container.ports.is_empty() {
                ui.text(cpui::t!("summary-none")).text_sm().muted();
            } else {
                for port in &container.ports {
                    let host = match port.host_ip.as_deref().map(str::trim) {
                        None | Some("") | Some("0.0.0.0") | Some("::") | Some("[::]") => {
                            "localhost".to_owned()
                        }
                        Some(ip) => ip.to_owned(),
                    };
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        let mapping = match (port.host_port, port.container_port) {
                            (Some(h), Some(c)) => format!("{host}:{h} → {c}/{}", port.protocol),
                            (Some(h), None) => format!("{host}:{h}/{}", port.protocol),
                            (None, Some(c)) => format!("{c}/{}", port.protocol),
                            (None, None) => format!("—/{}", port.protocol),
                        };
                        ui.text(mapping)
                            .mono()
                            .text_sm()
                            .text_color(semantic.cyan)
                            .tabular_nums(true);
                        ui.spacer();
                        if let Some(hp) = port.host_port {
                            let addr = format!("{host}:{hp}");
                            if ui
                                .button(cpui::t!("endpoints-open-http"))
                                .outline()
                                .small()
                                .icon(IconName::ExternalLink)
                                .clicked()
                            {
                                ctx.pending_cmds
                                    .push(AppCommand::OpenUrl(format!("http://{addr}")));
                            }
                            if ui
                                .button(cpui::t!("endpoints-open-https"))
                                .ghost()
                                .small()
                                .clicked()
                            {
                                ctx.pending_cmds
                                    .push(AppCommand::OpenUrl(format!("https://{addr}")));
                            }
                            if ui
                                .button("")
                                .ghost()
                                .small()
                                .icon(IconName::Copy)
                                .icon_only()
                                .aria_label(cpui::t!("action-copy"))
                                .tooltip(cpui::t!("action-copy"))
                                .clicked()
                            {
                                ui.copy_text(&addr);
                                ui.toast(cpui::t!("toast-copied")).success();
                            }
                        }
                    });
                }
            }
        });

        // Networks card with Connect / Disconnect.
        let net_count = container.networks.len();
        ui.card().w_fill().p(14).gap(8).children(|ui| {
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(cpui::t!("summary-networks-title")).font_semibold();
                ui.spacer();
                if ui
                    .button(cpui::t!("summary-connect-network"))
                    .outline()
                    .small()
                    .icon(IconName::Link)
                    .clicked()
                {
                    state.detail.connect_network_name.clear();
                    state.detail.connect_aliases.clear();
                    state.detail.connect_ipv4.clear();
                    ui.open_dialog(CONNECT_NETWORK_DIALOG);
                }
            });
            if container.networks.is_empty() {
                ui.text(cpui::t!("summary-none")).text_sm().muted();
            } else {
                for net in &container.networks {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.icon(IconName::Share).size(14).text_color(semantic.cyan);
                        ui.text(net).mono().text_sm();
                        ui.spacer();
                        if ui
                            .button(cpui::t!("action-disconnect"))
                            .ghost()
                            .small()
                            .icon(IconName::Unlink)
                            .clicked()
                        {
                            if net_count <= 1 {
                                state.detail.pending_disconnect = Some(net.clone());
                                ui.open_dialog(DISCONNECT_LAST_DIALOG);
                            } else {
                                ctx.pending_cmds.push(AppCommand::DisconnectNetwork {
                                    session: key.session.clone(),
                                    network: net.clone(),
                                    container: key.id.clone(),
                                });
                            }
                        }
                    });
                }
            }
        });

        // Mounts card.
        ui.card().w_fill().p(14).gap(8).children(|ui| {
            ui.text(cpui::t!("summary-mounts-title")).font_semibold();
            if container.mounts.is_empty() {
                ui.text(cpui::t!("summary-none")).text_sm().muted();
            } else {
                for mount in &container.mounts {
                    ui.text(mount).mono().text_sm().selectable();
                }
            }
        });

        // Env vars card (masked by default with per-row and toggleable global reveal).
        ui.card().w_fill().p(14).gap(8).children(|ui| {
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(cpui::t!("summary-env-title")).font_semibold();
                ui.spacer();
                let toggle_lbl = if state.detail.reveal_all_env {
                    cpui::t!("summary-hide-all")
                } else {
                    cpui::t!("summary-reveal-all")
                };
                if ui
                    .button(toggle_lbl)
                    .ghost()
                    .small()
                    .icon(if state.detail.reveal_all_env {
                        IconName::EyeOff
                    } else {
                        IconName::Eye
                    })
                    .clicked()
                {
                    state.detail.reveal_all_env = !state.detail.reveal_all_env;
                }
            });
            if env_vars.is_empty() {
                ui.text(cpui::t!("summary-none")).text_sm().muted();
            } else {
                for (env_k, env_v) in env_vars {
                    let revealed = state.detail.reveal_all_env
                        || state.detail.revealed_env_keys.contains(&env_k);
                    let display_val = if revealed {
                        env_v.as_str()
                    } else {
                        "••••••••"
                    };
                    let env_row_key = env_k.clone();
                    ui.key(&env_row_key, |ui| {
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            ui.text(&env_k).mono().text_sm().font_semibold().w(220);
                            ui.text(display_val)
                                .mono()
                                .text_sm()
                                .muted()
                                .w(Sizing::FILL)
                                .truncate();
                            if ui
                                .button("")
                                .ghost()
                                .small()
                                .icon(if revealed {
                                    IconName::EyeOff
                                } else {
                                    IconName::Eye
                                })
                                .icon_only()
                                .aria_label(cpui::t!("summary-toggle-secret"))
                                .tooltip(cpui::t!("summary-toggle-secret"))
                                .clicked()
                            {
                                if state.detail.revealed_env_keys.contains(&env_k) {
                                    state.detail.revealed_env_keys.remove(&env_k);
                                } else {
                                    state.detail.revealed_env_keys.insert(env_k);
                                }
                            }
                        });
                    });
                }
            }
        });
    });

    // Connect to network dialog.
    let mut close_connect = false;
    ui.dialog(CONNECT_NETWORK_DIALOG)
        .title(cpui::t!("summary-connect-network"))
        .children(|ui| {
            ui.column().w(420).gap(10).children(|ui| {
                form_row(ui, cpui::t!("nav-networks"), |ui| {
                    ui.text_input(&mut state.detail.connect_network_name)
                        .placeholder("app-net")
                        .mono()
                        .small()
                        .w_fill();
                });
                form_row(ui, cpui::t!("network-connect-aliases"), |ui| {
                    ui.text_input(&mut state.detail.connect_aliases)
                        .placeholder("api, backend")
                        .mono()
                        .small()
                        .w_fill();
                });
                form_row(ui, cpui::t!("network-connect-ipv4"), |ui| {
                    ui.text_input(&mut state.detail.connect_ipv4)
                        .placeholder("172.20.0.10")
                        .mono()
                        .small()
                        .w_fill();
                });
                ui.row().w_fill().gap(8).children(|ui| {
                    ui.spacer();
                    if ui
                        .button(cpui::t!("action-cancel"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        close_connect = true;
                    }
                    if ui
                        .button(cpui::t!("action-connect"))
                        .primary()
                        .small()
                        .disabled(state.detail.connect_network_name.trim().is_empty())
                        .clicked()
                    {
                        let aliases = state
                            .detail
                            .connect_aliases
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .collect();
                        ctx.pending_cmds.push(AppCommand::ConnectNetwork {
                            session: key.session.clone(),
                            options: ConnectNetworkOptions {
                                network: state.detail.connect_network_name.trim().to_owned(),
                                container: key.id.clone(),
                                aliases,
                                ipv4_address: non_empty(&state.detail.connect_ipv4),
                                driver_opts: Default::default(),
                            },
                        });
                        close_connect = true;
                    }
                });
            });
        });
    if close_connect {
        ui.close_dialog(CONNECT_NETWORK_DIALOG);
    }

    // Confirm disconnecting the last network.
    if let Some(last_net) = state.detail.pending_disconnect.clone()
        && ui
            .alert_dialog(
                DISCONNECT_LAST_DIALOG,
                cpui::t!("network-disconnect-last-title"),
            )
            .description(cpui::t!(
                "network-disconnect-last-desc",
                network = last_net.as_str()
            ))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("action-disconnect"))
            .danger()
            .confirmed()
    {
        ctx.pending_cmds.push(AppCommand::DisconnectNetwork {
            session: key.session.clone(),
            network: last_net,
            container: key.id.clone(),
        });
        state.detail.pending_disconnect = None;
    }
}

fn render_stats_tab(
    ui: &mut Ui<'_>,
    key: &ResourceKey,
    _state: &mut ViewsState,
    ctx: &mut ViewContext<'_>,
) {
    let semantic = SemanticColors::palette();
    let samples = ctx
        .snapshot
        .sparklines
        .get(key)
        .map(|h| h.samples())
        .unwrap_or_default();
    let stat = ctx.snapshot.container_stats.get(key);
    let cpu_series: Vec<f32> = samples.iter().map(|s| s.cpu_pct).collect();
    let mem_series: Vec<f32> = samples.iter().map(|s| s.mem_mib).collect();

    if samples.is_empty() && stat.is_none() {
        empty_state(
            ui,
            IconName::Server,
            cpui::t!("stats-empty-title"),
            cpui::t!("stats-empty-sub"),
        );
        return;
    }

    ui.row().w_fill().gap(12).children(|ui| {
        ui.card().w(Sizing::FILL).p(14).gap(8).children(|ui| {
            let cpu_now = stat
                .map(|s| format!("{:.2}%", s.cpu_pct))
                .unwrap_or_else(|| "—".to_owned());
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(cpui::t!("dashboard-col-cpu")).font_semibold();
                ui.spacer();
                ui.text(cpu_now)
                    .mono()
                    .font_bold()
                    .text_color(semantic.cyan)
                    .tabular_nums(true);
            });
            sparkline_values(ui, &cpu_series, semantic.cyan, 360.0, 90.0);
        });

        ui.card().w(Sizing::FILL).p(14).gap(8).children(|ui| {
            let mem_now = stat
                .and_then(|s| s.mem_usage_bytes.map(format_bytes))
                .unwrap_or_else(|| "—".to_owned());
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(cpui::t!("dashboard-col-mem")).font_semibold();
                ui.spacer();
                ui.text(mem_now)
                    .mono()
                    .font_bold()
                    .text_color(semantic.emerald)
                    .tabular_nums(true);
            });
            sparkline_values(ui, &mem_series, semantic.emerald, 360.0, 90.0);
        });
    });

    if let Some(s) = stat {
        let net_io = s
            .net_io_raw
            .clone()
            .or_else(|| match (s.net_rx_bytes, s.net_tx_bytes) {
                (Some(rx), Some(tx)) => {
                    Some(format!("{} / {}", format_bytes(rx), format_bytes(tx)))
                }
                _ => None,
            })
            .unwrap_or_else(|| "—".to_owned());
        let block_io = s
            .block_io_raw
            .clone()
            .or_else(|| match (s.block_read_bytes, s.block_write_bytes) {
                (Some(r), Some(w)) => Some(format!("{} / {}", format_bytes(r), format_bytes(w))),
                _ => None,
            })
            .unwrap_or_else(|| "—".to_owned());
        let pids = s
            .pids
            .map(|p| p.to_string())
            .unwrap_or_else(|| "—".to_owned());

        ui.card().w_fill().p(14).gap(8).children(|ui| {
            kv_row(ui, cpui::t!("stats-net-io"), net_io, true);
            kv_row(ui, cpui::t!("stats-block-io"), block_io, true);
            kv_row(ui, cpui::t!("stats-pids"), pids, true);
        });
    }
}

fn render_inspect_tab(
    ui: &mut Ui<'_>,
    key: &ResourceKey,
    state: &mut ViewsState,
    ctx: &mut ViewContext<'_>,
) {
    if !state.detail.inspect_requested {
        state.detail.inspect_requested = true;
        state.detail.inspect_loading = true;
        ctx.pending_cmds
            .push(AppCommand::FetchContainerInspect(key.clone()));
    }

    ui.card().w_fill().p(12).gap(10).children(|ui| {
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text_input(&mut state.detail.inspect_search)
                .placeholder(cpui::t!("common-search-placeholder"))
                .icon(IconName::Search)
                .small()
                .w(280);
            ui.spacer();
            if ui
                .button(cpui::t!("action-copy"))
                .outline()
                .small()
                .icon(IconName::Copy)
                .disabled(state.detail.inspect_json.is_empty())
                .clicked()
            {
                ui.copy_text(&state.detail.inspect_json);
                ui.toast(cpui::t!("toast-copied")).success();
            }
            if ui
                .button(cpui::t!("action-refresh"))
                .ghost()
                .small()
                .icon(IconName::Refresh)
                .clicked()
            {
                state.detail.inspect_loading = true;
                ctx.pending_cmds
                    .push(AppCommand::FetchContainerInspect(key.clone()));
            }
        });

        if state.detail.inspect_loading {
            ui.text(cpui::t!("common-loading")).text_sm().muted();
        } else if let Some(err) = &state.detail.inspect_error {
            let danger = ui.theme().danger;
            ui.text(err).text_sm().text_color(danger);
        } else {
            let filtered = crate::views::filter_text_lines(
                &state.detail.inspect_json,
                &state.detail.inspect_search,
            );
            let muted_bg = ui.theme().muted;
            ui.scroll()
                .w_fill()
                .h(400)
                .both_axes()
                .p(10)
                .rounded_sm()
                .bg(muted_bg)
                .bordered()
                .children(|ui| {
                    ui.text(if filtered.is_empty() {
                        cpui::t!("common-no-matches").to_string()
                    } else {
                        filtered
                    })
                    .mono()
                    .text_sm()
                    .selectable();
                });
        }
    });
}

fn render_files_tab(
    ui: &mut Ui<'_>,
    key: &ResourceKey,
    is_running: bool,
    state: &mut ViewsState,
    ctx: &mut ViewContext<'_>,
) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let follow_supported = ctx.snapshot.capabilities.supports_cp_follow_link();

    if is_running && !state.detail.files_requested {
        state.detail.files_requested = true;
        state.detail.files_loading = true;
        ctx.pending_cmds.push(AppCommand::ListContainerFiles {
            key: key.clone(),
            path: state.detail.files_path.clone(),
        });
    }

    // Direct path-based Upload / Download panel (works for running, stopped, and distroless containers).
    ui.card().w_fill().p(14).gap(8).children(|ui| {
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(cpui::t!("files-transfer-title")).font_semibold();
            if follow_supported {
                ui.spacer();
                ui.checkbox(
                    &mut state.detail.transfer_follow_link,
                    cpui::t!("files-follow-link"),
                );
                info_tip(
                    ui,
                    "tip-cp-follow-link",
                    "--follow-link",
                    &cpui::t!("files-follow-link-tip").to_string(),
                );
            }
        });

        let show_fallback_banner = !is_running
            || matches!(
                state.detail.files_result,
                Some(FilesBrowseResult::PathTransferOnly(_))
            );
        if show_fallback_banner {
            let reason_text = match state.detail.files_result {
                Some(FilesBrowseResult::PathTransferOnly(UnavailableReason::NoShell)) => {
                    cpui::t!("files-fallback-noshell")
                }
                _ => cpui::t!("files-fallback-stopped"),
            };
            ui.row()
                .w_fill()
                .p(8)
                .gap(8)
                .items_center()
                .rounded_sm()
                .bg(SemanticColors::pill_bg(semantic.amber, is_dark))
                .border(1, semantic.amber)
                .children(|ui| {
                    ui.icon(IconName::Info).size(16).text_color(semantic.amber);
                    ui.text(reason_text).text_sm();
                });
        }

        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text_input(&mut state.detail.transfer_container_path)
                .placeholder("/etc/nginx/nginx.conf")
                .mono()
                .small()
                .w_fill();
            ui.text_input(&mut state.detail.transfer_relative_name)
                .placeholder("nginx.conf")
                .mono()
                .small()
                .w(150);
            if ui
                .button(cpui::t!("files-upload-btn"))
                .outline()
                .small()
                .icon(IconName::Upload)
                .clicked()
            {
                ui.show_file_dialog(
                    UPLOAD_FILE_DIALOG,
                    FileDialog::open_file().title(cpui::t!("files-upload-title").to_string()),
                );
            }
            if ui
                .button(cpui::t!("files-download-btn"))
                .primary()
                .small()
                .icon(IconName::Download)
                .clicked()
            {
                ui.show_file_dialog(
                    DOWNLOAD_DIR_DIALOG,
                    FileDialog::open_folder().title(cpui::t!("files-download-title").to_string()),
                );
            }
        });
    });

    // Directory browser for running containers with a POSIX shell.
    if !is_running {
        return;
    }

    if let Some(FilesBrowseResult::Entries(entries)) = state.detail.files_result.clone() {
        ui.card().w_fill().p(12).gap(8).children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text_input(&mut state.detail.files_path)
                    .mono()
                    .small()
                    .w_fill();
                if ui
                    .button(cpui::t!("action-refresh"))
                    .outline()
                    .small()
                    .icon(IconName::Refresh)
                    .clicked()
                {
                    state.detail.files_loading = true;
                    ctx.pending_cmds.push(AppCommand::ListContainerFiles {
                        key: key.clone(),
                        path: state.detail.files_path.clone(),
                    });
                }
            });

            if let Some(err) = &state.detail.files_error {
                ui.text(err).text_sm().text_color(semantic.rose);
            }

            ui.scroll().w_fill().h(260).children(|ui| {
                let muted_fg = ui.theme().muted_foreground;
                for entry in entries {
                    let entry_key = entry.path.clone();
                    ui.key(&entry_key, |ui| {
                        ui.row()
                            .w_fill()
                            .py(4)
                            .gap(8)
                            .items_center()
                            .children(|ui| {
                                let icon = if entry.is_dir {
                                    IconName::Folder
                                } else if entry.is_symlink {
                                    IconName::Symlink
                                } else {
                                    IconName::File
                                };
                                ui.icon(icon).size(14).text_color(if entry.is_dir {
                                    semantic.cyan
                                } else {
                                    muted_fg
                                });
                                if ui.button(&entry.name).ghost().small().clicked() {
                                    if entry.is_dir {
                                        state.detail.files_path = entry.path.clone();
                                        state.detail.files_loading = true;
                                        ctx.pending_cmds.push(AppCommand::ListContainerFiles {
                                            key: key.clone(),
                                            path: entry.path,
                                        });
                                    } else {
                                        state.detail.transfer_container_path = entry.path.clone();
                                        state.detail.transfer_relative_name = entry.name.clone();
                                        state.detail.preview_loading = true;
                                        ctx.pending_cmds.push(AppCommand::PreviewContainerFile {
                                            key: key.clone(),
                                            path: entry.path,
                                        });
                                    }
                                }
                                ui.spacer();
                                if let Some(size) = entry.size_bytes {
                                    ui.text(format_bytes(size))
                                        .mono()
                                        .text_sm()
                                        .muted()
                                        .tabular_nums(true);
                                }
                            });
                    });
                }
            });
        });
    } else if state.detail.files_loading {
        ui.text(cpui::t!("common-loading")).text_sm().muted();
    } else if let Some(err) = &state.detail.files_error {
        ui.text(err).text_sm().text_color(semantic.rose);
    }

    if let Some(preview_path) = state.detail.preview_path.clone() {
        ui.card().w_fill().p(12).gap(6).children(|ui| {
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(preview_path).mono().font_semibold().text_sm();
                ui.spacer();
                if ui
                    .button(cpui::t!("action-close"))
                    .ghost()
                    .small()
                    .clicked()
                {
                    state.detail.preview_path = None;
                    state.detail.preview_result = None;
                    state.detail.preview_error = None;
                }
            });
            if state.detail.preview_loading {
                ui.text(cpui::t!("common-loading")).text_sm().muted();
            } else if let Some(err) = &state.detail.preview_error {
                ui.text(err).text_sm().text_color(semantic.rose);
            } else if let Some(preview) = &state.detail.preview_result {
                if preview.truncated {
                    ui.text(cpui::t!("files-preview-truncated"))
                        .text_sm()
                        .text_color(semantic.amber);
                }
                let muted_bg = ui.theme().muted;
                ui.scroll()
                    .w_fill()
                    .h(200)
                    .both_axes()
                    .p(8)
                    .rounded_sm()
                    .bg(muted_bg)
                    .bordered()
                    .children(|ui| {
                        ui.text(&preview.content).mono().text_sm().selectable();
                    });
            }
        });
    }
}

fn render_changes_tab(
    ui: &mut Ui<'_>,
    key: &ResourceKey,
    state: &mut ViewsState,
    ctx: &mut ViewContext<'_>,
) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();

    if !state.detail.diff_requested {
        state.detail.diff_requested = true;
        state.detail.diff_loading = true;
        ctx.pending_cmds
            .push(AppCommand::FetchContainerDiff(key.clone()));
    }

    ui.card().w_fill().p(12).gap(8).children(|ui| {
        ui.row().w_fill().items_center().children(|ui| {
            ui.text(cpui::t!("detail-tab-changes")).font_semibold();
            ui.spacer();
            if ui
                .button(cpui::t!("action-refresh"))
                .outline()
                .small()
                .icon(IconName::Refresh)
                .clicked()
            {
                state.detail.diff_loading = true;
                ctx.pending_cmds
                    .push(AppCommand::FetchContainerDiff(key.clone()));
            }
        });

        if state.detail.diff_loading {
            ui.text(cpui::t!("common-loading")).text_sm().muted();
        } else if let Some(err) = &state.detail.diff_error {
            ui.text(err).text_sm().text_color(semantic.rose);
        } else if state.detail.diff_entries.is_empty() {
            empty_state(
                ui,
                IconName::FileDiff,
                cpui::t!("changes-empty-title"),
                cpui::t!("changes-empty-sub"),
            );
        } else {
            for entry in &state.detail.diff_entries {
                let (badge, hue) = match entry.kind {
                    DiffKind::Added => ("A", semantic.emerald),
                    DiffKind::Modified => ("C", semantic.amber),
                    DiffKind::Deleted => ("D", semantic.rose),
                    DiffKind::Unknown => ("?", semantic.slate_muted),
                };
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    badge_pill(
                        ui,
                        badge,
                        SemanticColors::pill_bg(hue, is_dark),
                        SemanticColors::pill_fg(hue, is_dark),
                    );
                    ui.text(&entry.path).mono().text_sm().selectable();
                });
            }
        }
    });
}

fn kv_row(
    ui: &mut Ui<'_>,
    label: impl std::fmt::Display,
    value: impl std::fmt::Display,
    mono: bool,
) {
    ui.row().w_fill().gap(10).items_center().children(|ui| {
        ui.text(label).text_sm().muted().w(140);
        let text = ui.text(value).text_sm().selectable();
        if mono {
            let _ = text.mono();
        }
    });
}

fn extract_env_vars(inspect: Option<&serde_json::Value>) -> Vec<(String, String)> {
    let Some(val) = inspect else {
        return Vec::new();
    };
    let root = val.as_array().and_then(|arr| arr.first()).unwrap_or(val);
    let Some(env_arr) = root
        .pointer("/Config/Env")
        .or_else(|| root.pointer("/config/env"))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    env_arr
        .iter()
        .filter_map(|item| item.as_str())
        .map(|entry| match entry.split_once('=') {
            Some((k, v)) => (k.to_owned(), v.to_owned()),
            None => (entry.to_owned(), String::new()),
        })
        .collect()
}

fn extract_resource_limits(inspect: Option<&serde_json::Value>) -> Vec<(String, String)> {
    let Some(val) = inspect else {
        return Vec::new();
    };
    let root = val.as_array().and_then(|arr| arr.first()).unwrap_or(val);
    let mut out = Vec::new();
    if let Some(mem) = root
        .pointer("/HostConfig/Memory")
        .and_then(|v| v.as_u64())
        .filter(|&m| m > 0)
    {
        out.push((cpui::t!("run-field-memory").to_string(), format_bytes(mem)));
    }
    if let Some(nano_cpus) = root
        .pointer("/HostConfig/NanoCpus")
        .and_then(|v| v.as_u64())
        .filter(|&c| c > 0)
    {
        out.push((
            cpui::t!("run-field-cpus").to_string(),
            format!("{:.2}", nano_cpus as f64 / 1_000_000_000.0),
        ));
    }
    if let Some(restart) = root
        .pointer("/HostConfig/RestartPolicy/Name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        out.push((
            cpui::t!("run-field-restart").to_string(),
            restart.to_owned(),
        ));
    }
    out
}

fn non_empty(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

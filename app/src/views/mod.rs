//! Core resource and platform views for `wslc-gui`: Dashboard, Containers (+ Detail & Dialogs),
//! Images (+ Dialogs), Volumes, Networks, Endpoints, Compose, Activity, Registries,
//! WSL Engine, Disk Usage, and Settings/Updater.

pub mod activity;
pub mod compose;
pub mod container_detail;
pub mod container_dialogs;
pub mod containers;
pub mod dashboard;
pub mod disk_usage;
pub mod endpoints;
pub mod engine;
pub mod image_dialogs;
pub mod images;
pub mod networks;
pub mod registries;
pub mod settings;
pub mod volumes;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use cpui::{Bitmap, IconName, Sizing, Ui};
use wslc_core::{
    AppConfig, AppSnapshot, FilePreview, FilesBrowseResult, RegistryMirror, ResolvedImageRef,
    SavedRunProfile,
};
use wslc_driver::{ContainerState, DiffEntry, RemoteStatus, ResourceKey, SessionTarget};

use crate::state::{AppCommand, LocalizedNotice, NavPage, SessionFilter};
use crate::tasks::TaskManagerState;
use crate::views::activity::ActivityViewState;
use crate::views::compose::ComposeViewState;
use crate::views::container_detail::ContainerDetailState;
use crate::views::container_dialogs::{ImportDockerRunState, RunContainerFormState};
use crate::views::containers::ContainersViewState;
use crate::views::disk_usage::DiskUsageViewState;
use crate::views::engine::EngineViewState;
use crate::views::image_dialogs::{
    BuildImageFormState, ImportImageFormState, PullImageFormState, PushImageFormState,
    SaveImageFormState, TagImageFormState,
};
use crate::views::images::ImagesViewState;
use crate::views::networks::NetworksViewState;
use crate::views::registries::RegistriesViewState;
use crate::views::settings::SettingsViewState;
use crate::views::volumes::VolumesViewState;
use crate::widgets::StatusTone;

/// Shared modal inspect viewer state across Images, Volumes, and Networks.
#[derive(Debug, Clone, Default)]
pub struct InspectModalState {
    pub dialog_key: &'static str,
    pub title: String,
    pub key: Option<ResourceKey>,
    pub loading: bool,
    pub search: String,
    pub content: String,
    pub error: Option<String>,
}

/// Consolidated ephemeral UI state owned by [`crate::shell::WslcGuiApp`] for all
/// core resource and platform views and dialogs.
#[derive(Default)]
pub struct ViewsState {
    pub containers: ContainersViewState,
    pub run_form: RunContainerFormState,
    pub import_docker_run: ImportDockerRunState,
    pub detail: ContainerDetailState,
    pub images: ImagesViewState,
    pub pull_form: PullImageFormState,
    pub build_form: BuildImageFormState,
    pub tag_form: TagImageFormState,
    pub push_form: PushImageFormState,
    pub save_form: SaveImageFormState,
    pub import_image_form: ImportImageFormState,
    pub volumes: VolumesViewState,
    pub networks: NetworksViewState,
    pub compose: ComposeViewState,
    pub activity: ActivityViewState,
    pub registries: RegistriesViewState,
    pub engine: EngineViewState,
    pub disk_usage: DiskUsageViewState,
    pub settings: SettingsViewState,
    pub inspect_modal: InspectModalState,
    pub tasks: TaskManagerState,
    pub pending_config_notice: Option<LocalizedNotice>,
    pub profiles: Vec<SavedRunProfile>,
    pub remote_status: RemoteStatus,
    pub favicon_requested: BTreeSet<String>,
    pub favicon_cache: HashMap<String, Option<Bitmap>>,
}

impl ViewsState {
    /// Applies a loaded favicon byte blob (called from `AppEvent::FaviconLoaded`),
    /// decoding standard PNG and `.ico` payloads.
    pub fn set_favicon(&mut self, url: String, png: Option<Vec<u8>>) {
        let bitmap = png.and_then(|bytes| decode_favicon_bitmap(&bytes));
        self.favicon_cache.insert(url, bitmap);
    }

    /// Updates detail/modal state when inspect JSON completes.
    pub fn apply_container_inspect(&mut self, key: &ResourceKey, result: Result<String, String>) {
        if self.detail.key.as_ref() == Some(key) {
            self.detail.inspect_loading = false;
            match result {
                Ok(raw) => {
                    self.detail.inspect_json = format_json_pretty(&raw);
                    self.detail.inspect_error = None;
                }
                Err(err) => {
                    self.detail.inspect_error = Some(err);
                }
            }
        }
    }

    /// Updates modal inspect viewer for Images, Volumes, or Networks.
    pub fn apply_resource_inspect(&mut self, key: &ResourceKey, result: Result<String, String>) {
        if self.inspect_modal.key.as_ref() == Some(key) {
            self.inspect_modal.loading = false;
            match result {
                Ok(raw) => {
                    self.inspect_modal.content = format_json_pretty(&raw);
                    self.inspect_modal.error = None;
                }
                Err(err) => {
                    self.inspect_modal.error = Some(err);
                }
            }
        }
    }

    /// Updates the container diff listing when `container_diff` completes.
    pub fn apply_container_diff(
        &mut self,
        key: &ResourceKey,
        result: Result<Vec<DiffEntry>, String>,
    ) {
        if self.detail.key.as_ref() == Some(key) {
            self.detail.diff_loading = false;
            match result {
                Ok(entries) => {
                    self.detail.diff_entries = entries;
                    self.detail.diff_error = None;
                }
                Err(err) => {
                    self.detail.diff_error = Some(err);
                }
            }
        }
    }

    /// Updates directory listing state on the Files tab.
    pub fn apply_container_files(
        &mut self,
        key: &ResourceKey,
        path: String,
        result: Result<FilesBrowseResult, String>,
    ) {
        if self.detail.key.as_ref() == Some(key) {
            self.detail.files_loading = false;
            self.detail.files_path = path;
            match result {
                Ok(browse) => {
                    self.detail.files_result = Some(browse);
                    self.detail.files_error = None;
                }
                Err(err) => {
                    self.detail.files_error = Some(err);
                }
            }
        }
    }

    /// Updates read-only text preview on the Files tab.
    pub fn apply_container_file_preview(
        &mut self,
        key: &ResourceKey,
        path: String,
        result: Result<FilePreview, String>,
    ) {
        if self.detail.key.as_ref() == Some(key) {
            self.detail.preview_loading = false;
            self.detail.preview_path = Some(path);
            match result {
                Ok(preview) => {
                    self.detail.preview_result = Some(preview);
                    self.detail.preview_error = None;
                }
                Err(err) => {
                    self.detail.preview_result = None;
                    self.detail.preview_error = Some(err);
                }
            }
        }
    }
}

/// Read-only/command context passed into each view renderer.
pub struct ViewContext<'a> {
    pub snapshot: &'a AppSnapshot,
    pub config: &'a AppConfig,
    pub session_filter: &'a SessionFilter,
    pub pending_cmds: &'a mut Vec<AppCommand>,
    pub navigate_to: &'a mut Option<NavPage>,
}

/// Returns active sessions normalized to [`SessionTarget`], always including `Default`
/// when no explicit session rows are present.
#[must_use]
pub fn active_session_targets(snapshot: &AppSnapshot) -> Vec<SessionTarget> {
    let mut set = BTreeSet::new();
    for info in &snapshot.sessions {
        let state = info.state.trim().to_ascii_lowercase();
        let active = state.is_empty()
            || !matches!(
                state.as_str(),
                "stopped" | "terminated" | "exited" | "dead" | "inactive" | "offline"
            );
        if !active {
            continue;
        }
        let target = if info.is_default
            || info.name.trim().is_empty()
            || info.name.eq_ignore_ascii_case("default")
        {
            SessionTarget::Default
        } else {
            SessionTarget::Named(info.name.trim().to_owned())
        };
        set.insert(target);
    }
    if set.is_empty() {
        set.insert(SessionTarget::Default);
    }
    set.into_iter().collect()
}

/// Returns `true` when session badges/pickers should be visible (>1 active session).
#[must_use]
pub fn show_session_badge(snapshot: &AppSnapshot) -> bool {
    active_session_targets(snapshot).len() > 1
}

/// Default write target derived from the global filter (falling back to `Default`).
#[must_use]
pub fn default_write_session(filter: &SessionFilter, snapshot: &AppSnapshot) -> SessionTarget {
    match filter {
        SessionFilter::Only(target) => target.clone(),
        SessionFilter::AllActive => {
            let active = active_session_targets(snapshot);
            if active.len() == 1 {
                active[0].clone()
            } else {
                SessionTarget::Default
            }
        }
    }
}

/// Returns `true` for protected built-in networks (`bridge`, `host`, `none`).
#[must_use]
pub fn is_builtin_network(name: &str) -> bool {
    wslc_core::is_builtin_network(name)
}

/// Maps a [`ContainerState`] to its semantic [`StatusTone`].
#[must_use]
pub const fn state_tone(state: ContainerState) -> StatusTone {
    match state {
        ContainerState::Running => StatusTone::Running,
        ContainerState::Starting | ContainerState::Restarting | ContainerState::Stopping => {
            StatusTone::Starting
        }
        ContainerState::Paused => StatusTone::Warning,
        ContainerState::Dead | ContainerState::Removing => StatusTone::Error,
        ContainerState::Created | ContainerState::Exited | ContainerState::Unknown => {
            StatusTone::Idle
        }
    }
}

/// Formats byte sizes with binary units (B, KiB, MiB, GiB, TiB).
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Shortens hex/digest container or image IDs to 12 characters.
#[must_use]
pub fn format_short_id(id: &str) -> String {
    let trimmed = id.trim();
    let without_prefix = trimmed.strip_prefix("sha256:").unwrap_or(trimmed);
    without_prefix.chars().take(12).collect()
}

/// Formats an optional RFC3339 timestamp compactly (`YYYY-MM-DD HH:MM`).
#[must_use]
pub fn format_created(ts: Option<impl std::fmt::Display>) -> String {
    match ts {
        Some(val) => {
            let s = val.to_string();
            if s.len() >= 16 {
                s[..16].replace('T', " ")
            } else {
                s
            }
        }
        None => "—".to_owned(),
    }
}

/// Computes the client-side registry mirror rewrite preview for an image reference.
#[must_use]
pub fn resolve_mirror_preview(
    image: &str,
    config: &AppConfig,
    bypass_mirror: bool,
) -> ResolvedImageRef {
    if bypass_mirror {
        ResolvedImageRef {
            original: image.to_owned(),
            resolved: image.to_owned(),
            rewritten: false,
        }
    } else {
        RegistryMirror::rewrite_image_ref(image, config.registry_mirror.as_deref())
    }
}

/// Parses newline-separated `KEY=VALUE` entries, skipping blanks.
#[must_use]
pub fn parse_kv_lines(input: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in input.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        match line.split_once('=') {
            Some((k, v)) => out.push((k.trim().to_owned(), v.trim().to_owned())),
            None => out.push((line.to_owned(), String::new())),
        }
    }
    out
}

/// Parses newline-separated `KEY=VALUE` entries into a sorted map.
#[must_use]
pub fn parse_kv_map(input: &str) -> BTreeMap<String, String> {
    parse_kv_lines(input).into_iter().collect()
}

/// Parses newline-separated non-empty trimmed entries.
#[must_use]
pub fn parse_non_empty_lines(input: &str) -> Vec<String> {
    input
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Decodes a PNG or Windows `.ico` (PNG-framed or 32/24-bit uncompressed DIB BMP)
/// payload into a [`Bitmap`].
#[must_use]
pub fn decode_favicon_bitmap(bytes: &[u8]) -> Option<Bitmap> {
    if let Ok(bitmap) = Bitmap::from_png(bytes) {
        return Some(bitmap);
    }
    decode_ico_bitmap(bytes)
}

fn decode_ico_bitmap(bytes: &[u8]) -> Option<Bitmap> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

    if bytes.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let icon_type = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
    if reserved != 0 || icon_type != 1 || count == 0 {
        return None;
    }
    let dir_end = 6usize.checked_add(count.checked_mul(16)?)?;
    if dir_end > bytes.len() {
        return None;
    }

    struct IcoEntry {
        width: u32,
        height: u32,
        bpp: u16,
        offset: usize,
        size: usize,
    }

    let mut entries = Vec::with_capacity(count);
    for idx in 0..count {
        let off = 6 + idx * 16;
        let width = if bytes[off] == 0 {
            256
        } else {
            u32::from(bytes[off])
        };
        let height = if bytes[off + 1] == 0 {
            256
        } else {
            u32::from(bytes[off + 1])
        };
        let bpp = u16::from_le_bytes([bytes[off + 6], bytes[off + 7]]);
        let size = u32::from_le_bytes([
            bytes[off + 8],
            bytes[off + 9],
            bytes[off + 10],
            bytes[off + 11],
        ]) as usize;
        let offset = u32::from_le_bytes([
            bytes[off + 12],
            bytes[off + 13],
            bytes[off + 14],
            bytes[off + 15],
        ]) as usize;
        if size > 0
            && offset
                .checked_add(size)
                .is_some_and(|end| end <= bytes.len())
        {
            entries.push(IcoEntry {
                width,
                height,
                bpp,
                offset,
                size,
            });
        }
    }

    // Prefer highest bit depth and icon sizes closest to 32px.
    entries.sort_by_key(|e| {
        (
            std::cmp::Reverse(e.bpp),
            e.width.abs_diff(32) + e.height.abs_diff(32),
        )
    });

    for entry in entries {
        let payload = &bytes[entry.offset..entry.offset + entry.size];
        if payload.starts_with(PNG_SIG)
            && let Ok(bitmap) = Bitmap::from_png(payload)
        {
            return Some(bitmap);
        }
        if let Some(bitmap) = decode_ico_dib(payload, entry.height) {
            return Some(bitmap);
        }
    }
    None
}

fn decode_ico_dib(payload: &[u8], entry_height: u32) -> Option<Bitmap> {
    if payload.len() < 40 {
        return None;
    }
    let header_size = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    if header_size < 40 || header_size > payload.len() {
        return None;
    }
    let bmp_w = i32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let bmp_h_raw = i32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
    let bit_count = u16::from_le_bytes([payload[14], payload[15]]);
    let compression = u32::from_le_bytes([payload[16], payload[17], payload[18], payload[19]]);

    if bmp_w <= 0 || bmp_h_raw == 0 || compression != 0 || (bit_count != 32 && bit_count != 24) {
        return None;
    }

    let width = bmp_w as u32;
    let top_down = bmp_h_raw < 0;
    let abs_h = bmp_h_raw.unsigned_abs();
    let height = if abs_h >= 2 {
        abs_h / 2
    } else if abs_h == entry_height {
        abs_h
    } else {
        return None;
    };
    if width == 0 || height == 0 || width > 512 || height > 512 {
        return None;
    }

    let w_usize = width as usize;
    let h_usize = height as usize;
    let color_row_stride = (w_usize.checked_mul(usize::from(bit_count))?).div_ceil(32) * 4;
    let color_bytes = color_row_stride.checked_mul(h_usize)?;
    let color_end = header_size.checked_add(color_bytes)?;
    if color_end > payload.len() {
        return None;
    }
    let color_data = &payload[header_size..color_end];

    let and_row_stride = w_usize.div_ceil(32) * 4;
    let and_bytes = and_row_stride.checked_mul(h_usize)?;
    let and_mask = color_end
        .checked_add(and_bytes)
        .filter(|&end| end <= payload.len())
        .map(|end| &payload[color_end..end]);

    let mut rgba = vec![0u8; w_usize.checked_mul(h_usize)?.checked_mul(4)?];
    let mut all_alpha_zero = true;
    for y in 0..h_usize {
        let src_y = if top_down { y } else { h_usize - 1 - y };
        let row = &color_data[src_y * color_row_stride..];
        for x in 0..w_usize {
            let dst = (y * w_usize + x) * 4;
            if bit_count == 32 {
                let src = x * 4;
                rgba[dst] = row[src + 2];
                rgba[dst + 1] = row[src + 1];
                rgba[dst + 2] = row[src];
                let alpha = row[src + 3];
                if alpha != 0 {
                    all_alpha_zero = false;
                }
                rgba[dst + 3] = alpha;
            } else {
                let src = x * 3;
                rgba[dst] = row[src + 2];
                rgba[dst + 1] = row[src + 1];
                rgba[dst + 2] = row[src];
                rgba[dst + 3] = 255;
            }
        }
    }

    if bit_count == 24 || all_alpha_zero {
        if let Some(mask) = and_mask {
            for y in 0..h_usize {
                let src_y = if top_down { y } else { h_usize - 1 - y };
                let mask_row = &mask[src_y * and_row_stride..];
                for x in 0..w_usize {
                    let bit = (mask_row[x / 8] >> (7 - (x % 8))) & 1;
                    let dst = (y * w_usize + x) * 4;
                    rgba[dst + 3] = if bit == 1 { 0 } else { 255 };
                }
            }
        } else if bit_count == 32 && all_alpha_zero {
            for px in rgba.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        }
    }

    Bitmap::from_rgba(width, height, rgba)
}

/// Pretty-formats JSON text when possible (stripping any leading localized `wslc.exe`
/// copyright banner first); returns raw input verbatim otherwise.
#[must_use]
pub fn format_json_pretty(raw: &str) -> String {
    let stripped = wslc_driver::strip_banner(raw).trim();
    let candidate = if stripped.is_empty() { raw } else { stripped };
    serde_json::from_str::<serde_json::Value>(candidate)
        .ok()
        .and_then(|val| serde_json::to_string_pretty(&val).ok())
        .unwrap_or_else(|| raw.to_owned())
}

/// Renders a session selector only when more than one active session exists.
pub fn session_picker_row(ui: &mut Ui<'_>, snapshot: &AppSnapshot, selected: &mut SessionTarget) {
    let sessions = active_session_targets(snapshot);
    if sessions.len() <= 1 {
        return;
    }
    let options: Vec<(SessionTarget, String)> = sessions
        .into_iter()
        .map(|s| {
            let label = s.display_name().to_owned();
            (s, label)
        })
        .collect();
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        ui.text(cpui::t!("session-filter-label"))
            .text_sm()
            .font_medium()
            .w(110);
        ui.select(selected, &options).small().w(200);
    });
}

/// Renders a reusable searchable JSON inspect modal dialog.
pub fn render_inspect_modal(ui: &mut Ui<'_>, state: &mut InspectModalState) {
    const DIALOG_ID: &str = "resource-inspect-modal";
    let mut should_close = false;
    let title = if state.title.is_empty() {
        cpui::t!("action-inspect").to_string()
    } else {
        state.title.clone()
    };

    ui.dialog(DIALOG_ID).title(title).children(|ui| {
        ui.column().w_fill().gap(10).children(|ui| {
            if state.loading {
                ui.text(cpui::t!("common-loading")).text_sm().muted();
            } else if let Some(err) = &state.error {
                let danger = ui.theme().danger;
                ui.text(err).text_sm().text_color(danger);
            } else {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text_input(&mut state.search)
                        .placeholder(cpui::t!("common-search-placeholder"))
                        .small()
                        .w_fill();
                    if ui
                        .button(cpui::t!("action-copy"))
                        .outline()
                        .small()
                        .icon(IconName::Copy)
                        .clicked()
                    {
                        ui.copy_text(&state.content);
                        ui.toast(cpui::t!("toast-copied")).success();
                    }
                });

                let filtered = filter_text_lines(&state.content, &state.search);
                let muted_bg = ui.theme().muted;
                ui.scroll()
                    .w_fill()
                    .h(320)
                    .both_axes()
                    .scrollbar_gutter()
                    .p(10)
                    .rounded_sm()
                    .bg(muted_bg)
                    .bordered()
                    .children(|ui| {
                        let display = if filtered.is_empty() {
                            cpui::t!("common-no-matches").to_string()
                        } else {
                            filtered
                        };
                        ui.text(display).mono().text_sm().selectable();
                    });
            }

            ui.row().w_fill().children(|ui| {
                ui.spacer();
                if ui
                    .button(cpui::t!("action-close"))
                    .outline()
                    .small()
                    .clicked()
                {
                    should_close = true;
                }
            });
        });
    });

    if should_close {
        ui.close_dialog(DIALOG_ID);
    }
}

/// Filters multi-line text case-insensitively when `query` is non-empty.
#[must_use]
pub fn filter_text_lines(content: &str, query: &str) -> String {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return content.to_owned();
    }
    content
        .lines()
        .filter(|line| line.to_ascii_lowercase().contains(&needle))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Opens the shared inspect modal dialog for a resource.
pub fn open_inspect_modal(
    ui: &mut Ui<'_>,
    state: &mut InspectModalState,
    title: String,
    key: ResourceKey,
) {
    state.dialog_key = "resource-inspect-modal";
    state.title = title;
    state.key = Some(key);
    state.loading = true;
    state.search.clear();
    state.content.clear();
    state.error = None;
    ui.open_dialog("resource-inspect-modal");
}

/// Renders a labeled form row with fixed label width and flexible control slot.
pub fn form_row(ui: &mut Ui<'_>, label: impl std::fmt::Display, control: impl FnOnce(&mut Ui<'_>)) {
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        ui.text(label).text_sm().font_medium().w(128);
        ui.row()
            .w(Sizing::FILL)
            .gap(6)
            .items_center()
            .children(control);
    });
}

/// Renders the full client-side registry mirror preview (wrapping without truncation,
/// selectable, with one-click copy) and places the "Bypass mirror" toggle cleanly below it.
pub fn render_mirror_preview_block(
    ui: &mut Ui<'_>,
    image: &str,
    config: &AppConfig,
    bypass_mirror: &mut bool,
) {
    if image.trim().is_empty() || config.registry_mirror.is_none() {
        return;
    }

    let semantic = crate::theme::SemanticColors::palette();
    let theme = ui.theme();
    let preview = resolve_mirror_preview(image, config, *bypass_mirror);
    let preview_fg = if preview.rewritten {
        semantic.cyan
    } else {
        theme.muted_foreground
    };
    let box_border = if preview.rewritten {
        semantic.cyan.alpha(0.35)
    } else {
        theme.border
    };

    ui.column().w_fill().gap(6).children(|ui| {
        ui.row().w_fill().gap(8).items_start().children(|ui| {
            ui.text(cpui::t!("mirror-resolved-preview"))
                .text_sm()
                .muted()
                .w(128);
            ui.row()
                .w(Sizing::FILL)
                .px(8)
                .py(6)
                .gap(6)
                .items_start()
                .rounded_sm()
                .bg(theme.muted)
                .border(1, box_border)
                .children(|ui| {
                    ui.text(&preview.resolved)
                        .mono()
                        .text_sm()
                        .text_color(preview_fg)
                        .w_fill()
                        .selectable();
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
                        ui.copy_text(&preview.resolved);
                        ui.toast(cpui::t!("toast-copied")).success();
                    }
                });
        });

        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.row().w(128).children(|_| {});
            ui.checkbox(bypass_mirror, cpui::t!("mirror-bypass"));
        });
    });
}

/// Full-width stacked variant of [`render_mirror_preview_block`] for top-aligned forms
/// (such as the Run Container slide-over sheet) so the preview aligns cleanly without a
/// side-label indent.
pub fn render_mirror_preview_stacked(
    ui: &mut Ui<'_>,
    image: &str,
    config: &AppConfig,
    bypass_mirror: &mut bool,
) {
    if image.trim().is_empty() || config.registry_mirror.is_none() {
        return;
    }

    let semantic = crate::theme::SemanticColors::palette();
    let theme = ui.theme();
    let preview = resolve_mirror_preview(image, config, *bypass_mirror);
    let preview_fg = if preview.rewritten {
        semantic.cyan
    } else {
        theme.muted_foreground
    };
    let box_border = if preview.rewritten {
        semantic.cyan.alpha(0.35)
    } else {
        theme.border
    };

    ui.column().w_fill().gap(6).children(|ui| {
        ui.text(cpui::t!("mirror-resolved-preview"))
            .text_sm()
            .muted();
        ui.row()
            .w_fill()
            .px(8)
            .py(6)
            .gap(6)
            .items_start()
            .rounded_sm()
            .bg(theme.muted)
            .border(1, box_border)
            .children(|ui| {
                ui.text(&preview.resolved)
                    .mono()
                    .text_sm()
                    .text_color(preview_fg)
                    .w_fill()
                    .selectable();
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
                    ui.copy_text(&preview.resolved);
                    ui.toast(cpui::t!("toast-copied")).success();
                }
            });
        ui.checkbox(bypass_mirror, cpui::t!("mirror-bypass"));
    });
}

use std::collections::BTreeSet;

use cpui::{IconName, Sizing, Ui};
use wslc_core::{AppSnapshot, DiskUsageReport, ReclaimCategory, ReclaimRequest};
use wslc_driver::{SessionTarget, is_remote_volume};

use crate::state::AppCommand;
use crate::theme::SemanticColors;
use crate::views::{
    ViewContext, ViewsState, active_session_targets, default_write_session, format_bytes,
    format_short_id,
};
use crate::widgets::{badge_pill, empty_state};

const RECLAIM_CONFIRM_DIALOG: &str = "disk-usage-reclaim-confirm";

/// Ephemeral UI state for the Disk Usage view.
#[derive(Debug, Clone, Default)]
pub struct DiskUsageViewState {
    pub report: Option<DiskUsageReport>,
    pub loading: bool,
    pub error: Option<String>,
    pub auto_requested: bool,
    pub include_all_images: bool,
    pub include_all_volumes: bool,
    pub pending_reclaim: Option<ReclaimCategory>,
}

/// Returns active sessions from `snapshot` for refreshing disk usage after a reclaim,
/// falling back to `reclaimed` if no active session is currently reported.
#[must_use]
pub fn reclaim_refresh_sessions(
    snapshot: &AppSnapshot,
    reclaimed: &SessionTarget,
) -> Vec<SessionTarget> {
    let mut set = BTreeSet::new();
    for info in &snapshot.sessions {
        let lower = info.state.trim().to_ascii_lowercase();
        let active = lower.is_empty()
            || !matches!(
                lower.as_str(),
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
        vec![reclaimed.clone()]
    } else {
        set.into_iter().collect()
    }
}

/// Renders the Disk Usage & Cleanup Center view with honest Exact vs Partial/Unknown
/// reporting, Largest/Dangling Images, Confirmed-Unused Volumes, per-category Prune,
/// and Reclaim All with `wslcr_*` protection notice.
pub fn render_disk_usage(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();

    let has_active_session = ctx.snapshot.sessions.iter().any(|s| {
        let lower = s.state.trim().to_ascii_lowercase();
        !matches!(
            lower.as_str(),
            "stopped" | "terminated" | "exited" | "dead" | "inactive" | "offline"
        )
    });

    if !state.disk_usage.auto_requested && !state.disk_usage.loading && has_active_session {
        state.disk_usage.auto_requested = true;
        state.disk_usage.loading = true;
        let sessions = active_session_targets(ctx.snapshot);
        ctx.pending_cmds
            .push(AppCommand::AnalyzeDiskUsage { sessions });
    }

    // Header + actions.
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.column().w(Sizing::FILL).gap(4).children(|ui| {
            ui.heading(cpui::t!("nav-disk-usage"));
            ui.text(cpui::t!("disk-usage-subtitle")).muted().text_sm();
        });
        if ui
            .button(cpui::t!("action-refresh"))
            .outline()
            .small()
            .icon(IconName::Refresh)
            .disabled(state.disk_usage.loading)
            .clicked()
        {
            state.disk_usage.loading = true;
            state.disk_usage.error = None;
            let sessions = active_session_targets(ctx.snapshot);
            ctx.pending_cmds
                .push(AppCommand::AnalyzeDiskUsage { sessions });
        }
        if ui
            .button(cpui::t!("disk-reclaim-all-btn"))
            .danger()
            .small()
            .icon(IconName::Trash)
            .disabled(state.disk_usage.loading)
            .clicked()
        {
            state.disk_usage.include_all_images = false;
            state.disk_usage.include_all_volumes = false;
            state.disk_usage.pending_reclaim = Some(ReclaimCategory::All {
                include_all_images: false,
                include_all_volumes: false,
            });
            ui.open_dialog(RECLAIM_CONFIRM_DIALOG);
        }
    });

    if state.disk_usage.loading && state.disk_usage.report.is_none() {
        ui.row().gap(8).items_center().children(|ui| {
            ui.spinner();
            ui.text(cpui::t!("common-loading")).text_sm().muted();
        });
        return;
    }

    if let Some(err) = &state.disk_usage.error {
        let danger = ui.theme().danger;
        ui.text(err).text_sm().text_color(danger);
    }

    let Some(report) = state.disk_usage.report.clone() else {
        empty_state(
            ui,
            IconName::Database,
            cpui::t!("disk-usage-empty-title"),
            cpui::t!("disk-usage-empty-sub"),
        );
        return;
    };

    // Summary cards.
    let any_image_size = report.images.iter().any(|img| img.size_bytes.is_some());
    let any_container_size = report.containers.iter().any(|c| c.size_bytes.is_some());
    let (img_value, img_badge, img_color) = summarize_bytes_total(
        report.total_image_bytes,
        report.image_sizes_exact,
        any_image_size,
        semantic,
    );
    let (ctr_value, ctr_badge, ctr_color) = summarize_bytes_total(
        report.total_container_writable_bytes,
        report.container_sizes_exact,
        any_container_size,
        semantic,
    );
    ui.row().w_fill().gap(12).children(|ui| {
        summary_card(
            ui,
            cpui::t!("nav-images"),
            img_value,
            img_badge,
            img_color,
            is_dark,
        );
        summary_card(
            ui,
            cpui::t!("nav-containers"),
            ctr_value,
            ctr_badge,
            ctr_color,
            is_dark,
        );
        let (vol_value, vol_badge, vol_color) = match report.total_volume_bytes {
            Some(bytes) if report.volume_sizes_exact => (
                format_bytes(bytes),
                cpui::t!("disk-precision-exact").to_string(),
                semantic.emerald,
            ),
            Some(bytes) => (
                format_bytes(bytes),
                cpui::t!("disk-precision-partial").to_string(),
                semantic.amber,
            ),
            None => (
                cpui::t!("volumes-usage-unknown").to_string(),
                cpui::t!("disk-precision-unknown").to_string(),
                semantic.amber,
            ),
        };
        summary_card(
            ui,
            cpui::t!("nav-volumes"),
            vol_value,
            vol_badge,
            vol_color,
            is_dark,
        );
    });

    if report.has_unknown_usage {
        ui.row()
            .w_fill()
            .p(10)
            .gap(8)
            .items_center()
            .rounded_sm()
            .bg(SemanticColors::pill_bg(semantic.amber, is_dark))
            .border(1, semantic.amber)
            .children(|ui| {
                ui.icon(IconName::Warning)
                    .size(16)
                    .text_color(semantic.amber);
                ui.text(cpui::t!("disk-unknown-warning")).text_sm();
            });
    }

    // Largest Images table.
    ui.card().w_fill().p(14).gap(8).children(|ui| {
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(cpui::t!("disk-largest-images-title"))
                .font_semibold();
            ui.spacer();
            if ui
                .button(cpui::t!("disk-prune-images-btn"))
                .outline()
                .small()
                .icon(IconName::Trash)
                .clicked()
            {
                state.disk_usage.pending_reclaim =
                    Some(ReclaimCategory::Images { include_all: false });
                ui.open_dialog(RECLAIM_CONFIRM_DIALOG);
            }
        });
        if report.largest_images.is_empty() {
            ui.text(cpui::t!("disk-none")).text_sm().muted();
        } else {
            for img in &report.largest_images {
                let label = img
                    .repo_tags
                    .first()
                    .cloned()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format_short_id(&img.id));
                let size_txt = img
                    .size_bytes
                    .map(format_bytes)
                    .unwrap_or_else(|| cpui::t!("volumes-usage-unknown").to_string());
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(label).mono().text_sm().w(Sizing::FILL).truncate();
                    ui.text(size_txt).mono().text_sm().muted();
                });
            }
        }
    });

    // Dangling Images table.
    ui.card().w_fill().p(14).gap(8).children(|ui| {
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(cpui::t!("disk-dangling-images-title"))
                .font_semibold();
            badge_pill(
                ui,
                report.dangling_images.len().to_string(),
                ui.theme().muted,
                ui.theme().muted_foreground,
            );
            ui.spacer();
            if ui
                .button(cpui::t!("disk-prune-dangling-btn"))
                .outline()
                .small()
                .icon(IconName::Trash)
                .clicked()
            {
                state.disk_usage.pending_reclaim =
                    Some(ReclaimCategory::Images { include_all: false });
                ui.open_dialog(RECLAIM_CONFIRM_DIALOG);
            }
        });
        if report.dangling_images.is_empty() {
            ui.text(cpui::t!("disk-none")).text_sm().muted();
        } else {
            for img in &report.dangling_images {
                let size_txt = img
                    .size_bytes
                    .map(format_bytes)
                    .unwrap_or_else(|| cpui::t!("volumes-usage-unknown").to_string());
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(format_short_id(&img.id))
                        .mono()
                        .text_sm()
                        .w(Sizing::FILL);
                    ui.text(size_txt).mono().text_sm().muted();
                });
            }
        }
    });

    // Confirmed-Unused Volumes table.
    ui.card().w_fill().p(14).gap(8).children(|ui| {
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(cpui::t!("disk-unused-volumes-title"))
                .font_semibold();
            badge_pill(
                ui,
                report.confirmed_unused_volumes.len().to_string(),
                ui.theme().muted,
                ui.theme().muted_foreground,
            );
            ui.spacer();
            if ui
                .button(cpui::t!("disk-prune-volumes-btn"))
                .outline()
                .small()
                .icon(IconName::Trash)
                .clicked()
            {
                state.disk_usage.pending_reclaim =
                    Some(ReclaimCategory::Volumes { include_all: false });
                ui.open_dialog(RECLAIM_CONFIRM_DIALOG);
            }
        });
        if report.confirmed_unused_volumes.is_empty() {
            ui.text(cpui::t!("disk-none")).text_sm().muted();
        } else {
            for vol in &report.confirmed_unused_volumes {
                let remote = vol.is_remote_nfs || is_remote_volume(&vol.name);
                let size_txt = vol
                    .size_bytes
                    .map(format_bytes)
                    .unwrap_or_else(|| cpui::t!("volumes-usage-unknown").to_string());
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(&vol.name).mono().text_sm().truncate();
                    if remote {
                        badge_pill(
                            ui,
                            cpui::t!("volumes-nfs-badge"),
                            SemanticColors::pill_bg(semantic.violet, is_dark),
                            SemanticColors::pill_fg(semantic.violet, is_dark),
                        );
                    }
                    ui.spacer();
                    ui.text(size_txt).mono().text_sm().muted();
                });
            }
        }
    });

    // Unknown Usage Volumes (explicitly NOT marked unused!).
    if !report.unknown_volumes.is_empty() {
        ui.card().w_fill().p(14).gap(8).children(|ui| {
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.text(cpui::t!("disk-unknown-volumes-title"))
                    .font_semibold();
                badge_pill(
                    ui,
                    report.unknown_volumes.len().to_string(),
                    SemanticColors::pill_bg(semantic.amber, is_dark),
                    SemanticColors::pill_fg(semantic.amber, is_dark),
                );
            });
            for vol in &report.unknown_volumes {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(&vol.name).mono().text_sm();
                    if vol.is_remote_nfs || is_remote_volume(&vol.name) {
                        badge_pill(
                            ui,
                            cpui::t!("volumes-nfs-badge"),
                            SemanticColors::pill_bg(semantic.violet, is_dark),
                            SemanticColors::pill_fg(semantic.violet, is_dark),
                        );
                    }
                    ui.spacer();
                    ui.text(cpui::t!("volumes-usage-unknown"))
                        .text_sm()
                        .text_color(semantic.amber);
                });
            }
        });
    }

    // Reclaim / Prune confirm dialog.
    if let Some(cat) = state.disk_usage.pending_reclaim.clone() {
        let is_all = matches!(cat, ReclaimCategory::All { .. });
        let reclaim_session = default_write_session(ctx.session_filter, ctx.snapshot);
        let mut close_dlg = false;
        ui.dialog(RECLAIM_CONFIRM_DIALOG)
            .title(cpui::t!("disk-reclaim-confirm-title"))
            .children(|ui| {
                ui.column().w(440).gap(12).children(|ui| {
                    ui.text(cpui::t!(
                        "disk-reclaim-confirm-desc",
                        session = reclaim_session.display_name()
                    ))
                    .text_sm()
                    .muted();
                    ui.row().gap(6).items_center().children(|ui| {
                        ui.text(cpui::t!("session-filter-label"))
                            .text_sm()
                            .font_medium();
                        badge_pill(
                            ui,
                            reclaim_session.display_name(),
                            ui.theme().muted,
                            ui.theme().muted_foreground,
                        );
                    });
                    if is_all {
                        ui.checkbox(
                            &mut state.disk_usage.include_all_images,
                            cpui::t!("disk-reclaim-all-images"),
                        );
                        ui.checkbox(
                            &mut state.disk_usage.include_all_volumes,
                            cpui::t!("disk-reclaim-all-volumes"),
                        );
                    }
                    ui.text(cpui::t!("disk-wslcr-protection-note"))
                        .text_sm()
                        .text_color(semantic.violet);
                    ui.row().w_fill().gap(8).children(|ui| {
                        ui.spacer();
                        if ui
                            .button(cpui::t!("action-cancel"))
                            .outline()
                            .small()
                            .clicked()
                        {
                            state.disk_usage.pending_reclaim = None;
                            close_dlg = true;
                        }
                        if ui
                            .button(cpui::t!("action-prune"))
                            .danger()
                            .small()
                            .icon(IconName::Trash)
                            .clicked()
                        {
                            let final_cat = if is_all {
                                ReclaimCategory::All {
                                    include_all_images: state.disk_usage.include_all_images,
                                    include_all_volumes: state.disk_usage.include_all_volumes,
                                }
                            } else {
                                cat
                            };
                            state.disk_usage.loading = true;
                            ctx.pending_cmds
                                .push(AppCommand::ReclaimDiskUsage(ReclaimRequest {
                                    session: reclaim_session,
                                    category: final_cat,
                                    force: true,
                                }));
                            state.disk_usage.pending_reclaim = None;
                            close_dlg = true;
                        }
                    });
                });
            });
        if close_dlg {
            ui.close_dialog(RECLAIM_CONFIRM_DIALOG);
        } else if ui.dialog_dismissed(RECLAIM_CONFIRM_DIALOG) {
            state.disk_usage.pending_reclaim = None;
        }
    }
}

fn summarize_bytes_total(
    total_bytes: u64,
    exact: bool,
    any_known: bool,
    semantic: SemanticColors,
) -> (String, String, cpui::Color) {
    if exact {
        (
            format_bytes(total_bytes),
            cpui::t!("disk-precision-exact").to_string(),
            semantic.emerald,
        )
    } else if any_known {
        (
            format_bytes(total_bytes),
            cpui::t!("disk-precision-partial").to_string(),
            semantic.amber,
        )
    } else {
        (
            cpui::t!("volumes-usage-unknown").to_string(),
            cpui::t!("disk-precision-unknown").to_string(),
            semantic.amber,
        )
    }
}

fn summary_card(
    ui: &mut Ui<'_>,
    title: impl std::fmt::Display,
    value: String,
    badge: impl std::fmt::Display,
    color: cpui::Color,
    is_dark: bool,
) {
    ui.card().w(Sizing::FILL).p(14).gap(6).children(|ui| {
        ui.text(title).text_sm().muted();
        ui.text(value).font_bold().mono();
        badge_pill(
            ui,
            badge,
            SemanticColors::pill_bg(color, is_dark),
            SemanticColors::pill_fg(color, is_dark),
        );
    });
}

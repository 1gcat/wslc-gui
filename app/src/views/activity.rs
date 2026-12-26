use chrono::{DateTime, Local, TimeZone, Utc};
use cpui::{IconName, Sizing, Ui};
use wslc_core::{ActivityCategory, ActivityEntry};

use crate::state::AppCommand;
use crate::theme::SemanticColors;
use crate::views::{ViewContext, ViewsState, show_session_badge};
use crate::widgets::{StatusTone, badge_pill, empty_state, status_dot};

const CLEAR_ACTIVITY_DIALOG: &str = "clear-activity-confirm";

/// Ephemeral UI state for the Activity view.
#[derive(Debug, Clone, Default)]
pub struct ActivityViewState {
    pub category: ActivityCategory,
    pub search: String,
    pub paused: bool,
    pub frozen_entries: Vec<ActivityEntry>,
}

/// Renders the sanitized Activity event stream view with live/polling indicator,
/// category filter chips, search, Pause/Resume snapshot freeze, and Clear confirmation.
pub fn render_activity(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let show_session = show_session_badge(ctx.snapshot);
    let live_stream = ctx.snapshot.capabilities.supports_events_json();

    // Header + connection badge + controls.
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.column().w(Sizing::FILL).gap(4).children(|ui| {
            ui.row().gap(8).items_center().children(|ui| {
                ui.heading(cpui::t!("nav-activity"));
                if state.activity.paused {
                    badge_pill(
                        ui,
                        cpui::t!("activity-paused-badge"),
                        SemanticColors::pill_bg(semantic.amber, is_dark),
                        SemanticColors::pill_fg(semantic.amber, is_dark),
                    );
                } else {
                    let (tone, text, color) = if live_stream {
                        (
                            StatusTone::Running,
                            cpui::t!("activity-status-live"),
                            semantic.emerald,
                        )
                    } else {
                        (
                            StatusTone::Warning,
                            cpui::t!("activity-status-polling"),
                            semantic.amber,
                        )
                    };
                    ui.row()
                        .px(8)
                        .py(2)
                        .gap(6)
                        .rounded_full()
                        .bg(SemanticColors::pill_bg(color, is_dark))
                        .items_center()
                        .children(|ui| {
                            status_dot(ui, tone);
                            ui.text(text)
                                .text_sm()
                                .font_medium()
                                .text_color(SemanticColors::pill_fg(color, is_dark));
                        });
                }
            });
            ui.text(cpui::t!("activity-subtitle")).muted().text_sm();
        });

        let pause_label = if state.activity.paused {
            cpui::t!("activity-action-resume")
        } else {
            cpui::t!("activity-action-pause")
        };
        let pause_icon = if state.activity.paused {
            IconName::Play
        } else {
            IconName::Pause
        };
        if ui
            .button(pause_label)
            .outline()
            .small()
            .icon(pause_icon)
            .clicked()
        {
            if state.activity.paused {
                state.activity.paused = false;
                state.activity.frozen_entries.clear();
            } else {
                state.activity.frozen_entries = ctx.snapshot.activity.clone();
                state.activity.paused = true;
            }
        }
        if ui
            .button(cpui::t!("action-clear"))
            .outline()
            .small()
            .icon(IconName::Trash)
            .clicked()
        {
            ui.open_dialog(CLEAR_ACTIVITY_DIALOG);
        }
    });

    // Category filter chips + search box.
    ui.row().w_fill().gap(10).items_center().children(|ui| {
        ui.segmented(&mut state.activity.category)
            .small()
            .children(|group| {
                group.item(ActivityCategory::All, cpui::t!("activity-cat-all"));
                group.item(ActivityCategory::Engine, cpui::t!("activity-cat-engine"));
                group.item(
                    ActivityCategory::Container,
                    cpui::t!("activity-cat-container"),
                );
                group.item(ActivityCategory::Network, cpui::t!("activity-cat-network"));
                group.item(ActivityCategory::Image, cpui::t!("activity-cat-image"));
                group.item(ActivityCategory::Volume, cpui::t!("activity-cat-volume"));
            });
        ui.spacer();
        ui.text_input(&mut state.activity.search)
            .placeholder(cpui::t!("activity-search-placeholder"))
            .icon(IconName::Search)
            .small()
            .w(240);
    });

    let source: &[ActivityEntry] = if state.activity.paused {
        &state.activity.frozen_entries
    } else {
        &ctx.snapshot.activity
    };
    let needle = state.activity.search.trim().to_ascii_lowercase();
    let entries: Vec<&ActivityEntry> = source
        .iter()
        .filter(|entry| {
            if !ctx.session_filter.matches(&entry.session) {
                return false;
            }
            if !matches_category(state.activity.category, &entry.event_type) {
                return false;
            }
            if !needle.is_empty() {
                let name = entry.actor_name.as_deref().unwrap_or("");
                let status = entry.status.as_deref().unwrap_or("");
                let attrs_hit = entry.attributes.iter().any(|(k, v)| {
                    k.to_ascii_lowercase().contains(&needle)
                        || v.to_ascii_lowercase().contains(&needle)
                });
                let basic_hit = entry.event_type.to_ascii_lowercase().contains(&needle)
                    || entry.action.to_ascii_lowercase().contains(&needle)
                    || entry.actor_id.to_ascii_lowercase().contains(&needle)
                    || name.to_ascii_lowercase().contains(&needle)
                    || status.to_ascii_lowercase().contains(&needle)
                    || entry
                        .session
                        .display_name()
                        .to_ascii_lowercase()
                        .contains(&needle);
                if !basic_hit && !attrs_hit {
                    return false;
                }
            }
            true
        })
        .collect();

    if entries.is_empty() {
        empty_state(
            ui,
            IconName::Clock,
            cpui::t!("activity-empty-title"),
            cpui::t!("activity-empty-sub"),
        );
    } else {
        ui.card().w_fill().p(10).gap(6).children(|ui| {
            for (idx, entry) in entries.iter().enumerate() {
                let (icon, color) = event_style(&entry.event_type, semantic);
                let actor_label = entry
                    .actor_name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .or(Some(entry.actor_id.as_str()).filter(|s| !s.is_empty()))
                    .unwrap_or("—");
                let time_label = format_local_datetime(entry);
                let detail = if let Some(img) = entry.attributes.get("image") {
                    format!("{} · {actor_label} ({img})", entry.action)
                } else {
                    format!("{} · {actor_label}", entry.action)
                };

                ui.key(idx, |ui| {
                    ui.row()
                        .w_fill()
                        .px(8)
                        .py(6)
                        .gap(10)
                        .items_center()
                        .children(|ui| {
                            ui.icon(icon).size(15).text_color(color);
                            badge_pill(
                                ui,
                                if entry.event_type.is_empty() {
                                    "event"
                                } else {
                                    entry.event_type.as_str()
                                },
                                SemanticColors::pill_bg(color, is_dark),
                                SemanticColors::pill_fg(color, is_dark),
                            );
                            if show_session {
                                badge_pill(
                                    ui,
                                    entry.session.display_name(),
                                    ui.theme().muted,
                                    ui.theme().muted_foreground,
                                );
                            }
                            ui.text(detail).text_sm().w(Sizing::FILL).truncate();
                            ui.text(time_label).mono().text_sm().muted();
                        });
                });
            }
        });
    }

    if ui
        .alert_dialog(CLEAR_ACTIVITY_DIALOG, cpui::t!("activity-clear-title"))
        .description(cpui::t!("activity-clear-desc"))
        .cancel(cpui::t!("action-cancel"))
        .confirm(cpui::t!("action-clear"))
        .danger()
        .confirmed()
    {
        state.activity.frozen_entries.clear();
        ctx.pending_cmds.push(AppCommand::ClearActivity);
    }
}

fn matches_category(category: ActivityCategory, event_type: &str) -> bool {
    let lower = event_type.trim().to_ascii_lowercase();
    match category {
        ActivityCategory::All => true,
        ActivityCategory::Engine => matches!(
            lower.as_str(),
            "daemon" | "engine" | "system" | "session" | "plugin"
        ),
        ActivityCategory::Container => lower == "container",
        ActivityCategory::Network => lower == "network",
        ActivityCategory::Image => lower == "image",
        ActivityCategory::Volume => lower == "volume",
    }
}

fn event_style(event_type: &str, semantic: SemanticColors) -> (IconName, cpui::Color) {
    match event_type.trim().to_ascii_lowercase().as_str() {
        "container" => (IconName::Package, semantic.emerald),
        "image" => (IconName::Layers, semantic.cyan),
        "volume" => (IconName::HardDrive, semantic.violet),
        "network" => (IconName::Share, semantic.indigo),
        "daemon" | "engine" | "system" | "session" => (IconName::Server, semantic.amber),
        _ => (IconName::Clock, semantic.slate_muted),
    }
}

fn format_local_datetime(entry: &ActivityEntry) -> String {
    let dt_utc: Option<DateTime<Utc>> = entry
        .timestamp
        .or_else(|| {
            entry.time_nano.and_then(|nanos| {
                let secs = nanos.div_euclid(1_000_000_000);
                let sub = u32::try_from(nanos.rem_euclid(1_000_000_000)).ok()?;
                Utc.timestamp_opt(secs, sub).single()
            })
        })
        .or_else(|| {
            entry
                .time_unix
                .and_then(|secs| Utc.timestamp_opt(secs, 0).single())
        });
    match dt_utc {
        Some(utc) => utc
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        None => "—".to_owned(),
    }
}

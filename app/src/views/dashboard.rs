use cpui::{IconName, Sizing, Ui};
use wslc_core::EngineHealth;
use wslc_driver::{ContainerSummary, ResourceKey, is_remote_volume};

use crate::state::NavPage;
use crate::theme::SemanticColors;
use crate::views::{ViewContext, format_bytes, show_session_badge, state_tone};
use crate::widgets::{badge_pill, empty_state, sparkline};

/// Renders the Dashboard view: 4 localized KPI cards, combined CPU/Memory summary bar,
/// and live container performance table with `cpui::Canvas` sparklines.
pub fn render_dashboard(ui: &mut Ui<'_>, ctx: &mut ViewContext<'_>) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let show_session = show_session_badge(ctx.snapshot);

    ui.column().w_fill().gap(4).children(|ui| {
        ui.heading(cpui::t!("nav-dashboard"));
        ui.text(cpui::t!("dashboard-subtitle")).muted().text_sm();
    });

    let filtered_containers: Vec<(&ResourceKey, &ContainerSummary)> = ctx
        .snapshot
        .containers
        .iter()
        .filter(|(k, _)| ctx.session_filter.matches(&k.session))
        .collect();
    let total_containers = filtered_containers.len();
    let running_containers = filtered_containers
        .iter()
        .filter(|(_, c)| c.state.is_running())
        .count();

    let filtered_images: Vec<_> = ctx
        .snapshot
        .images
        .iter()
        .filter(|(k, _)| ctx.session_filter.matches(&k.session))
        .collect();
    let total_images = filtered_images.len();
    let total_image_bytes: u64 = filtered_images
        .iter()
        .filter_map(|(_, img)| img.size_bytes)
        .sum();
    let images_sub = if total_image_bytes > 0 {
        cpui::t!(
            "dashboard-card-images-size",
            size = format_bytes(total_image_bytes)
        )
        .to_string()
    } else {
        cpui::t!("dashboard-card-images-sub", count = total_images).to_string()
    };

    let total_volumes = ctx
        .snapshot
        .volumes
        .iter()
        .filter(|(k, _)| ctx.session_filter.matches(&k.session))
        .count();
    let nfs_volumes = ctx
        .snapshot
        .volumes
        .iter()
        .filter(|(k, v)| ctx.session_filter.matches(&k.session) && is_remote_volume(&v.name))
        .count();

    let (engine_value, engine_accent) = match ctx.snapshot.engine_health {
        EngineHealth::Running => (
            cpui::t!("engine-health-running").to_string(),
            semantic.emerald,
        ),
        EngineHealth::Idle => (
            cpui::t!("engine-health-idle").to_string(),
            semantic.slate_muted,
        ),
        EngineHealth::Degraded => (
            cpui::t!("engine-health-degraded").to_string(),
            semantic.amber,
        ),
        EngineHealth::Unreachable => (
            cpui::t!("engine-health-unreachable").to_string(),
            semantic.rose,
        ),
    };
    let raw_version = ctx.snapshot.capabilities.raw_version.trim();
    let engine_sub = if !raw_version.is_empty() {
        raw_version.to_owned()
    } else {
        match ctx.snapshot.engine_health {
            EngineHealth::Running | EngineHealth::Degraded => cpui::t!(
                "dashboard-card-engine-running",
                sessions = ctx.snapshot.sessions.len().max(1)
            )
            .to_string(),
            EngineHealth::Idle => cpui::t!("dashboard-card-engine-idle").to_string(),
            EngineHealth::Unreachable => cpui::t!("dashboard-card-engine-unreachable").to_string(),
        }
    };

    ui.row().w_fill().gap(12).children(|ui| {
        metric_card(
            ui,
            cpui::t!("dashboard-card-containers"),
            running_containers.to_string(),
            cpui::t!(
                "dashboard-card-containers-sub",
                running = running_containers,
                total = total_containers
            ),
            semantic.emerald,
        );
        metric_card(
            ui,
            cpui::t!("dashboard-card-images"),
            total_images.to_string(),
            images_sub,
            semantic.cyan,
        );
        metric_card(
            ui,
            cpui::t!("dashboard-card-volumes"),
            total_volumes.to_string(),
            cpui::t!(
                "dashboard-card-volumes-sub",
                count = total_volumes,
                nfs = nfs_volumes
            ),
            semantic.violet,
        );
        metric_card(
            ui,
            cpui::t!("dashboard-card-engine"),
            engine_value,
            engine_sub,
            engine_accent,
        );
    });

    // Combined CPU / Memory summary bar across running containers.
    let mut total_cpu = 0.0_f64;
    let mut total_mem_bytes = 0_u64;
    let mut total_mem_limit = 0_u64;
    let mut any_stats = false;
    for (key, container) in &filtered_containers {
        if !container.state.is_running() {
            continue;
        }
        if let Some(stat) = ctx.snapshot.container_stats.get(*key) {
            any_stats = true;
            total_cpu += stat.cpu_pct.max(0.0);
            total_mem_bytes = total_mem_bytes.saturating_add(stat.mem_usage_bytes.unwrap_or(0));
            total_mem_limit = total_mem_limit.saturating_add(stat.mem_limit_bytes.unwrap_or(0));
        }
    }

    ui.card().w_fill().p(14).gap(8).children(|ui| {
        ui.row().w_fill().items_center().gap(16).children(|ui| {
            ui.text(cpui::t!("dashboard-combined-title"))
                .font_semibold()
                .text_sm();
            ui.spacer();
            let cpu_text = if any_stats {
                format!("{total_cpu:.1}%")
            } else {
                "—".to_owned()
            };
            let mem_text = if any_stats {
                if total_mem_limit > 0 {
                    format!(
                        "{} / {}",
                        format_bytes(total_mem_bytes),
                        format_bytes(total_mem_limit)
                    )
                } else {
                    format_bytes(total_mem_bytes)
                }
            } else {
                "—".to_owned()
            };
            ui.row().gap(6).items_center().children(|ui| {
                ui.text(cpui::t!("dashboard-col-cpu")).text_sm().muted();
                ui.text(cpu_text)
                    .mono()
                    .font_semibold()
                    .text_sm()
                    .text_color(semantic.cyan)
                    .tabular_nums(true);
            });
            ui.row().gap(6).items_center().children(|ui| {
                ui.text(cpui::t!("dashboard-col-mem")).text_sm().muted();
                ui.text(mem_text)
                    .mono()
                    .font_semibold()
                    .text_sm()
                    .tabular_nums(true);
            });
        });

        let bar_ratio = if total_mem_limit > 0 {
            (total_mem_bytes as f32 / total_mem_limit as f32).clamp(0.0, 1.0)
        } else {
            (total_cpu as f32 / 100.0).clamp(0.0, 1.0)
        };
        let track_color = ui.theme().muted;
        let fill_color = semantic.cyan;
        ui.canvas(Sizing::FILL, 6).paint(move |p| {
            let (w, h) = p.size();
            p.rounded(cpui::Rect::new(0.0, 0.0, w, h), 3.0, track_color);
            if bar_ratio > 0.0 {
                p.rounded(
                    cpui::Rect::new(0.0, 0.0, (w * bar_ratio).max(4.0), h),
                    3.0,
                    fill_color,
                );
            }
        });
    });

    // Live Container Performance Table.
    ui.card().w_fill().p(16).gap(10).children(|ui| {
        ui.row().w_fill().items_center().children(|ui| {
            ui.text(cpui::t!("dashboard-perf-title")).font_semibold();
            ui.spacer();
            ui.text(cpui::t!("dashboard-perf-hint")).text_sm().muted();
        });

        if filtered_containers.is_empty() {
            empty_state(
                ui,
                IconName::Server,
                cpui::t!("dashboard-perf-empty-title"),
                cpui::t!("dashboard-perf-empty-sub"),
            );
        } else {
            // Column header row.
            ui.row()
                .w_fill()
                .px(6)
                .py(4)
                .gap(12)
                .items_center()
                .children(|ui| {
                    ui.text(cpui::t!("dashboard-col-name"))
                        .text_sm()
                        .muted()
                        .w(Sizing::FILL);
                    if show_session {
                        ui.text(cpui::t!("dashboard-col-session"))
                            .text_sm()
                            .muted()
                            .w(90);
                    }
                    ui.text(cpui::t!("dashboard-col-cpu"))
                        .text_sm()
                        .muted()
                        .w(165);
                    ui.text(cpui::t!("dashboard-col-mem"))
                        .text_sm()
                        .muted()
                        .w(88);
                    ui.text(cpui::t!("dashboard-col-net"))
                        .text_sm()
                        .muted()
                        .w(110);
                    ui.text(cpui::t!("dashboard-col-state"))
                        .text_sm()
                        .muted()
                        .w(84);
                });
            ui.separator();

            for (key, container) in filtered_containers {
                let samples = ctx
                    .snapshot
                    .sparklines
                    .get(key)
                    .map(|h| h.samples())
                    .unwrap_or_default();
                let stat = ctx.snapshot.container_stats.get(key);
                let cpu_label = samples
                    .last()
                    .map(|s| format!("{:.1}%", s.cpu_pct))
                    .or_else(|| stat.map(|s| format!("{:.1}%", s.cpu_pct)))
                    .unwrap_or_else(|| "—".to_owned());
                let mem_label = samples
                    .last()
                    .map(|s| format!("{:.0} MiB", s.mem_mib))
                    .or_else(|| stat.and_then(|s| s.mem_usage_bytes.map(format_bytes)))
                    .unwrap_or_else(|| "—".to_owned());
                let net_label = stat
                    .and_then(|s| {
                        s.net_io_raw
                            .clone()
                            .or_else(|| match (s.net_rx_bytes, s.net_tx_bytes) {
                                (Some(rx), Some(tx)) => {
                                    Some(format!("{}/{}", format_bytes(rx), format_bytes(tx)))
                                }
                                _ => None,
                            })
                    })
                    .unwrap_or_else(|| "—".to_owned());
                let tone = state_tone(container.state);
                let pill_hue = match tone {
                    crate::widgets::StatusTone::Running => semantic.emerald,
                    crate::widgets::StatusTone::Starting | crate::widgets::StatusTone::Warning => {
                        semantic.amber
                    }
                    crate::widgets::StatusTone::Error => semantic.rose,
                    _ => semantic.slate_muted,
                };
                let display_name = if container.name.trim().is_empty() {
                    container.id.chars().take(12).collect::<String>()
                } else {
                    container.name.clone()
                };

                ui.key(key, |ui| {
                    ui.row()
                        .w_fill()
                        .px(6)
                        .py(6)
                        .gap(12)
                        .items_center()
                        .children(|ui| {
                            ui.row()
                                .w(Sizing::FILL)
                                .gap(8)
                                .items_center()
                                .children(|ui| {
                                    crate::widgets::status_dot(ui, tone);
                                    if ui
                                        .button(&display_name)
                                        .ghost()
                                        .small()
                                        .aria_label(&display_name)
                                        .clicked()
                                    {
                                        *ctx.navigate_to =
                                            Some(NavPage::ContainerDetail(key.clone()));
                                    }
                                });
                            if show_session {
                                ui.row().w(90).children(|ui| {
                                    badge_pill(
                                        ui,
                                        key.session.display_name(),
                                        ui.theme().muted,
                                        ui.theme().muted_foreground,
                                    );
                                });
                            }
                            ui.row().w(165).gap(6).items_center().children(|ui| {
                                sparkline(ui, &samples, semantic.cyan, 100.0, 22.0);
                                ui.text(cpu_label).mono().text_sm().tabular_nums(true);
                            });
                            ui.text(mem_label)
                                .w(88)
                                .mono()
                                .text_sm()
                                .muted()
                                .tabular_nums(true);
                            ui.text(net_label)
                                .w(110)
                                .mono()
                                .text_sm()
                                .muted()
                                .truncate()
                                .tabular_nums(true);
                            ui.row().w(84).children(|ui| {
                                badge_pill(
                                    ui,
                                    container.state.to_string(),
                                    SemanticColors::pill_bg(pill_hue, is_dark),
                                    SemanticColors::pill_fg(pill_hue, is_dark),
                                );
                            });
                        });
                });
            }
        }
    });
}

fn metric_card(
    ui: &mut Ui<'_>,
    title: impl std::fmt::Display,
    value: impl std::fmt::Display,
    subtitle: impl std::fmt::Display,
    accent: cpui::Color,
) {
    ui.card().w(Sizing::FILL).p(14).gap(4).children(|ui| {
        ui.text(title).text_sm().muted();
        ui.text(value)
            .font_bold()
            .text_size(22)
            .text_color(accent)
            .tabular_nums(true);
        ui.text(subtitle).text_sm().muted().truncate();
    });
}

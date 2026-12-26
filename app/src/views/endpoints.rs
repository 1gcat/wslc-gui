use cpui::{IconName, Sizing, Ui};

use crate::state::{AppCommand, NavPage};
use crate::theme::SemanticColors;
use crate::views::{ViewContext, ViewsState, show_session_badge};
use crate::widgets::{badge_pill, empty_state};

/// Renders the unified Endpoints view of all published host ports across running containers.
pub fn render_endpoints(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let semantic = SemanticColors::palette();
    let show_session = show_session_badge(ctx.snapshot);

    ui.row().w_fill().items_center().gap(10).children(|ui| {
        ui.column().w(Sizing::FILL).gap(4).children(|ui| {
            ui.heading(cpui::t!("nav-endpoints"));
            ui.text(cpui::t!("endpoints-subtitle")).muted().text_sm();
        });
        if ui
            .button(cpui::t!("action-refresh"))
            .outline()
            .small()
            .icon(IconName::Refresh)
            .clicked()
        {
            ctx.pending_cmds.push(AppCommand::Refresh);
        }
    });

    let endpoints: Vec<_> = ctx
        .snapshot
        .endpoints
        .iter()
        .filter(|ep| ctx.session_filter.matches(&ep.key.session))
        .cloned()
        .collect();

    if endpoints.is_empty() {
        empty_state(
            ui,
            IconName::Globe,
            cpui::t!("endpoints-empty-title"),
            cpui::t!("endpoints-empty-sub"),
        );
        return;
    }

    ui.card().w_fill().p(12).gap(6).children(|ui| {
        // Header row.
        ui.row()
            .w_fill()
            .px(8)
            .py(4)
            .gap(10)
            .items_center()
            .children(|ui| {
                ui.text(cpui::t!("endpoints-col-container"))
                    .text_sm()
                    .muted()
                    .w(Sizing::FILL);
                if show_session {
                    ui.text(cpui::t!("dashboard-col-session"))
                        .text_sm()
                        .muted()
                        .w(90);
                }
                ui.text(cpui::t!("endpoints-col-host"))
                    .text_sm()
                    .muted()
                    .w(180);
                ui.text(cpui::t!("endpoints-col-container-port"))
                    .text_sm()
                    .muted()
                    .w(120);
                ui.text(cpui::t!("common-actions")).text_sm().muted().w(210);
            });
        ui.separator();

        for ep in endpoints {
            let addr = ep.display_addr();
            let http_url = format!("http://{addr}");
            let https_url = format!("https://{addr}");
            let favicon_url = format!("{http_url}/favicon.ico");

            // Opt-in favicon resolution strictly gated on `config.favicon_enabled`.
            if ctx.config.favicon_enabled && state.favicon_requested.insert(favicon_url.clone()) {
                ctx.pending_cmds.push(AppCommand::ResolveFavicon {
                    url: favicon_url.clone(),
                });
            }

            let container_port_label = match ep.container_port {
                Some(cp) => format!("{cp}/{}", ep.protocol),
                None => format!("—/{}", ep.protocol),
            };
            let row_id = format!("{}:{}:{}", ep.key.session, ep.key.id, addr);

            ui.key(row_id, |ui| {
                ui.row()
                    .w_fill()
                    .px(8)
                    .py(6)
                    .gap(10)
                    .items_center()
                    .children(|ui| {
                        ui.row()
                            .w(Sizing::FILL)
                            .gap(8)
                            .items_center()
                            .children(|ui| {
                                if ctx.config.favicon_enabled {
                                    if let Some(Some(bitmap)) =
                                        state.favicon_cache.get(&favicon_url)
                                    {
                                        ui.image(bitmap).size(16, 16);
                                    } else {
                                        ui.icon(IconName::Globe).size(16).text_color(semantic.cyan);
                                    }
                                } else {
                                    ui.icon(IconName::Globe).size(16).text_color(semantic.cyan);
                                }
                                if ui.button(&ep.container_name).ghost().small().clicked() {
                                    *ctx.navigate_to =
                                        Some(NavPage::ContainerDetail(ep.key.clone()));
                                }
                            });
                        if show_session {
                            ui.row().w(90).children(|ui| {
                                badge_pill(
                                    ui,
                                    ep.key.session.display_name(),
                                    ui.theme().muted,
                                    ui.theme().muted_foreground,
                                );
                            });
                        }
                        ui.text(&addr)
                            .w(180)
                            .mono()
                            .text_sm()
                            .text_color(semantic.cyan)
                            .tabular_nums(true);
                        ui.text(container_port_label)
                            .w(120)
                            .mono()
                            .text_sm()
                            .muted()
                            .tabular_nums(true);
                        ui.row().w(210).gap(4).items_center().children(|ui| {
                            if ui
                                .button(cpui::t!("endpoints-open-http"))
                                .outline()
                                .small()
                                .icon(IconName::ExternalLink)
                                .clicked()
                            {
                                ctx.pending_cmds.push(AppCommand::OpenUrl(http_url));
                            }
                            if ui
                                .button(cpui::t!("endpoints-open-https"))
                                .ghost()
                                .small()
                                .clicked()
                            {
                                ctx.pending_cmds.push(AppCommand::OpenUrl(https_url));
                            }
                            let copy_label = cpui::t!("endpoints-copy-addr").to_string();
                            if ui
                                .button("")
                                .ghost()
                                .small()
                                .icon(IconName::Copy)
                                .icon_only()
                                .aria_label(&copy_label)
                                .tooltip(&copy_label)
                                .clicked()
                            {
                                ui.copy_text(&addr);
                                ui.toast(cpui::t!("toast-copied")).success();
                            }
                        });
                    });
            });
        }
    });
}

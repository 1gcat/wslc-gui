use std::collections::BTreeSet;

use cpui::{IconName, Sizing, Ui};
use wslc_driver::{CreateNetworkOptions, NetworkSummary, ResourceKey, SessionTarget};

use crate::state::AppCommand;
use crate::theme::SemanticColors;
use crate::views::{
    ViewContext, ViewsState, default_write_session, form_row, is_builtin_network,
    open_inspect_modal, parse_kv_map, session_picker_row, show_session_badge,
};
use crate::widgets::{badge_pill, empty_state, info_tip};

const CREATE_NETWORK_DIALOG: &str = "create-network-dialog";
const REMOVE_NETWORK_DIALOG: &str = "remove-network-confirm";
const BULK_REMOVE_NETWORKS_DIALOG: &str = "bulk-remove-networks-confirm";
const PRUNE_NETWORKS_DIALOG: &str = "prune-networks-confirm";

/// Ephemeral UI state for the Networks view.
#[derive(Debug, Clone)]
pub struct NetworksViewState {
    pub search: String,
    pub select_mode: bool,
    pub selected: BTreeSet<ResourceKey>,
    pub create_session: SessionTarget,
    pub create_name: String,
    pub create_driver: String,
    pub create_subnet: String,
    pub create_gateway: String,
    pub create_ip_range: String,
    pub create_internal: bool,
    pub create_ipv6: bool,
    pub create_opts_text: String,
    pub create_labels_text: String,
    pub create_error: Option<String>,
    pub pending_remove: Option<ResourceKey>,
    pub pending_bulk_remove: Vec<ResourceKey>,
}

impl Default for NetworksViewState {
    fn default() -> Self {
        Self {
            search: String::new(),
            select_mode: false,
            selected: BTreeSet::new(),
            create_session: SessionTarget::Default,
            create_name: String::new(),
            create_driver: "bridge".to_owned(),
            create_subnet: String::new(),
            create_gateway: String::new(),
            create_ip_range: String::new(),
            create_internal: false,
            create_ipv6: false,
            create_opts_text: String::new(),
            create_labels_text: String::new(),
            create_error: None,
            pending_remove: None,
            pending_bulk_remove: Vec::new(),
        }
    }
}

/// Renders the Networks view protecting built-in networks (`bridge`/`host`/`none`) and
/// strictly capability-gating `--ipv6` inside the Create Network dialog.
pub fn render_networks(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let show_session = show_session_badge(ctx.snapshot);
    let ipv6_supported = ctx.snapshot.capabilities.supports_network_ipv6();

    // Header + action toolbar.
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.column().w(Sizing::FILL).gap(4).children(|ui| {
            ui.heading(cpui::t!("nav-networks"));
            ui.text(cpui::t!("networks-subtitle")).muted().text_sm();
        });
        if ui
            .button(cpui::t!("networks-create-btn"))
            .primary()
            .small()
            .icon(IconName::Plus)
            .clicked()
        {
            state.networks.create_session = default_write_session(ctx.session_filter, ctx.snapshot);
            state.networks.create_name.clear();
            state.networks.create_driver = "bridge".to_owned();
            state.networks.create_subnet.clear();
            state.networks.create_gateway.clear();
            state.networks.create_ip_range.clear();
            state.networks.create_internal = false;
            state.networks.create_ipv6 = false;
            state.networks.create_opts_text.clear();
            state.networks.create_labels_text.clear();
            state.networks.create_error = None;
            ui.open_dialog(CREATE_NETWORK_DIALOG);
        }
        let select_lbl = if state.networks.select_mode {
            cpui::t!("action-done")
        } else {
            cpui::t!("action-select")
        };
        if ui
            .button(select_lbl)
            .outline()
            .small()
            .icon(IconName::SquareCheck)
            .clicked()
        {
            state.networks.select_mode = !state.networks.select_mode;
            if !state.networks.select_mode {
                state.networks.selected.clear();
            }
        }
        if ui
            .button(cpui::t!("action-refresh"))
            .outline()
            .small()
            .icon(IconName::Refresh)
            .clicked()
        {
            ctx.pending_cmds.push(AppCommand::Refresh);
        }
        if ui
            .button(cpui::t!("action-prune"))
            .outline()
            .small()
            .icon(IconName::Trash)
            .clicked()
        {
            ui.open_dialog(PRUNE_NETWORKS_DIALOG);
        }
    });

    ui.row().w_fill().gap(10).items_center().children(|ui| {
        ui.text_input(&mut state.networks.search)
            .placeholder(cpui::t!("networks-search-placeholder"))
            .icon(IconName::Search)
            .small()
            .w(280);
    });

    let needle = state.networks.search.trim().to_ascii_lowercase();
    let rows: Vec<(ResourceKey, NetworkSummary)> = ctx
        .snapshot
        .networks
        .iter()
        .filter(|(k, net)| {
            if !ctx.session_filter.matches(&k.session) {
                return false;
            }
            if !needle.is_empty() {
                let hay = format!(
                    "{} {} {} {}",
                    net.name,
                    net.driver,
                    net.subnet.as_deref().unwrap_or(""),
                    k.session.display_name()
                )
                .to_ascii_lowercase();
                if !hay.contains(&needle) {
                    return false;
                }
            }
            true
        })
        .map(|(k, n)| (k.clone(), n.clone()))
        .collect();

    let visible_keys: BTreeSet<ResourceKey> = rows.iter().map(|(k, _)| k.clone()).collect();
    state.networks.selected.retain(|k| visible_keys.contains(k));

    // Bulk bar (never removes built-in networks).
    if state.networks.select_mode {
        let count = state.networks.selected.len();
        let selected_keys: Vec<ResourceKey> = state.networks.selected.iter().cloned().collect();
        ui.row()
            .w_fill()
            .px(12)
            .py(8)
            .gap(8)
            .items_center()
            .rounded_sm()
            .bg(SemanticColors::pill_bg(semantic.cyan, is_dark))
            .border(1, semantic.cyan)
            .children(|ui| {
                ui.text(cpui::t!("common-selected-count", count = count))
                    .text_sm()
                    .font_semibold();
                ui.spacer();
                if ui
                    .button(cpui::t!("networks-bulk-remove"))
                    .danger()
                    .small()
                    .icon(IconName::Trash)
                    .disabled(count == 0)
                    .clicked()
                {
                    let removable: Vec<ResourceKey> = selected_keys
                        .into_iter()
                        .filter(|key| {
                            !ctx.snapshot
                                .networks
                                .get(key)
                                .is_some_and(|n| is_builtin_network(&n.name))
                        })
                        .collect();
                    if !removable.is_empty() {
                        state.networks.pending_bulk_remove = removable;
                        ui.open_dialog(BULK_REMOVE_NETWORKS_DIALOG);
                    }
                }
                if ui
                    .button(cpui::t!("action-clear"))
                    .ghost()
                    .small()
                    .disabled(count == 0)
                    .clicked()
                {
                    state.networks.selected.clear();
                }
            });
    }

    if rows.is_empty() {
        empty_state(
            ui,
            IconName::Share,
            cpui::t!("networks-empty-title"),
            cpui::t!("networks-empty-sub"),
        );
    } else {
        ui.card().w_fill().p(12).gap(6).children(|ui| {
            // Header row.
            ui.row()
                .w_fill()
                .px(6)
                .py(4)
                .gap(8)
                .items_center()
                .children(|ui| {
                    ui.text(cpui::t!("dashboard-col-name"))
                        .text_sm()
                        .muted()
                        .w(Sizing::FILL);
                    ui.text(cpui::t!("volumes-col-driver"))
                        .text_sm()
                        .muted()
                        .w(88);
                    ui.text(cpui::t!("networks-col-subnet"))
                        .text_sm()
                        .muted()
                        .w(140);
                    ui.text(cpui::t!("networks-col-used-by"))
                        .text_sm()
                        .muted()
                        .w(96);
                    if show_session {
                        ui.text(cpui::t!("dashboard-col-session"))
                            .text_sm()
                            .muted()
                            .w(88);
                    }
                    ui.text(cpui::t!("common-actions")).text_sm().muted().w(150);
                });
            ui.separator();

            for (key, net) in rows {
                let builtin = is_builtin_network(&net.name);
                let users = ctx
                    .snapshot
                    .network_users
                    .get(&key)
                    .map(Vec::len)
                    .unwrap_or(0);

                ui.key(&key, |ui| {
                    ui.row()
                        .w_fill()
                        .px(6)
                        .py(6)
                        .gap(8)
                        .items_center()
                        .children(|ui| {
                            ui.row()
                                .w(Sizing::FILL)
                                .gap(8)
                                .items_center()
                                .children(|ui| {
                                    if state.networks.select_mode && !builtin {
                                        let mut checked = state.networks.selected.contains(&key);
                                        if ui
                                            .checkbox(&mut checked, "")
                                            .aria_label(format!("Select {}", net.name))
                                            .changed()
                                        {
                                            if checked {
                                                state.networks.selected.insert(key.clone());
                                            } else {
                                                state.networks.selected.remove(&key);
                                            }
                                        }
                                    }
                                    ui.text(&net.name).mono().font_medium().text_sm().truncate();
                                    if builtin {
                                        badge_pill(
                                            ui,
                                            cpui::t!("networks-builtin-badge"),
                                            SemanticColors::pill_bg(semantic.indigo, is_dark),
                                            SemanticColors::pill_fg(semantic.indigo, is_dark),
                                        );
                                    }
                                    if net.internal {
                                        badge_pill(
                                            ui,
                                            cpui::t!("networks-internal-badge"),
                                            SemanticColors::pill_bg(semantic.amber, is_dark),
                                            SemanticColors::pill_fg(semantic.amber, is_dark),
                                        );
                                    }
                                    if net.ipv6 {
                                        badge_pill(
                                            ui,
                                            "IPv6",
                                            SemanticColors::pill_bg(semantic.cyan, is_dark),
                                            SemanticColors::pill_fg(semantic.cyan, is_dark),
                                        );
                                    }
                                });
                            ui.text(if net.driver.is_empty() {
                                "—"
                            } else {
                                net.driver.as_str()
                            })
                            .w(88)
                            .text_sm()
                            .muted();
                            ui.text(net.subnet.as_deref().unwrap_or("—"))
                                .w(140)
                                .mono()
                                .text_sm()
                                .muted()
                                .truncate();
                            ui.text(cpui::t!("volumes-usage-count", count = users))
                                .w(96)
                                .text_sm()
                                .muted();
                            if show_session {
                                ui.row().w(88).children(|ui| {
                                    badge_pill(
                                        ui,
                                        key.session.display_name(),
                                        ui.theme().muted,
                                        ui.theme().muted_foreground,
                                    );
                                });
                            }
                            ui.row().w(150).gap(4).items_center().children(|ui| {
                                if ui
                                    .button(cpui::t!("action-inspect"))
                                    .ghost()
                                    .small()
                                    .clicked()
                                {
                                    open_inspect_modal(
                                        ui,
                                        &mut state.inspect_modal,
                                        format!("{} — {}", cpui::t!("action-inspect"), net.name),
                                        key.clone(),
                                    );
                                    ctx.pending_cmds
                                        .push(AppCommand::InspectNetwork(key.clone()));
                                }
                                if !builtin
                                    && ui
                                        .button(cpui::t!("action-remove"))
                                        .outline()
                                        .small()
                                        .icon(IconName::Trash)
                                        .clicked()
                                {
                                    state.networks.pending_remove = Some(key.clone());
                                    ui.open_dialog(REMOVE_NETWORK_DIALOG);
                                }
                            });
                        });
                });
            }
        });
    }

    // Create Network dialog (strictly gates Enable IPv6 by `caps.supports_network_ipv6()`).
    let mut close_create = false;
    ui.dialog(CREATE_NETWORK_DIALOG)
        .title(cpui::t!("networks-create-title"))
        .children(|ui| {
            ui.column().w_fill().gap(10).children(|ui| {
                session_picker_row(ui, ctx.snapshot, &mut state.networks.create_session);
                form_row(ui, cpui::t!("dashboard-col-name"), |ui| {
                    ui.text_input(&mut state.networks.create_name)
                        .placeholder("app-net")
                        .mono()
                        .small()
                        .w_fill();
                });
                form_row(ui, cpui::t!("volumes-col-driver"), |ui| {
                    ui.text_input(&mut state.networks.create_driver)
                        .placeholder("bridge")
                        .mono()
                        .small()
                        .w_fill();
                });
                form_row(ui, cpui::t!("networks-col-subnet"), |ui| {
                    ui.text_input(&mut state.networks.create_subnet)
                        .placeholder("172.20.0.0/16")
                        .mono()
                        .small()
                        .w_fill();
                });
                form_row(ui, cpui::t!("networks-field-gateway"), |ui| {
                    ui.text_input(&mut state.networks.create_gateway)
                        .placeholder("172.20.0.1")
                        .mono()
                        .small()
                        .w_fill();
                });
                form_row(ui, cpui::t!("networks-field-ip-range"), |ui| {
                    ui.text_input(&mut state.networks.create_ip_range)
                        .placeholder("172.20.1.0/24")
                        .mono()
                        .small()
                        .w_fill();
                });

                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.switch(
                        &mut state.networks.create_internal,
                        cpui::t!("networks-field-internal"),
                    );
                    info_tip(
                        ui,
                        "tip-net-internal",
                        "--internal",
                        &cpui::t!("networks-tip-internal").to_string(),
                    );
                });

                // Strictly capability-gated IPv6 switch.
                if ipv6_supported {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.switch(
                            &mut state.networks.create_ipv6,
                            cpui::t!("networks-field-ipv6"),
                        );
                        info_tip(
                            ui,
                            "tip-net-ipv6",
                            "--ipv6",
                            &cpui::t!("networks-tip-ipv6").to_string(),
                        );
                    });
                }

                form_row(ui, cpui::t!("common-driver-opts"), |ui| {
                    ui.textarea(&mut state.networks.create_opts_text)
                        .placeholder("key=value")
                        .mono()
                        .multiline(2)
                        .small()
                        .w_fill();
                });
                form_row(ui, cpui::t!("common-labels"), |ui| {
                    ui.textarea(&mut state.networks.create_labels_text)
                        .placeholder("env=dev")
                        .mono()
                        .multiline(2)
                        .small()
                        .w_fill();
                });

                if let Some(err) = &state.networks.create_error {
                    let danger = ui.theme().danger;
                    ui.text(err).text_sm().text_color(danger);
                }
            });

            ui.row().w_fill().gap(8).children(|ui| {
                ui.spacer();
                if ui
                    .button(cpui::t!("action-cancel"))
                    .outline()
                    .small()
                    .clicked()
                {
                    close_create = true;
                }
                if ui
                    .button(cpui::t!("networks-create-btn"))
                    .primary()
                    .small()
                    .clicked()
                {
                    let name = state.networks.create_name.trim();
                    if name.is_empty() {
                        state.networks.create_error =
                            Some(cpui::t!("networks-error-name-required").to_string());
                    } else {
                        ctx.pending_cmds.push(AppCommand::CreateNetwork {
                            session: state.networks.create_session.clone(),
                            options: CreateNetworkOptions {
                                name: name.to_owned(),
                                driver: non_empty(&state.networks.create_driver),
                                subnet: non_empty(&state.networks.create_subnet),
                                gateway: non_empty(&state.networks.create_gateway),
                                ip_range: non_empty(&state.networks.create_ip_range),
                                internal: state.networks.create_internal,
                                ipv6: ipv6_supported && state.networks.create_ipv6,
                                driver_opts: parse_kv_map(&state.networks.create_opts_text),
                                labels: parse_kv_map(&state.networks.create_labels_text),
                            },
                        });
                        close_create = true;
                    }
                }
            });
        });
    if close_create {
        ui.close_dialog(CREATE_NETWORK_DIALOG);
    }

    // Confirm remove network dialog.
    if let Some(rm_key) = state.networks.pending_remove.clone() {
        let name = ctx
            .snapshot
            .networks
            .get(&rm_key)
            .map(|n| n.name.as_str())
            .unwrap_or(rm_key.id.as_str());
        if ui
            .alert_dialog(
                REMOVE_NETWORK_DIALOG,
                cpui::t!("networks-remove-title", name = name),
            )
            .description(cpui::t!("networks-remove-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("action-remove"))
            .danger()
            .confirmed()
        {
            ctx.pending_cmds.push(AppCommand::RemoveNetwork(rm_key));
            state.networks.pending_remove = None;
        }
    }

    // Confirm bulk remove custom networks dialog.
    if !state.networks.pending_bulk_remove.is_empty() {
        let count = state.networks.pending_bulk_remove.len();
        if ui
            .alert_dialog(
                BULK_REMOVE_NETWORKS_DIALOG,
                cpui::t!("networks-bulk-remove-title", count = count),
            )
            .description(cpui::t!("networks-bulk-remove-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("action-remove"))
            .danger()
            .confirmed()
        {
            for key in state.networks.pending_bulk_remove.drain(..) {
                let is_protected = ctx
                    .snapshot
                    .networks
                    .get(&key)
                    .is_some_and(|n| is_builtin_network(&n.name));
                if !is_protected {
                    ctx.pending_cmds.push(AppCommand::RemoveNetwork(key));
                }
            }
            state.networks.selected.clear();
        }
    }

    // Confirm prune networks dialog.
    let prune_session = default_write_session(ctx.session_filter, ctx.snapshot);
    if ui
        .alert_dialog(PRUNE_NETWORKS_DIALOG, cpui::t!("networks-prune-title"))
        .description(cpui::t!(
            "networks-prune-desc",
            session = prune_session.display_name()
        ))
        .cancel(cpui::t!("action-cancel"))
        .confirm(cpui::t!("action-prune"))
        .danger()
        .confirmed()
    {
        ctx.pending_cmds.push(AppCommand::PruneNetworks {
            session: prune_session,
        });
    }
}

fn non_empty(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

use std::path::PathBuf;

use cpui::{FileDialog, IconName, Sizing, Ui};
use wslc_core::{AppConfig, InstallKind, LanguageMode, ThemeMode, UpdateFailureStage, UpdateState};
use wslc_driver::{RemoteMode, RemoteStatus};
use wslc_platform::TrayController;

use crate::i18n;
use crate::state::{AppCommand, LocalizedNotice};
use crate::theme::{self, SemanticColors};
use crate::views::{ViewsState, form_row, format_bytes};
use crate::widgets::{badge_pill, info_tip};

const WSLC_EXE_PICKER: &str = "settings-wslc-exe-picker";
const DIAGNOSTICS_SAVE_PICKER: &str = "settings-diagnostics-save-picker";

/// Remote mode selector options mirroring [`RemoteMode`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RemoteModeChoice {
    #[default]
    Auto,
    Disabled,
    CustomDistro,
}

/// Ephemeral UI state for the Settings & Updater view.
#[derive(Debug, Clone, Default)]
pub struct SettingsViewState {
    pub initialized: bool,
    pub wslc_path_input: String,
    pub remote_choice: RemoteModeChoice,
    pub remote_distro_input: String,
    pub testing_connection: bool,
    pub connection_result: Option<Result<String, String>>,
    pub diagnostics_busy: bool,
}

impl SettingsViewState {
    /// Initializes editable inputs from the persisted [`AppConfig`] once.
    pub fn ensure_initialized(&mut self, config: &AppConfig) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        self.wslc_path_input = config
            .wslc_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        match &config.remote_mode {
            RemoteMode::Auto => {
                self.remote_choice = RemoteModeChoice::Auto;
                self.remote_distro_input.clear();
            }
            RemoteMode::Disabled => {
                self.remote_choice = RemoteModeChoice::Disabled;
                self.remote_distro_input.clear();
            }
            RemoteMode::Distro(name) => {
                self.remote_choice = RemoteModeChoice::CustomDistro;
                self.remote_distro_input = name.clone();
            }
        }
    }
}

/// Renders the full Settings & Updater view covering Appearance, Language,
/// `wslc.exe` + Test Connection, `wslc-remote` mode, Tray & Behavior, Notifications,
/// Favicon toggle, `check_update_on_startup`, `Hare`-style Update status card,
/// and Diagnostics Export.
#[allow(clippy::too_many_arguments)]
pub fn render_settings(
    ui: &mut Ui<'_>,
    state: &mut ViewsState,
    config: &mut AppConfig,
    pending_cmds: &mut Vec<AppCommand>,
    animate_theme: bool,
    tray: Option<&TrayController>,
    update_state: &UpdateState,
    install_kind: InstallKind,
) -> Option<LocalizedNotice> {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let mut save_notice: Option<LocalizedNotice> = None;

    state.settings.ensure_initialized(config);

    if let Some([file]) = ui.file_dialog_result(WSLC_EXE_PICKER) {
        state.settings.wslc_path_input = file.display().to_string();
    }
    if let Some([file]) = ui.file_dialog_result(DIAGNOSTICS_SAVE_PICKER) {
        state.settings.diagnostics_busy = true;
        pending_cmds.push(AppCommand::ExportDiagnostics {
            copy_to_clipboard: false,
            output_path: Some(file.to_path_buf()),
        });
    }

    ui.column().w_fill().gap(4).children(|ui| {
        ui.heading(cpui::t!("nav-settings"));
        ui.text(cpui::t!("settings-subtitle")).muted().text_sm();
    });

    // Appearance & Language card.
    ui.card().w_fill().p(16).gap(12).children(|ui| {
        ui.text(cpui::t!("settings-appearance-title"))
            .font_semibold();

        let mut next_theme = config.theme;
        ui.row().w_fill().items_center().gap(10).children(|ui| {
            ui.text(cpui::t!("settings-theme-label")).font_medium();
            info_tip(
                ui,
                "tip-theme",
                "Appearance",
                &cpui::t!("settings-theme-help").to_string(),
            );
            ui.spacer();
            ui.segmented(&mut next_theme).small().children(|group| {
                group.item(ThemeMode::System, cpui::t!("settings-theme-system"));
                group.item(ThemeMode::Light, cpui::t!("settings-theme-light"));
                group.item(ThemeMode::Dark, cpui::t!("settings-theme-dark"));
            });
        });
        if next_theme != config.theme {
            config.theme = next_theme;
            theme::apply_theme_with_motion(ui, config.theme, config.compact_density, animate_theme);
            if let Some(tray) = tray {
                tray.set_theme(config.theme);
            }
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }

        let mut next_lang = config.language;
        ui.row().w_fill().items_center().gap(10).children(|ui| {
            ui.text(cpui::t!("settings-language-label")).font_medium();
            info_tip(
                ui,
                "tip-language",
                "Language",
                &cpui::t!("settings-language-help").to_string(),
            );
            ui.spacer();
            ui.segmented(&mut next_lang).small().children(|group| {
                group.item(LanguageMode::System, cpui::t!("settings-language-system"));
                group.item(LanguageMode::EnUs, cpui::t!("settings-language-en"));
                group.item(LanguageMode::ZhCn, cpui::t!("settings-language-zh"));
            });
        });
        if next_lang != config.language {
            config.language = next_lang;
            i18n::apply_language(ui, config.language);
            if let Some(tray) = tray {
                tray.update_labels(i18n::tray_labels_for(config.language));
            }
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }

        let mut next_compact = config.compact_density;
        ui.row().w_fill().items_center().gap(10).children(|ui| {
            ui.switch(&mut next_compact, cpui::t!("settings-compact-label"));
            info_tip(
                ui,
                "tip-compact",
                "compact()",
                &cpui::t!("settings-compact-help").to_string(),
            );
        });
        if next_compact != config.compact_density {
            config.compact_density = next_compact;
            theme::apply_theme_with_motion(ui, config.theme, config.compact_density, animate_theme);
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }
    });

    // Container Engine & wslc-remote card.
    ui.card().w_fill().p(16).gap(12).children(|ui| {
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(cpui::t!("settings-engine-title")).font_semibold();
            ui.spacer();
            let (status_lbl, status_color) = match &state.remote_status {
                RemoteStatus::Available { distro: Some(d) } => (
                    cpui::t!(
                        "settings-remote-status-available-distro",
                        distro = d.as_str()
                    )
                    .to_string(),
                    semantic.violet,
                ),
                RemoteStatus::Available { distro: None } => (
                    cpui::t!("settings-remote-status-available").to_string(),
                    semantic.violet,
                ),
                RemoteStatus::Unavailable => (
                    cpui::t!("settings-remote-status-unavailable").to_string(),
                    semantic.slate_muted,
                ),
                RemoteStatus::Disabled => (
                    cpui::t!("settings-remote-status-disabled").to_string(),
                    semantic.slate_muted,
                ),
                RemoteStatus::Unprobed => (
                    cpui::t!("settings-remote-status-unprobed").to_string(),
                    semantic.slate_muted,
                ),
            };
            badge_pill(
                ui,
                status_lbl,
                SemanticColors::pill_bg(status_color, is_dark),
                SemanticColors::pill_fg(status_color, is_dark),
            );
        });

        form_row(ui, cpui::t!("settings-wslc-path-label"), |ui| {
            ui.text_input(&mut state.settings.wslc_path_input)
                .placeholder("wslc.exe")
                .mono()
                .small()
                .w(Sizing::FILL);
            if ui
                .button(cpui::t!("action-browse"))
                .outline()
                .small()
                .clicked()
            {
                ui.show_file_dialog(
                    WSLC_EXE_PICKER,
                    FileDialog::open_file()
                        .title(cpui::t!("settings-wslc-path-label").to_string())
                        .filter("Executable", &["exe"]),
                );
            }
            if ui
                .button(cpui::t!("settings-test-connection-btn"))
                .outline()
                .small()
                .disabled(state.settings.testing_connection)
                .clicked()
            {
                let trimmed = state.settings.wslc_path_input.trim();
                let path = (!trimmed.is_empty()).then(|| PathBuf::from(trimmed));
                state.settings.testing_connection = true;
                state.settings.connection_result = None;
                pending_cmds.push(AppCommand::TestWslcConnection { path });
            }
            if ui
                .button(cpui::t!("action-save"))
                .primary()
                .small()
                .clicked()
            {
                let trimmed = state.settings.wslc_path_input.trim();
                config.wslc_path = (!trimmed.is_empty()).then(|| PathBuf::from(trimmed));
                save_notice = Some(LocalizedNotice::WslcPathSaved);
            }
        });

        if state.settings.testing_connection {
            ui.row().gap(6).items_center().children(|ui| {
                ui.spinner();
                ui.text(cpui::t!("common-loading")).text_sm().muted();
            });
        } else if let Some(res) = &state.settings.connection_result {
            match res {
                Ok(version) => {
                    ui.text(cpui::t!(
                        "settings-test-connection-ok",
                        version = version.as_str()
                    ))
                    .text_sm()
                    .text_color(semantic.emerald);
                }
                Err(err) => {
                    ui.text(cpui::t!(
                        "settings-test-connection-err",
                        error = err.as_str()
                    ))
                    .text_sm()
                    .text_color(semantic.rose);
                }
            }
        }

        let prev_choice = state.settings.remote_choice;
        form_row(ui, cpui::t!("settings-remote-mode-label"), |ui| {
            ui.segmented(&mut state.settings.remote_choice)
                .small()
                .children(|group| {
                    group.item(RemoteModeChoice::Auto, cpui::t!("settings-remote-auto"));
                    group.item(
                        RemoteModeChoice::Disabled,
                        cpui::t!("settings-remote-disabled"),
                    );
                    group.item(
                        RemoteModeChoice::CustomDistro,
                        cpui::t!("settings-remote-custom"),
                    );
                });
        });
        if state.settings.remote_choice != prev_choice {
            match state.settings.remote_choice {
                RemoteModeChoice::Auto => {
                    config.remote_mode = RemoteMode::Auto;
                    save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
                }
                RemoteModeChoice::Disabled => {
                    config.remote_mode = RemoteMode::Disabled;
                    save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
                }
                RemoteModeChoice::CustomDistro => {
                    let distro = state.settings.remote_distro_input.trim().to_owned();
                    config.remote_mode = RemoteMode::Distro(distro);
                    save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
                }
            }
        }

        if state.settings.remote_choice == RemoteModeChoice::CustomDistro {
            form_row(ui, cpui::t!("settings-remote-distro-label"), |ui| {
                ui.text_input(&mut state.settings.remote_distro_input)
                    .placeholder("Ubuntu")
                    .mono()
                    .small()
                    .w(220);
                if ui
                    .button(cpui::t!("action-save"))
                    .outline()
                    .small()
                    .clicked()
                {
                    let distro = state.settings.remote_distro_input.trim().to_owned();
                    config.remote_mode = RemoteMode::Distro(distro);
                    save_notice = Some(LocalizedNotice::RemoteDistroSaved);
                }
            });
        }
    });

    // Window, Tray & Refresh card.
    ui.card().w_fill().p(16).gap(12).children(|ui| {
        ui.text(cpui::t!("settings-tray-title")).font_semibold();

        let mut close_to_tray = config.close_to_tray;
        ui.row().w_fill().items_center().gap(10).children(|ui| {
            ui.switch(&mut close_to_tray, cpui::t!("settings-close-to-tray-label"));
            info_tip(
                ui,
                "tip-close-to-tray",
                "close_to_tray",
                &cpui::t!("settings-close-to-tray-help").to_string(),
            );
        });
        if close_to_tray != config.close_to_tray {
            config.close_to_tray = close_to_tray;
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }

        let mut mini_panel = config.tray_mini_panel;
        ui.row().w_fill().items_center().gap(10).children(|ui| {
            ui.switch(&mut mini_panel, cpui::t!("settings-mini-panel-label"));
            info_tip(
                ui,
                "tip-mini-panel",
                "tray_mini_panel",
                &cpui::t!("settings-mini-panel-help").to_string(),
            );
        });
        if mini_panel != config.tray_mini_panel {
            config.tray_mini_panel = mini_panel;
            if let Some(tray) = tray {
                tray.set_mini_panel_enabled(mini_panel);
            }
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }

        let mut start_minimized = config.start_minimized;
        ui.row().w_fill().items_center().gap(10).children(|ui| {
            ui.switch(
                &mut start_minimized,
                cpui::t!("settings-start-minimized-label"),
            );
            info_tip(
                ui,
                "tip-start-minimized",
                "start_minimized",
                &cpui::t!("settings-start-minimized-help").to_string(),
            );
        });
        if start_minimized != config.start_minimized {
            config.start_minimized = start_minimized;
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }

        let mut refresh_secs = config.auto_refresh_secs.clamp(2, 300);
        form_row(ui, cpui::t!("settings-refresh-interval-label"), |ui| {
            ui.number_input(&mut refresh_secs, 2..=300).small().w(120);
            ui.text(cpui::t!("settings-seconds-unit")).text_sm().muted();
        });
        if refresh_secs != config.auto_refresh_secs {
            config.auto_refresh_secs = refresh_secs;
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }
    });

    // Notifications & Endpoints card.
    ui.card().w_fill().p(16).gap(12).children(|ui| {
        ui.text(cpui::t!("settings-notifications-title"))
            .font_semibold();

        let mut notif_enabled = config.notifications.enabled;
        ui.switch(&mut notif_enabled, cpui::t!("settings-notif-master-label"));
        if notif_enabled != config.notifications.enabled {
            config.notifications.enabled = notif_enabled;
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }

        let mut container_events = config.notifications.container_events;
        ui.switch(
            &mut container_events,
            cpui::t!("settings-notif-containers-label"),
        )
        .disabled(!config.notifications.enabled);
        if container_events != config.notifications.container_events {
            config.notifications.container_events = container_events;
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }

        let mut update_available = config.notifications.update_available;
        ui.switch(
            &mut update_available,
            cpui::t!("settings-notif-updates-label"),
        )
        .disabled(!config.notifications.enabled);
        if update_available != config.notifications.update_available {
            config.notifications.update_available = update_available;
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }

        let mut operation_errors = config.notifications.operation_errors;
        ui.switch(
            &mut operation_errors,
            cpui::t!("settings-notif-errors-label"),
        )
        .disabled(!config.notifications.enabled);
        if operation_errors != config.notifications.operation_errors {
            config.notifications.operation_errors = operation_errors;
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }

        ui.separator();

        let mut favicon_enabled = config.favicon_enabled;
        ui.row().w_fill().items_center().gap(10).children(|ui| {
            ui.switch(&mut favicon_enabled, cpui::t!("settings-favicon-label"));
            info_tip(
                ui,
                "tip-favicon",
                "favicon_enabled",
                &cpui::t!("settings-favicon-help").to_string(),
            );
        });
        if favicon_enabled != config.favicon_enabled {
            config.favicon_enabled = favicon_enabled;
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }
    });

    // About & Updates card (Hare-style).
    ui.card().w_fill().p(16).gap(12).children(|ui| {
        ui.text(cpui::t!("settings-updates-title")).font_semibold();

        let mut check_startup = config.check_update_on_startup;
        ui.row().w_fill().items_center().gap(10).children(|ui| {
            ui.switch(&mut check_startup, cpui::t!("settings-check-startup-label"));
            info_tip(
                ui,
                "tip-check-startup",
                "check_update_on_startup",
                &cpui::t!("settings-check-startup-help").to_string(),
            );
        });
        if check_startup != config.check_update_on_startup {
            config.check_update_on_startup = check_startup;
            save_notice.get_or_insert(LocalizedNotice::ConfigSaved);
        }

        ui.row().w_fill().items_center().gap(12).children(|ui| {
            ui.text(format!(
                "{}: v{}",
                cpui::t!("settings-version-label"),
                env!("CARGO_PKG_VERSION")
            ))
            .text_sm()
            .mono();
            let kind_label = match install_kind {
                InstallKind::WindowsInstaller => cpui::t!("settings-install-kind-installer"),
                InstallKind::WindowsPortable => cpui::t!("settings-install-kind-portable"),
            };
            badge_pill(
                ui,
                kind_label,
                ui.theme().muted,
                ui.theme().muted_foreground,
            );
        });

        match update_state {
            UpdateState::Idle => {
                ui.text(cpui::t!("settings-update-idle")).text_sm().muted();
                if ui
                    .button(cpui::t!("action-check-updates"))
                    .outline()
                    .small()
                    .clicked()
                {
                    pending_cmds.push(AppCommand::CheckUpdates { manual: true });
                }
            }
            UpdateState::Checking => {
                ui.row().gap(8).items_center().children(|ui| {
                    ui.spinner();
                    ui.text(cpui::t!("settings-update-checking"))
                        .text_sm()
                        .muted();
                });
            }
            UpdateState::UpToDate { .. } => {
                ui.row().gap(10).items_center().children(|ui| {
                    badge_pill(
                        ui,
                        cpui::t!("settings-update-up-to-date"),
                        SemanticColors::pill_bg(semantic.emerald, is_dark),
                        SemanticColors::pill_fg(semantic.emerald, is_dark),
                    );
                    if ui
                        .button(cpui::t!("action-check-updates"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        pending_cmds.push(AppCommand::CheckUpdates { manual: true });
                    }
                });
            }
            UpdateState::Available(release) => {
                ui.text(cpui::t!(
                    "settings-update-available",
                    version = release.version.as_str()
                ))
                .font_semibold()
                .text_color(semantic.cyan);
                if !release.notes.trim().is_empty() {
                    let muted_bg = ui.theme().muted;
                    ui.scroll()
                        .w_fill()
                        .max_h(120)
                        .p(8)
                        .rounded_sm()
                        .bg(muted_bg)
                        .bordered()
                        .children(|ui| {
                            ui.text(&release.notes).text_sm().muted();
                        });
                }
                ui.row().gap(8).items_center().children(|ui| {
                    if install_kind.supports_auto_install() && release.installer_asset.is_some() {
                        if ui
                            .button(cpui::t!("action-download-install"))
                            .primary()
                            .small()
                            .icon(IconName::Download)
                            .clicked()
                        {
                            pending_cmds.push(AppCommand::DownloadAndInstallUpdate);
                        }
                    } else if ui
                        .button(cpui::t!("action-open-release-page"))
                        .primary()
                        .small()
                        .icon(IconName::ExternalLink)
                        .clicked()
                    {
                        pending_cmds.push(AppCommand::OpenUrl(release.release_url.clone()));
                    }
                });
            }
            UpdateState::Downloading {
                release,
                downloaded_bytes,
                total_bytes,
            } => {
                let fraction = total_bytes
                    .filter(|t| *t > 0)
                    .map(|t| (*downloaded_bytes as f64 / t as f64).clamp(0.0, 1.0));
                let pct = fraction.map(|f| (f * 100.0).round() as u64).unwrap_or(0);
                ui.text(cpui::t!(
                    "settings-update-downloading",
                    version = release.version.as_str(),
                    percent = pct
                ))
                .text_sm();
                ui.progress(fraction).w_fill();
                let size_label = match total_bytes {
                    Some(total) => format!(
                        "{} / {}",
                        format_bytes(*downloaded_bytes),
                        format_bytes(*total)
                    ),
                    None => format_bytes(*downloaded_bytes),
                };
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text(size_label).mono().text_sm().muted();
                    ui.spacer();
                    if ui
                        .button(cpui::t!("action-cancel"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        pending_cmds.push(AppCommand::CancelUpdateDownload);
                    }
                });
            }
            UpdateState::Installing { release } => {
                ui.row().gap(8).items_center().children(|ui| {
                    ui.spinner();
                    ui.text(cpui::t!(
                        "settings-update-installing",
                        version = release.version.as_str()
                    ))
                    .text_sm();
                });
            }
            UpdateState::Failed {
                stage,
                message,
                release,
            } => {
                ui.text(cpui::t!(
                    "settings-update-failed",
                    message = message.as_str()
                ))
                .text_sm()
                .text_color(semantic.rose);
                ui.row().gap(8).items_center().children(|ui| {
                    if ui
                        .button(cpui::t!("action-retry"))
                        .primary()
                        .small()
                        .clicked()
                    {
                        match stage {
                            UpdateFailureStage::Check => {
                                pending_cmds.push(AppCommand::CheckUpdates { manual: true });
                            }
                            UpdateFailureStage::Download | UpdateFailureStage::Install => {
                                if install_kind.supports_auto_install()
                                    && release
                                        .as_ref()
                                        .is_some_and(|r| r.installer_asset.is_some())
                                {
                                    pending_cmds.push(AppCommand::DownloadAndInstallUpdate);
                                } else {
                                    pending_cmds.push(AppCommand::CheckUpdates { manual: true });
                                }
                            }
                        }
                    }
                    if let Some(rel) = release
                        && ui
                            .button(cpui::t!("action-open-release-page"))
                            .outline()
                            .small()
                            .icon(IconName::ExternalLink)
                            .clicked()
                    {
                        pending_cmds.push(AppCommand::OpenUrl(rel.release_url.clone()));
                    }
                });
            }
        }

        ui.separator();

        // Diagnostics bundle export.
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(cpui::t!("settings-diagnostics-label"))
                .text_sm()
                .font_medium();
            ui.spacer();
            if ui
                .button(cpui::t!("settings-diagnostics-copy-btn"))
                .outline()
                .small()
                .icon(IconName::Copy)
                .disabled(state.settings.diagnostics_busy)
                .clicked()
            {
                state.settings.diagnostics_busy = true;
                pending_cmds.push(AppCommand::ExportDiagnostics {
                    copy_to_clipboard: true,
                    output_path: None,
                });
            }
            if ui
                .button(cpui::t!("settings-diagnostics-save-btn"))
                .outline()
                .small()
                .icon(IconName::Archive)
                .disabled(state.settings.diagnostics_busy)
                .clicked()
            {
                ui.show_file_dialog(
                    DIAGNOSTICS_SAVE_PICKER,
                    FileDialog::save_file()
                        .title(cpui::t!("settings-diagnostics-save-btn").to_string())
                        .filter("Text report", &["txt"]),
                );
            }
        });
    });

    save_notice
}

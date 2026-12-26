#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Context;
use cpui::Options;
use parking_lot::{Mutex, RwLock};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use wslc_core::{
    ActivityStore, AppConfig, AppPaths, CheckTrigger, ComposeEngine, ConfigStore,
    ContainerFilesService, DOCKER_HUB_HOST, DiagnosticsExporter, DiagnosticsInput,
    DiskUsageAnalyzer, FaviconCache, MonitorConfig, ProfileStore, RegistryEntry, RegistryMirror,
    RegistryStore, SessionSettingsStore, StatusMonitor, UiNotifier, UpdateManager,
};
use wslc_driver::{
    CapabilityProbe, CliWslcDriver, LogsOptions, ProcessExecutor, PruneOptions,
    RegistryCredentials, RemoteBridge, RemoteMode, RemoteStatus, WslcDriver, is_remote_volume,
    mode_from_env,
};
use wslc_gui::error_ux::{OperationKind, is_not_logged_in_error};
use wslc_gui::i18n;
use wslc_gui::logging;
use wslc_gui::shell::{WslcGuiApp, main_window_options};
use wslc_gui::state::{
    AppCommand, AppEvent, AppServices, LocalizedNotice, ToastLevel, WakerUiNotifier,
};
use wslc_gui::tasks::TaskOutcome;
use wslc_platform::{
    ChildProcessJob, SingleInstanceGuard, SingleInstanceOutcome, TrayController,
    WindowsPlatformHost, WindowsToast,
};

const APP_ID: &str = "1gcat.wslc-gui";

fn main() -> anyhow::Result<()> {
    let second_instance_wake = Arc::new(AtomicBool::new(false));
    let notifier = Arc::new(WakerUiNotifier::new());

    let wake_flag = Arc::clone(&second_instance_wake);
    let wake_notifier = Arc::clone(&notifier);
    let single_instance = match SingleInstanceGuard::acquire(
        APP_ID,
        Arc::new(move || {
            wake_flag.store(true, Ordering::Release);
            wake_notifier.wake();
        }),
    ) {
        Ok(SingleInstanceOutcome::Primary(guard)) => Some(guard),
        Ok(SingleInstanceOutcome::SecondarySignaled) => {
            return Ok(());
        }
        Err(err) => {
            eprintln!("wslc-gui: single-instance guard unavailable: {err}");
            None
        }
    };

    let paths = AppPaths::resolve();
    let _log_guard = logging::init_logging(&paths.logs_dir())?;
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        logs_dir = %paths.logs_dir().display(),
        "starting wslc-gui"
    );

    let config_store = ConfigStore::from_paths(&paths);
    let load_outcome = config_store.load();
    let config = load_outcome.config;
    let corrupt_backup = load_outcome.recovered_corrupt_backup;

    i18n::init_translations(config.language);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("wslc-tokio")
        .build()
        .context("failed to initialize Tokio runtime")?;

    let executor = match ChildProcessJob::new() {
        Ok(job) => ProcessExecutor::new(job),
        Err(err) => {
            tracing::warn!(error = %err, "Win32 Job Object unavailable; continuing without kill-on-close");
            ProcessExecutor::new(Arc::new(wslc_driver::NoopProcessJobHook))
        }
    };

    let wslc_exe = config
        .wslc_path
        .clone()
        .unwrap_or_else(|| PathBuf::from("wslc.exe"));
    let remote_mode = resolve_effective_remote_mode(&config.remote_mode);
    let remote_bridge =
        RemoteBridge::new(wslc_exe.clone(), executor.clone()).with_mode(remote_mode);
    let probe = CapabilityProbe::new(executor.clone());
    let driver: Arc<dyn WslcDriver> = Arc::new(
        CliWslcDriver::new(wslc_exe, executor.clone(), probe)
            .with_remote_bridge(remote_bridge.clone()),
    );

    let activity = Arc::new(ActivityStore::new(paths.activity_file()));
    let compose = ComposeEngine::new(paths.clone(), Arc::clone(&driver));
    let profile_store = ProfileStore::from_paths(&paths);
    let registry_store = RegistryStore::from_paths(&paths);
    let settings_store = SessionSettingsStore::from_paths(&paths);
    let favicon_cache = FaviconCache::new(&paths).ok();

    let tray_muted = Arc::new(AtomicBool::new(!config.notifications.enabled));
    let toast = Arc::new(WindowsToast::with_muted(
        APP_ID,
        config.notifications.clone(),
        Arc::clone(&tray_muted),
    ));

    let tray = match TrayController::new(
        i18n::tray_labels_for(config.language),
        Arc::clone(&notifier) as Arc<dyn UiNotifier>,
        config.tray_mini_panel,
        Arc::clone(&tray_muted),
        config.theme,
    ) {
        Ok(controller) => Some(controller),
        Err(err) => {
            tracing::warn!(error = %err, "system tray icon unavailable");
            let _ = wslc_platform::apply_tray_menu_theme(None, config.theme);
            None
        }
    };
    let tray_handle = tray.as_ref().map(TrayController::handle);

    let quit_requested = Arc::new(AtomicBool::new(false));
    let quit_flag = Arc::clone(&quit_requested);
    let quit_notifier = Arc::clone(&notifier);
    let host: Arc<dyn wslc_core::PlatformHost> = Arc::new(WindowsPlatformHost::new(
        tray_handle.clone(),
        Arc::clone(&toast),
        Arc::new(move || {
            quit_flag.store(true, Ordering::Release);
            quit_notifier.wake();
        }),
    ));

    let monitor_config = MonitorConfig {
        fallback_poll_interval: fallback_poll_duration(&config),
        ..MonitorConfig::default()
    };
    let monitor = Arc::new(
        StatusMonitor::new(
            Arc::clone(&driver),
            Arc::clone(&activity),
            Arc::clone(&host),
            Arc::clone(&notifier) as Arc<dyn UiNotifier>,
        )
        .with_config(monitor_config)
        .with_compose_engine(compose.clone()),
    );
    let updater = Arc::new(UpdateManager::new());

    let (command_tx, command_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = std::sync::mpsc::channel();

    let services = AppServices {
        driver: Arc::clone(&driver),
        monitor: Arc::clone(&monitor),
        updater: Arc::clone(&updater),
        activity: Arc::clone(&activity),
        paths: paths.clone(),
        config_store: config_store.clone(),
        host: Arc::clone(&host),
        notifier: Arc::clone(&notifier),
        tray_muted: Arc::clone(&tray_muted),
        tray_handle,
        quit_requested,
    };

    let _rt_guard = runtime.enter();
    monitor.start();
    if config.check_update_on_startup {
        updater.check_for_updates(
            CheckTrigger::Startup,
            Arc::clone(&host),
            Arc::clone(&notifier) as Arc<dyn UiNotifier>,
        );
    }

    spawn_command_worker(
        command_rx,
        event_tx,
        driver,
        executor,
        remote_bridge,
        compose,
        activity,
        profile_store,
        registry_store,
        settings_store,
        paths,
        favicon_cache,
        config.clone(),
        monitor.clone(),
        updater,
        config_store,
        host,
        toast,
        notifier,
    );

    let start_minimized = config.start_minimized;
    let has_tray = tray.is_some();
    let options: Options = main_window_options(&config);
    let app = WslcGuiApp::new(
        services,
        config,
        tray,
        single_instance,
        second_instance_wake,
        corrupt_backup,
        command_tx,
        event_rx,
    );

    drop(_rt_guard);

    let run_result = if wslc_gui::shell::should_start_in_background(start_minimized, has_tray) {
        tracing::info!("launching in background (start_minimized = true)");
        cpui::run_in_background(options, app)
    } else {
        if start_minimized && !has_tray {
            tracing::warn!(
                "start_minimized requested without an active tray icon; opening main window"
            );
        }
        cpui::run(options, app)
    };

    monitor.shutdown();
    runtime.block_on(monitor.wait_stopped());

    if let Err(err) = run_result {
        tracing::error!(error = %err, "cpui event loop exited with error");
        return Err(anyhow::anyhow!("{err}"));
    }

    Ok(())
}

fn resolve_effective_remote_mode(configured: &RemoteMode) -> RemoteMode {
    match configured {
        RemoteMode::Auto => mode_from_env(|key| std::env::var(key).ok()),
        explicit => explicit.clone(),
    }
}

fn fallback_poll_duration(config: &AppConfig) -> Duration {
    Duration::from_secs(config.auto_refresh_secs.clamp(2, 300))
}

#[derive(Clone)]
struct WorkerCtx {
    event_tx: std::sync::mpsc::Sender<AppEvent>,
    driver: Arc<dyn WslcDriver>,
    executor: ProcessExecutor,
    remote_bridge: RemoteBridge,
    last_remote_status: Arc<Mutex<Option<RemoteStatus>>>,
    compose_engine: ComposeEngine,
    activity: Arc<ActivityStore>,
    profile_store: ProfileStore,
    registry_store: RegistryStore,
    settings_store: SessionSettingsStore,
    paths: AppPaths,
    host: Arc<dyn wslc_core::PlatformHost>,
    updater: Arc<UpdateManager>,
    favicon_cache: Option<FaviconCache>,
    config: Arc<RwLock<AppConfig>>,
    monitor: Arc<StatusMonitor>,
    config_store: ConfigStore,
    files_service: ContainerFilesService,
    notifier: Arc<WakerUiNotifier>,
    active_tasks: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    fallback_task_id: Arc<AtomicU64>,
}

impl WorkerCtx {
    fn sync_remote_status(&self) {
        let status = self.remote_bridge.status();
        let mut last = self.last_remote_status.lock();
        if last.as_ref() != Some(&status) {
            *last = Some(status.clone());
            drop(last);
            let _ = self.event_tx.send(AppEvent::RemoteStatusUpdated(status));
            self.notifier.wake();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_command_worker(
    mut command_rx: mpsc::UnboundedReceiver<AppCommand>,
    event_tx: std::sync::mpsc::Sender<AppEvent>,
    driver: Arc<dyn WslcDriver>,
    executor: ProcessExecutor,
    remote_bridge: RemoteBridge,
    compose_engine: ComposeEngine,
    activity: Arc<ActivityStore>,
    profile_store: ProfileStore,
    registry_store: RegistryStore,
    settings_store: SessionSettingsStore,
    paths: AppPaths,
    favicon_cache: Option<FaviconCache>,
    initial_config: AppConfig,
    monitor: Arc<StatusMonitor>,
    updater: Arc<UpdateManager>,
    config_store: ConfigStore,
    host: Arc<dyn wslc_core::PlatformHost>,
    toast: Arc<WindowsToast>,
    notifier: Arc<WakerUiNotifier>,
) {
    tokio::spawn(async move {
        let ui_notifier: Arc<dyn UiNotifier> = notifier.clone();
        let ctx = WorkerCtx {
            event_tx,
            driver,
            executor,
            remote_bridge,
            last_remote_status: Arc::new(Mutex::new(None)),
            compose_engine,
            activity,
            profile_store,
            registry_store,
            settings_store,
            paths,
            host: Arc::clone(&host),
            updater: Arc::clone(&updater),
            favicon_cache,
            config: Arc::new(RwLock::new(initial_config)),
            monitor,
            config_store,
            files_service: ContainerFilesService::new(),
            notifier,
            active_tasks: Arc::new(Mutex::new(HashMap::new())),
            fallback_task_id: Arc::new(AtomicU64::new(100_000)),
        };
        let mut active_log_task: Option<JoinHandle<()>> = None;

        // Publish initial remote status immediately.
        ctx.sync_remote_status();

        while let Some(cmd) = command_rx.recv().await {
            ctx.sync_remote_status();

            // Lightweight coordinator commands execute inline so they are never blocked
            // by slow CLI pulls, builds, saves, or file transfers.
            match cmd {
                AppCommand::Refresh => {
                    ctx.monitor.request_refresh();
                }
                AppCommand::StopContainerLogs => {
                    if let Some(task) = active_log_task.take() {
                        task.abort();
                    }
                }
                AppCommand::CancelTask { task_id } => {
                    if let Some(token) = ctx.active_tasks.lock().get(&task_id).cloned() {
                        token.cancel();
                    }
                }
                AppCommand::FetchContainerLogs {
                    key,
                    tail,
                    since,
                    until,
                    timestamps,
                    follow,
                } => {
                    if let Some(task) = active_log_task.take() {
                        task.abort();
                    }
                    let c = ctx.clone();
                    active_log_task = Some(tokio::spawn(async move {
                        let _ = c
                            .event_tx
                            .send(AppEvent::ContainerLogsReset { key: key.clone() });
                        c.notifier.wake();
                        let opts = LogsOptions {
                            container: key.id.clone(),
                            follow,
                            tail,
                            timestamps,
                            details: false,
                            since,
                            until,
                        };
                        match c.driver.container_logs_stream(&key.session, &opts).await {
                            Ok(mut stream) => {
                                while let Some(line) = stream.next_line().await {
                                    let _ = c.event_tx.send(AppEvent::ContainerLogLine {
                                        key: key.clone(),
                                        line,
                                    });
                                    c.notifier.wake();
                                }
                                let _ = c
                                    .event_tx
                                    .send(AppEvent::ContainerLogsEnded { key, error: None });
                                c.notifier.wake();
                            }
                            Err(err) => {
                                let _ = c.event_tx.send(AppEvent::ContainerLogsEnded {
                                    key,
                                    error: Some(err.to_string()),
                                });
                                c.notifier.wake();
                            }
                        }
                        c.sync_remote_status();
                    }));
                }
                AppCommand::CheckUpdates { manual } => {
                    let trigger = if manual {
                        CheckTrigger::Manual
                    } else {
                        CheckTrigger::Startup
                    };
                    updater.check_for_updates(trigger, Arc::clone(&host), Arc::clone(&ui_notifier));
                }
                AppCommand::DownloadAndInstallUpdate => {
                    updater.download_and_install(Arc::clone(&host), Arc::clone(&ui_notifier));
                }
                AppCommand::CancelUpdateDownload => {
                    updater.cancel_download();
                }
                AppCommand::OpenUrl(url) => {
                    if let Err(err) = host.open_url(&url) {
                        emit_op_error(
                            &ctx.event_tx,
                            &ctx.notifier,
                            OperationKind::OpenUrl,
                            Some(url),
                            err,
                            false,
                            None,
                        );
                    }
                }
                AppCommand::OpenPath(path) => {
                    if let Err(err) = host.open_path(&path) {
                        emit_op_error(
                            &ctx.event_tx,
                            &ctx.notifier,
                            OperationKind::OpenPath,
                            Some(path.display().to_string()),
                            err,
                            false,
                            None,
                        );
                    }
                }
                AppCommand::SaveConfig(cfg) => {
                    *ctx.config.write() = cfg.clone();
                    toast.update_settings(cfg.notifications.clone());
                    let effective_mode = resolve_effective_remote_mode(&cfg.remote_mode);
                    ctx.remote_bridge.set_mode(effective_mode);
                    ctx.sync_remote_status();
                    ctx.monitor
                        .set_fallback_poll_interval(fallback_poll_duration(&cfg));
                    let c = ctx.clone();
                    tokio::spawn(async move {
                        let res = c.config_store.save(&cfg).map_err(|e| e.to_string());
                        let _ = c.event_tx.send(AppEvent::ConfigSaved(res));
                        c.notifier.wake();
                    });
                }
                AppCommand::SetTheme(_)
                | AppCommand::SetLanguage(_)
                | AppCommand::SetCompactDensity(_)
                | AppCommand::SetMuteNotifications(_)
                | AppCommand::Quit => {}
                // All CLI/IO operations spawn independently so long mutations never block
                // cancellation, refreshes, config updates, or quick actions.
                other => {
                    let c = ctx.clone();
                    tokio::spawn(async move {
                        execute_async_command(&c, other).await;
                        c.sync_remote_status();
                    });
                }
            }
        }
    });
}

async fn execute_async_command(ctx: &WorkerCtx, cmd: AppCommand) {
    match cmd {
        AppCommand::StartContainer(key) => {
            let res = ctx.driver.container_start(&key.session, &key.id).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::StartContainer,
                Some(key.id),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::StopContainer(key) => {
            ctx.monitor.record_self_initiated_stop(&key);
            let res = ctx.driver.container_stop(&key.session, &key.id, None).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::StopContainer,
                Some(key.id),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::RestartContainer(key) => {
            ctx.monitor.record_self_initiated_stop(&key);
            let res = ctx
                .driver
                .container_restart(&key.session, &key.id, None)
                .await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::RestartContainer,
                Some(key.id),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::KillContainer(key) => {
            ctx.monitor.record_self_initiated_stop(&key);
            let res = ctx.driver.container_kill(&key.session, &key.id, None).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::KillContainer,
                Some(key.id),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::RemoveContainer { key, force } => {
            ctx.monitor.record_self_initiated_stop(&key);
            let res = ctx
                .driver
                .container_remove(&key.session, &key.id, force, false)
                .await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::RemoveContainer,
                Some(key.id),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::PruneContainers { session } => {
            let opts = PruneOptions {
                force: true,
                ..Default::default()
            };
            let res = ctx.driver.container_prune(&session, &opts).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::PruneContainers,
                Some(session.display_name().to_owned()),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::RunContainer {
            session,
            mut options,
            bypass_mirror,
        } => {
            let raw_image = options.image.clone();
            let mut mirror_used = false;
            if !bypass_mirror {
                let mirror = ctx.config.read().registry_mirror.clone();
                let rewritten =
                    RegistryMirror::rewrite_image_ref(&options.image, mirror.as_deref());
                mirror_used = rewritten.rewritten;
                options.image = rewritten.resolved;
            }
            let effective_image = options.image.clone();
            let res = ctx.driver.container_run(&session, &options).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::RunContainer,
                Some(effective_image),
                res,
                mirror_used,
                Some(format!("op-run-{raw_image}")),
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::SaveRunProfile(profile) => {
            let profile_name = profile.name.clone();
            let res = ctx
                .profile_store
                .upsert(profile)
                .and_then(|()| ctx.profile_store.list());
            match res {
                Ok(list) => {
                    let _ = ctx.event_tx.send(AppEvent::ProfilesUpdated(list));
                    let _ = ctx.event_tx.send(AppEvent::LocalizedToast {
                        level: ToastLevel::Success,
                        notice: LocalizedNotice::OperationSucceeded {
                            op: OperationKind::SaveProfile,
                            target: Some(profile_name),
                        },
                        toast_key: None,
                        replace_toast_key: None,
                    });
                }
                Err(err) => {
                    emit_op_error(
                        &ctx.event_tx,
                        &ctx.notifier,
                        OperationKind::SaveProfile,
                        Some(profile_name),
                        err,
                        false,
                        None,
                    );
                    return;
                }
            }
            ctx.notifier.wake();
        }
        AppCommand::DeleteRunProfile(name) => {
            let res = ctx
                .profile_store
                .delete(&name)
                .and_then(|_| ctx.profile_store.list());
            match res {
                Ok(list) => {
                    let _ = ctx.event_tx.send(AppEvent::ProfilesUpdated(list));
                    let _ = ctx.event_tx.send(AppEvent::LocalizedToast {
                        level: ToastLevel::Success,
                        notice: LocalizedNotice::OperationSucceeded {
                            op: OperationKind::DeleteProfile,
                            target: Some(name),
                        },
                        toast_key: None,
                        replace_toast_key: None,
                    });
                }
                Err(err) => {
                    emit_op_error(
                        &ctx.event_tx,
                        &ctx.notifier,
                        OperationKind::DeleteProfile,
                        Some(name),
                        err,
                        false,
                        None,
                    );
                    return;
                }
            }
            ctx.notifier.wake();
        }
        AppCommand::ExecInteractive { key, shell_cmd } => {
            let res = ctx
                .driver
                .container_exec_interactive(&key.session, &key.id, &shell_cmd);
            if let Err(err) = res {
                emit_op_error(
                    &ctx.event_tx,
                    &ctx.notifier,
                    OperationKind::ExecContainer,
                    Some(key.id),
                    err,
                    false,
                    None,
                );
            }
        }
        AppCommand::AttachInteractive(key) => {
            let res = ctx
                .driver
                .container_attach_interactive(&key.session, &key.id);
            if let Err(err) = res {
                emit_op_error(
                    &ctx.event_tx,
                    &ctx.notifier,
                    OperationKind::AttachContainer,
                    Some(key.id),
                    err,
                    false,
                    None,
                );
            }
        }
        AppCommand::ExportContainer { key, output_path } => {
            let res = ctx
                .driver
                .container_export(&key.session, &key.id, &output_path)
                .await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::ExportContainer,
                Some(output_path.display().to_string()),
                res,
                false,
                None,
            );
        }
        AppCommand::FetchContainerInspect(key) => {
            let res = ctx
                .driver
                .container_inspect(&key.session, &key.id)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx
                .event_tx
                .send(AppEvent::ContainerInspectLoaded { key, result: res });
            ctx.notifier.wake();
        }
        AppCommand::FetchContainerDiff(key) => {
            let res = ctx
                .driver
                .container_diff(&key.session, &key.id)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx
                .event_tx
                .send(AppEvent::ContainerDiffLoaded { key, result: res });
            ctx.notifier.wake();
        }
        AppCommand::ListContainerFiles { key, path } => {
            let res = ctx
                .files_service
                .list_dir_running(&*ctx.driver, &key, &path)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::ContainerFilesListed {
                key,
                path,
                result: res,
            });
            ctx.notifier.wake();
        }
        AppCommand::PreviewContainerFile { key, path } => {
            let res = ctx
                .files_service
                .preview_text_file(&*ctx.driver, &key, &path)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::ContainerFilePreviewLoaded {
                key,
                path,
                result: res,
            });
            ctx.notifier.wake();
        }
        AppCommand::DownloadContainerFile {
            key,
            container_path,
            dest_dir,
            relative_name,
            follow_link,
        } => {
            let res = ctx
                .files_service
                .download_path_with_options(
                    &*ctx.driver,
                    &key,
                    &container_path,
                    &dest_dir,
                    &relative_name,
                    follow_link,
                )
                .await
                .map_err(|e| e.to_string());
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::DownloadFile,
                Some(relative_name),
                res,
                false,
                None,
            );
        }
        AppCommand::UploadContainerFile {
            key,
            host_source,
            container_dest,
            follow_link,
        } => {
            let res = ctx
                .files_service
                .upload_path_with_options(
                    &*ctx.driver,
                    &key,
                    &host_source,
                    &container_dest,
                    follow_link,
                )
                .await
                .map_err(|e| e.to_string());
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::UploadFile,
                Some(container_dest),
                res,
                false,
                None,
            );
        }
        AppCommand::PullImage {
            task_id,
            session,
            mut options,
            bypass_mirror,
        } => {
            let tid =
                task_id.unwrap_or_else(|| ctx.fallback_task_id.fetch_add(1, Ordering::Relaxed));
            let raw_image = options.image.clone();
            let mut mirror_used = false;
            if !bypass_mirror {
                let mirror = ctx.config.read().registry_mirror.clone();
                let rewritten =
                    RegistryMirror::rewrite_image_ref(&options.image, mirror.as_deref());
                mirror_used = rewritten.rewritten;
                options.image = rewritten.resolved;
            }
            let effective_image = options.image.clone();
            let replace_toast_key = Some(format!("op-pull-{raw_image}"));

            let cancel_token = CancellationToken::new();
            ctx.active_tasks.lock().insert(tid, cancel_token.clone());

            struct ActiveTaskGuard {
                map: Arc<Mutex<HashMap<u64, CancellationToken>>>,
                id: u64,
            }
            impl Drop for ActiveTaskGuard {
                fn drop(&mut self) {
                    self.map.lock().remove(&self.id);
                }
            }
            let _task_guard = ActiveTaskGuard {
                map: Arc::clone(&ctx.active_tasks),
                id: tid,
            };

            match ctx.driver.image_pull_stream(&session, &options).await {
                Ok(mut stream) => {
                    let mut cancelled = false;
                    loop {
                        tokio::select! {
                            biased;
                            _ = cancel_token.cancelled() => {
                                stream.kill();
                                cancelled = true;
                                break;
                            }
                            maybe_chunk = stream.next_chunk() => {
                                match maybe_chunk {
                                    Some(chunk) => {
                                        let _ = ctx.event_tx.send(AppEvent::TaskOutput {
                                            task_id: tid,
                                            channel: chunk.channel,
                                            text: chunk.text,
                                            carriage_return: chunk.carriage_return,
                                        });
                                        ctx.notifier.wake();
                                    }
                                    None => break,
                                }
                            }
                        }
                    }

                    if cancelled || cancel_token.is_cancelled() {
                        let _ = ctx.event_tx.send(AppEvent::TaskFinished {
                            task_id: tid,
                            outcome: TaskOutcome::Cancelled,
                        });
                        let _ = ctx.event_tx.send(AppEvent::LocalizedToast {
                            level: ToastLevel::Info,
                            notice: LocalizedNotice::PullCancelled { image: raw_image },
                            toast_key: None,
                            replace_toast_key,
                        });
                        ctx.notifier.wake();
                        return;
                    }

                    let res = stream.finish().await;
                    let outcome = match &res {
                        Ok(_) => TaskOutcome::Succeeded,
                        Err(err) => TaskOutcome::Failed(err.to_string()),
                    };
                    let _ = ctx.event_tx.send(AppEvent::TaskFinished {
                        task_id: tid,
                        outcome,
                    });
                    emit_op_result(
                        &ctx.event_tx,
                        &ctx.notifier,
                        OperationKind::PullImage,
                        Some(effective_image),
                        res,
                        mirror_used,
                        replace_toast_key,
                    );
                }
                Err(err) => {
                    let _ = ctx.event_tx.send(AppEvent::TaskFinished {
                        task_id: tid,
                        outcome: TaskOutcome::Failed(err.to_string()),
                    });
                    emit_op_error(
                        &ctx.event_tx,
                        &ctx.notifier,
                        OperationKind::PullImage,
                        Some(effective_image),
                        err,
                        mirror_used,
                        replace_toast_key,
                    );
                }
            }
            ctx.monitor.request_refresh();
        }
        AppCommand::BuildImage { session, options } => {
            let target = options
                .tags
                .first()
                .cloned()
                .or_else(|| Some(options.context_dir.clone()));
            let res = ctx.driver.image_build(&session, &options).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::BuildImage,
                target,
                res,
                false,
                Some("op-build".to_owned()),
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::TagImage {
            session,
            source,
            target,
        } => {
            let res = ctx.driver.image_tag(&session, &source, &target).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::TagImage,
                Some(target),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::PushImage { session, options } => {
            let target = options.image.clone();
            let res = ctx.driver.image_push(&session, &options).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::PushImage,
                Some(target.clone()),
                res,
                false,
                Some(format!("op-push-{target}")),
            );
        }
        AppCommand::SaveImage {
            session,
            images,
            output_path,
        } => {
            let res = ctx.driver.image_save(&session, &images, &output_path).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::SaveImage,
                Some(output_path.display().to_string()),
                res,
                false,
                Some("op-save-image".to_owned()),
            );
        }
        AppCommand::LoadImage {
            session,
            input_path,
        } => {
            let res = ctx.driver.image_load(&session, &input_path).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::LoadImage,
                Some(input_path.display().to_string()),
                res,
                false,
                Some("op-load-image".to_owned()),
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::ImportImage {
            session,
            tarball_path,
            image_ref,
        } => {
            let target = image_ref
                .clone()
                .unwrap_or_else(|| tarball_path.display().to_string());
            let res = ctx
                .driver
                .image_import(&session, &tarball_path, image_ref.as_deref())
                .await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::ImportImage,
                Some(target),
                res,
                false,
                Some("op-import-image".to_owned()),
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::InspectImage(key) => {
            let res = ctx
                .driver
                .image_inspect(&key.session, &key.id)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx
                .event_tx
                .send(AppEvent::ImageInspectLoaded { key, result: res });
            ctx.notifier.wake();
        }
        AppCommand::RemoveImage {
            key,
            force,
            no_prune,
        } => {
            let res = ctx
                .driver
                .image_remove(&key.session, &key.id, force, no_prune)
                .await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::RemoveImage,
                Some(key.id),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::PruneImages { session, all } => {
            let opts = PruneOptions {
                all,
                filters: Vec::new(),
                force: true,
            };
            let res = ctx.driver.image_prune(&session, &opts).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::PruneImages,
                Some(session.display_name().to_owned()),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::CreateVolume { session, options } => {
            let target = options.name.clone();
            let res = ctx.driver.volume_create(&session, &options).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::CreateVolume,
                target,
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::InspectVolume(key) => {
            let res = ctx
                .driver
                .volume_inspect(&key.session, &key.id)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx
                .event_tx
                .send(AppEvent::VolumeInspectLoaded { key, result: res });
            ctx.notifier.wake();
        }
        AppCommand::RemoveVolume {
            key,
            force,
            force_unsafe_raw,
        } => {
            let res = if force_unsafe_raw {
                ctx.remote_bridge
                    .remove_volume_safe_with_force(&key.session, &key.id, force, true)
                    .await
                    .map(|_| ())
            } else {
                ctx.driver.volume_remove(&key.session, &key.id, force).await
            };
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::RemoveVolume,
                Some(key.id),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::PruneVolumes {
            session,
            all,
            force_unsafe_raw,
        } => {
            let opts = PruneOptions {
                all,
                filters: Vec::new(),
                force: true,
            };
            let res = if force_unsafe_raw {
                let has_remote = ctx
                    .driver
                    .volume_list(&session)
                    .await
                    .map(|list| list.iter().any(|v| is_remote_volume(&v.name)))
                    .unwrap_or(false);
                ctx.remote_bridge
                    .prune_volumes_safe_with_opts(&session, &opts, has_remote, true)
                    .await
            } else {
                ctx.driver.volume_prune(&session, &opts).await
            };
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::PruneVolumes,
                Some(session.display_name().to_owned()),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::CreateNetwork { session, options } => {
            let target = Some(options.name.clone());
            let res = ctx.driver.network_create(&session, &options).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::CreateNetwork,
                target,
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::InspectNetwork(key) => {
            let res = ctx
                .driver
                .network_inspect(&key.session, &key.id)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx
                .event_tx
                .send(AppEvent::NetworkInspectLoaded { key, result: res });
            ctx.notifier.wake();
        }
        AppCommand::RemoveNetwork(key) => {
            let res = ctx.driver.network_remove(&key.session, &key.id).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::RemoveNetwork,
                Some(key.id),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::PruneNetworks { session } => {
            let opts = PruneOptions {
                force: true,
                ..Default::default()
            };
            let res = ctx.driver.network_prune(&session, &opts).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::PruneNetworks,
                Some(session.display_name().to_owned()),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::ConnectNetwork { session, options } => {
            let target = Some(options.network.clone());
            let res = ctx.driver.network_connect(&session, &options).await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::ConnectNetwork,
                target,
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::DisconnectNetwork {
            session,
            network,
            container,
        } => {
            let res = ctx
                .driver
                .network_disconnect(&session, &network, &container)
                .await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::DisconnectNetwork,
                Some(network),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::ResolveFavicon { url } => {
            let cfg = ctx.config.read().clone();
            if cfg.favicon_enabled
                && let Some(cache) = &ctx.favicon_cache
            {
                let png = cache.fetch(&cfg, &url).await.ok().flatten();
                let _ = ctx.event_tx.send(AppEvent::FaviconLoaded { url, png });
                ctx.notifier.wake();
            }
        }
        AppCommand::StartSession(target) => {
            let label = target.display_name().to_owned();
            let res = ctx.monitor.start_session(target.clone()).await;
            let _ = ctx.event_tx.send(AppEvent::SessionActionFinished {
                target: Some(target),
            });
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::StartSession,
                Some(label),
                res,
                false,
                None,
            );
        }
        AppCommand::TerminateSession(target) => {
            let label = target.display_name().to_owned();
            let res = ctx.monitor.terminate_session(target.clone()).await;
            let _ = ctx.event_tx.send(AppEvent::SessionActionFinished {
                target: Some(target),
            });
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::TerminateSession,
                Some(label),
                res,
                false,
                None,
            );
        }
        AppCommand::ShutdownAllWsl => {
            let res = ctx.monitor.shutdown_all_wsl().await;
            let _ = ctx
                .event_tx
                .send(AppEvent::SessionActionFinished { target: None });
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::ShutdownAllWsl,
                None,
                res,
                false,
                None,
            );
        }
        AppCommand::ComposeImportFile {
            path,
            project_name,
            session,
        } => {
            let target = project_name
                .clone()
                .unwrap_or_else(|| path.display().to_string());
            let res = ctx
                .compose_engine
                .import_file(&path, project_name.as_deref(), session);
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::ComposeImport,
                Some(target),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::ComposeReview { session, name } => {
            let res = match ctx.compose_engine.get_project(&session, &name) {
                Ok(Some(project)) => match ctx.driver.capabilities().await {
                    Ok(caps) => Ok(ctx.compose_engine.review(&project, &caps)),
                    Err(err) => Err(err.to_string()),
                },
                Ok(None) => Err(format!("compose project `{name}` not found")),
                Err(err) => Err(err.to_string()),
            };
            let _ = ctx.event_tx.send(AppEvent::ComposeReviewReady {
                session,
                name,
                result: res,
            });
            ctx.notifier.wake();
        }
        AppCommand::ComposeUp { session, name } => {
            let mirror = ctx.config.read().registry_mirror.clone();
            let mirror_used = mirror.as_deref().is_some_and(|m| !m.trim().is_empty());
            let res = ctx
                .compose_engine
                .up(&session, &name, mirror.as_deref())
                .await
                .map(|_| ())
                .map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::ComposeActionFinished {
                session,
                name: name.clone(),
                result: res.clone(),
            });
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::ComposeUp,
                Some(name),
                res,
                mirror_used,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::ComposeStop { session, name } => {
            let res = ctx
                .compose_engine
                .stop(&session, &name)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::ComposeActionFinished {
                session,
                name: name.clone(),
                result: res.clone(),
            });
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::ComposeStop,
                Some(name),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::ComposeRestart { session, name } => {
            let res = ctx
                .compose_engine
                .restart(&session, &name)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::ComposeActionFinished {
                session,
                name: name.clone(),
                result: res.clone(),
            });
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::ComposeRestart,
                Some(name),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::ComposeDown { session, name } => {
            let res = ctx
                .compose_engine
                .down(&session, &name)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::ComposeActionFinished {
                session,
                name: name.clone(),
                result: res.clone(),
            });
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::ComposeDown,
                Some(name),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::ComposeRebuild { session, name } => {
            let mirror = ctx.config.read().registry_mirror.clone();
            let mirror_used = mirror.as_deref().is_some_and(|m| !m.trim().is_empty());
            let res = ctx
                .compose_engine
                .rebuild(&session, &name, mirror.as_deref())
                .await
                .map(|_| ())
                .map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::ComposeActionFinished {
                session,
                name: name.clone(),
                result: res.clone(),
            });
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::ComposeRebuild,
                Some(name),
                res,
                mirror_used,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::ComposeRemove {
            session,
            name,
            delete_volumes,
        } => {
            let res = ctx
                .compose_engine
                .remove(&session, &name, delete_volumes)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::ComposeActionFinished {
                session,
                name: name.clone(),
                result: res.clone(),
            });
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::ComposeRemove,
                Some(name),
                res,
                false,
                None,
            );
            ctx.monitor.request_refresh();
        }
        AppCommand::ClearActivity => {
            let res = ctx.activity.clear().map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::ActivityCleared(res));
            ctx.notifier.wake();
            ctx.monitor.request_refresh();
        }
        AppCommand::RegistryAdd(entry) => {
            let host = entry.host.clone();
            let res = ctx
                .registry_store
                .add(entry)
                .and_then(|()| ctx.registry_store.list());
            match res {
                Ok(list) => {
                    let _ = ctx.event_tx.send(AppEvent::RegistriesUpdated(list));
                    let _ = ctx.event_tx.send(AppEvent::LocalizedToast {
                        level: ToastLevel::Success,
                        notice: LocalizedNotice::OperationSucceeded {
                            op: OperationKind::RegistryAdd,
                            target: Some(host),
                        },
                        toast_key: None,
                        replace_toast_key: None,
                    });
                }
                Err(err) => {
                    emit_op_error(
                        &ctx.event_tx,
                        &ctx.notifier,
                        OperationKind::RegistryAdd,
                        Some(host),
                        err,
                        false,
                        None,
                    );
                    return;
                }
            }
            ctx.notifier.wake();
        }
        AppCommand::RegistryRemove { host } => {
            let res = ctx
                .registry_store
                .remove(&host)
                .and_then(|_| ctx.registry_store.list());
            match res {
                Ok(list) => {
                    let _ = ctx.event_tx.send(AppEvent::RegistriesUpdated(list));
                    let _ = ctx.event_tx.send(AppEvent::LocalizedToast {
                        level: ToastLevel::Success,
                        notice: LocalizedNotice::OperationSucceeded {
                            op: OperationKind::RegistryRemove,
                            target: Some(host),
                        },
                        toast_key: None,
                        replace_toast_key: None,
                    });
                }
                Err(err) => {
                    emit_op_error(
                        &ctx.event_tx,
                        &ctx.notifier,
                        OperationKind::RegistryRemove,
                        Some(host),
                        err,
                        false,
                        None,
                    );
                    return;
                }
            }
            ctx.notifier.wake();
        }
        AppCommand::RegistryLogin {
            session,
            server,
            username,
            password,
        } => {
            let host_label = server.clone().unwrap_or_else(|| DOCKER_HUB_HOST.to_owned());
            let res = match password.take() {
                Some(secret) => ctx
                    .driver
                    .login_stdin(
                        &session,
                        RegistryCredentials {
                            server: server.clone(),
                            username: username.clone(),
                            password: secret,
                        },
                    )
                    .await
                    .map_err(|e| e.to_string()),
                None => Err("password buffer already consumed".to_owned()),
            };
            if res.is_ok() {
                let _ = ctx.registry_store.add(RegistryEntry {
                    host: host_label.clone(),
                    username: Some(username),
                    is_default: host_label.eq_ignore_ascii_case(DOCKER_HUB_HOST),
                    signed_in: Some(true),
                });
                if let Ok(list) = ctx.registry_store.list() {
                    let _ = ctx.event_tx.send(AppEvent::RegistriesUpdated(list));
                }
            }
            let _ = ctx.event_tx.send(AppEvent::RegistryLoginFinished {
                host: host_label,
                result: res,
            });
            ctx.notifier.wake();
        }
        AppCommand::RegistryLogout { session, server } => {
            let host_label = server.clone().unwrap_or_else(|| DOCKER_HUB_HOST.to_owned());
            let res = ctx
                .driver
                .logout(&session, server.as_deref())
                .await
                .map_err(|e| e.to_string());
            match res {
                Ok(()) => {
                    if let Ok(list) = wslc_gui::views::registries::clear_registry_username(
                        &ctx.registry_store,
                        &host_label,
                    ) {
                        let _ = ctx.event_tx.send(AppEvent::RegistriesUpdated(list));
                    }
                    let _ = ctx.event_tx.send(AppEvent::RegistryLogoutFinished {
                        host: host_label,
                        result: Ok(()),
                    });
                }
                Err(err) if is_not_logged_in_error(&err) => {
                    if let Ok(list) = wslc_gui::views::registries::clear_registry_username(
                        &ctx.registry_store,
                        &host_label,
                    ) {
                        let _ = ctx.event_tx.send(AppEvent::RegistriesUpdated(list));
                    }
                    let replace_key = Some(format!("op-logout-{host_label}"));
                    let _ = ctx.event_tx.send(AppEvent::LocalizedToast {
                        level: ToastLevel::Info,
                        notice: LocalizedNotice::RegistryAlreadySignedOut { host: host_label },
                        toast_key: None,
                        replace_toast_key: replace_key,
                    });
                }
                Err(err) => {
                    let _ = ctx.event_tx.send(AppEvent::RegistryLogoutFinished {
                        host: host_label,
                        result: Err(err),
                    });
                }
            }
            ctx.notifier.wake();
        }
        AppCommand::FetchEngineInfo(session) => {
            let res = ctx.driver.info(&session).await.map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::EngineInfoLoaded {
                session,
                result: res,
            });
            ctx.notifier.wake();
        }
        AppCommand::SessionShellInteractive(session) => {
            if let Err(err) = ctx.driver.session_shell_interactive(&session) {
                emit_op_error(
                    &ctx.event_tx,
                    &ctx.notifier,
                    OperationKind::SessionShell,
                    Some(session.display_name().to_owned()),
                    err,
                    false,
                    None,
                );
            }
        }
        AppCommand::LoadSettingsYaml => {
            let res = ctx.settings_store.read().map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::SettingsYamlLoaded(res));
            ctx.notifier.wake();
        }
        AppCommand::SaveSettingsYaml(file) => {
            let res = ctx
                .settings_store
                .write_preserving(&file)
                .map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::SettingsYamlSaved(res));
            ctx.notifier.wake();
        }
        AppCommand::OpenSettingsYaml => {
            let path = ctx.settings_store.path();
            if let Err(err) = ctx.host.open_path(path) {
                emit_op_error(
                    &ctx.event_tx,
                    &ctx.notifier,
                    OperationKind::OpenSettingsYaml,
                    Some(path.display().to_string()),
                    err,
                    false,
                    None,
                );
            }
        }
        AppCommand::ResetSettingsYaml => {
            let res = ctx.driver.settings_reset().await;
            emit_op_result(
                &ctx.event_tx,
                &ctx.notifier,
                OperationKind::ResetSettingsYaml,
                None,
                res,
                false,
                None,
            );
            let reloaded = ctx.settings_store.read().map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::SettingsYamlLoaded(reloaded));
            ctx.notifier.wake();
        }
        AppCommand::LoadHostEngineSummary => {
            let total_memory_bytes = ctx.host.host_total_memory_bytes();
            let wslconfig_summary = read_wslconfig_summary();
            let _ = ctx.event_tx.send(AppEvent::HostEngineSummaryLoaded {
                total_memory_bytes,
                wslconfig_summary,
            });
            ctx.notifier.wake();
        }
        AppCommand::AnalyzeDiskUsage { sessions } => {
            let res = DiskUsageAnalyzer::new()
                .analyze(&*ctx.driver, &sessions)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::DiskUsageLoaded(res));
            ctx.notifier.wake();
        }
        AppCommand::ReclaimDiskUsage(req) => {
            let reclaimed_session = req.session.clone();
            let res = DiskUsageAnalyzer::new()
                .reclaim(&*ctx.driver, req)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::ReclaimFinished(res));
            let snap = ctx.monitor.snapshot();
            let sessions =
                wslc_gui::views::disk_usage::reclaim_refresh_sessions(&snap, &reclaimed_session);
            let refreshed = DiskUsageAnalyzer::new()
                .analyze(&*ctx.driver, &sessions)
                .await
                .map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::DiskUsageLoaded(refreshed));
            ctx.notifier.wake();
            ctx.monitor.request_refresh();
        }
        AppCommand::TestWslcConnection { path } => {
            let exe = path.unwrap_or_else(|| PathBuf::from("wslc.exe"));
            let executor = ctx.executor.clone();
            let probe = CapabilityProbe::new(executor.clone());
            let test_driver = CliWslcDriver::new(exe, executor, probe);
            let res = test_driver.version().await.map_err(|e| e.to_string());
            let _ = ctx.event_tx.send(AppEvent::ConnectionTestFinished(res));
            ctx.notifier.wake();
        }
        AppCommand::ExportDiagnostics {
            copy_to_clipboard,
            output_path,
        } => {
            let snap = ctx.monitor.snapshot();
            let recent_logs = DiagnosticsExporter::read_recent_logs(
                &ctx.paths.logs_dir(),
                wslc_core::MAX_DIAGNOSTIC_LOG_BYTES,
            );
            let install_kind = match ctx.updater.install_kind() {
                wslc_core::InstallKind::WindowsInstaller => "WindowsInstaller",
                wslc_core::InstallKind::WindowsPortable => "WindowsPortable",
            };
            let os_info = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
            let wslc_version = if snap.capabilities.raw_version.is_empty() {
                "unknown"
            } else {
                snap.capabilities.raw_version.as_str()
            };
            let remote_status = ctx.remote_bridge.status();
            let report = DiagnosticsExporter::build_redacted_report(&DiagnosticsInput {
                app_version: env!("CARGO_PKG_VERSION"),
                install_kind,
                os_info: &os_info,
                wslc_version,
                capabilities: Some(&snap.capabilities),
                remote_status: &remote_status,
                recent_logs: &recent_logs,
            });
            let mut error = None;
            if let Some(ref dest) = output_path
                && let Err(err) = std::fs::write(dest, &report)
            {
                error = Some(err.to_string());
            }
            let _ = ctx.event_tx.send(AppEvent::DiagnosticsExported {
                report,
                saved_path: output_path,
                copied: copy_to_clipboard,
                error,
            });
            ctx.notifier.wake();
        }
        // Coordinator-only commands handled inline in `spawn_command_worker`.
        AppCommand::Refresh
        | AppCommand::FetchContainerLogs { .. }
        | AppCommand::StopContainerLogs
        | AppCommand::CancelTask { .. }
        | AppCommand::CheckUpdates { .. }
        | AppCommand::DownloadAndInstallUpdate
        | AppCommand::CancelUpdateDownload
        | AppCommand::OpenUrl(_)
        | AppCommand::OpenPath(_)
        | AppCommand::SaveConfig(_)
        | AppCommand::SetTheme(_)
        | AppCommand::SetLanguage(_)
        | AppCommand::SetCompactDensity(_)
        | AppCommand::SetMuteNotifications(_)
        | AppCommand::Quit => {}
    }
}

fn emit_op_result<T, E: std::fmt::Display>(
    event_tx: &std::sync::mpsc::Sender<AppEvent>,
    notifier: &WakerUiNotifier,
    op: OperationKind,
    target: Option<String>,
    result: Result<T, E>,
    mirror_used: bool,
    replace_toast_key: Option<String>,
) {
    let event = match result {
        Ok(_) => AppEvent::LocalizedToast {
            level: ToastLevel::Success,
            notice: LocalizedNotice::OperationSucceeded { op, target },
            toast_key: None,
            replace_toast_key,
        },
        Err(err) => AppEvent::OperationFailed {
            op,
            target,
            raw_error: err.to_string(),
            mirror_used,
            replace_toast_key,
        },
    };
    let _ = event_tx.send(event);
    notifier.wake();
}

fn emit_op_error<E: std::fmt::Display>(
    event_tx: &std::sync::mpsc::Sender<AppEvent>,
    notifier: &WakerUiNotifier,
    op: OperationKind,
    target: Option<String>,
    err: E,
    mirror_used: bool,
    replace_toast_key: Option<String>,
) {
    let _ = event_tx.send(AppEvent::OperationFailed {
        op,
        target,
        raw_error: err.to_string(),
        mirror_used,
        replace_toast_key,
    });
    notifier.wake();
}

fn read_wslconfig_summary() -> Option<String> {
    let home = std::env::var_os("USERPROFILE")?;
    let path = PathBuf::from(home).join(".wslconfig");
    let raw = std::fs::read_to_string(&path).ok()?;
    let trimmed: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with(';'))
        .take(12)
        .collect();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    use tempfile::tempdir;
    use wslc_core::NoopPlatformHost;
    use wslc_driver::{MockDriver, ProcessJobHook, ResourceKey, SessionTarget};

    #[derive(Default)]
    struct RecordingJobHook {
        pids: StdMutex<Vec<u32>>,
    }

    impl ProcessJobHook for RecordingJobHook {
        fn attach(&self, pid: u32) -> Result<(), std::io::Error> {
            self.pids.lock().expect("lock pids").push(pid);
            Ok(())
        }
    }

    fn build_worker_ctx(
        driver: Arc<MockDriver>,
        job_hook: Arc<RecordingJobHook>,
        initial_mode: RemoteMode,
    ) -> (
        tempfile::TempDir,
        WorkerCtx,
        std::sync::mpsc::Receiver<AppEvent>,
    ) {
        let tmp = tempdir().expect("tempdir");
        let paths = AppPaths::for_root(tmp.path().to_path_buf());
        let executor = ProcessExecutor::new(job_hook);
        let remote_bridge =
            RemoteBridge::new(PathBuf::from("wslc.exe"), executor.clone()).with_mode(initial_mode);
        let activity = Arc::new(ActivityStore::new(paths.activity_file()));
        let host: Arc<dyn wslc_core::PlatformHost> = Arc::new(NoopPlatformHost);
        let notifier = Arc::new(WakerUiNotifier::new());
        let driver_dyn: Arc<dyn WslcDriver> = driver;
        let compose_engine = ComposeEngine::new(paths.clone(), Arc::clone(&driver_dyn));
        let monitor = Arc::new(StatusMonitor::new(
            Arc::clone(&driver_dyn),
            Arc::clone(&activity),
            Arc::clone(&host),
            Arc::clone(&notifier) as Arc<dyn UiNotifier>,
        ));
        let (event_tx, event_rx) = std::sync::mpsc::channel();

        let ctx = WorkerCtx {
            event_tx,
            driver: driver_dyn,
            executor,
            remote_bridge,
            last_remote_status: Arc::new(Mutex::new(None)),
            compose_engine,
            activity,
            profile_store: ProfileStore::from_paths(&paths),
            registry_store: RegistryStore::from_paths(&paths),
            settings_store: SessionSettingsStore::from_paths(&paths),
            paths: paths.clone(),
            host,
            updater: Arc::new(UpdateManager::new()),
            favicon_cache: FaviconCache::new(&paths).ok(),
            config: Arc::new(RwLock::new(AppConfig::default())),
            monitor,
            config_store: ConfigStore::from_paths(&paths),
            files_service: ContainerFilesService::new(),
            notifier,
            active_tasks: Arc::new(Mutex::new(HashMap::new())),
            fallback_task_id: Arc::new(AtomicU64::new(100_000)),
        };
        (tmp, ctx, event_rx)
    }

    #[tokio::test]
    async fn prune_containers_and_networks_pass_force_true() {
        let driver = Arc::new(MockDriver::new());
        let job_hook = Arc::new(RecordingJobHook::default());
        let (_tmp, ctx, _rx) = build_worker_ctx(driver.clone(), job_hook, RemoteMode::Disabled);

        execute_async_command(
            &ctx,
            AppCommand::PruneContainers {
                session: SessionTarget::Default,
            },
        )
        .await;
        execute_async_command(
            &ctx,
            AppCommand::PruneNetworks {
                session: SessionTarget::Default,
            },
        )
        .await;

        let calls = driver.recorded_calls();
        let c_prune = calls
            .iter()
            .find(|c| c.op == "container_prune")
            .expect("expected container_prune call");
        assert_eq!(c_prune.args, vec!["force=true"]);

        let n_prune = calls
            .iter()
            .find(|c| c.op == "network_prune")
            .expect("expected network_prune call");
        assert_eq!(n_prune.args, vec!["force=true"]);
    }

    #[tokio::test]
    async fn follow_link_file_transfers_route_through_container_files_service() {
        let driver = Arc::new(MockDriver::new());
        let job_hook = Arc::new(RecordingJobHook::default());
        let (tmp, ctx, _rx) = build_worker_ctx(driver.clone(), job_hook, RemoteMode::Disabled);

        let dest_dir = tmp.path().join("downloads");
        let key = ResourceKey::new(SessionTarget::Default, "cid-1");
        execute_async_command(
            &ctx,
            AppCommand::DownloadContainerFile {
                key: key.clone(),
                container_path: "  /etc/hosts  ".to_owned(),
                dest_dir: dest_dir.clone(),
                relative_name: "nested/dir/hosts".to_owned(),
                follow_link: true,
            },
        )
        .await;

        assert!(
            dest_dir.join("nested").join("dir").is_dir(),
            "follow_link download must create parent directories via ContainerFilesService"
        );
        let cp_call = driver
            .recorded_calls()
            .into_iter()
            .find(|c| c.op == "container_cp")
            .expect("expected container_cp call");
        assert_eq!(cp_call.args[0], "cid-1:/etc/hosts");

        driver.clear_recorded();
        execute_async_command(
            &ctx,
            AppCommand::UploadContainerFile {
                key,
                host_source: PathBuf::new(),
                container_dest: "/tmp/out".to_owned(),
                follow_link: true,
            },
        )
        .await;
        assert!(
            driver
                .recorded_calls()
                .iter()
                .all(|c| c.op != "container_cp"),
            "empty host_source with follow_link = true must be rejected by ContainerFilesService"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn test_wslc_connection_reuses_worker_executor_job_hook() {
        let driver = Arc::new(MockDriver::new());
        let job_hook = Arc::new(RecordingJobHook::default());
        let (tmp, ctx, rx) = build_worker_ctx(driver, job_hook.clone(), RemoteMode::Disabled);

        let fake_wslc = tmp.path().join("fake-wslc.cmd");
        std::fs::write(
            &fake_wslc,
            "@echo off\r\necho wslc 3.0.5.0\r\nexit /b 0\r\n",
        )
        .expect("write fake wslc");

        execute_async_command(
            &ctx,
            AppCommand::TestWslcConnection {
                path: Some(fake_wslc),
            },
        )
        .await;

        let attached = job_hook.pids.lock().expect("lock pids").clone();
        assert!(
            !attached.is_empty(),
            "TestWslcConnection must attach spawned wslc process to WorkerCtx job hook"
        );
        let events: Vec<AppEvent> = rx.try_iter().collect();
        assert!(events.iter().any(|ev| matches!(
            ev,
            AppEvent::ConnectionTestFinished(Ok(ver)) if ver.contains("3.0.5.0")
        )));
    }

    #[tokio::test]
    async fn save_config_updates_live_remote_bridge_and_emits_status() {
        let tmp = tempdir().expect("tempdir");
        let paths = AppPaths::for_root(tmp.path().to_path_buf());
        let driver = Arc::new(MockDriver::new());
        let executor = ProcessExecutor::noop();
        let remote_bridge = RemoteBridge::new(PathBuf::from("wslc.exe"), executor.clone())
            .with_mode(RemoteMode::Auto);
        let activity = Arc::new(ActivityStore::new(paths.activity_file()));
        let host: Arc<dyn wslc_core::PlatformHost> = Arc::new(NoopPlatformHost);
        let notifier = Arc::new(WakerUiNotifier::new());
        let driver_dyn: Arc<dyn WslcDriver> = driver;
        let compose = ComposeEngine::new(paths.clone(), Arc::clone(&driver_dyn));
        let monitor = Arc::new(StatusMonitor::new(
            Arc::clone(&driver_dyn),
            Arc::clone(&activity),
            Arc::clone(&host),
            Arc::clone(&notifier) as Arc<dyn UiNotifier>,
        ));
        let toast = Arc::new(WindowsToast::with_muted(
            APP_ID,
            wslc_core::NotificationSettings::default(),
            Arc::new(AtomicBool::new(false)),
        ));
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = std::sync::mpsc::channel();

        spawn_command_worker(
            cmd_rx,
            event_tx,
            driver_dyn,
            executor,
            remote_bridge.clone(),
            compose,
            activity,
            ProfileStore::from_paths(&paths),
            RegistryStore::from_paths(&paths),
            SessionSettingsStore::from_paths(&paths),
            paths.clone(),
            None,
            AppConfig::default(),
            monitor,
            Arc::new(UpdateManager::new()),
            ConfigStore::from_paths(&paths),
            host,
            toast,
            notifier,
        );

        let disabled_cfg = AppConfig {
            remote_mode: RemoteMode::Disabled,
            auto_refresh_secs: 5,
            ..AppConfig::default()
        };
        cmd_tx
            .send(AppCommand::SaveConfig(disabled_cfg))
            .expect("send disabled cfg");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut saw_disabled = false;
        while tokio::time::Instant::now() < deadline {
            while let Ok(ev) = event_rx.try_recv() {
                if ev == AppEvent::RemoteStatusUpdated(RemoteStatus::Disabled) {
                    saw_disabled = true;
                }
            }
            if saw_disabled {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            saw_disabled,
            "SaveConfig(RemoteMode::Disabled) must update RemoteBridge and emit RemoteStatusUpdated"
        );
        assert_eq!(remote_bridge.status(), RemoteStatus::Disabled);

        let distro_cfg = AppConfig {
            remote_mode: RemoteMode::Distro("Ubuntu".to_owned()),
            auto_refresh_secs: 10,
            ..AppConfig::default()
        };
        cmd_tx
            .send(AppCommand::SaveConfig(distro_cfg))
            .expect("send distro cfg");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut saw_unprobed = false;
        while tokio::time::Instant::now() < deadline {
            while let Ok(ev) = event_rx.try_recv() {
                if ev == AppEvent::RemoteStatusUpdated(RemoteStatus::Unprobed) {
                    saw_unprobed = true;
                }
            }
            if saw_unprobed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            saw_unprobed,
            "SaveConfig(RemoteMode::Distro) must reset RemoteBridge to Unprobed and notify UI"
        );
        assert_eq!(remote_bridge.status(), RemoteStatus::Unprobed);
    }

    #[tokio::test]
    async fn registry_logout_reconciles_external_not_logged_in_error_gracefully() {
        let driver = Arc::new(MockDriver::new());
        driver.state().faults.insert(
            "logout".to_owned(),
            wslc_driver::MockFault::NonZeroExit {
                cmd: "wslc.exe logout".to_owned(),
                code: Some(1),
                stderr: "未登录到 https://index.docker.io/v1/\n错误代码： ERROR_NOT_FOUND"
                    .to_owned(),
            },
        );
        let job_hook = Arc::new(RecordingJobHook::default());
        let (_tmp, ctx, rx) = build_worker_ctx(driver, job_hook, RemoteMode::Disabled);
        ctx.registry_store
            .add(RegistryEntry {
                host: DOCKER_HUB_HOST.to_owned(),
                username: Some("alice".to_owned()),
                is_default: true,
                signed_in: Some(true),
            })
            .expect("seed signed-in docker hub");

        execute_async_command(
            &ctx,
            AppCommand::RegistryLogout {
                session: SessionTarget::Default,
                server: None,
            },
        )
        .await;

        let list = ctx.registry_store.list().expect("list registries");
        assert!(
            !list[0].is_signed_in(),
            "local docker.io entry must be reconciled to signed-out"
        );
        assert_eq!(list[0].username, None);

        let events: Vec<AppEvent> = rx.try_iter().collect();
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                AppEvent::LocalizedToast {
                    level: ToastLevel::Info,
                    notice: LocalizedNotice::RegistryAlreadySignedOut { host },
                    ..
                } if host == DOCKER_HUB_HOST
            )),
            "expected friendly RegistryAlreadySignedOut info toast, got {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, AppEvent::RegistryLogoutFinished { result: Err(_), .. })),
            "must not emit raw logout error when already signed out externally"
        );
    }

    #[tokio::test]
    async fn pull_image_failure_with_mirror_emits_structured_operation_failed() {
        let driver = Arc::new(MockDriver::new());
        driver.state().faults.insert(
            "image_pull".to_owned(),
            wslc_driver::MockFault::NonZeroExit {
                cmd: "wslc.exe image pull docker.xuanyuan.me/library/redis:latest".to_owned(),
                code: Some(1),
                stderr: "<!DOCTYPE html><html><body>Cloudflare error</body></html>\n错误代码： WSLC_E_IMAGE_NOT_FOUND".to_owned(),
            },
        );
        let job_hook = Arc::new(RecordingJobHook::default());
        let (_tmp, ctx, rx) = build_worker_ctx(driver, job_hook, RemoteMode::Disabled);
        ctx.config.write().registry_mirror = Some("docker.xuanyuan.me".to_owned());

        execute_async_command(
            &ctx,
            AppCommand::PullImage {
                task_id: Some(7),
                session: SessionTarget::Default,
                options: wslc_driver::PullImageOptions {
                    image: "redis:latest".to_owned(),
                    all_tags: false,
                    quiet: false,
                },
                bypass_mirror: false,
            },
        )
        .await;

        let events: Vec<AppEvent> = rx.try_iter().collect();
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                AppEvent::OperationFailed {
                    op: OperationKind::PullImage,
                    target: Some(t),
                    mirror_used: true,
                    replace_toast_key: Some(k),
                    ..
                } if t == "docker.xuanyuan.me/library/redis:latest" && k == "op-pull-redis:latest"
            )),
            "expected structured OperationFailed with mirror_used=true, got {events:?}"
        );
    }

    #[tokio::test]
    async fn registry_remove_emits_localized_success_toast() {
        let driver = Arc::new(MockDriver::new());
        let job_hook = Arc::new(RecordingJobHook::default());
        let (_tmp, ctx, rx) = build_worker_ctx(driver, job_hook, RemoteMode::Disabled);
        ctx.registry_store
            .add(RegistryEntry {
                host: "ghcr.io".to_owned(),
                username: None,
                is_default: false,
                signed_in: Some(false),
            })
            .expect("seed registry");

        execute_async_command(
            &ctx,
            AppCommand::RegistryRemove {
                host: "ghcr.io".to_owned(),
            },
        )
        .await;

        let events: Vec<AppEvent> = rx.try_iter().collect();
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                AppEvent::LocalizedToast {
                    level: ToastLevel::Success,
                    notice: LocalizedNotice::OperationSucceeded {
                        op: OperationKind::RegistryRemove,
                        target: Some(h),
                    },
                    ..
                } if h == "ghcr.io"
            )),
            "RegistryRemove must emit localized success toast, got {events:?}"
        );
    }

    #[tokio::test]
    async fn pull_image_streams_task_output_chunks_and_completes_cleanly() {
        use wslc_driver::{OutputChunk, StreamChannel};

        let driver = Arc::new(MockDriver::new());
        driver.state().pull_stream_chunks.push_back(vec![
            OutputChunk {
                channel: StreamChannel::Stdout,
                text: "a1b2c3d4e5f6: Downloading [===>  ] 10MB/20MB".to_owned(),
                carriage_return: true,
            },
            OutputChunk {
                channel: StreamChannel::Stdout,
                text: "a1b2c3d4e5f6: Pull complete".to_owned(),
                carriage_return: false,
            },
        ]);
        let job_hook = Arc::new(RecordingJobHook::default());
        let (_tmp, ctx, rx) = build_worker_ctx(driver, job_hook, RemoteMode::Disabled);

        execute_async_command(
            &ctx,
            AppCommand::PullImage {
                task_id: Some(42),
                session: SessionTarget::Default,
                options: wslc_driver::PullImageOptions {
                    image: "alpine:latest".to_owned(),
                    all_tags: false,
                    quiet: false,
                },
                bypass_mirror: false,
            },
        )
        .await;

        let events: Vec<AppEvent> = rx.try_iter().collect();
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                AppEvent::TaskOutput {
                    task_id: 42,
                    channel: StreamChannel::Stdout,
                    text,
                    carriage_return: true,
                } if text.contains("10MB/20MB")
            )),
            "expected streamed CR TaskOutput chunk, got {events:?}"
        );
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                AppEvent::TaskFinished {
                    task_id: 42,
                    outcome: TaskOutcome::Succeeded,
                }
            )),
            "expected TaskFinished(Succeeded), got {events:?}"
        );
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                AppEvent::LocalizedToast {
                    level: ToastLevel::Success,
                    notice: LocalizedNotice::OperationSucceeded {
                        op: OperationKind::PullImage,
                        target: Some(t),
                    },
                    replace_toast_key: Some(k),
                    ..
                } if t == "alpine:latest" && k == "op-pull-alpine:latest"
            )),
            "expected PullImage success toast replacing start toast, got {events:?}"
        );
    }
}

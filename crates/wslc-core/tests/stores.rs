use std::fs;

use tempfile::tempdir;
use wslc_core::{
    AppConfig, AppPaths, ConfigStore, CoreError, LanguageMode, ProfileStore, RegistryEntry,
    RegistryMirror, RegistryStore, SavedRunProfile, SessionSettingsStore, ThemeMode,
    parse_docker_run,
};
use wslc_driver::{RemoteMode, RunContainerOptions, SessionTarget};

#[test]
fn app_paths_for_root_exposes_all_expected_files() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let paths = AppPaths::for_root(root.clone());

    assert_eq!(paths.config_file(), root.join("config.toml"));
    assert_eq!(paths.profiles_file(), root.join("profiles.json"));
    assert_eq!(paths.compose_file(), root.join("compose-projects.json"));
    assert_eq!(paths.registries_file(), root.join("registries.json"));
    assert_eq!(paths.activity_file(), root.join("activity.jsonl"));
    assert_eq!(paths.icons_dir(), root.join("icons"));
    assert_eq!(paths.logs_dir(), root.join("logs"));
    assert_eq!(
        paths.wslc_settings_yaml(),
        root.join("wslc").join("settings.yaml")
    );
}

#[test]
fn config_store_round_trips_defaults_and_custom_values() {
    let tmp = tempdir().unwrap();
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let store = ConfigStore::from_paths(&paths);

    // Missing config loads defaults cleanly without creating a backup.
    let initial = store.load();
    assert!(initial.recovered_corrupt_backup.is_none());
    assert!(initial.config.check_update_on_startup);
    assert!(!initial.config.favicon_enabled);
    assert_eq!(initial.config.theme, ThemeMode::System);
    assert_eq!(initial.config.language, LanguageMode::System);
    assert_eq!(initial.config.remote_mode, RemoteMode::Auto);

    let mut cfg = AppConfig {
        theme: ThemeMode::Dark,
        language: LanguageMode::ZhCn,
        wslc_path: Some(tmp.path().join("bin").join("wslc.exe")),
        remote_mode: RemoteMode::Distro("Ubuntu-24.04".to_owned()),
        registry_mirror: Some("docker.m.daocloud.io".to_owned()),
        check_update_on_startup: false,
        close_to_tray: false,
        start_minimized: true,
        tray_mini_panel: false,
        favicon_enabled: true,
        auto_refresh_secs: 15,
        compact_density: true,
        ..AppConfig::default()
    };
    cfg.notifications.container_events = false;

    store.save(&cfg).unwrap();
    let reloaded = store.load();
    assert!(reloaded.recovered_corrupt_backup.is_none());
    assert_eq!(reloaded.config, cfg);
}

#[test]
fn corrupt_config_toml_backs_up_original_and_loads_defaults() {
    let tmp = tempdir().unwrap();
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let broken = b"[broken\nthis is = not valid = toml\n# user note to keep\n";
    fs::write(paths.config_file(), broken).unwrap();

    let store = ConfigStore::from_paths(&paths);
    let outcome = store.load();

    let backup_path = outcome
        .recovered_corrupt_backup
        .expect("corrupt config should produce a backup path");
    let backup_name = backup_path.file_name().unwrap().to_string_lossy();
    assert!(
        backup_name.starts_with("config.toml.corrupt."),
        "unexpected backup filename: {backup_name}"
    );
    assert_eq!(fs::read(&backup_path).unwrap(), broken);
    assert!(outcome.config.check_update_on_startup);
    assert!(!outcome.config.favicon_enabled);
    assert_eq!(outcome.config, AppConfig::default());

    // Original broken config was moved aside so a subsequent load does not re-backup.
    let second = store.load();
    assert!(second.recovered_corrupt_backup.is_none());
    assert_eq!(second.config, AppConfig::default());
}

#[test]
fn settings_yaml_preserves_comments_and_unknown_future_keys() {
    let tmp = tempdir().unwrap();
    let settings_path = tmp.path().join("wslc").join("settings.yaml");
    fs::create_dir_all(settings_path.parent().unwrap()).unwrap();

    let raw = concat!(
        "# user comment\n",
        "credentialStore: \"wincred\"\n",
        "futureTopLevel: true\n",
        "session:\n",
        "  cpuCount: \"4\"\n",
        "  futureWsl4Flag: \"experimental\"\n",
        "  nestedFuture:\n",
        "    memorySize: \"999GB\"\n",
        "\n",
        "# trailing comment\n",
    );
    fs::write(&settings_path, raw).unwrap();

    let store = SessionSettingsStore::new(settings_path.clone());
    let mut parsed = store.read().unwrap();
    assert_eq!(parsed.credential_store.as_deref(), Some("wincred"));
    assert_eq!(parsed.session.cpu_count.as_deref(), Some("4"));
    assert_eq!(parsed.session.memory_size, None);

    parsed.session.memory_size = Some("8GB".to_owned());
    store.write_preserving(&parsed).unwrap();

    let updated_raw = fs::read_to_string(&settings_path).unwrap();
    assert!(updated_raw.contains("# user comment"));
    assert!(updated_raw.contains("futureTopLevel: true"));
    assert!(updated_raw.contains("futureWsl4Flag: \"experimental\""));
    assert!(updated_raw.contains("memorySize: \"8GB\""));
    assert!(updated_raw.contains("memorySize: \"999GB\""));
    assert!(updated_raw.contains("# trailing comment"));

    let reread = store.read().unwrap();
    assert_eq!(reread.session.cpu_count.as_deref(), Some("4"));
    assert_eq!(reread.session.memory_size.as_deref(), Some("8GB"));
    assert_eq!(reread.credential_store.as_deref(), Some("wincred"));
}

#[test]
fn settings_yaml_updates_existing_keys_and_handles_inline_comments_and_missing_file() {
    let tmp = tempdir().unwrap();
    let settings_path = tmp.path().join("wslc").join("settings.yaml");
    let store = SessionSettingsStore::new(settings_path.clone());

    // Missing file reads as empty defaults.
    let mut settings = store.read().unwrap();
    assert_eq!(settings.session.cpu_count, None);

    settings.session.cpu_count = Some("2".to_owned());
    settings.session.host_loopback = Some(true);
    store.write_preserving(&settings).unwrap();

    let created = fs::read_to_string(&settings_path).unwrap();
    assert!(created.contains("session:"));
    assert!(created.contains("cpuCount: \"2\""));
    assert!(created.contains("hostLoopback: true"));

    // Preserve inline comment when updating value in place.
    let with_comment = "session:\n  cpuCount: 2 # keep inline\n  hostLoopback: true\n";
    fs::write(&settings_path, with_comment).unwrap();
    let mut s = store.read().unwrap();
    assert_eq!(s.session.cpu_count.as_deref(), Some("2"));
    s.session.cpu_count = Some("6".to_owned());
    s.session.host_loopback = None;
    store.write_preserving(&s).unwrap();

    let final_raw = fs::read_to_string(&settings_path).unwrap();
    assert!(final_raw.contains("cpuCount: \"6\" # keep inline"));
    assert!(!final_raw.contains("hostLoopback"));
}

#[test]
fn settings_yaml_rejects_invalid_yaml() {
    let tmp = tempdir().unwrap();
    let settings_path = tmp.path().join("settings.yaml");
    fs::write(&settings_path, "session: [unclosed\n").unwrap();

    let store = SessionSettingsStore::new(settings_path);
    let err = store.read().unwrap_err();
    assert!(
        matches!(err, CoreError::Yaml(_)),
        "unexpected error: {err:?}"
    );
}

#[test]
fn registry_mirror_rewrites_only_docker_hub_refs() {
    let cases = [
        (
            "nginx:alpine",
            Some("mirror.example"),
            "mirror.example/library/nginx:alpine",
            true,
        ),
        (
            "bitnami/redis:7",
            Some("https://mirror.example/"),
            "mirror.example/bitnami/redis:7",
            true,
        ),
        (
            "docker.io/library/alpine",
            Some("mirror.example"),
            "mirror.example/library/alpine",
            true,
        ),
        (
            "docker.io/alpine:3.20",
            Some("mirror.example"),
            "mirror.example/library/alpine:3.20",
            true,
        ),
        (
            "index.docker.io/foo/bar",
            Some("mirror.example/"),
            "mirror.example/foo/bar",
            true,
        ),
        (
            "ghcr.io/org/app:1",
            Some("mirror.example"),
            "ghcr.io/org/app:1",
            false,
        ),
        (
            "mcr.microsoft.com/mssql/server",
            Some("mirror.example"),
            "mcr.microsoft.com/mssql/server",
            false,
        ),
        (
            "localhost:5000/test",
            Some("mirror.example"),
            "localhost:5000/test",
            false,
        ),
        ("nginx:alpine", None, "nginx:alpine", false),
        ("nginx:alpine", Some("   "), "nginx:alpine", false),
    ];

    for (image, mirror, expected, rewritten) in cases {
        let got = RegistryMirror::rewrite_image_ref(image, mirror);
        assert_eq!(got.original, image);
        assert_eq!(
            got.resolved, expected,
            "for image={image} mirror={mirror:?}"
        );
        assert_eq!(
            got.rewritten, rewritten,
            "for image={image} mirror={mirror:?}"
        );
    }
}

#[test]
fn docker_run_importer_parses_flags_ports_envs_mounts_and_command() {
    let cmd = r#"docker run -d --name web -p 8080:80 -e FOO=bar --restart on-failure:3 --cap-drop NET_RAW nginx:alpine nginx -g "daemon off;""#;
    let opts = ProfileStore::parse_docker_run(cmd).unwrap();

    assert!(opts.detach);
    assert_eq!(opts.name.as_deref(), Some("web"));
    assert_eq!(opts.ports, vec!["8080:80"]);
    assert_eq!(opts.env, vec![("FOO".to_owned(), "bar".to_owned())]);
    assert_eq!(opts.restart.as_deref(), Some("on-failure:3"));
    assert_eq!(opts.cap_drop, vec!["NET_RAW"]);
    assert_eq!(opts.image, "nginx:alpine");
    assert_eq!(opts.command, vec!["nginx", "-g", "daemon off;"]);

    let complex = parse_docker_run(
        r#"wslc container run -it --rm --mount type=bind,src=/a,dst=/b --network app --cpus 1.5 -m 512m --shm-size 128m --stop-signal SIGTERM --stop-timeout 15 --cap-add NET_BIND_SERVICE --gpus all --tmpfs /tmp --ulimit nofile=1024:2048 -u 1000:1000 -w /app --hostname box --entrypoint /bin/sh -l app.env=prod --pull missing alpine:3.20 -c "echo hi""#,
    )
    .unwrap();
    assert!(complex.interactive);
    assert!(complex.tty);
    assert!(complex.remove_on_exit);
    assert_eq!(complex.mounts, vec!["type=bind,src=/a,dst=/b"]);
    assert_eq!(complex.networks, vec!["app"]);
    assert_eq!(complex.cpus.as_deref(), Some("1.5"));
    assert_eq!(complex.memory.as_deref(), Some("512m"));
    assert_eq!(complex.shm_size.as_deref(), Some("128m"));
    assert_eq!(complex.stop_signal.as_deref(), Some("SIGTERM"));
    assert_eq!(complex.stop_timeout, Some(15));
    assert_eq!(complex.cap_add, vec!["NET_BIND_SERVICE"]);
    assert_eq!(complex.gpus.as_deref(), Some("all"));
    assert_eq!(complex.tmpfs, vec!["/tmp"]);
    assert_eq!(complex.ulimits, vec!["nofile=1024:2048"]);
    assert_eq!(complex.user.as_deref(), Some("1000:1000"));
    assert_eq!(complex.workdir.as_deref(), Some("/app"));
    assert_eq!(complex.hostname.as_deref(), Some("box"));
    assert_eq!(complex.entrypoint.as_deref(), Some("/bin/sh"));
    assert_eq!(
        complex.labels.get("app.env").map(String::as_str),
        Some("prod")
    );
    assert_eq!(complex.pull.as_deref(), Some("missing"));
    assert_eq!(complex.image, "alpine:3.20");
    assert_eq!(complex.command, vec!["-c", "echo hi"]);
}

#[test]
fn profile_store_persists_upsert_and_delete() {
    let tmp = tempdir().unwrap();
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let store = ProfileStore::from_paths(&paths);

    assert!(store.list().unwrap().is_empty());

    let profile = SavedRunProfile {
        name: "web-dev".to_owned(),
        session: SessionTarget::Named("dev".to_owned()),
        options: RunContainerOptions {
            image: "nginx:alpine".to_owned(),
            ports: vec!["8080:80".to_owned()],
            detach: true,
            ..RunContainerOptions::default()
        },
        updated_at: None,
    };

    store.upsert(profile).unwrap();
    let listed = store.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "web-dev");
    assert_eq!(listed[0].session, SessionTarget::Named("dev".to_owned()));
    assert!(listed[0].updated_at.is_some());

    // Upsert updates existing profile in place rather than duplicating.
    let mut updated = listed[0].clone();
    updated.options.ports = vec!["9090:80".to_owned()];
    store.upsert(updated).unwrap();
    let listed = store.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].options.ports, vec!["9090:80"]);

    assert!(store.delete("web-dev").unwrap());
    assert!(!store.delete("web-dev").unwrap());
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn registry_store_always_includes_docker_hub_and_never_stores_passwords() {
    let tmp = tempdir().unwrap();
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let store = RegistryStore::from_paths(&paths);

    let initial = store.list().unwrap();
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].host, "docker.io");
    assert!(initial[0].is_default);
    assert_eq!(initial[0].username, None);

    store
        .add(RegistryEntry {
            host: "https://GHCR.IO/".to_owned(),
            username: Some("octocat".to_owned()),
            is_default: false,
            signed_in: Some(true),
        })
        .unwrap();

    let listed = store.list().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].host, "docker.io");
    assert_eq!(listed[1].host, "ghcr.io");
    assert_eq!(listed[1].username.as_deref(), Some("octocat"));

    let raw_json = fs::read_to_string(paths.registries_file()).unwrap();
    assert!(!raw_json.to_lowercase().contains("password"));

    assert!(store.remove("ghcr.io").unwrap());
    let after = store.list().unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].host, "docker.io");

    // Pre-existing hand-edited password fields are dropped when saving back.
    fs::write(
        paths.registries_file(),
        r#"[{"host":"quay.io","username":"bot","password":"secret","is_default":false}]"#,
    )
    .unwrap();
    store
        .add(RegistryEntry {
            host: "ghcr.io".to_owned(),
            username: Some("dev".to_owned()),
            is_default: false,
            signed_in: Some(false),
        })
        .unwrap();
    let scrubbed = fs::read_to_string(paths.registries_file()).unwrap();
    assert!(!scrubbed.to_lowercase().contains("password"));
    assert!(!scrubbed.contains("secret"));
}

#[test]
fn settings_yaml_expands_empty_flow_map_and_preserves_crlf() {
    let tmp = tempdir().unwrap();
    let settings_path = tmp.path().join("settings.yaml");
    fs::write(&settings_path, "# win eol\r\nsession: {} # inline\r\n").unwrap();

    let store = SessionSettingsStore::new(settings_path.clone());
    let mut settings = store.read().unwrap();
    settings.session.memory_size = Some("4GB".to_owned());
    store.write_preserving(&settings).unwrap();

    let raw = fs::read_to_string(&settings_path).unwrap();
    assert!(raw.contains("\r\n"));
    assert!(raw.contains("# win eol\r\n"));
    assert!(raw.contains("session: # inline\r\n  memorySize: \"4GB\"\r\n"));
}

#[test]
fn settings_yaml_expands_null_and_tilde_session_preserving_inline_comments() {
    let tmp = tempdir().unwrap();

    // `session: null` stays untouched when no session keys are set, and expands when adding keys.
    let null_path = tmp.path().join("null-settings.yaml");
    let null_raw = "# header\nsession: null # keep null comment\nfutureKey: true\n";
    fs::write(&null_path, null_raw).unwrap();
    let null_store = SessionSettingsStore::new(null_path.clone());

    let empty = null_store.read().unwrap();
    assert_eq!(empty.session.memory_size, None);
    null_store.write_preserving(&empty).unwrap();
    assert_eq!(fs::read_to_string(&null_path).unwrap(), null_raw);

    let mut updated_null = empty;
    updated_null.session.memory_size = Some("8GB".to_owned());
    null_store.write_preserving(&updated_null).unwrap();
    let null_after = fs::read_to_string(&null_path).unwrap();
    assert_eq!(
        null_after,
        "# header\nsession: # keep null comment\n  memorySize: \"8GB\"\nfutureKey: true\n"
    );
    assert_eq!(
        null_store.read().unwrap().session.memory_size.as_deref(),
        Some("8GB")
    );

    // `session: ~` also expands cleanly while preserving its inline comment.
    let tilde_path = tmp.path().join("tilde-settings.yaml");
    fs::write(&tilde_path, "session: ~ # keep tilde comment\n").unwrap();
    let tilde_store = SessionSettingsStore::new(tilde_path.clone());
    let mut updated_tilde = tilde_store.read().unwrap();
    updated_tilde.session.cpu_count = Some("4".to_owned());
    tilde_store.write_preserving(&updated_tilde).unwrap();
    let tilde_after = fs::read_to_string(&tilde_path).unwrap();
    assert_eq!(
        tilde_after,
        "session: # keep tilde comment\n  cpuCount: \"4\"\n"
    );
    assert_eq!(
        tilde_store.read().unwrap().session.cpu_count.as_deref(),
        Some("4")
    );
}

#[test]
fn corrupt_config_with_invalid_utf8_preserves_raw_bytes() {
    let tmp = tempdir().unwrap();
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let invalid_bytes = [0xff_u8, 0xfe, 0x00, 0x80];
    fs::write(paths.config_file(), invalid_bytes).unwrap();

    let store = ConfigStore::from_paths(&paths);
    let outcome = store.load();
    let backup = outcome.recovered_corrupt_backup.unwrap();
    assert_eq!(fs::read(backup).unwrap(), invalid_bytes);
    assert_eq!(outcome.config, AppConfig::default());
}

#[test]
fn docker_run_importer_rejects_bad_inputs_and_handles_end_of_flags() {
    assert!(parse_docker_run("docker run -d").is_err());
    assert!(parse_docker_run(r#"docker run -e "UNCLOSED nginx"#).is_err());
    assert!(parse_docker_run("podman run nginx").is_err());

    let opts = parse_docker_run("docker run --rm -- nginx -g off").unwrap();
    assert!(opts.remove_on_exit);
    assert_eq!(opts.image, "nginx");
    assert_eq!(opts.command, vec!["-g", "off"]);

    let edge_mirror = RegistryMirror::rewrite_image_ref(
        "docker.io.attacker.example/app:1",
        Some("mirror.example"),
    );
    assert!(!edge_mirror.rewritten);
    assert_eq!(edge_mirror.resolved, "docker.io.attacker.example/app:1");
}

#[test]
fn registry_entry_distinguishes_signed_in_from_preset_username_and_keeps_legacy_compat() {
    let tmp = tempdir().unwrap();
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let store = RegistryStore::from_paths(&paths);

    // Default docker.io starts anonymous / not signed in.
    let initial = store.list().unwrap();
    assert!(!initial[0].is_signed_in());

    // Custom registry added with optional preset username is NOT signed in yet.
    store
        .add(RegistryEntry {
            host: "ghcr.io".to_owned(),
            username: Some("octocat".to_owned()),
            is_default: false,
            signed_in: Some(false),
        })
        .unwrap();
    let listed = store.list().unwrap();
    let ghcr = listed.iter().find(|e| e.host == "ghcr.io").unwrap();
    assert!(!ghcr.is_signed_in());
    assert_eq!(ghcr.username.as_deref(), Some("octocat"));

    // Legacy JSON without `signed_in` field infers signed-in when username is non-empty.
    fs::write(
        paths.registries_file(),
        r#"[{"host":"quay.io","username":"bot","is_default":false}]"#,
    )
    .unwrap();
    let legacy = store.list().unwrap();
    let quay = legacy.iter().find(|e| e.host == "quay.io").unwrap();
    assert!(quay.is_signed_in());
}

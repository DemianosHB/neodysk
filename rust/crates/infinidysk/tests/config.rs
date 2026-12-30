use infinidysk::config::{
    ArrInstance, ArrProfile, ConfigStore, Error, LibraryDir, MASK, Par2Bucket, Provider, RcloneRc,
    Secret, Settings,
};
use infinidysk_db::Db;
use nix::sys::stat::Mode;

/// `ConfigStore::load`/`save` publish the process-wide outbound proxy; serialize the
/// tests so those publishes cannot race each other (the socks5 test asserts on the
/// global). Without this, a parallel load publishing the default proxy can clobber
/// the configured state mid-assert — observed as a flake on macOS.
static PROXY_PUBLISH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn env_overrides_win_are_never_stored_and_masked_secrets_survive_saves() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;

    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let env = [
        ("INFINIDYSK__SAB__API_KEY".to_owned(), "123".to_owned()),
        ("INFINIDYSK__RCLONE_RC__USER".to_owned(), "rc".to_owned()),
        (
            "INFINIDYSK__RCLONE_RC__PASSWORD".to_owned(),
            "rc-env-secret".to_owned(),
        ),
        ("UNRELATED".to_owned(), "x".to_owned()),
    ];
    let mut store = ConfigStore::load(db.clone(), env.clone())
        .await
        .expect("load");
    assert_eq!(
        store.settings().sab.api_key,
        Secret("123".into()),
        "string fields stay verbatim"
    );
    let mut locked: Vec<_> = store.locked().collect();
    locked.sort();
    assert_eq!(
        locked,
        ["rclone_rc.password", "rclone_rc.user", "sab.api_key"]
    );

    let mut settings = store.settings().clone();
    settings.providers.push(Provider {
        profile: Some("eweka".into()),
        password: Secret("pw".into()),
        ..Provider::default()
    });
    settings.auth.oidc.client_secret = Secret("sso-secret".into());
    store.save(settings).await.expect("save");
    let provider = &store.settings().providers[0];
    assert_eq!(
        (provider.hostname.as_str(), provider.port),
        ("news.eweka.nl", 563)
    );
    assert_eq!(
        provider.backbone.as_deref(),
        Some("eweka"),
        "catalog fills the backbone"
    );

    // The UI round-trips masked settings; secrets must survive and never leak.
    let mut masked = store.settings().masked();
    assert_eq!(masked.providers[0].password, Secret(MASK.into()));
    assert_eq!(masked.auth.oidc.client_secret, Secret(MASK.into()));
    assert_eq!(masked.rclone_rc.password, Secret(MASK.into()));
    assert!(!format!("{:?}", store.settings()).contains("pw"));
    assert!(!format!("{:?}", store.settings()).contains("sso-secret"));
    assert!(!format!("{:?}", store.settings()).contains("rc-env-secret"));
    masked.providers[0].priority = 1;
    store.save(masked.clone()).await.expect("save");
    assert_eq!(store.settings().providers[0].password, Secret("pw".into()));
    assert_eq!(
        store.settings().auth.oidc.client_secret,
        Secret("sso-secret".into())
    );
    assert_eq!(
        store.settings().rclone_rc.password,
        Secret("rc-env-secret".into())
    );
    assert_eq!(store.settings().providers[0].priority, 1);

    let mut renamed = masked.clone();
    renamed.rclone_rc.user = "someone-else".into();
    assert!(matches!(store.save(renamed).await, Err(Error::Locked(p)) if p == "rclone_rc.user"));

    masked.sab.api_key = Secret("changed".into());
    assert!(matches!(store.save(masked).await, Err(Error::Locked(p)) if p == "sab.api_key"));

    let keys: Vec<_> = db
        .config()
        .await
        .expect("query")
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(
        keys,
        ["auth", "providers"],
        "env values and defaults are not stored"
    );
    let reloaded = ConfigStore::load(db.clone(), []).await.expect("reload");
    assert_eq!(reloaded.settings().sab.api_key, Secret::default());
    assert_eq!(reloaded.settings().providers, store.settings().providers);

    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[tokio::test]
async fn rclone_rc_is_off_until_explicitly_enabled() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;

    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    // Settings saved before the section existed.
    db.write_config(&[("webdav", r#"{"user":"admin"}"#)], &[])
        .await
        .expect("legacy settings");
    let mut store = ConfigStore::load(db.clone(), []).await.expect("load");
    store.generate_missing_secrets().await.expect("secrets");
    assert_eq!(store.settings().rclone_rc, RcloneRc::default());
    assert!(!store.settings().rclone_rc.enabled);

    let base = store.settings().clone();
    let with = |rc: RcloneRc| {
        let mut settings = base.clone();
        settings.rclone_rc = rc;
        settings
    };
    let on = RcloneRc {
        enabled: true,
        url: " http://127.0.0.1:5572/rc/ ".into(),
        fs: "library:".into(),
        user: "rc".into(),
        password: Secret("rc-secret".into()),
    };

    for url in [
        "https://rc-user:rc-pass@rc.example/",
        "https://rc-user@rc.example/",
        "https://:rc-pass@rc.example/",
        "https://rc.example/?token=tok-123",
        "https://rc.example/#secret-anchor",
        "http://rc.example/",
        "not a url",
    ] {
        let error = store
            .save(with(RcloneRc {
                url: url.into(),
                ..on.clone()
            }))
            .await
            .expect_err(url);
        assert_eq!(error.path(), Some("rclone_rc.url"), "{url}");
        let message = error.to_string();
        for leak in [
            "rc-user",
            "rc-pass",
            "tok-123",
            "secret-anchor",
            "rc.example",
        ] {
            assert!(!message.contains(leak), "{message}");
        }
    }
    let missing = store
        .save(with(RcloneRc {
            url: String::new(),
            ..on.clone()
        }))
        .await
        .expect_err("on needs a URL");
    assert_eq!(missing.path(), Some("rclone_rc.url"));
    let user_only = store
        .save(with(RcloneRc {
            password: Secret::default(),
            ..on.clone()
        }))
        .await
        .expect_err("user without password");
    assert_eq!(user_only.path(), Some("rclone_rc.password"));
    let password_only = store
        .save(with(RcloneRc {
            user: String::new(),
            ..on.clone()
        }))
        .await
        .expect_err("password without user");
    assert_eq!(password_only.path(), Some("rclone_rc.user"));
    // Off, a half-filled form is kept for later.
    store
        .save(with(RcloneRc {
            enabled: false,
            password: Secret::default(),
            ..on.clone()
        }))
        .await
        .expect("off");

    store.save(with(on.clone())).await.expect("on");
    let saved = &store.settings().rclone_rc;
    assert_eq!(saved.url, "http://127.0.0.1:5572/rc/", "URL prefix kept");
    assert_eq!(saved.password, Secret("rc-secret".into()));

    // A masked password follows the same server, never a new one.
    let masked = store.settings().masked();
    let mut moved = masked.clone();
    moved.rclone_rc.url = "https://rc.example/rc/".into();
    let error = store.save(moved).await.expect_err("new origin");
    assert_eq!(error.path(), Some("rclone_rc.password"));
    let mut same = masked;
    same.rclone_rc.url = "http://127.0.0.1:5572/other/".into();
    store.save(same).await.expect("same origin");
    assert_eq!(
        store.settings().rclone_rc.password,
        Secret("rc-secret".into())
    );

    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[tokio::test]
async fn rclone_rc_env_url_never_carries_a_password_to_another_server() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;

    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let env_url = |url: &str| ("INFINIDYSK__RCLONE_RC__URL".to_owned(), url.to_owned());
    let env_password = || {
        (
            "INFINIDYSK__RCLONE_RC__PASSWORD".to_owned(),
            "rc-env-secret".to_owned(),
        )
    };
    let on = RcloneRc {
        enabled: true,
        url: "http://127.0.0.1:5572/rc/".into(),
        fs: "library:".into(),
        user: "rc".into(),
        password: Secret("rc-secret".into()),
    };
    let mut store = ConfigStore::load(db.clone(), []).await.expect("load");
    let mut settings = store.settings().clone();
    settings.rclone_rc = on.clone();
    store.save(settings).await.expect("save");

    let error = ConfigStore::load(db.clone(), [env_url("https://rc.example/rc/")])
        .await
        .err()
        .expect("saved password, env URL elsewhere");
    assert_eq!(error.path(), Some("rclone_rc.url"));
    assert!(!error.to_string().contains("rc-secret"));
    let same = ConfigStore::load(db.clone(), [env_url("http://127.0.0.1:5572/other/")])
        .await
        .expect("same origin");
    assert_eq!(same.settings().rclone_rc.password, on.password);
    let both = ConfigStore::load(
        db.clone(),
        [env_url("https://rc.example/rc/"), env_password()],
    )
    .await
    .expect("env password goes with the env URL");
    assert_eq!(
        both.settings().rclone_rc.password,
        Secret("rc-env-secret".into())
    );

    // A password entered under an env URL is stored with that URL.
    let mut cleared = store.settings().clone();
    cleared.rclone_rc.enabled = false;
    cleared.rclone_rc.user = String::new();
    cleared.rclone_rc.password = Secret::default();
    store.save(cleared).await.expect("clear");
    let mut store = ConfigStore::load(db.clone(), [env_url("https://rc.example/rc/")])
        .await
        .expect("no saved password");
    let mut entered = store.settings().masked();
    entered.rclone_rc.user = "rc".into();
    entered.rclone_rc.password = Secret("new-secret".into());
    store.save(entered).await.expect("enter password");
    let reloaded = ConfigStore::load(db.clone(), [env_url("https://rc.example/rc/")])
        .await
        .expect("password belongs to the env URL");
    assert_eq!(
        reloaded.settings().rclone_rc.password,
        Secret("new-secret".into())
    );

    // An env password only follows a URL that env sets.
    db.write_config(&[], &["rclone_rc"]).await.expect("reset");
    let mut store = ConfigStore::load(db.clone(), [env_password()])
        .await
        .expect("env password");
    let mut first = store.settings().masked();
    first.rclone_rc.url = "https://rc.example/rc/".into();
    let error = store
        .save(first)
        .await
        .expect_err("UI URL for env password");
    assert_eq!(error.path(), Some("rclone_rc.url"));
    let mut typed = store.settings().masked();
    typed.rclone_rc.url = "https://rc.example/rc/".into();
    typed.rclone_rc.password = Secret("rc-env-secret".into());
    let error = store
        .save(typed)
        .await
        .expect_err("UI URL for the typed env password");
    assert_eq!(error.path(), Some("rclone_rc.url"));
    let mut same = store.settings().masked();
    same.rclone_rc.fs = "library:".into();
    store.save(same).await.expect("same-origin edit");

    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[tokio::test]
async fn rclone_rc_env_overrides_never_rebind_what_is_saved() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;

    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let env = |key: &str, value: &str| (format!("INFINIDYSK__RCLONE_RC__{key}"), value.to_owned());
    let saved = RcloneRc {
        enabled: true,
        url: "http://127.0.0.1:5572/rc/".into(),
        fs: String::new(),
        user: "rc".into(),
        password: Secret("rc-secret".into()),
    };
    let mut store = ConfigStore::load(db.clone(), []).await.expect("load");
    let mut settings = store.settings().clone();
    settings.rclone_rc = saved.clone();
    store.save(settings).await.expect("save");

    // Filling missing secrets at startup enters no RC password, so it keeps the saved URL.
    let mut store = ConfigStore::load(db.clone(), [env("URL", "http://127.0.0.1:5572/other/")])
        .await
        .expect("env URL, same origin");
    assert_eq!(store.settings().sab.api_key.0, "");
    store.generate_missing_secrets().await.expect("secrets");
    let reloaded = ConfigStore::load(db.clone(), []).await.expect("reload");
    assert_ne!(reloaded.settings().sab.api_key.0, "");
    assert_eq!(reloaded.settings().rclone_rc, saved);

    // Env blanks the credentials; a new URL would leave the saved password beside it.
    let mut store = ConfigStore::load(db.clone(), [env("USER", ""), env("PASSWORD", "")])
        .await
        .expect("blanked credentials");
    let mut moved = store.settings().masked();
    assert_eq!(moved.rclone_rc.password, Secret::default());
    moved.rclone_rc.url = "https://rc.example/rc/".into();
    let error = store
        .save(moved)
        .await
        .expect_err("saved password, new URL");
    assert_eq!(error.path(), Some("rclone_rc.url"));
    assert!(!error.to_string().contains("rc-secret"));
    let reloaded = ConfigStore::load(db.clone(), []).await.expect("reload");
    assert_eq!(reloaded.settings().rclone_rc, saved);

    // Entering the env password does not bind the hidden saved one to a new URL.
    let mut store = ConfigStore::load(db.clone(), [env("PASSWORD", "rc-env-secret")])
        .await
        .expect("env password");
    let mut moved = store.settings().masked();
    moved.rclone_rc.url = "https://rc.example/rc/".into();
    moved.rclone_rc.password = Secret("rc-env-secret".into());
    let error = store
        .save(moved)
        .await
        .expect_err("hidden saved password, new URL");
    assert_eq!(error.path(), Some("rclone_rc.url"));
    let reloaded = ConfigStore::load(db.clone(), []).await.expect("reload");
    assert_eq!(reloaded.settings().rclone_rc, saved);

    // An unrelated save under a passwordless env URL stores nothing of it.
    db.write_config(&[], &["rclone_rc"]).await.expect("reset");
    let env_on = [env("ENABLED", "true"), env("URL", "https://rc.example/rc/")];
    let mut store = ConfigStore::load(db.clone(), env_on.clone())
        .await
        .expect("env URL");
    let mut other = store.settings().masked();
    other.sab.manual_category = "manual".into();
    store.save(other).await.expect("unrelated save");
    let reloaded = ConfigStore::load(db.clone(), []).await.expect("reload");
    assert_eq!(reloaded.settings().rclone_rc, RcloneRc::default());
    assert_eq!(reloaded.settings().sab.manual_category, "manual");

    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[tokio::test]
async fn import_sample_percent_defaults_independently_and_rejects_invalid_values() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;

    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    db.write_config(&[("health", r#"{"check_percent":100}"#)], &[])
        .await
        .expect("legacy settings");
    let store = ConfigStore::load(db.clone(), []).await.expect("load");
    assert_eq!(store.settings().health.check_percent, 100);
    assert_eq!(store.settings().health.import_check_percent, 5);

    assert!(
        serde_json::from_str::<Settings>(
            r#"{"health":{"check_percent":100,"import_check_percent":null}}"#,
        )
        .is_err()
    );
    for percent in [4, 101] {
        let mut settings = store.settings().clone();
        settings.health.import_check_percent = percent;
        let error = settings.validate().expect_err("invalid percentage");
        assert_eq!(error.path(), Some("health.import_check_percent"));
    }

    drop(store);
    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[tokio::test]
async fn a_readarr_instance_stops_loading_with_what_to_do() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;

    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let readarr = r#"[{"id":"0192f0a0-0000-7000-8000-000000000001","name":"books","profile":"readarr","url":"http://readarr:8787","api_key":"k"}]"#;
    let stopped = |result: Result<ConfigStore, Error>| match result {
        Err(Error::Invalid { path, message }) => {
            assert_eq!(path, "arr_instances");
            assert!(message.contains("\"books\" is a Readarr"), "{message}");
        }
        other => panic!("loaded: {:?}", other.err()),
    };

    let env = [("INFINIDYSK__ARR_INSTANCES".to_owned(), readarr.to_owned())];
    stopped(ConfigStore::load(db.clone(), env).await);
    db.write_config(&[("arr_instances", readarr)], &[])
        .await
        .expect("write");
    stopped(ConfigStore::load(db.clone(), []).await);
    let cleared = [("INFINIDYSK__ARR_INSTANCES".to_owned(), "[]".to_owned())];
    ConfigStore::load(db.clone(), cleared)
        .await
        .expect("the env list replaces the stored Readarr");

    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[tokio::test]
async fn out_of_range_stored_values_load_as_defaults_but_never_save() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;

    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let mut store = ConfigStore::load(db.clone(), []).await.expect("load");
    let mut settings = store.settings().clone();
    settings.providers.push(Provider {
        profile: Some("eweka".into()),
        password: Secret("pw".into()),
        ..Provider::default()
    });
    store.save(settings).await.expect("save");

    // As an older build or a hand edit could have stored them.
    let (_, raw) = db
        .config()
        .await
        .expect("query")
        .into_iter()
        .find(|(k, _)| k == "providers")
        .expect("providers stored");
    let mut providers: serde_json::Value = serde_json::from_str(&raw).expect("json");
    providers[0]["pipeline_depth"] = 99.into();
    db.write_config(
        &[
            ("providers", &providers.to_string()),
            ("sab", r#"{"manual_category":" "}"#),
        ],
        &[],
    )
    .await
    .expect("write");

    let mut store = ConfigStore::load(db.clone(), []).await.expect("load");
    assert_eq!(store.settings().providers[0].pipeline_depth, 4);
    assert_eq!(store.settings().sab.manual_category, "uncategorized");

    let mut blank = store.settings().clone();
    blank.sab.manual_category = String::new();
    assert!(matches!(
        store.save(blank).await,
        Err(Error::Invalid { .. })
    ));

    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[test]
fn library_dirs_stored_as_plain_paths_still_load() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.blocking_lock();

    let dirs: Vec<LibraryDir> =
        serde_json::from_str(r#"["/old", {"path": "/new", "arr_path": "/arr"}]"#).expect("parse");
    assert_eq!(
        dirs,
        [
            LibraryDir {
                path: "/old".into(),
                arr_path: String::new()
            },
            LibraryDir {
                path: "/new".into(),
                arr_path: "/arr".into()
            },
        ]
    );
}

#[test]
fn the_retired_idle_trim_experiment_no_longer_loads() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.blocking_lock();

    // Saved settings may still name the experiment we retired; it is dropped, not an error.
    let settings: Settings =
        serde_json::from_str(r#"{"experiments":["idle-memory-trim","weight-large"]}"#)
            .expect("old settings load");
    let saved = serde_json::to_vec(&settings).expect("save");
    let reloaded: Settings = serde_json::from_slice(&saved).expect("reload");
    assert_eq!(reloaded.experiments, vec!["weight-large".to_owned()]);
}

#[test]
fn history_retention_takes_days_or_forever_and_rejects_zero() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.blocking_lock();

    let mut settings = Settings::default();
    assert_eq!(
        settings.queue.history_retention_days,
        Some(30),
        "30 days by default"
    );
    for days in [1, 30, 3650] {
        settings.queue.history_retention_days = Some(days);
        settings.validate().expect("a day window is valid");
    }
    settings.queue.history_retention_days = None;
    settings.validate().expect("keeping history is valid");

    // 0 already means "delete at once" for NZB retention, so it is not a history window.
    settings.queue.history_retention_days = Some(0);
    let error = settings.validate().expect_err("0 is not a window");
    assert_eq!(error.path(), Some("queue.history_retention_days"));
    settings.queue.history_retention_days = Some(3651);
    let error = settings.validate().expect_err("beyond ten years");
    assert_eq!(error.path(), Some("queue.history_retention_days"));

    // A null survives a round trip, and a document without the key keeps the default.
    let saved = serde_json::to_vec(&settings).expect("save");
    let reloaded: Settings = serde_json::from_slice(&saved).expect("reload");
    assert_eq!(reloaded.queue.history_retention_days, Some(3651));
    let old: Settings = serde_json::from_str("{}").expect("old settings");
    assert_eq!(old.queue.history_retention_days, Some(30));
}

#[test]
fn retired_experiments_are_dropped_on_load() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.blocking_lock();

    let settings: Settings =
        serde_json::from_str(r#"{"experiments": ["retired", "weight-large", "weight-large"]}"#)
            .expect("parse");
    assert_eq!(settings.experiments, ["weight-large"]);
}

#[test]
fn sso_settings_are_checked_only_while_an_issuer_is_set() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.blocking_lock();

    let sso = |issuer: &str| {
        let mut s = Settings::default();
        s.auth.oidc.issuer = issuer.to_owned();
        s.auth.oidc.client_id = "dysk".to_owned();
        s.auth.oidc.client_secret = Secret("secret".into());
        s
    };
    let path = |mut s: Settings| s.validate().err().and_then(|e| e.path().map(str::to_owned));

    assert_eq!(path(sso("")), None);
    let authentik = "https://auth.example.com/application/o/dysk/";
    let mut no_secret = sso(authentik);
    no_secret.auth.oidc.client_secret = Secret::default();
    assert_eq!(path(no_secret).as_deref(), Some("auth.oidc.client_secret"));
    let mut ok = sso(authentik);
    ok.validate().expect("valid");
    assert_eq!(ok.auth.oidc.issuer, authentik, "the trailing slash stays");

    for issuer in ["http://auth.example.com", "http://10.0.0.5"] {
        assert_eq!(
            path(sso(issuer)).as_deref(),
            Some("auth.oidc.issuer"),
            "{issuer}"
        );
    }
    for issuer in [
        "http://127.0.0.1:9000",
        "http://localhost:9000",
        "http://[::1]:9000",
    ] {
        assert_eq!(path(sso(issuer)), None, "{issuer}");
    }

    let mut scopes = sso(authentik);
    scopes.auth.oidc.scopes = "  profile   email ".to_owned();
    scopes.validate().expect("valid");
    assert_eq!(scopes.auth.oidc.scopes, "profile email");

    let mut name = sso(authentik);
    name.auth.oidc.display_name = "  Acme   Account ".to_owned();
    name.validate().expect("valid");
    assert_eq!(name.auth.oidc.display_name(), "Acme Account");
    assert_eq!(sso(authentik).auth.oidc.display_name(), "SSO");
    for bad in ["a".repeat(41), "Acme\u{7}".to_owned()] {
        let mut s = sso(authentik);
        s.auth.oidc.display_name = bad;
        assert_eq!(path(s).as_deref(), Some("auth.oidc.display_name"));
    }

    for (uri, want) in [
        ("https://dysk.example.com/sso/cb", None),
        (
            "https://dysk.example.com/cb#x",
            Some("auth.oidc.redirect_uri"),
        ),
        ("ftp://dysk.example.com/cb", Some("auth.oidc.redirect_uri")),
    ] {
        let mut s = sso(authentik);
        s.auth.oidc.redirect_uri = uri.to_owned();
        assert_eq!(path(s).as_deref(), want, "{uri}");
    }
}

#[test]
fn password_login_stays_on_while_sso_is_off() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.blocking_lock();

    let mut s = Settings::default();
    s.auth.local_login = false;
    assert!(s.auth.password_login());
    s.auth.oidc.issuer = "https://auth.example.com".to_owned();
    s.auth.oidc.client_id = "dysk".to_owned();
    s.auth.oidc.client_secret = Secret("secret".into());
    s.validate().expect("valid");
    assert!(!s.auth.password_login());
}

#[test]
fn validation_rejects_unknown_catalog_entries_and_bad_arr_urls() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.blocking_lock();

    let custom = |backbone: Option<&str>| Settings {
        providers: vec![Provider {
            hostname: "news.example.com".into(),
            backbone: backbone.map(Into::into),
            ..Provider::default()
        }],
        ..Settings::default()
    };
    assert!(
        custom(None).validate().is_ok(),
        "a custom provider may be its own group"
    );
    assert!(custom(Some("eweka")).validate().is_ok());
    assert!(matches!(
        custom(Some("mine")).validate(),
        Err(Error::Invalid { .. })
    ));

    let mut wrong_host = Settings {
        providers: vec![Provider {
            profile: Some("eweka".into()),
            hostname: "news.example.com".into(),
            ..Provider::default()
        }],
        ..Settings::default()
    };
    assert!(matches!(wrong_host.validate(), Err(Error::Invalid { .. })));

    let old: Provider = serde_json::from_str(r#"{"hostname":"news.example.com"}"#).expect("json");
    assert_eq!(old.pipeline_depth, 4, "saved providers keep the old depth");
    for (depth, ok) in [(0, false), (1, true), (16, true), (17, false)] {
        let mut settings = custom(None);
        settings.providers[0].pipeline_depth = depth;
        assert_eq!(settings.validate().is_ok(), ok, "depth {depth}");
    }

    let mut arr = Settings {
        arr_instances: vec![ArrInstance {
            id: uuid::Uuid::now_v7(),
            name: "tv".into(),
            profile: ArrProfile::Sonarr,
            url: "ftp://arr".into(),
            api_key: Secret("k".into()),
            enabled: true,
        }],
        ..Settings::default()
    };
    assert!(matches!(arr.validate(), Err(Error::Invalid { .. })));
    arr.arr_instances[0].url = "http://sonarr:8989".into();
    assert!(arr.validate().is_ok());

    let mut network = Settings::default();
    network.network.trusted_proxies = vec![" 172.18.0.0/16 ".into(), String::new(), "::1".into()];
    assert!(network.validate().is_ok());
    assert_eq!(network.network.trusted_proxies, ["172.18.0.0/16", "::1"]);
    network.network.trusted_proxies.push("proxy.lan".into());
    assert!(matches!(network.validate(), Err(Error::Invalid { .. })));

    // The address block list takes a count, a window and a duration in range (#828).
    let mut block = Settings::default();
    assert!(block.validate().is_ok());
    for (threshold, window, duration, ok) in [
        (1, 1, 0, true),
        (10_000, 10_080, 5_256_000, true),
        (0, 60, 1440, false),
        (10_001, 60, 1440, false),
        (20, 0, 1440, false),
        (20, 10_081, 1440, false),
        (20, 60, 5_256_001, false),
    ] {
        block.auth.ip_block.threshold = threshold;
        block.auth.ip_block.window_minutes = window;
        block.auth.ip_block.duration_minutes = duration;
        assert_eq!(
            block.validate().is_ok(),
            ok,
            "{threshold}/{window}/{duration}"
        );
    }

    // The new-device alert takes a pause of at most a day (#830).
    let mut alert = Settings::default();
    for (seconds, ok) in [(0, true), (300, true), (86_400, true), (86_401, false)] {
        alert.auth.login_alert.min_interval_seconds = seconds;
        assert_eq!(alert.validate().is_ok(), ok, "{seconds}");
    }

    let mut local = Settings::default();
    local.auth.local_networks = vec![" 192.168.1.0/24 ".into(), String::new(), "::1".into()];
    assert!(local.validate().is_ok());
    assert_eq!(local.auth.local_networks, ["192.168.1.0/24", "::1"]);
    local.auth.local_networks.push("my.lan".into());
    assert!(matches!(local.validate(), Err(Error::Invalid { .. })));

    let mut strm = Settings::default();
    strm.imports.strategy = infinidysk::config::ImportStrategy::Strm;
    assert!(
        matches!(strm.validate(), Err(Error::Invalid { .. })),
        "STRM links need a public URL"
    );
    strm.network.public_url = "https://media.example/".into();
    assert!(strm.validate().is_ok());
    let old: Settings = serde_json::from_str("{}").expect("json");
    assert!(
        old.network
            .trusted_proxies
            .contains(&"192.168.0.0/16".to_owned())
    );

    let mut public = Settings::default();
    public.network.public_url = " https://media.example.com/infinidysk/ ".into();
    assert!(public.validate().is_ok());
    assert_eq!(
        public.network.public_url,
        "https://media.example.com/infinidysk"
    );
    public.network.public_url = "media.example.com".into();
    assert!(matches!(public.validate(), Err(Error::Invalid { .. })));

    // One certificate for the HTTPS web interface and the NNTP listener (#570).
    let mut tls = Settings::default();
    assert!(!tls.tls.https_enabled, "HTTPS is opt-in");
    assert_eq!(tls.tls.https_port, 3443);
    assert!(
        tls.validate().is_ok(),
        "no files means the generated certificate"
    );
    tls.tls.cert_file = " /certs/chain.pem ".into();
    assert!(
        matches!(tls.validate(), Err(Error::Invalid { path, .. }) if path == "tls.cert_file"),
        "a certificate needs its key"
    );
    tls.tls.key_file = "/certs/key.pem".into();
    assert!(tls.validate().is_ok());
    assert_eq!(tls.tls.cert_file, "/certs/chain.pem");
    tls.tls.https_port = 0;
    assert!(matches!(tls.validate(), Err(Error::Invalid { path, .. }) if path == "tls.https_port"));
    tls.tls.https_port = 8443;
    tls.tls.names = vec![
        " Media.Example.com ".into(),
        String::new(),
        "media.example.com".into(),
        "192.168.1.5".into(),
    ];
    assert!(tls.validate().is_ok());
    assert_eq!(tls.tls.names, ["192.168.1.5", "media.example.com"]);
    tls.tls.names.push("not a host".into());
    assert!(matches!(tls.validate(), Err(Error::Invalid { path, .. }) if path == "tls.names"));

    // The NNTP listener is off by default and keeps its ports apart (#570).
    let mut nntp = Settings::default();
    assert!(!nntp.nntp_listener.enabled, "the listener is opt-in");
    assert!(
        !nntp.nntp_listener.allow_plaintext,
        "tokens are not sent in clear"
    );
    assert_eq!(nntp.nntp_listener.tls_port, 0, "implicit TLS is opt-in");
    assert!(nntp.validate().is_ok());
    nntp.nntp_listener.tls_port = nntp.nntp_listener.port;
    assert!(
        matches!(nntp.validate(), Err(Error::Invalid { path, .. }) if path == "nntp_listener.tls_port")
    );
    nntp.nntp_listener.tls_port = 563;
    assert!(nntp.validate().is_ok());
    nntp.nntp_listener.port = 0;
    assert!(
        matches!(nntp.validate(), Err(Error::Invalid { path, .. }) if path == "nntp_listener.port")
    );
    nntp.nntp_listener.port = 1119;
    nntp.nntp_listener.max_connections = 0;
    assert!(
        matches!(nntp.validate(), Err(Error::Invalid { path, .. }) if path == "nntp_listener.max_connections")
    );
    nntp.nntp_listener.max_connections = 5;
    nntp.nntp_listener.idle_timeout_seconds = 1;
    assert!(
        matches!(nntp.validate(), Err(Error::Invalid { path, .. }) if path == "nntp_listener.idle_timeout_seconds")
    );

    // Remove unread downloads: one literal folder name per entry, blanks named by place.
    let mut unread = Settings::default();
    unread.maintenance.unread_categories = vec!["Old".into(), "  ".into()];
    match unread.validate() {
        Err(Error::Invalid { path, message }) => {
            assert_eq!(path, "maintenance.unread_categories");
            assert_eq!(message, "Category 2 must not be empty");
        }
        other => panic!("a blank entry passed: {other:?}"),
    }
    unread.maintenance.unread_categories = vec![" a,b ".into(), "OLD".into(), "old".into()];
    assert!(unread.validate().is_ok());
    assert_eq!(
        unread.maintenance.unread_categories,
        ["a,b", "OLD"],
        "a comma is one entry; duplicates go by case"
    );
    unread.maintenance.unread_days = 6;
    assert!(matches!(
        unread.validate(),
        Err(Error::Invalid {
            path: "maintenance.unread_days",
            ..
        })
    ));
}

#[tokio::test]
async fn socks5_proxy_settings_validate_and_publish_process_wide() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;

    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let env = [
        (
            "INFINIDYSK__PROXY__SOCKS5".to_owned(),
            " socks5h://gluetun:1080 ".to_owned(),
        ),
        (
            "INFINIDYSK__PROXY__SOCKS5_BYPASS".to_owned(),
            "sonarr.lan, 192.168.0.0/16".to_owned(),
        ),
    ];
    let mut store = ConfigStore::load(db.clone(), env).await.expect("load");
    assert_eq!(store.settings().proxy.socks5, " socks5h://gluetun:1080 ");
    // Loading publishes the process-wide proxy state that connections read per connect.
    let proxy = infinidysk_proxy::global();
    assert!(proxy.is_configured());
    assert_eq!(
        proxy
            .proxy_for("news.example.com")
            .map(infinidysk_proxy::Socks5Url::port),
        Some(1080)
    );
    assert!(
        proxy.proxy_for("sonarr.lan").is_none(),
        "bypass entry stays direct"
    );
    assert!(
        proxy.proxy_for("192.168.1.20").is_none(),
        "CIDR entry stays direct"
    );
    assert!(
        proxy.proxy_for("gluetun").is_none(),
        "single-label name stays direct"
    );
    // Env-locked fields cannot be changed through save.
    let mut settings = store.settings().clone();
    settings.proxy.socks5 = "socks5://other:1080".into();
    assert!(matches!(store.save(settings).await, Err(Error::Locked(_))));
    // Saving otherwise works and keeps the proxy published.
    let mut settings = store.settings().clone();
    settings.health.check_percent = 10;
    store.save(settings).await.expect("save");
    assert!(infinidysk_proxy::global().is_configured());
    infinidysk_proxy::set_global(infinidysk_proxy::OutboundProxy::default());
}

#[test]
fn socks5_proxy_settings_validate_without_a_store() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.blocking_lock();

    let mut settings = Settings::default();
    assert!(settings.validate().is_ok());
    assert!(!infinidysk_proxy::OutboundProxy::new(None, None).is_configured());
    settings.proxy.socks5 = "socks5://gluetun:1080".into();
    settings.proxy.socks5_bypass = "api.internal, .lan, 192.168.0.0/16, 10.1.2.3, *".into();
    assert!(settings.validate().is_ok());
    for bad in [
        "socks5://gluetun",
        "socks5://gluetun:0",
        "socks5://user:pass@gluetun:1080",
        "http://gluetun:1080",
    ] {
        settings.proxy.socks5 = bad.into();
        assert!(
            matches!(settings.validate(), Err(Error::Invalid { .. })),
            "{bad}"
        );
    }
    settings.proxy.socks5 = "socks5://gluetun:1080".into();
    settings.proxy.socks5_bypass = "sonarr:8989".into();
    assert!(matches!(settings.validate(), Err(Error::Invalid { .. })));
}

#[test]
fn read_ahead_repair_settings_have_v1_defaults_and_range() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.blocking_lock();

    // v1: repair.readahead.enabled (default off), repair.readahead.window-seconds
    // (default 45, range 5..600).
    let mut settings = Settings::default();
    assert!(!settings.repair.readahead_enabled);
    assert_eq!(settings.repair.readahead_window_seconds, 45);
    assert!(settings.validate().is_ok());

    settings.repair.readahead_enabled = true;
    settings.repair.readahead_window_seconds = 5;
    assert!(settings.validate().is_ok());
    settings.repair.readahead_window_seconds = 600;
    assert!(settings.validate().is_ok());
    settings.repair.readahead_window_seconds = 4;
    assert!(matches!(settings.validate(), Err(Error::Invalid { .. })));
    settings.repair.readahead_window_seconds = 601;
    assert!(matches!(settings.validate(), Err(Error::Invalid { .. })));
}

#[test]
fn read_ahead_window_takes_up_to_16_gb_and_leaves_the_preset_in_charge() {
    let mut settings = Settings::default();
    assert_eq!(settings.performance.read_ahead_mb, None);
    assert_eq!(settings.performance.effective().read_ahead_mb, 60);
    assert!(settings.validate().is_ok());

    // 1.25 GB and the old values keep working; 16 GB is the new ceiling.
    for mb in [1, 1250, 16_000] {
        settings.performance.read_ahead_mb = Some(mb);
        assert!(
            settings.validate().is_ok(),
            "{mb}: {:?}",
            settings.validate()
        );
        assert_eq!(settings.performance.effective().read_ahead_mb, mb);
    }

    for mb in [0, 16_001] {
        settings.performance.read_ahead_mb = Some(mb);
        let error = settings.validate().unwrap_err();
        assert_eq!(error.path(), Some("performance.read_ahead_mb"), "{mb}");
    }
}

#[test]
fn strm_probe_is_off_by_default_and_follows_the_strm_strategy() {
    let mut settings = Settings::default();
    assert!(
        !settings.imports.strm_probe,
        "existing installs keep their imports unanalyzed"
    );
    assert!(settings.validate().is_ok());

    // STRM mode needs a playback address; the analysis setting adds no rule of its own.
    settings.imports.strategy = infinidysk::config::ImportStrategy::Strm;
    settings.network.public_url = "https://media.example".into();
    settings.imports.strm_probe = true;
    assert!(settings.validate().is_ok(), "{:?}", settings.validate());
}

#[test]
fn webdav_idle_timeout_has_v1_default_and_range() {
    // v1: usenet.streaming-write-timeout-seconds (range 0..=600, 0 disables). The default
    // is 300 so paced players that pause on a full buffer keep their connection (#635).
    let mut settings = Settings::default();
    assert_eq!(settings.webdav.idle_timeout_seconds, 300);
    assert!(settings.validate().is_ok());

    settings.webdav.idle_timeout_seconds = 0;
    assert!(settings.validate().is_ok());
    settings.webdav.idle_timeout_seconds = 600;
    assert!(settings.validate().is_ok());
    settings.webdav.idle_timeout_seconds = 601;
    let error = settings.validate().unwrap_err();
    assert_eq!(error.path(), Some("webdav.idle_timeout_seconds"));
}

#[tokio::test]
async fn read_ahead_repair_env_overlay_applies_and_out_of_range_resets() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;

    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let env = [
        (
            "INFINIDYSK__REPAIR__READAHEAD_ENABLED".to_owned(),
            "true".to_owned(),
        ),
        (
            "INFINIDYSK__REPAIR__READAHEAD_WINDOW_SECONDS".to_owned(),
            "120".to_owned(),
        ),
    ];
    let store = ConfigStore::load(db.clone(), env).await.expect("load");
    assert!(store.settings().repair.readahead_enabled);
    assert_eq!(store.settings().repair.readahead_window_seconds, 120);
    assert!(
        store
            .locked()
            .any(|path| path == "repair.readahead_enabled")
    );

    // An out-of-range env value loads as the default, like other numeric settings.
    let env = [(
        "INFINIDYSK__REPAIR__READAHEAD_WINDOW_SECONDS".to_owned(),
        "9999".to_owned(),
    )];
    let store = ConfigStore::load(db, env).await.expect("load");
    assert_eq!(store.settings().repair.readahead_window_seconds, 45);
}

#[tokio::test]
async fn global_network_caps_load_from_env_and_reject_out_of_range_values() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;

    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let env = [
        (
            "INFINIDYSK__NETWORK__DOWNLOAD_LIMIT_MB_PER_S".to_owned(),
            "100".to_owned(),
        ),
        (
            "INFINIDYSK__NETWORK__MAX_CONNECTIONS".to_owned(),
            "12".to_owned(),
        ),
    ];
    let store = ConfigStore::load(db.clone(), env).await.expect("load");
    assert_eq!(store.settings().network.download_limit_mb_per_s, Some(100));
    assert_eq!(store.settings().network.max_connections, Some(12));
    let mut locked: Vec<_> = store.locked().collect();
    locked.sort();
    assert_eq!(
        locked,
        ["network.download_limit_mb_per_s", "network.max_connections"]
    );

    // Zero is out of range for both caps and loads as no cap, like a stored bad value.
    let env = [
        (
            "INFINIDYSK__NETWORK__DOWNLOAD_LIMIT_MB_PER_S".to_owned(),
            "0".to_owned(),
        ),
        (
            "INFINIDYSK__NETWORK__MAX_CONNECTIONS".to_owned(),
            "0".to_owned(),
        ),
    ];
    let store = ConfigStore::load(db, env).await.expect("load");
    assert_eq!(store.settings().network.download_limit_mb_per_s, None);
    assert_eq!(store.settings().network.max_connections, None);

    let mut settings = Settings::default();
    settings.network.max_connections = Some(0);
    assert_eq!(
        settings
            .validate()
            .err()
            .and_then(|e| e.path().map(str::to_owned)),
        Some("network.max_connections".to_owned())
    );
}

#[test]
fn handoff_permissions_accept_octal_modes_and_reject_the_rest() {
    let path = |perms: Option<&str>| {
        let mut s = Settings::default();
        s.imports.handoff_permissions = perms.map(str::to_owned);
        s.validate().err().and_then(|e| e.path().map(str::to_owned))
    };
    assert_eq!(path(None), None);
    for good in ["664", " 2775 ", "777", "0644"] {
        let mut s = Settings::default();
        s.imports.handoff_permissions = Some(good.to_owned());
        s.validate().expect("valid");
        assert_eq!(
            s.imports.handoff_mode(),
            Some(Mode::from_bits_truncate(
                nix::libc::mode_t::from_str_radix(good.trim(), 8).unwrap()
            )),
            "{good}"
        );
    }
    for bad in ["888", "12345", "-1", "abc", ""] {
        assert_eq!(
            path(Some(bad)).as_deref(),
            Some("imports.handoff_permissions"),
            "{bad}"
        );
    }
}

#[test]
fn the_umask_accepts_octal_masks_and_rejects_the_rest() {
    let path = |umask: Option<&str>| {
        let mut s = Settings::default();
        s.imports.umask = umask.map(str::to_owned);
        s.validate().err().and_then(|e| e.path().map(str::to_owned))
    };
    assert_eq!(path(None), None);
    for good in ["002", " 022 ", "077", "0022"] {
        let mut s = Settings::default();
        s.imports.umask = Some(good.to_owned());
        s.validate().expect("valid");
        assert_eq!(
            s.imports.umask_mode(),
            Some(Mode::from_bits_truncate(
                nix::libc::mode_t::from_str_radix(good.trim(), 8).unwrap()
            )),
            "{good}"
        );
    }
    for bad in ["888", "12345", "-1", "abc", ""] {
        assert_eq!(path(Some(bad)).as_deref(), Some("imports.umask"), "{bad}");
    }
}

#[test]
fn an_unparsable_mode_is_refused_before_the_strm_folder_is_probed() {
    let mut s = Settings::default();
    s.imports.umask = Some("abc".to_owned());
    assert_eq!(
        s.imports
            .check_modes()
            .err()
            .and_then(|e| e.path().map(str::to_owned)),
        Some("imports.umask".to_owned())
    );

    s.imports.umask = Some(" 002 ".to_owned());
    s.imports.check_modes().expect("valid");
    assert_eq!(
        s.imports.umask.as_deref(),
        Some("002"),
        "trimmed for the write"
    );
}

#[test]
fn the_umask_masks_what_neodysk_writes_and_exact_permissions_win() {
    let modes = |umask: Option<&str>, exact: Option<&str>| {
        let mut s = Settings::default();
        s.imports.umask = umask.map(str::to_owned);
        s.imports.handoff_permissions = exact.map(str::to_owned);
        s.validate().expect("valid");
        let modes = s.imports.write_modes();
        (
            modes.file().map(|m| m.bits() & 0o7777),
            modes.dir().map(|m| m.bits() & 0o7777),
            s.imports.cache_mode(),
            s.imports.reported_permissions(),
        )
    };
    assert_eq!(modes(None, None), (None, None, None, String::new()));
    assert_eq!(
        modes(Some("002"), None),
        (Some(0o664), Some(0o775), Some(0o664), "664".to_owned()),
        "a group-writable handoff, and the same mode reported to SAB clients"
    );
    assert_eq!(
        modes(Some("022"), None),
        (Some(0o644), Some(0o755), Some(0o644), "644".to_owned())
    );
    assert_eq!(
        modes(Some("002"), Some("664")),
        (Some(0o664), Some(0o664), Some(0o664), "664".to_owned()),
        "the exact chmod wins over the umask"
    );
}

#[test]
fn the_unread_cleanup_key_must_differ_from_the_sab_key() {
    let mut s = Settings::default();
    s.sab.api_key = Secret("same".into());
    s.sab.unread_api_key = Secret("same".into());
    assert!(matches!(
        s.validate(),
        Err(Error::Invalid {
            path: "sab.unread_api_key",
            ..
        })
    ));
    s.sab.unread_api_key = Secret("other".into());
    assert!(s.validate().is_ok());
    s.sab.api_key = Secret::default();
    s.sab.unread_api_key = Secret::default();
    assert!(s.validate().is_ok(), "both unset is the default");
}

fn forwarding() -> Settings {
    let mut s = Settings::default();
    s.sab_fallback.url = " http://sabnzbd:8080/ ".into();
    s.sab_fallback.api_key = Secret("fallback-key".into());
    s.sab_fallback.categories = vec![" tv ".into(), "TV".into(), String::new()];
    s.sab_fallback.completed_dir_remote = "/downloads/complete/".into();
    s.sab_fallback.completed_dir_local = "/mnt/sab/".into();
    s
}

#[test]
fn the_sab_fallback_is_off_by_default_and_trims_what_it_keeps() {
    let mut off = Settings::default();
    assert!(off.validate().is_ok());
    assert!(!off.sab_fallback.enabled());
    assert_eq!(off.sab_fallback.categories, Vec::<String>::new());
    assert_eq!(off.sab_fallback.poll_interval_s, 30);

    let mut s = forwarding();
    s.validate().expect("valid");
    let f = &s.sab_fallback;
    assert!(f.enabled());
    assert_eq!(f.url, "http://sabnzbd:8080");
    assert_eq!(f.categories, ["tv"], "trimmed, de-duplicated, no blanks");
    assert_eq!(f.completed_dir_remote, "/downloads/complete");
    assert_eq!(f.completed_dir_local, "/mnt/sab");
}

#[test]
fn the_sab_fallback_needs_its_connection_while_categories_are_selected() {
    for (path, edit) in [
        (
            "sab_fallback.url",
            (|s: &mut Settings| s.sab_fallback.url.clear()) as fn(&mut Settings),
        ),
        ("sab_fallback.api_key", |s| {
            s.sab_fallback.api_key = Secret::default();
        }),
        ("sab_fallback.completed_dir_remote", |s| {
            s.sab_fallback.completed_dir_remote.clear();
        }),
        ("sab_fallback.completed_dir_local", |s| {
            s.sab_fallback.completed_dir_local.clear();
        }),
    ] {
        let mut s = forwarding();
        edit(&mut s);
        let error = s.validate().expect_err(path);
        assert!(
            matches!(&error, Error::Invalid { path: p, .. } if *p == path),
            "{error:?}"
        );
        // With no category selected the same gaps are fine.
        s.sab_fallback.categories.clear();
        assert!(s.validate().is_ok(), "{path} without categories");
    }
}

#[test]
fn the_sab_fallback_rejects_bad_categories_paths_urls_and_intervals() {
    let mut s = forwarding();
    s.sab_fallback.categories = vec!["unknown".into()];
    assert!(matches!(
        s.validate(),
        Err(Error::Invalid {
            path: "sab_fallback.categories",
            ..
        })
    ));

    let mut s = forwarding();
    s.sab_fallback.completed_dir_local = "relative/dir".into();
    assert!(matches!(
        s.validate(),
        Err(Error::Invalid {
            path: "sab_fallback.completed_dir_local",
            ..
        })
    ));

    let mut s = forwarding();
    s.sab_fallback.url = "ftp://sabnzbd:8080/secret-path".into();
    let error = s.validate().expect_err("scheme");
    assert!(matches!(
        error,
        Error::Invalid {
            path: "sab_fallback.url",
            ..
        }
    ));
    assert!(
        !error.to_string().contains("secret-path"),
        "the URL stays out of errors"
    );

    for seconds in [9, 301] {
        let mut s = forwarding();
        s.sab_fallback.poll_interval_s = seconds;
        assert!(matches!(
            s.validate(),
            Err(Error::Invalid {
                path: "sab_fallback.poll_interval_s",
                ..
            })
        ));
    }
}

#[tokio::test]
async fn the_sab_fallback_key_is_masked_restored_and_listed_as_a_secret() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;
    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let mut store = ConfigStore::load(db.clone(), []).await.expect("load");
    store.save(forwarding()).await.expect("save");
    assert!(
        store
            .settings()
            .secrets()
            .contains(&"fallback-key".to_owned())
    );

    let shown = store.settings().masked();
    assert_eq!(shown.sab_fallback.api_key, Secret(MASK.into()));
    let json = serde_json::to_string(&shown).expect("json");
    assert!(
        !json.contains("fallback-key"),
        "the settings GET hides the key"
    );

    let mut edited = shown;
    edited.sab_fallback.poll_interval_s = 60;
    store.save(edited).await.expect("save");
    assert_eq!(
        store.settings().sab_fallback.api_key,
        Secret("fallback-key".into()),
        "the mask keeps the stored key"
    );
    assert_eq!(store.settings().sab_fallback.poll_interval_s, 60);

    db.close().await;
    let _ = std::fs::remove_file(path);
}

#[test]
fn the_nzb_fetch_allowlist_takes_manual_entries_and_enabled_indexer_hosts() {
    use infinidysk_indexer::models::ConnectionDetails;

    let indexer = |name: &str, url: &str, enabled: bool| ConnectionDetails {
        name: name.into(),
        url: url.into(),
        enabled,
        ..ConnectionDetails::default()
    };

    let mut s = Settings::default();
    assert!(
        s.effective_fetch_allow_hosts().is_empty(),
        "off means the list stays empty"
    );
    s.indexers.indexers = vec![
        indexer("a", "https://Indexer.One:9696/1/api", true),
        indexer("b", "http://indexer.two", true),
        // A disabled indexer contributes nothing: disabling it drops its host at once.
        indexer("c", "https://disabled.example", false),
    ];
    s.network.fetch_allow_hosts = vec!["manual.example".into(), "INDEXER.one".into()];
    assert_eq!(
        s.effective_fetch_allow_hosts(),
        ["indexer.one", "indexer.two", "manual.example"],
        "indexer hosts come first, everything lowercased and deduped"
    );

    // A disabled indexer takes its host with it, unless a manual entry names it.
    s.indexers.indexers[0].enabled = false;
    assert_eq!(
        s.effective_fetch_allow_hosts(),
        ["indexer.two", "manual.example", "indexer.one"],
        "only the manual entry keeps indexer.one"
    );
    s.network.fetch_allow_hosts.clear();
    assert_eq!(s.effective_fetch_allow_hosts(), ["indexer.two"]);

    // Manual entries are saved as the bare host: a pasted URL or host:port loses the rest.
    let mut saved = Settings::default();
    saved.network.fetch_allow_hosts = vec![
        " https://Manual.Example:9696/api ".into(),
        "list.example".into(),
        " [::1] ".into(),
        "   ".into(),
    ];
    assert!(saved.validate().is_ok());
    assert_eq!(
        saved.network.fetch_allow_hosts,
        ["manual.example", "list.example", "::1"]
    );
    saved.network.fetch_allow_hosts.push("not a host".into());
    assert!(matches!(
        saved.validate(),
        Err(Error::Invalid {
            path: "network.fetch_allow_hosts",
            ..
        })
    ));
}

async fn temp_db() -> Db {
    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect")
}

/// Everything the settings table holds, as one string to scan.
async fn stored_text(db: &Db) -> String {
    db.config()
        .await
        .expect("config")
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn webdav_passwords_are_stored_as_hmac_and_survive_masked_saves() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;
    let db = temp_db().await;
    let mut store = ConfigStore::load(db.clone(), []).await.expect("load");
    store.generate_missing_secrets().await.expect("secrets");

    let mut settings = store.settings().clone();
    settings.webdav.password = Secret("dav-plain-pass".into());
    settings.webdav.read_only_user = "reader".into();
    settings.webdav.read_only_password = Secret("ro-plain-pass".into());
    store.save(settings).await.expect("save");

    let dav = &store.settings().webdav;
    let key = dav.hash_key.0.clone();
    assert!(!key.is_empty(), "the install key is generated");
    assert_eq!(
        dav.password.0,
        infinidysk_webdav::hash_password(&key, "dav-plain-pass")
    );
    assert_eq!(
        dav.read_only_password.0,
        infinidysk_webdav::hash_password(&key, "ro-plain-pass")
    );
    let text = stored_text(&db).await;
    assert!(!text.contains("dav-plain-pass"), "plain password stored");
    assert!(!text.contains("ro-plain-pass"), "plain password stored");

    // The UI sends the mask back for an unchanged password; the hash stays as it was.
    let before = store.settings().webdav.clone();
    let mut again = store.settings().masked();
    assert_eq!(again.webdav.password.0, MASK);
    assert_eq!(again.webdav.hash_key.0, MASK, "the key is not shown either");
    again.webdav.read_only_user = "reader2".into();
    store.save(again).await.expect("masked save");
    let dav = &store.settings().webdav;
    assert_eq!(dav.password, before.password);
    assert_eq!(dav.read_only_password, before.read_only_password);
    assert_eq!(dav.hash_key, before.hash_key);
}

#[tokio::test]
async fn plain_webdav_passwords_stored_by_older_versions_are_hashed_at_startup() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;
    let db = temp_db().await;
    db.write_config(
        &[(
            "webdav",
            r#"{"user":"admin","password":"old-plain-pass","read_only_user":"r","read_only_password":"old-ro-pass"}"#,
        )],
        &[],
    )
    .await
    .expect("older settings");
    let mut store = ConfigStore::load(db.clone(), []).await.expect("load");
    store.generate_missing_secrets().await.expect("secrets");

    let dav = &store.settings().webdav;
    assert_eq!(
        dav.password.0,
        infinidysk_webdav::hash_password(&dav.hash_key.0, "old-plain-pass")
    );
    assert_eq!(
        dav.read_only_password.0,
        infinidysk_webdav::hash_password(&dav.hash_key.0, "old-ro-pass")
    );
    let text = stored_text(&db).await;
    assert!(!text.contains("old-plain-pass") && !text.contains("old-ro-pass"));

    // A second start changes nothing.
    let first = store.settings().webdav.clone();
    let mut again = ConfigStore::load(db.clone(), []).await.expect("reload");
    again.generate_missing_secrets().await.expect("secrets");
    assert_eq!(again.settings().webdav, first);
}

#[tokio::test]
async fn an_env_set_webdav_password_stays_as_given_and_locked() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;
    let db = temp_db().await;
    let env = [(
        "INFINIDYSK__WEBDAV__PASSWORD".to_owned(),
        "env-dav-pass".to_owned(),
    )];
    let mut store = ConfigStore::load(db.clone(), env).await.expect("load");
    store.generate_missing_secrets().await.expect("secrets");
    assert_eq!(store.settings().webdav.password.0, "env-dav-pass");
    assert!(!stored_text(&db).await.contains("env-dav-pass"));

    let mut settings = store.settings().masked();
    settings.webdav.read_only_user = "reader".into();
    settings.webdav.read_only_password = Secret("ro-pass-1".into());
    store.save(settings).await.expect("save");
    assert_eq!(store.settings().webdav.password.0, "env-dav-pass");
    assert!(infinidysk_webdav::is_hashed(
        &store.settings().webdav.read_only_password.0
    ));
}

#[tokio::test]
async fn the_webdav_hash_key_cannot_be_replaced_through_a_save() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;
    let db = temp_db().await;
    let mut store = ConfigStore::load(db, []).await.expect("load");
    store.generate_missing_secrets().await.expect("secrets");
    let mut settings = store.settings().clone();
    settings.webdav.password = Secret("dav-plain-pass".into());
    store.save(settings).await.expect("save");
    let before = store.settings().webdav.clone();

    // A client that sends another key, or none, must not invalidate the stored hashes.
    for key in ["attacker-key", ""] {
        let mut settings = store.settings().masked();
        settings.webdav.hash_key = Secret(key.into());
        store.save(settings).await.expect("save");
        assert_eq!(store.settings().webdav, before, "key {key:?} was taken");
    }
}

#[tokio::test]
async fn a_plain_password_stored_before_an_env_override_is_hashed_in_the_database() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;
    let db = temp_db().await;
    db.write_config(
        &[(
            "webdav",
            r#"{"user":"admin","password":"stale-plain-pass"}"#,
        )],
        &[],
    )
    .await
    .expect("older settings");
    let env = [(
        "INFINIDYSK__WEBDAV__PASSWORD".to_owned(),
        "env-dav-pass".to_owned(),
    )];
    let mut store = ConfigStore::load(db.clone(), env.clone())
        .await
        .expect("load");
    store.generate_missing_secrets().await.expect("secrets");
    assert_eq!(store.settings().webdav.password.0, "env-dav-pass");
    assert!(!stored_text(&db).await.contains("stale-plain-pass"));

    // Without the env variable the old password still works, now as a hash.
    let mut store = ConfigStore::load(db.clone(), []).await.expect("reload");
    store.generate_missing_secrets().await.expect("secrets");
    let dav = &store.settings().webdav;
    assert_eq!(
        dav.password.0,
        infinidysk_webdav::hash_password(&dav.hash_key.0, "stale-plain-pass")
    );
}

#[tokio::test]
async fn the_prowlarr_key_is_masked_and_survives_a_masked_save() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;
    let db = temp_db().await;
    let mut store = ConfigStore::load(db, []).await.expect("load");
    let mut settings = store.settings().clone();
    settings.prowlarr.api_key = Secret("prowlarr-key-123".into());
    store.save(settings).await.expect("save");

    let mut masked = store.settings().masked();
    assert_eq!(masked.prowlarr.api_key.0, MASK);
    masked.prowlarr.url = "http://prowlarr:9696".into();
    store.save(masked).await.expect("masked save");
    assert_eq!(store.settings().prowlarr.api_key.0, "prowlarr-key-123");
    assert_eq!(store.settings().prowlarr.url, "http://prowlarr:9696");
}

fn with_feed(edit: impl FnOnce(&mut infinidysk::config::FeedSource)) -> Settings {
    let mut s = Settings::default();
    let mut feed = infinidysk::config::FeedSource {
        category: " TV ".into(),
        url: Secret(" https://indexer.example/rss?apikey=k ".into()),
        ..infinidysk::config::FeedSource::default()
    };
    edit(&mut feed);
    s.feeds = vec![feed];
    s
}

#[test]
fn feeds_are_off_by_default_and_are_trimmed_and_matched_to_a_category() {
    let mut off = Settings::default();
    assert!(off.validate().is_ok());
    assert_eq!(off.feeds, []);

    let mut s = with_feed(|f| f.include_regex = " 2160p ".into());
    s.validate().expect("valid");
    let feed = &s.feeds[0];
    assert_eq!(
        feed.category, "tv",
        "the category takes the configured spelling"
    );
    assert_eq!(feed.url.0, "https://indexer.example/rss?apikey=k");
    assert_eq!(feed.include_regex, "2160p");
    assert_eq!(feed.poll_interval_minutes, 15);

    let mut s = with_feed(|_| {});
    s.feeds.push(s.feeds[0].clone());
    s.validate().expect("valid");
    assert_eq!(s.feeds.len(), 1, "the same category and URL is kept once");
}

#[test]
fn a_feed_url_is_masked_and_listed_as_a_secret() {
    let mut stored = with_feed(|_| {});
    stored.validate().expect("valid");
    let id = stored.feeds[0].id.clone();
    assert!(!id.is_empty(), "the server names the feed");
    let masked = stored.masked();
    assert_eq!(masked.feeds[0].url.0, MASK);
    assert_eq!(masked.feeds[0].id, id);
    assert!(stored.secrets().contains(&stored.feeds[0].url.0));
}

#[test]
fn feeds_reject_a_short_interval_an_unknown_category_a_bad_url_and_a_bad_regex() {
    type Edit = fn(&mut infinidysk::config::FeedSource);
    let cases: [(&str, Edit); 6] = [
        ("feeds.poll_interval_minutes", |f| {
            f.poll_interval_minutes = 4;
        }),
        ("feeds.poll_interval_minutes", |f| {
            f.poll_interval_minutes = 1441;
        }),
        ("feeds.category", |f| f.category = "nope".into()),
        ("feeds.url", |f| {
            f.url = Secret("ftp://indexer.example/rss".into());
        }),
        ("feeds.include_regex", |f| f.include_regex = "(".into()),
        ("feeds.exclude_regex", |f| f.exclude_regex = "[".into()),
    ];
    for (path, edit) in cases {
        let error = with_feed(edit).validate().expect_err(path);
        assert!(
            matches!(&error, Error::Invalid { path: p, .. } if *p == path),
            "{path}: {error:?}"
        );
        let message = error.to_string();
        assert!(
            !message.contains("apikey"),
            "the URL stays out of {message}"
        );
    }
    let mut many = Settings {
        feeds: (0..=infinidysk::config::MAX_FEEDS)
            .map(|i| infinidysk::config::FeedSource {
                category: "tv".into(),
                url: Secret(format!("https://indexer.example/{i}")),
                ..infinidysk::config::FeedSource::default()
            })
            .collect(),
        ..Settings::default()
    };
    assert!(matches!(
        many.validate(),
        Err(Error::Invalid { path: "feeds", .. })
    ));
}

const OTHER: &str = "https://other.example.invalid";

fn bucket_on() -> Par2Bucket {
    Par2Bucket {
        enabled: true,
        endpoint: "https://s3.example.invalid".into(),
        bucket: "repairs".into(),
        access_key_id: Secret("key-id".into()),
        secret_access_key: Secret("key-secret".into()),
        ..Par2Bucket::default()
    }
}

fn bucket_env(key: &str, value: &str) -> (String, String) {
    (format!("INFINIDYSK__PAR2_BUCKET__{key}"), value.to_owned())
}

#[tokio::test]
async fn saved_bucket_keys_never_go_to_another_destination() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;
    let path =
        std::env::temp_dir().join(format!("infinidysk-config-{}.sqlite", uuid::Uuid::now_v7()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let mut store = ConfigStore::load(db.clone(), []).await.unwrap();
    let mut settings = store.settings().clone();
    settings.par2_bucket = bucket_on();
    store.save(settings).await.unwrap();
    let masked = store.settings().masked();
    assert_eq!(masked.par2_bucket.access_key_id.0, MASK);
    assert_eq!(masked.par2_bucket.secret_access_key.0, MASK);
    store.save(masked.clone()).await.unwrap();
    assert_eq!(store.settings().par2_bucket, bucket_on());
    assert!(
        store
            .settings()
            .secrets()
            .contains(&"key-secret".to_owned())
    );

    let mut moved = masked.clone();
    moved.par2_bucket.endpoint = OTHER.into();
    let error = store.save(moved).await.unwrap_err();
    assert_eq!(error.path(), Some("par2_bucket.access_key_id"));
    let mut rotated = masked;
    rotated.par2_bucket.access_key_id = Secret("other-id".into());
    let error = store.save(rotated).await.unwrap_err();
    assert_eq!(error.path(), Some("par2_bucket.secret_access_key"));

    // A variable that points the saved keys elsewhere stops startup.
    for env in [
        vec![bucket_env("ENDPOINT", OTHER)],
        vec![bucket_env("PREFIX", "different/")],
        vec![bucket_env("REGION", "eu-central-1")],
        vec![bucket_env("ACCESS_KEY_ID", "env-id")],
    ] {
        let error = ConfigStore::load(db.clone(), env).await.err().unwrap();
        assert_eq!(error.path(), Some("par2_bucket.endpoint"));
        assert!(!error.to_string().contains("key-secret"));
    }
    ConfigStore::load(
        db.clone(),
        [bucket_env("ENDPOINT", "https://S3.example.invalid/")],
    )
    .await
    .expect("the same endpoint");
    ConfigStore::load(
        db.clone(),
        [
            bucket_env("ENDPOINT", OTHER),
            bucket_env("ACCESS_KEY_ID", "env-id"),
            bucket_env("SECRET_ACCESS_KEY", "env-secret"),
        ],
    )
    .await
    .expect("variables supply the keys for their endpoint");

    // Keys entered under a variable's endpoint are stored with that endpoint.
    db.write_config(&[], &["par2_bucket"]).await.unwrap();
    let mut env_id = ConfigStore::load(db.clone(), [bucket_env("ACCESS_KEY_ID", "env-id")])
        .await
        .unwrap();
    let mut mixed = env_id.settings().masked();
    mixed.par2_bucket.secret_access_key = Secret("entered".into());
    assert_eq!(
        env_id.save(mixed).await.unwrap_err().path(),
        Some("par2_bucket.secret_access_key")
    );
    assert_eq!(
        ConfigStore::load(db.clone(), [])
            .await
            .unwrap()
            .settings()
            .par2_bucket,
        Par2Bucket::default()
    );
    let mut store = ConfigStore::load(db.clone(), [bucket_env("ENDPOINT", OTHER)])
        .await
        .unwrap();
    let mut entered = store.settings().masked();
    entered.par2_bucket = Par2Bucket {
        endpoint: OTHER.into(),
        ..bucket_on()
    };
    store.save(entered).await.unwrap();
    let without_env = ConfigStore::load(db.clone(), []).await.unwrap();
    let saved = &without_env.settings().par2_bucket;
    assert_eq!(
        (saved.endpoint.as_str(), &saved.secret_access_key.0[..]),
        (OTHER, "key-secret")
    );
    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// PAR2 repair used to be an experiment; whoever had it on keeps it, in the health section.
#[tokio::test]
async fn the_par2_experiment_becomes_the_health_setting() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;
    let db = Db::connect("sqlite::memory:").await.expect("db");
    db.write_config(&[("experiments", r#"["weight-large","par2-repair"]"#)], &[])
        .await
        .expect("an earlier version's choice");
    let mut store = ConfigStore::load(db.clone(), []).await.expect("load");
    assert!(store.settings().health.par2_repair);
    assert_eq!(store.settings().experiments, ["weight-large"]);
    let reloaded = ConfigStore::load(db.clone(), []).await.expect("reload");
    assert!(reloaded.settings().health.par2_repair);

    // It can be turned off again, and stays off.
    let mut off = store.settings().masked();
    off.health.par2_repair = false;
    store.save(off).await.expect("save");
    let reloaded = ConfigStore::load(db.clone(), []).await.expect("reload");
    assert!(!reloaded.settings().health.par2_repair);
    db.close().await;
}

/// The process runs the old variable whatever the new one says; the switch must not differ.
#[tokio::test]
async fn the_old_par2_variable_outweighs_the_new_one_while_it_is_set() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let env = [
        ("INFINIDYSK_EXPERIMENTS", "par2-repair"),
        ("INFINIDYSK__HEALTH__PAR2_REPAIR", "false"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()));
    let store = ConfigStore::load(db.clone(), env.clone())
        .await
        .expect("load");
    assert!(store.settings().health.par2_repair);

    // Also with a variable for the whole section, in either order.
    let section = ("INFINIDYSK__HEALTH".to_owned(), "{}".to_owned());
    let [old, leaf] = env;
    for env in [
        [old.clone(), section.clone(), leaf.clone()],
        [old, leaf, section],
    ] {
        let store = ConfigStore::load(db.clone(), env).await.expect("load");
        assert!(store.settings().health.par2_repair);
    }
    db.close().await;
}

#[tokio::test]
async fn a_par2_experiment_variable_keeps_repair_on_and_locks_it() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;
    for (name, value) in [
        ("INFINIDYSK_EXPERIMENTS", "weight-large,par2-repair"),
        ("INFINIDYSK__EXPERIMENTS", r#"["par2-repair"]"#),
    ] {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let env = [
            (name.to_owned(), value.to_owned()),
            (
                "INFINIDYSK__HEALTH".to_owned(),
                r#"{"enabled":false}"#.to_owned(),
            ),
        ];
        let mut store = ConfigStore::load(db.clone(), env).await.expect("load");
        assert!(store.settings().health.par2_repair, "{name}");
        assert!(store.locked().any(|path| path == "health"));

        let mut next = store.settings().masked();
        next.health.par2_repair = false;
        let error = store.save(next).await.expect_err("locked");
        assert!(matches!(error, Error::Locked(_)), "{error}");
        store
            .save(store.settings().masked())
            .await
            .expect("another save works");
        let without = ConfigStore::load(db.clone(), []).await.expect("reload");
        assert!(
            !without.settings().health.par2_repair,
            "the variable's choice is not stored"
        );
        db.close().await;
    }
}

/// The former `client-delete` experiment becomes `webdav.client_delete`, and an explicit
/// refusal in the environment always wins, because deletes are permanent.
#[tokio::test]
async fn a_client_delete_opt_in_moves_to_the_webdav_setting() {
    let _proxy_publish = PROXY_PUBLISH_LOCK.lock().await;
    // The warning about the old variable is formatted, as in the server.
    let _log =
        tracing::subscriber::set_default(tracing_subscriber::fmt().with_test_writer().finish());
    for name in ["client-delete", "par2-repair"] {
        assert!(infinidysk::config::promoted_experiment(name), "{name}");
    }
    assert!(!infinidysk::config::promoted_experiment("weight-large"));
    let vars = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<Vec<_>>()
    };

    // Saved in Settings.
    let db = Db::connect("sqlite::memory:").await.expect("db");
    db.write_config(
        &[("experiments", r#"["client-delete","weight-large"]"#)],
        &[],
    )
    .await
    .expect("saved opt-in");
    let store = ConfigStore::load(db.clone(), []).await.expect("load");
    assert!(store.settings().webdav.client_delete);
    assert_eq!(store.settings().experiments, ["weight-large"]);
    let reloaded = ConfigStore::load(db.clone(), []).await.expect("reload");
    assert!(reloaded.settings().webdav.client_delete);
    db.close().await;

    // A list the environment replaces was not in effect, so it must not start allowing deletes.
    let db = Db::connect("sqlite::memory:").await.expect("db");
    db.write_config(&[("experiments", r#"["client-delete"]"#)], &[])
        .await
        .expect("saved opt-in");
    let env = vars(&[("INFINIDYSK__EXPERIMENTS", "[]")]);
    let store = ConfigStore::load(db.clone(), env).await.expect("load");
    assert!(!store.settings().webdav.client_delete);
    db.close().await;

    // Set in the environment: on and locked.
    for (name, value) in [
        ("INFINIDYSK_EXPERIMENTS", "weight-large,client-delete"),
        ("INFINIDYSK__EXPERIMENTS", r#"["client-delete"]"#),
    ] {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let env = vars(&[(name, value)]);
        let mut store = ConfigStore::load(db.clone(), env).await.expect("load");
        assert!(store.settings().webdav.client_delete, "{name}");
        assert!(store.locked().any(|path| path == "webdav.client_delete"));
        let mut next = store.settings().masked();
        next.webdav.client_delete = false;
        let error = store.save(next).await.expect_err("locked");
        assert!(matches!(error, Error::Locked(_)), "{error}");
        db.close().await;
    }

    // A variable for the whole section takes the old opt-in unless it names the switch.
    for (section, on) in [
        (r#"{"user":"dav"}"#, true),
        (r#"{"client_delete":false}"#, false),
    ] {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let env = vars(&[
            ("INFINIDYSK_EXPERIMENTS", "client-delete"),
            ("INFINIDYSK__WEBDAV", section),
        ]);
        let store = ConfigStore::load(db.clone(), env).await.expect("load");
        assert_eq!(store.settings().webdav.client_delete, on, "{section}");
        db.close().await;
    }

    // The older PAR2 experiment's variable is warned about and honoured the same way.
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let env = vars(&[("INFINIDYSK_EXPERIMENTS", "par2-repair")]);
    let store = ConfigStore::load(db.clone(), env).await.expect("load");
    assert!(store.settings().health.par2_repair);
    assert!(!store.settings().webdav.client_delete);
    db.close().await;

    // A change that does not fit the switch is refused, not guessed.
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let store = ConfigStore::load(db.clone(), []).await.expect("load");
    let changes = serde_json::json!({ "webdav": { "client_delete": "yes" } });
    let error = store
        .merged(changes.as_object().expect("object"))
        .expect_err("not a switch");
    assert!(
        error.to_string().contains("not a settings change"),
        "{error}"
    );
    db.close().await;

    // An explicit refusal wins over the old opt-in.
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let env = vars(&[
        ("INFINIDYSK_EXPERIMENTS", "client-delete"),
        ("INFINIDYSK__WEBDAV__CLIENT_DELETE", "false"),
    ]);
    let store = ConfigStore::load(db.clone(), env).await.expect("load");
    assert!(!store.settings().webdav.client_delete);
    db.close().await;
}

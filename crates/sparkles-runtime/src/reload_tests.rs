use super::*;
use crate::models::Role;
use std::{fs, time::Duration};

#[cfg(all(feature = "auth", feature = "backup"))]
#[tokio::test]
async fn backup_or_replication_failure_keeps_the_serving_auth_policy() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let auth = root.path().join("auth.toml");
    let backup = root.path().join("backup.toml");
    let replication = root.path().join("replication.toml");
    fs::write(&auth, "version = 1\nrealm = 'before'").unwrap();
    fs::write(&backup, "version = 1").unwrap();
    let mut st = AppState::new(&data, Default::default(), Duration::from_secs(1)).unwrap();
    st.auth = crate::auth::load(Some(&auth), &data, "127.0.0.1", false).unwrap();
    st.backup = Some(Arc::new(
        crate::backup::BackupState::new(&data, Some(backup.clone()), 1).unwrap(),
    ));
    let st = Arc::new(st);
    let mut src = Sources::default();
    src.replication.config_file = Some(replication.clone());
    let src = Arc::new(src);
    fs::write(&auth, "version = 1\nrealm = 'after'").unwrap();
    let policy = || st.auth.as_ref().unwrap().policy();
    for contents in [None, Some("[[replicas]]")] {
        if let Some(text) = contents {
            fs::write(&replication, text).unwrap();
        }
        assert!(src.clone().reload(st.clone()).await.is_err());
        assert_eq!(policy().realm, "before");
    }
    fs::write(&replication, "").unwrap();
    fs::write(&backup, "version = 2").unwrap();
    assert!(src.clone().reload(st.clone()).await.is_err());
    assert_eq!(policy().realm, "before");
    fs::write(&backup, "version = 1").unwrap();
    assert_eq!(src.reload(st.clone()).await.unwrap(), 1);
    assert_eq!(policy().realm, "after");
}

/// Each reload records the policies it publishes, so one that disables a policy is
/// seen although the next one enables it before the scheduler steps (spec C21).
#[cfg(feature = "backup")]
#[tokio::test]
async fn each_reload_records_the_enabled_backup_policies() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let path = root.path().join("etc/backup.toml");
    fs::create_dir(path.parent().unwrap()).unwrap();
    let write = |enabled: bool| {
        let repo = root.path().join("repo");
        let text = format!(
            "version = 1\n[repositories.local]\ntype = \"fs\"\npath = {repo:?}\n\
                 [policies.c]\nrepository = \"local\"\nschedule = \"0 * * * *\"\nenabled = {enabled}\n"
        );
        fs::write(&path, text).unwrap();
    };
    write(true);
    let mut st = AppState::new(&data, Default::default(), Duration::from_secs(1)).unwrap();
    st.backup = Some(Arc::new(
        crate::backup::BackupState::new(&data, Some(path.clone()), 1).unwrap(),
    ));
    let st = Arc::new(st);
    let src = Arc::new(Sources::default());
    let mut tracked = Vec::new();
    for enabled in [true, false, true] {
        write(enabled);
        src.clone().reload(st.clone()).await.unwrap();
        let policies = &st.backup.as_ref().unwrap().policies;
        let inner = policies.test_inner().lock();
        tracked.push(inner.state.policies["c"].enabled.is_some());
    }
    assert_eq!(tracked, [true, false, true]);
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn auth_errors_report_a_redacted_location_and_count_the_failure() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("auth.toml");
    fs::write(&path, "version = 1\nrealm = 'before'").unwrap();
    let mut st = AppState::new(root.path(), Default::default(), Duration::from_secs(1)).unwrap();
    st.auth = crate::auth::load(Some(&path), root.path(), "127.0.0.1", false).unwrap();
    let st = Arc::new(st);
    let auth = st.auth.as_ref().unwrap();
    fs::write(&path, "version = 1\nrealm = 'never-log-this").unwrap();
    let err = Arc::new(Sources::default())
        .reload(st.clone())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("TOML at byte"), "{err}");
    assert!(!err.contains("never-log-this"));
    assert_eq!(
        auth.metrics.reloads[1].load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(auth.policy().realm, "before");
}

#[tokio::test]
async fn durable_transition_failure_rolls_back_roles_and_rejects_the_generation() {
    use crate::state::DbType;
    use sparkles::replication::Role;
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    #[allow(unused_mut)]
    let mut st = AppState::new(&data, Default::default(), Duration::from_secs(1)).unwrap();
    #[cfg(feature = "auth")]
    {
        let path = root.path().join("auth.toml");
        fs::write(&path, "version = 1\nrealm = 'before'").unwrap();
        st.auth = crate::auth::load(Some(&path), &data, "127.0.0.1", false).unwrap();
        fs::write(&path, "version = 1\nrealm = 'after'").unwrap();
    }
    let st = Arc::new(st);
    let first = st.create("first", DbType::Persistent).unwrap();
    let bad = st.create("bad", DbType::Persistent).unwrap();
    let path = bad.store.root().unwrap().join("replication.json");
    if path.exists() {
        fs::remove_file(&path).unwrap();
    }
    fs::create_dir(&path).unwrap();
    let mut src = Sources::default();
    src.replication.replica_of = Some("http://127.0.0.1:9".into());
    src.replication.replicate = vec!["first".into(), "bad".into()];
    let err = Arc::new(src)
        .reload(st.clone())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("role persistence failed"), "{err}");
    for (name, ds) in [("first", first), ("bad", bad)] {
        assert_eq!(ds.store.role(), Role::Primary);
        assert!(!st.replication.is_startup_fenced(name));
        assert!(st.replication.follower(name).is_none());
    }
    assert!(st.replication.config.load().replicas.is_empty());
    assert_eq!(st.generation.load().number, 0);
    #[cfg(feature = "auth")]
    assert_eq!(st.auth.as_ref().unwrap().policy().realm, "before");
}

/// The roles converted before the refusal are restored, and the poisoned store, which
/// refused before writing, keeps its files as they were.
#[tokio::test]
async fn a_rejected_reload_does_not_write_to_an_already_poisoned_store() {
    use crate::state::DbType;
    use sparkles::commit::CommitKind;
    use sparkles::replication::Role;
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let st = AppState::new(&data, Default::default(), Duration::from_secs(1)).unwrap();
    let st = Arc::new(st);
    let first = st.create("first", DbType::Persistent).unwrap();
    let bad = st.create("bad", DbType::Persistent).unwrap();

    // a load commits alone, so an unwind before it finishes poisons the writer
    bad.store.set_failpoint(
        "commit-published",
        Some(Arc::new(|_| panic!("injected unwind"))),
    );
    let iri = |s: &str| oxrdf::NamedNode::new(s).unwrap();
    let quad = oxrdf::Quad::new(
        iri("urn:s"),
        iri("urn:p"),
        iri("urn:o"),
        oxrdf::GraphName::DefaultGraph,
    );
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut txn = bad
            .store
            .try_write_with(CommitKind::Load, Default::default())
            .unwrap();
        let ids = txn.encode_quad(&quad, &mut Default::default()).unwrap();
        txn.insert(ids).unwrap();
        txn.commit()
    }));
    assert!(unwound.is_err());
    bad.store.set_failpoint("commit-published", None);
    assert!(matches!(
        bad.store.set_role(Role::Demoted),
        Err(sparkles::Error::Poisoned)
    ));

    let path = bad.store.root().unwrap().join("replication.json");
    if path.exists() {
        fs::remove_file(&path).unwrap();
    }
    let mut src = Sources::default();
    src.replication.replica_of = Some("http://127.0.0.1:9".into());
    src.replication.replicate = vec!["first".into(), "bad".into()];
    let err = Arc::new(src)
        .reload(st.clone())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("role persistence failed"), "{err}");
    assert!(!path.exists(), "the rollback wrote to the poisoned store");
    for (name, ds) in [("first", first), ("bad", bad)] {
        assert_eq!(ds.store.role(), Role::Primary);
        assert!(!st.replication.is_startup_fenced(name));
        assert!(st.replication.follower(name).is_none());
    }
    assert!(st.replication.config.load().replicas.is_empty());
}

#[tokio::test]
async fn opening_replica_target_defers_reload_until_durable_conversion() {
    use crate::{config_watch, replication::follower, state::DbType};
    let root = tempfile::tempdir().unwrap();
    let wait = Duration::from_secs(3);
    {
        let st = AppState::new(root.path(), Default::default(), wait).unwrap();
        st.create("demo", DbType::Persistent).unwrap();
    }
    let (st, pending) = AppState::deferred(root.path(), Default::default(), wait, None).unwrap();
    assert_eq!(pending, ["demo"]);
    let st = Arc::new(st);
    let mut src = Sources::default();
    src.replication.replica_of = Some("http://127.0.0.1:9".into());
    src.replication.replicate = vec!["demo".into()];
    let src = Arc::new(src);
    let result = src.clone().reload(st.clone()).await;
    assert!(!config_watch::handled(&result));
    assert!(result.unwrap_err().to_string().contains("still opening"));
    assert_eq!(st.generation.load().number, 0);
    assert!(st.replication.config.load().replicas.is_empty());
    assert!(st.replication.follower("demo").is_none());

    st.catalog.open_registered("demo").unwrap();
    let ds = st.get("demo").unwrap();
    // An earlier follower may already have exited on seeing this primary.
    let spec = ReplicationConfig::from_cli(&src.replication)
        .unwrap()
        .replicas
        .remove(0);
    let old = follower::spawn_or_replace(st.clone(), "demo".into(), spec);
    tokio::time::timeout(wait, async {
        while !old.task_handle.lock().as_ref().unwrap().is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(src.reload(st.clone()).await.unwrap(), 1);
    assert!(ds.store.role().is_replica());
    assert!(ds.store.replication_file().role().unwrap().is_replica());
    let live = st.replication.follower("demo").unwrap();
    assert!(!Arc::ptr_eq(&old, &live));
    assert!(!live.task_handle.lock().as_ref().unwrap().is_finished());
    st.stop_tasks();
}

#[tokio::test]
async fn matching_follower_exiting_after_liveness_check_is_replaced_on_conversion() {
    use crate::{
        replication::{FollowerState, follower},
        state::DbType,
    };
    let root = tempfile::tempdir().unwrap();
    let wait = Duration::from_secs(3);
    let st = Arc::new(AppState::new(root.path(), Default::default(), wait).unwrap());
    let ds = st.create("demo", DbType::Persistent).unwrap();
    let mut src = Sources::default();
    src.replication.replica_of = Some("http://127.0.0.1:9".into());
    src.replication.replicate = vec!["demo".into()];
    let spec = ReplicationConfig::from_cli(&src.replication)
        .unwrap()
        .replicas
        .remove(0);
    let old = follower::spawn_or_replace_with_state(
        st.clone(),
        "demo".into(),
        spec,
        FollowerState::Paused,
        true,
        None,
    );

    // Keep the matching task alive through reconciliation's liveness
    // check, then let it observe Primary before the durable role write.
    let checked = Arc::new(tokio::sync::Notify::new());
    let signal = checked.clone();
    let (resume, release) = std::sync::mpsc::channel();
    let release = parking_lot::Mutex::new(release);
    *old.blocking_hook.lock() = Some(Arc::new(move |phase| {
        if phase == "before-role-conversion" {
            signal.notify_one();
            release.lock().recv_timeout(wait * 3).unwrap();
        }
    }));
    let reload = tokio::spawn(Arc::new(src).reload(st.clone()));
    tokio::time::timeout(wait, checked.notified())
        .await
        .unwrap();
    assert!(!old.task_handle.lock().as_ref().unwrap().is_finished());
    *old.paused.lock() = false;
    old.wake.notify_one();
    tokio::time::timeout(wait, async {
        while !old.task_handle.lock().as_ref().unwrap().is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(ds.store.role(), sparkles::replication::Role::Primary);
    resume.send(()).unwrap();
    assert_eq!(reload.await.unwrap().unwrap(), 1);
    assert!(ds.store.role().is_replica());
    let live = st.replication.follower("demo").unwrap();
    assert!(!Arc::ptr_eq(&old, &live));
    assert!(!live.task_handle.lock().as_ref().unwrap().is_finished());
    st.stop_tasks();
}

#[tokio::test]
async fn changing_upstream_preserves_pause_and_divergence() {
    use crate::replication::{FollowerState, follower};
    let root = tempfile::tempdir().unwrap();
    let st =
        Arc::new(AppState::new(root.path(), Default::default(), Duration::from_secs(1)).unwrap());
    let mut src = Sources::default();
    src.replication.replica_of = Some("http://127.0.0.1:9".into());
    src.replication.replicate = vec!["demo".into()];
    let cfg = ReplicationConfig::from_cli(&src.replication).unwrap();
    let old = follower::spawn_or_replace_with_state(
        st.clone(),
        "demo".into(),
        cfg.replicas[0].clone(),
        FollowerState::Diverged("diverged".into()),
        true,
        None,
    );
    src.replication.replica_of = Some("http://127.0.0.1:8".into());
    assert_eq!(Arc::new(src).reload(st.clone()).await.unwrap(), 1);
    let new = st.replication.follower("demo").unwrap();
    assert!(*old.stopped.lock());
    assert!(*new.paused.lock());
    assert_eq!(new.diverged_reason().as_deref(), Some("diverged"));
    assert_eq!(new.spec.read().primary, "http://127.0.0.1:8");
    st.stop_tasks();
}

#[tokio::test]
async fn request_keeps_models_declarations_and_catalog_across_reload() {
    use crate::config::{Candidate, Inline};
    use serde_json::json;
    fn policy(name: &str) -> Inline {
        let stamp = json!({"by":"admin","at":"2025-01-01T00:00:00Z"});
        let catalog = json!({"format":1,"resources":[{"id":name,"kind":"source","title":name,"created":stamp,"modified":stamp}]});
        Inline {
            settings: Some(json!({"datasets":{(name):{}}})),
            models: Some(json!({
                "providers":{"p":{"kind":"openai","endpoint":"http://127.0.0.1:9/v1"}},
                "roles":{"draft":[{"provider":"p","model":name}]}
            })),
            sources: Some(resources::Resources::configured(catalog).unwrap()),
            ..Default::default()
        }
    }
    fn overrides(dir: &std::path::Path, name: &str) {
        fs::write(
            dir.join("models.json"),
            json!({"providers":{"p":{"allowedModels":[name]}}}).to_string(),
        )
        .unwrap();
        fs::write(
            dir.join("connections.json"),
            json!({"connections":{"db":{"kind":"sqlite","path":format!("/{name}.db")}}})
                .to_string(),
        )
        .unwrap();
    }
    let root = tempfile::tempdir().unwrap();
    overrides(root.path(), "before");
    let mut st = AppState::new(root.path(), Default::default(), Duration::from_secs(1)).unwrap();
    st.rate_limit = Some(Arc::new(
        ratelimit::RateLimiter::new(&Default::default()).unwrap(),
    ));
    settings::server::start_with(&mut st, None, &Default::default(), &policy("before")).unwrap();
    let st = Arc::new(st);
    let sources = Arc::new(Sources {
        root: Some(Arc::new(|| {
            Ok(Candidate {
                inline: policy("after"),
                pending_restart_fields: vec!["server.port".into()],
                ..Default::default()
            })
        })),
        ..Default::default()
    });
    let check = |name: &str| {
        let models = settings::server::resolved_kind(&st, &settings::MODELS);
        assert_eq!(
            models.effective["providers"]["p"]["allowedModels"],
            json!([name])
        );
        let connections = settings::server::resolved_kind(&st, &settings::CONNECTIONS);
        assert_eq!(
            connections.effective["connections"]["db"]["path"],
            format!("/{name}.db")
        );
        assert_eq!(st.models().unwrap().pairs(Role::Draft)[0].model, name);
        assert_eq!(st.settings.status_json(&st)["declared"], json!([name]));
        assert_eq!(st.resources.read().unwrap().resources[0].id, name);
        assert_eq!(
            st.resources.read_for_export().unwrap().resources[0].id,
            name
        );
    };
    // Keep the first request suspended while the publisher commits and
    // a second request observes the new generation.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let reader = REQUEST.scope(snapshot(&st), async {
        check("before");
        rx.await.unwrap();
        check("before");
        let worker = st.clone();
        assert!(
            crate::http::blocking(move || {
                let models = settings::server::resolved_kind(&worker, &settings::MODELS);
                assert_eq!(models.effective["roles"]["draft"][0]["model"], "before");
                assert_eq!(
                    models.runtime["providers"]["p"]["allowedModels"],
                    json!(["before"])
                );
                assert_eq!(
                    worker.models().unwrap().pairs(Role::Draft)[0].model,
                    "before"
                );
                assert_eq!(
                    worker.settings.status_json(&worker)["declared"],
                    json!(["before"])
                );
                assert_eq!(worker.resources.read().unwrap().resources[0].id, "before");
                Ok(())
            })
            .await
            .is_ok()
        );
        let writer = st.clone();
        assert!(
            crate::http::errors::blocking_live(move || {
                assert_eq!(
                    writer.settings.status_json(&writer)["declared"],
                    json!(["after"])
                );
                Ok(())
            })
            .await
            .is_ok()
        );
        assert_eq!(
            st.settings.status_json(&st)["pendingRestartFields"],
            json!([])
        );
    });
    let publisher = async {
        overrides(root.path(), "after");
        assert_eq!(sources.reload(st.clone()).await.unwrap(), 1);
        REQUEST
            .scope(snapshot(&st), async {
                check("after");
                assert_eq!(
                    st.settings.status_json(&st)["pendingRestartFields"],
                    json!(["server.port"])
                );
            })
            .await;
        tx.send(()).unwrap();
    };
    tokio::join!(biased; reader, publisher);
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn request_pins_peers_and_reload_checks_the_candidate_public_url() {
    use crate::config::{Candidate, Documents, Inline, instances::Instances};
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("web.json");
    let auth = root.path().join("auth.toml");
    let set_host = |host: &str| {
        fs::write(
            &auth,
            format!("version = 1\n[server]\npublic_url = 'https://{host}'"),
        )
        .unwrap()
    };
    set_host("east.test");
    fs::write(&file, r#"{"version":1,"instances":{"qa":{"kind":"remote","environment":"staging","url":"https://qa.test:8443"}},"web":{"name":"east","environment":"prod","publish":["qa"]}}"#).unwrap();
    let peers = Instances::resolve(&Documents::read(&[file]).unwrap(), false)
        .unwrap()
        .published;
    let mut st = AppState::new(root.path(), Default::default(), Duration::from_secs(1)).unwrap();
    st.auth = crate::auth::load(Some(&auth), root.path(), "127.0.0.1", false).unwrap();
    let st = Arc::new(st);
    let sources = Arc::new(Sources {
        root: Some(Arc::new(move || {
            Ok(Candidate {
                inline: Inline {
                    published: peers.clone(),
                    ..Default::default()
                },
                ..Default::default()
            })
        })),
        ..Default::default()
    });
    let list = || st.server_instances(None)["peers"].clone();
    let request = snapshot(&st);
    set_host("QA.test");
    assert!(sources.clone().reload(st.clone()).await.is_err());
    assert_eq!(list(), serde_json::json!([]));
    assert_eq!(
        crate::auth::public_url(&st).as_deref(),
        Some("https://east.test")
    );
    set_host("east.test");
    assert_eq!(sources.reload(st.clone()).await.unwrap(), 1);
    assert_eq!(list()[0]["id"], "qa");
    REQUEST.sync_scope(request, || assert_eq!(list(), serde_json::json!([])));
}

#[tokio::test]
async fn invalid_generation_retains_rate_models_and_settings() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("providers.json");
    let rate = root.path().join("rate.json");
    let settings_file = root.path().join("settings.json");
    let write = |model: &str| {
        fs::write(
            &path,
            serde_json::json!({
                "providers":{"p":{"kind":"openai","endpoint":"http://127.0.0.1:9/v1"}},
                "roles":{"draft":[{"provider":"p","model":model}]}
            })
            .to_string(),
        )
        .unwrap()
    };
    write("before");
    fs::write(&rate, "{}").unwrap();
    fs::write(&settings_file, "{}").unwrap();
    let mut st = AppState::new(
        &root.path().join("data"),
        Default::default(),
        Duration::from_secs(1),
    )
    .unwrap();
    let mut src = Sources::default();
    src.models.model_config = Some(path.clone());
    src.limits.file = Some(rate.clone());
    let config = src.limits.load().unwrap().unwrap();
    st.rate_limit = Some(Arc::new(ratelimit::RateLimiter::new(&config).unwrap()));
    settings::server::start(&mut st, Some(&settings_file), &src.models).unwrap();
    let st = Arc::new(st);
    let sources = Arc::new(src);
    let old = st.models().unwrap();
    write("after");
    fs::remove_file(&rate).unwrap();
    assert!(sources.clone().reload(st.clone()).await.is_err());
    fs::write(&rate, "{}").unwrap();
    // A model-only failure must not be attributed to the settings file.
    let initial = st.settings.status_json(&st);
    fs::remove_file(&path).unwrap();
    assert!(sources.clone().reload(st.clone()).await.is_err());
    let status = st.settings.status_json(&st);
    assert!(status["models"]["error"].is_string(), "{status}");
    assert!(
        status["error"].is_null() && status["errorAt"].is_null(),
        "{status}"
    );
    write("after");
    // This file parses, but validation against the staged providers fails.
    fs::write(
        &settings_file,
        serde_json::json!({"defaults": {"assistant": {"roles": {
            "draft": [{"provider": "never-log-this", "model": "m"}]
        }}}})
        .to_string(),
    )
    .unwrap();
    assert!(sources.clone().reload(st.clone()).await.is_err());
    let status = st.settings.status_json(&st);
    assert_eq!(status["error"], "settings provider validation failed");
    assert!(status["errorAt"].is_string(), "{status}");
    assert_eq!(status["readAt"], initial["readAt"]);
    assert!(!status.to_string().contains("never-log-this"));
    fs::write(&settings_file, "{\"bogus\":\"never-log-this\"}").unwrap();
    let err = sources
        .clone()
        .reload(st.clone())
        .await
        .unwrap_err()
        .to_string();
    assert!(!err.contains("never-log-this"));
    assert_eq!(st.generation.load().number, 0);
    assert!(Arc::ptr_eq(&old, &st.models().unwrap()));
    fs::write(&settings_file, "{}").unwrap();
    assert_eq!(sources.reload(st.clone()).await.unwrap(), 1);
    assert_eq!(st.models().unwrap().pairs(Role::Draft)[0].model, "after");
    assert_eq!(old.pairs(Role::Draft)[0].model, "before");
}

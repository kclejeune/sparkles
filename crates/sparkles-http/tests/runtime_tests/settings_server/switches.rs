//! The kill switches `outbound.disabled` and `models.enabled`: their positions, their locks
//! and what they refuse.

use super::*;
use sparkles_runtime::config::Inline;

const OUTBOUND_URI: &str = "/api/v1/server/settings/outbound";
const TEST_URI: &str = "/api/v1/server/models/local/test";

/// A state over `dir/data` with the flags `--offline` and `--disable-ai`, a settings file
/// and the root configuration.
fn start(
    dir: &Path,
    (offline, disable_ai): (bool, bool),
    settings: Value,
    models: &Value,
    inline: &Inline,
) -> (Arc<AppState>, axum::Router) {
    let mut st = AppState::new(
        &dir.join("data"),
        sparkles::store::StoreOptions::default(),
        std::time::Duration::from_secs(30),
    )
    .unwrap();
    st.outbound.allow_private = true;
    st.outbound.switches.set_offline(offline);
    std::fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
    std::fs::write(dir.join("models.json"), models.to_string()).unwrap();
    let args = sparkles_runtime::models::ModelArgs {
        model_config: Some(dir.join("models.json")),
        disable_ai,
        ..Default::default()
    };
    server::start_with(&mut st, Some(&dir.join("settings.json")), &args, inline).unwrap();
    let st = Arc::new(st);
    let app = crate::router(st.clone());
    (st, app)
}

fn models_at(m: &MockModel) -> Value {
    json!({"models": {
        "providers": {"local": {"kind": "openai", "endpoint": format!("{}/v1", m.url())}},
        "roles": {"draft": [{"provider": "local", "model": "m"}]}
    }})
}

async fn status_of(app: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let (s, v, _) = send(app, "PATCH", uri, Some(body)).await;
    (s, v)
}

async fn ask(app: &axum::Router) -> (StatusCode, Value) {
    let (s, v, _) = send(app, "POST", TEST_URI, Some(json!({"model": "m"}))).await;
    (s, v)
}

#[tokio::test(flavor = "multi_thread")]
async fn runtime_switches_apply_at_once_and_survive_a_restart() {
    let m = key_mock();
    let dir = tempfile::tempdir().unwrap();
    let models = models_at(&m);
    let open = || {
        let none = Inline::default();
        start(dir.path(), (false, false), json!({}), &models, &none)
    };
    let (st, app) = open();
    assert_eq!(ask(&app).await.1["ok"], true);
    let asked = m.requests().len();

    let (s, v) = status_of(&app, MODELS_URI, json!({"enabled": false})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = ask(&app).await;
    assert_eq!(
        (s, &v["code"]),
        (StatusCode::CONFLICT, &json!("ai-disabled")),
        "{v}"
    );
    assert!(st.models().is_none() && st.configured_models().is_some());
    // the configuration stays visible, so that an administrator can turn it on again
    let (_, v, _) = send(&app, "GET", "/api/v1/server/models", None).await;
    assert_eq!(
        (&v["enabled"], &v["providers"][0]["name"]),
        (&json!(false), &json!("local"))
    );
    // only AI providers are refused
    assert!(st.outbound.check_url("http://127.0.0.1:1/").is_ok());
    assert!(
        st.outbound
            .for_ai()
            .check_url("http://127.0.0.1:1/")
            .is_err()
    );

    drop((st, app));
    let (st, app) = open();
    assert!(st.models().is_none() && st.outbound.switches.ai_disabled());
    let uri = format!("{MODELS_URI}?field=enabled");
    let (s, v, _) = send(&app, "DELETE", &uri, None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(ask(&app).await.1["ok"], true);

    let (s, v) = status_of(&app, OUTBOUND_URI, json!({"disabled": true})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["sources"]["disabled"], "runtime");
    let (_, v) = ask(&app).await;
    assert_eq!(v["error"]["code"], "outbound-refused", "{v}");
    assert_eq!(m.requests().len(), asked + 1);
    drop((st, app));
    let (st, app) = open();
    assert!(st.outbound.switches.offline());
    let (s, v) = status_of(&app, OUTBOUND_URI, json!({"disabled": null})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(ask(&app).await.1["ok"], true);
}

/// Flags, the settings file and the root configuration each turn a switch on for good, also
/// over a runtime layer that says otherwise and after a reload.
#[tokio::test(flavor = "multi_thread")]
async fn a_declared_switch_cannot_be_turned_back_at_runtime() {
    let m = key_mock();
    let models = models_at(&m);
    let mut off = models.clone();
    off["models"]["enabled"] = false.into();
    let root = Inline {
        outbound: Some(sparkles_runtime::settings::switches::OutboundSettings { disabled: true }),
        ..Default::default()
    };
    let none = Inline::default();
    let file = json!({"server": {"outbound": {"disabled": true}}});
    let cases = [
        ((true, false), json!({}), &models, &none, true),
        ((false, false), file, &models, &none, true),
        ((false, false), json!({}), &models, &root, true),
        ((false, true), json!({}), &models, &none, false),
        ((false, false), json!({}), &off, &none, false),
    ];
    let stored = |on: bool| {
        cases
            .iter()
            .enumerate()
            .map(move |(i, c)| (i, c.clone(), on))
    };
    for (i, (flags, settings, models, inline, offline), stored) in stored(true).chain(stored(false))
    {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (uri, field, on, file, layer) = if offline {
            let layer = json!({"format": 1, "disabled": false});
            (OUTBOUND_URI, "disabled", false, "outbound.json", layer)
        } else {
            let layer = json!({"format": 2, "enabled": true});
            (MODELS_URI, "enabled", true, "models.json", layer)
        };
        if stored {
            std::fs::write(data.join(file), layer.to_string()).unwrap();
        }
        let (st, app) = start(dir.path(), flags, settings, models, inline);
        let args = sparkles_runtime::models::ModelArgs {
            model_config: Some(dir.path().join("models.json")),
            disable_ai: flags.1,
            ..Default::default()
        };
        for reloaded in [false, true] {
            let sw = &st.outbound.switches;
            let positions = (sw.offline(), sw.ai_disabled());
            assert_eq!(positions, (offline, !offline), "case {i}, {reloaded}");
            let (_, v, _) = send(&app, "GET", uri, None).await;
            assert_eq!(v["effective"][field], !on, "case {i}: {v}");
            assert_eq!(v["sources"][field], "locked", "case {i}: {v}");
            let (s, v) = status_of(&app, uri, json!({field: on})).await;
            if stored {
                // what the layer holds already changes nothing
                assert_eq!(v["effective"][field], !on, "case {i}: {v}");
            } else {
                let refused = (StatusCode::CONFLICT, &json!("locked-by-config"));
                assert_eq!((s, &v["code"]), refused, "case {i}: {v}");
            }
            if inline.outbound.is_none() {
                reload(&st, &args);
            }
        }
        ask(&app).await;
        assert!(m.requests().is_empty(), "case {i}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_switch_keeps_the_server_offline() {
    let m = key_mock();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    let file = dir.path().join("data/outbound.json");
    std::fs::write(&file, r#"{"format": 1, "disabled": "no"}"#).unwrap();
    let none = Inline::default();
    let (st, _app) = start(dir.path(), (false, false), json!({}), &models_at(&m), &none);
    assert!(st.outbound.switches.offline());
}

/// A local model with every external host refused: `--outbound-allow 127.0.0.0/8`.
#[tokio::test(flavor = "multi_thread")]
async fn a_loopback_allowlist_keeps_the_local_model() {
    let m = key_mock();
    let dir = tempfile::tempdir().unwrap();
    let mut models = models_at(&m);
    models["models"]["providers"]["far"] =
        json!({"kind": "openai", "endpoint": "https://93.184.216.34/v1"});
    std::fs::write(dir.path().join("models.json"), models.to_string()).unwrap();
    let mut st = AppState::new(
        &dir.path().join("data"),
        sparkles::store::StoreOptions::default(),
        std::time::Duration::from_secs(30),
    )
    .unwrap();
    st.outbound.allow = vec!["127.0.0.0/8".parse().unwrap()];
    let args = sparkles_runtime::models::ModelArgs {
        model_config: Some(dir.path().join("models.json")),
        ..Default::default()
    };
    server::start(&mut st, None, &args).unwrap();
    let app = crate::router(Arc::new(st));
    assert_eq!(ask(&app).await.1["ok"], true);
    let uri = "/api/v1/server/models/far/test";
    let (_, v, _) = send(&app, "POST", uri, Some(json!({"model": "m"}))).await;
    assert_eq!(v["error"]["code"], "outbound-refused", "{v}");
}

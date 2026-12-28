//! The startup states through the auth layer: a caller learns that a dataset is opening
//! or failed only when it may read the dataset, and only a server administrator reads
//! the reason of a failure, which names paths.

use super::*;
use sparkles_runtime::startup::{self, gate::Gate};

const READER_A: char = 'D';
const READER_B: char = 'E';

/// A server whose persistent dataset `bad` does not open and whose `slow` is still
/// opening, with readers of `wiki` (A) and of `bad` and `slow` (B).
fn starting_server(gate: &Arc<Gate>) -> (AuthServer, Arc<AppState>, Router, startup::Startup) {
    let tokens = format!(
        r#"
[[tokens]]
name = "reader-a"
hash = "{}"
datasets = {{ wiki = "read" }}

[[tokens]]
name = "reader-b"
hash = "{}"
datasets = {{ bad = "read", slow = "read" }}

[[users]]
name = "limited"
password = "{}"
[[users.grants]]
dataset = "slow"
level = "read"
graphs = ["http://ex/open"]
"#,
        token_hash(&tok(READER_A)),
        token_hash(&tok(READER_B)),
        user_pw("limited")
    );
    let s = build(Fixture {
        extra: tokens,
        ..Default::default()
    });
    for n in ["bad", "slow"] {
        drop(s.state.create(n, DbType::Persistent).unwrap());
    }
    sparkles_runtime::auth::flush(&s.state);
    let AuthServer {
        dir,
        config,
        state,
        app,
        fixture,
        ..
    } = s;
    drop(app);
    drop(state);
    std::fs::write(dir.path().join("databases/bad/dataset.json"), b"not json").unwrap();
    let (mut st, pending) = AppState::deferred(
        dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
        None,
    )
    .unwrap();
    st.auth = Some(Arc::new(Auth::open(&config, dir.path()).unwrap().0));
    let st = Arc::new(st);
    let app = router(st.clone());
    let opening = startup::spawn(
        st.clone(),
        pending,
        startup::Options {
            threads: 2,
            require_all: false,
            before_open: Some(gate.hook()),
        },
        |_, _| Ok(()),
        |e| panic!("fatal: {e}"),
    );
    gate.wait_entered("slow");
    let t0 = std::time::Instant::now();
    while st.catalog.refusal("bad").is_none() {
        assert!(t0.elapsed() < Duration::from_secs(30), "bad never failed");
        std::thread::sleep(Duration::from_millis(10));
    }
    let s = AuthServer::from_parts(dir, config, st.clone(), app.clone(), fixture, open_state);
    (s, st, app, opening)
}

fn names(r: &R) -> Vec<String> {
    r.json()["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_states_follow_the_callers_access() {
    let gate = Gate::holding(&["slow"]);
    let (s, st, app, opening) = starting_server(&gate);
    let dir = s.dir.path().to_str().unwrap().to_string();

    // anonymous callers and readers of other datasets learn nothing of bad or slow
    for who in [None, Some(bearer(&tok(READER_A)))] {
        let who = who.as_deref();
        let r = get_as(&app, "/api/v1/server/ready", who).await;
        assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
        let seen = names(&r);
        assert!(
            !seen.iter().any(|n| n == "bad" || n == "slow"),
            "{who:?}: {seen:?}"
        );
        for path in [
            "/bad/sparql?query=ASK%7B%7D",
            "/slow/sparql?query=ASK%7B%7D",
            "/api/v1/datasets/bad/ready",
            "/api/v1/datasets/slow/ready",
        ] {
            let r = get_as(&app, path, who).await;
            // anonymous callers are asked to sign in, signed-in ones see no dataset
            assert!(
                matches!(r.status, StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND),
                "{who:?} {path}: {} {}",
                r.status,
                r.text()
            );
            assert!(!r.text().contains("opening") && !r.text().contains("failed"));
        }
        let r = get_as(&app, "/$/server", who).await;
        let t = r.text();
        assert!(
            !t.contains("\"bad\"") && !t.contains("\"slow\""),
            "{who:?}: {t}"
        );
    }

    // a reader of both sees their states, and a redacted reason
    let rb = bearer(&tok(READER_B));
    let r = get_as(&app, "/api/v1/server/ready", Some(&rb)).await;
    let ready = r.json();
    let bad = ready["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "bad")
        .unwrap_or_else(|| panic!("{ready}"));
    assert_eq!(bad["state"], "failed");
    assert_eq!(bad["errorKind"], "corrupt");
    let reason = bad["error"].as_str().unwrap();
    assert!(
        !reason.contains(&dir) && !reason.contains("not json"),
        "{reason}"
    );
    let r = get_as(&app, "/bad/sparql?query=ASK%7B%7D", Some(&rb)).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(r.json()["code"], "dataset-failed");
    assert!(!r.text().contains(&dir), "{}", r.text());
    let r = get_as(&app, "/slow/sparql?query=ASK%7B%7D", Some(&rb)).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.json()["code"], "dataset-opening");
    let r = get_as(&app, "/api/v1/datasets/slow/ready", Some(&rb)).await;
    assert_eq!(r.json()["datasets"][0]["state"], "opening", "{}", r.text());
    // a write needs more than read: forbidden, as for an open dataset
    let r = update_as(&app, "slow", &rb, "INSERT DATA { <urn:a> <urn:b> 1 }").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r = get_as(&app, "/$/server", Some(&rb)).await;
    let srv = r.json();
    assert_eq!(srv["openingDatasets"], serde_json::json!(["slow"]), "{srv}");
    assert_eq!(srv["refusedDatasets"][0]["name"], "bad", "{srv}");
    assert_eq!(
        srv["refusedDatasets"][0]["reason"],
        sparkles_runtime::state::redacted_refusal("corrupt"),
        "{srv}"
    );

    // a server administrator reads the whole reason
    let r = get_as(&app, "/api/v1/server/ready", Some(&b("alice"))).await;
    let ready = r.json();
    let bad = ready["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "bad")
        .unwrap();
    assert!(
        bad["error"]
            .as_str()
            .unwrap()
            .contains("dataset \"bad\" is not served"),
        "{ready}"
    );
    // the metrics name no dataset of these states, and keep their permission
    let r = get_as(&app, "/$/metrics", Some(&rb)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // An empty store can have an entirely preallocated WAL. Pause its actual
    // extent scan and check that a limited reader sees no whole-store sizes.
    let root = s.dir.path().join("databases/slow");
    let generation = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    std::fs::File::create(root.join(generation.trim()).join("wal.log"))
        .unwrap()
        .set_len(3 << 20)
        .unwrap();
    let replay = Gate::holding(&["slow"]);
    let pause = replay.hook();
    st.catalog
        .replay_progress("slow")
        .unwrap()
        .on_progress(move || pause("slow"));
    gate.release("slow");
    replay.wait_entered("slow");
    let full = get_as(&app, "/api/v1/datasets/slow/ready", Some(&rb)).await;
    let limited = get_as(&app, "/api/v1/datasets/slow/ready", Some(&b("limited"))).await;
    replay.release("slow");
    opening.stop_and_join();
    assert_eq!(full.json()["datasets"][0]["replay"]["totalBytes"], 3 << 20);
    let doc = limited.json();
    assert_eq!(doc["datasets"][0]["state"], "opening", "{doc}");
    assert!(doc["datasets"][0].get("replay").is_none(), "{doc}");
}

#[tokio::test]
async fn degraded_index_details_follow_dataset_and_admin_permissions() {
    let tokens = format!(
        r#"
[[tokens]]
name = "reader-a"
hash = "{}"
datasets = {{ wiki = "read" }}

[[tokens]]
name = "reader-b"
hash = "{}"
datasets = {{ degraded = "read" }}
"#,
        token_hash(&tok(READER_A)),
        token_hash(&tok(READER_B))
    );
    let s = build_extra(tokens);
    let ds = s.state.create("degraded", DbType::Persistent).unwrap();
    std::fs::write(
        ds.store.root().unwrap().join("vector.json"),
        r#"{"formatVersion":98765}"#,
    )
    .unwrap();
    drop(ds);
    let s = s.restart();
    let a = bearer(&tok(READER_A));
    let reader = bearer(&tok(READER_B));
    for path in [
        "/api/v1/datasets/degraded/ready",
        "/$/datasets/degraded",
        "/api/v1/datasets/degraded/indexes/vector",
    ] {
        let r = get_as(&s.app, path, Some(&a)).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path} {}", r.text());
        let r = get_as(&s.app, path, Some(&reader)).await;
        assert!(!r.text().contains("98765"), "{}", r.text());
        assert!(
            r.text().contains("The index is unavailable."),
            "{}",
            r.text()
        );
        let r = get_as(&s.app, path, Some(&b("alice"))).await;
        assert!(r.text().contains("98765"), "{path} {}", r.text());
    }
    for path in ["/api/v1/server/ready", "/$/server", "/$/datasets"] {
        let r = get_as(&s.app, path, Some(&a)).await;
        assert!(!names(&r).contains(&"degraded".to_string()));
        let r = get_as(&s.app, path, Some(&reader)).await;
        assert!(names(&r).contains(&"degraded".to_string()));
        assert!(!r.text().contains("98765"));
    }
}

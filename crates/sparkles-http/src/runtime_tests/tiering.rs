//! The scheduler of transfers to the segment tier, its status and metrics, over a backend
//! in memory.

use crate::router;
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use serde_json::Value as J;
use sparkles::Error;
use sparkles::io::{RdfFormat, Source};
use sparkles::store::tier::{SegmentBackend, SegmentTier};
use sparkles::store::{CompactOptions, PartialMode, StoreOptions};
use sparkles_runtime::state::{AppState, DbType, Task};
use sparkles_runtime::tiering::{TASK, Tiering, tick};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tower::ServiceExt;

const BACKEND: uuid::Uuid = uuid::Uuid::from_u128(0x1764);

#[derive(Default)]
struct Bucket {
    objects: Mutex<HashMap<String, Vec<u8>>>,
    refuse: AtomicBool,
}

impl SegmentBackend for Bucket {
    fn id(&self) -> uuid::Uuid {
        BACKEND
    }

    fn create(&self, key: &str, _: u64, body: &mut dyn Read) -> sparkles::Result<String> {
        if self.refuse.load(SeqCst) {
            return Err(std::io::Error::other("secret-host refused the request").into());
        }
        let mut bytes = Vec::new();
        body.read_to_end(&mut bytes)?;
        self.objects
            .lock()
            .unwrap()
            .entry(key.into())
            .or_insert(bytes);
        Ok("1".into())
    }

    fn get(&self, key: &str, _: &str) -> sparkles::Result<Box<dyn Read + Send>> {
        let object = self.objects.lock().unwrap().get(key).cloned();
        Ok(Box::new(Cursor::new(object.ok_or_else(|| {
            Error::Io(std::io::ErrorKind::NotFound.into())
        })?)))
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    bucket: Arc<Bucket>,
    st: Arc<AppState>,
    app: Router,
}

/// A server with a segment tier and the persistent dataset `p`, whose base is local.
fn server(set: impl FnOnce(&mut AppState, &std::path::Path)) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let bucket = Arc::new(Bucket::default());
    let tier = SegmentTier::open(&dir.path().join("cache"), bucket.clone(), 1 << 24).unwrap();
    let opts = StoreOptions {
        segment_tier: Some(tier.clone()),
        ..Default::default()
    };
    let mut st = AppState::new(dir.path(), opts, Duration::from_secs(30)).unwrap();
    st.tiering = Tiering::new(tier, 1);
    set(&mut st, dir.path());
    let st = Arc::new(st);
    st.create("p", DbType::Persistent).unwrap();
    compact(&st, "p", "a");
    let app = router(st.clone());
    Fixture {
        _dir: dir,
        bucket,
        st,
        app,
    }
}

/// Insert a triple and give the dataset a new `partitioned` base.
fn compact(st: &AppState, ds: &str, tag: &str) {
    let ds = st.get(ds).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            format!("<urn:{tag}> <urn:p> \"{tag}\" .\n").into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    ds.store
        .compact_with(&CompactOptions {
            format6: true,
            partial: Some(PartialMode::Off),
            ..Default::default()
        })
        .unwrap();
}

async fn get(app: &Router, uri: &str, auth: Option<&str>) -> (StatusCode, String) {
    let mut req = Request::get(uri);
    if let Some(auth) = auth {
        req = req.header("authorization", auth);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let b = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&b).into_owned())
}

async fn status(app: &Router, uri: &str) -> J {
    let (code, body) = get(app, uri, None).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn transfers(st: &AppState) -> Vec<Task> {
    st.tasks
        .lock()
        .iter()
        .filter(|t| t.kind == TASK)
        .cloned()
        .collect()
}

async fn finish(st: &AppState) {
    let t0 = Instant::now();
    while transfers(st).iter().any(Task::active) {
        assert!(t0.elapsed() < Duration::from_secs(60), "a transfer hangs");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_new_generation_moves_once_and_reports_it() {
    let f = server(|_, _| {});
    let j = status(&f.app, "/$/tiering/p").await;
    assert_eq!(j["configured"], true);
    assert_eq!(j["state"], "pending", "{j}");
    assert_eq!(j["tieredRanges"], 0);
    let pending = j["pendingRanges"].as_u64().unwrap();
    let bytes = j["pendingBytes"].as_u64().unwrap();
    assert!(pending > 0 && bytes > 0, "{j}");

    tick(&f.st, Instant::now());
    finish(&f.st).await;
    let j = status(&f.app, "/$/tiering/p").await;
    assert_eq!(j["state"], "idle", "{j}");
    assert_eq!(j["tieredRanges"], pending);
    assert_eq!(j["tieredBytes"], bytes);
    assert_eq!(j["pendingRanges"], 0);
    assert_eq!(j["last"]["outcome"], "done");
    assert_eq!(j["last"]["ranges"], pending);
    assert_eq!(j["last"]["bytes"], bytes);
    assert_eq!(j["cache"]["backend"], BACKEND.to_string());
    assert_eq!(j["cache"]["capacityBytes"], 1 << 24);
    assert_eq!(f.bucket.objects.lock().unwrap().len() as u64, pending);

    // nothing is left, so the next passes start no task
    tick(&f.st, Instant::now());
    tick(&f.st, Instant::now());
    assert_eq!(transfers(&f.st).len(), 1);

    // a new base has local ranges again
    compact(&f.st, "p", "b");
    tick(&f.st, Instant::now());
    finish(&f.st).await;
    assert_eq!(transfers(&f.st).len(), 2);
    assert_eq!(status(&f.app, "/$/tiering/p").await["state"], "idle");

    let (_, m) = get(&f.app, "/$/metrics", None).await;
    assert!(
        m.contains("sparkles_segment_transfers_total{dataset=\"p\",outcome=\"done\"} 2"),
        "{m}"
    );
    assert!(m.contains("sparkles_segment_cache_capacity_bytes 16777216"));
}

#[tokio::test]
async fn a_failed_transfer_waits_and_keeps_the_reason_out_of_the_answer() {
    let f = server(|_, _| {});
    f.bucket.refuse.store(true, SeqCst);
    let now = Instant::now();
    tick(&f.st, now);
    finish(&f.st).await;
    tick(&f.st, now);
    assert_eq!(transfers(&f.st).len(), 1);
    let j = status(&f.app, "/$/tiering/p").await;
    assert_eq!(j["state"], "deferred", "{j}");
    assert_eq!(j["deferred"], "backoff");
    assert_eq!(j["failures"], 1);
    assert_eq!(j["last"]["outcome"], "failed");
    assert!(!j.to_string().contains("secret-host"), "{j}");

    f.bucket.refuse.store(false, SeqCst);
    tick(&f.st, now + Duration::from_secs(3600));
    finish(&f.st).await;
    let j = status(&f.app, "/$/tiering/p").await;
    assert_eq!(j["state"], "idle", "{j}");
    assert_eq!(j["failures"], 0);
}

#[tokio::test]
async fn transfers_share_the_limit_and_yield_to_a_compaction() {
    let f = server(|_, _| {});
    let held = Arc::new(AtomicBool::new(true));
    let release = held.clone();
    f.st.start_task("compact", "p", move |_| {
        while release.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(String::new())
    });
    tick(&f.st, Instant::now());
    assert!(transfers(&f.st).is_empty());
    let j = status(&f.app, "/$/tiering/p").await;
    assert_eq!(j["deferred"], "compaction", "{j}");
    held.store(false, SeqCst);
    let t0 = Instant::now();
    while f.st.active_task("compact", "p").is_some() {
        assert!(t0.elapsed() < Duration::from_secs(60));
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    f.st.create("q", DbType::Persistent).unwrap();
    compact(&f.st, "q", "a");
    tick(&f.st, Instant::now());
    let names = |st: &AppState| -> Vec<String> {
        transfers(st).iter().map(|t| t.dataset.clone()).collect()
    };
    assert_eq!(names(&f.st).len(), 1, "one transfer at a time");
    finish(&f.st).await;
    tick(&f.st, Instant::now());
    finish(&f.st).await;
    let mut both = names(&f.st);
    both.sort();
    assert_eq!(both, ["p", "q"]);
}

#[tokio::test]
async fn datasets_with_nothing_to_move_say_why() {
    let f = server(|_, _| {});
    f.st.create("m", DbType::Mem).unwrap();
    let j = status(&f.app, "/$/tiering/m").await;
    assert_eq!(j["state"], "blocked", "{j}");
    assert_eq!(j["blocker"], "memory");
    let (code, _) = get(&f.app, "/$/tiering/none", None).await;
    assert_eq!(code, StatusCode::NOT_FOUND);

    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    let st = Arc::new(st);
    st.create("p", DbType::Persistent).unwrap();
    tick(&st, Instant::now());
    let app = router(st);
    let j = status(&app, "/$/tiering/p").await;
    assert_eq!(j["configured"], false);
    assert_eq!(j["state"], "off");
    let (_, m) = get(&app, "/$/metrics", None).await;
    assert!(!m.contains("sparkles_segment_"));
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn a_reader_does_not_see_the_shared_cache() {
    use base64::Engine as _;
    let f = server(|st, dir| {
        let cfg = dir.join("auth.toml");
        let hash = sparkles_runtime::auth::hash_password_with("pw", 8, 1, 1).unwrap();
        std::fs::write(
            &cfg,
            format!(
                "version = 1\n[[users]]\nname = \"reader\"\npassword = \"{hash}\"\n\
                 datasets = {{ p = \"read\" }}\n[[users]]\nname = \"root\"\n\
                 password = \"{hash}\"\nserver = [\"server-admin\"]\n\
                 datasets = {{ \"*\" = \"admin\" }}\n\
                 [[users]]\nname = \"other\"\npassword = \"{hash}\"\n"
            ),
        )
        .unwrap();
        st.auth = Some(Arc::new(
            sparkles_runtime::auth::Auth::open(&cfg, dir).unwrap().0,
        ));
    });
    let basic = |user: &str| {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:pw"))
        )
    };
    let (code, body) = get(&f.app, "/$/tiering/p", Some(&basic("reader"))).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let j: J = serde_json::from_str(&body).unwrap();
    assert_eq!(j["state"], "pending");
    assert!(j.get("cache").is_none(), "{j}");
    let (code, body) = get(&f.app, "/$/tiering/p", Some(&basic("root"))).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let j: J = serde_json::from_str(&body).unwrap();
    assert!(j["cache"].is_object(), "{j}");
    let (code, _) = get(&f.app, "/$/tiering/p", Some(&basic("other"))).await;
    assert!(code == StatusCode::FORBIDDEN || code == StatusCode::NOT_FOUND);
}

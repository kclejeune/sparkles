//! The S3 backend of tiered segments against the versioned S3 double.
#![cfg(feature = "s3")]
// The shared double also serves the repository tests.
#![allow(dead_code, unused_imports)]

use sparkles_backup::S3SegmentBackend;
use sparkles_core::outbound::{OutboundPolicy, Resolver};
use sparkles_core::store::tier::{Moved, SegmentBackend, SegmentTier};
use sparkles_core::store::{CompactOptions, PartialMode, Store, StoreOptions};
use sparkles_core::task::{Cancel, Cancellation, Control};
use sparkles_core::{Error, index::Perm, sparql::update::update};
use std::io::Read;
use std::time::{Duration, Instant};
use uuid::Uuid;

include!("common/s3.rs");

const ID: Uuid = Uuid::from_u128(0x1764);

struct Service {
    dir: tempfile::TempDir,
    config: RepoConfig,
    state: Arc<Mutex<Backend>>,
}

fn write_keys(path: &std::path::Path, access: &str) {
    std::fs::write(
        path,
        format!(
            r#"{{"accessKeyId":"{access}","secretAccessKey":"test-secret","sessionToken":"test-session-token"}}"#
        ),
    )
    .unwrap();
}

fn config(endpoint: String, credentials: &std::path::Path) -> RepoConfig {
    RepoConfig {
        endpoint: Some(endpoint),
        allow_http: true,
        region: Some("us-east-1".into()),
        credentials: Credentials::File {
            path: credentials.display().to_string(),
        },
        ..RepoConfig::from_url("tier", "s3://bucket/test-lane").unwrap()
    }
}

async fn serve() -> Service {
    let dir = tempfile::tempdir().unwrap();
    let credentials = dir.path().join("credentials.json");
    write_keys(&credentials, "test-access");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let state = Arc::new(Mutex::new(Backend::default()));
    let worker = state.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(connection(stream, worker.clone()));
        }
    });
    Service {
        config: config(endpoint, &credentials),
        dir,
        state,
    }
}

/// The backend blocks its caller, as it does on the engine's threads.
async fn blocking<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(run).await.unwrap()
}

fn read(backend: &S3SegmentBackend, key: &str, version: &str) -> sparkles_core::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    backend.get(key, version)?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[tokio::test(flavor = "multi_thread")]
async fn creates_once_and_reads_exact_versions() {
    let service = serve().await;
    let state = service.state.clone();
    let config = service.config.clone();
    blocking(move || {
        let backend = S3SegmentBackend::open(ID, &config).unwrap();
        assert_eq!(backend.id(), ID);
        assert_eq!(backend.location(), "s3://bucket/test-lane");
        // more than one piece, so that the body is assembled from several
        let data: Vec<u8> = (0..(1 << 20) + 17).map(|i| (i % 251) as u8).collect();
        let key = "v1/objects/abc";
        let first = backend
            .create(key, data.len() as u64, &mut &data[..])
            .unwrap();
        assert_eq!(read(&backend, key, &first).unwrap(), data);
        // a repeated create resolves the version and never replaces the object
        let again = backend
            .create(key, data.len() as u64, &mut &data[..])
            .unwrap();
        assert_eq!(first, again);
        assert!(matches!(
            backend.create(key, 3, &mut &b"abc"[..]),
            Err(Error::Corrupt(_))
        ));
        // a body of another length than declared is not sent
        assert!(backend.create("v1/objects/s", 4, &mut &b"abc"[..]).is_err());
        assert!(backend.create("v1/objects/l", 2, &mut &b"abc"[..]).is_err());
        let mut service = state.lock().unwrap();
        assert_eq!(service.objects.len(), 1);
        let stored = service.objects["test-lane/v1/objects/abc"].clone();
        // a later version of the key does not answer for the recorded one
        service
            .old
            .insert("test-lane/v1/objects/abc".into(), stored);
        let current = service.objects.get_mut("test-lane/v1/objects/abc").unwrap();
        current.version = "later".into();
        current.data = b"replaced".to_vec();
        drop(service);
        assert_eq!(read(&backend, key, &first).unwrap(), data);
        assert!(matches!(
            read(&backend, key, "gone"),
            Err(Error::Corrupt(_))
        ));
        state.lock().unwrap().ignore_version = true;
        assert!(matches!(
            read(&backend, key, &first),
            Err(Error::Corrupt(_))
        ));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_bucket_without_versions() {
    let service = serve().await;
    let state = service.state.clone();
    let config = service.config.clone();
    blocking(move || {
        let backend = S3SegmentBackend::open(ID, &config).unwrap();
        backend.create("v1/objects/a", 1, &mut &b"a"[..]).unwrap();
        for object in state.lock().unwrap().objects.values_mut() {
            object.version = "null".into();
        }
        let error = backend
            .create("v1/objects/a", 1, &mut &b"a"[..])
            .unwrap_err();
        assert!(error.to_string().contains("does not version"), "{error}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_rotated_credentials_after_a_refusal() {
    let service = serve().await;
    let state = service.state.clone();
    let config = service.config.clone();
    let keys = service.dir.path().join("credentials.json");
    blocking(move || {
        let backend = S3SegmentBackend::open(ID, &config).unwrap();
        let version = backend.create("v1/objects/a", 1, &mut &b"a"[..]).unwrap();
        state.lock().unwrap().refused_access = Some("test-access".into());
        let error = read(&backend, "v1/objects/a", &version).unwrap_err();
        assert!(!error.to_string().contains("test-secret"), "{error}");
        write_keys(&keys, "next-access");
        assert_eq!(read(&backend, "v1/objects/a", &version).unwrap(), b"a");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_download_does_not_wait_for_the_service() {
    let dir = tempfile::tempdir().unwrap();
    let keys = dir.path().join("credentials.json");
    write_keys(&keys, "test-access");
    // accepts connections and never answers
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let config = config(format!("http://{}", silent.local_addr().unwrap()), &keys);
    blocking(move || {
        let backend = S3SegmentBackend::open(ID, &config).unwrap();
        let flag = Cancel::new();
        let cancel = Cancellation::from_flags([flag.flag()]);
        let began = Instant::now();
        std::thread::scope(|scope| {
            let read = scope.spawn(|| {
                backend
                    .get_cancellable("v1/objects/a", "v1", &cancel)
                    .map(drop)
            });
            std::thread::sleep(Duration::from_millis(100));
            flag.cancel();
            assert!(matches!(read.join().unwrap(), Err(Error::Cancelled)));
        });
        assert!(began.elapsed() < Duration::from_secs(10));
    })
    .await;
    drop(silent);
}

/// Wait until the service holds one more request than `before`.
fn stalled(state: &Mutex<Backend>, before: usize) {
    let end = Instant::now() + Duration::from_secs(30);
    while state.lock().unwrap().stalled == before {
        assert!(Instant::now() < end, "no request arrived");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_ends_while_the_service_holds_its_request() {
    let service = serve().await;
    let state = service.state.clone();
    let config = service.config.clone();
    let root = service.dir.path().join("db");
    let cache = service.dir.path().join("cache");
    blocking(move || {
        let backend = Arc::new(S3SegmentBackend::open(ID, &config).unwrap());
        let tier = SegmentTier::open(&cache, backend, 1 << 20).unwrap();
        tier.defer_transfers();
        let options = StoreOptions {
            segment_tier: Some(tier),
            ..Default::default()
        };
        let store = Store::open(&root, options).unwrap();
        let insert = "INSERT DATA { <urn:s> <urn:p> <urn:o> . <urn:t> <urn:p> <urn:x> }";
        update(&store, insert, &Default::default()).unwrap();
        store
            .compact_with(&CompactOptions {
                format6: true,
                partial: Some(PartialMode::Always),
                ..Default::default()
            })
            .unwrap();
        let pending = store.tier_status().unwrap().pending_ranges;
        assert!(pending > 0);
        // The HEAD resolves the object that an earlier round left behind.
        for request in [
            ("PUT", "/v1/objects/"),
            ("GET", "/v1/objects/"),
            ("HEAD", "/v1/objects/"),
            ("PUT", "/v1/receipts/"),
            ("GET", "/v1/receipts/"),
        ] {
            state.lock().unwrap().stall = Some(request);
            let transfer = |control: &Control| {
                let mut moved = Moved::default();
                let result = store.tier_current_with(control, &mut moved);
                assert_eq!(moved, Moved::default(), "{request:?}");
                result
            };
            let before = state.lock().unwrap().stalled;
            let control = Control::none();
            let began = std::thread::scope(|scope| {
                let running = scope.spawn(|| transfer(&control));
                stalled(&state, before);
                let began = Instant::now();
                control.cancel.cancel();
                let result = running.join().unwrap();
                assert!(matches!(result, Err(Error::Cancelled)), "{request:?}");
                began
            });
            assert!(began.elapsed() < Duration::from_secs(30), "{request:?}");
            let late = Control {
                deadline: Some(Instant::now() + Duration::from_millis(500)),
                ..Control::none()
            };
            assert!(
                matches!(transfer(&late), Err(Error::Timeout)),
                "{request:?}"
            );
            assert_eq!(store.tier_status().unwrap().pending_ranges, pending);
        }
        state.lock().unwrap().stall = None;
        assert_eq!(store.tier_current().unwrap() as u64, pending);
    })
    .await;
}

#[tokio::test]
async fn settings_are_checked_without_a_request() {
    let dir = tempfile::tempdir().unwrap();
    let keys = dir.path().join("credentials.json");
    write_keys(&keys, "test-access");
    let good = config("http://127.0.0.1:9".into(), &keys);
    // the backend may be dropped on an async thread
    drop(S3SegmentBackend::open(ID, &good).unwrap());
    let refused = |id: Uuid, config: RepoConfig| S3SegmentBackend::open(id, &config).is_err();
    assert!(refused(Uuid::nil(), good.clone()));
    assert!(refused(
        ID,
        RepoConfig {
            conditional_writes: false,
            ..good.clone()
        }
    ));
    assert!(refused(
        ID,
        RepoConfig {
            readonly: true,
            ..good.clone()
        }
    ));
    assert!(refused(
        ID,
        RepoConfig {
            bucket: None,
            ..good.clone()
        }
    ));
    std::fs::remove_file(&keys).unwrap();
    assert!(refused(ID, good));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_moves_its_ranges_to_the_bucket_and_reads_them_back() {
    let service = serve().await;
    let state = service.state.clone();
    let config = service.config.clone();
    let root = service.dir.path().join("db");
    let cache = service.dir.path().join("cache");
    blocking(move || {
        let backend = Arc::new(S3SegmentBackend::open(ID, &config).unwrap());
        let tier = SegmentTier::open(&cache, backend, 1 << 20).unwrap();
        let open = || {
            Store::open(
                &root,
                StoreOptions {
                    segment_tier: Some(tier.clone()),
                    cache_bytes: 0,
                    result_cache_bytes: 0,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let store = open();
        update(
            &store,
            "INSERT DATA { <urn:s> <urn:p> <urn:o> . <urn:t> <urn:p> <urn:x> }",
            &Default::default(),
        )
        .unwrap();
        store
            .compact_with(&CompactOptions {
                format6: true,
                partial: Some(PartialMode::Always),
                ..Default::default()
            })
            .unwrap();
        let status = store.tier_status().unwrap();
        assert_eq!(status.pending_ranges, 0);
        assert!(status.tiered_ranges > 0);
        drop(store);
        tier.evict().unwrap();
        let store = open();
        for perm in Perm::ALL {
            assert_eq!(store.snapshot().scan_keys(perm, &[]).unwrap().len(), 2);
        }
        let state = state.lock().unwrap();
        for prefix in ["test-lane/v1/objects/", "test-lane/v1/receipts/"] {
            assert!(state.objects.keys().any(|key| key.starts_with(prefix)));
        }
    })
    .await;
}

use super::*;
use cache::{Cache, Partial};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use transfer::Remote;

fn ok<T>(result: ApiResult<T>) -> T {
    result.unwrap_or_else(|e| panic!("{}", e.1))
}

fn context<'a>(
    dir: &'a Path,
    meter: &'a Meter,
    opts: &'a WriteOptions,
    limits: &'a crate::state::Limits,
) -> Context<'a> {
    Context {
        opts,
        meter,
        dir,
        limits,
        disk: BodyBudget::new(limits),
        remaining: DOWNLOAD_LIMIT,
        expected: None,
        size: 0,
        digest: Sha256::new(),
    }
}

#[test]
fn cache_round_trip_pins_quota_wrong_digest_and_unknown_version() {
    let data = tempfile::tempdir().unwrap();
    let dir = data.path();
    let opts = WriteOptions::default();
    let meter = Meter::new(4 << 20);
    let limits = crate::state::Limits::default();
    let mut ctx = context(dir, &meter, &opts, &limits);
    let cache = ok(Cache::open(dir, dir, &opts));
    let raw = dir.join("raw");
    let bytes = vec![7; 2 << 20];
    let first = recipe::hash(&bytes);
    let second = recipe::hash(b"another object");
    fs::write(&raw, &bytes).unwrap();
    let mut config = SourceConfig::default();
    ok(cache.install(&first, &raw, &config, &mut ctx));
    let blob = dir.join(cache::STORE).join(format!("{first}.zst"));
    let mut copy = Vec::new();
    ok(cache.reader(&first, &meter))
        .unwrap()
        .0
        .read_to_end(&mut copy)
        .unwrap();
    assert_eq!(copy, bytes);
    let size = blob.metadata().unwrap().len();
    assert!(size < bytes.len() as u64);
    config.source_store_bytes = size;
    config.source_pin.push(first.clone());
    fs::write(&raw, b"another object").unwrap();
    assert_eq!(
        cache
            .install(&second, &raw, &config, &mut ctx)
            .err()
            .unwrap()
            .0,
        StatusCode::INSUFFICIENT_STORAGE
    );
    assert!(blob.exists());
    assert!(ok(cache.reader(&second, &meter)).is_none());
    config.source_pin.clear();
    ok(cache.install(&second, &raw, &config, &mut ctx));
    assert!(!blob.exists());
    ok(ctx.copy(ok(cache.reader(&second, &meter)).unwrap().0, None));
    assert!(ctx.verify(&first).is_err());
    ok(ctx.verify(&second));
    drop(cache);
    let marker = dir.join(cache::STORE).join("FORMAT");
    fs::write(&marker, "sparkles-source-store 2\n").unwrap();
    assert!(Cache::open(dir, dir, &opts).is_err());
    assert_eq!(
        fs::read_to_string(marker).unwrap(),
        "sparkles-source-store 2\n"
    );
}

#[test]
fn source_paths_reject_normalization_credentials_and_unconfigured_locations() {
    for value in [
        "file:///allowed/../outside",
        "file:///allowed/%2e%2E/outside",
        "file:///allowed/x%2f..%2fy",
        "file:///allowed/x%5cy",
        "file://host/data",
        "file:///allowed/a?token",
        "file:///allowed/a#part",
        "s3://user:secret@bucket/key",
        "s3://bucket/key?endpoint=x",
        "s3://bucket/a/../b",
        "s3://bucket:9/key",
        "https://user:pass@example.org/data",
    ] {
        assert!(Location::parse(value).is_err(), "{value}");
    }
    for value in ["file:///data/a.nt", "s3://bucket/a.nt"] {
        assert!(
            Location::parse(value)
                .unwrap()
                .authorize(&SourceConfig::default())
                .is_err()
        );
    }
}

#[cfg(unix)]
#[test]
fn local_sources_refuse_symlinks_at_every_depth_and_prefix_siblings() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("allowed");
    let sibling = root.with_file_name("allowed-other");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&sibling).unwrap();
    fs::write(sibling.join("secret"), b"x").unwrap();
    symlink(&sibling, root.join("link")).unwrap();
    symlink(sibling.join("secret"), root.join("file")).unwrap();
    let config = SourceConfig {
        source_file_root: vec![root.clone()],
        ..Default::default()
    };
    assert!(
        Location::File(sibling.join("secret"))
            .authorize(&config)
            .is_err()
    );
    assert!(location::open_local(&root.join("link/secret")).is_err());
    assert!(location::open_local(&root.join("file")).is_err());
    fs::write(root.join("data"), b"data").unwrap();
    ok(location::open_local(&root.join("data")));
    fs::rename(&root, root.with_file_name("moved")).unwrap();
    symlink(sibling, &root).unwrap();
    assert!(location::open_local(&root.join("secret")).is_err());
}

#[cfg(feature = "backup")]
#[tokio::test]
async fn s3_object_store_ranges_resume_under_admission() {
    use sparkles_backup::object_store::{ObjectStoreExt, memory::InMemory, path::Path as Key};
    let store = Arc::new(InMemory::new());
    let key = Key::from("folder/data.nt");
    let bytes = vec![42; 2_000_000];
    let digest = recipe::hash(&bytes);
    store.put(&key, bytes.clone().into()).await.unwrap();
    let remote = Remote::S3 { store, key };
    let data = tempfile::tempdir().unwrap();
    let dir = data.path();
    let opts = WriteOptions::default();
    let limits = crate::state::Limits::default();
    let open = || {
        ok(Partial::open(
            dir,
            &digest,
            "s3://bucket/folder/data.nt",
            DOWNLOAD_LIMIT,
            &opts,
        ))
    };
    let partial = open();
    fs::write(&partial.path, &bytes[..100]).unwrap();
    drop(partial);
    let mut partial = open();
    let small = Meter::new(128 << 10);
    let mut ctx = context(dir, &small, &opts, &limits);
    assert_eq!(
        remote
            .download(&mut partial, &mut ctx, &digest)
            .await
            .err()
            .unwrap()
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(small.reserve(128 << 10).is_ok());
    drop(partial);
    let mut partial = open();
    let meter = Meter::new(4 << 20);
    let mut ctx = context(dir, &meter, &opts, &limits);
    ok(remote.download(&mut partial, &mut ctx, &digest).await);
    ok(ctx.verify(&digest));
    assert_eq!(fs::read(partial.path).unwrap(), bytes);
    assert!(meter.reserve(4 << 20).is_ok());
}

async fn request(listener: &tokio::net::TcpListener) -> (tokio::net::TcpStream, String) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        header.push(socket.read_u8().await.unwrap());
    }
    (
        socket,
        String::from_utf8(header).unwrap().to_ascii_lowercase(),
    )
}

#[tokio::test]
async fn parallel_http_keeps_the_contiguous_prefix_and_resumes_after_reopen() {
    const N: usize = 512 << 10;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/data.nt", listener.local_addr().unwrap());
    let bytes: Vec<u8> = (0..3 * N).map(|i| (i / N) as u8).collect();
    let digest = recipe::hash(&bytes);
    let server = tokio::spawn(async move {
        let (mut first, _) = request(&listener).await;
        first
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\n\r\n",
                    bytes.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        first.write_all(&bytes[..N]).await.unwrap();
        drop(first);
        // Neither range receives a response until both requests have arrived.
        let mut pair = [request(&listener).await, request(&listener).await];
        pair.sort_by_key(|(_, h)| h.contains(&format!("range: bytes={}-", 2 * N)));
        for (i, (mut socket, header)) in pair.into_iter().enumerate() {
            let start = (i + 1) * N;
            let last = start + N - 1;
            assert!(header.contains(&format!("range: bytes={start}-{last}\r\n")));
            socket.write_all(format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{last}/{}\r\nContent-Length: {N}\r\n\r\n",bytes.len()).as_bytes()).await.unwrap();
            if i == 0 {
                socket.write_all(&bytes[start..=last]).await.unwrap();
            }
        }
        let (mut socket, header) = request(&listener).await;
        assert!(header.contains(&format!("range: bytes={}-\r\n", 2 * N)));
        socket.write_all(format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {N}\r\n\r\n",2*N,3*N-1,3*N).as_bytes()).await.unwrap();
        socket.write_all(&bytes[2 * N..]).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let policy = OutboundPolicy {
        allow_private: true,
        ..Default::default()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let remote = Remote::Http {
        policy: &policy,
        url: &url,
        token: None,
        deadline,
    };
    let opts = WriteOptions {
        deadline: Some(deadline),
        ..Default::default()
    };
    let limits = crate::state::Limits::default();
    let meter = Meter::new(4 << 20);
    for attempt in 0..2 {
        let mut part = ok(Partial::open(
            dir.path(),
            &digest,
            &url,
            DOWNLOAD_LIMIT,
            &opts,
        ));
        let mut ctx = context(dir.path(), &meter, &opts, &limits);
        let result = remote.download(&mut part, &mut ctx, &digest).await;
        if attempt == 0 {
            assert!(result.is_err());
            assert_eq!(part.file.metadata().unwrap().len(), (2 * N) as u64);
        } else {
            ok(result);
            ok(ctx.verify(&digest));
        }
    }
    server.await.unwrap();
}

#[tokio::test]
async fn ignored_ranges_restart_without_double_charging_the_upload_limit() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/data.nt", listener.local_addr().unwrap());
    let size = (512 << 10) + 1;
    let bytes = vec![3; size];
    let digest = recipe::hash(&bytes);
    let server = tokio::spawn(async move {
        for attempt in 0..3 {
            let (mut socket, header) = request(&listener).await;
            assert_eq!(header.contains("range: bytes="), attempt == 1);
            socket.write_all(format!("HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            if attempt != 1 {
                socket.write_all(&bytes).await.unwrap();
            }
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let policy = OutboundPolicy {
        allow_private: true,
        ..Default::default()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let remote = Remote::Http {
        policy: &policy,
        url: &url,
        token: None,
        deadline,
    };
    let opts = WriteOptions {
        deadline: Some(deadline),
        ..Default::default()
    };
    let limits = crate::state::Limits {
        max_upload_bytes: Some(size as u64),
        ..Default::default()
    };
    let meter = Meter::new(4 << 20);
    let mut part = ok(Partial::open(dir.path(), &digest, &url, size as u64, &opts));
    let mut ctx = context(dir.path(), &meter, &opts, &limits);
    ok(remote.download(&mut part, &mut ctx, &digest).await);
    ok(ctx.verify(&digest));
    assert_eq!(part.file.metadata().unwrap().len(), size as u64);
    server.await.unwrap();
}

#[test]
fn partial_quota_evicts_only_inactive_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    let opts = WriteOptions::default();
    let open = |url| ok(Partial::open(dir.path(), &"0".repeat(64), url, 10, &opts));
    let old = open("old");
    fs::write(&old.path, [0; 8]).unwrap();
    drop(old.file);
    let mut active = open("active");
    ok(active.reserve(8, &opts));
    active.file.write_all(&[1; 8]).unwrap();
    assert!(!old.path.exists());
    assert_eq!(
        active.reserve(3, &opts).err().unwrap().0,
        StatusCode::INSUFFICIENT_STORAGE
    );
    assert_eq!(fs::read(active.path).unwrap(), [1; 8]);
}

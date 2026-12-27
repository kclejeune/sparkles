use super::*;
use cache::{Cache, Grant};
use partial::{PART, Partial, Transfers};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use transfer::Remote;

const MIB: usize = 1 << 20;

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
        pinned: None,
        expected: None,
        size: 0,
        digest: Sha256::new(),
        tag: None,
        progress: Progress::default(),
    }
}

/// Incompressible bytes that cut into chunks of ordinary sizes.
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        out.extend((z ^ (z >> 31)).to_le_bytes());
    }
    out.truncate(len);
    out
}

/// A store with a server's lifetime around it. `restart` begins another process.
struct Fixture {
    dir: tempfile::TempDir,
    transfers: Transfers,
    config: SourceConfig,
    meter: Meter,
}

fn public() -> Grant {
    Grant {
        public: true,
        url: "a".repeat(64),
    }
}

fn bound(url: &str) -> Grant {
    Grant {
        public: false,
        url: recipe::hash(url.as_bytes()),
    }
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            transfers: Transfers::default(),
            config: SourceConfig::default(),
            meter: Meter::new(4 << 20),
        }
    }

    fn restart(&mut self) {
        self.transfers = Transfers::default();
    }

    fn store(&self) -> PathBuf {
        self.dir.path().join(cache::STORE)
    }

    fn install(&self, bytes: &[u8], grant: &Grant) -> ApiResult<String> {
        let dir = self.dir.path();
        let raw = dir.join("raw");
        fs::write(&raw, bytes).unwrap();
        let digest = recipe::hash(bytes);
        let opts = WriteOptions::default();
        let limits = crate::state::Limits::default();
        let mut ctx = context(dir, &self.meter, &opts, &limits);
        let cache = Cache::open(dir, dir)?;
        let pins = || -> ApiResult<BTreeSet<String>> {
            let mut pins = self.transfers.needed();
            pins.extend(self.config.source_pin.iter().cloned());
            Ok(pins)
        };
        let room = cache::Room {
            limit: self.config.source_store_bytes,
            pins: &pins,
        };
        cache.install(&self.transfers, &digest, &raw, grant, &room, &mut ctx)?;
        Ok(digest)
    }

    /// `None` is a miss, including one for lack of access.
    fn read(&self, digest: &str, url: &str) -> ApiResult<Option<Vec<u8>>> {
        let dir = self.dir.path();
        let opts = WriteOptions::default();
        let limits = crate::state::Limits::default();
        let mut ctx = context(dir, &self.meter, &opts, &limits);
        let cache = Cache::open(dir, dir)?;
        let url = recipe::hash(url.as_bytes());
        let Some(mut reader) = cache.reader(digest, &url, &self.meter, &opts)? else {
            return Ok(None);
        };
        let path = dir.join("copy");
        let mut copy = File::create(&path).unwrap();
        ctx.copy(&mut reader, Some(&mut copy))?;
        ctx.verify(digest)?;
        Ok(Some(fs::read(path).unwrap()))
    }

    /// Every file of the store with its content.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.insert(path.clone(), fs::read(path).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.store(), &mut out);
        out
    }

    fn with_extension(&self, extension: &str) -> Vec<(PathBuf, u64)> {
        self.files()
            .into_iter()
            .filter(|(p, _)| p.extension().is_some_and(|e| e == extension))
            .map(|(p, bytes)| (p, bytes.len() as u64))
            .collect()
    }

    fn chunks(&self) -> usize {
        self.with_extension("zst").len()
    }

    /// What the quota counts.
    fn used(&self) -> u64 {
        ["zst", "manifest"]
            .into_iter()
            .flat_map(|e| self.with_extension(e))
            .map(|(_, len)| len)
            .sum()
    }

    fn object(&self, digest: &str) -> PathBuf {
        self.store()
            .join("objects")
            .join(format!("{digest}.manifest"))
    }

    /// Stop an operation at a failpoint without any of its cleanup.
    fn crash(&self, point: &'static str, bytes: &[u8]) {
        cache::CRASH.with(|c| c.set(Some(point)));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.install(bytes, &public())
        }));
        assert!(result.is_err(), "{point} was not reached");
    }
}

#[test]
fn objects_round_trip_and_share_their_chunks() {
    let f = Fixture::new();
    for bytes in [Vec::new(), b"small".to_vec(), vec![7; 40 * MIB]] {
        let digest = ok(f.install(&bytes, &public()));
        assert_eq!(ok(f.read(&digest, "u")).unwrap(), bytes);
    }
    let f = Fixture::new();
    let first = noise(1, 24 * MIB);
    let mut second = first.clone();
    second.extend(noise(2, 6 * MIB));
    let a = ok(f.install(&first, &public()));
    let before = f.chunks();
    assert!(before > 2);
    let stored = f.used();
    let b = ok(f.install(&second, &public()));
    assert!(
        f.used() - stored < 7 * MIB as u64,
        "the prefix was stored twice"
    );
    assert_eq!(ok(f.read(&a, "u")).unwrap(), first);
    assert_eq!(ok(f.read(&b, "u")).unwrap(), second);
    // Installing a kept object changes nothing.
    let files = f.files();
    ok(f.install(&second, &public()));
    assert_eq!(f.files(), files);
    // An edit in the middle costs only the chunks around it.
    let mut edited = second.clone();
    edited.splice(9 * MIB..9 * MIB, *b"an insertion");
    let stored = f.used();
    let c = ok(f.install(&edited, &public()));
    assert!(f.used() - stored < 2 * MIB as u64);
    assert_eq!(ok(f.read(&c, "u")).unwrap(), edited);
}

#[test]
fn eviction_spares_pins_and_shared_chunks_and_refuses_when_nothing_is_left() {
    let mut f = Fixture::new();
    let kept = noise(1, 24 * MIB);
    let mut longer = kept.clone();
    longer.extend(noise(2, 6 * MIB));
    let old = ok(f.install(&longer, &public()));
    let pinned = ok(f.install(&kept, &public()));
    f.config.source_pin.push(pinned.clone());
    f.config.source_store_bytes = f.used();
    // Only the tail of the unpinned object can go.
    let small = noise(3, 2 * MIB);
    let new = ok(f.install(&small, &public()));
    assert!(f.used() <= f.config.source_store_bytes);
    assert_eq!(f.transfers.stores.lock()[&f.store()], f.used());
    assert!(ok(f.read(&old, "u")).is_none());
    assert_eq!(ok(f.read(&pinned, "u")).unwrap(), kept);
    assert_eq!(ok(f.read(&new, "u")).unwrap(), small);

    f.config.source_pin.push(new);
    let files = f.files();
    let refused = f.install(&noise(4, 9 * MIB), &public()).err().unwrap();
    assert_eq!(refused.0, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(f.files(), files, "a refused install left files");
    assert_eq!(ok(f.read(&pinned, "u")).unwrap(), kept);
}

#[test]
fn a_file_that_a_running_operation_needs_stays_until_it_ends() {
    let mut f = Fixture::new();
    let a = ok(f.install(&noise(1, 2 * MIB), &public()));
    let b = ok(f.install(&noise(2, 2 * MIB), &public()));
    f.config.source_store_bytes = f.used();
    let epoch = std::time::SystemTime::UNIX_EPOCH;
    let object = File::options().write(true).open(f.object(&a)).unwrap();
    object.set_modified(epoch).unwrap();

    let first = f.transfers.need([a.clone()].into());
    let second = f.transfers.need([a.clone()].into());
    drop(first);
    let c = ok(f.install(&noise(3, MIB), &public()));
    assert!(f.object(&a).exists(), "a needed file was evicted");
    assert!(!f.object(&b).exists());
    drop(second);
    assert!(f.transfers.needed().is_empty());
    ok(f.install(&noise(4, 2 * MIB), &public()));
    assert!(!f.object(&a).exists());
    assert!(f.object(&c).exists());
}

#[test]
fn eviction_takes_the_oldest_unpinned_objects_whatever_the_directory_order() {
    let mut f = Fixture::new();
    let bytes: Vec<_> = (0..12).map(|i| noise(i, 32 << 10)).collect();
    let digests: Vec<_> = bytes.iter().map(|b| ok(f.install(b, &public()))).collect();
    let epoch = std::time::SystemTime::UNIX_EPOCH;
    for (i, digest) in digests.iter().enumerate() {
        // Install times run against the order of installation, and pairs share one.
        let age = Duration::from_secs(1_000 - i as u64 / 2);
        let object = File::options().write(true).open(f.object(digest)).unwrap();
        object.set_modified(epoch + age).unwrap();
    }
    f.config.source_pin.push(digests[11].clone());
    f.config.source_store_bytes = f.used();
    ok(f.install(&noise(99, 60 << 10), &public()));
    // The new file needs the space of two old ones.
    let mut pair = digests[8..10].to_vec();
    pair.sort();
    let kept: BTreeSet<_> = digests
        .iter()
        .filter(|d| f.object(d).exists())
        .cloned()
        .collect();
    // The pin is among the oldest. Equal times fall back to the digest.
    assert!(kept.contains(&digests[11]));
    assert!(!kept.contains(&digests[10]));
    assert!(!kept.contains(&pair[0]));
    assert!(kept.contains(&pair[1]));
    assert!(digests[..8].iter().all(|d| kept.contains(d)));
}

#[test]
fn a_new_process_validates_every_manifest_before_it_installs() {
    let mut f = Fixture::new();
    // An empty file has no chunks, so the store then holds no candidates to strike.
    for bytes in [Vec::new(), noise(1, 3 * MIB)] {
        let digest = ok(f.install(&bytes, &public()));
        let object = f.object(&digest);
        let good = fs::read_to_string(&object).unwrap();
        let size = |n: usize| format!(r#""size":{n}"#);
        let inflated = good.replace(&size(bytes.len()), &size(bytes.len() + 1));
        assert_ne!(good, inflated);
        for damaged in [inflated, format!("{good}trailing\n")] {
            fs::write(&object, damaged).unwrap();
            // An orphan stays too, since nothing is removed before the check.
            let orphan = object.with_file_name(format!("{}.access", "0".repeat(64)));
            fs::write(&orphan, b"{}").unwrap();
            f.restart();
            let files = f.files();
            let error = f.install(b"new", &public()).err().unwrap();
            assert_eq!(error.0, StatusCode::BAD_GATEWAY);
            assert_eq!(f.files(), files);
        }
        fs::write(&object, good).unwrap();
        ok(f.install(b"new", &public()));
        assert_eq!(ok(f.read(&digest, "u")).unwrap(), bytes);
    }
}

#[test]
fn a_crash_leaves_orphans_that_the_next_process_sweeps() {
    let mut f = Fixture::new();
    let bytes = noise(1, 6 * MIB);
    let digest = recipe::hash(&bytes);
    f.crash("chunks-published", &bytes);
    assert!(f.chunks() > 0);
    assert!(ok(f.read(&digest, "u")).is_none());
    f.restart();
    let other = ok(f.install(b"other", &public()));
    assert_eq!(f.chunks(), 1);

    ok(f.install(&bytes, &public()));
    f.config.source_store_bytes = f.used();
    // The oldest object goes first, so this stops inside its eviction.
    f.crash("manifest-removed", b"third");
    assert!(ok(f.read(&other, "u")).is_none());
    assert_eq!(ok(f.read(&digest, "u")).unwrap(), bytes);
    f.restart();
    ok(f.install(&bytes, &public()));
    let named = f.with_extension("manifest").len();
    assert_eq!(named, 1);
    assert!(f.used() < f.config.source_store_bytes);
    assert_eq!(ok(f.read(&digest, "u")).unwrap(), bytes);
}

#[test]
fn damage_is_refused_without_a_rewrite() {
    let f = Fixture::new();
    let bytes = noise(1, 24 * MIB);
    let digest = ok(f.install(&bytes, &public()));
    let good = f.files();
    let chunks = f.with_extension("zst");
    let refuse = |what: &str| {
        let files = f.files();
        let error = f.read(&digest, "u").expect_err(what);
        assert_eq!(error.0, StatusCode::BAD_GATEWAY, "{what}");
        assert_eq!(f.files(), files, "{what}");
    };
    let restore = || {
        for (path, content) in &good {
            fs::write(path, content).unwrap();
        }
    };
    // The last chunk of a file would not occur in a longer one.
    let first = fs::read_to_string(f.object(&digest)).unwrap();
    let first = first.lines().nth(1).unwrap()[..64].to_owned();
    let is_first = |p: &PathBuf| p.file_stem().unwrap() == first.as_str();
    let one = &chunks.iter().find(|(p, _)| is_first(p)).unwrap().0;
    fs::write(one, &good[one][..good[one].len() - 1]).unwrap();
    refuse("truncated chunk");
    restore();
    let two = &chunks.iter().find(|(p, _)| !is_first(p)).unwrap().0;
    fs::write(one, &good[two]).unwrap();
    refuse("swapped chunk");
    restore();
    fs::remove_file(one).unwrap();
    refuse("missing chunk");
    restore();
    let object = f.object(&digest);
    let manifest = String::from_utf8(good[&object].clone()).unwrap();
    let size = format!(r#""size":{}"#, bytes.len());
    let longer = format!(r#""size":{}"#, bytes.len() + 1);
    fs::write(&object, manifest.replace(&size, &longer)).unwrap();
    refuse("sizes that do not add up");
    let (short, _) = manifest.trim_end().rsplit_once('\n').unwrap();
    fs::write(&object, format!("{short}\n")).unwrap();
    refuse("a missing last chunk");
    restore();
    // Another file with the same prefix must not inherit a damaged chunk.
    let mut longer = bytes.clone();
    longer.extend(noise(2, MIB));
    fs::write(one, &good[one][1..]).unwrap();
    let error = f.install(&longer, &public()).err().unwrap();
    assert_eq!(error.0, StatusCode::BAD_GATEWAY);
    assert_eq!(f.with_extension("manifest").len(), 1);
    assert_eq!(fs::read(one).unwrap(), good[one][1..]);
    restore();
    assert!(ok(f.read(&digest, "u")).is_some());
    assert_eq!(ok(f.read(&digest, "u")).unwrap(), bytes);
}

#[test]
fn unknown_versions_refuse_without_changing_any_file() {
    let f = Fixture::new();
    let digest = ok(f.install(b"bytes", &public()));
    let store = f.store();
    let refuse = |what: &str, status: StatusCode| {
        let files = f.files();
        assert_eq!(f.read(&digest, "u").expect_err(what).0, status, "{what}");
        // The first install of a process reads every manifest.
        f.transfers.stores.lock().clear();
        let install = f.install(b"others", &public());
        assert_eq!(install.expect_err(what).0, status, "{what}");
        assert_eq!(f.files(), files, "{what}");
    };
    let marker = store.join("FORMAT");
    let good = fs::read(&marker).unwrap();
    assert_eq!(good, b"sparkles-source-store 2\n");
    for text in [
        "sparkles-source-store 1\n",
        "sparkles-source-store 3\n",
        "sparkles-source-store 02\n",
        "sparkles-source-store 2",
        "",
    ] {
        fs::write(&marker, text).unwrap();
        refuse(text, StatusCode::SERVICE_UNAVAILABLE);
    }
    fs::write(&marker, "sparkles-source-store 1\n").unwrap();
    let message = f.read(&digest, "u").err().unwrap().1.to_string();
    assert!(message.contains("format 1") && message.contains("move .source-store"));
    fs::remove_file(&marker).unwrap();
    refuse("no marker", StatusCode::SERVICE_UNAVAILABLE);
    fs::write(&marker, good).unwrap();

    let id = store.join("ID");
    let good = fs::read(&id).unwrap();
    fs::write(&id, &good[..15]).unwrap();
    refuse("short id", StatusCode::SERVICE_UNAVAILABLE);
    fs::remove_file(&id).unwrap();
    refuse("no id", StatusCode::SERVICE_UNAVAILABLE);
    fs::write(&id, good).unwrap();

    let object = f.object(&digest);
    let good = fs::read_to_string(&object).unwrap();
    for (from, to) in [
        ("fastcdc-2016-64k/1", "fastcdc-2016-64k/2"),
        ("wire", "decoded"),
        (r#""format":1"#, r#""format":2"#),
        (r#""format":1"#, r#""later":0,"format":1"#),
    ] {
        fs::write(&object, good.replace(from, to)).unwrap();
        refuse(to, StatusCode::BAD_GATEWAY);
    }
    fs::write(&object, good).unwrap();
    assert!(ok(f.read(&digest, "u")).is_some());
}

#[test]
fn an_object_is_read_only_through_the_urls_that_fetched_it() {
    let f = Fixture::new();
    let bytes = b"restricted bytes";
    let digest = ok(f.install(bytes, &bound("s3://bucket/a")));
    assert!(ok(f.read(&digest, "s3://bucket/a")).is_some());
    assert!(ok(f.read(&digest, "https://example.org/alias")).is_none());
    // Another credentialed URL that served the bytes itself is bound beside the first.
    ok(f.install(bytes, &bound("https://example.org/b")));
    assert!(ok(f.read(&digest, "https://example.org/b")).is_some());
    assert!(ok(f.read(&digest, "s3://bucket/a")).is_some());
    assert!(ok(f.read(&digest, "https://example.org/alias")).is_none());
    assert_eq!(f.with_extension("manifest").len(), 1);

    let access = f.object(&digest).with_extension("access");
    // A newer record is left alone, and a missing or damaged one grants nothing.
    let newer = br#"{"format":2,"public":true}"#;
    fs::write(&access, newer).unwrap();
    assert!(ok(f.read(&digest, "s3://bucket/a")).is_none());
    ok(f.install(bytes, &public()));
    assert_eq!(fs::read(&access).unwrap(), newer);
    fs::write(&access, b"{").unwrap();
    assert!(ok(f.read(&digest, "s3://bucket/a")).is_none());
    fs::remove_file(&access).unwrap();
    assert!(ok(f.read(&digest, "s3://bucket/a")).is_none());
    ok(f.install(bytes, &public()));
    assert!(ok(f.read(&digest, "anything")).is_some());

    // The record keeps the newest bindings.
    let digest = ok(f.install(b"many", &bound("0")));
    for i in 1..=256 {
        ok(f.install(b"many", &bound(&i.to_string())));
    }
    assert!(ok(f.read(&digest, "0")).is_none());
    assert!(ok(f.read(&digest, "1")).is_some());
    assert!(ok(f.read(&digest, "256")).is_some());
}

#[test]
fn archives_cost_little_and_memory_stays_bounded() {
    let mut f = Fixture::new();
    let bytes = noise(9, 40 * MIB);
    let digest = ok(f.install(&bytes, &public()));
    assert!(f.used() < bytes.len() as u64 * 101 / 100);
    // The store total that installs keep in memory equals the bytes on disk.
    assert_eq!(f.transfers.stores.lock()[&f.store()], f.used());
    assert_eq!(ok(f.read(&digest, "u")).unwrap(), bytes);
    assert!(f.meter.reserve(4 << 20).is_ok());
    let files = f.files();
    f.meter = Meter::new(1 << 20);
    for error in [
        f.read(&digest, "u").err().unwrap(),
        f.install(b"another", &public()).err().unwrap(),
    ] {
        assert_eq!(error.0, StatusCode::SERVICE_UNAVAILABLE);
    }
    assert!(f.meter.reserve(1 << 20).is_ok());
    assert_eq!(f.files(), files);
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
fn import_roots_stay_apart_from_the_servers_directories() {
    use clap::Parser;
    #[derive(Parser)]
    struct Args {
        #[command(flatten)]
        source: SourceConfig,
    }
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let data = base.join("data");
    let imports = base.join("imports");
    let nested = data.join("imports");
    for dir in [&imports, &nested] {
        fs::create_dir_all(dir).unwrap();
    }
    let parse = |root: &Path| {
        Args::try_parse_from(["serve", "--source-file-root", root.to_str().unwrap()])
            .ok()
            .map(|args| args.source)
    };
    assert!(parse(Path::new("/")).is_none());
    let config = parse(&imports).unwrap();
    assert!(config.check_roots([data.as_path()]).is_ok());
    // A dataset directory that does not exist yet counts as well.
    assert!(config.check_roots([imports.join("db").as_path()]).is_err());
    for root in [&base, &data, &nested] {
        let config = parse(root).unwrap();
        assert!(config.check_roots([data.as_path()]).is_err(), "{root:?}");
    }
    let file = Location::File(imports.join("db/secret"));
    assert!(file.outside([data.as_path()]).is_ok());
    assert!(file.outside([imports.join("db").as_path()]).is_err());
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

// ------------------------------------------------------------------ transfers ------

/// One transfer of `bytes` into the partial directory of a fresh data directory.
struct Download {
    dir: tempfile::TempDir,
    transfers: Transfers,
    digest: String,
    grant: Grant,
    meter: Meter,
    limits: crate::state::Limits,
}

impl Download {
    fn new(bytes: &[u8]) -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            transfers: Transfers::default(),
            digest: recipe::hash(bytes),
            grant: public(),
            meter: Meter::new(4 << 20),
            limits: Default::default(),
        }
    }

    fn partial(&self) -> Partial<'_> {
        ok(Partial::open(
            &self.transfers,
            self.dir.path(),
            &self.digest,
            &self.grant,
            DOWNLOAD_LIMIT,
            &WriteOptions::default(),
        ))
    }

    /// Returns the outcome and the prefix that the next attempt starts from.
    async fn run(&self, remote: &Remote) -> (ApiResult<()>, Vec<u8>) {
        let (result, prefix) = self.transfer(remote).await;
        (result.map_err(|e| e.error), prefix)
    }

    async fn transfer(&self, remote: &Remote) -> (Result<(), Failed>, Vec<u8>) {
        let opts = WriteOptions {
            deadline: Some(Instant::now() + Duration::from_secs(20)),
            ..Default::default()
        };
        let mut ctx = context(self.dir.path(), &self.meter, &opts, &self.limits);
        let mut partial = self.partial();
        let result = remote
            .download(&mut partial, &mut ctx, &self.digest)
            .await
            .and_then(|()| ctx.verify(&self.digest).map_err(Failed::from));
        (result, fs::read(&partial.path).unwrap())
    }
}

async fn request(listener: &tokio::net::TcpListener) -> (tokio::net::TcpStream, String) {
    'connection: loop {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            // A client that restarts abandons the connections of its other ranges.
            let Ok(byte) = socket.read_u8().await else {
                continue 'connection;
            };
            header.push(byte);
        }
        let header = String::from_utf8(header).unwrap().to_ascii_lowercase();
        return (socket, header);
    }
}

/// The requested range, with an exclusive end.
fn requested(header: &str, total: usize) -> Option<(usize, usize)> {
    let range = header.split("range: bytes=").nth(1)?.lines().next()?;
    let (start, end) = range.split_once('-')?;
    let end = end.parse::<usize>().map_or(total, |n| n + 1);
    Some((start.parse().ok()?, end))
}

async fn reply(socket: &mut tokio::net::TcpStream, status: &str, headers: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
        body.len()
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    // The client may already have what it wants from this response.
    let _ = socket.write_all(body).await;
}

/// Answer with the requested part of `bytes`.
async fn serve(socket: &mut tokio::net::TcpStream, header: &str, etag: &str, bytes: &[u8]) {
    let headers = format!("Accept-Ranges: bytes\r\nETag: \"{etag}\"\r\n");
    let stale = header
        .split("if-range: ")
        .nth(1)
        .is_some_and(|v| !v.starts_with(&format!("\"{etag}\"")));
    match requested(header, bytes.len()).filter(|_| !stale) {
        None => reply(socket, "200 OK", &headers, bytes).await,
        Some((start, end)) => {
            let headers = format!(
                "{headers}Content-Range: bytes {start}-{}/{}\r\n",
                end - 1,
                bytes.len()
            );
            reply(socket, "206 Partial Content", &headers, &bytes[start..end]).await;
        }
    }
}

async fn origin(path: &str) -> (tokio::net::TcpListener, Remote) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}{path}", listener.local_addr().unwrap());
    let policy = OutboundPolicy {
        allow_private: true,
        ..Default::default()
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let remote = ok(Remote::new(Location::Http, &policy, &url, None, deadline));
    (listener, remote)
}

#[tokio::test]
async fn parallel_ranges_keep_the_contiguous_prefix_and_resume_after_reopen() {
    let n = PART as usize;
    let bytes = noise(1, 3 * n);
    let (listener, remote) = origin("/data.nt").await;
    let body = bytes.clone();
    let server = tokio::spawn(async move {
        let (mut first, header) = request(&listener).await;
        serve(&mut first, &header, "v1", &body).await;
        drop(first);
        // Neither range receives a response until both requests have arrived.
        let mut pair = [request(&listener).await, request(&listener).await];
        pair.sort_by_key(|(_, h)| requested(h, 3 * n));
        assert_eq!(requested(&pair[0].1, 3 * n), Some((n, 2 * n)));
        assert_eq!(requested(&pair[1].1, 3 * n), Some((2 * n, 3 * n)));
        assert!(pair[0].1.contains("if-range: \"v1\"\r\n"));
        let [(mut a, header), (mut b, _)] = pair;
        serve(&mut a, &header, "v1", &body).await;
        reply(&mut b, "400 Bad Request", "", b"").await;
        let (mut socket, header) = request(&listener).await;
        assert!(header.contains(&format!("range: bytes={}-\r\n", 2 * n)));
        serve(&mut socket, &header, "v1", &body).await;
    });
    let d = Download::new(&bytes);
    let (result, prefix) = d.run(&remote).await;
    assert!(result.is_err());
    assert_eq!(prefix, bytes[..2 * n]);
    let (result, whole) = d.run(&remote).await;
    ok(result);
    assert_eq!(whole, bytes);
    assert!(d.meter.reserve(4 << 20).is_ok());
    server.await.unwrap();
}

#[tokio::test]
async fn one_redirect_serves_a_whole_transfer_until_its_target_expires() {
    let n = PART as usize;
    let bytes = noise(2, 5 * n);
    let (listener, remote) = origin("/purl").await;
    let body = bytes.clone();
    let server = tokio::spawn(async move {
        let mut purls = 0;
        let mut served = BTreeSet::new();
        while served.len() < 5 {
            let (mut socket, header) = request(&listener).await;
            if header.starts_with("get /purl ") {
                purls += 1;
                let to = format!("Location: /signed-{purls}\r\n");
                reply(&mut socket, "302 Found", &to, b"").await;
                continue;
            }
            let (start, _) = requested(&header, 5 * n).unwrap_or_default();
            // The first signed URL stops working after the third block.
            if header.starts_with("get /signed-1 ") && start >= 3 * n {
                reply(&mut socket, "403 Forbidden", "", b"").await;
                continue;
            }
            served.insert(start);
            serve(&mut socket, &header, "same", &body).await;
        }
        purls
    });
    let d = Download::new(&bytes);
    let (result, whole) = d.run(&remote).await;
    ok(result);
    assert_eq!(whole, bytes);
    assert_eq!(server.await.unwrap(), 2);
}

#[tokio::test]
async fn a_change_between_ranges_restarts_once() {
    let n = PART as usize;
    let old = noise(3, 3 * n);
    let new = noise(4, 3 * n);
    // `flips` is how often the origin replaces its file while ranges are fetched.
    for flips in [1, 2] {
        let (listener, remote) = origin("/data.nt").await;
        let bodies = [old.clone(), new.clone()];
        let server = tokio::spawn(async move {
            let mut full = 0;
            loop {
                let (mut socket, header) = request(&listener).await;
                if requested(&header, 0).is_none() {
                    full += 1;
                }
                let first = header.contains("if-range") && full <= flips;
                let version = if first { full } else { full - 1 };
                let body = &bodies[version.min(1)];
                serve(&mut socket, &header, &version.to_string(), body).await;
            }
        });
        let d = Download::new(&new);
        let (result, prefix) = d.run(&remote).await;
        if flips == 1 {
            ok(result);
            assert_eq!(prefix, new);
        } else {
            assert_eq!(result.err().unwrap().0, StatusCode::BAD_GATEWAY);
            assert!(prefix.is_empty());
        }
        server.abort();
    }
}

#[tokio::test]
async fn transient_statuses_are_retried_without_losing_the_prefix() {
    let n = PART as usize;
    let bytes = noise(5, 3 * n);
    let (listener, remote) = origin("/data.nt").await;
    let body = bytes.clone();
    let server = tokio::spawn(async move {
        // The first request and the last range are each refused once.
        let mut refused = [false; 2];
        let mut full = 0;
        let mut served = BTreeSet::new();
        while served.len() < 3 {
            let (mut socket, header) = request(&listener).await;
            let start = requested(&header, 3 * n).map(|r| r.0);
            full += usize::from(start.is_none());
            let refuse = match start {
                None => !std::mem::replace(&mut refused[0], true),
                Some(s) => s == 2 * n && !std::mem::replace(&mut refused[1], true),
            };
            if refuse {
                let after = "Retry-After: 0\r\n";
                reply(&mut socket, "503 Service Unavailable", after, b"").await;
                continue;
            }
            served.insert(start.unwrap_or(0));
            serve(&mut socket, &header, "v", &body).await;
        }
        (refused, full)
    });
    let d = Download::new(&bytes);
    let (result, whole) = d.run(&remote).await;
    ok(result);
    assert_eq!(whole, bytes);
    // The refused range did not send the transfer back to the start.
    assert_eq!(server.await.unwrap(), ([true; 2], 2));

    // A pause longer than the loader accepts ends the load and keeps the prefix.
    let (listener, remote) = origin("/data.nt").await;
    let body = bytes.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, header) = request(&listener).await;
            if requested(&header, 3 * n).is_some_and(|r| r.0 >= 2 * n) {
                let after = "Retry-After: 3600\r\n";
                reply(&mut socket, "429 Too Many Requests", after, b"").await;
            } else {
                serve(&mut socket, &header, "v", &body).await;
            }
        }
    });
    let d = Download::new(&bytes);
    let (result, prefix) = d.transfer(&remote).await;
    let failed = result.err().unwrap();
    assert_eq!(failed.retry_after, Some(Duration::from_secs(3600)));
    assert_eq!(prefix, bytes[..2 * n]);
    server.abort();

    // The first request keeps the pause as well, also when the retries end it.
    for (after, requests) in [(3600, 1), (0, 3)] {
        let (listener, remote) = origin("/data.nt").await;
        let server = tokio::spawn(async move {
            for _ in 0..requests {
                let (mut socket, _) = request(&listener).await;
                let after = format!("Retry-After: {after}\r\n");
                reply(&mut socket, "503 Service Unavailable", &after, b"").await;
            }
        });
        let (result, _) = Download::new(&bytes).transfer(&remote).await;
        let failed = result.err().unwrap();
        assert_eq!(failed.retry_after, Some(Duration::from_secs(after)));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn an_encoded_body_is_refused_by_name() {
    let (listener, remote) = origin("/data.nt").await;
    let server = tokio::spawn(async move {
        let (mut socket, _) = request(&listener).await;
        reply(&mut socket, "200 OK", "Content-Encoding: gzip\r\n", b"xx").await;
    });
    let (result, prefix) = Download::new(b"x").run(&remote).await;
    let message = result.err().unwrap().1.to_string();
    assert!(message.contains("Content-Encoding"), "{message}");
    assert!(prefix.is_empty());
    server.await.unwrap();
}

#[tokio::test]
async fn ignored_ranges_restart_without_double_charging_the_upload_limit() {
    let size = PART as usize + 1;
    let bytes = noise(6, size);
    let (listener, remote) = origin("/data.nt").await;
    let body = bytes.clone();
    let server = tokio::spawn(async move {
        for attempt in 0..3 {
            let (mut socket, header) = request(&listener).await;
            assert_eq!(header.contains("range: bytes="), attempt == 1);
            let sent = if attempt == 1 { &body[..0] } else { &body[..] };
            let head = format!(
                "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n"
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            let _ = socket.write_all(sent).await;
        }
    });
    let mut d = Download::new(&bytes);
    d.limits.max_upload_bytes = Some(size as u64);
    let (result, whole) = d.run(&remote).await;
    ok(result);
    assert_eq!(whole, bytes);
    server.await.unwrap();
}

#[tokio::test]
async fn a_zeroed_tail_resumes_from_the_last_boundary() {
    let n = PART as usize;
    let bytes = noise(7, 2 * n + 100);
    let (listener, remote) = origin("/data.nt").await;
    let body = bytes.clone();
    let server = tokio::spawn(async move {
        let (mut socket, header) = request(&listener).await;
        assert!(
            header.contains(&format!("range: bytes={n}-\r\n")),
            "{header}"
        );
        // Without Accept-Ranges this still is a validated suffix.
        serve(&mut socket, &header, "v", &body).await;
        while let Ok((mut socket, header)) =
            tokio::time::timeout(Duration::from_secs(1), request(&listener)).await
        {
            serve(&mut socket, &header, "v", &body).await;
        }
    });
    let mut d = Download::new(&bytes);
    // Discarded bytes must not count against the upload limit either.
    d.limits.max_upload_bytes = Some(bytes.len() as u64);
    let mut saved = bytes[..n].to_vec();
    saved.resize(2 * n - 5, 0);
    fs::write(&d.partial().path, saved).unwrap();
    let (result, whole) = d.run(&remote).await;
    ok(result);
    assert_eq!(whole, bytes);
    server.await.unwrap();
    // A saved whole file needs no origin.
    ok(d.run(&remote).await.0);
}

#[tokio::test]
async fn a_prefix_never_changes_its_access_class() {
    let bytes = noise(11, 3 * PART as usize);
    let mut d = Download::new(&bytes);
    let class = |public| Grant {
        public,
        ..bound("source")
    };
    for saved in [false, true] {
        // A crash left the whole verified file, which its own class could install as it is.
        d.grant = class(saved);
        fs::write(&d.partial().path, &bytes).unwrap();
        let whole = d.partial().path.clone();
        d.grant = class(!saved);
        let (listener, remote) = origin("/data.nt").await;
        let server = tokio::spawn(async move {
            let (mut socket, header) = request(&listener).await;
            assert!(!header.contains("range: "), "{header}");
            reply(&mut socket, "401 Unauthorized", "", b"").await;
        });
        let (result, prefix) = d.run(&remote).await;
        assert_eq!(result.err().unwrap().0, StatusCode::BAD_GATEWAY);
        assert!(prefix.is_empty());
        server.await.unwrap();
        assert_eq!(fs::read(&whole).unwrap(), bytes);
        fs::remove_file(whole).unwrap();
    }
}

#[cfg(feature = "backup")]
mod s3 {
    use super::*;
    use sparkles_backup::object_store::{
        self, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
        ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory,
        path::Path as Key,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn remote(store: Arc<dyn ObjectStore>) -> Remote {
        Remote::S3 {
            store,
            key: Key::from("folder/data.nt"),
        }
    }

    async fn put(store: &InMemory, bytes: &[u8]) {
        let key = Key::from("folder/data.nt");
        store.put(&key, bytes.to_vec().into()).await.unwrap();
    }

    #[tokio::test]
    async fn ranges_resume_under_admission() {
        let store = Arc::new(InMemory::new());
        let bytes = noise(8, 2_000_000);
        put(&store, &bytes).await;
        let remote = remote(store);
        let mut d = Download::new(&bytes);
        let n = PART as usize;
        fs::write(&d.partial().path, &bytes[..n + 100]).unwrap();
        d.meter = Meter::new(128 << 10);
        let (result, prefix) = d.run(&remote).await;
        assert_eq!(result.err().unwrap().0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(prefix, bytes[..n]);
        assert!(d.meter.reserve(128 << 10).is_ok());
        d.meter = Meter::new(4 << 20);
        let (result, whole) = d.run(&remote).await;
        ok(result);
        assert_eq!(whole, bytes);
        assert!(d.meter.reserve(4 << 20).is_ok());
    }

    #[tokio::test]
    async fn a_replaced_object_has_other_validators_and_never_continues_the_old_one() {
        let store = Arc::new(InMemory::new());
        let (old, new) = (noise(14, 300_000), noise(15, 300_000));
        put(&store, &old).await;
        let remote = remote(store.clone());
        let before = ok(remote.validators().await);
        assert!(before.etag.is_some());
        assert_eq!(before.byte_size, Some(old.len() as u64));
        assert_eq!(ok(remote.validators().await), before);
        put(&store, &new).await;
        let after = ok(remote.validators().await);
        assert_ne!(after, before);

        // a transfer that was started for the old object refuses the new one
        let dir = tempfile::tempdir().unwrap();
        let (meter, opts) = (Meter::new(4 << 20), WriteOptions::default());
        let limits = crate::state::Limits::default();
        let transfers = Transfers::default();
        let run = async |tag: &Option<String>| {
            let mut ctx = context(dir.path(), &meter, &opts, &limits);
            ctx.tag = tag.clone();
            let key = "b".repeat(64);
            let mut partial =
                Partial::open(&transfers, dir.path(), &key, &public(), 1 << 30, &opts)?;
            let done = remote.download(&mut partial, &mut ctx, &key).await;
            done.map_err(|e| e.error)?;
            ApiResult::Ok(ctx.digest.finalize())
        };
        assert!(run(&before.etag).await.is_err());
        assert_eq!(ok(run(&after.etag).await), Sha256::digest(&new));
    }

    #[tokio::test]
    async fn an_encoded_object_is_refused_by_name() {
        use object_store::{Attribute, Attributes};
        // One object fits a single request, and the other is read in ranges.
        for len in [100, 3 * PART as usize] {
            let bytes = noise(12, len);
            for (coding, accepted) in [("gzip", false), ("Identity", true)] {
                let store = Arc::new(InMemory::new());
                let mut attributes = Attributes::new();
                attributes.insert(Attribute::ContentEncoding, coding.into());
                store
                    .put_opts(
                        &Key::from("folder/data.nt"),
                        bytes.clone().into(),
                        PutOptions::from(attributes),
                    )
                    .await
                    .unwrap();
                let (result, prefix) = Download::new(&bytes).run(&remote(store)).await;
                if accepted {
                    ok(result);
                    assert_eq!(prefix, bytes);
                } else {
                    let message = result.err().unwrap().1.to_string();
                    assert!(message.contains("Content-Encoding"), "{message}");
                    assert!(prefix.is_empty());
                }
            }
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Fault {
        Broken,
        Ignored,
        Unsupported,
        Changed,
    }

    /// Fails ranged reads past the first block, `left` times.
    #[derive(Debug)]
    struct Faulty {
        inner: InMemory,
        fault: Fault,
        left: AtomicUsize,
        whole: AtomicUsize,
    }

    impl std::fmt::Display for Faulty {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("faulty")
        }
    }

    type BoxFuture<'a, T> = futures_util::future::BoxFuture<'a, object_store::Result<T>>;
    type BoxStream<T> = futures_util::stream::BoxStream<'static, object_store::Result<T>>;

    // The trait's `async_trait` signatures, written out to need no macro here.
    impl ObjectStore for Faulty {
        fn put_opts<'a, 'b, 'c>(
            &'a self,
            location: &'b Key,
            payload: PutPayload,
            options: PutOptions,
        ) -> BoxFuture<'c, PutResult>
        where
            'a: 'c,
            'b: 'c,
        {
            self.inner.put_opts(location, payload, options)
        }

        fn put_multipart_opts<'a, 'b, 'c>(
            &'a self,
            location: &'b Key,
            options: PutMultipartOptions,
        ) -> BoxFuture<'c, Box<dyn MultipartUpload>>
        where
            'a: 'c,
            'b: 'c,
        {
            self.inner.put_multipart_opts(location, options)
        }

        fn get_opts<'a, 'b, 'c>(
            &'a self,
            location: &'b Key,
            options: GetOptions,
        ) -> BoxFuture<'c, GetResult>
        where
            'a: 'c,
            'b: 'c,
        {
            Box::pin(async move {
                let later = match &options.range {
                    Some(object_store::GetRange::Bounded(r)) => r.start >= PART,
                    _ => {
                        if !options.head {
                            self.whole.fetch_add(1, Ordering::SeqCst);
                        }
                        false
                    }
                };
                let fail = later
                    && self
                        .left
                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                        .is_ok();
                let generic = |message: &str| object_store::Error::Generic {
                    store: "faulty",
                    source: message.to_owned().into(),
                };
                if fail {
                    return Err(match self.fault {
                        Fault::Broken => generic("connection reset"),
                        Fault::Ignored => {
                            generic("Received non-partial response when range requested")
                        }
                        Fault::Unsupported => object_store::Error::NotSupported {
                            source: "ranges".into(),
                        },
                        Fault::Changed => object_store::Error::Precondition {
                            path: location.to_string(),
                            source: "etag".into(),
                        },
                    });
                }
                self.inner.get_opts(location, options).await
            })
        }

        fn delete_stream(&self, locations: BoxStream<Key>) -> BoxStream<Key> {
            self.inner.delete_stream(locations)
        }

        fn list(&self, prefix: Option<&Key>) -> BoxStream<ObjectMeta> {
            self.inner.list(prefix)
        }

        fn list_with_delimiter<'a, 'b, 'c>(
            &'a self,
            prefix: Option<&'b Key>,
        ) -> BoxFuture<'c, ListResult>
        where
            'a: 'c,
            'b: 'c,
        {
            self.inner.list_with_delimiter(prefix)
        }

        fn copy_opts<'a, 'b, 'd, 'c>(
            &'a self,
            from: &'b Key,
            to: &'d Key,
            options: object_store::CopyOptions,
        ) -> BoxFuture<'c, ()>
        where
            'a: 'c,
            'b: 'c,
            'd: 'c,
        {
            self.inner.copy_opts(from, to, options)
        }
    }

    #[tokio::test]
    async fn only_a_store_without_ranges_costs_the_saved_prefix() {
        let n = PART as usize;
        let bytes = noise(10, 3 * n);
        for (fault, left, succeeds, whole) in [
            // One failed range is retried in place.
            (Fault::Broken, 1, true, 0),
            // A store that stays down ends the load with its prefix.
            (Fault::Broken, 100, false, 0),
            (Fault::Ignored, 100, true, 1),
            (Fault::Unsupported, 100, true, 1),
            (Fault::Changed, 1, true, 0),
            (Fault::Changed, 100, false, 0),
        ] {
            let inner = InMemory::new();
            put(&inner, &bytes).await;
            let store = Arc::new(Faulty {
                inner,
                fault,
                left: AtomicUsize::new(left),
                whole: AtomicUsize::new(0),
            });
            let d = Download::new(&bytes);
            let (result, prefix) = d.run(&remote(store.clone())).await;
            assert_eq!(result.is_ok(), succeeds, "{fault:?} {left}");
            assert_eq!(
                store.whole.load(Ordering::SeqCst),
                whole,
                "{fault:?} {left}"
            );
            match (succeeds, fault) {
                (true, _) => assert_eq!(prefix, bytes),
                (false, Fault::Broken) => assert_eq!(prefix, bytes[..n]),
                (false, _) => assert!(prefix.is_empty()),
            }
        }
    }
}

#[test]
fn partial_quota_evicts_only_inactive_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    let transfers = Transfers::default();
    let opts = WriteOptions::default();
    let open = |url| {
        ok(Partial::open(
            &transfers,
            dir.path(),
            &"0".repeat(64),
            &bound(url),
            10,
            &opts,
        ))
    };
    let old = open("old");
    fs::write(&old.path, [0; 8]).unwrap();
    let idle = old.path.clone();
    drop(old);
    let mut active = open("active");
    ok(active.reserve(8, &opts));
    active.file.write_all(&[1; 8]).unwrap();
    assert!(!idle.exists());
    // Another transfer's bytes count and stay, even before they are written.
    let mut second = open("second");
    let refused = |r: ApiResult<()>| r.err().unwrap().0 == StatusCode::INSUFFICIENT_STORAGE;
    assert!(refused(second.reserve(3, &opts)));
    assert!(refused(active.reserve(3, &opts)));
    assert_eq!(fs::read(&active.path).unwrap(), [1; 8]);

    // One owner per distribution, and a waiter obeys its deadline.
    let soon = WriteOptions {
        deadline: Some(Instant::now() + Duration::from_millis(50)),
        ..Default::default()
    };
    let waiting = Partial::open(
        &transfers,
        dir.path(),
        &"0".repeat(64),
        &bound("active"),
        10,
        &soon,
    );
    assert_eq!(waiting.err().unwrap().0, StatusCode::REQUEST_TIMEOUT);
    let path = active.path.clone();
    drop(active);
    assert_eq!(open("active").path, path);
}

#[test]
fn a_reopened_prefix_counts_from_the_moment_it_is_active() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let transfers = Transfers::default();
    let opts = WriteOptions::default();
    let open = |url| {
        ok(Partial::open(
            &transfers,
            dir.path(),
            &"0".repeat(64),
            &bound(url),
            10,
            &opts,
        ))
    };
    let saved = open("saved");
    let path = saved.path.clone();
    fs::write(&path, [1; 8]).unwrap();
    drop(saved);
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let observer = scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                // A grant that runs now would skip the file and count this value.
                let counted = transfers.active.lock().get(&path).copied();
                assert!(counted.is_none_or(|n| n == 8), "{counted:?}");
            }
        });
        for _ in 0..200 {
            drop(open("saved"));
        }
        done.store(true, Ordering::Relaxed);
        observer.join().unwrap();
    });
    let _saved = open("saved");
    let refused = open("other").reserve(3, &opts).err().unwrap();
    assert_eq!(refused.0, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(fs::read(&path).unwrap(), [1; 8]);
}

/// Every figure is checked against the files on disk.
#[test]
fn the_totals_equal_the_disk_and_a_shared_object_changes_no_other_size() {
    let mut f = Fixture::new();
    let opts = WriteOptions::default();
    let first = noise(1, 24 * MIB);
    let mut second = first.clone();
    second.extend(noise(2, 6 * MIB));
    let measure = |f: &Fixture, digest: &str, url: &str| {
        let wanted = [(digest.to_owned(), [recipe::hash(url.as_bytes())].into())].into();
        let cache = ok(Cache::existing(f.dir.path())).unwrap();
        ok(cache.measure(&wanted, &opts)).get(digest).copied()
    };
    let totals = |f: &Fixture, pins: &[&String]| {
        let pins = pins.iter().map(|p| (*p).clone()).collect();
        let cache = ok(Cache::existing(f.dir.path())).unwrap();
        ok(cache.totals(&pins, &f.meter, &opts))
    };
    assert!(ok(Cache::existing(f.dir.path())).is_none());
    assert!(!f.store().exists(), "a reader created the store");

    let a = ok(f.install(&first, &bound("a")));
    let alone = totals(&f, &[]);
    assert_eq!(alone.stored_bytes, f.used());
    assert_eq!(alone.saved_bytes, 0);
    assert_eq!(alone.logical_bytes, first.len() as u64);
    let size = measure(&f, &a, "a").unwrap();
    assert_eq!(size.logical, first.len() as u64);
    assert_eq!(size.stored, alone.chunk_bytes);
    assert!(measure(&f, &a, "b").is_none(), "the URL never fetched it");

    let b = ok(f.install(&second, &bound("b")));
    assert_eq!(measure(&f, &a, "a"), Some(size));
    let both = totals(&f, &[]);
    assert_eq!(both.stored_bytes, f.used());
    assert_eq!(both.chunks, f.chunks() as u64);
    let sum = size.stored + measure(&f, &b, "b").unwrap().stored;
    assert_eq!(both.saved_bytes, sum - both.chunk_bytes);
    assert!(both.saved_bytes > 0);
    assert_eq!((both.pinned_bytes, both.reclaimable_bytes), (0, f.used()));

    // Pinned objects count a shared chunk once.
    let manifest = |d: &str| fs::metadata(f.object(d)).unwrap().len();
    let one = totals(&f, &[&a]);
    assert_eq!(one.pinned_bytes, size.stored + manifest(&a));
    assert_eq!(one.reclaimable_bytes, f.used() - one.pinned_bytes);
    let pinned = totals(&f, &[&a, &b]);
    assert_eq!(pinned.pinned_objects, 2);
    assert_eq!(
        (pinned.pinned_bytes, pinned.reclaimable_bytes),
        (f.used(), 0)
    );

    f.restart();
    assert_eq!(totals(&f, &[&a, &b]), pinned);
    assert_eq!(measure(&f, &a, "a"), Some(size));
    // A damaged object has no size, and the others keep theirs.
    let object = f.object(&b);
    let text = fs::read_to_string(&object).unwrap();
    fs::write(&object, format!("{text}trailing\n")).unwrap();
    assert!(measure(&f, &b, "b").is_none());
    assert_eq!(measure(&f, &a, "a"), Some(size));
}

#[test]
fn chunks_that_a_crash_left_count_as_stored_and_not_as_savings() {
    let mut f = Fixture::new();
    let first = noise(1, 4 * MIB);
    let mut second = first.clone();
    second.extend(noise(2, MIB));
    ok(f.install(&first, &public()));
    ok(f.install(&second, &public()));
    let totals = |f: &Fixture| {
        let cache = ok(Cache::existing(f.dir.path())).unwrap();
        ok(cache.totals(&BTreeSet::new(), &f.meter, &WriteOptions::default()))
    };
    let before = totals(&f);
    assert!(before.saved_bytes > 0);
    f.crash("chunks-published", &noise(3, 6 * MIB));
    f.restart();
    let left = totals(&f);
    assert!(left.chunk_bytes > before.chunk_bytes);
    assert_eq!(left.stored_bytes, f.used());
    assert_eq!(left.saved_bytes, before.saved_bytes);
    // the next install sweeps them
    ok(f.install(&first, &public()));
    assert_eq!(totals(&f), before);
}

//! Images of a dataset and of its segment cache at each step of a transfer, a cold read
//! and a compaction that inherits receipts. An image is what a process that dies at that
//! step leaves behind, and every image must open, answer and finish its transfer.
use sparkles_core::{
    Result,
    check::{CheckOptions, check},
    index::Perm,
    sparql::update::update,
    store::{
        CompactOptions, PartialMode, Store, StoreOptions,
        tier::{SegmentBackend, SegmentTier},
    },
};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
};
use uuid::Uuid;

const BACKEND: Uuid = Uuid::from_u128(0x1764);
const CAPACITY: u64 = 1 << 20;

/// A namespace in a directory, so that it outlives the process that fills it. An object is
/// complete once its name exists, and a second create of a key keeps the first object.
struct Bucket {
    root: PathBuf,
    gets: AtomicUsize,
}

impl Bucket {
    fn open(root: &Path) -> Arc<Self> {
        fs::create_dir_all(root).unwrap();
        Arc::new(Self {
            root: root.to_owned(),
            gets: AtomicUsize::new(0),
        })
    }

    fn path(&self, key: &str) -> PathBuf {
        self.root.join(key.replace('/', "_"))
    }
}

impl SegmentBackend for Bucket {
    fn id(&self) -> Uuid {
        BACKEND
    }

    fn create(&self, key: &str, len: u64, body: &mut dyn Read) -> Result<String> {
        let mut bytes = Vec::new();
        body.read_to_end(&mut bytes)?;
        assert_eq!(bytes.len() as u64, len);
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        file.write_all(&bytes)?;
        match file.persist_noclobber(self.path(key)) {
            Ok(_) => (),
            Err(e) if e.error.kind() == ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.error.into()),
        }
        Ok("1".into())
    }

    fn get(&self, key: &str, version: &str) -> Result<Box<dyn Read + Send>> {
        assert_eq!(version, "1");
        self.gets.fetch_add(1, SeqCst);
        Ok(Box::new(fs::File::open(self.path(key))?))
    }
}

fn opts(tier: &Arc<SegmentTier>) -> StoreOptions {
    StoreOptions {
        segment_tier: Some(tier.clone()),
        cache_bytes: 0,
        result_cache_bytes: 0,
        ..crate::flat_options()
    }
}

fn compact() -> CompactOptions {
    CompactOptions {
        format6: true,
        partial: Some(PartialMode::Always),
        ..Default::default()
    }
}

/// A dataset with a local `partitioned` base, whose transfers wait for the caller.
fn seed(root: &Path, tier: &Arc<SegmentTier>) -> Store {
    tier.defer_transfers();
    let store = Store::open(root, opts(tier)).unwrap();
    update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> <urn:o> . <urn:t> <urn:p> <urn:x> . GRAPH <urn:g> { <urn:s> <urn:q> <urn:x> } }",
        &Default::default(),
    )
    .unwrap();
    store.compact_with(&compact()).unwrap();
    let status = store.tier_status().unwrap();
    assert_eq!(status.blocker, None);
    assert_eq!((status.tiered_ranges, status.pending_ranges), (0, 6));
    assert!(status.pending_bytes > 0);
    store
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Open what a crash left and finish the work. `quads` is the state every image holds.
fn recover(root: &Path, cache: &Path, bucket: &Path, quads: usize, what: &str) {
    let tier = SegmentTier::open(cache, Bucket::open(bucket), CAPACITY)
        .unwrap_or_else(|e| panic!("{what}: cache: {e}"));
    tier.defer_transfers();
    let store = Store::open(root, opts(&tier)).unwrap_or_else(|e| panic!("{what}: open: {e}"));
    let read = |step: &str| {
        for perm in Perm::ALL {
            let keys = store
                .snapshot()
                .scan_keys(perm, &[])
                .unwrap_or_else(|e| panic!("{what}: {step}: {}: {e}", perm.name()));
            assert_eq!(keys.len(), quads, "{what}: {step}: {}", perm.name());
        }
    };
    read("after the crash");
    let before = store.tier_status().unwrap();
    assert_eq!(before.tiered_ranges + before.pending_ranges, 6, "{what}");
    let moved = store
        .tier_current()
        .unwrap_or_else(|e| panic!("{what}: retry: {e}"));
    assert_eq!(moved as u64, before.pending_ranges, "{what}");
    let after = store.tier_status().unwrap();
    assert_eq!((after.tiered_ranges, after.pending_ranges), (6, 0));
    tier.evict().unwrap();
    read("after the retry");
    let report = check(root, &CheckOptions { quick: false }).unwrap();
    assert_eq!(report.errors, 0, "{what}: {}", report.to_text());
    let staged = |dir: &Path| {
        fs::read_dir(dir).unwrap().any(|f| {
            let name = f.unwrap().file_name();
            name.to_string_lossy().ends_with(".tmp")
        })
    };
    assert!(!staged(cache), "{what}: a partial download remains");
}

const TRANSFER: [&str; 4] = [
    "tier-before-publish",
    "tier-reader-raised",
    "tier-receipt-installed",
    "tier-data-unlinked",
];

#[test]
fn every_transfer_image_opens_and_finishes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let bucket = tmp.path().join("bucket");
    let tier =
        SegmentTier::open(&tmp.path().join("cache"), Bucket::open(&bucket), CAPACITY).unwrap();
    let store = seed(&root, &tier);
    let images = Arc::new(Mutex::new(Vec::new()));
    for name in TRANSFER {
        let (from, to, images) = (root.clone(), tmp.path().to_owned(), images.clone());
        store.set_failpoint(
            name,
            Some(Arc::new(move |_| {
                let mut images = images.lock().unwrap();
                let image = to.join(format!("image-{}-{name}", images.len()));
                copy_dir(&from, &image);
                images.push(image);
            })),
        );
    }
    assert_eq!(store.tier_current().unwrap(), 6);
    drop(store);
    let images = std::mem::take(&mut *images.lock().unwrap());
    assert_eq!(images.len(), 6 * TRANSFER.len());
    for image in images {
        let what = image.file_name().unwrap().to_string_lossy().into_owned();
        recover(&image, &image.with_extension("cache"), &bucket, 3, &what);
    }
}

#[test]
fn a_compaction_image_keeps_the_receipts_of_its_source() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let bucket = tmp.path().join("bucket");
    let tier =
        SegmentTier::open(&tmp.path().join("cache"), Bucket::open(&bucket), CAPACITY).unwrap();
    let store = seed(&root, &tier);
    assert_eq!(store.tier_current().unwrap(), 6);
    let images = Arc::new(Mutex::new(Vec::new()));
    {
        let (from, to, images) = (root.clone(), tmp.path().to_owned(), images.clone());
        store.set_failpoint(
            "tier-receipt-reused",
            Some(Arc::new(move |_| {
                let mut images = images.lock().unwrap();
                let image = to.join(format!("image-{}", images.len()));
                copy_dir(&from, &image);
                images.push(image);
            })),
        );
    }
    assert_eq!(store.compact_with(&compact()).unwrap().mode, "partial");
    drop(store);
    let images = std::mem::take(&mut *images.lock().unwrap());
    assert_eq!(images.len(), 6);
    for image in images {
        let what = image.file_name().unwrap().to_string_lossy().into_owned();
        recover(&image, &image.with_extension("cache"), &bucket, 3, &what);
    }
}

#[test]
fn a_cache_image_drops_a_partial_download_and_keeps_a_finished_one() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let cache = tmp.path().join("cache");
    let remote = Bucket::open(&tmp.path().join("bucket"));
    let tier = SegmentTier::open(&cache, remote.clone(), CAPACITY).unwrap();
    let store = seed(&root, &tier);
    assert_eq!(store.tier_current().unwrap(), 6);
    let image = |name: &str| tmp.path().join(name);
    for name in ["tier-cache-staged", "tier-cache-installed"] {
        let (from, to) = (cache.clone(), image(name));
        tier.set_failpoint(
            name,
            Arc::new(move || {
                if !to.exists() {
                    copy_dir(&from, &to);
                }
            }),
        );
    }
    let read = |store: &Store| store.snapshot().scan_keys(Perm::Pos, &[]).unwrap().len();
    assert_eq!(read(&store), 3);
    drop(store);
    for (name, downloads) in [("tier-cache-staged", 1), ("tier-cache-installed", 0)] {
        let tier = SegmentTier::open(&image(name), remote.clone(), CAPACITY).unwrap();
        assert!(
            fs::read_dir(image(name)).unwrap().all(|f| !f
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")),
            "{name}"
        );
        let store = Store::open(&root, opts(&tier)).unwrap();
        remote.gets.store(0, SeqCst);
        assert_eq!(read(&store), 3, "{name}");
        assert_eq!(remote.gets.load(SeqCst), downloads, "{name}");
    }
}

const CHILD: &str = "SPARKLES_TEST_TIER_CRASH";

/// The body of the process that [`a_killed_process_leaves_a_recoverable_transfer`] starts.
/// It does nothing in an ordinary run of the suite.
#[test]
fn tier_crash_child() {
    let Ok(point) = std::env::var(CHILD) else {
        return;
    };
    let (point, dir) = point.split_once(':').unwrap();
    let dir = Path::new(dir);
    let tier = SegmentTier::open(
        &dir.join("cache"),
        Bucket::open(&dir.join("bucket")),
        CAPACITY,
    )
    .unwrap();
    let store = Store::open(&dir.join("db"), opts(&tier)).unwrap();
    let point = TRANSFER.into_iter().find(|p| *p == point).unwrap();
    // The third range, so that the image holds finished and unfinished ones.
    let left = AtomicUsize::new(2);
    store.set_failpoint(
        point,
        Some(Arc::new(move |_| {
            if left.fetch_sub(1, SeqCst) == 0 {
                std::process::abort();
            }
        })),
    );
    let _ = store.tier_current();
    unreachable!("the transfer passed {point}");
}

#[test]
fn a_killed_process_leaves_a_recoverable_transfer() {
    for point in TRANSFER {
        let tmp = tempfile::tempdir().unwrap();
        let (root, cache, bucket) = (
            tmp.path().join("db"),
            tmp.path().join("cache"),
            tmp.path().join("bucket"),
        );
        {
            let tier = SegmentTier::open(&cache, Bucket::open(&bucket), CAPACITY).unwrap();
            drop(seed(&root, &tier));
        }
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tier_crash::tier_crash_child", "--nocapture"])
            .env(CHILD, format!("{point}:{}", tmp.path().display()))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{point}: {text}");
        assert!(!text.contains("the transfer passed"), "{point}: {text}");
        assert!(!text.contains("panicked"), "{point}: {text}");
        recover(&root, &cache, &bucket, 3, point);
    }
}

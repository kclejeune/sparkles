//! Images of a dataset, its segment cache and its bucket at each step of a transfer, a cold
//! read and a compaction that inherits receipts. An image is what a process that dies at
//! that step leaves behind, with the bucket as it was then, and every image must open,
//! answer and finish its transfer. A second set of tests kills a real process at the same
//! steps.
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
    /// Called with the name of each step of a create in [`REMOTE`].
    step: Mutex<Option<Step>>,
}

type Step = Arc<dyn Fn(&str) + Send + Sync>;

/// The steps of the two remote writes of one range. An object in the bucket before its
/// receipt, or a receipt that no dataset refers to, is what an interrupted transfer leaves.
const REMOTE: [&str; 4] = [
    "objects-sent",
    "objects-stored",
    "receipts-sent",
    "receipts-stored",
];

impl Bucket {
    fn open(root: &Path) -> Arc<Self> {
        fs::create_dir_all(root).unwrap();
        Arc::new(Self {
            root: root.to_owned(),
            gets: AtomicUsize::new(0),
            step: Mutex::default(),
        })
    }

    fn step(&self, key: &str, what: &str) {
        let kind = key.split('/').nth(1).unwrap();
        let step = self.step.lock().unwrap().clone();
        if let Some(step) = step {
            step(&format!("{kind}-{what}"));
        }
    }

    fn objects(&self) -> usize {
        fs::read_dir(&self.root)
            .unwrap()
            .filter(|f| {
                let name = f.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with("v1_objects_")
            })
            .count()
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
        self.step(key, "sent");
        match file.persist_noclobber(self.path(key)) {
            Ok(_) => (),
            Err(e) if e.error.kind() == ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.error.into()),
        }
        self.step(key, "stored");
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

/// What one process works on: the dataset, its cache and the bucket.
struct State(PathBuf);

impl State {
    fn root(&self) -> PathBuf {
        self.0.join("db")
    }

    fn cache(&self) -> PathBuf {
        self.0.join("cache")
    }

    fn open(&self) -> (Arc<SegmentTier>, Arc<Bucket>) {
        let bucket = Bucket::open(&self.0.join("bucket"));
        let tier = SegmentTier::open(&self.cache(), bucket.clone(), CAPACITY).unwrap();
        tier.defer_transfers();
        (tier, bucket)
    }
}

/// Copies of a state, each with the name of the step at which it was taken.
#[derive(Clone)]
struct Images {
    from: PathBuf,
    taken: Arc<Mutex<Vec<(String, State)>>>,
}

impl Images {
    fn of(state: &State) -> Self {
        Self {
            from: state.0.clone(),
            taken: Arc::default(),
        }
    }

    fn take(&self, step: &str) {
        let mut taken = self.taken.lock().unwrap();
        let what = format!("image-{}-{step}", taken.len());
        let image = self.from.with_file_name(&what);
        copy_dir(&self.from, &image);
        taken.push((what, State(image)));
    }

    fn all(&self) -> Vec<(String, State)> {
        std::mem::take(&mut *self.taken.lock().unwrap())
    }
}

/// Read each permutation, all but one of which can be cold.
fn read_all(store: &Store, quads: usize, what: &str) {
    for perm in Perm::ALL {
        let keys = store
            .snapshot()
            .scan_keys(perm, &[])
            .unwrap_or_else(|e| panic!("{what}: {}: {e}", perm.name()));
        assert_eq!(keys.len(), quads, "{what}: {}", perm.name());
    }
}

/// Open what a crash left and finish the work. Every state holds the three seeded quads.
fn recover(state: &State, what: &str) {
    let (tier, _) = state.open();
    let store =
        Store::open(&state.root(), opts(&tier)).unwrap_or_else(|e| panic!("{what}: open: {e}"));
    read_all(&store, 3, what);
    let before = store.tier_status().unwrap();
    assert_eq!(before.tiered_ranges + before.pending_ranges, 6, "{what}");
    let moved = store
        .tier_current()
        .unwrap_or_else(|e| panic!("{what}: retry: {e}"));
    assert_eq!(moved as u64, before.pending_ranges, "{what}");
    let after = store.tier_status().unwrap();
    assert_eq!((after.tiered_ranges, after.pending_ranges), (6, 0));
    tier.evict().unwrap();
    read_all(&store, 3, what);
    let report = check(&state.root(), &CheckOptions { quick: false }).unwrap();
    assert_eq!(report.errors, 0, "{what}: {}", report.to_text());
    let staged = fs::read_dir(state.cache()).unwrap().any(|f| {
        let name = f.unwrap().file_name();
        name.to_string_lossy().ends_with(".tmp")
    });
    assert!(!staged, "{what}: a partial download remains");
}

const TRANSFER: [&str; 4] = [
    "tier-before-publish",
    "tier-reader-raised",
    "tier-receipt-installed",
    "tier-data-unlinked",
];
const READ: [&str; 2] = ["tier-cache-staged", "tier-cache-installed"];
const REUSE: &str = "tier-receipt-reused";

/// Call `f` with the name of each step in `points` that the process reaches.
fn observe(
    points: &[&'static str],
    store: &Store,
    tier: &SegmentTier,
    bucket: &Bucket,
    f: impl Fn(&str) + Send + Sync + 'static,
) {
    let f: Step = Arc::new(f);
    let mut remote = false;
    for &point in points {
        let f = f.clone();
        if REMOTE.contains(&point) {
            remote = true;
        } else if READ.contains(&point) {
            tier.set_failpoint(point, Arc::new(move || f(point)));
        } else {
            store.set_failpoint(point, Some(Arc::new(move |_| f(point))));
        }
    }
    if remote {
        let points = points.to_vec();
        *bucket.step.lock().unwrap() = Some(Arc::new(move |step: &str| {
            if points.contains(&step) {
                f(step);
            }
        }));
    }
}

#[test]
fn every_transfer_image_opens_and_finishes() {
    let tmp = tempfile::tempdir().unwrap();
    let live = State(tmp.path().join("live"));
    let (tier, bucket) = live.open();
    let store = seed(&live.root(), &tier);
    let images = Images::of(&live);
    let taken = images.clone();
    let points = [TRANSFER, REMOTE].concat();
    observe(&points, &store, &tier, &bucket, move |step| {
        taken.take(step)
    });
    assert_eq!(store.tier_current().unwrap(), 6);
    drop(store);
    let images = images.all();
    assert_eq!(images.len(), 6 * points.len());
    for (what, image) in images {
        recover(&image, &what);
    }
}

#[test]
fn a_compaction_image_keeps_the_receipts_of_its_source() {
    let tmp = tempfile::tempdir().unwrap();
    let live = State(tmp.path().join("live"));
    let (tier, bucket) = live.open();
    let store = seed(&live.root(), &tier);
    assert_eq!(store.tier_current().unwrap(), 6);
    let images = Images::of(&live);
    let taken = images.clone();
    observe(&[REUSE], &store, &tier, &bucket, move |step| {
        taken.take(step)
    });
    assert_eq!(store.compact_with(&compact()).unwrap().mode, "partial");
    drop(store);
    let images = images.all();
    assert_eq!(images.len(), 6);
    for (what, image) in images {
        recover(&image, &what);
    }
}

#[test]
fn a_cache_image_drops_a_partial_download_and_keeps_the_finished_ones() {
    let tmp = tempfile::tempdir().unwrap();
    let live = State(tmp.path().join("live"));
    let (tier, bucket) = live.open();
    let store = seed(&live.root(), &tier);
    assert_eq!(store.tier_current().unwrap(), 6);
    let images = Images::of(&live);
    let taken = images.clone();
    observe(&READ, &store, &tier, &bucket, move |step| taken.take(step));
    read_all(&store, 3, "live");
    // Ranges with equal bytes share one object and one download.
    let files = bucket.objects();
    assert!(files > 1);
    drop(store);
    let images = images.all();
    assert_eq!(images.len(), files * READ.len());
    for (i, (what, image)) in images.into_iter().enumerate() {
        {
            let (tier, bucket) = image.open();
            let store = Store::open(&image.root(), opts(&tier)).unwrap();
            bucket.gets.store(0, SeqCst);
            read_all(&store, 3, &what);
            // Each finished file is used, and the one in progress is downloaded again.
            let finished = i.div_ceil(READ.len());
            assert_eq!(bucket.gets.load(SeqCst), files - finished, "{what}");
        }
        recover(&image, &what);
    }
}

const CHILD: &str = "SPARKLES_TEST_TIER_CRASH";

/// The body of the process that [`a_killed_process_leaves_a_recoverable_state`] starts.
/// It does nothing in an ordinary run of the suite.
#[test]
fn tier_crash_child() {
    let Ok(point) = std::env::var(CHILD) else {
        return;
    };
    let (point, dir) = point.split_once(':').unwrap();
    let state = State(dir.into());
    let (tier, bucket) = state.open();
    let store = Store::open(&state.root(), opts(&tier)).unwrap();
    let point = [&TRANSFER[..], &REMOTE, &READ, &[REUSE]]
        .concat()
        .into_iter()
        .find(|p| *p == point)
        .unwrap();
    // The third time, so that the state holds finished and unfinished ranges. Two
    // downloads can be all that a cold read of small ranges needs.
    let left = AtomicUsize::new(if READ.contains(&point) { 1 } else { 2 });
    observe(&[point], &store, &tier, &bucket, move |_| {
        if left.fetch_sub(1, SeqCst) == 0 {
            std::process::abort();
        }
    });
    if READ.contains(&point) {
        read_all(&store, 3, point);
    } else if point == REUSE {
        let _ = store.compact_with(&compact());
    } else {
        let _ = store.tier_current();
    }
    unreachable!("the process passed {point}");
}

#[test]
fn a_killed_process_leaves_a_recoverable_state() {
    for point in [&TRANSFER[..], &REMOTE, &READ, &[REUSE]].concat() {
        let tmp = tempfile::tempdir().unwrap();
        let state = State(tmp.path().join("live"));
        {
            let (tier, _) = state.open();
            let store = seed(&state.root(), &tier);
            if READ.contains(&point) || point == REUSE {
                assert_eq!(store.tier_current().unwrap(), 6);
            }
        }
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tier_crash::tier_crash_child", "--nocapture"])
            .env(CHILD, format!("{point}:{}", state.0.display()))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{point}: {text}");
        assert!(!text.contains("the process passed"), "{point}: {text}");
        assert!(!text.contains("panicked"), "{point}: {text}");
        recover(&state, point);
    }
}

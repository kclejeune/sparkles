//! Incremental bulk loads staged outside the writer lock (spec R4, Wave 2 item 1).
//!
//! A bulk load into a dataset that holds data used to rebuild the whole generation
//! under the writer lock: every surviving row of the head went through the reference
//! builder again, with the sources. A staged load instead parses its sources and
//! encodes their quads against a private fork of the head's vocabulary
//! ([`Generation::memory_branch`]) without the lock, adds them to a copy of the head's
//! delta, and writes the merged generation as a compaction does
//! ([`Store::build_merged`]): a partial rewrite of the blocks the quads touch when they
//! add no terms, else the streaming full build, which remaps the head's blocks rather
//! than decoding their rows. Only when neither applies does the reference builder run,
//! still outside the lock.
//!
//! The merged generation is built in a staging directory named [`STAGE_PREFIX`] and a
//! random id, in the dataset directory for the main branch and in the dataset's
//! `branches/` directory for the others. Either is on the filesystem of the branch's
//! directory and outside it and the `gen-*` names. A forced deletion of the branch while
//! the stage builds therefore never sees its directory made again, and a staging
//! directory is never mistaken for a generation. The stage writes a versioned marker
//! naming the dataset ([`STAGE_MARKER`]) as soon as it makes its directory, and syncs it
//! and the directory's name before any build file is written. The open that next holds
//! the dataset's lock removes the stages a crash left whose marker is a small regular
//! file of the version this build knows naming the dataset, and nothing else. A stage is
//! removed with its marker last, so a crash part way leaves what the next open reclaims.
//! The quota skips staging directories in its walk, as it skips a compaction's build,
//! while the free-space reserve still sees them. Only under the writer lock, once the
//! load is ready to publish, does the stage take the next generation number above the
//! live head and any reservation, and its directory is renamed to that name. A
//! generation above the live head is a rebuild that failed before `CURRENT` switched to
//! it, unless it is the directory a running compaction reserved and has no
//! `commit.json`, and it is removed or set aside before the rename, so that it never sits
//! below `CURRENT` as if it were committed history. A publication that cannot settle one
//! is refused. A branch whose directory is on another device than `branches/` is never
//! staged, and when the rename fails because the stage is on another filesystem after
//! all, the stage is removed and the load runs the unstaged path.
//!
//! The writer lock is then taken to reconcile. When the head is still the one the stage
//! read (same commit, generation and blank node counter), the built generation is
//! published through the bulk commit's usual checks and publication
//! ([`Store::publish_bulk_generation`]), so guards, the change log, blank node
//! allocation, disk and quota checks, crash durability and receipts are those of the
//! unstaged path. When the head moved, the staged quads are decoded and encoded again
//! against the new head and the merge runs again, outside the lock, a bounded number of
//! times, and the last attempt runs under the lock so the load always finishes.
//!
//! The stage bounds its row and merge buffers together against the build plan.
//! It is used only for sources that can be read again (bytes and files) whose
//! estimated size is at most [`STAGE_MAX_QUADS`] quads. A source that turns out larger
//! stops the stage, and the load runs the unstaged path from the start. Streams, dry
//! runs, graph-restricted writes, managed graph fences, private memory accounting, linked
//! or masked heads and empty heads also take the unstaged path.

use super::*;

/// The most quads a staged load holds in memory.
pub(super) const STAGE_MAX_QUADS: usize = 1 << 22;

/// The name prefix of a staged load's build directory.
pub(crate) const STAGE_PREFIX: &str = crate::formats::LOAD_STAGE_PREFIX;

/// The file a staged load writes in its build directory as soon as it makes it, naming
/// the dataset. Only a directory with this marker is ever reclaimed as a stage.
pub(crate) const STAGE_MARKER: &str = ".sparkles-load-stage";

/// The first word of a [`STAGE_MARKER`], before its version and the dataset id.
const MARKER_MAGIC: &str = "sparkles-load-stage";

/// The version of the [`STAGE_MARKER`] format this build writes and reclaims. A marker
/// of any other version is left alone with its directory.
pub(crate) const MARKER_VERSION: u32 = 1;

/// The most bytes a [`STAGE_MARKER`] of any version may hold. A larger file is not a
/// marker, and only this many bytes are ever read.
const MARKER_MAX_BYTES: u64 = 256;

/// The contents of the marker of a stage of `dataset`: the magic word and the format
/// version on the first line, the dataset id on the second.
pub(crate) fn marker_bytes(dataset: uuid::Uuid) -> Vec<u8> {
    format!("{MARKER_MAGIC} {MARKER_VERSION}\n{dataset}\n").into_bytes()
}

/// Decode a bounded marker through the opened file.
fn marker_dataset(file: File) -> std::result::Result<uuid::Uuid, String> {
    use std::io::Read;
    let meta = file
        .metadata()
        .map_err(|e| format!("its marker cannot be read: {e}"))?;
    if !meta.is_file() {
        return Err("its marker is not a regular file".into());
    }
    if meta.len() > MARKER_MAX_BYTES {
        return Err(format!(
            "its marker is larger than {MARKER_MAX_BYTES} bytes"
        ));
    }
    let mut bytes = Vec::new();
    file.take(MARKER_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("its marker cannot be read: {e}"))?;
    if bytes.len() as u64 > MARKER_MAX_BYTES {
        return Err(format!(
            "its marker is larger than {MARKER_MAX_BYTES} bytes"
        ));
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "its marker is not text".to_string())?;
    let mut lines = text.lines();
    let version = lines
        .next()
        .and_then(|l| l.strip_prefix(MARKER_MAGIC))
        .and_then(|v| v.strip_prefix(' '))
        .ok_or_else(|| "its marker is not a staged load's".to_string())?;
    let version: u32 = version
        .trim()
        .parse()
        .map_err(|_| "its marker has no version".to_string())?;
    if version != MARKER_VERSION {
        return Err(format!(
            "its marker is of version {version}, which this build does not know"
        ));
    }
    lines
        .next()
        .and_then(|l| uuid::Uuid::try_parse(l.trim()).ok())
        .ok_or_else(|| "its marker names no dataset".to_string())
}

#[path = "stage_cleanup.rs"]
mod cleanup;
use cleanup::remove_stage_dir;

#[cfg(all(test, unix))]
fn read_marker(path: &Path) -> std::result::Result<uuid::Uuid, String> {
    cleanup::open_marker(path)
        .map_err(|e| e.to_string())
        .and_then(marker_dataset)
}

/// Whether `name` is a staging directory's name: [`STAGE_PREFIX`] and a UUID.
fn stage_name(name: &str) -> bool {
    name.strip_prefix(STAGE_PREFIX)
        .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok())
}

/// Where the stages of the store at `root` are made: the dataset directory for the main
/// branch, and the dataset's `branches/` directory for a branch store, whose root is
/// `<dataset>/branches/<id>`. Both are on the filesystem of the branch's directory and
/// outside it, so nothing a build makes can recreate a deleted branch's directory.
fn stage_parent(root: &Path, branch: bool) -> Result<PathBuf> {
    if !branch {
        return Ok(root.to_path_buf());
    }
    root.parent().map(Path::to_path_buf).ok_or_else(|| {
        Error::Corrupt(format!(
            "{} is not inside a dataset's branches/ directory",
            root.display()
        ))
    })
}

#[cfg(test)]
thread_local! {
    /// Make this thread's stage parents read as on another device than their branches.
    pub(super) static OTHER_DEVICE_FOR_TEST: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Whether `a` and `b` are known to be on the same filesystem. `false` when they are on
/// different devices or either cannot be read. Other platforms assume they are, and the
/// rename that moves a stage into place still falls back when they are not.
fn same_device(a: &Path, b: &Path) -> bool {
    #[cfg(test)]
    if OTHER_DEVICE_FOR_TEST.try_with(|c| c.get()).unwrap_or(false) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        true
    }
}

/// Remove the staging directories that a crash or a power loss left in the dataset
/// directory `root` and its `branches/` directory (see the module's notes). A directory
/// is reclaimed only when its name is [`STAGE_PREFIX`] and a UUID and it holds a
/// [`STAGE_MARKER`] of [`MARKER_VERSION`] naming `dataset_id`, so a directory of another
/// origin that happens to share the prefix is left alone. The `branches/` directory is
/// read only when it is a real directory, not a symbolic link, so the reclamation never
/// reaches outside the dataset before the branch set's own validation refuses the link.
/// Only the open that holds the dataset's exclusive lock calls this, before any of its
/// stores can stage a load.
pub(super) fn reclaim_stages(root: &Path, dataset_id: uuid::Uuid) {
    reclaim_stages_in(root, dataset_id);
    let branches = root.join(branching::BRANCHES_DIR);
    match std::fs::symlink_metadata(&branches) {
        Ok(m) if m.is_dir() => reclaim_stages_in(&branches, dataset_id),
        Ok(_) => tracing::warn!(
            target: "sparkles::store",
            "{}: not a directory; its staged loads are left alone",
            branches.display()
        ),
        Err(_) => {}
    }
}

fn reclaim_stages_in(parent: &Path, dataset_id: uuid::Uuid) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for e in entries.flatten() {
        let named = e.file_name().to_str().is_some_and(stage_name);
        if !named || !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = e.path();
        match remove_stage_dir(&path, Some(dataset_id)) {
            Ok(()) => tracing::warn!(
                target: "sparkles::store",
                "removed {}, the build of a staged load that a crash interrupted",
                path.display()
            ),
            Err(err) => tracing::warn!(
                target: "sparkles::store",
                "could not remove {}, the build of an interrupted staged load: {err}",
                path.display()
            ),
        }
    }
}

/// A staged load's build directory until it is published: removed, and counted by the
/// quota again, when it drops still armed (a failed build or a panic).
struct StageDir<'a> {
    store: &'a Store,
    path: PathBuf,
    /// the temporary directory of an in-memory store's build
    tmp: Option<tempfile::TempDir>,
    armed: bool,
    marker_ready: bool,
}

impl<'a> StageDir<'a> {
    /// A new, empty staging directory for `store`.
    fn create(store: &'a Store) -> Result<Self> {
        let Some(root) = &store.root else {
            let t = tempfile::Builder::new().prefix("sparkles-mem-").tempdir()?;
            return Ok(StageDir {
                store,
                path: t.path().to_path_buf(),
                tmp: Some(t),
                armed: true,
                marker_ready: false,
            });
        };
        let parent = stage_parent(root, store.branching.ident.is_some())?;
        store.check_branch_writable()?;
        let path = parent.join(format!("{STAGE_PREFIX}{}", uuid::Uuid::new_v4()));
        // `create_dir`, not `create_dir_all`: a dataset directory that is gone stays gone
        std::fs::create_dir(&path)?;
        store.quota.stage(&path);
        let mut dir = StageDir {
            store,
            path,
            tmp: None,
            armed: true,
            marker_ready: false,
        };
        // The marker that lets a later open reclaim it, durable with the directory's
        // name before any build file is written, so that a power loss never keeps synced
        // build files without it. A failure removes the directory again.
        let dataset = store
            .branching
            .ident
            .as_ref()
            .map_or_else(|| store.dataset_id(), |i| i.dataset_id);
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dir.path.join(STAGE_MARKER))?;
            f.write_all(&marker_bytes(dataset))?;
            f.sync_all()?;
        }
        dir.marker_ready = true;
        sync_dir(&dir.path)?;
        sync_dir(&parent)?;
        Ok(dir)
    }

    /// Hand the directory over to a built generation, which removes it when it is not
    /// published (see [`Store::discard_staged`]).
    fn keep(mut self) -> (PathBuf, Option<tempfile::TempDir>) {
        self.armed = false;
        (self.path.clone(), self.tmp.take())
    }
}

impl Drop for StageDir<'_> {
    fn drop(&mut self) {
        if self.armed {
            drop(self.tmp.take());
            self.store.remove_stage(&self.path, self.marker_ready);
        }
    }
}

/// The merges a staged load attempts outside the writer lock before its last attempt,
/// which holds the lock.
const OFF_LOCK_ATTEMPTS: usize = 2;

#[cfg(test)]
thread_local! {
    pub(super) static PROBE_WIDTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static STAGE_BYTES_FOR_TEST: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// A smaller [`STAGE_MAX_QUADS`] for this thread's loads.
    pub(super) static STAGE_MAX_FOR_TEST: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Run on this thread between an off-lock merge and its reconciliation.
    #[allow(clippy::type_complexity)]
    pub(super) static BEFORE_RECONCILE_FOR_TEST: std::cell::RefCell<Option<Box<dyn FnMut(usize)>>> =
        const { std::cell::RefCell::new(None) };
    /// Make this thread's stages fail to move into place as if across filesystems.
    pub(super) static CROSS_DEVICE_FOR_TEST: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// How the last staged load on this thread went: (merge kinds, off-lock attempts, under lock).
    pub(super) static LAST_STAGED_FOR_TEST: std::cell::RefCell<Option<(Vec<&'static str>, usize, bool)>> =
        const { std::cell::RefCell::new(None) };
    /// Last staged reference builder admission sample: (retained stage bytes, builder plan bytes, live pool granted).
    pub(super) static LAST_STAGED_BUDGET_FOR_TEST: std::cell::Cell<Option<(u64, u64, u64)>> =
        const { std::cell::Cell::new(None) };
}

/// Move a staged build to its generation's name.
fn rename_stage(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if CROSS_DEVICE_FOR_TEST.try_with(|c| c.get()).unwrap_or(false) {
        return Err(std::io::ErrorKind::CrossesDevices.into());
    }
    std::fs::rename(from, to)
}

fn stage_max() -> usize {
    #[cfg(test)]
    if let Some(n) = STAGE_MAX_FOR_TEST.try_with(|c| c.get()).ok().flatten() {
        return n;
    }
    STAGE_MAX_QUADS
}

/// Minimum budget required to admit a reference [`Builder`].
const MIN_BUILDER_BUDGET: u64 = 128 << 20;

/// Staging allowance bounded by both the build plan's staging share and, when
/// an explicit [`crate::builder::BuildOptions::memory_budget`] is set, the
/// headroom above [`MIN_BUILDER_BUDGET`] so concurrent staging and builder
/// admission never exceed the explicit budget.
fn effective_stage_allowance(build: &crate::builder::BuildOptions) -> u64 {
    let base = crate::builder::staged_load_bytes_for(build) as u64;
    match build.memory_budget {
        Some(budget) => base.min(budget.saturating_sub(MIN_BUILDER_BUDGET)),
        None => base,
    }
}

/// At the merge peak, the staged and fresh rows coexist with one permutation
/// of the fresh keys and the output of merging it with the head's inserts.
/// This also covers growing the row vector and keeping two stages on rebase.
fn stage_row_limit(head: &Snapshot, build: &crate::builder::BuildOptions) -> usize {
    #[cfg(test)]
    let allowance = STAGE_BYTES_FOR_TEST
        .get()
        .unwrap_or_else(|| effective_stage_allowance(build) as usize);
    #[cfg(not(test))]
    let allowance = effective_stage_allowance(build) as usize;
    let old = head.delta.ins[Perm::Spo.index()].len();
    let per_row = 2 * size_of::<[Id; 4]>() + 2 * size_of::<Key>();
    // Smaller runs use persistent inserts. Only a run at least as large
    // as the old one can require a packed merge buffer.
    let sharing = old.saturating_sub(1).min(allowance / per_row);
    let packed = old
        .checked_mul(size_of::<Key>())
        .and_then(|n| allowance.checked_sub(n))
        .unwrap_or(0)
        / per_row;
    stage_max().min(sharing.max(packed))
}

/// Encodes parsed quads against a private fork of a generation's vocabulary, as
/// [`WriteTxn::encode_quad`] encodes them against the store's: new terms go to the
/// fork's in-memory delta vocabulary and new blank nodes are numbered from the head's
/// counter.
struct StageEncoder {
    batch: rustc_hash::FxHashMap<String, Option<Id>>,
    iris: [Option<(String, Id)>; 4],
    generation: Arc<Generation>,
    next_bnode: u64,
}

const PROBE_ROWS: usize = 512;
const PROBE_MIN_KEYS: usize = 64;

impl StageEncoder {
    // Parallel work touches only the immutable vocabulary. Apply the
    // results in source order so labels, delta IDs and graph checks keep
    // their original order, including across batch boundaries.
    fn encode_batch(
        &mut self,
        probes: &crate::builder::BulkWorkers,
        quads: &mut Vec<Quad>,
        labels: &mut std::collections::HashMap<String, Id>,
        rows: &mut Vec<[Id; 4]>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        use rayon::prelude::*;
        if quads.len() >= 256 {
            let mut iris = Vec::with_capacity(quads.len() * 4);
            for q in quads.iter() {
                if let NamedOrBlankNode::NamedNode(n) = &q.subject {
                    iris.push(n.as_str());
                }
                iris.push(q.predicate.as_str());
                if let Term::NamedNode(n) = &q.object {
                    iris.push(n.as_str());
                }
                if let GraphName::NamedNode(n) = &q.graph_name {
                    iris.push(n.as_str());
                }
            }
            iris.sort_unstable();
            iris.dedup();
            let keys: Vec<_> = iris.iter().map(|iri| id::iri_key(iri)).collect();
            self.generation.vocab.prefetch_keys(&keys);
            #[cfg(test)]
            let width = std::sync::atomic::AtomicUsize::new(0);
            let ids = probes.get()?.install(|| {
                keys.par_iter()
                    .with_min_len(PROBE_MIN_KEYS)
                    .map(|k| {
                        #[cfg(test)]
                        width.fetch_max(
                            rayon::current_num_threads(),
                            std::sync::atomic::Ordering::Relaxed,
                        );
                        self.generation.base_id_for_write(k)
                    })
                    .collect::<Result<Vec<_>>>()
            })?;
            #[cfg(test)]
            PROBE_WIDTH.set(PROBE_WIDTH.get().max(width.into_inner()));
            self.batch
                .extend(iris.into_iter().map(str::to_owned).zip(ids));
        }
        for q in quads.drain(..) {
            if rows.len().is_multiple_of(INTERRUPT_EVERY as usize) {
                check()?;
            }
            rows.push(self.encode_quad(&q, labels)?);
        }
        self.batch.clear();
        Ok(())
    }

    fn iri(&mut self, slot: usize, iri: &str) -> Result<Id> {
        if let Some((last, id)) = &self.iris[slot]
            && last == iri
        {
            return Ok(*id);
        }
        let id = match self.batch.get_mut(iri) {
            Some(Some(id)) => *id,
            Some(slot) => {
                let id = self.generation.intern_base_miss(&id::iri_key(iri))?;
                *slot = Some(id);
                id
            }
            None => self.intern_key(&id::iri_key(iri))?,
        };
        // Short IRIs fit the fixed per-row staging allowance. Never retain
        // an additional copy of an arbitrarily long input term.
        if iri.len() <= 128 {
            self.iris[slot] = Some((iri.to_owned(), id));
        }
        Ok(id)
    }

    fn intern_key(&mut self, key: &[u8]) -> Result<Id> {
        self.generation.intern_key(key)
    }

    fn blank(
        &mut self,
        label: &str,
        labels: &mut std::collections::HashMap<String, Id>,
    ) -> Result<Id> {
        if let Some(&id) = labels.get(label) {
            return Ok(id);
        }
        let n = self.next_bnode;
        self.next_bnode = crate::branch::advance_bnode(n)
            .ok_or_else(|| Error::invalid("bulk blank node id overflow"))?;
        let id = Id::bnode(n);
        labels.insert(label.to_owned(), id);
        Ok(id)
    }

    // Rebase uses the same classification, but has no fixed IRI slot.
    fn encode_term(
        &mut self,
        term: crate::builder::ObjectClass<'_>,
        labels: &mut std::collections::HashMap<String, Id>,
        slot: Option<usize>,
    ) -> Result<Id> {
        use crate::builder::{ObjectClass, literal_key, write_scoped_key};
        match term {
            ObjectClass::Blank(label) => self.blank(label, labels),
            ObjectClass::Inline(id) => Ok(id),
            ObjectClass::Iri(iri) => match slot {
                Some(3) if crate::managed::builtin(iri) => Err(crate::managed::protected(iri)),
                Some(i) => self.iri(i, iri),
                None => self.intern_key(&id::iri_key(iri)),
            },
            ObjectClass::Literal(l) => self.intern_key(&literal_key(l)),
            ObjectClass::Nested(t) => {
                let mut key = Vec::new();
                write_scoped_key(
                    t,
                    &mut key,
                    |label| self.blank(label, labels).map(Id::payload),
                    |rewritten, _| crate::nesting::check_triple_term(rewritten.unwrap_or(t)),
                )?;
                self.intern_key(&key)
            }
        }
    }

    fn encode_quad(
        &mut self,
        q: &Quad,
        labels: &mut std::collections::HashMap<String, Id>,
    ) -> Result<[Id; 4]> {
        crate::builder::encode_quad_slots(q, |slot, term| {
            self.encode_term(term, labels, Some(slot))
        })
    }
}

/// Charge the pinned vocabulary and the private index rebuilt for the
/// mutable suffix, plus the old permutation keys copied by the merge.
fn head_bytes(head: &Snapshot) -> u64 {
    let vocab = head
        .generation
        .dvocab
        .with(|v| v.fork_bytes(head.dvocab_len));
    vocab
        .saturating_add(delta_bytes(&head.delta))
        .saturating_add(
            (head.delta.ins[Perm::Spo.index()].len() as u64)
                .saturating_mul(size_of::<Key>() as u64),
        )
        .saturating_add(4096)
}

/// Quads staged against one head.
struct Stage {
    /// The grant left for old and new heads after reserving both copies
    /// of the input, including translation maps and merge scratch.
    head_room: u64,
    /// the head the quads were encoded against
    head: Arc<Snapshot>,
    commit: CommitInfo,
    /// the head's blank node counter when the stage read it
    next_bnode: u64,
    /// the head's generation with a private copy of its delta vocabulary, which holds
    /// the stage's new terms
    fork: Arc<Generation>,
    /// the staged quads, in the fork's ids, repeats included
    rows: Vec<[Id; 4]>,
    /// the blank node counter after the staged quads
    end_bnode: u64,
}

/// Reuse source order, including permutations with constant columns.
fn order_keys(keys: &mut [Key], check: &dyn Fn() -> Result<()>) -> Result<()> {
    for (i, pair) in keys.windows(2).enumerate() {
        if i.is_multiple_of(INTERRUPT_EVERY as usize) {
            check()?;
        }
        if pair[0] > pair[1] {
            return diff::sort_keys_checked_with(keys, check);
        }
    }
    Ok(())
}

/// Merge distinct, sorted SPO insertions absent from both the base and
/// the delta. Replay calls this only after validating a complete commit.
pub(super) fn insert_sorted(
    fork: &Generation,
    delta: &mut Delta,
    fresh: &[Key],
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    // Many quads: each permutation's inserted keys are merged with the new ones in
    // order and the key set is built bottom-up, rather than by one insertion per key.
    let spo = Perm::Spo.index();
    if *crate::format6::runs::WRITE {
        for chunk in fresh.chunks(INTERRUPT_EVERY as usize) {
            check()?;
            for key in chunk {
                apply_with(
                    fork,
                    delta,
                    &Perm::Spo.to_quad(key),
                    true,
                    false,
                    &crate::budgeted::Unlimited,
                    0,
                )?;
            }
        }
        return Ok(());
    }
    let mut each = check;
    let capacity = fresh
        .len()
        .checked_add(delta.ins[spo].len())
        .ok_or_else(|| Error::invalid("staged key count overflow"))?;
    let mut keys = Vec::with_capacity(if delta.ins[spo].is_empty() {
        0
    } else {
        capacity
    });
    let mut new = Vec::with_capacity(fresh.len());
    for perm in Perm::ALL {
        check()?;
        let ordered = if perm == Perm::Spo {
            fresh
        } else {
            new.clear();
            for chunk in fresh.chunks(INTERRUPT_EVERY as usize) {
                check()?;
                new.extend(chunk.iter().map(|k| perm.to_key(&Perm::Spo.to_quad(k))));
            }
            order_keys(&mut new, check)?;
            &new
        };
        if delta.ins[perm.index()].is_empty() {
            let (set, _) = keyset::KeySet::from_sorted_dedup_checked(ordered, &mut each)?;
            delta.ins[perm.index()] = set;
            continue;
        }
        keys.clear();
        let mut old = delta.ins[perm.index()].iter().peekable();
        let mut new = ordered.iter().copied().peekable();
        loop {
            if keys.len().is_multiple_of(INTERRUPT_EVERY as usize) {
                check()?;
            }
            match (old.peek(), new.peek()) {
                (Some(a), Some(b)) if *a < b => keys.push(*old.next().expect("peeked")),
                (Some(_), Some(_)) | (None, Some(_)) => keys.push(new.next().expect("peeked")),
                (Some(_), None) => keys.push(*old.next().expect("peeked")),
                (None, None) => break,
            }
        }
        let (set, _) = keyset::KeySet::from_sorted_dedup_checked(&keys, &mut each)?;
        delta.ins[perm.index()] = set;
    }
    drop(keys);
    drop(new);
    for (i, q) in fresh.iter().enumerate() {
        if (i + 1).is_multiple_of(INTERRUPT_EVERY as usize) {
            check()?;
        }
        let q = Perm::Spo.to_quad(q);
        if let Some((hs, ho)) =
            fork.is_rdf_reifies_triple_with(q[1], q[2], &crate::budgeted::Unlimited, 0)?
        {
            for h in [hs, ho].into_iter().flatten() {
                delta.reifiers_ins.insert([q[3].0, h, q[0].0, q[2].0]);
            }
        }
    }
    delta.predicates = delta.predicates_from_keys().into_iter().collect();
    Ok(())
}

impl Stage {
    /// An empty stage on `head`, whose writer state is `commit` and `next_bnode`.
    fn on(head: Arc<Snapshot>, commit: CommitInfo, next_bnode: u64) -> (Stage, StageEncoder) {
        let mut fork = Generation::memory_branch(&head.generation, head.dvocab_len);
        // the fork reads the head's files: a partial rewrite copies them
        fork.dir = head.generation.dir.clone();
        fork.name = head.generation.name.clone();
        let fork = Arc::new(fork);
        (
            Stage {
                head_room: 0,
                head,
                commit,
                next_bnode,
                fork: fork.clone(),
                rows: Vec::new(),
                end_bnode: next_bnode,
            },
            StageEncoder {
                batch: Default::default(),
                iris: Default::default(),
                generation: fork,
                next_bnode,
            },
        )
    }

    /// The head's state on the fork, with `delta`, at the head's commit.
    fn view(&self, store: &Store, delta: Delta) -> Snapshot {
        store
            .snapshot_of(self.fork.clone(), self.head.commit)
            .delta(delta)
            .dvocab_len(self.fork.dvocab.len())
            .cacheable(false)
            .change_log(None)
            .build()
    }

    /// Whether `w` and `current` are still the head this stage was encoded against.
    fn holds(&self, w: &WriterState, current: &Snapshot) -> bool {
        w.head == self.commit
            && w.next_bnode == self.next_bnode
            && current.commit == self.head.commit
            && current.generation.uid == self.head.generation.uid
            && current.dvocab_len == self.head.dvocab_len
    }

    /// The head's delta with the staged quads inserted, and how many of them were not in
    /// the head. A quad the head holds changes nothing, and one the head's delta deleted
    /// from the base undoes the deletion, as a transaction's insert does.
    fn delta(&self, check: &dyn Fn() -> Result<()>) -> Result<(Delta, u64)> {
        let fork = &self.fork;
        let spo = Perm::Spo.index();
        let mut delta = self.head.delta.clone();
        // Keep the original rows for rebasing and history. Probe the base once
        // per distinct key, in segment order, even when sources overlap.
        let mut fresh = Vec::with_capacity(self.rows.len());
        for chunk in self.rows.chunks(INTERRUPT_EVERY as usize) {
            check()?;
            fresh.extend(chunk.iter().map(|q| Perm::Spo.to_key(q)));
        }
        order_keys(&mut fresh, check)?;
        let mut undeleted = 0u64;
        let mut kept = 0;
        let mut previous = None;
        for i in 0..fresh.len() {
            if i.is_multiple_of(INTERRUPT_EVERY as usize) {
                check()?;
            }
            let k = fresh[i];
            if previous == Some(k) {
                continue;
            }
            previous = Some(k);
            if delta.ins[spo].contains(&k) {
                continue;
            }
            let q = Perm::Spo.to_quad(&k);
            if delta.del[spo].contains(&k) {
                apply(fork, &mut delta, &q, true, true);
                undeleted += 1;
                continue;
            }
            fresh[kept] = k;
            kept += 1;
        }
        fresh.truncate(kept);
        kept = 0;
        // WAL replay already pins one candidate segment across a bounded
        // set of probes. Terms from the fork cannot occur in the base.
        const PROBES: usize = INTERRUPT_EVERY as usize;
        const { assert!(PROBES <= 64) };
        for start in (0..fresh.len()).step_by(PROBES) {
            check()?;
            let end = (start + PROBES).min(fresh.len());
            let mut probes = [[0; 4]; PROBES];
            let mut count = 0;
            let in_base = |k: &Key| !k.iter().any(|&raw| Id(raw).tag() == Tag::Delta);
            for k in fresh[start..end].iter().filter(|k| in_base(k)) {
                probes[count] = *k;
                count += 1;
            }
            if count == 0 {
                fresh.copy_within(start..end, kept);
                kept += end - start;
                continue;
            }
            let found = self
                .head
                .perm(Perm::Spo)
                .replay_membership(&self.head.cache, &probes[..count])?;
            let mut hits = found.into_iter();
            for i in start..end {
                if !in_base(&fresh[i]) || !hits.next().expect("one answer per probe") {
                    fresh[kept] = fresh[i];
                    kept += 1;
                }
            }
        }
        fresh.truncate(kept);
        let added = fresh.len() as u64;
        // A packed rebuild copies every old key in all seven orders. Keep
        // sharing the old tree when that copy would exceed the new run.
        if fresh.len() < 4096 || delta.ins[spo].len() > fresh.len() {
            for (i, q) in fresh.iter().enumerate() {
                if (i + 1).is_multiple_of(INTERRUPT_EVERY as usize) {
                    check()?;
                }
                apply(fork, &mut delta, &Perm::Spo.to_quad(q), true, false);
            }
            return Ok((delta, added + undeleted));
        }
        insert_sorted(fork, &mut delta, &fresh, check)?;
        Ok((delta, added + undeleted))
    }

    /// The staged quads encoded again against `head`, whose writer state is `commit`
    /// and `next_bnode`. Each quad is read back as terms through this stage's fork and
    /// encoded as a parsed quad, with one label scope for all of them: the stage gave
    /// each blank node of each source its own id, so one id is one label.
    fn rebase(
        &self,
        store: &Store,
        head: Arc<Snapshot>,
        commit: CommitInfo,
        next_bnode: u64,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Option<Stage>> {
        // A concurrent commit can grow the existing side of the key merge.
        // Fall back before forking the new head or copying the staged rows. A
        // concurrent compaction can also make the head partitioned, which the
        // merge would replace with a flat generation.
        if store.builds_partitioned(&head.generation, None)
            || self.rows.len() > stage_row_limit(&head, &store.opts.build)
            || head_bytes(&self.head)
                .checked_add(head_bytes(&head))
                .is_none_or(|n| n > self.head_room)
        {
            return Ok(None);
        }
        let view = self.view(store, Delta::default());
        let (mut stage, mut enc) = Stage::on(head, commit, next_bnode);
        stage.head_room = self.head_room;
        let mut labels = std::collections::HashMap::new();
        let mut ids: rustc_hash::FxHashMap<Id, Id> = Default::default();
        stage.rows.reserve_exact(self.rows.len());
        let term = |id: Id| {
            view.term(id)
                .ok_or_else(|| Error::Corrupt(format!("dangling staged id {id:?}")))
        };
        for (i, q) in self.rows.iter().enumerate() {
            if (i + 1).is_multiple_of(INTERRUPT_EVERY as usize) {
                check()?;
            }
            let mut out = [Id::UNDEF; 4];
            for (slot, &id) in out.iter_mut().zip(q.iter()) {
                if let Some(&new) = ids.get(&id) {
                    *slot = new;
                    continue;
                }
                let new = if id == Id::DEFAULT_GRAPH {
                    id
                } else {
                    let t = term(id)?;
                    enc.encode_term(crate::builder::object_class(&t), &mut labels, None)?
                };
                ids.insert(id, new);
                *slot = new;
            }
            stage.rows.push(out);
        }
        stage.end_bnode = enc.next_bnode;
        Ok(Some(stage))
    }
}

/// What a staged load read from its sources.
struct Parsed {
    stage: Stage,
    prefixes: BTreeMap<String, String>,
    quads: u64,
}

/// Turns the messages of the streaming merge, one per step, into parts of the indexing
/// phase. The second step, which writes the permutations, takes most of the time.
fn merge_progress(o: &crate::guard::WriteOptions) -> Option<crate::builder::MessageFn> {
    const DONE_BEFORE: [f64; 6] = [0.1, 0.25, 0.75, 0.85, 0.95, 1.0];
    let tracker = o.load_tracker()?.clone();
    let steps = AtomicUsize::new(0);
    Some(Arc::new(move |_: &str| {
        let step = steps.fetch_add(1, Ordering::Relaxed);
        let part = DONE_BEFORE.get(step).copied().unwrap_or(1.0);
        tracker.step(LoadPhase::Indexing, part);
    }))
}

impl Store {
    /// Load `sources` as a staged incremental bulk load when the stage applies: `None`
    /// when it does not, before any source is read, or when a source turned out larger
    /// than the stage holds, in which case the sources are read again by the caller's
    /// unstaged path. The commit hook is taken only when the stage goes ahead.
    pub(super) fn load_bulk_staged(
        &self,
        entry: load_plan::Entry,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: &mut Option<crate::guard::CommitHook<'_>>,
    ) -> std::result::Result<Option<(u64, Receipt)>, SparqlLoadError> {
        if !self
            .stage_applies(sources, o)
            .map_err(SparqlLoadError::Store)?
        {
            return Ok(None);
        }
        self.failpoint("staged-load-applies");
        let skip_if_unchanged = entry == load_plan::Entry::SparqlLoad;
        // Capture the head under the writer lock, so that it is a committed head with
        // its blank node counter. The branch's writability and protection are checked
        // here, before any source is read, as the unstaged path checks them before its
        // build, and again at reconciliation. A running compaction keeps its tap until
        // the load is ready to replace the generation (see `publish_staged_locked`).
        let captured = {
            let w = self.bulk_writer(o).map_err(SparqlLoadError::Store)?;
            if w.poisoned {
                return Err(SparqlLoadError::Store(Error::Poisoned));
            }
            self.check_branch_writable()
                .map_err(SparqlLoadError::Store)?;
            if !skip_if_unchanged {
                self.check_protected(kind).map_err(SparqlLoadError::Store)?;
            }
            let head = self.snapshot();
            // A compaction may have made the head partitioned since `stage_applies`
            // looked at it, and a stage merges into a flat generation only.
            if head.commit != w.head.seq
                || head.is_empty()
                || head.derived_layer().is_some()
                || self.builds_partitioned(&head.generation, None)
            {
                return Ok(None);
            }
            (head, w.head, w.next_bnode)
        };
        let _rebuilding = compaction::Rebuilding::start(&self.compaction.rebuilding);
        // The fork, the merge and a concurrent rebase precede the reference
        // builder. Fall through to its streaming parser when staging cannot fit
        // alongside the minimum builder budget.
        let stage_allowance = effective_stage_allowance(&self.opts.build);
        if stage_allowance == 0 {
            return Ok(None);
        }
        let tracker = o.load_tracker();
        if let Some(t) = tracker {
            t.staged(captured.0.len());
        }
        let stage_grant = if let Some(pool) = self.bulk_pool() {
            let bytes = (pool.capacity() / 4).min(stage_allowance).min(
                pool.capacity()
                    .saturating_sub(pool.granted())
                    .saturating_sub(MIN_BUILDER_BUDGET),
            );
            if bytes == 0 {
                return Ok(None);
            }
            let Ok(lease) = pool.work_parent().reserve(bytes) else {
                return Ok(None);
            };
            Some(lease)
        } else {
            None
        };
        let retained_stage_bytes = stage_grant.as_ref().map_or(stage_allowance, |g| g.bytes());
        let Some(parsed) = self.stage_sources(sources, captured, o, retained_stage_bytes)? else {
            return Ok(None);
        };
        if let Some(t) = tracker {
            t.begin(LoadPhase::Indexing);
        }
        self.failpoint("staged-load-parsed");
        let input = parsed.quads;
        self.publish_staged(
            parsed,
            retained_stage_bytes,
            kind,
            o,
            hook,
            skip_if_unchanged,
            sources,
        )
        .map(|published| published.map(|receipt| (input, receipt)))
    }

    /// Whether a bulk load of `sources` under `o` is staged (see the module's notes).
    fn stage_applies(&self, sources: &[Source], o: &crate::guard::WriteOptions) -> Result<bool> {
        if o.dry_run.is_some()
            || o.preview_as_new_branch
            || o.graphs.is_some()
            || self.private_memory.is_some()
            || sources.is_empty()
            || sources
                .iter()
                .any(|s| matches!(s.data, crate::io::SourceData::Reader(_)))
            // a stage numbers its blank nodes before the writer can check stored ones
            || sources.iter().any(|s| s.stored_nodes.is_some())
            || estimated_quads(sources) > stage_max() as u64
        {
            return Ok(false);
        }
        let head = self.snapshot();
        // Partitioned member origins need the final generation number.
        // Use the locked bulk builder, which assigns it before encoding.
        if self.builds_partitioned(&head.generation, None)
            || head.is_empty()
            || head.mask.is_some()
            || head.generation.link.is_some()
            || head.generation.perm(Perm::Spo).blocks.is_empty()
        {
            return Ok(false);
        }
        // A branch's stage is made in `branches/`, which can be another mount than the
        // branch's directory: the stage would not move into place, and its build would
        // spend the free space of the wrong filesystem.
        if let Some(root) = &self.root
            && self.branching.ident.is_some()
            && !same_device(&stage_parent(root, true)?, root)
        {
            tracing::debug!(
                target: "sparkles::store",
                "the branch's directory is on another filesystem than its stages; the load runs without a stage"
            );
            return Ok(false);
        }
        Ok(self.capture_managed_admission(None)?.fence()?.is_none())
    }

    /// Parse `sources` and encode their quads against a fork of the captured head,
    /// without the writer lock. `None` when they hold more quads than a stage keeps.
    fn stage_sources(
        &self,
        sources: &[Source],
        (head, commit, next_bnode): (Arc<Snapshot>, CommitInfo, u64),
        o: &crate::guard::WriteOptions,
        allowance: u64,
    ) -> std::result::Result<Option<Parsed>, SparqlLoadError> {
        let max = stage_row_limit(&head, &self.opts.build);
        let fork_bytes = head_bytes(&head);
        if max == 0 || allowance <= fork_bytes {
            return Ok(None);
        }
        let mut remaining = allowance - fork_bytes;
        // Price the owned rows (at most 256 KiB of term data), their
        // distinct keys, sorted probes and hash table before parsing.
        let workers = self.opts.build.worker_limit(self.bulk_pool().is_some());
        let batched = remaining >= 16 << 20 && workers > 1;
        // At most four keys per row, with at least 64 keys per task.
        let probes = crate::builder::BulkWorkers::new(workers.min(PROBE_ROWS * 4 / PROBE_MIN_KEYS));
        if batched {
            remaining -= 4 << 20;
        }
        let (mut stage, mut enc) = Stage::on(head, commit, next_bnode);
        let mut prefixes = BTreeMap::new();
        let mut over = false;
        let tracker = o.load_tracker().map(|t| &**t);
        // the quads of the stage that the tracker knows of
        let mut counted = 0usize;
        for s in sources {
            o.check().map_err(SparqlLoadError::Store)?;
            let file = tracker.and_then(|t| t.file(s));
            let mut labels = std::collections::HashMap::new();
            let mut sink_err: Option<Error> = None;
            let mut batch = Vec::new();
            let mut bytes = 0u64;
            let res = crate::io::parse_source_tracked(s, tracker, |q| {
                let step = (|| -> Result<()> {
                    let staged = stage.rows.len() + batch.len();
                    if let Some(t) = tracker
                        && staged - counted >= TRACK_QUADS
                    {
                        t.encoded((staged - counted) as u64, file);
                        counted = staged;
                    }
                    if (stage.rows.len() + batch.len()).is_multiple_of(INTERRUPT_EVERY as usize) {
                        o.check()?;
                    }
                    if s.skip_dump_record(&q) {
                        return Ok(());
                    }
                    // Allow for both forks, copied keys and the merge buffers.
                    // Count repeated terms too, before interning any of them.
                    let subject = match &q.subject {
                        NamedOrBlankNode::NamedNode(n) => n.as_str(),
                        NamedOrBlankNode::BlankNode(b) => b.as_str(),
                    };
                    let graph = match &q.graph_name {
                        GraphName::NamedNode(n) => n.as_str(),
                        GraphName::BlankNode(b) => b.as_str(),
                        GraphName::DefaultGraph => "",
                    };
                    let left = crate::explain::term_bytes(&q.object)
                        .checked_add(subject.len())
                        .and_then(|n| n.checked_add(q.predicate.as_str().len()))
                        .and_then(|n| n.checked_add(graph.len()))
                        .and_then(|n| (n as u64).checked_mul(4))
                        .and_then(|n| n.checked_add(1024))
                        .and_then(|n| remaining.checked_sub(n));
                    let Some(left) = left else {
                        over = true;
                        return Err(Error::Cancelled);
                    };
                    let price = remaining - left;
                    remaining = left;
                    if stage.rows.len() + batch.len() >= max {
                        over = true;
                        return Err(Error::Cancelled);
                    }
                    // Vec's default growth could round past a non-power-of-two limit.
                    let len = stage.rows.len() + batch.len();
                    if len == stage.rows.capacity() {
                        let next = (len * 2).max(4).min(max);
                        stage.rows.reserve_exact(next - stage.rows.len());
                    }
                    if batched
                        && (batch.len() == PROBE_ROWS || bytes.saturating_add(price) > 1 << 20)
                    {
                        enc.encode_batch(
                            &probes,
                            &mut batch,
                            &mut labels,
                            &mut stage.rows,
                            &|| o.check(),
                        )?;
                        bytes = 0;
                    }
                    if batched && price <= 1 << 20 {
                        batch.push(q);
                        bytes += price;
                    } else {
                        stage.rows.push(enc.encode_quad(&q, &mut labels)?);
                    }
                    Ok(())
                })();
                if let Err(e) = step {
                    if !over {
                        sink_err = Some(e);
                    }
                    return Err(Error::Cancelled);
                }
                Ok(())
            });
            if over {
                tracing::debug!(
                    target: "sparkles::store",
                    "a bulk load exceeds its byte or row allowance and will retry without staging"
                );
                return Ok(None);
            }
            if let Some(e) = sink_err {
                return Err(SparqlLoadError::Store(e));
            }
            enc.encode_batch(&probes, &mut batch, &mut labels, &mut stage.rows, &|| {
                o.check()
            })
            .map_err(SparqlLoadError::Store)?;
            let p = res.map_err(|e| {
                classify_source_error(e, matches!(s.data, crate::io::SourceData::File(_)))
            })?;
            prefixes.extend(p);
            if let Some(t) = tracker {
                t.encoded((stage.rows.len() - counted) as u64, file);
                counted = stage.rows.len();
            }
        }
        stage.end_bnode = enc.next_bnode;
        stage.head_room = remaining + fork_bytes;
        Ok(Some(Parsed {
            quads: stage.rows.len() as u64,
            stage,
            prefixes,
        }))
    }

    /// Merge the stage into a generation and publish it as a bulk commit, staging again
    /// against the head while it moves (see the module's notes). `None` when the staged
    /// generation cannot be moved into the branch's directory, which lies on another
    /// filesystem than the stage: the caller loads the sources without a stage, with
    /// `hook` still in place.
    #[allow(clippy::too_many_arguments)]
    fn publish_staged(
        &self,
        parsed: Parsed,
        retained_stage_bytes: u64,
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: &mut Option<crate::guard::CommitHook<'_>>,
        skip_if_unchanged: bool,
        sources: &[Source],
    ) -> std::result::Result<Option<Receipt>, SparqlLoadError> {
        let Parsed {
            mut stage,
            prefixes,
            quads,
        } = parsed;
        let check = || o.check();
        let mut kinds: Vec<&'static str> = Vec::new();
        for attempt in 0..=OFF_LOCK_ATTEMPTS {
            let held = attempt == OFF_LOCK_ATTEMPTS;
            // the last attempt holds the writer lock from the reconciliation on
            let mut locked = if held {
                let w = self.bulk_writer(o).map_err(SparqlLoadError::Store)?;
                if w.poisoned {
                    return Err(SparqlLoadError::Store(Error::Poisoned));
                }
                let current = self.snapshot();
                if !stage.holds(&w, &current) {
                    let Some(rebased) = stage
                        .rebase(self, current, w.head, w.next_bnode, &check)
                        .map_err(SparqlLoadError::Store)?
                    else {
                        return Ok(None);
                    };
                    stage = rebased;
                }
                Some(w)
            } else {
                None
            };
            let built = self.build_staged(&stage, retained_stage_bytes, o, &mut kinds)?;
            #[cfg(test)]
            let _ = BEFORE_RECONCILE_FOR_TEST.try_with(|f| {
                if let Some(f) = f.borrow_mut().as_mut() {
                    f(attempt);
                }
            });
            let mut w = match locked.take() {
                Some(w) => w,
                None => match self.bulk_writer(o) {
                    Ok(w) => w,
                    Err(e) => {
                        self.discard_staged(built.0);
                        return Err(SparqlLoadError::Store(e));
                    }
                },
            };
            if w.poisoned {
                self.discard_staged(built.0);
                return Err(SparqlLoadError::Store(Error::Poisoned));
            }
            let current = self.snapshot();
            if !stage.holds(&w, &current) {
                // The head moved while the merge ran outside the lock: encode the stage
                // again against it, also outside the lock, and merge again.
                self.discard_staged(built.0);
                debug_assert!(!held, "the head cannot move while the lock is held");
                let (commit, next_bnode) = (w.head, w.next_bnode);
                drop(w);
                let Some(rebased) = stage
                    .rebase(self, current, commit, next_bnode, &check)
                    .map_err(SparqlLoadError::Store)?
                else {
                    return Ok(None);
                };
                stage = rebased;
                continue;
            }
            #[cfg(test)]
            let _ = LAST_STAGED_FOR_TEST
                .try_with(|c| *c.borrow_mut() = Some((kinds.clone(), attempt, held)));
            let (mut built, view) = built;
            // the store's bindings win over the sources', as in the unstaged build
            let mut combined = prefixes;
            combined.append(&mut built.meta.prefixes);
            built.meta.prefixes = combined;
            built.parsed = quads;
            return self.publish_staged_locked(
                &mut w,
                stage,
                &view,
                built,
                kind,
                o,
                hook,
                skip_if_unchanged,
                sources,
            );
        }
        unreachable!("the last attempt holds the writer lock")
    }

    /// Build the merged generation of `stage` in a new staging directory, without the
    /// writer lock unless the caller holds it. Returns it with the view whose ids its
    /// staged quads use.
    #[allow(clippy::type_complexity)]
    fn build_staged(
        &self,
        stage: &Stage,
        retained_stage_bytes: u64,
        o: &crate::guard::WriteOptions,
        kinds: &mut Vec<&'static str>,
    ) -> std::result::Result<(BuiltGeneration, Snapshot), SparqlLoadError> {
        let check = || o.check();
        let (delta, _) = stage.delta(&check).map_err(SparqlLoadError::Store)?;
        let view = stage.view(self, delta);
        self.failpoint("bulk-before-build-dir");
        let staged = StageDir::create(self).map_err(SparqlLoadError::Store)?;
        self.failpoint("staged-load-dir-created");
        let dir = staged.path.clone();
        let interrupt = self
            .build_interrupt(o, &dir)
            .unwrap_or_else(|| Arc::new(|| Ok(())));
        let built = (|| -> Result<IndexMeta> {
            let need = compaction::rebuild_disk_need(
                view.generation.disk_bytes(),
                view.generation.meta.quads,
                view.len(),
            );
            let volume = crate::disk::Reservation::new(
                &dir,
                self.opts.min_free_disk_bytes.unwrap_or(0),
                need,
            )?
            .building(&dir);
            let mut bopts = self.build_options(&view.generation);
            if let Some(budget) = bopts.memory_budget {
                let remaining = budget.saturating_sub(retained_stage_bytes);
                if remaining < MIN_BUILDER_BUDGET {
                    return Err(Error::BudgetExceeded(crate::error::Budget {
                        kind: crate::error::BudgetKind::Memory,
                        limit: budget,
                        requested: retained_stage_bytes.saturating_add(MIN_BUILDER_BUDGET),
                    }));
                }
                bopts.memory_budget = Some(remaining);
            }
            {
                // The stage owns its separate grant through publication. Price
                // all merge phases against the remaining build allowance.
                let _grant = Builder::admit_merge(&mut bopts, self.bulk_pool())?;
                #[cfg(test)]
                if let Some(bytes) = bopts.memory_budget {
                    LAST_STAGED_BUDGET_FOR_TEST.set(Some((
                        retained_stage_bytes,
                        bytes,
                        self.bulk_pool().map_or(0, |p| p.granted()),
                    )));
                }
                if let Some((meta, how)) = self.build_merged(
                    &view,
                    &dir,
                    stage.end_bnode,
                    &interrupt,
                    &bopts,
                    merge_progress(o),
                )? {
                    self.check_build_finished(o, &dir)?;
                    kinds.push(how);
                    return Ok(meta);
                }
            }
            kinds.push("reference");
            bopts.first_bnode = stage.end_bnode;
            let builder = Builder::admitted(&dir, bopts, self.bulk_pool())?
                .with_volume(volume)
                .with_interrupt(interrupt);
            #[cfg(test)]
            let _ = LAST_STAGED_BUDGET_FOR_TEST.try_with(|c| {
                c.set(Some((
                    retained_stage_bytes,
                    builder.memory_bytes() as u64,
                    self.bulk_pool().map_or(0, |p| p.granted()),
                )));
            });
            write_snapshot(&builder, &view, None, |_| Ok(true), &[])?;
            builder.add_prefixes(self.prefixes());
            let meta = builder.finish()?;
            self.check_build_finished(o, &dir)?;
            Ok(meta)
        })();
        match built {
            Ok(meta) => {
                let name = match &self.root {
                    Some(_) => dir
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    None => "mem".to_string(),
                };
                let (dir, tmp) = staged.keep();
                Ok((
                    BuiltGeneration {
                        dir,
                        name,
                        tmp,
                        meta,
                        sourced: None,
                        change_bytes: 0,
                        retained_extra: Vec::new(),
                        retained_runs: Vec::new(),
                        extra_over_cap: false,
                        parsed: 0,
                    },
                    view,
                ))
            }
            Err(e) => {
                drop(staged);
                if let Err(closed) = self.check_branch_writable() {
                    return Err(SparqlLoadError::Store(closed));
                }
                Err(SparqlLoadError::Store(e))
            }
        }
    }

    /// Remove the staging directory `dir` and count it in the quota again.
    fn remove_stage(&self, dir: &Path, marker_ready: bool) {
        if self.root.is_some() {
            if let Err(e) = remove_stage_dir(dir, marker_ready.then(|| self.owner_dataset_id())) {
                // its marker stays, so the next open reclaims what is left
                tracing::warn!(
                    target: "sparkles::store",
                    "could not remove {}, the build of a staged load that was not published: {e}",
                    dir.display()
                );
            }
            self.quota.unstage(dir);
        }
        self.quota.invalidate();
    }

    /// Remove a staged generation that will not be published.
    fn discard_staged(&self, built: BuiltGeneration) {
        drop(built.tmp);
        self.remove_stage(&built.dir, true);
    }

    /// Move the staged generation `built` into the generation namespace of the branch,
    /// with the writer lock held and the load ready to publish: it takes the next number
    /// above the live head and any number a compaction reserved. Every other generation
    /// above the live head is a rebuild that failed before `CURRENT` switched to it, since
    /// no rebuild can be writing one while the lock is held, and it is removed or set
    /// aside first (see [`crate::history::settle_unpublished_generations`]): left below the new
    /// `CURRENT`, the next open would read its `commit.json` as a committed historical
    /// generation. No existing directory is ever replaced. The rename is fenced against
    /// a forced deletion of the branch, so a deleted branch's directory is never made
    /// again.
    /// `false`, with nothing moved, when the stage lies on another filesystem than the
    /// branch's directory.
    fn place_staged(&self, built: &mut BuiltGeneration, w: &mut WriterState) -> Result<bool> {
        let Some(root) = &self.root else {
            return Ok(true);
        };
        let _fence = self.branching.sidecar_fence.read();
        self.check_branch_writable()?;
        if !root.is_dir() {
            return Err(crate::branch::no_such_branch(&self.branch_name()));
        }
        w.settle_compaction_cleanup(root)?;
        let live = commit::generation_number(&self.snapshot().generation.name);
        let reserved = self.compaction.reserved.load(Ordering::Relaxed);
        let n = live
            .max(reserved)
            .checked_add(1)
            .ok_or_else(|| Error::invalid("bulk generation number overflow"))?;
        // The directory a running compaction builds in stays. A compaction writes its
        // `commit.json` only under the writer lock, which this load holds, and removes it
        // before it releases the lock when the switch fails, so a reserved directory that
        // still has one is a compaction that failed with its metadata in place, whose
        // cleanup has not run yet. It is settled as any failed rebuild is, so that no
        // crash before that cleanup leaves it below the generation published here.
        let keep = if reserved > live {
            let name = format!("gen-{reserved:04}");
            match std::fs::symlink_metadata(root.join(&name).join("commit.json")) {
                Ok(_) => None,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(name),
                Err(e) => return Err(e.into()),
            }
        } else {
            None
        };
        crate::history::settle_unpublished_generations(
            root,
            self.dataset_id(),
            live,
            w.head.seq,
            keep.as_deref(),
        )?;

        let name = format!("gen-{n:04}");
        let dest = root.join(&name);
        match std::fs::symlink_metadata(&dest) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => {
                // the failed rebuild could be neither removed nor set aside
                return Err(Error::Conflict(format!(
                    "{} is an unpublished generation that could not be removed or set aside",
                    dest.display()
                )));
            }
        }
        match rename_stage(&built.dir, &dest) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => return Ok(false),
            Err(e) => return Err(e.into()),
        }
        self.quota.unstage(&built.dir);
        self.quota.invalidate();
        built.dir = dest;
        built.name = name;
        Ok(true)
    }

    /// Publish the merged generation `built` of `stage`, with the writer lock held and
    /// the head the one the stage was encoded against: the unstaged bulk commit's checks
    /// up to its build, then its publication.
    #[allow(clippy::too_many_arguments)]
    fn publish_staged_locked(
        &self,
        w: &mut WriterState,
        stage: Stage,
        view: &Snapshot,
        mut built: BuiltGeneration,
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: &mut Option<crate::guard::CommitHook<'_>>,
        skip_if_unchanged: bool,
        sources: &[Source],
    ) -> std::result::Result<Option<Receipt>, SparqlLoadError> {
        let snap = stage.head.clone();
        let refuse = |e: Error, built: BuiltGeneration| {
            self.discard_staged(built);
            Err(SparqlLoadError::Store(e))
        };
        // the checks `rebuild_locked_classified` makes before its build
        if let Err(e) = self.check_branch_writable() {
            return refuse(e, built);
        }
        if !skip_if_unchanged && let Err(e) = self.check_protected(kind) {
            return refuse(e, built);
        }
        let admitted = match self.capture_managed_admission(None) {
            Ok(a) => a,
            Err(e) => return refuse(e, built),
        };
        if let Err(e) = admitted.admit_ids(&snap, std::iter::empty(), None) {
            return refuse(e, built);
        }
        match admitted.fence() {
            Ok(None) => {}
            Ok(Some(_)) => {
                return refuse(
                    Error::Conflict(
                        "managed graphs were configured while the load was staged".into(),
                    ),
                    built,
                );
            }
            Err(e) => return refuse(e, built),
        }
        let configuration = admitted.configuration;
        let started = std::time::Instant::now();
        let prior = self.snapshot();
        let message = match o.message.as_ref() {
            Some(m) => match crate::annotations::validate_message(m) {
                Ok(m) => m,
                Err(e) => return refuse(e, built),
            },
            None => None,
        };
        // the durability the unstaged path makes sure of before its build
        let durable = (|| -> Result<()> {
            self.catalog.lock().sync()?;
            self.sync_change_log()?;
            #[cfg(feature = "text")]
            if let Some(ti) = self.text.load_full() {
                debug_assert!(
                    self.group.as_ref().is_some_and(|g| g.failed())
                        || ti.applied() <= self.current.load().commit
                );
                ti.checkpoint()?;
            }
            Ok(())
        })();
        if let Err(e) = durable {
            return refuse(e, built);
        }
        match self.place_staged(&mut built, w) {
            Ok(true) => {}
            Ok(false) => {
                tracing::debug!(
                    target: "sparkles::store",
                    "the staged generation is on another filesystem than the branch; the load runs without a stage"
                );
                self.discard_staged(built);
                return Ok(None);
            }
            Err(e) => return refuse(e, built),
        }
        if let Some(t) = o.load_tracker() {
            t.begin(LoadPhase::Writing);
        }
        // The load is ready to replace the generation: a running compaction gives up,
        // as it does once the unstaged path's build starts. Under `skip_if_unchanged`
        // the publication stops it only once the load is known to change quads.
        if !skip_if_unchanged {
            w.tap = None;
        }
        // A concurrent writer can empty the store before reconciliation.
        // In that case only the distinct new state supplies evidence.
        let mut extra_over_cap = false;
        let history_cap = self.bulk_change_cap();
        let history_byte_limit =
            history_cap.map_or(0, |_| changelog::change_bytes_for(&self.opts.build));
        if let Some(cap) = history_cap {
            built.change_bytes = history_byte_limit;
            let held = stage.rows.capacity().saturating_mul(size_of::<[Id; 4]>());
            extra_over_cap = stage.rows.len() as u64 > cap || held > built.change_bytes;
            if !prior.is_empty() && !extra_over_cap {
                built.change_bytes -= held;
                built.sourced = Some(Vec::new());
                built.retained_extra = stage.rows;
            } else {
                drop(stage.rows);
            }
        }
        let bulk = BulkCommit {
            hook: hook.take(),
            kind,
            net_del: 0,
            start_len: snap.len(),
            default_graph: sources_reach_default_graph(sources),
            admission: None,
            skip_if_unchanged,
            staged_prefixes: BTreeMap::new(),
            required_prefixes: BTreeSet::new(),
            prefix_edits: None,
            drop_all: false,
        };
        self.publish_bulk_generation(
            w,
            &snap,
            view,
            built,
            BulkPublish {
                txn_log: None,
                o,
                as_new_branch: false,
                bulk,
                configuration,
                started,
                prior,
                message,
                dry: None,
                history_byte_limit,
                extra_over_cap,
                has_extra_runs: false,
                drop_graphs: &[],
                prior_dropped: None,
            },
        )
        .map(|(_, receipt, _)| Some(receipt))
    }
}

#[cfg(test)]
#[path = "staged_load_tests.rs"]
mod tests;

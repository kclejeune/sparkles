//! Versioned, crash-safe on-disk persistence for kept OWL classifications
//! (spec F24, roadmap item 1495).
//!
//! Each persistent dataset or branch stores at most one file per `(assertions, el_only)`
//! slot under `<store_root>/kept-classification/`. In-memory stores (`store.root() == None`)
//! never touch disk.
//!
//! # On-disk format (`SPKCLSF\0`, version 2)
//!
//! ```text
//! [0..8]    magic:       b"SPKCLSF\0"
//! [8..12]   version:     u32 LE  (sparkles_core::formats::KEPT_CLASSIFICATION.writes)
//! [12..20]  body_len:    u64 LE  (exact bytes following the 52-byte header)
//! [20..52]  body_sha256: [u8; 32] (SHA-256 of body bytes [52..52 + body_len])
//! [52..]    body:        pinning & provenance, stats & outcome, unmapped/incomplete/excluded,
//!                        taxonomy nodes + sorted lookup table, and (v2) browsing entailments
//! ```
//!
//! Version validation runs immediately after reading the 12-byte magic+version prefix,
//! before checking body length or SHA-256. Any version this build does not read is refused
//! with [`Error::Unsupported`] and the on-disk file is never modified or deleted. Writes
//! also refuse to overwrite an existing file carrying an unknown version.
//!
//! Writes stream through a temporary file in the same directory, flush, patch the 52-byte
//! header, call `sync_all`, atomically rename over the slot file and sync the directory.
//! Reads stream through a `BufReader` + `Sha256` without double-buffering the whole file,
//! check every count against remaining body bytes, charge `Memory` via checked arithmetic
//! before allocating, poll caller cancellation/deadline cooperatively, verify exact EOF and
//! SHA-256 digest, and check all `Taxonomy` structural invariants before returning.

mod browsing;

use super::super::check;
use super::super::classify::ClassifiedExclusions;
use super::{InputKey, KeptClassification, Provenance, cache_parent, retention_cap};
use crate::error::{Error, Result};
use crate::sparql::QueryOptions;
use crate::store::Snapshot;
use crate::{Budget, BudgetKind};
use oxrdf::{BlankNode, Literal, NamedNode, NamedOrBlankNode, Term, Triple};
use sha2::{Digest, Sha256};
use sparkles_core::formats::KEPT_CLASSIFICATION;
use sparkles_core::sparql::pool::QueryPool;
use sparkles_owl::Class;
use sparkles_owl::classify::{
    Classification, Consistency, Excluded, Gap, OutsideEl, Stats, Taxonomy, TaxonomyNode, Tier,
    UNMAPPED_LISTED, Unmapped,
};
use sparkles_reasoner::inputs::Import;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use uuid::Uuid;

/// Subdirectory inside a persistent store root holding persisted kept classifications.
pub(crate) const DIR: &str = "kept-classification";

/// Magic bytes starting every persisted kept classification file.
pub(crate) const MAGIC: [u8; 8] = *b"SPKCLSF\0";

/// Format version written by this build (registered as [`KEPT_CLASSIFICATION`]).
pub(crate) const VERSION: u32 = KEPT_CLASSIFICATION.writes;

/// Fixed envelope length: magic (8) + version (4) + body_len (8) + sha256 (32).
const HEADER_LEN: usize = 8 + 4 + 8 + 32;

/// Polling cadence during encode/decode loops.
const POLL_EVERY: usize = 1024;

/// Maximum nesting depth for RDF 1.2 triple terms in `Unmapped::triples`.
const MAX_TERM_DEPTH: usize = 64;

/// Maximum JSON nesting depth allowed when decoding persisted excluded OWL axioms.
/// `serde_json` also enforces its default 128-level recursion limit (without the
/// `unbounded_depth` feature), so an excluded axiom nested beyond 128 JSON levels degrades
/// cleanly to a reload miss rather than risking stack overflow.
const MAX_JSON_DEPTH: usize = 128;

/// Chunk size for cooperative cancellation/deadline polling inside large strings and I/O.
const IO_POLL_CHUNK: usize = 64 * 1024;

/// Polling cadence inside the streaming JSON value visitor.
const JSON_POLL_EVERY: usize = 256;

/// Monotonic per-process temp-file suffix so concurrent writers never collide.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_STAGE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    pub(super) static AFTER_STAGE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    pub(super) static RETAINED_EXCLUSION_POLL: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
    pub(super) static TYPED_DECODE_POLL: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
}

/// Identifies one kept classification slot by `(assertions, el_only)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SlotKey {
    pub assertions: bool,
    pub el_only: bool,
}

impl SlotKey {
    pub const fn new(assertions: bool, el_only: bool) -> Self {
        Self {
            assertions,
            el_only,
        }
    }

    pub const fn terminology(el_only: bool) -> Self {
        Self {
            assertions: false,
            el_only,
        }
    }

    pub const fn index(self) -> usize {
        ((self.assertions as usize) << 1) | (self.el_only as usize)
    }

    pub const fn file_name(self) -> &'static str {
        match (self.assertions, self.el_only) {
            (false, false) => "terminology-default.bin",
            (false, true) => "terminology-el-only.bin",
            (true, false) => "assertions-default.bin",
            (true, true) => "assertions-el-only.bin",
        }
    }

    pub fn path_in(self, root: &Path) -> PathBuf {
        root.join(DIR).join(self.file_name())
    }
}

/// Snapshot identity pinned alongside a kept classification so restarts never serve a
/// snapshot from another generation or mismatched store state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SnapshotPin {
    pub generation: String,
    pub quad_count: u64,
    pub dvocab_len: u64,
}

impl SnapshotPin {
    pub(crate) fn of(snap: &Snapshot) -> Self {
        Self {
            generation: snap.generation.name.clone(),
            quad_count: snap.len(),
            dvocab_len: snap.dvocab_len,
        }
    }

    pub(crate) fn owned_bytes(&self) -> usize {
        self.generation.capacity()
    }
}

/// Outcome of reading a persisted slot from disk.
pub(crate) enum LoadOutcome {
    /// No file exists for this slot.
    NotFound,
    /// A valid-version file exists, but it is pinned to another dataset, branch,
    /// generation or state at this commit.
    MismatchedPin,
    /// A valid-version file exists for this store/generation, but its normalized
    /// [`InputKey`] scope does not match the caller's request (stopped before decoding
    /// heavy sections; retryable for a later matching request).
    MismatchedScope,
    /// Successfully decoded, verified and memory-admitted publication.
    Loaded(Box<KeptClassification>),
}

// ----------------------------------------------------------------------- writing -------

/// Removes a temporary file on drop unless disarmed after a successful atomic rename.
struct TempGuard<'a> {
    store: &'a crate::store::Store,
    path: Option<PathBuf>,
}

impl<'a> TempGuard<'a> {
    fn new(store: &'a crate::store::Store, path: PathBuf) -> Self {
        Self {
            store,
            path: Some(path),
        }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempGuard<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
        self.store.invalidate_quota();
    }
}

/// The sink beneath the I/O buffer, so reservations cover growth on disk.
struct SidecarFile<'a> {
    file: File,
    store: &'a crate::store::Store,
    dir: &'a Path,
}

impl Write for SidecarFile<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let bytes = &bytes[..bytes.len().min(IO_POLL_CHUNK)];
        self.store
            .write_sidecar_chunk(self.dir, &mut self.file, bytes)
            .map_err(|err| match err {
                Error::Io(err) => err,
                other => io::Error::other(other),
            })
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

struct HashingWriter<W: Write> {
    inner: W,
    hash: Sha256,
    written: u64,
    max_bytes: u64,
    cap_kind: BudgetKind,
}

impl<W: Write> HashingWriter<W> {
    fn new(inner: W, max_bytes: u64, cap_kind: BudgetKind) -> Self {
        Self {
            inner,
            hash: Sha256::new(),
            written: 0,
            max_bytes,
            cap_kind,
        }
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        let next = self.written.saturating_add(bytes.len() as u64);
        if next > self.max_bytes {
            return Err(Error::BudgetExceeded(Budget {
                kind: self.cap_kind,
                limit: self.max_bytes,
                requested: next,
            }));
        }
        self.inner.write_all(bytes)?;
        self.hash.update(bytes);
        self.written = next;
        Ok(())
    }

    fn write_u8(&mut self, v: u8) -> Result<()> {
        self.write_bytes(&[v])
    }

    fn write_u16(&mut self, v: u16) -> Result<()> {
        self.write_bytes(&v.to_le_bytes())
    }

    fn write_u32(&mut self, v: u32) -> Result<()> {
        self.write_bytes(&v.to_le_bytes())
    }

    fn write_u64(&mut self, v: u64) -> Result<()> {
        self.write_bytes(&v.to_le_bytes())
    }

    fn write_varint(&mut self, mut v: u64) -> Result<()> {
        let mut buf = [0u8; 10];
        let mut i = 0usize;
        while v >= 0x80 {
            buf[i] = (v as u8 & 0x7f) | 0x80;
            v >>= 7;
            i += 1;
        }
        buf[i] = v as u8;
        self.write_bytes(&buf[..=i])
    }

    fn write_str(&mut self, s: &str) -> Result<()> {
        self.write_varint(s.len() as u64)?;
        self.write_bytes(s.as_bytes())
    }

    fn write_opt_str(&mut self, s: Option<&str>) -> Result<()> {
        match s {
            Some(v) => {
                self.write_u8(1)?;
                self.write_str(v)
            }
            None => self.write_u8(0),
        }
    }

    fn write_str_slice(&mut self, items: &[String], opts: &QueryOptions) -> Result<()> {
        self.write_varint(items.len() as u64)?;
        for (i, item) in items.iter().enumerate() {
            if i.is_multiple_of(POLL_EVERY) {
                check(opts)?;
            }
            self.write_str(item)?;
        }
        Ok(())
    }

    fn write_triple(&mut self, t: &Triple, depth: usize) -> Result<()> {
        if depth > MAX_TERM_DEPTH {
            return Err(Error::invalid(
                "unmapped triple exceeds maximum nesting depth",
            ));
        }
        match &t.subject {
            NamedOrBlankNode::NamedNode(n) => {
                self.write_u8(0)?;
                self.write_str(n.as_str())?;
            }
            NamedOrBlankNode::BlankNode(b) => {
                self.write_u8(1)?;
                self.write_str(b.as_str())?;
            }
        }
        self.write_str(t.predicate.as_str())?;
        self.write_term(&t.object, depth)
    }

    fn write_term(&mut self, term: &Term, depth: usize) -> Result<()> {
        if depth > MAX_TERM_DEPTH {
            return Err(Error::invalid(
                "unmapped term exceeds maximum nesting depth",
            ));
        }
        match term {
            Term::NamedNode(n) => {
                self.write_u8(0)?;
                self.write_str(n.as_str())
            }
            Term::BlankNode(b) => {
                self.write_u8(1)?;
                self.write_str(b.as_str())
            }
            Term::Literal(l) => {
                if let Some(lang) = l.language() {
                    self.write_u8(3)?;
                    self.write_str(l.value())?;
                    self.write_str(lang)
                } else if l.datatype().as_str() == sparkles_owl::vocab::XSD_STRING {
                    self.write_u8(2)?;
                    self.write_str(l.value())
                } else {
                    self.write_u8(4)?;
                    self.write_str(l.value())?;
                    self.write_str(l.datatype().as_str())
                }
            }
            Term::Triple(tr) => {
                self.write_u8(5)?;
                self.write_triple(tr, depth + 1)
            }
        }
    }
}

enum ExistingTarget {
    /// Target does not exist or holds a readable corrupt/older/same-commit file that may
    /// be replaced; carries the existing file size in bytes (0 if absent).
    Overwritable(u64),
    /// Target already holds a valid v1 publication for a strictly newer commit in the
    /// same store and generation, so writing an older commit must be skipped.
    NewerCommitPresent,
}

/// Inspect `target` before writing a replacement.
///
/// - Fails closed on any I/O or non-regular-file error so an unreadable future-format
///   file can never be overwritten via directory permissions alone.
/// - Refuses any readable file carrying our magic plus an unsupported format version with
///   [`Error::Unsupported`].
/// - Detects when a valid readable v1 file in the same store and generation already
///   persists a strictly newer commit (up to `head_commit`) so persistence stays monotonic.
fn inspect_existing_target(
    target: &Path,
    publication: &KeptClassification,
    head_commit: u64,
) -> Result<ExistingTarget> {
    let mut file = match open_regular_nonblock(target)? {
        Some(f) => f,
        None => return Ok(ExistingTarget::Overwritable(0)),
    };
    let existing_len = file.metadata()?.len();
    let mut prefix = [0u8; 12];
    match file.read_exact(&mut prefix) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            // Readable file shorter than the 12-byte magic+version prefix: corrupt/truncated.
            return Ok(ExistingTarget::Overwritable(existing_len));
        }
        Err(e) => return Err(Error::Io(e)),
    }
    if prefix[..8] != MAGIC {
        return Ok(ExistingTarget::Overwritable(existing_len));
    }
    let version = u32::from_le_bytes(prefix[8..12].try_into().expect("4-byte version"));
    KEPT_CLASSIFICATION.check(&target.display().to_string(), version, None)?;

    // Readable v1 file: check if it already persists a strictly newer commit in the same
    // dataset, branch store and generation.
    let mut rest_hdr = [0u8; HEADER_LEN - 12];
    match file.read_exact(&mut rest_hdr) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            return Ok(ExistingTarget::Overwritable(existing_len));
        }
        Err(e) => return Err(Error::Io(e)),
    }
    let body_len = u64::from_le_bytes(rest_hdr[0..8].try_into().expect("8-byte length"));
    if (HEADER_LEN as u64).checked_add(body_len) != Some(existing_len) {
        return Ok(ExistingTarget::Overwritable(existing_len));
    }
    let mut r = HashingReader::new(StackBufReader::new(file.take(body_len)), body_len);
    let _existing_id = match r.read_uuid() {
        Ok(id) => id,
        Err(Error::Corrupt(_)) => return Ok(ExistingTarget::Overwritable(existing_len)),
        Err(e) => return Err(e),
    };
    let existing_family = match r.read_uuid() {
        Ok(id) => id,
        Err(Error::Corrupt(_)) => return Ok(ExistingTarget::Overwritable(existing_len)),
        Err(e) => return Err(e),
    };
    let existing_store = match r.read_uuid() {
        Ok(id) => id,
        Err(Error::Corrupt(_)) => return Ok(ExistingTarget::Overwritable(existing_len)),
        Err(e) => return Err(e),
    };
    let existing_commit = match r.read_u64() {
        Ok(c) => c,
        Err(Error::Corrupt(_)) => return Ok(ExistingTarget::Overwritable(existing_len)),
        Err(e) => return Err(e),
    };
    let mut scratch_mem = crate::reasoning::memory::Memory::new(Some(4096), None);
    let existing_gen = match r.read_string(&mut scratch_mem, &QueryOptions::default()) {
        Ok(g) => g,
        Err(Error::Corrupt(_) | Error::BudgetExceeded(_)) => {
            return Ok(ExistingTarget::Overwritable(existing_len));
        }
        Err(e) => return Err(e),
    };
    if existing_family == publication.source.input.family_id
        && existing_store == publication.source.input.bound_store_id
        && existing_gen == publication.pin.generation
        && existing_commit > publication.source.commit
        && existing_commit <= head_commit
    {
        return Ok(ExistingTarget::NewerCommitPresent);
    }
    Ok(ExistingTarget::Overwritable(existing_len))
}

/// Atomically persist `publication` for `slot` under `store`'s root `kept-classification/`.
///
/// Fenced against branch deletion/retirement, budgeted against the store's disk quota and
/// free-space reserve, monotonic per slot commit in a generation, and fail-closed against
/// unreadable or unknown-version target files.
pub(crate) fn write_slot(
    store: &crate::store::Store,
    slot: SlotKey,
    publication: &KeptClassification,
    opts: &QueryOptions,
) -> Result<()> {
    check(opts)?;
    let head_commit = store.snapshot().commit;
    store.with_sidecar_write_fence(|root| {
        let dir = root.join(DIR);
        let target = dir.join(slot.file_name());
        let mut old_target_bytes = if dir.exists() {
            match inspect_existing_target(&target, publication, head_commit)? {
                ExistingTarget::Overwritable(len) => len,
                ExistingTarget::NewerCommitPresent => return Ok(()),
            }
        } else {
            0
        };

        // Check dataset quota and free-space reserve before creating directories or temp files.
        let disk_headroom = store.sidecar_write_headroom(root)?;
        if let Some(avail) = disk_headroom
            && avail < HEADER_LEN as u64
        {
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::DatasetBytes,
                limit: store.quota().max_bytes.unwrap_or(avail),
                requested: HEADER_LEN as u64,
            }));
        }

        // Never call `create_dir_all`: only create the immediate `kept-classification`
        // child directory when the store root itself exists.
        let created_dir = match std::fs::create_dir(&dir) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                // Re-inspect if the directory appeared concurrently.
                if old_target_bytes == 0 {
                    match inspect_existing_target(&target, publication, head_commit)? {
                        ExistingTarget::Overwritable(len) => old_target_bytes = len,
                        ExistingTarget::NewerCommitPresent => return Ok(()),
                    }
                }
                false
            }
            Err(e) => return Err(Error::Io(e)),
        };

        #[cfg(test)]
        if let Some(before) = BEFORE_STAGE.with(|hook| hook.borrow_mut().take()) {
            before();
        }

        let tmp_name = format!(
            ".{}.tmp-{}-{}",
            slot.file_name(),
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let tmp = dir.join(tmp_name);
        let mut guard = TempGuard::new(store, tmp.clone());

        let write_result = (|| -> Result<()> {
            let mut sink = SidecarFile {
                file: OpenOptions::new().write(true).create_new(true).open(&tmp)?,
                store,
                dir: &dir,
            };
            sink.write_all(&[0u8; HEADER_LEN])?;

            let mem_cap = retention_cap() as u64;
            let (max_bytes, cap_kind) = match disk_headroom {
                Some(avail) if avail.saturating_sub(HEADER_LEN as u64) < mem_cap => (
                    avail.saturating_sub(HEADER_LEN as u64),
                    BudgetKind::DatasetBytes,
                ),
                _ => (mem_cap, BudgetKind::Memory),
            };
            let mut w = HashingWriter::new(
                BufWriter::with_capacity(IO_POLL_CHUNK, sink),
                max_bytes,
                cap_kind,
            );

            encode_body(&mut w, slot, publication, opts)?;

            let body_len = w.written;
            let digest: [u8; 32] = w.hash.finalize().into();
            w.inner.flush()?;
            let mut file = w
                .inner
                .into_inner()
                .map_err(|e| Error::Io(e.into_error()))?
                .file;

            let mut header = [0u8; HEADER_LEN];
            header[0..8].copy_from_slice(&MAGIC);
            header[8..12].copy_from_slice(&VERSION.to_le_bytes());
            header[12..20].copy_from_slice(&body_len.to_le_bytes());
            header[20..52].copy_from_slice(&digest);
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&header)?;
            file.sync_all()?;
            drop(file);

            #[cfg(test)]
            if let Some(after) = AFTER_STAGE.with(|hook| hook.borrow_mut().take()) {
                after();
            }

            // The branch fence protects the directory. The nonblocking writer pin also
            // excludes head publication, including a pending group commit or compaction.
            store.check_sidecar_replace(&dir, old_target_bytes)?;
            {
                let Some(_head) = store.try_pin_published_writer() else {
                    return Ok(());
                };
                let live = store.snapshot();
                if live.commit != publication.source.commit
                    || live.generation.name != publication.pin.generation
                {
                    return Ok(());
                }
                check(opts)?;
                std::fs::rename(&tmp, &target)?;
                guard.disarm();
            }
            sync_dir(&dir)?;
            if created_dir {
                sync_dir(root)?;
            }
            Ok(())
        })();

        // Drop guard first so any abandoned temp file is unlinked before invalidating quota.
        let abandoned = guard.path.is_some();
        drop(guard);
        if created_dir && abandoned {
            let _ = std::fs::remove_dir(&dir);
        }
        // Write implements io::Write, so recover any quota refusal from the sink.
        write_result.map_err(|err| match err {
            Error::Io(err) if err.get_ref().is_some_and(|inner| inner.is::<Error>()) => {
                *err.into_inner().unwrap().downcast::<Error>().unwrap()
            }
            other => other,
        })
    })?;
    Ok(())
}

fn encode_body<W: Write>(
    w: &mut HashingWriter<W>,
    slot: SlotKey,
    p: &KeptClassification,
    opts: &QueryOptions,
) -> Result<()> {
    let src = &p.source;
    let cl = &p.classification;
    debug_assert_eq!(src.assertions, slot.assertions);
    debug_assert_eq!(src.el_only, slot.el_only);

    // Section 1: Pinning & Provenance
    w.write_bytes(p.id.as_bytes())?;
    w.write_bytes(src.input.family_id.as_bytes())?;
    w.write_bytes(src.input.bound_store_id.as_bytes())?;
    w.write_u64(src.commit)?;
    w.write_str(&p.pin.generation)?;
    w.write_u64(p.pin.quad_count)?;
    w.write_u64(p.pin.dvocab_len)?;

    let flags: u8 = u8::from(src.assertions)
        | (u8::from(src.el_only) << 1)
        | (u8::from(src.partial_requested) << 2)
        | (u8::from(cl.consistent) << 4)
        | (u8::from(cl.complete) << 5)
        | (u8::from(cl.complete_for_taken) << 6)
        | (u8::from(cl.unmapped.truncated) << 7);
    w.write_u8(flags)?;

    let imports_code: u8 = match src.input.imports {
        "none" => 0,
        "dataset" => 1,
        "fetch" => 2,
        other => {
            return Err(Error::invalid(format!(
                "unsupported imports mode '{other}' for persistence"
            )));
        }
    };
    let read_mode_code: u8 = match src.input.mode {
        "lenient" => 0,
        "strict" => 1,
        other => {
            return Err(Error::invalid(format!(
                "unsupported ontology mode '{other}' for persistence"
            )));
        }
    };
    let expansion_code: u8 = match src.expansion {
        "cautious" => 0,
        "eager" => 1,
        other => {
            return Err(Error::invalid(format!(
                "unsupported expansion '{other}' for persistence"
            )));
        }
    };
    let consistency_code: u8 = match cl.consistency {
        Consistency::Consistent => 0,
        Consistency::Inconsistent => 1,
        Consistency::Unknown => 2,
    };
    let tier_code: u8 = match cl.stats.tier {
        Tier::El => 0,
        Tier::Horn => 1,
        Tier::Disjunctive => 2,
    };
    w.write_u8(imports_code)?;
    w.write_u8(read_mode_code)?;
    w.write_u8(expansion_code)?;
    w.write_u8(consistency_code)?;
    w.write_u8(tier_code)?;
    w.write_u64(src.input.import_targets)?;

    w.write_str_slice(&src.input.graphs, opts)?;
    w.write_str_slice(&src.resolved, opts)?;
    w.write_varint(src.requested as u64)?;
    w.write_varint(src.imports.len() as u64)?;
    for (i, imp) in src.imports.iter().enumerate() {
        if i.is_multiple_of(POLL_EVERY) {
            check(opts)?;
        }
        w.write_str(&imp.iri)?;
        w.write_opt_str(imp.location.as_deref())?;
        w.write_opt_str(imp.graph.as_deref())?;
    }
    w.write_str_slice(&src.warnings, opts)?;
    w.write_str(&src.input_fingerprint)?;
    w.write_str(&src.source_fingerprint)?;
    w.write_str(&p.content_fingerprint)?;

    // Section 2: Classification Stats & Outcome
    let s = &cl.stats;
    let stats_flags: u16 = u16::from(s.coverage_over)
        | (u16::from(s.coverage_stopped) << 1)
        | (u16::from(s.horn_over_budget) << 2)
        | (u16::from(s.dl_counting_over) << 3)
        | (u16::from(s.dl_rooted_over) << 4)
        | (u16::from(s.dl_rooted_declined) << 5)
        | (u16::from(s.dl_attempt_over) << 6)
        | (u16::from(s.dl_over_budget) << 7);
    w.write_u16(stats_flags)?;
    w.write_varint(s.unmapped as u64)?;
    w.write_varint(s.outside_el.horn as u64)?;
    w.write_varint(s.outside_el.disjunctive as u64)?;
    w.write_varint(s.outside_el.global as u64)?;
    w.write_varint(s.outside_el.taken as u64)?;
    w.write_varint(s.contexts as u64)?;
    w.write_varint(s.conclusions as u64)?;
    w.write_varint(s.conjunctions as u64)?;
    w.write_varint(s.horn_ranges_left_out as u64)?;
    w.write_varint(s.clauses as u64)?;
    w.write_varint(s.dl_contexts as u64)?;
    w.write_varint(s.dl_stored as u64)?;
    w.write_varint(s.dl_work as u64)?;
    w.write_varint(s.dl_tests as u64)?;
    w.write_varint(s.dl_tests_held as u64)?;

    // Section 3: Unmapped Sample, Incomplete Classes & Excluded Axioms
    w.write_varint(cl.unmapped.count as u64)?;
    w.write_varint(cl.unmapped.triples.len() as u64)?;
    for t in &cl.unmapped.triples {
        w.write_triple(t, 0)?;
    }

    w.write_varint(cl.incomplete.len() as u64)?;
    for (i, c) in cl.incomplete.iter().enumerate() {
        if i.is_multiple_of(POLL_EVERY) {
            check(opts)?;
        }
        w.write_str(c.as_str())?;
    }

    w.write_varint(p.excluded.len() as u64)?;
    for (i, e) in p.excluded.iter().enumerate() {
        if i.is_multiple_of(POLL_EVERY) {
            check(opts)?;
        }
        let ax = sparkles_owl::Axiom::new(e.axiom.clone());
        let json = serde_json::to_string(&sparkles_owl::json::axiom(&ax))
            .map_err(|err| Error::invalid(format!("serialize excluded axiom: {err}")))?;
        w.write_str(&json)?;
        match &e.gap {
            Gap::Outside { rule, message } => {
                w.write_u8(0)?;
                w.write_str(rule)?;
                w.write_str(message)?;
            }
            Gap::Partial(why) => {
                debug_assert!(
                    sparkles_owl::classify::known_partial_reason(why).is_some(),
                    "unregistered Gap::Partial reason in persisted classification: {why}"
                );
                w.write_u8(1)?;
                w.write_str(why)?;
            }
        }
    }

    // Section 4: Taxonomy
    let nodes = cl.taxonomy.nodes();
    w.write_varint(nodes.len() as u64)?;
    for (i, node) in nodes.iter().enumerate() {
        if i.is_multiple_of(POLL_EVERY) {
            check(opts)?;
        }
        w.write_varint(node.classes.len() as u64)?;
        for (j, c) in node.classes.iter().enumerate() {
            if j.is_multiple_of(POLL_EVERY) {
                check(opts)?;
            }
            w.write_str(c.as_str())?;
        }
        w.write_varint(node.parents.len() as u64)?;
        for (j, &parent) in node.parents.iter().enumerate() {
            if j.is_multiple_of(POLL_EVERY) {
                check(opts)?;
            }
            w.write_varint(parent as u64)?;
        }
        w.write_varint(node.children.len() as u64)?;
        for (j, &child) in node.children.iter().enumerate() {
            if j.is_multiple_of(POLL_EVERY) {
                check(opts)?;
            }
            w.write_varint(child as u64)?;
        }
    }
    let at = cl.taxonomy.lookup_entries();
    w.write_varint(at.len() as u64)?;
    for (i, &(n, k)) in at.iter().enumerate() {
        if i.is_multiple_of(POLL_EVERY * 4) {
            check(opts)?;
        }
        w.write_u32(n)?;
        w.write_u32(k)?;
    }
    browsing::write(w, &p.entailments, opts)
}

// ----------------------------------------------------------------------- reading -------

/// Small zero-heap stack-buffered reader used for the short Section 1 prefix before
/// verifying `InputKey` so mismatched scopes never allocate or charge a 64 KiB heap buffer.
struct StackBufReader<R> {
    inner: R,
    buf: [u8; 4096],
    pos: usize,
    len: usize,
}

impl<R> StackBufReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            buf: [0u8; 4096],
            pos: 0,
            len: 0,
        }
    }
}

impl<R: Read> Read for StackBufReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.len {
            let n = (self.len - self.pos).min(out.len());
            out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            return Ok(n);
        }
        if out.len() >= self.buf.len() {
            return self.inner.read(out);
        }
        let n = self.inner.read(&mut self.buf)?;
        self.pos = 0;
        self.len = n;
        let copy = n.min(out.len());
        out[..copy].copy_from_slice(&self.buf[..copy]);
        self.pos = copy;
        Ok(copy)
    }
}

/// Bounded streaming `Read` adapter over a length-prefixed JSON payload inside
/// [`HashingReader`], updating the SHA-256 hash in place and polling cancellation/deadlines.
struct LimitedHashingReader<'a, R: Read> {
    inner: &'a mut HashingReader<R>,
    left: usize,
    opts: &'a QueryOptions,
    since_poll: usize,
    stop_err: &'a mut Option<Error>,
}

impl<R: Read> Read for LimitedHashingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        if self.since_poll >= IO_POLL_CHUNK {
            self.since_poll = 0;
            if let Err(err) = check(self.opts) {
                *self.stop_err = Some(err);
                return Err(io::Error::other("stopped"));
            }
        }
        let take = buf.len().min(self.left).min(IO_POLL_CHUNK);
        let n = self.inner.inner.read(&mut buf[..take])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "kept classification excluded axiom JSON truncated",
            ));
        }
        self.inner.hash.update(&buf[..n]);
        self.inner.remaining -= n as u64;
        self.left -= n;
        self.since_poll += n;
        Ok(n)
    }
}

/// Streaming `serde_json::Value` deserializer that admits every node, string, sequence slot
/// and map entry to `mem` BEFORE allocating it, bounds nesting depth to [`MAX_JSON_DEPTH`],
/// and polls `opts` cancellation/deadlines cooperatively.
struct BudgetedValue<'a> {
    mem: &'a mut crate::reasoning::memory::Memory,
    opts: &'a QueryOptions,
    steps: &'a mut usize,
    depth: usize,
    stop_err: &'a mut Option<Error>,
}

impl<'a> BudgetedValue<'a> {
    fn tick<E: serde::de::Error>(&mut self) -> std::result::Result<(), E> {
        if (*self.steps).is_multiple_of(JSON_POLL_EVERY)
            && let Err(err) = check(self.opts)
        {
            *self.stop_err = Some(err);
            return Err(E::custom("stopped"));
        }
        *self.steps += 1;
        Ok(())
    }

    fn charge<E: serde::de::Error>(&mut self, bytes: u64) -> std::result::Result<(), E> {
        if let Err(err) = self.mem.grow(bytes) {
            *self.stop_err = Some(err);
            return Err(E::custom("memory budget exceeded"));
        }
        Ok(())
    }

    fn enter<E: serde::de::Error>(&self) -> std::result::Result<usize, E> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(E::custom(
                "excluded axiom JSON exceeds maximum nesting depth",
            ));
        }
        Ok(self.depth + 1)
    }
}

impl<'de> serde::de::DeserializeSeed<'de> for BudgetedValue<'_> {
    type Value = serde_json::Value;

    fn deserialize<D>(mut self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        self.tick()?;
        deserializer.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for BudgetedValue<'_> {
    type Value = serde_json::Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E: serde::de::Error>(self, v: bool) -> std::result::Result<Self::Value, E> {
        Ok(serde_json::Value::Bool(v))
    }

    fn visit_i64<E: serde::de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
        Ok(serde_json::Value::Number(v.into()))
    }

    fn visit_u64<E: serde::de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
        Ok(serde_json::Value::Number(v.into()))
    }

    fn visit_f64<E: serde::de::Error>(self, v: f64) -> std::result::Result<Self::Value, E> {
        Ok(serde_json::Number::from_f64(v)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null))
    }

    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(serde_json::Value::Null)
    }

    fn visit_none<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(serde_json::Value::Null)
    }

    fn visit_str<E: serde::de::Error>(mut self, v: &str) -> std::result::Result<Self::Value, E> {
        self.charge(v.len() as u64)?;
        Ok(serde_json::Value::String(v.to_owned()))
    }

    fn visit_string<E: serde::de::Error>(
        mut self,
        v: String,
    ) -> std::result::Result<Self::Value, E> {
        self.charge(v.len() as u64)?;
        Ok(serde_json::Value::String(v))
    }

    fn visit_seq<A>(mut self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: serde::de::SeqAccess<'de>,
    {
        let next_depth = self.enter()?;
        let mut out = Vec::new();
        while let Some(elem) = seq.next_element_seed(BudgetedValue {
            mem: self.mem,
            opts: self.opts,
            steps: self.steps,
            depth: next_depth,
            stop_err: self.stop_err,
        })? {
            let item_bytes = size_of::<serde_json::Value>();
            let cap = out.capacity();
            let next = sparkles_budget::sizes::vec_grown(cap, out.len(), 1, item_bytes);
            if next != cap {
                self.charge(
                    checked_mul_u64(next - cap, item_bytes).map_err(serde::de::Error::custom)?,
                )?;
                out.reserve_exact(next - out.len());
            }
            out.push(elem);
        }
        Ok(serde_json::Value::Array(out))
    }

    fn visit_map<A>(mut self, mut map: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        let next_depth = self.enter()?;
        let mut out = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            self.tick()?;
            // The scratch allowance covers the owned key until this charge takes over.
            self.charge(key.capacity() as u64)?;
            if !out.contains_key(&key) {
                use serde_json::Value;
                use sparkles_budget::sizes::btree_map_bytes;
                let nodes = btree_map_bytes::<String, Value>(out.len() + 1)
                    - btree_map_bytes::<String, Value>(out.len());
                self.charge(nodes as u64)?;
            }
            let val = map.next_value_seed(BudgetedValue {
                mem: self.mem,
                opts: self.opts,
                steps: self.steps,
                depth: next_depth,
                stop_err: self.stop_err,
            })?;
            out.insert(key, val);
        }
        Ok(serde_json::Value::Object(out))
    }
}

struct HashingReader<R: Read> {
    inner: R,
    hash: Sha256,
    remaining: u64,
}

impl<R: Read> HashingReader<R> {
    fn new(inner: R, body_len: u64) -> Self {
        Self {
            inner,
            hash: Sha256::new(),
            remaining: body_len,
        }
    }

    fn read_exact_bytes(&mut self, buf: &mut [u8]) -> Result<()> {
        let len = buf.len() as u64;
        if len > self.remaining {
            return Err(Error::Corrupt(
                "kept classification ended unexpectedly".into(),
            ));
        }
        self.inner.read_exact(buf).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                Error::Corrupt("kept classification truncated".into())
            } else {
                Error::Io(e)
            }
        })?;
        self.hash.update(buf);
        self.remaining -= len;
        Ok(())
    }

    fn read_exact_bytes_polled(&mut self, buf: &mut [u8], opts: &QueryOptions) -> Result<()> {
        let len = buf.len() as u64;
        if len > self.remaining {
            return Err(Error::Corrupt(
                "kept classification ended unexpectedly".into(),
            ));
        }
        let mut offset = 0usize;
        while offset < buf.len() {
            if offset > 0 {
                check(opts)?;
            }
            let end = (offset + IO_POLL_CHUNK).min(buf.len());
            self.read_exact_bytes(&mut buf[offset..end])?;
            offset = end;
        }
        Ok(())
    }

    fn read_u8(&mut self) -> Result<u8> {
        let mut b = [0u8; 1];
        self.read_exact_bytes(&mut b)?;
        Ok(b[0])
    }

    fn read_u16(&mut self) -> Result<u16> {
        let mut b = [0u8; 2];
        self.read_exact_bytes(&mut b)?;
        Ok(u16::from_le_bytes(b))
    }

    fn read_u32(&mut self) -> Result<u32> {
        let mut b = [0u8; 4];
        self.read_exact_bytes(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn read_u64(&mut self) -> Result<u64> {
        let mut b = [0u8; 8];
        self.read_exact_bytes(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    fn read_uuid(&mut self) -> Result<Uuid> {
        let mut b = [0u8; 16];
        self.read_exact_bytes(&mut b)?;
        Ok(Uuid::from_bytes(b))
    }

    fn read_varint(&mut self) -> Result<u64> {
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let b = self.read_u8()?;
            if shift == 63 && b > 1 {
                return Err(Error::Corrupt("kept classification varint overflow".into()));
            }
            value |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
        }
    }

    fn read_count(&mut self, min_bytes_per_item: u64) -> Result<usize> {
        let n = self.read_varint()?;
        let min_bytes = n
            .checked_mul(min_bytes_per_item)
            .ok_or_else(|| Error::Corrupt("kept classification count overflow".into()))?;
        if min_bytes > self.remaining {
            return Err(Error::Corrupt(
                "kept classification count exceeds remaining bytes".into(),
            ));
        }
        usize::try_from(n).map_err(|_| Error::Corrupt("kept classification count too large".into()))
    }

    /// Compare a length-prefixed string without allocating storage for its contents.
    fn matches_string(&mut self, expected: &str, opts: &QueryOptions) -> Result<bool> {
        if self.read_count(1)? != expected.len() {
            return Ok(false);
        }
        let mut scratch = [0; 4096];
        for chunk in expected.as_bytes().chunks(scratch.len()) {
            check(opts)?;
            let read = &mut scratch[..chunk.len()];
            self.read_exact_bytes(read)?;
            if read != chunk {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn read_string(
        &mut self,
        mem: &mut crate::reasoning::memory::Memory,
        opts: &QueryOptions,
    ) -> Result<String> {
        let len = self.read_count(1)?;
        mem.grow(len as u64)?;
        let mut buf = vec![0u8; len];
        self.read_exact_bytes_polled(&mut buf, opts)?;
        String::from_utf8(buf)
            .map_err(|_| Error::Corrupt("kept classification contains invalid UTF-8".into()))
    }

    fn read_json_value(
        &mut self,
        mem: &mut crate::reasoning::memory::Memory,
        opts: &QueryOptions,
    ) -> Result<serde_json::Value> {
        use serde::de::DeserializeSeed;
        let len = self.read_count(1)?;
        // IoRead keeps the largest token's scratch for the whole parse. Allow for its
        // geometric Vec growth and the temporary owned key passed to the map visitor.
        let scratch = (len as u64).saturating_mul(3).saturating_add(8);
        mem.grow(scratch)?;
        let mut stop_err: Option<Error> = None;
        let mut steps = 0usize;
        let mut left = len;
        let parsed = {
            let mut limited = LimitedHashingReader {
                inner: self,
                left,
                opts,
                since_poll: 0,
                stop_err: &mut stop_err,
            };
            let mut de = serde_json::Deserializer::from_reader(&mut limited);
            let res = {
                // `LimitedHashingReader` borrows `stop_err`, so share a second local slot
                // for the visitor and check both after deserialization finishes.
                let mut visitor_err: Option<Error> = None;
                let seed = BudgetedValue {
                    mem,
                    opts,
                    steps: &mut steps,
                    depth: 0,
                    stop_err: &mut visitor_err,
                };
                let v = seed.deserialize(&mut de).and_then(|v| {
                    de.end()?;
                    Ok(v)
                });
                (v, visitor_err)
            };
            left = limited.left;
            res
        };
        if let Some(err) = stop_err {
            return Err(err);
        }
        if let Some(err) = parsed.1 {
            return Err(err);
        }
        let val = parsed.0.map_err(|_| {
            Error::Corrupt("kept classification excluded axiom is not valid JSON".into())
        })?;
        if left != 0 {
            return Err(Error::Corrupt(
                "kept classification excluded axiom JSON had unconsumed bytes".into(),
            ));
        }
        mem.shrink_to(mem.bytes() - scratch);
        Ok(val)
    }

    fn read_opt_string(
        &mut self,
        mem: &mut crate::reasoning::memory::Memory,
        opts: &QueryOptions,
    ) -> Result<Option<String>> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => self.read_string(mem, opts).map(Some),
            _ => Err(Error::Corrupt(
                "kept classification invalid optional string tag".into(),
            )),
        }
    }

    fn read_string_vec(
        &mut self,
        mem: &mut crate::reasoning::memory::Memory,
        opts: &QueryOptions,
    ) -> Result<Vec<String>> {
        let count = self.read_count(1)?;
        let vec_bytes = checked_mul_u64(count, size_of::<String>())?;
        mem.grow(vec_bytes)?;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            if i.is_multiple_of(POLL_EVERY) {
                check(opts)?;
            }
            out.push(self.read_string(mem, opts)?);
        }
        Ok(out)
    }

    fn read_triple(
        &mut self,
        mem: &mut crate::reasoning::memory::Memory,
        opts: &QueryOptions,
        depth: usize,
    ) -> Result<Triple> {
        if depth > MAX_TERM_DEPTH {
            return Err(Error::Corrupt(
                "kept classification unmapped triple exceeds nesting depth".into(),
            ));
        }
        let subject = match self.read_u8()? {
            0 => {
                let s = self.read_string(mem, opts)?;
                NamedOrBlankNode::NamedNode(NamedNode::new(s).map_err(|_| {
                    Error::Corrupt("kept classification invalid subject IRI".into())
                })?)
            }
            1 => {
                let s = self.read_string(mem, opts)?;
                NamedOrBlankNode::BlankNode(BlankNode::new(s).map_err(|_| {
                    Error::Corrupt("kept classification invalid subject blank node".into())
                })?)
            }
            _ => {
                return Err(Error::Corrupt(
                    "kept classification invalid subject tag".into(),
                ));
            }
        };
        let pred_str = self.read_string(mem, opts)?;
        let predicate = NamedNode::new(pred_str)
            .map_err(|_| Error::Corrupt("kept classification invalid predicate IRI".into()))?;
        let object = self.read_term(mem, opts, depth)?;
        mem.grow(256)?;
        Ok(Triple::new(subject, predicate, object))
    }

    fn read_term(
        &mut self,
        mem: &mut crate::reasoning::memory::Memory,
        opts: &QueryOptions,
        depth: usize,
    ) -> Result<Term> {
        if depth > MAX_TERM_DEPTH {
            return Err(Error::Corrupt(
                "kept classification unmapped term exceeds nesting depth".into(),
            ));
        }
        match self.read_u8()? {
            0 => {
                let s = self.read_string(mem, opts)?;
                Ok(Term::NamedNode(NamedNode::new(s).map_err(|_| {
                    Error::Corrupt("kept classification invalid object IRI".into())
                })?))
            }
            1 => {
                let s = self.read_string(mem, opts)?;
                Ok(Term::BlankNode(BlankNode::new(s).map_err(|_| {
                    Error::Corrupt("kept classification invalid object blank node".into())
                })?))
            }
            2 => {
                let val = self.read_string(mem, opts)?;
                Ok(Term::Literal(Literal::new_simple_literal(val)))
            }
            3 => {
                let val = self.read_string(mem, opts)?;
                let lang = self.read_string(mem, opts)?;
                let lit = Literal::new_language_tagged_literal(val, lang).map_err(|_| {
                    Error::Corrupt("kept classification invalid language tag".into())
                })?;
                Ok(Term::Literal(lit))
            }
            4 => {
                let val = self.read_string(mem, opts)?;
                let dt = self.read_string(mem, opts)?;
                let dt_node = NamedNode::new(dt).map_err(|_| {
                    Error::Corrupt("kept classification invalid datatype IRI".into())
                })?;
                Ok(Term::Literal(Literal::new_typed_literal(val, dt_node)))
            }
            5 => {
                let tr = self.read_triple(mem, opts, depth + 1)?;
                Ok(Term::Triple(Box::new(tr)))
            }
            _ => Err(Error::Corrupt(
                "kept classification invalid object term tag".into(),
            )),
        }
    }

    fn finish_and_verify(self, expected: &[u8; 32]) -> Result<()> {
        if self.remaining != 0 {
            return Err(Error::Corrupt(
                "kept classification has trailing unparsed bytes".into(),
            ));
        }
        let actual: [u8; 32] = self.hash.finalize().into();
        if &actual != expected {
            return Err(Error::Corrupt(
                "kept classification SHA-256 checksum mismatch".into(),
            ));
        }
        Ok(())
    }
}

fn decode_axiom(
    value: &serde_json::Value,
    mem: &mut crate::reasoning::memory::Memory,
    opts: &QueryOptions,
) -> Result<sparkles_owl::Axiom> {
    let stop = std::cell::Cell::new(None);
    let mut steps = 0usize;
    let control = std::cell::RefCell::new(|bytes: usize| {
        if steps.is_multiple_of(JSON_POLL_EVERY) {
            #[cfg(test)]
            TYPED_DECODE_POLL.with(|hook| {
                if let Some(poll) = hook.borrow_mut().as_mut() {
                    poll();
                }
            });
            check(opts)?;
        }
        steps += 1;
        if bytes > 0 {
            mem.grow(bytes as u64)?;
        }
        Ok(())
    });
    let decoded = sparkles_owl::json::read_axiom_checked(value, |bytes| {
        (control.borrow_mut())(bytes).map_err(|err| {
            stop.set(Some(err));
            sparkles_owl::ModelError("excluded axiom decode stopped".into())
        })
    });
    match stop.into_inner() {
        Some(err) => Err(err),
        None => decoded.map_err(|_| {
            Error::Corrupt("kept classification excluded axiom is not a valid OWL axiom".into())
        }),
    }
}

fn checked_mul_u64(count: usize, unit: usize) -> Result<u64> {
    (count as u64)
        .checked_mul(unit as u64)
        .ok_or_else(|| Error::Corrupt("kept classification size calculation overflow".into()))
}

/// Inputs of [`read_slot`].
pub(crate) struct ReadSlotRequest<'a> {
    pub(crate) root: &'a Path,
    pub(crate) slot: SlotKey,
    pub(crate) bound_store_id: Uuid,
    pub(crate) snap: &'a Snapshot,
    pub(crate) head_commit: u64,
    pub(crate) expected_input: &'a InputKey,
    pub(crate) opts: &'a QueryOptions,
    pub(crate) pool: Option<&'a Arc<QueryPool>>,
}

/// Read and verify the persisted kept classification for `slot` under `root`.
///
/// - Returns `Ok(LoadOutcome::NotFound)` when no file exists.
/// - Returns `Ok(LoadOutcome::MismatchedPin)` when the file is pinned to another dataset,
///   branch, generation or state at this commit.
/// - Returns `Ok(LoadOutcome::MismatchedScope)` before decoding heavy sections when
///   the file's normalized [`InputKey`] differs from `expected_input`.
/// - Returns `Err(Error::Unsupported(_))` when the file has a format version this build
///   does not read, without modifying or deleting the file.
/// - Returns `Err(Error::Corrupt(_))` when the file is truncated, fails SHA-256, has
///   invalid structure or mismatches its slot flags, without modifying the file.
/// - Returns `Err(Error::BudgetExceeded(_))` / pool refusal / `Error::Cancelled` /
///   `Error::Timeout` if memory limits or caller controls stop the reload.
pub(crate) fn read_slot(req: ReadSlotRequest<'_>) -> Result<LoadOutcome> {
    let ReadSlotRequest {
        root,
        slot,
        bound_store_id,
        snap,
        head_commit,
        expected_input,
        opts,
        pool,
    } = req;
    check(opts)?;
    let path = slot.path_in(root);
    let mut file = match open_regular_nonblock(&path)? {
        Some(f) => f,
        None => return Ok(LoadOutcome::NotFound),
    };
    let file_len = file.metadata()?.len();

    // Check magic and version FIRST so unknown newer formats are refused cleanly even if
    // their header length or integrity scheme differs from version 1.
    let mut prefix = [0u8; 12];
    file.read_exact(&mut prefix).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            Error::Corrupt(format!("{}: truncated header", path.display()))
        } else {
            Error::Io(e)
        }
    })?;
    if prefix[..8] != MAGIC {
        return Err(Error::Corrupt(format!(
            "{}: invalid magic bytes",
            path.display()
        )));
    }
    let version = u32::from_le_bytes(prefix[8..12].try_into().expect("4-byte version"));
    KEPT_CLASSIFICATION.check(&path.display().to_string(), version, None)?;

    let mut rest_hdr = [0u8; HEADER_LEN - 12];
    file.read_exact(&mut rest_hdr).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            Error::Corrupt(format!("{}: truncated header", path.display()))
        } else {
            Error::Io(e)
        }
    })?;
    let body_len = u64::from_le_bytes(rest_hdr[0..8].try_into().expect("8-byte length"));
    let expected_sha256: [u8; 32] = rest_hdr[8..40].try_into().expect("32-byte sha256");

    let expected_file_len = (HEADER_LEN as u64)
        .checked_add(body_len)
        .ok_or_else(|| Error::Corrupt(format!("{}: body length overflow", path.display())))?;
    if file_len != expected_file_len {
        return Err(Error::Corrupt(format!(
            "{}: file length {file_len} does not match header length {expected_file_len}",
            path.display()
        )));
    }

    let cap = retention_cap() as u64;
    if body_len > cap {
        return Err(Error::BudgetExceeded(Budget {
            kind: BudgetKind::Memory,
            limit: cap,
            requested: body_len,
        }));
    }

    // Read the small Section 1 prefix (through `InputKey`) via a zero-heap stack buffer
    // so a mismatched scope never allocates or charges the 64 KiB heap read buffer.
    let mut r = HashingReader::new(StackBufReader::new(file.take(body_len)), body_len);

    // Section 1: Pinning & Provenance
    let result_id = r.read_uuid()?;
    let family_id = r.read_uuid()?;
    let persisted_store_id = r.read_uuid()?;
    let commit = r.read_u64()?;
    if !r.matches_string(&snap.generation.name, opts)? {
        return Ok(LoadOutcome::MismatchedPin);
    }
    let quad_count = r.read_u64()?;
    let dvocab_len = r.read_u64()?;

    let flags = r.read_u8()?;
    let assertions = (flags & 1) != 0;
    let el_only = (flags & (1 << 1)) != 0;
    let partial_requested = (flags & (1 << 2)) != 0;
    // Bit 3 recorded the former terminology-slot assertion shortcut in version 1.
    let consistent = (flags & (1 << 4)) != 0;
    let complete = (flags & (1 << 5)) != 0;
    let complete_for_taken = (flags & (1 << 6)) != 0;
    let unmapped_truncated = (flags & (1 << 7)) != 0;

    if assertions != slot.assertions || el_only != slot.el_only {
        return Err(Error::Corrupt(format!(
            "{}: slot flags (assertions={assertions}, el_only={el_only}) do not match slot {:?}",
            path.display(),
            slot
        )));
    }

    // Fast-fail pin mismatch before allocating taxonomy structures.
    if family_id != snap.dataset_id || persisted_store_id != bound_store_id || commit > head_commit
    {
        return Ok(LoadOutcome::MismatchedPin);
    }
    if commit == snap.commit && (quad_count != snap.len() || snap.dvocab_len < dvocab_len) {
        return Ok(LoadOutcome::MismatchedPin);
    }

    let imports_mode: &'static str = match r.read_u8()? {
        0 => "none",
        1 => "dataset",
        2 => "fetch",
        _ => {
            return Err(Error::Corrupt(
                "kept classification invalid imports mode".into(),
            ));
        }
    };
    let read_mode: &'static str = match r.read_u8()? {
        0 => "lenient",
        1 => "strict",
        _ => {
            return Err(Error::Corrupt(
                "kept classification invalid ontology mode".into(),
            ));
        }
    };
    let expansion: &'static str = match r.read_u8()? {
        0 => "cautious",
        1 => "eager",
        _ => {
            return Err(Error::Corrupt(
                "kept classification invalid expansion mode".into(),
            ));
        }
    };
    let consistency = match r.read_u8()? {
        0 => Consistency::Consistent,
        1 => Consistency::Inconsistent,
        2 => Consistency::Unknown,
        _ => {
            return Err(Error::Corrupt(
                "kept classification invalid consistency".into(),
            ));
        }
    };
    if matches!(
        (consistent, consistency),
        (true, Consistency::Inconsistent) | (false, Consistency::Consistent)
    ) {
        return Err(Error::Corrupt(format!(
            "{}: kept classification consistency value disagrees with the consistent flag",
            path.display()
        )));
    }
    let tier = match r.read_u8()? {
        0 => Tier::El,
        1 => Tier::Horn,
        2 => Tier::Disjunctive,
        _ => return Err(Error::Corrupt("kept classification invalid tier".into())),
    };
    let import_targets = r.read_u64()?;

    if persisted_store_id != expected_input.bound_store_id
        || family_id != expected_input.family_id
        || imports_mode != expected_input.imports
        || read_mode != expected_input.mode
        || import_targets != expected_input.import_targets
        || r.read_count(1)? != expected_input.graphs.len()
    {
        return Ok(LoadOutcome::MismatchedScope);
    }
    for graph in &expected_input.graphs {
        if !r.matches_string(graph, opts)? {
            return Ok(LoadOutcome::MismatchedScope);
        }
    }

    let reload_limit = match opts.max_memory_bytes {
        Some(limit) => Some(limit.min(cap)),
        None => Some(cap),
    };
    let parent = opts
        .grant
        .as_ref()
        .map(|g| {
            if pool.is_some_and(|p| {
                p.domain_stats().retained_capacity == 0 && Arc::ptr_eq(g.pool(), p)
            }) {
                // Transfer work credit directly to the surviving cache lease on a
                // work-only pool so reload does not require 2x pool capacity.
                g.report_memory_parent()
            } else {
                g.memory_parent()
            }
        })
        .or_else(|| opts.pool.as_ref().map(|p| p.work_parent()))
        .or_else(|| pool.map(cache_parent));
    let mut mem = crate::reasoning::memory::Memory::new(reload_limit, parent);
    mem.grow(size_of::<KeptClassification>() as u64)?;

    mem.grow(snap.generation.name.len() as u64)?;
    let generation = snap.generation.name.clone();
    mem.grow(checked_mul_u64(
        expected_input.graphs.len(),
        size_of::<String>(),
    )?)?;
    let mut graphs = Vec::with_capacity(expected_input.graphs.len());
    for graph in &expected_input.graphs {
        check(opts)?;
        mem.grow(graph.len() as u64)?;
        graphs.push(graph.clone());
    }
    let persisted_input = InputKey {
        graphs,
        ..*expected_input
    };

    // Scope matched: admit the 64 KiB streaming read buffer before decoding the rest.
    let read_buf_cap = (r.remaining as usize).min(64 * 1024);
    mem.grow(read_buf_cap as u64)?;
    let HashingReader {
        inner,
        hash,
        remaining,
    } = r;
    let mut r = HashingReader {
        inner: BufReader::with_capacity(read_buf_cap, inner),
        hash,
        remaining,
    };

    let resolved = r.read_string_vec(&mut mem, opts)?;
    let requested = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification requested count overflow".into()))?;
    if requested > resolved.len() {
        return Err(Error::Corrupt(
            "kept classification requested count exceeds resolved graphs".into(),
        ));
    }

    let import_count = r.read_count(3)?;
    mem.grow(checked_mul_u64(import_count, size_of::<Import>())?)?;
    let mut imports = Vec::with_capacity(import_count);
    for i in 0..import_count {
        if i.is_multiple_of(POLL_EVERY) {
            check(opts)?;
        }
        let iri = r.read_string(&mut mem, opts)?;
        let location = r.read_opt_string(&mut mem, opts)?;
        let graph = r.read_opt_string(&mut mem, opts)?;
        imports.push(Import {
            iri,
            location,
            graph,
        });
    }
    let warnings = r.read_string_vec(&mut mem, opts)?;
    let input_fingerprint = r.read_string(&mut mem, opts)?;
    let source_fingerprint = r.read_string(&mut mem, opts)?;
    let content_fingerprint = r.read_string(&mut mem, opts)?;
    if input_fingerprint.is_empty()
        || source_fingerprint.is_empty()
        || content_fingerprint.is_empty()
    {
        return Err(Error::Corrupt(
            "kept classification fingerprint must not be empty".into(),
        ));
    }

    // Section 2: Classification Stats & Outcome
    let stats_flags = r.read_u16()?;
    let stats_unmapped = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification unmapped count overflow".into()))?;
    let outside_el = OutsideEl {
        horn: usize::try_from(r.read_varint()?)
            .map_err(|_| Error::Corrupt("kept classification outside_el overflow".into()))?,
        disjunctive: usize::try_from(r.read_varint()?)
            .map_err(|_| Error::Corrupt("kept classification outside_el overflow".into()))?,
        global: usize::try_from(r.read_varint()?)
            .map_err(|_| Error::Corrupt("kept classification outside_el overflow".into()))?,
        taken: usize::try_from(r.read_varint()?)
            .map_err(|_| Error::Corrupt("kept classification outside_el overflow".into()))?,
    };
    let contexts = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification contexts overflow".into()))?;
    let conclusions = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification conclusions overflow".into()))?;
    let conjunctions = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification conjunctions overflow".into()))?;
    let horn_ranges_left_out = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification horn_ranges overflow".into()))?;
    let clauses = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification clauses overflow".into()))?;
    let dl_contexts = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification dl_contexts overflow".into()))?;
    let dl_stored = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification dl_stored overflow".into()))?;
    let dl_work = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification dl_work overflow".into()))?;
    let dl_tests = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification dl_tests overflow".into()))?;
    let dl_tests_held = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification dl_tests_held overflow".into()))?;

    // Section 3: Unmapped Sample, Incomplete Classes & Excluded Axioms
    let unmapped_count = usize::try_from(r.read_varint()?)
        .map_err(|_| Error::Corrupt("kept classification unmapped total overflow".into()))?;
    let unmapped_sample_len = r.read_count(4)?;
    if unmapped_sample_len > UNMAPPED_LISTED {
        return Err(Error::Corrupt(
            "kept classification unmapped sample exceeds cap".into(),
        ));
    }
    mem.grow(checked_mul_u64(unmapped_sample_len, size_of::<Triple>())?)?;
    let mut unmapped_triples = Vec::with_capacity(unmapped_sample_len);
    for _ in 0..unmapped_sample_len {
        check(opts)?;
        unmapped_triples.push(r.read_triple(&mut mem, opts, 0)?);
    }
    let unmapped = Unmapped::from_sample(unmapped_count, unmapped_triples);
    if unmapped.count != unmapped_count
        || unmapped.count != stats_unmapped
        || unmapped.truncated != unmapped_truncated
    {
        return Err(Error::Corrupt("inconsistent kept unmapped sample".into()));
    }

    let incomplete_count = r.read_count(1)?;
    mem.grow(checked_mul_u64(incomplete_count, size_of::<Class>())?)?;
    let mut incomplete = Vec::with_capacity(incomplete_count);
    for i in 0..incomplete_count {
        if i.is_multiple_of(POLL_EVERY) {
            check(opts)?;
        }
        let iri = r.read_string(&mut mem, opts)?;
        if iri.is_empty() {
            return Err(Error::Corrupt(
                "kept classification incomplete class IRI is empty".into(),
            ));
        }
        let class = Class::new(iri);
        if incomplete.last().is_some_and(|prev| class <= *prev) {
            return Err(Error::Corrupt(
                "kept classification incomplete classes are not strictly sorted".into(),
            ));
        }
        incomplete.push(class);
    }

    let excluded_count = r.read_count(2)?;
    mem.grow(checked_mul_u64(excluded_count, size_of::<Excluded>())?)?;
    let mut excluded = Vec::with_capacity(excluded_count);
    let mut excluded_bytes = excluded.capacity().saturating_mul(size_of::<Excluded>());
    let mut sizing_steps = 0usize;
    for i in 0..excluded_count {
        if i.is_multiple_of(POLL_EVERY) {
            check(opts)?;
        }
        let base_mem = mem.bytes();
        let val = r.read_json_value(&mut mem, opts)?;
        // The typed decoder admits each owned allocation while the JSON tree is live.
        let ax = decode_axiom(&val, &mut mem, opts)?;
        drop(val);
        let gap = match r.read_u8()? {
            0 => {
                let rule = r.read_string(&mut mem, opts)?;
                let message = r.read_string(&mut mem, opts)?;
                Gap::Outside { rule, message }
            }
            1 => {
                let why = r.read_string(&mut mem, opts)?;
                let static_why =
                    sparkles_owl::classify::known_partial_reason(&why).ok_or_else(|| {
                        Error::Corrupt("kept classification unknown partial-gap reason".into())
                    })?;
                Gap::Partial(static_why)
            }
            _ => {
                return Err(Error::Corrupt(
                    "kept classification invalid excluded gap tag".into(),
                ));
            }
        };
        let entry = Excluded {
            axiom: ax.kind,
            gap,
        };
        let entry_retained = sparkles_owl::classify::excluded_heap_bytes_checked(&entry, || {
            if sizing_steps.is_multiple_of(POLL_EVERY) {
                #[cfg(test)]
                RETAINED_EXCLUSION_POLL.with(|hook| {
                    if let Some(poll) = hook.borrow_mut().as_mut() {
                        poll();
                    }
                });
                check(opts)?;
            }
            sizing_steps += 1;
            Ok::<_, Error>(())
        })?;
        excluded_bytes = excluded_bytes.saturating_add(entry_retained);
        let after_mem = base_mem.saturating_add(entry_retained as u64);
        mem.cover(after_mem)?;
        mem.shrink_to(after_mem);
        excluded.push(entry);
    }

    // Section 4: Taxonomy
    let node_count = r.read_count(3)?;
    if node_count < 2 || node_count > u32::MAX as usize {
        return Err(Error::Corrupt(
            "kept classification invalid taxonomy node count".into(),
        ));
    }
    mem.grow(checked_mul_u64(node_count, size_of::<TaxonomyNode>())?)?;
    let mut nodes = Vec::with_capacity(node_count);
    for i in 0..node_count {
        if i.is_multiple_of(POLL_EVERY) {
            check(opts)?;
        }
        let class_count = r.read_count(1)?;
        mem.grow(checked_mul_u64(class_count, size_of::<Class>())?)?;
        let mut classes = Vec::with_capacity(class_count);
        for j in 0..class_count {
            if j.is_multiple_of(POLL_EVERY) {
                check(opts)?;
            }
            let iri = r.read_string(&mut mem, opts)?;
            if iri.is_empty() {
                return Err(Error::Corrupt(
                    "kept classification taxonomy class IRI is empty".into(),
                ));
            }
            classes.push(Class::new(iri));
        }

        let parent_count = r.read_count(1)?;
        mem.grow(checked_mul_u64(parent_count, size_of::<usize>())?)?;
        let mut parents = Vec::with_capacity(parent_count);
        for j in 0..parent_count {
            if j.is_multiple_of(POLL_EVERY) {
                check(opts)?;
            }
            let p = usize::try_from(r.read_varint()?)
                .map_err(|_| Error::Corrupt("kept classification parent index overflow".into()))?;
            parents.push(p);
        }

        let child_count = r.read_count(1)?;
        mem.grow(checked_mul_u64(child_count, size_of::<usize>())?)?;
        let mut children = Vec::with_capacity(child_count);
        for j in 0..child_count {
            if j.is_multiple_of(POLL_EVERY) {
                check(opts)?;
            }
            let c = usize::try_from(r.read_varint()?)
                .map_err(|_| Error::Corrupt("kept classification child index overflow".into()))?;
            children.push(c);
        }

        nodes.push(TaxonomyNode {
            classes,
            parents,
            children,
        });
    }

    let at_count = r.read_count(8)?;
    mem.grow(checked_mul_u64(at_count, size_of::<(u32, u32)>())?)?;
    let mut at = Vec::with_capacity(at_count);
    for i in 0..at_count {
        if i.is_multiple_of(POLL_EVERY * 4) {
            check(opts)?;
        }
        let n = r.read_u32()?;
        let k = r.read_u32()?;
        at.push((n, k));
    }

    let entailments = if version == 1 {
        super::entailments::KeptEntailments::unavailable(assertions)
    } else {
        browsing::read(&mut r, &mut mem, opts, assertions, &nodes)?
    };

    // Verify exact EOF and SHA-256 before trusting any decoded structure.
    r.finish_and_verify(&expected_sha256)?;

    let validate_base = mem.bytes();
    let taxonomy = Taxonomy::from_parts_checked_budgeted(
        nodes,
        at,
        || check(opts),
        |scratch| mem.cover(validate_base.saturating_add(scratch as u64)),
    )?
    .map_err(|msg| Error::Corrupt(format!("{}: {msg}", path.display())))?;

    if consistent == taxonomy.top().classes.is_empty() {
        return Err(Error::Corrupt(format!(
            "{}: kept classification consistency disagrees with the taxonomy",
            path.display()
        )));
    }

    let taxonomy_memory = taxonomy.estimated_bytes();
    let stats = Stats {
        incremental: false,
        added: 0,
        removed: 0,
        cleared: 0,
        contexts,
        conclusions,
        memory: 0, // set below after incomplete_bytes is computed
        taxonomy_memory,
        peak_memory: taxonomy_memory,
        threads: 0,
        index: std::time::Duration::ZERO,
        saturation: std::time::Duration::ZERO,
        marking: std::time::Duration::ZERO,
        taxonomy: std::time::Duration::ZERO,
        coverage: std::time::Duration::ZERO,
        coverage_over: (stats_flags & 1) != 0,
        coverage_stopped: (stats_flags & (1 << 1)) != 0,
        coverage_memory: 0,
        unmapped: stats_unmapped,
        outside_el,
        tier,
        conjunctions,
        horn_over_budget: (stats_flags & (1 << 2)) != 0,
        horn_deferred: false,
        horn_ranges_left_out,
        shape_runs: 0,
        shape_certified: false,
        clauses,
        dl_contexts,
        dl_stored,
        dl_work,
        hybrid_evidence: Default::default(),
        hybrid_work: 0,
        hybrid_certified: false,
        locality_rows: 0,
        locality_work: 0,
        locality_discarded_dl_work: 0,
        abox_individuals: 0,
        abox_candidates: 0,
        abox_groups: 0,
        abox_work: 0,
        abox_discarded_dl_work: 0,
        bounds_runs: 0,
        bounds_settled: 0,
        bounds_guarded: 0,
        bounds_split: 0,
        bounds_tableau: 0,
        bounds_certified: false,
        dl_rooted_spent: 0,
        dl_rooted_restarts: 0,
        dl_rooted_merged: 0,
        dl_rooted_splits: 0,
        dl_rooted_leaves: 0,
        worlds_run: 0,
        worlds_reused: 0,
        dl_counting_over: (stats_flags & (1 << 3)) != 0,
        dl_rooted_over: (stats_flags & (1 << 4)) != 0,
        dl_rooted_declined: (stats_flags & (1 << 5)) != 0,
        dl_marker_deficits: [0; 3],
        dl_attempt_over: (stats_flags & (1 << 6)) != 0,
        dl_tests,
        dl_tests_held,
        dl_testing: std::time::Duration::ZERO,
        dl_over_budget: (stats_flags & (1 << 7)) != 0,
    };

    let mut classification = Classification {
        consistent,
        stats,
        complete,
        complete_for_taken,
        incomplete,
        consistency,
        unmapped,
        taxonomy,
    };
    let incomplete_bytes = classification.incomplete_bytes();
    classification.stats.memory = taxonomy_memory.saturating_add(incomplete_bytes);
    classification.stats.peak_memory = classification.stats.memory;

    let pin = SnapshotPin {
        generation,
        quad_count,
        dvocab_len,
    };
    let source = Arc::new(Provenance {
        input: persisted_input,
        commit,
        assertions,
        el_only,
        partial_requested,
        expansion,
        input_fingerprint,
        source_fingerprint,
        resolved,
        requested,
        imports,
        warnings,
    });
    let auxiliary_bytes = size_of::<KeptClassification>()
        .saturating_add(source.owned_bytes())
        .saturating_add(pin.owned_bytes())
        .saturating_add(excluded_bytes)
        .saturating_add(incomplete_bytes)
        .saturating_add(super::super::classify::unmapped_bytes(
            &classification.unmapped,
        ))
        .saturating_add(content_fingerprint.capacity())
        .saturating_add(entailments.bytes());
    let publication_bytes = taxonomy_memory.saturating_add(auxiliary_bytes) as u64;
    mem.cover(publication_bytes)?;
    mem.shrink_to(publication_bytes);
    let tax_mem = mem.split(taxonomy_memory as u64)?;
    check(opts)?;

    Ok(LoadOutcome::Loaded(Box::new(KeptClassification {
        id: result_id,
        source,
        pin,
        classification: Arc::new(classification),
        excluded: Arc::new(ClassifiedExclusions::new(excluded)),
        content_fingerprint,
        entailments,
        auxiliary_bytes,
        memory: Some(mem),
        taxonomy_memory: Some(tax_mem),
        _lease: None,
    })))
}

/// Open `path` without blocking on FIFOs/devices and verify it is a regular file.
/// Returns `Ok(None)` when the file does not exist.
fn open_regular_nonblock(path: &Path) -> Result<Option<File>> {
    let mut open = OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NONBLOCK);
    }
    let file = match open.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::Io(e)),
    };
    if !file.metadata()?.is_file() {
        return Err(Error::Corrupt(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    Ok(Some(file))
}

/// Sync a directory so atomic renames inside it survive a crash.
fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let f = File::open(dir)?;
        f.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oversized_json_token_is_refused_before_reading(text: &str) {
        let mut wire = Vec::new();
        let mut writer = HashingWriter::new(&mut wire, u64::MAX, BudgetKind::Memory);
        writer.write_str(text).unwrap();
        let length = wire.len() as u64;
        let mut reader = HashingReader::new(io::Cursor::new(wire), length);
        let mut memory = crate::reasoning::memory::Memory::new(Some(256 * 1024), None);
        let err = reader
            .read_json_value(&mut memory, &QueryOptions::default())
            .unwrap_err();
        assert!(matches!(err, Error::BudgetExceeded(_)), "{err:?}");
        assert!(
            reader.inner.position() <= 10,
            "memory admission must precede reading the JSON payload"
        );
    }

    #[test]
    fn r3_p1_large_json_string_refused_before_reading() {
        oversized_json_token_is_refused_before_reading(&format!(
            r#"{{"type":"{}"}}"#,
            "x".repeat(512 * 1024)
        ));
    }

    #[test]
    fn r3_p1_large_json_key_refused_before_reading() {
        oversized_json_token_is_refused_before_reading(&format!(
            r#"{{"{}":null}}"#,
            "x".repeat(512 * 1024)
        ));
    }
}

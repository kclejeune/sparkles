//! Versioned, crash-safe on-disk persistence for kept OWL classifications
//! (spec F24, roadmap item 1495).
//!
//! Each persistent dataset or branch stores at most one file per `(assertions, el_only)`
//! slot under `<store_root>/kept-classification/`. In-memory stores (`store.root() == None`)
//! never touch disk.
//!
//! # On-disk format (`SPKCLSF\0`, version 1)
//!
//! ```text
//! [0..8]    magic:       b"SPKCLSF\0"
//! [8..12]   version:     u32 LE  (sparkles_core::formats::KEPT_CLASSIFICATION.writes)
//! [12..20]  body_len:    u64 LE  (exact bytes following the 52-byte header)
//! [20..52]  body_sha256: [u8; 32] (SHA-256 of body bytes [52..52 + body_len])
//! [52..]    body:        pinning & provenance, stats & outcome, unmapped/incomplete/excluded,
//!                        and taxonomy nodes + sorted lookup table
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

/// Monotonic per-process temp-file suffix so concurrent writers never collide.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
    /// Successfully decoded, verified and memory-admitted publication.
    Loaded(KeptClassification),
}

// ----------------------------------------------------------------------- writing -------

/// Removes a temporary file on drop unless disarmed after a successful atomic rename.
struct TempGuard {
    path: Option<PathBuf>,
}

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

struct HashingWriter<W: Write> {
    inner: W,
    hash: Sha256,
    written: u64,
    max_bytes: u64,
}

impl<W: Write> HashingWriter<W> {
    fn new(inner: W, max_bytes: u64) -> Self {
        Self {
            inner,
            hash: Sha256::new(),
            written: 0,
            max_bytes,
        }
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        let next = self.written.saturating_add(bytes.len() as u64);
        if next > self.max_bytes {
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::Memory,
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

/// If `target` already exists and begins with our magic plus a format version this build
/// does not read, refuse to overwrite it with [`Error::Unsupported`].
fn ensure_target_overwritable(target: &Path) -> Result<()> {
    let mut file = match open_regular_nonblock(target) {
        Ok(Some(f)) => f,
        Ok(None) => return Ok(()),
        // Non-regular or unreadable target will fail on rename or is checked there.
        Err(_) => return Ok(()),
    };
    let mut prefix = [0u8; 12];
    if file.read_exact(&mut prefix).is_err() {
        return Ok(());
    }
    if prefix[..8] != MAGIC {
        return Ok(());
    }
    let version = u32::from_le_bytes(prefix[8..12].try_into().expect("4-byte version"));
    KEPT_CLASSIFICATION.check(&target.display().to_string(), version, None)
}

/// Atomically persist `publication` for `slot` under `root/kept-classification/`.
///
/// Writes to a sibling temporary file, syncs its data, renames atomically over the slot
/// file, and syncs the directory. Refuses to overwrite a file of an unknown format version.
pub(crate) fn write_slot(
    root: &Path,
    slot: SlotKey,
    publication: &KeptClassification,
    opts: &QueryOptions,
) -> Result<()> {
    check(opts)?;
    let dir = root.join(DIR);
    let created_dir = !dir.exists();
    std::fs::create_dir_all(&dir)?;
    let target = dir.join(slot.file_name());
    ensure_target_overwritable(&target)?;

    let tmp_name = format!(
        ".{}.tmp-{}-{}",
        slot.file_name(),
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let tmp = dir.join(tmp_name);
    let mut guard = TempGuard::new(tmp.clone());

    let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    file.write_all(&[0u8; HEADER_LEN])?;

    let max_bytes = retention_cap() as u64;
    let mut w = HashingWriter::new(BufWriter::with_capacity(64 * 1024, file), max_bytes);

    encode_body(&mut w, slot, publication, opts)?;

    let body_len = w.written;
    let digest: [u8; 32] = w.hash.finalize().into();
    w.inner.flush()?;
    let mut file = w
        .inner
        .into_inner()
        .map_err(|e| Error::Io(e.into_error()))?;

    let mut header = [0u8; HEADER_LEN];
    header[0..8].copy_from_slice(&MAGIC);
    header[8..12].copy_from_slice(&VERSION.to_le_bytes());
    header[12..20].copy_from_slice(&body_len.to_le_bytes());
    header[20..52].copy_from_slice(&digest);
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&header)?;
    file.sync_all()?;
    drop(file);

    std::fs::rename(&tmp, &target)?;
    guard.disarm();
    sync_dir(&dir)?;
    if created_dir {
        sync_dir(root)?;
    }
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
        | (u8::from(p.assertions_add_nothing) << 3)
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
        for c in &node.classes {
            w.write_str(c.as_str())?;
        }
        w.write_varint(node.parents.len() as u64)?;
        for &parent in &node.parents {
            w.write_varint(parent as u64)?;
        }
        w.write_varint(node.children.len() as u64)?;
        for &child in &node.children {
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
    Ok(())
}

// ----------------------------------------------------------------------- reading -------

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
            let part = u64::from(b & 0x7f)
                .checked_shl(shift)
                .ok_or_else(|| Error::Corrupt("kept classification varint overflow".into()))?;
            value |= part;
            if b & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
            if shift > 63 {
                return Err(Error::Corrupt("kept classification varint too long".into()));
            }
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

    fn read_string(&mut self, mem: &mut crate::reasoning::memory::Memory) -> Result<String> {
        let len = self.read_count(1)?;
        mem.grow(len as u64)?;
        let mut buf = vec![0u8; len];
        self.read_exact_bytes(&mut buf)?;
        String::from_utf8(buf)
            .map_err(|_| Error::Corrupt("kept classification contains invalid UTF-8".into()))
    }

    fn read_opt_string(
        &mut self,
        mem: &mut crate::reasoning::memory::Memory,
    ) -> Result<Option<String>> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => self.read_string(mem).map(Some),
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
            out.push(self.read_string(mem)?);
        }
        Ok(out)
    }

    fn read_triple(
        &mut self,
        mem: &mut crate::reasoning::memory::Memory,
        depth: usize,
    ) -> Result<Triple> {
        if depth > MAX_TERM_DEPTH {
            return Err(Error::Corrupt(
                "kept classification unmapped triple exceeds nesting depth".into(),
            ));
        }
        let subject = match self.read_u8()? {
            0 => {
                let s = self.read_string(mem)?;
                NamedOrBlankNode::NamedNode(NamedNode::new(s).map_err(|_| {
                    Error::Corrupt("kept classification invalid subject IRI".into())
                })?)
            }
            1 => {
                let s = self.read_string(mem)?;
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
        let pred_str = self.read_string(mem)?;
        let predicate = NamedNode::new(pred_str)
            .map_err(|_| Error::Corrupt("kept classification invalid predicate IRI".into()))?;
        let object = self.read_term(mem, depth)?;
        mem.grow(256)?;
        Ok(Triple::new(subject, predicate, object))
    }

    fn read_term(
        &mut self,
        mem: &mut crate::reasoning::memory::Memory,
        depth: usize,
    ) -> Result<Term> {
        if depth > MAX_TERM_DEPTH {
            return Err(Error::Corrupt(
                "kept classification unmapped term exceeds nesting depth".into(),
            ));
        }
        match self.read_u8()? {
            0 => {
                let s = self.read_string(mem)?;
                Ok(Term::NamedNode(NamedNode::new(s).map_err(|_| {
                    Error::Corrupt("kept classification invalid object IRI".into())
                })?))
            }
            1 => {
                let s = self.read_string(mem)?;
                Ok(Term::BlankNode(BlankNode::new(s).map_err(|_| {
                    Error::Corrupt("kept classification invalid object blank node".into())
                })?))
            }
            2 => {
                let val = self.read_string(mem)?;
                Ok(Term::Literal(Literal::new_simple_literal(val)))
            }
            3 => {
                let val = self.read_string(mem)?;
                let lang = self.read_string(mem)?;
                let lit = Literal::new_language_tagged_literal(val, lang).map_err(|_| {
                    Error::Corrupt("kept classification invalid language tag".into())
                })?;
                Ok(Term::Literal(lit))
            }
            4 => {
                let val = self.read_string(mem)?;
                let dt = self.read_string(mem)?;
                let dt_node = NamedNode::new(dt).map_err(|_| {
                    Error::Corrupt("kept classification invalid datatype IRI".into())
                })?;
                Ok(Term::Literal(Literal::new_typed_literal(val, dt_node)))
            }
            5 => {
                let tr = self.read_triple(mem, depth + 1)?;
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

fn checked_mul_u64(count: usize, unit: usize) -> Result<u64> {
    (count as u64)
        .checked_mul(unit as u64)
        .ok_or_else(|| Error::Corrupt("kept classification size calculation overflow".into()))
}

/// Read and verify the persisted kept classification for `slot` under `root`.
///
/// - Returns `Ok(LoadOutcome::NotFound)` when no file exists.
/// - Returns `Err(Error::Unsupported(_))` when the file has a format version this build
///   does not read, without modifying or deleting the file.
/// - Returns `Err(Error::Corrupt(_))` when the file is truncated, fails SHA-256, has
///   invalid structure or mismatches its slot flags, without modifying the file.
/// - Returns `Err(Error::BudgetExceeded(_))` / pool refusal / `Error::Cancelled` /
///   `Error::Timeout` if memory limits or caller controls stop the reload.
pub(crate) fn read_slot(
    root: &Path,
    slot: SlotKey,
    bound_store_id: Uuid,
    snap: &Snapshot,
    head_commit: u64,
    opts: &QueryOptions,
    pool: Option<&Arc<QueryPool>>,
) -> Result<LoadOutcome> {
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

    let reload_limit = match opts.max_memory_bytes {
        Some(limit) => Some(limit.min(cap)),
        None => Some(cap),
    };
    let parent = opts
        .grant
        .as_ref()
        .map(|g| g.memory_parent())
        .or_else(|| opts.pool.as_ref().map(|p| p.work_parent()))
        .or_else(|| pool.map(cache_parent));
    let mut mem = crate::reasoning::memory::Memory::new(reload_limit, parent);
    mem.grow(size_of::<KeptClassification>() as u64)?;

    let mut r = HashingReader::new(
        BufReader::with_capacity(64 * 1024, file.take(body_len)),
        body_len,
    );

    // Section 1: Pinning & Provenance
    let result_id = r.read_uuid()?;
    let family_id = r.read_uuid()?;
    let persisted_store_id = r.read_uuid()?;
    let commit = r.read_u64()?;
    let generation = r.read_string(&mut mem)?;
    let quad_count = r.read_u64()?;
    let dvocab_len = r.read_u64()?;

    let flags = r.read_u8()?;
    let assertions = (flags & 1) != 0;
    let el_only = (flags & (1 << 1)) != 0;
    let partial_requested = (flags & (1 << 2)) != 0;
    let assertions_add_nothing = (flags & (1 << 3)) != 0;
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
    if family_id != snap.dataset_id
        || persisted_store_id != bound_store_id
        || generation != snap.generation.name
        || commit > head_commit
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
    let tier = match r.read_u8()? {
        0 => Tier::El,
        1 => Tier::Horn,
        2 => Tier::Disjunctive,
        _ => return Err(Error::Corrupt("kept classification invalid tier".into())),
    };
    let import_targets = r.read_u64()?;

    let graphs = r.read_string_vec(&mut mem, opts)?;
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
        let iri = r.read_string(&mut mem)?;
        let location = r.read_opt_string(&mut mem)?;
        let graph = r.read_opt_string(&mut mem)?;
        imports.push(Import {
            iri,
            location,
            graph,
        });
    }
    let warnings = r.read_string_vec(&mut mem, opts)?;
    let input_fingerprint = r.read_string(&mut mem)?;
    let source_fingerprint = r.read_string(&mut mem)?;
    let content_fingerprint = r.read_string(&mut mem)?;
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
        unmapped_triples.push(r.read_triple(&mut mem, 0)?);
    }
    let unmapped = Unmapped {
        count: unmapped_count,
        triples: unmapped_triples,
        truncated: unmapped_truncated,
    };

    let incomplete_count = r.read_count(1)?;
    mem.grow(checked_mul_u64(incomplete_count, size_of::<Class>())?)?;
    let mut incomplete = Vec::with_capacity(incomplete_count);
    for i in 0..incomplete_count {
        if i.is_multiple_of(POLL_EVERY) {
            check(opts)?;
        }
        let iri = r.read_string(&mut mem)?;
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
    for i in 0..excluded_count {
        if i.is_multiple_of(POLL_EVERY) {
            check(opts)?;
        }
        let json_str = r.read_string(&mut mem)?;
        let val: serde_json::Value = serde_json::from_str(&json_str).map_err(|_| {
            Error::Corrupt("kept classification excluded axiom is not valid JSON".into())
        })?;
        let ax = sparkles_owl::json::read_axiom(&val).map_err(|_| {
            Error::Corrupt("kept classification excluded axiom is not a valid OWL axiom".into())
        })?;
        let gap = match r.read_u8()? {
            0 => {
                let rule = r.read_string(&mut mem)?;
                let message = r.read_string(&mut mem)?;
                Gap::Outside { rule, message }
            }
            1 => {
                let why = r.read_string(&mut mem)?;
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
        mem.grow(
            sparkles_owl::classify::excluded_slice_copy_bytes(std::slice::from_ref(&entry)) as u64,
        )?;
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
        for _ in 0..class_count {
            let iri = r.read_string(&mut mem)?;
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
        for _ in 0..parent_count {
            let p = usize::try_from(r.read_varint()?)
                .map_err(|_| Error::Corrupt("kept classification parent index overflow".into()))?;
            parents.push(p);
        }

        let child_count = r.read_count(1)?;
        mem.grow(checked_mul_u64(child_count, size_of::<usize>())?)?;
        let mut children = Vec::with_capacity(child_count);
        for _ in 0..child_count {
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

    // Verify exact EOF and SHA-256 before trusting any decoded structure.
    r.finish_and_verify(&expected_sha256)?;

    let taxonomy = Taxonomy::from_parts_checked(nodes, at, || check(opts))?
        .map_err(|msg| Error::Corrupt(format!("{}: {msg}", path.display())))?;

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
        horn_ranges_left_out,
        clauses,
        dl_contexts,
        dl_stored,
        dl_work,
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
        input: InputKey {
            bound_store_id: persisted_store_id,
            family_id,
            graphs,
            imports: imports_mode,
            mode: read_mode,
            import_targets,
        },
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
    let excluded_bytes = sparkles_owl::classify::excluded_copy_bytes(&excluded);
    let auxiliary_bytes = size_of::<KeptClassification>()
        .saturating_add(source.owned_bytes())
        .saturating_add(pin.owned_bytes())
        .saturating_add(excluded_bytes)
        .saturating_add(incomplete_bytes)
        .saturating_add(super::super::classify::unmapped_bytes(
            &classification.unmapped,
        ))
        .saturating_add(content_fingerprint.capacity());
    let publication_bytes = taxonomy_memory.saturating_add(auxiliary_bytes) as u64;
    mem.cover(publication_bytes)?;
    mem.shrink_to(publication_bytes);

    Ok(LoadOutcome::Loaded(KeptClassification {
        id: result_id,
        source,
        pin,
        classification: Arc::new(classification),
        excluded: Arc::new(ClassifiedExclusions::new(excluded)),
        content_fingerprint,
        assertions_add_nothing,
        auxiliary_bytes,
        memory: Some(mem),
        _lease: None,
    }))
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

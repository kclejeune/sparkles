//! Checkpoints of a circuit's state (spec F13 §8.4), and the same encoding used to move
//! a state from one id space to another.
//!
//! Ids differ between generations, so a checkpoint stores every term as its vocabulary
//! key, the form the change log uses, and loading maps each key to an id of the snapshot
//! being loaded into. A generation switch (compaction) moves the in-memory state the
//! same way, through an encoding that never reaches the disk.
//!
//! **File.** `<root>/views/{name}/main/state-{commit}.bin`, 20-digit commit:
//!
//! | bytes | field |
//! |---|---|
//! | 8 | magic `SPKVIEW\0` |
//! | 4 | format (u32 LE), 1, or 2 for a circuit with a fixed-point operator |
//! | 4 | flags (u32 LE), 0 |
//! | 16 | the dataset's UUID |
//! | 8 | the commit the state reflects (u64 LE) |
//! | 8 | the circuit's fingerprint (u64 LE): a hash of the definition and the compiler's version |
//! | 8 | body length (u64 LE) |
//! | 4 | CRC-32 of the body |
//! | … | body: the term table (varint count, then varint length and key each), then the operators' states |
//!
//! A reader refuses a format it does not know with [`Error::Unsupported`], and the view
//! is then built from scratch while the file is left in place. A circuit writes format 2
//! when it has a fixed-point operator (spec F13 §4.3), whose state follows the other
//! operators' in the body, and format 1 otherwise, so a view without one keeps the format
//! that older releases read. Each circuit reads only its own format: a file of the other
//! is left for the next checkpoint to remove, and the view is built from the data.

use super::budget::BudgetHandle;
use super::terms::Terms;
use super::zset::{Row, ZSet, row_bytes};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::store::Snapshot;
use rustc_hash::FxHashMap;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"SPKVIEW\0";
/// The newest view checkpoint format this release writes and reads: format 2 holds a
/// circuit with a fixed-point operator and format 1 one without.
pub const FORMAT: u32 = 2;
/// The view checkpoint formats this release reads.
pub const FORMATS: &[u32] = &[1, 2];
/// The newest format of internal circuits' checkpoints this release writes and reads:
/// format 2 holds a circuit with annotations (spec F13 §5) and format 1 one without,
/// and formats 3 and 4 do the same for a circuit with a fixed-point operator.
pub const INTERNAL_FORMAT: u32 = 4;
/// The formats of internal circuits' checkpoints this release reads.
pub const INTERNAL_FORMATS: &[u32] = &[1, 2, 3, 4];

/// A kind of checkpoint file: its magic, the format a writer of this kind emits, and
/// the formats this release reads. Every kind shares the header layout above.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    pub magic: &'static [u8; 8],
    pub format: u32,
    /// the formats this release reads, `format` among them
    pub reads: &'static [u32],
    /// what the file holds, for errors
    pub what: &'static str,
}

/// The checkpoints of views without a fixed-point operator,
/// `views/{name}/main/state-{commit}.bin`.
pub const VIEW: Kind = Kind {
    magic: MAGIC,
    format: 1,
    reads: FORMATS,
    what: "view state",
};

/// The checkpoints of views with a fixed-point operator, in format 2 under the same
/// name and magic as [`VIEW`].
pub const VIEW_FIXPOINT: Kind = Kind {
    format: FORMAT,
    ..VIEW
};

/// The kind of checkpoint a view's circuit writes and reads.
pub fn view_kind(fixpoint: bool) -> Kind {
    if fixpoint { VIEW_FIXPOINT } else { VIEW }
}

/// The checkpoints of internal circuits without annotations (spec F13 §3.6),
/// `circuits/{id}/main/state-{commit}.bin` with the magic `SPKCIRC\0`: the header
/// above, then a body that [`super::internal`] lays out.
pub const INTERNAL: Kind = Kind {
    magic: b"SPKCIRC\0",
    format: 1,
    reads: INTERNAL_FORMATS,
    what: "internal circuit state",
};

/// The checkpoints of internal circuits that keep annotations, in format 2 under the
/// same name and magic as [`INTERNAL`].
pub const INTERNAL_ANNOTATED: Kind = Kind {
    format: 2,
    ..INTERNAL
};

/// The kind of checkpoint an internal circuit writes and reads: format 1 plus one with
/// annotations and plus two with a fixed-point operator.
pub fn internal_kind(annotated: bool, fixpoint: bool) -> Kind {
    Kind {
        format: 1 + u32::from(annotated) + 2 * u32::from(fixpoint),
        ..INTERNAL
    }
}
const HEADER: usize = 8 + 4 + 4 + 16 + 8 + 8 + 8 + 4;

/// Encodes a state, mapping ids to the keys of their terms.
pub struct Writer<'a> {
    snap: &'a Snapshot,
    terms: &'a Terms,
    index: FxHashMap<Id, u64>,
    keys: Vec<Vec<u8>>,
    body: Vec<u8>,
    admission: super::budget::ScratchLease,
    error: Option<Error>,
}

impl<'a> Writer<'a> {
    pub fn new(snap: &'a Snapshot, terms: &'a Terms) -> Writer<'a> {
        Self::with_admission(snap, terms, Default::default())
    }

    pub(crate) fn with_admission(
        snap: &'a Snapshot,
        terms: &'a Terms,
        admission: super::budget::ScratchLease,
    ) -> Writer<'a> {
        Writer {
            snap,
            terms,
            index: FxHashMap::default(),
            keys: Vec::new(),
            body: Vec::new(),
            admission,
            error: None,
        }
    }

    fn append(&mut self, bytes: &[u8]) {
        if self.error.is_some() {
            return;
        }
        let old = self.body.capacity();
        let cap = sparkles_budget::sizes::vec_grown(old, self.body.len(), bytes.len(), 1);
        if cap > old {
            if let Err(error) = self.admission.try_reserve(cap as u64) {
                self.error = Some(error);
                return;
            }
            self.body.reserve_exact(cap - self.body.len());
            self.admission.release(old as u64);
        }
        self.body.extend_from_slice(bytes);
    }

    pub fn u64(&mut self, v: u64) {
        let (bytes, len) = encode_u64(v);
        self.append(&bytes[..len]);
    }

    pub fn i64(&mut self, v: i64) {
        self.u64(((v << 1) ^ (v >> 63)) as u64);
    }

    pub fn i128(&mut self, v: i128) {
        self.append(&v.to_le_bytes());
    }

    pub fn bytes(&mut self, b: &[u8]) {
        self.u64(b.len() as u64);
        self.append(b);
    }

    /// An id, as the number of its term in the table (0 for unbound).
    pub fn id(&mut self, id: Id) -> Result<()> {
        if let Some(error) = self.error.take() {
            return Err(error);
        }
        if id.is_undef() {
            self.u64(0);
            return Ok(());
        }
        let n = match self.index.get(&id) {
            Some(&n) => n,
            None => {
                self.admission.try_reserve(160)?;
                let key = self
                    .terms
                    .key_budgeted(self.snap, id, &mut self.admission)?
                    .ok_or_else(|| {
                        Error::Corrupt(format!(
                            "a view's state holds an id with no term ({:#x})",
                            id.0
                        ))
                    })?;
                self.keys.push(key);
                let n = self.keys.len() as u64;
                self.index.insert(id, n);
                n
            }
        };
        self.u64(n);
        Ok(())
    }

    pub fn row(&mut self, r: &[Id]) -> Result<()> {
        self.u64(r.len() as u64);
        for &i in r {
            self.id(i)?;
        }
        Ok(())
    }

    pub fn zset(&mut self, z: &ZSet) -> Result<()> {
        self.u64(z.len() as u64);
        for (r, w) in z.iter() {
            self.row(r)?;
            self.i64(w);
        }
        Ok(())
    }

    /// The term table followed by the body.
    pub fn finish(self) -> Vec<u8> {
        self.finish_charged().unwrap().0
    }

    pub(crate) fn finish_charged(mut self) -> Result<(Vec<u8>, super::budget::ScratchLease)> {
        if let Some(error) = self.error.take() {
            return Err(error);
        }
        let (count, count_len) = encode_u64(self.keys.len() as u64);
        let bytes = self
            .keys
            .iter()
            .fold(self.body.len().saturating_add(count_len), |n, key| {
                n.saturating_add(encode_u64(key.len() as u64).1)
                    .saturating_add(key.len())
            });
        let mut output = self.admission.sibling();
        output.try_reserve(bytes as u64)?;
        let mut out = Vec::with_capacity(bytes);
        out.extend_from_slice(&count[..count_len]);
        for key in &self.keys {
            let (len, width) = encode_u64(key.len() as u64);
            out.extend_from_slice(&len[..width]);
            out.extend_from_slice(key);
        }
        out.extend_from_slice(&self.body);
        drop(self);
        Ok((out, output))
    }
}

fn encode_u64(mut v: u64) -> ([u8; 10], usize) {
    let mut out = [0; 10];
    let mut len = 0;
    while v >= 0x80 {
        out[len] = (v as u8) | 0x80;
        v >>= 7;
        len += 1;
    }
    out[len] = v as u8;
    (out, len + 1)
}

/// Decodes a state into the id space of a snapshot and a fresh set of local terms.
pub struct Reader<'a> {
    body: &'a [u8],
    at: usize,
    ids: Vec<Id>,
    budget: Option<BudgetHandle>,
    ids_lease: super::budget::ScratchLease,
}

fn short() -> Error {
    Error::Corrupt("a view's state ends early".into())
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8], snap: &Snapshot, terms: &mut Terms) -> Result<Reader<'a>> {
        Self::with_budget(data, snap, terms, None)
    }

    pub(crate) fn with_budget(
        data: &'a [u8],
        snap: &Snapshot,
        terms: &mut Terms,
        budget: Option<BudgetHandle>,
    ) -> Result<Reader<'a>> {
        let ids_lease = super::budget::ScratchLease::new(budget.clone());
        let mut r = Reader {
            body: data,
            at: 0,
            ids: vec![Id::UNDEF],
            budget,
            ids_lease,
        };
        let n = r.u64()?;
        for _ in 0..n {
            let k = r.bytes()?;
            // Pre-admit id table growth and any new local-term storage before inserting.
            let next_ids_cap = sparkles_budget::sizes::vec_grown(
                r.ids.capacity(),
                r.ids.len(),
                1,
                std::mem::size_of::<Id>(),
            );
            let next_ids_bytes = (next_ids_cap as u64) * std::mem::size_of::<Id>() as u64;
            if next_ids_bytes > r.ids_lease.bytes() {
                r.ids_lease.try_set(next_ids_bytes)?;
            }
            let id = terms.intern_key_budgeted(
                snap,
                k,
                |delta| r.charge_state(delta),
                |delta| r.release_state(delta),
            )?;
            r.ids.push(id);
        }
        Ok(r)
    }

    pub(crate) fn budget_handle(&self) -> Option<BudgetHandle> {
        self.budget.clone()
    }

    /// Pre-admit decoded persistent state bytes against the circuit's budget during
    /// checkpoint loading.
    pub(crate) fn charge_state(&self, delta: u64) -> Result<()> {
        if delta == 0 {
            return Ok(());
        }
        if let Some(budget) = &self.budget {
            budget.try_reserve_pass(delta)?;
        }
        Ok(())
    }

    /// Release excess pre-admitted persistent state bytes when an actual allocation is
    /// smaller than its conservative preflight estimate.
    pub(crate) fn release_state(&self, delta: u64) {
        if delta == 0 {
            return;
        }
        if let Some(budget) = &self.budget {
            budget.release_pass(delta);
        }
    }

    pub(crate) fn scratch_lease(&self) -> super::budget::ScratchLease {
        super::budget::ScratchLease::new(self.budget.clone())
    }

    /// Atomically move `bytes` from `lease` into pass/state credit without releasing
    /// or re-reserving against the upstream pool.
    pub(crate) fn commit_scratch_to_state(
        &self,
        lease: &mut super::budget::ScratchLease,
        bytes: u64,
    ) {
        if bytes == 0 {
            return;
        }
        if let Some(budget) = &self.budget {
            let moved = budget.move_scratch_to_pass(lease, bytes);
            debug_assert_eq!(moved, bytes);
        } else {
            lease.release(bytes);
        }
    }

    pub fn u64(&mut self) -> Result<u64> {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let b = *self.body.get(self.at).ok_or_else(short)?;
            self.at += 1;
            if shift >= 64 {
                return Err(Error::Corrupt(
                    "a view's state has a malformed number".into(),
                ));
            }
            v |= ((b & 0x7f) as u64) << shift;
            if b < 0x80 {
                return Ok(v);
            }
            shift += 7;
        }
    }

    pub fn i64(&mut self) -> Result<i64> {
        let v = self.u64()?;
        Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
    }

    pub fn i128(&mut self) -> Result<i128> {
        let b = self.body.get(self.at..self.at + 16).ok_or_else(short)?;
        self.at += 16;
        Ok(i128::from_le_bytes(b.try_into().expect("16 bytes")))
    }

    pub fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.u64()? as usize;
        let b = self
            .body
            .get(self.at..self.at.checked_add(n).ok_or_else(short)?)
            .ok_or_else(short)?;
        self.at += n;
        Ok(b)
    }

    pub fn id(&mut self) -> Result<Id> {
        let n = self.u64()? as usize;
        self.ids
            .get(n)
            .copied()
            .ok_or_else(|| Error::Corrupt("a view's state names a term it does not hold".into()))
    }

    pub fn row(&mut self) -> Result<Row> {
        let n = self.u64()? as usize;
        if n > 1 << 16 {
            return Err(Error::Corrupt(
                "a view's state has an impossible row".into(),
            ));
        }
        (0..n).map(|_| self.id()).collect()
    }

    /// Decode a row whose encoded width must equal `expected`, pre-admitting
    /// `expected * size_of::<Id>()` bytes into `lease` before allocating the row buffer.
    pub(crate) fn row_exact_leased(
        &mut self,
        expected: usize,
        lease: &mut super::budget::ScratchLease,
    ) -> Result<Row> {
        let n = self.u64()?;
        if n != expected as u64 {
            return Err(Error::Corrupt(format!(
                "a view's state has a row of width {n}, expected {expected}"
            )));
        }
        let row_bytes = (expected as u64).saturating_mul(std::mem::size_of::<Id>() as u64);
        lease.try_reserve(row_bytes)?;
        let mut out = Vec::with_capacity(expected);
        for _ in 0..expected {
            out.push(self.id()?);
        }
        Ok(out.into_boxed_slice())
    }

    pub fn zset(&mut self) -> Result<ZSet> {
        let n = self.u64()?;
        let mut z = ZSet::new();
        let mut charged = 0u64;
        for _ in 0..n {
            let r = self.row()?;
            let width = r.len();
            let w = self.i64()?;
            let next = (z.len() as u64 + 1).saturating_mul(row_bytes(width));
            if next > charged {
                self.charge_state(next - charged)?;
                charged = next;
            }
            z.add(r, w);
        }
        Ok(z)
    }

    pub fn done(&self) -> bool {
        self.at == self.body.len()
    }
}

/// The header of a checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub dataset: uuid::Uuid,
    pub commit: u64,
    pub fingerprint: u64,
}

fn crc32(b: &[u8]) -> u32 {
    let mut h = flate2::Crc::new();
    h.update(b);
    h.sum()
}

/// The bytes of a checkpoint file.
pub fn encode(h: &Header, body: &[u8]) -> Vec<u8> {
    encode_as(VIEW, h, body)
}

/// The bytes of a checkpoint file of `kind`.
pub fn encode_as(kind: Kind, h: &Header, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + body.len());
    out.extend_from_slice(&encoded_header(kind, h, body));
    out.extend_from_slice(body);
    out
}

fn encoded_header(kind: Kind, h: &Header, body: &[u8]) -> [u8; HEADER] {
    let mut out = [0; HEADER];
    out[..8].copy_from_slice(kind.magic);
    out[8..12].copy_from_slice(&kind.format.to_le_bytes());
    out[16..32].copy_from_slice(h.dataset.as_bytes());
    out[32..40].copy_from_slice(&h.commit.to_le_bytes());
    out[40..48].copy_from_slice(&h.fingerprint.to_le_bytes());
    out[48..56].copy_from_slice(&(body.len() as u64).to_le_bytes());
    out[56..60].copy_from_slice(&crc32(body).to_le_bytes());
    out
}

/// The header and body of a checkpoint file. A format newer than this release reads is
/// [`Error::Unsupported`], and damage is [`Error::Corrupt`].
pub fn decode(b: &[u8]) -> Result<(Header, &[u8])> {
    decode_as(VIEW, b)
}

/// [`decode`] for a checkpoint file of `kind`.
pub fn decode_as(kind: Kind, b: &[u8]) -> Result<(Header, &[u8])> {
    let what = kind.what;
    if b.len() < 16 || &b[..8] != kind.magic {
        return Err(Error::Corrupt(format!("not a {what} file")));
    }
    let format = u32::from_le_bytes(b[8..12].try_into().expect("4 bytes"));
    if format != kind.format {
        let reads: Vec<String> = kind.reads.iter().map(|f| f.to_string()).collect();
        return Err(if kind.reads.contains(&format) {
            Error::Unsupported(format!(
                "the {what} has format {format}, and this circuit's state is format {}",
                kind.format
            ))
        } else {
            Error::Unsupported(format!(
                "the {what} has format {format}; Sparkles {} reads formats {}. It was \
                 written by another release",
                env!("CARGO_PKG_VERSION"),
                reads.join(" and ")
            ))
        });
    }
    if b.len() < HEADER {
        return Err(Error::Corrupt(
            "a view state file ends in its header".into(),
        ));
    }
    let u = |r: std::ops::Range<usize>| u64::from_le_bytes(b[r].try_into().expect("8 bytes"));
    let dataset = uuid::Uuid::from_slice(&b[16..32]).map_err(|e| Error::Corrupt(e.to_string()))?;
    let commit = u(32..40);
    let fingerprint = u(40..48);
    let len = u(48..56) as usize;
    let crc = u32::from_le_bytes(b[56..60].try_into().expect("4 bytes"));
    let body = b
        .get(HEADER..HEADER.checked_add(len).ok_or_else(short)?)
        .ok_or_else(|| Error::Corrupt("a view state file is truncated".into()))?;
    if crc32(body) != crc {
        return Err(Error::Corrupt(
            "a view state file fails its checksum".into(),
        ));
    }
    Ok((
        Header {
            dataset,
            commit,
            fingerprint,
        },
        body,
    ))
}

/// The name of the checkpoint of commit `commit`.
pub fn file_name(commit: u64) -> String {
    format!("state-{commit:020}.bin")
}

/// The checkpoints in `dir`, newest first.
pub fn list(dir: &Path) -> Vec<(u64, PathBuf)> {
    let mut out: Vec<(u64, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let n = name.strip_prefix("state-")?.strip_suffix(".bin")?;
            Some((n.parse().ok()?, e.path()))
        })
        .collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.0));
    out
}

/// Write a checkpoint atomically, then remove the older ones this release can read.
pub fn write(dir: &Path, h: &Header, body: &[u8]) -> Result<()> {
    write_with(dir, h, body, || {})
}

/// [`write`], calling `before_rename` once the file is written and synced under its
/// temporary name and before it is renamed into place. A crash there leaves the
/// temporary file, which [`list`] does not read and the next checkpoint removes.
pub fn write_with(dir: &Path, h: &Header, body: &[u8], before_rename: impl FnOnce()) -> Result<()> {
    write_as(VIEW, dir, h, body, before_rename)
}

/// [`write_with`] for a checkpoint file of `kind`. Older files of `kind` in a format
/// this release reads are removed, and files of another kind or format are left alone.
pub fn write_as(
    kind: Kind,
    dir: &Path,
    h: &Header,
    body: &[u8],
    before_rename: impl FnOnce(),
) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(file_name(h.commit));
    let tmp = path.with_extension("tmp");
    let ours = |p: &Path| -> std::io::Result<bool> {
        use std::io::Read;
        let mut b = [0; 12];
        let mut file = std::fs::File::open(p)?;
        if file.read_exact(&mut b).is_err() {
            return Ok(false);
        }
        Ok(&b[..8] == kind.magic
            && kind
                .reads
                .contains(&u32::from_le_bytes(b[8..12].try_into().expect("4 bytes"))))
    };
    // a file of the same commit that another release wrote is left in place
    if let Ok(false) = ours(&path) {
        return Err(Error::Unsupported(format!(
            "{} holds a {} this release does not write over",
            path.display(),
            kind.what
        )));
    }
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&encoded_header(kind, h, body))?;
        file.write_all(body)?;
        file.sync_all()?;
    }
    before_rename();
    std::fs::rename(&tmp, &path)?;
    crate::store::sync_dir(dir)?;
    // the temporary files of checkpoints a crash interrupted
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("state-") && name.ends_with(".tmp") {
            let _ = std::fs::remove_file(e.path());
        }
    }
    for (c, p) in list(dir) {
        if c == h.commit {
            continue;
        }
        // a file another release wrote is left alone
        let known = ours(&p).unwrap_or(false);
        if known {
            let _ = std::fs::remove_file(p);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::incr::budget::ViewBudget;
    use crate::store::{Store, StoreOptions};
    use oxrdf::{NamedNode, Term};

    #[test]
    fn r6_p2_reader_releases_displaced_terms_buffers_across_resizes() {
        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();

        let mut src_terms = Terms::default();
        let mut src_ids = Vec::new();
        for i in 0..250usize {
            let term = Term::NamedNode(NamedNode::new_unchecked(format!("http://ex.org/ck{i}")));
            src_ids.push(src_terms.intern(&snap, &term));
        }
        assert_eq!(src_terms.len(), 250);

        let mut w = Writer::new(&snap, &src_terms);
        for id in &src_ids {
            w.id(*id).unwrap();
        }
        let body = w.finish();

        // Calibrate exact peak across repeated resizes (0->4->...->512 buckets and
        // 0->4->...->256 pointer slots).
        let probe_budget = ViewBudget::new(None, None);
        let mut probe_terms = Terms::default();
        let probe_reader =
            Reader::with_budget(&body, &snap, &mut probe_terms, Some(probe_budget.handle()))
                .expect("unbounded checkpoint vocabulary load succeeds");
        assert_eq!(probe_terms.len(), 250);
        assert_eq!(
            probe_budget.pass_bytes(),
            probe_terms.bytes(),
            "Reader::with_budget must release displaced vocabulary buffers after each resize"
        );
        let tight_cap = probe_budget.peak_bytes();
        let live_after = probe_terms.bytes() + probe_reader.ids_lease.bytes();
        assert!(
            tight_cap > live_after,
            "resize peak ({tight_cap}) must exceed settled live charge ({live_after}) once displaced buffers are released"
        );
        drop(probe_reader);

        // Under a tight finite budget set to the exact resize peak, loading 250 keys
        // succeeds and leaves full freed displaced-buffer headroom for follow-on operator
        // state admission on the same live budget.
        let finite_budget = ViewBudget::new(Some(tight_cap), None);
        let mut loaded_terms = Terms::default();
        let mut reader = Reader::with_budget(
            &body,
            &snap,
            &mut loaded_terms,
            Some(finite_budget.handle()),
        )
        .expect("finite-budget checkpoint load must not accumulate replaced buffers");
        assert_eq!(loaded_terms.len(), 250);
        assert_eq!(finite_budget.pass_bytes(), loaded_terms.bytes());

        let headroom = finite_budget
            .handle()
            .remaining_local()
            .expect("finite budget reports remaining headroom");
        assert!(
            headroom >= 3072,
            "expected >= 3072 B follow-on headroom after releasing displaced resize buffers, got {headroom}"
        );
        assert!(
            tight_cap < loaded_terms.bytes() + reader.ids_lease.bytes() + 10_000,
            "resize peak ({tight_cap}) must not accumulate ~12,924 B of displaced map buffers above settled ({})",
            loaded_terms.bytes() + reader.ids_lease.bytes()
        );
        reader
            .charge_state(headroom)
            .expect("follow-on admission up to remaining headroom must succeed without false OOM");
        assert!(
            matches!(reader.charge_state(1), Err(Error::BudgetExceeded(_))),
            "follow-on admission past the finite cap must still be refused"
        );

        // Decode all 250 encoded IDs to verify reader state integrity.
        for _ in 0..250 {
            let id = reader.id().unwrap();
            assert_eq!(id.tag(), crate::id::Tag::Local);
        }
        assert!(reader.done());
    }
}

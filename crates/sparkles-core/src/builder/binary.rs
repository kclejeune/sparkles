//! Immutable characteristic sets. The JSON summary names the file by length and SHA-256.
//! Opening checks only its fixed header. The first consumer verifies the digest and both
//! record streams once, before even a single set can contribute to an exact answer.
use super::{CharSet, MAX_CHARSETS, Stats};
use crate::error::{Error, Result};
use memmap2::Mmap;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

const MAGIC: &[u8; 8] = b"SPKSETS\0";
/// Older readers can silently omit the sidecar when copying a generation.
pub(crate) const READER: u32 = 17;
pub(crate) const VERSION: u32 = 1;
pub(crate) const BUFFER: usize = 64 << 10;
const HEADER: usize = 40;
/// Bytes hashed, or bytes of records scanned, between two looks at whether to stop.
const CHECK_CHUNK: usize = 256 << 10;
/// How long a check waits for one that runs already between two looks at whether to stop.
const CHECK_WAIT: Duration = Duration::from_millis(10);

fn bad() -> Error {
    Error::Corrupt("stats.bin: invalid characteristic sets or checksum".into())
}

#[derive(Debug)]
struct Mapping {
    map: Mmap,
    digest: String,
    split: usize,
    counts: [usize; 2],
    valid: OnceLock<bool>,
    /// Held during the check, so that a reader waits for one that runs ahead of it.
    checking: Mutex<()>,
}

impl Mapping {
    fn bytes(&self, family: usize) -> &[u8] {
        if family == 0 {
            &self.map[HEADER..self.split]
        } else {
            &self.map[self.split..]
        }
    }

    fn verify(&self) -> Result<()> {
        match self.check(&|| false) {
            Some(true) => Ok(()),
            _ => Err(bad()),
        }
    }

    /// Whether the file is valid, which the first call finds out. `None` when `stop` ended
    /// that call early, which leaves the check to the next one. A call that waits for the
    /// check of another one stops too.
    fn check(&self, stop: &dyn Fn() -> bool) -> Option<bool> {
        if let Some(&valid) = self.valid.get() {
            return Some(valid);
        }
        let _checking = loop {
            if let Some(checking) = self.checking.try_lock_for(CHECK_WAIT) {
                break checking;
            }
            if stop() {
                return None;
            }
        };
        if let Some(&valid) = self.valid.get() {
            return Some(valid);
        }
        let valid = self.validate(stop)?;
        if !valid {
            tracing::warn!(target: "sparkles::builder::binary", "stats.bin failed validation, ignoring its characteristic sets");
        }
        Some(*self.valid.get_or_init(|| valid))
    }

    fn validate(&self, stop: &dyn Fn() -> bool) -> Option<bool> {
        let mut sha = Sha256::new();
        for chunk in self.map.chunks(CHECK_CHUNK) {
            if stop() {
                return None;
            }
            sha.update(chunk);
        }
        if stop() {
            return None;
        }
        if crate::format6::key_hex(&sha.finalize()) != self.digest {
            return Some(false);
        }
        self.well_formed(stop)
    }

    fn well_formed(&self, stop: &dyn Fn() -> bool) -> Option<bool> {
        // a record's head and each of its pairs take 16 bytes
        let mut units = 0usize;
        let mut stopped = || {
            units += 1;
            units.is_multiple_of(CHECK_CHUNK / 16) && stop()
        };
        for family in 0..2 {
            let mut bytes = self.bytes(family);
            for _ in 0..self.counts[family] {
                let Some(row) = take(&mut bytes) else {
                    return Some(false);
                };
                if stopped() {
                    return None;
                }
                if row.subjects == 0 {
                    return Some(false);
                }
                let mut prev = None;
                for (p, t) in row.pairs() {
                    if stopped() {
                        return None;
                    }
                    if prev.is_some_and(|v| v >= p) || t < row.subjects {
                        return Some(false);
                    }
                    prev = Some(p);
                }
            }
            if !bytes.is_empty() {
                return Some(false);
            }
        }
        Some(true)
    }
}

/// The planner reads rows directly. The slice interface for callers that need owned
/// CharSets materializes only the requested family, once across generation clones.
#[derive(Clone, Debug, Default)]
pub struct Sets {
    owned: Vec<CharSet>,
    mapped: Option<Arc<Family>>,
}

#[derive(Debug)]
struct Family {
    file: Arc<Mapping>,
    index: usize,
    decoded: OnceLock<Vec<CharSet>>,
    /// Ordinal to record offset in 16-byte units, shared by generation clones.
    offsets: OnceLock<Box<[u32]>>,
}

#[derive(Clone, Copy)]
pub(crate) struct Row<'a> {
    pub subjects: u64,
    data: Data<'a>,
}

#[derive(Clone, Copy)]
enum Data<'a> {
    Owned(&'a CharSet),
    Mapped(&'a [u8]),
}

fn word(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes[..8].try_into().unwrap())
}

// A record is two little-endian u64s (holders, width), then width (item, count) pairs.
fn take<'a>(bytes: &mut &'a [u8]) -> Option<Row<'a>> {
    let (head, rest) = bytes.split_at_checked(16)?;
    let width = usize::try_from(word(&head[8..])).ok()?;
    let (data, next) = rest.split_at_checked(width.checked_mul(16)?)?;
    *bytes = next;
    Some(Row {
        subjects: word(head),
        data: Data::Mapped(data),
    })
}

impl Row<'_> {
    pub fn well_formed(self) -> bool {
        match self.data {
            Data::Owned(c) => c.preds.len() == c.triples.len(),
            Data::Mapped(_) => true,
        }
    }
    pub fn len(self) -> usize {
        match self.data {
            Data::Owned(c) => c.preds.len().min(c.triples.len()),
            Data::Mapped(b) => b.len() / 16,
        }
    }
    pub fn pair(self, i: usize) -> (u64, u64) {
        match self.data {
            Data::Owned(c) => (c.preds[i], c.triples[i]),
            Data::Mapped(b) => (word(&b[16 * i..]), word(&b[16 * i + 8..])),
        }
    }
    pub fn pairs(self) -> impl ExactSizeIterator<Item = (u64, u64)> {
        (0..self.len()).map(move |i| self.pair(i))
    }
    pub fn contains(self, item: u64) -> bool {
        self.count(item).is_some()
    }
    pub fn count(self, item: u64) -> Option<u64> {
        let (mut lo, mut hi) = (0, self.len());
        while lo < hi {
            let i = lo + (hi - lo) / 2;
            match self.pair(i).0.cmp(&item) {
                std::cmp::Ordering::Less => lo = i + 1,
                std::cmp::Ordering::Greater => hi = i,
                std::cmp::Ordering::Equal => return Some(self.pair(i).1),
            }
        }
        None
    }
    fn decode(self) -> CharSet {
        let mut preds = Vec::with_capacity(self.len());
        let mut triples = Vec::with_capacity(self.len());
        for (pred, count) in self.pairs() {
            preds.push(pred);
            triples.push(count);
        }
        CharSet {
            preds,
            triples,
            subjects: self.subjects,
        }
    }
}

/// Direct pair lookups borrow the same records as a sequential scan.
pub(crate) enum Indexed<'a> {
    Owned(&'a [CharSet]),
    Mapped(&'a [u8], &'a [u32]),
}

impl<'a> Indexed<'a> {
    pub(crate) fn get(&self, i: usize) -> Option<Row<'a>> {
        match self {
            Self::Owned(rows) => {
                let c = rows.get(i)?;
                Some(Row {
                    subjects: c.subjects,
                    data: Data::Owned(c),
                })
            }
            Self::Mapped(bytes, offsets) => {
                let start = (*offsets.get(i)? as usize).checked_mul(16)?;
                take(&mut bytes.get(start..)?)
            }
        }
    }
}

impl Sets {
    /// Maximum temporary allocation before publishing the generation index.
    pub(crate) fn index_bytes(&self) -> u64 {
        self.mapped
            .as_ref()
            .filter(|m| m.offsets.get().is_none())
            .map_or(0, |m| (m.file.counts[m.index] * size_of::<u32>()) as u64)
    }

    pub(crate) fn indexed(
        &self,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Option<Indexed<'_>>> {
        let Some(m) = &self.mapped else {
            return Ok(Some(Indexed::Owned(&self.owned)));
        };
        if m.file.verify().is_err() {
            return Ok(None);
        }
        let bytes = m.file.bytes(m.index);
        let offsets = if let Some(offsets) = m.offsets.get() {
            offsets
        } else {
            // Cancellation never publishes a partial index. Racing builders
            // can finish independently, but only one array is retained.
            let mut offsets = Vec::with_capacity(m.file.counts[m.index]);
            let mut rest = bytes;
            while !rest.is_empty() {
                if offsets.len().is_multiple_of(256) {
                    check()?;
                }
                let Ok(offset) = u32::try_from((bytes.len() - rest.len()) / 16) else {
                    return Ok(None);
                };
                offsets.push(offset);
                take(&mut rest).ok_or_else(bad)?;
            }
            m.offsets.get_or_init(|| offsets.into_boxed_slice())
        };
        Ok(Some(Indexed::Mapped(bytes, offsets)))
    }

    #[cfg(test)]
    pub(crate) fn mapped_undecoded(&self) -> bool {
        self.mapped
            .as_ref()
            .is_some_and(|m| m.decoded.get().is_none())
    }

    pub(crate) fn rows(&self) -> impl Iterator<Item = Row<'_>> {
        let mut bytes = self.mapped.as_ref().map_or(&[][..], |m| {
            if m.file.verify().is_ok() {
                m.file.bytes(m.index)
            } else {
                &[]
            }
        });
        self.owned
            .iter()
            .map(|c| Row {
                subjects: c.subjects,
                data: Data::Owned(c),
            })
            .chain(std::iter::from_fn(move || take(&mut bytes)))
    }
    pub fn len(&self) -> usize {
        match &self.mapped {
            None => self.owned.len(),
            Some(m) if m.file.verify().is_ok() => m.file.counts[m.index],
            Some(_) => 0,
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub(crate) fn heap_bytes(&self) -> u64 {
        let mut bytes = 0;
        let rows = if let Some(m) = &self.mapped {
            bytes += (size_of::<Family>() + 16) as u64;
            bytes += m.offsets.get().map_or(0, |v| size_of_val(&**v) as u64);
            if m.index == 0 {
                bytes += (size_of::<Mapping>() + 16 + m.file.digest.capacity()) as u64;
            }
            m.decoded.get()
        } else {
            Some(&self.owned)
        };
        bytes
            + rows.map_or(0, |v| {
                (v.capacity() * size_of::<CharSet>()) as u64
                    + v.iter()
                        .map(|s| (s.preds.capacity() + s.triples.capacity()) as u64 * 8)
                        .sum::<u64>()
            })
    }
    fn decode(&self) -> Vec<CharSet> {
        let mut rows = Vec::with_capacity(self.len());
        rows.extend(self.rows().map(Row::decode));
        rows
    }
    pub(crate) fn into_vec(self) -> Vec<CharSet> {
        if self.mapped.is_some() {
            self.decode()
        } else {
            self.owned
        }
    }
    pub(crate) fn copy_bytes(&self) -> u64 {
        self.mapped.as_ref().map_or(0, |m| {
            (self.len() * size_of::<CharSet>() + m.file.bytes(m.index).len()) as u64
        })
    }
}

impl From<Vec<CharSet>> for Sets {
    fn from(owned: Vec<CharSet>) -> Self {
        Self {
            owned,
            mapped: None,
        }
    }
}
impl std::ops::Deref for Sets {
    type Target = [CharSet];
    fn deref(&self) -> &[CharSet] {
        match &self.mapped {
            None => &self.owned,
            Some(m) => m.decoded.get_or_init(|| self.decode()),
        }
    }
}
impl<'a> IntoIterator for &'a Sets {
    type Item = &'a CharSet;
    type IntoIter = std::slice::Iter<'a, CharSet>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl PartialEq for Sets {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}
impl Serialize for Sets {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let Some(m) = &self.mapped else {
            return self.owned.serialize(s);
        };
        m.file.verify().map_err(serde::ser::Error::custom)?;
        // Export a conventional JSON array without retaining a decoded family.
        let mut seq = s.serialize_seq(Some(self.len()))?;
        for row in self.rows() {
            seq.serialize_element(&row.decode())?;
        }
        seq.end()
    }
}
impl<'de> Deserialize<'de> for Sets {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Vec::deserialize(d).map(Self::from)
    }
}

impl Stats {
    pub(crate) fn has_mapped_sets(&self) -> bool {
        self.charsets.mapped.is_some()
    }

    pub(crate) fn verify_sets(&self) -> Result<()> {
        if let Some(m) = &self.charsets.mapped {
            m.file.verify()?;
        }
        Ok(())
    }

    /// The check that the first query to use the mapped sets otherwise waits for, which
    /// reads the whole file and hashes it. `None` when nothing is mapped or the check
    /// has run. It takes a function that tells it to stop, and returns `None` when that
    /// ended it early. It holds only the mapping, so a store can close while it runs, and a
    /// query that needs the sets meanwhile waits for its result.
    pub(crate) fn sets_check(
        &self,
    ) -> Option<impl FnOnce(&dyn Fn() -> bool) -> Option<bool> + Send + use<>> {
        let file = &self.charsets.mapped.as_ref()?.file;
        file.valid.get().is_none().then(|| {
            let file = file.clone();
            move |stop: &dyn Fn() -> bool| file.check(stop)
        })
    }

    /// `flat` enumerates files by name. Recheck the path used for a live
    /// backup or clone, since a valid mapping can outlive an unlinked file.
    pub(crate) fn verify_set_source(
        &self,
        dir: &Path,
        check: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        if let Some(family) = &self.charsets.mapped {
            let path = dir.join("stats.bin");
            let md = fs::symlink_metadata(&path)?;
            if !md.is_file()
                || md.len() != family.file.map.len() as u64
                || crate::format6::File::read(&path, check)?.sha256 != family.file.digest
            {
                return Err(bad());
            }
        }
        Ok(())
    }

    pub(crate) fn map_sets(
        &mut self,
        dir: &Path,
        directory: Option<&crate::format6::Directory>,
    ) -> Result<()> {
        if let Some(d) = directory
            && d.stats_binary.as_ref() != self.binary.as_ref()
        {
            return Err(bad());
        }
        let Some(desc) = self.binary.take() else {
            return Ok(());
        };
        let path = dir.join("stats.bin");
        let md = fs::symlink_metadata(&path)?;
        if !md.is_file()
            || md.len() != desc.bytes
            || md.len() < HEADER as u64
            || desc.sha256.len() != 64
            || !desc.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(bad());
        }
        let f = File::open(path)?;
        // SAFETY: as for the permutation mappings, the generation is immutable after
        // publication. Retirement only unlinks it and the mapping pins its inode. Assumes
        // that no external process modifies or truncates the file while mapped.
        let map = unsafe { sparkles_io::mapping::map_published(&f)? };
        if map.len() as u64 != desc.bytes || &map[..8] != MAGIC {
            return Err(bad());
        }
        let u32_at = |i| u32::from_le_bytes(map[i..i + 4].try_into().unwrap());
        crate::formats::CHARACTERISTIC_SETS.check("stats.bin", u32_at(8), None)?;
        let counts = [u32_at(12) as usize, u32_at(16) as usize];
        let split = usize::try_from(word(&map[24..])).map_err(|_| bad())?;
        if u32_at(20) != 0
            || word(&map[32..]) != self.quads
            || !(HEADER..=map.len()).contains(&split)
            || counts.iter().any(|n| *n > MAX_CHARSETS)
            || split - HEADER < counts[0] * 16
            || map.len() - split < counts[1] * 16
            || !self.charsets.is_empty()
            || self
                .correlations
                .get()
                .is_some_and(|c| !c.node_sets.is_empty())
            || self.correlations.is_absent() && counts[1] != 0
        {
            return Err(bad());
        }
        let file = Arc::new(Mapping {
            map,
            digest: desc.sha256,
            split,
            counts,
            valid: OnceLock::new(),
            checking: Mutex::new(()),
        });
        let family = |index| Sets {
            owned: Vec::new(),
            mapped: Some(Arc::new(Family {
                file: file.clone(),
                index,
                decoded: OnceLock::new(),
                offsets: OnceLock::new(),
            })),
        };
        self.charsets = family(0);
        if let Some(c) = self.correlations.get_mut() {
            c.node_sets = family(1);
        }
        Ok(())
    }

    pub(crate) fn write_files(mut self, dir: &Path) -> Result<()> {
        self.verify_sets()?;
        let subjects = std::mem::take(&mut self.charsets);
        let nodes = self
            .correlations
            .get_mut()
            .map(|c| std::mem::take(&mut c.node_sets))
            .unwrap_or_default();
        if subjects.len() > MAX_CHARSETS
            || nodes.len() > MAX_CHARSETS
            || subjects
                .rows()
                .chain(nodes.rows())
                .any(|r| !r.well_formed())
        {
            return Err(bad());
        }
        // Keep an empty generation readable at the existing dataset floor.
        if subjects.is_empty() && nodes.is_empty() {
            return self.write_summary(dir);
        }
        let split = HEADER as u64
            + subjects
                .rows()
                .map(|s| 16 + s.len() as u64 * 16)
                .sum::<u64>();
        let mut out = BufWriter::with_capacity(BUFFER, File::create(dir.join("stats.bin"))?);
        let mut hash = Sha256::new();
        let mut bytes = 0;
        let mut emit = |b: &[u8]| -> std::io::Result<()> {
            hash.update(b);
            bytes += b.len() as u64;
            out.write_all(b)
        };
        emit(MAGIC)?;
        emit(&VERSION.to_le_bytes())?;
        emit(&(subjects.len() as u32).to_le_bytes())?;
        emit(&(nodes.len() as u32).to_le_bytes())?;
        emit(&0u32.to_le_bytes())?;
        emit(&split.to_le_bytes())?;
        emit(&self.quads.to_le_bytes())?;
        for row in subjects.rows().chain(nodes.rows()) {
            emit(&row.subjects.to_le_bytes())?;
            emit(&(row.len() as u64).to_le_bytes())?;
            for (item, n) in row.pairs() {
                emit(&item.to_le_bytes())?;
                emit(&n.to_le_bytes())?;
            }
        }
        out.flush()?;
        out.get_ref().sync_all()?;
        drop(out);
        self.binary = Some(crate::format6::File {
            bytes,
            sha256: crate::format6::key_hex(&hash.finalize()),
        });
        self.write_summary(dir)
    }

    fn write_summary(&self, dir: &Path) -> Result<()> {
        let mut json = BufWriter::with_capacity(BUFFER, File::create(dir.join("stats.json"))?);
        serde_json::to_writer(&mut json, self).map_err(std::io::Error::from)?;
        json.flush()?;
        json.get_ref().sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::correlations::{CorrelationSlot, Correlations};

    fn fixture(n: usize) -> Stats {
        let sets: Vec<_> = (0..n)
            .map(|i| CharSet {
                preds: vec![1, i as u64 + 2],
                subjects: 1,
                triples: vec![2, 1],
            })
            .collect();
        Stats {
            quads: n as u64 * 3,
            distinct_subjects: n as u64,
            charsets: sets.clone().into(),
            correlations: CorrelationSlot::Present(Box::new(Correlations {
                version: super::super::correlations::VERSION,
                node_sets: sets.into(),
                ..Default::default()
            })),
            ..Default::default()
        }
    }
    fn read(dir: &Path) -> Result<Stats> {
        let mut stats: Stats = serde_json::from_slice(&fs::read(dir.join("stats.json"))?).unwrap();
        stats.map_sets(dir, None)?;
        Ok(stats)
    }

    #[test]
    fn legacy_and_mapped_sets_agree_without_decoding_unused_rows() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let stats = fixture(MAX_CHARSETS);
        let legacy = serde_json::to_vec(&stats).unwrap();
        fs::write(dir.join("stats.json"), &legacy).unwrap();
        let old = read(dir).unwrap();
        stats.write_files(dir).unwrap();
        assert!(fs::metadata(dir.join("stats.json")).unwrap().len() < 1024);
        let new = read(dir).unwrap();
        assert!(new.heap_bytes() < 1024);
        let family = new.charsets.mapped.as_ref().unwrap();
        assert!(family.file.valid.get().is_none());
        assert_eq!(
            new.charsets.rows().map(Row::decode).collect::<Vec<_>>(),
            &*old.charsets
        );
        assert_eq!(family.file.valid.get(), Some(&true));
        assert!(family.decoded.get().is_none());
        assert!(new.heap_bytes() < 1024);
        assert_eq!(serde_json::to_vec(&new).unwrap(), legacy);
        assert!(family.decoded.get().is_none());
    }

    #[test]
    fn mapped_row_index_is_cancellable_and_shared_without_decoding() {
        let tmp = tempfile::tempdir().unwrap();
        let mut stats = fixture(600);
        let mut sets = stats.charsets.into_vec();
        for row in sets.iter_mut().step_by(3) {
            row.preds.truncate(1);
            row.triples.truncate(1);
        }
        stats.charsets = sets.clone().into();
        stats.write_files(tmp.path()).unwrap();
        let rows = read(tmp.path()).unwrap().charsets;
        let clone = rows.clone();
        let initial = rows.heap_bytes();
        let bytes = rows.index_bytes();
        assert_eq!(bytes, 600 * 4);
        let mut checks = 0;
        let cancelled = rows.indexed(|| {
            checks += 1;
            if checks == 2 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        assert_eq!(rows.heap_bytes(), initial);
        let index = rows.indexed(|| Ok(())).unwrap().unwrap();
        assert_eq!(rows.heap_bytes(), initial + bytes);
        assert_eq!(clone.index_bytes(), 0);
        let cached = clone.indexed(|| panic!("rebuilt index")).unwrap().unwrap();
        for i in [599, 0, 256, 3, 5] {
            assert_eq!(index.get(i).unwrap().decode(), sets[i]);
            assert_eq!(cached.get(i).unwrap().decode(), sets[i]);
        }
        assert!(index.get(600).is_none());
        assert!(rows.mapped_undecoded());
    }

    #[test]
    fn a_check_ahead_of_the_first_use_serves_every_clone() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert!(fixture(3).sets_check().is_none());
        fixture(3).write_files(dir).unwrap();
        let stats = read(dir).unwrap();
        let clone = stats.clone();
        let check = stats.sets_check().unwrap();
        // making the check reads nothing
        let mapped = |s: &Stats| {
            s.charsets
                .mapped
                .as_ref()
                .unwrap()
                .file
                .valid
                .get()
                .copied()
        };
        assert_eq!(mapped(&clone), None);
        // stopped before it starts and halfway, it decides nothing
        assert_eq!(check(&|| true), None);
        let looks = std::cell::Cell::new(0);
        let halfway = stats.sets_check().unwrap()(&|| looks.replace(looks.get() + 1) == 1);
        assert_eq!((halfway, looks.get()), (None, 2));
        assert_eq!(mapped(&clone), None);
        // it outlives the statistics it came from
        let check = stats.sets_check().unwrap();
        drop(stats);
        let ran = std::thread::spawn(move || check(&|| false)).join().unwrap();
        assert_eq!(ran, Some(true));
        assert_eq!(mapped(&clone), Some(true));
        assert!(clone.sets_check().is_none());

        // a damaged file is still refused
        let path = dir.join("stats.bin");
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, &bytes).unwrap();
        let stats = read(dir).unwrap();
        assert_eq!(stats.sets_check().unwrap()(&|| false), Some(false));
        assert_eq!(stats.charsets.rows().count(), 0);
        assert!(stats.verify_sets().is_err());
    }

    #[test]
    fn a_check_stops_while_it_scans_the_records() {
        let tmp = tempfile::tempdir().unwrap();
        fixture(MAX_CHARSETS).write_files(tmp.path()).unwrap();
        let stats = read(tmp.path()).unwrap();
        let file = &stats.charsets.mapped.as_ref().unwrap().file;
        let hashing = file.map.len().div_ceil(CHECK_CHUNK) + 1;
        let scanning = (file.map.len() - HEADER) / CHECK_CHUNK;
        assert!(scanning > 2);
        let looks = std::cell::Cell::new(0);
        for last in [hashing + 1, hashing + scanning] {
            looks.set(0);
            let stop = || {
                looks.set(looks.get() + 1);
                looks.get() == last
            };
            assert_eq!(stats.sets_check().unwrap()(&stop), None);
            assert_eq!(looks.get(), last);
            assert!(file.valid.get().is_none());
        }
        looks.set(0);
        let count = || {
            looks.set(looks.get() + 1);
            false
        };
        assert_eq!(stats.sets_check().unwrap()(&count), Some(true));
        assert_eq!(looks.get(), hashing + scanning);
    }

    #[test]
    fn a_check_stops_while_it_waits_for_another() {
        let tmp = tempfile::tempdir().unwrap();
        fixture(3).write_files(tmp.path()).unwrap();
        let stats = read(tmp.path()).unwrap();
        let file = &stats.charsets.mapped.as_ref().unwrap().file;
        let check = stats.sets_check().unwrap();
        let running = file.checking.lock();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(check(&|| true)));
        assert_eq!(rx.recv_timeout(Duration::from_secs(60)), Ok(None));
        drop(running);
        assert!(file.valid.get().is_none());
        assert!(stats.verify_sets().is_ok());
    }

    #[test]
    fn narrow_sets_fit_the_decoding_charge() {
        let tmp = tempfile::tempdir().unwrap();
        let mut stats = fixture(3);
        let mut sets = stats.charsets.into_vec();
        for row in &mut sets {
            row.preds.truncate(1);
            row.triples.truncate(1);
        }
        stats.charsets = sets.into();
        stats.write_files(tmp.path()).unwrap();
        let sets = read(tmp.path()).unwrap().charsets;
        let budget = sets.copy_bytes();
        let initial = sets.heap_bytes();
        assert_eq!(sets[..].len(), 3);
        assert!(sets.heap_bytes() - initial <= budget);
        let decoded = Sets::from(sets.into_vec());
        assert!(decoded.heap_bytes() <= budget);
    }

    #[test]
    fn refuses_future_versions_and_rejects_corruption_before_using_any_row() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fixture(2).write_files(dir).unwrap();
        let path = dir.join("stats.bin");
        let mut bytes = fs::read(&path).unwrap();
        bytes[8] += 1;
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(read(dir), Err(Error::Unsupported(_))));
        bytes[8] -= 1;
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, &bytes).unwrap();
        let stats = read(dir).unwrap();
        for sets in [
            &stats.charsets,
            &stats.correlations.get().unwrap().node_sets,
        ] {
            assert_eq!(sets.len(), sets[..].len());
            assert!(sets.is_empty());
        }
        assert!(stats.verify_sets().is_err());
        assert_eq!(stats.charsets.rows().count(), 0);
        assert!(serde_json::to_vec(&stats).is_err());
        drop(stats);
        fs::write(&path, &bytes[..HEADER]).unwrap();
        assert!(read(dir).is_err());
    }
}

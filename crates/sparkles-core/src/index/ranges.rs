//! Range-local file offsets, generation-wide row and block ordinals.
use super::*;
use crate::format6::{Directory, Range, bad};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, Weak},
};

pub(crate) fn rotate(word: u64, g: u8) -> u64 {
    if g == 0 || word >> 60 != crate::id::Tag::Vocab as u64 {
        return word;
    }
    let mask = crate::id::PAYLOAD_MASK;
    let p = word & mask;
    (word & !mask) | (p >> g) | ((p << (60 - g)) & mask)
}
pub(crate) fn restore(values: &mut [u64], g: u8) {
    if g != 0 {
        for x in values {
            *x = rotate(*x, 60 - g)
        }
    }
}

struct Physical {
    descriptor: Range,
    shift: u8,
    uid: u64,
}
type Identity = (uuid::Uuid, u32, Perm);
static SHARED: LazyLock<Mutex<HashMap<Identity, Weak<Physical>>>> = LazyLock::new(Default::default);

// mtime, unlike ctime, is unchanged by hard linking. Only reuse
// validation of the same immutable files, never of an independent copy.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Stamp(u64, u64, u64, std::time::SystemTime);
fn stamps(stem: &Path) -> Option<[Stamp; 3]> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let read = |ext: &str| {
            let m = stem.with_extension(ext).symlink_metadata().ok()?;
            if !m.is_file() {
                return None;
            }
            Some(Stamp(m.dev(), m.ino(), m.len(), m.modified().ok()?))
        };
        Some([read("dat")?, read("meta")?, read("seg")?])
    }
    #[cfg(not(unix))]
    {
        let _ = stem;
        None
    }
}

struct Member {
    stamps: Option<[Stamp; 3]>,
    slot: Arc<crate::store::tier::Slot>,
    start: usize,
    /// the data bytes of the members before this one
    bytes_before: usize,
    path: PathBuf,
    physical: Arc<Physical>,
    lock: Mutex<Weak<Mmap>>,
}

impl Drop for Member {
    fn drop(&mut self) {
        // A retired inode must not keep consuming space through a cache
        // reference after the last logical reader has disappeared.
        crate::format6::mappings::release_warm(self.lock.get_mut());
    }
}

// Keep the process charge with the shared block array across independently
// opened readers. The caller's own budget still charges its full view.
struct BlockDirectory {
    blocks: Arc<Vec<BlockMeta>>,
    _charge: crate::format6::mappings::Metadata,
}

pub(super) struct Ranges {
    segments: Arc<Segments>,
    perm: Perm,
    directory: Arc<BlockDirectory>,
    members: Vec<Member>,
    pub(super) metadata: crate::format6::mappings::Metadata,
    retired: std::sync::OnceLock<Vec<Option<Arc<Mmap>>>>,
}

// Collection may unlink a generation before an existing snapshot first visits
// its last range. Convert live path dependencies to mapping leases before the
// rename. A failed reservation leaves the directory in place for a later GC.
static LIVE: LazyLock<Mutex<Vec<Weak<Ranges>>>> = LazyLock::new(Default::default);

pub(crate) fn pin_before_unlink(dir: &Path) -> Result<()> {
    let readers: Vec<_> = {
        let mut live = LIVE.lock();
        live.retain(|w| w.strong_count() != 0);
        if live.is_empty() {
            return Ok(());
        }
        let dir = dir.canonicalize()?;
        live.iter()
            .filter_map(Weak::upgrade)
            .filter(|r| {
                r.retired.get().is_none()
                    && r.members.first().is_some_and(|m| m.path.starts_with(&dir))
            })
            .collect()
    };
    for reader in readers {
        let maps = reader
            .members
            .iter()
            .map(|m| {
                if m.slot.cold() {
                    Ok(None)
                } else {
                    reader.acquire(m.start, false).map(Some)
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let _ = reader.retired.set(maps);
    }
    Ok(())
}

impl Ranges {
    fn position(&self, b: usize) -> usize {
        self.members.partition_point(|m| m.start <= b) - 1
    }
    fn member(&self, b: usize) -> &Member {
        &self.members[self.position(b)]
    }
    fn acquire(&self, b: usize, no_wait: bool) -> Result<Arc<Mmap>> {
        let i = self.position(b);
        if let Some(map) = self.retired.get().and_then(|maps| maps[i].as_ref()) {
            return Ok(map.clone());
        }
        let member = &self.members[i];
        // Never hold the member mutex across a fill. A local-only reader
        // could have checked the slot just before eviction. The cache gate
        // serializes downloads and the mapping pool shares the resulting inode.
        if let Some(map) = member.lock.lock().upgrade() {
            return Ok(map);
        }
        let map = member.slot.with_file(&member.path, no_wait, |path| {
            crate::format6::mappings::acquire(path, &member.physical.descriptor.dat, true)
        })?;
        *member.lock.lock() = Arc::downgrade(&map);
        Ok(map)
    }
    /// The mapping of block `b`'s range for a read hint: one that a reader holds, or the
    /// generation's own file. It never waits, downloads or verifies a file.
    fn acquire_for_hint(&self, b: usize) -> Option<Arc<Mmap>> {
        let i = self.position(b);
        if let Some(map) = self.retired.get().and_then(|maps| maps[i].as_ref()) {
            return Some(map.clone());
        }
        let member = &self.members[i];
        if let Some(map) = member.lock.try_lock()?.upgrade() {
            return Some(map);
        }
        let map = member.slot.with_local_file(&member.path, |path| {
            crate::format6::mappings::acquire_for_hint(path, &member.physical.descriptor.dat)
        })?;
        *member.lock.try_lock()? = Arc::downgrade(&map);
        Some(map)
    }
}

impl PermIndex {
    pub(crate) fn pin_for_update(
        &self,
        pins: &mut Vec<Arc<Mmap>>,
        opts: &crate::guard::WriteOptions,
    ) -> Result<()> {
        if let Some(ranges) = &self.ranges {
            for member in &ranges.members {
                opts.check()?;
                pins.push(ranges.acquire(member.start, opts.no_wait)?);
            }
        }
        Ok(())
    }

    pub(crate) fn has_ranges(&self) -> bool {
        self.ranges.is_some()
    }

    pub(crate) fn has_cold_ranges(&self) -> bool {
        self.ranges
            .as_ref()
            .is_some_and(|r| r.members.iter().any(|m| m.slot.cold()))
    }

    #[cfg(all(test, unix))]
    pub(crate) fn shares_maps(&self, other: &Self) -> bool {
        self.segs.children[0].1.map.as_slice().as_ptr()
            == other.segs.children[0].1.map.as_slice().as_ptr()
            && Arc::ptr_eq(&self.mapping(0).unwrap(), &other.mapping(0).unwrap())
    }
    pub(crate) fn open_ranges<C: crate::budgeted::BudgetControl>(
        dir: &Path,
        perm: Perm,
        d: &Directory,
        control: &mut C,
    ) -> Result<Self> {
        // Directory::validate permits a missing nonempty order only for
        // default-gspo-v1. An empty base has no frames to project.
        let source = if perm == Perm::Gspo
            && d.permutations.gspo.is_empty()
            && !d.permutations.spo.is_empty()
        {
            Perm::Spo
        } else {
            perm
        };
        let seed = Self::open_source(
            dir,
            perm,
            source,
            d.shift,
            d.permutations.get(source),
            d.layout.is_some(),
            control,
        )?;
        if let Some(layout) = &d.layout
            && !layout.runs.is_empty()
        {
            return recipes::open(dir, seed, layout, control);
        }
        Ok(seed)
    }

    pub(crate) fn open_members<C: crate::budgeted::BudgetControl>(
        dir: &Path,
        perm: Perm,
        shift: u8,
        ranges: &[Range],
        control: &mut C,
    ) -> Result<Self> {
        Self::open_source(dir, perm, perm, shift, ranges, false, control)
    }

    fn open_source<C: crate::budgeted::BudgetControl>(
        dir: &Path,
        perm: Perm,
        source: Perm,
        shift: u8,
        ranges: &[Range],
        layered: bool,
        control: &mut C,
    ) -> Result<Self> {
        let project = |mut key: Key| -> Result<Key> {
            if source != perm {
                if key[3] != Id::DEFAULT_GRAPH.0 {
                    return Err(bad("non-default SPO fence with virtual GSPO"));
                }
                key.rotate_right(1);
            }
            Ok(key)
        };
        let dir = dir.canonicalize()?;
        let mut metadata = crate::format6::mappings::Metadata::default();
        let mut blocks: Vec<BlockMeta> = Vec::new();
        let mut segments = Segments::empty();
        let mut members = Vec::new();
        let range_bytes = (size_of::<Member>()
            + size_of::<Physical>()
            + size_of::<Segments>()
            + dir.as_os_str().len()
            + 512) as u64;
        metadata.reserve(range_bytes * ranges.len() as u64)?;
        control.charge(
            (range_bytes - size_of::<Member>() as u64 - size_of::<Segments>() as u64)
                * ranges.len() as u64,
        )?;
        control.reserve(&mut members, ranges.len())?;
        control.reserve(&mut segments.children, ranges.len())?;
        let count = ranges.iter().try_fold(0usize, |sum, r| {
            if r.blocks == 0 || r.meta.bytes != u64::from(r.blocks) * META_BYTES as u64 {
                return Err(bad("range metadata size"));
            }
            sum.checked_add(r.blocks as usize)
                .ok_or_else(|| bad("block count overflow"))
        })?;
        let bytes = (count as u64)
            .checked_mul(size_of::<BlockMeta>() as u64)
            .ok_or_else(|| bad("block directory size"))?;
        // Stat outside LIVE. An older `partitioned` snapshot or an independent
        // copy can share the directory without sharing verified seed files.
        let mut files = Vec::new();
        if layered {
            control.reserve(&mut files, ranges.len())?;
            for r in ranges {
                control.check(0)?;
                files.push(stamps(&dir.join(r.owner.stem(source.name()))));
            }
        }
        let mut shared = None;
        let mut reused = None;
        for reader in LIVE.lock().iter().rev().filter_map(Weak::upgrade) {
            if reader.perm != perm
                || reader.members.len() != ranges.len()
                || !reader
                    .members
                    .iter()
                    .zip(ranges)
                    .all(|(m, r)| m.physical.shift == shift && m.physical.descriptor == *r)
            {
                continue;
            }
            shared = Some(reader.directory.clone());
            if !layered {
                break;
            }
            if reader
                .members
                .iter()
                .zip(&files)
                .all(|(m, id)| id.is_some() && m.stamps == *id)
            {
                reused = Some(reader);
                break;
            }
        }

        let mut charge = crate::format6::mappings::Metadata::default();
        if shared.is_some() {
            control.charge(bytes)?;
        } else {
            // Reserve once. Geometric growth across ranges can otherwise
            // hold both directories while the vector moves.
            charge.reserve(bytes)?;
            control.reserve(&mut blocks, count)?;
        }
        let mut rows = 0u64;
        let mut start = 0;
        let mut bytes_before = 0;
        let mut previous = None;
        for r in ranges {
            control.check(0)?;
            let stem = dir.join(r.owner.stem(source.name()));
            let end = start + r.blocks as usize;
            metadata.reserve(u64::from(r.blocks) * (size_of::<usize>() + 8) as u64)?;
            if let Some(reader) = &reused {
                let original = &reader.members[members.len()];
                control.charge((r.blocks as u64 + 1) * size_of::<usize>() as u64)?;
                members.push(Member {
                    stamps: original.stamps,
                    slot: crate::store::tier::Slot::open(&stem.with_extension("dat"), source, r)?,
                    start,
                    bytes_before,
                    path: stem.with_extension("dat"),
                    physical: original.physical.clone(),
                    lock: Mutex::default(),
                });
                rows = rows
                    .checked_add(r.rows)
                    .ok_or_else(|| bad("row overflow"))?;
                start = end;
                bytes_before += r.dat.bytes as usize;
                continue;
            }
            // Copies and legacy readers validate every record.
            use std::io::Read;
            let mut file = File::open(stem.with_extension("meta"))?;
            if file.metadata()?.len() != r.meta.bytes {
                return Err(bad("range metadata size"));
            }
            let (mut local, mut offset) = (0u64, 0u64);
            let mut batch = [0u8; META_BYTES * 64];
            for i in start..end {
                let slot = (i - start) % 64;
                if slot == 0 {
                    file.read_exact(&mut batch[..(end - i).min(64) * META_BYTES])?;
                }
                let record = &batch[slot * META_BYTES..(slot + 1) * META_BYTES];
                control.check(0)?;
                let mut b = BlockMeta::read(record);
                b.first = project(b.first)?;
                b.last = project(b.last)?;
                if b.rows == 0
                    || b.rows as usize > BLOCK_ROWS
                    || b.first > b.last
                    || previous.is_some_and(|last| last >= b.first)
                    || b.row_start != local
                    || b.offset != offset
                {
                    return Err(bad("block boundaries"));
                }
                b.row_start = b
                    .row_start
                    .checked_add(rows)
                    .ok_or_else(|| bad("row overflow"))?;
                local += u64::from(b.rows);
                offset = offset
                    .checked_add(b.col_len.iter().copied().map(u64::from).sum())
                    .ok_or_else(|| bad("column offsets"))?;
                previous = Some(b.last);
                if let Some(directory) = &shared {
                    let original = &directory.blocks[i];
                    if original.first != b.first
                        || original.last != b.last
                        || original.rows != b.rows
                        || original.row_start != b.row_start
                        || original.offset != b.offset
                        || original.col_len != b.col_len
                    {
                        return Err(bad("conflicting shared block metadata"));
                    }
                } else {
                    blocks.push(b);
                }
            }
            drop(file);
            let current = &shared.as_ref().map_or(&blocks, |d| &*d.blocks)[start..end];
            if local != r.rows
                || offset != r.dat.bytes
                || current[0].first != project(r.first)?
                || current.last().unwrap().last != project(r.last)?
            {
                return Err(bad("range endpoints or length"));
            }
            let child = Segments::open_with(
                &stem.with_extension("seg"),
                source,
                current,
                control,
                Some(&r.seg),
            )?;
            if child.packed(0) != (r.codec == crate::format6::Codec::Bp01) {
                return Err(bad("range codec disagrees with segment header"));
            }
            if start == 0 {
                segments.seg_rows = child.seg_rows;
            }
            if child.seg_rows != segments.seg_rows {
                return Err(bad("segment header"));
            }

            for (b, m) in current.iter().enumerate() {
                control.check(0)?;
                let mut sums = [0u64; 4];
                let mut last = None;
                for s in 0..child.count(b) {
                    let key = project(child.first_key(b, s))?;
                    if (s == 0 && key != m.first) || key > m.last || last.is_some_and(|v| v >= key)
                    {
                        return Err(bad("segment fence"));
                    }
                    last = Some(key);
                    for (c, total) in sums.iter_mut().enumerate() {
                        let len = child.frame_len(b, s, c);
                        if len < 4 {
                            return Err(bad("short frame"));
                        }
                        *total += len as u64;
                    }
                }
                if sums != m.col_len.map(u64::from) {
                    return Err(bad("frame lengths"));
                }
            }
            segments.children.push((start, child));
            rows = rows.checked_add(local).ok_or_else(|| bad("row overflow"))?;
            let id = (r.owner.build, r.owner.slot, source);
            let mut table = SHARED.lock();
            let physical = if let Some(old) = table.get(&id).and_then(Weak::upgrade) {
                if old.descriptor != *r || old.shift != shift {
                    return Err(bad("conflicting shared range"));
                }
                old
            } else {
                if table.len() >= table.capacity() {
                    table.retain(|_, v| v.strong_count() != 0);
                }
                let p = Arc::new(Physical {
                    descriptor: r.clone(),
                    shift,
                    uid: next_uid(),
                });
                table.insert(id, Arc::downgrade(&p));
                p
            };
            drop(table);
            members.push(Member {
                stamps: files.get(members.len()).copied().flatten(),
                slot: crate::store::tier::Slot::open(&stem.with_extension("dat"), source, r)?,
                start,
                bytes_before,
                path: stem.with_extension("dat"),
                physical,
                lock: Mutex::default(),
            });
            start = end;
            bytes_before += r.dat.bytes as usize;
        }
        control.drop_vec(files);
        segments.default_gspo = source != perm;
        let segments = if let Some(reader) = reused {
            control.charge(count as u64)?;
            reader.segments.clone()
        } else {
            segments.sparse_reads = control.filled(count)?;
            Arc::new(segments)
        };
        let directory = shared.unwrap_or_else(|| {
            Arc::new(BlockDirectory {
                blocks: Arc::new(blocks),
                _charge: charge,
            })
        });
        let ranges = Arc::new(Ranges {
            segments: segments.clone(),
            perm,
            directory,
            members,
            metadata,
            retired: Default::default(),
        });
        if !ranges.members.is_empty() {
            let mut live = LIVE.lock();
            if live.len() >= live.capacity() {
                live.retain(|w| w.strong_count() != 0);
            }
            live.push(Arc::downgrade(&ranges));
        }
        Ok(Self {
            perm,
            rows,
            blocks: ranges.directory.blocks.clone(),
            segs: segments,
            data: None,
            uid: next_uid(),
            shift,
            layer: None,
            graph: None,
            ranges: Some(ranges),
        })
    }
    pub(super) fn seed_identity(&self, b: usize) -> Option<([Stamp; 3], usize)> {
        let member = self.ranges.as_ref()?.member(b);
        member.stamps.map(|stamp| (stamp, b - member.start))
    }
    /// Only for local, unpublished members owned by the current build.
    pub(crate) fn build_member(&self, b: usize) -> (usize, &Path) {
        let member = self.ranges.as_ref().expect("partitioned build").member(b);
        (member.start, &member.path)
    }

    /// Check each touched range once, before its first output block. Keep the
    /// verified data mapping pinned so every decode and patch sees that inode,
    /// including when the tier cache evicts the file during the rewrite.
    pub(crate) fn verified_range(
        &self,
        b: usize,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Arc<Mmap>> {
        use crate::format6::{File as Descriptor, key_hex};
        use sha2::{Digest, Sha256};

        let ranges = self
            .ranges
            .as_ref()
            .ok_or_else(|| bad("missing range directory"))?;
        let member = ranges.member(b);
        let r = &member.physical.descriptor;
        if Descriptor::read(&member.path.with_extension("meta"), check)? != r.meta {
            return Err(bad("source range metadata digest mismatch"));
        }
        let data = ranges.acquire(b, false)?;
        let segments = self.segs.child(b).1.map.as_slice();
        for (bytes, descriptor) in [(segments, &r.seg), (&data[..], &r.dat)] {
            let mut sha = Sha256::new();
            for chunk in bytes.chunks(64 * 1024) {
                check()?;
                sha.update(chunk);
            }
            if bytes.len() as u64 != descriptor.bytes
                || key_hex(&sha.finalize()) != descriptor.sha256
            {
                return Err(bad("source range digest mismatch"));
            }
        }
        Ok(data)
    }

    pub(super) fn mapping(&self, b: usize) -> Result<Arc<Mmap>> {
        if let Some(r) = &self.ranges {
            return r.acquire(b, false);
        }
        self.data
            .clone()
            .ok_or_else(|| Error::Corrupt("no data".into()))
    }
    /// Whether read hints can apply to this index's blocks: the blocks of a logical view have
    /// no bytes of their own.
    pub(super) fn hintable(&self) -> bool {
        self.layer.is_none() && (self.data.is_some() || self.ranges.is_some())
    }
    /// The mapping that holds block `b`, for a read hint. A hint never waits: a range that is
    /// not on this host, needs a check of its digest or cannot be mapped gets none, and its
    /// reader downloads it, checks it or reports the error.
    pub(super) fn hint_map(&self, b: usize) -> Option<Arc<Mmap>> {
        if self.layer.is_some() {
            return None;
        }
        if self.data.is_some() {
            return self.data.clone();
        }
        self.ranges.as_ref()?.acquire_for_hint(b)
    }
    /// The data file that holds block `b`.
    pub(super) fn data_file(&self, b: usize) -> DataFile {
        match &self.ranges {
            Some(r) => {
                let i = r.position(b);
                DataFile {
                    first: r.members[i].start,
                    end: (r.members.get(i + 1)).map_or(self.blocks.len(), |m| m.start),
                    start: r.members[i].bytes_before,
                }
            }
            None => DataFile {
                first: 0,
                end: self.blocks.len(),
                start: 0,
            },
        }
    }
    pub(super) fn identity(&self, b: usize) -> (u64, usize) {
        // Never alias projected columns with their physical SPO cache keys.
        if self.layer.is_some() || self.segs.default_gspo {
            return (self.uid, b);
        }
        if let Some(r) = &self.ranges {
            let m = r.member(b);
            return (m.physical.uid, b - m.start);
        }
        (self.uid, b)
    }
    /// The inverse of [`Self::identity`]: every uid under which the block cache keeps this
    /// index's blocks, with the ordinal in this index of the uid's block 0.
    pub(super) fn cache_uids(&self) -> Vec<(u64, usize)> {
        match &self.ranges {
            Some(r) if self.layer.is_none() && !self.segs.default_gspo => r
                .members
                .iter()
                .map(|m| (m.physical.uid, m.start))
                .collect(),
            _ => vec![(self.uid, 0)],
        }
    }
    pub(super) fn range_bytes(&self) -> u64 {
        self.ranges.as_ref().map_or(0, |r| {
            r.members
                .iter()
                .map(|m| m.physical.descriptor.dat.bytes + m.physical.descriptor.seg.bytes)
                .sum()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budgeted::Unlimited;
    use crate::format6::{File as Descriptor, Origin, Permutations};

    /// Two ranges of `pso`, each in a data file of its own, of `blocks` blocks of predicate
    /// 7 in the default graph.
    fn two_ranges(blocks: usize) -> (tempfile::TempDir, PermIndex) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let build = uuid::Uuid::new_v4();
        let mut permutations = Permutations::default();
        let rows = (blocks * BLOCK_ROWS) as u64;
        for slot in 0..2u32 {
            let owner = Origin {
                dataset: build,
                generation: 1,
                build,
                slot,
            };
            let stem = dir.join(owner.stem("pso"));
            let mut writer = PermWriter::create(dir, Perm::Pso).unwrap();
            let key = |i: u64| {
                let i = u64::from(slot) * rows + i;
                // objects that compress badly, so that frames lie pages apart
                let o = i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 4;
                [7, i * 3, o, Id::DEFAULT_GRAPH.0]
            };
            for i in 0..rows {
                writer.push(key(i)).unwrap();
            }
            let codec = writer.codec();
            writer.finish(dir, Perm::Pso).unwrap();
            let install = |ext| {
                let path = stem.with_extension(ext);
                std::fs::rename(dir.join("pso").with_extension(ext), &path).unwrap();
                Descriptor::read(&path, || Ok(())).unwrap()
            };
            permutations.pso.push(Range {
                codec,
                owner,
                first: key(0),
                last: key(rows - 1),
                rows,
                blocks: blocks as u32,
                dat: install("dat"),
                meta: install("meta"),
                seg: install("seg"),
            });
        }
        let d = Directory {
            layout: None,
            build,
            shift: 0,
            partitions: vec![],
            stats: permutations.pso[0].meta.clone(),
            permutations,
            stats_binary: None,
            patterns_file: None,
            reifiers_file: None,
            empty_vocab_codec: None,
        };
        let idx = PermIndex::open_ranges(dir, Perm::Pso, &d, &mut Unlimited).unwrap();
        (tmp, idx)
    }

    /// The bytes that hints asked for.
    #[cfg(unix)]
    fn asked(trace: &crate::index::HintTrace) -> usize {
        trace.spans().iter().map(|&(a, z)| z - a).sum()
    }

    #[cfg(unix)]
    #[test]
    fn hints_reach_the_file_of_each_range() {
        if !io_hints() {
            return;
        }
        let (_dir, idx) = two_ranges(3);
        let cache = BlockCache::new(64 << 20);
        for b in [1, 4] {
            let map = idx.mapping(b).unwrap();
            let trace = idx.trace_hints_in(b);
            // a segment asks for its subject and object frames, not for the predicate's or
            // the graph's when the generation holds one graph
            for (graph, frames) in [(None, 3), (Some(Id::DEFAULT_GRAPH.0), 2)] {
                let mut idx = idx.clone();
                idx.graph = graph;
                let from = trace.spans().len();
                assert!(idx.prefetch_segments(&cache, b, (5, 6), ALL_COLS));
                let spans = trace.spans().split_off(from);
                assert_eq!(spans.len(), frames);
                for (c, &(a, z)) in (1..).zip(&spans) {
                    assert_eq!((a, z - a), idx.frames_span(b, c, 5, 6).unwrap());
                    assert!(z <= map.len());
                }
            }
            let from = trace.spans().len();
            assert!(idx.prefetch(&cache, b, 0b0110));
            let (a, z) = idx.span(b, 0b0110).unwrap();
            assert_eq!(trace.spans()[from..], [(a, z)]);
            // what the cache holds is not asked for again
            cache.get_cols(&idx, b, ALL_COLS).unwrap();
            let from = trace.spans().len();
            assert!(!idx.prefetch(&cache, b, 0b0110));
            assert!(!idx.prefetch_segments(&cache, b, (5, 6), ALL_COLS));
            assert_eq!(trace.spans().len(), from);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_pass_reads_ahead_across_ranges_within_its_window() {
        if !io_hints() {
            return;
        }
        let (_dir, idx) = two_ranges(24);
        let end = idx.blocks.len();
        // held, since a hint skips a range that it cannot map without waiting for the pool
        let _maps = [0, 24].map(|b| idx.mapping(b).unwrap());
        for (watched, own) in [(0, 0..24), (24, 24..48)] {
            let cache = BlockCache::new(1 << 20).read_through();
            let trace = idx.trace_hints_in(watched);
            let mut ahead = ReadAhead::default();
            for b in 0..end {
                assert!(
                    !ahead.before(&idx, &cache, b, end, &|_| 0b0110),
                    "block {b} was not read ahead"
                );
                // the bytes ahead of the pass stay within the window, one block and a gap
                let (_, reached) = idx.span(b, 0b0110).unwrap();
                let ahead: usize = trace
                    .spans()
                    .iter()
                    .map(|&(a, z)| z.saturating_sub(a.max(reached)))
                    .sum();
                let block = idx.blocks[b].col_len.iter().sum::<u32>() as usize;
                if own.contains(&b) {
                    assert!(ahead <= read_window() + block + (64 << 10), "{ahead}");
                }
            }
            for b in own {
                let span = idx.span(b, 0b0110).unwrap();
                assert!(crate::index::advice_covers_span(&trace.spans(), span));
            }
            assert!(asked(&trace) <= idx.mapping(watched).unwrap().len());
        }
    }

    #[test]
    fn one_graph_is_filled_in_with_the_values_the_file_holds() {
        let (_dir, idx) = two_ranges(1);
        let mut one = idx.clone();
        one.graph = Some(Id::DEFAULT_GRAPH.0);
        for b in 0..2 {
            let cache = BlockCache::new(64 << 20);
            let whole = cache.get_cols(&one, b, ALL_COLS).unwrap();
            let want = idx.decode_block(b).unwrap();
            let cold = BlockCache::new(64 << 20);
            let part = cold.get_segment(&one, b, 3, ALL_COLS, true).unwrap();
            let (r0, r1) = idx.segment_rows(b, 3);
            for c in 0..4 {
                assert_eq!(whole.cols[c], want.cols[c]);
                assert_eq!(&*part.cols[c], &want.cols[c][r0..r1]);
            }
        }
    }

    #[test]
    fn format6_codec_versions_and_mixed_ranges() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let build = uuid::Uuid::new_v4();
        let shift = 40;
        let mut permutations = Permutations::default();
        for slot in 0..2 {
            let owner = Origin {
                dataset: build,
                generation: 1,
                build,
                slot,
            };
            let stem = dir.join(owner.stem("spo"));
            let mut writer = PermWriter::create(dir, Perm::Spo).unwrap();
            // With no vocabulary IDs the rotation is the identity. Write
            // one legacy LZ4 range and one BP01 range in the same directory.
            writer.shift = shift;
            writer.packed = slot == 1;
            let key = |i: u64| {
                [
                    Id::delta(slot as u64 * 5000 + i).0,
                    Id::delta(1).0,
                    Id::delta(i % 17).0,
                    Id::DEFAULT_GRAPH.0,
                ]
            };
            for i in 0..4100 {
                writer.push(key(i)).unwrap();
            }
            let codec = writer.codec();
            writer.finish(dir, Perm::Spo).unwrap();
            let install = |ext| {
                let path = stem.with_extension(ext);
                std::fs::rename(dir.join("spo").with_extension(ext), &path).unwrap();
                Descriptor::read(&path, || Ok(())).unwrap()
            };
            permutations.spo.push(Range {
                codec,
                owner,
                first: key(0),
                last: key(4099),
                rows: 4100,
                blocks: 1,
                dat: install("dat"),
                meta: install("meta"),
                seg: install("seg"),
            });
        }
        let mut d = Directory {
            layout: None,
            build,
            shift,
            partitions: vec![],
            empty_vocab_codec: None,
            stats: permutations.spo[0].meta.clone(),
            permutations,
            stats_binary: None,
            patterns_file: None,
            reifiers_file: None,
        };
        let open = |d: &Directory| PermIndex::open_ranges(dir, Perm::Spo, d, &mut Unlimited);
        {
            let idx = open(&d).unwrap();
            let again = open(&d).unwrap();
            assert!(Arc::ptr_eq(&idx.blocks, &again.blocks));
            assert_eq!(idx.blocks.capacity(), 2);
            for b in 0..2 {
                let block = idx.decode_block(b).unwrap();
                assert_eq!(block.key(0), d.permutations.spo[b].first);
                assert_eq!(block.key(4099), d.permutations.spo[b].last);
                for c in 0..4 {
                    assert_eq!(
                        &*idx.decode_segment(b, c, 1, false).unwrap(),
                        &block.cols[c][2048..4096]
                    );
                }
            }
            // The cache keys a block by its physical range, and a prewarm list names it
            // by its ordinal in the whole permutation, in any reader of the range.
            let cache = BlockCache::new(64 << 20);
            cache.get_cols(&idx, 1, 0b1).unwrap();
            cache.get_segment(&idx, 0, 1, 0b1, true).unwrap();
            let held = vec![(0, 2, 0b1), (1, WHOLE, 0b1)];
            assert_eq!(cache.held_parts(&[&idx]), std::slice::from_ref(&held));
            assert_eq!(cache.held_parts(&[&again]), [held]);
            // The last cloned reader must still own the process reservation.
            let directory = Arc::downgrade(&idx.ranges.as_ref().unwrap().directory);
            let retained = again.clone();
            drop(idx);
            drop(again);
            assert!(directory.upgrade().is_some());
            drop(retained);
            assert!(directory.upgrade().is_none());
        }
        #[cfg(unix)]
        {
            // A pinned legacy reader and an independent copy have the same
            // descriptors. Neither may hide the current seed's validated frames.
            let legacy = open(&d).unwrap();
            let mut layered = d.clone();
            layered.layout = Some(crate::format6::runs::Layout::seed(build, 8200));
            let copy = tempfile::tempdir().unwrap();
            let linked = tempfile::tempdir().unwrap();
            for r in &d.permutations.spo {
                for ext in ["dat", "seg", "meta"] {
                    let name = format!("{}.{ext}", r.owner.stem("spo"));
                    std::fs::copy(dir.join(&name), copy.path().join(&name)).unwrap();
                    std::fs::hard_link(dir.join(&name), linked.path().join(&name)).unwrap();
                }
            }
            let open_seed =
                |p| PermIndex::open_ranges(p, Perm::Spo, &layered, &mut Unlimited).unwrap();
            let original = open_seed(dir);
            let copied = open_seed(copy.path());
            let next = open_seed(linked.path());
            assert!(!Arc::ptr_eq(&legacy.segs, &original.segs));
            assert!(!Arc::ptr_eq(&copied.segs, &original.segs));
            assert!(Arc::ptr_eq(&original.segs, &next.segs));
        }
        assert_eq!(d.reader(), crate::format6::BP128_READER);
        d.permutations.spo[1].codec = crate::format6::Codec::Lz4;
        assert_eq!(d.reader(), crate::format6::READER);
        assert!(open(&d).err().unwrap().to_string().contains("range codec"));
        let r = &mut d.permutations.spo[1];
        r.codec = crate::format6::Codec::Bp01;
        let path = dir.join(r.owner.stem("spo")).with_extension("seg");
        let mut bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[12..16], &bp128::VERSION);
        bytes[12..16].copy_from_slice(b"BP02");
        std::fs::write(&path, bytes).unwrap();
        r.seg = Descriptor::read(&path, || Ok(())).unwrap();
        let error = open(&d).err().unwrap();
        assert!(
            error
                .to_string()
                .contains("unsupported segment codec version"),
            "{error}"
        );
    }
}

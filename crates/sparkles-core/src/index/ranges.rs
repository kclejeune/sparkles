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

struct Member {
    slot: Arc<crate::store::tier::Slot>,
    start: usize,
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

pub(super) struct Ranges {
    members: Vec<Member>,
    _metadata: crate::format6::mappings::Metadata,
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

    pub(crate) fn has_cold_ranges(&self) -> bool {
        self.ranges
            .as_ref()
            .is_some_and(|r| r.members.iter().any(|m| m.slot.cold()))
    }

    #[cfg(test)]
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
        let dir = dir.canonicalize()?;
        let mut metadata = crate::format6::mappings::Metadata::default();
        let mut blocks: Vec<BlockMeta> = Vec::new();
        let mut segments = Segments::empty();
        let mut members = Vec::new();
        let ranges = d.permutations.get(perm);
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
        let mut rows = 0;
        for r in ranges {
            control.check(0)?;
            let stem = dir.join(r.owner.stem(perm.name()));
            let start = blocks.len();
            metadata.reserve(
                u64::from(r.blocks) * (size_of::<BlockMeta>() + size_of::<usize>() + 8) as u64,
            )?;
            let raw = control.read_file(&stem.with_extension("meta"))?;
            if raw.len() != r.blocks as usize * META_BYTES {
                return Err(bad("range metadata size"));
            }
            control.reserve(&mut blocks, start + r.blocks as usize)?;
            let (mut local, mut offset) = (0u64, 0u64);
            for record in raw.as_chunks::<META_BYTES>().0 {
                control.check(0)?;
                let mut b = BlockMeta::read(record);
                if b.rows == 0
                    || b.rows as usize > BLOCK_ROWS
                    || b.first > b.last
                    || blocks.last().is_some_and(|m| m.last >= b.first)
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
                blocks.push(b);
            }
            control.drop_vec(raw);
            if local != r.rows
                || offset != r.dat.bytes
                || blocks[start].first != r.first
                || blocks.last().unwrap().last != r.last
            {
                return Err(bad("range endpoints or length"));
            }
            let child = Segments::open_with(
                &stem.with_extension("seg"),
                perm,
                &blocks[start..],
                control,
                Some(&r.seg),
            )?;
            if start == 0 {
                segments.seg_rows = child.seg_rows;
            }
            if child.seg_rows != segments.seg_rows || child.map.as_slice()[12..16] != [0; 4] {
                return Err(bad("segment header"));
            }

            for (b, m) in blocks[start..].iter().enumerate() {
                control.check(0)?;
                let mut sums = [0u64; 4];
                let mut last = None;
                for s in 0..child.count(b) {
                    let key = child.first_key(b, s);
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
            rows += local;
            let id = (r.owner.build, r.owner.slot, perm);
            let mut table = SHARED.lock();
            let physical = if let Some(old) = table.get(&id).and_then(Weak::upgrade) {
                if old.descriptor != *r || old.shift != d.shift {
                    return Err(bad("conflicting shared range"));
                }
                old
            } else {
                if table.len() >= table.capacity() {
                    table.retain(|_, v| v.strong_count() != 0);
                }
                let p = Arc::new(Physical {
                    descriptor: r.clone(),
                    shift: d.shift,
                    uid: next_uid(),
                });
                table.insert(id, Arc::downgrade(&p));
                p
            };
            drop(table);
            members.push(Member {
                slot: crate::store::tier::Slot::open(&stem.with_extension("dat"), perm, r)?,
                start,
                path: stem.with_extension("dat"),
                physical,
                lock: Mutex::default(),
            });
        }
        segments.hinted = control.filled(blocks.len().div_ceil(64))?;
        segments.sparse_reads = control.filled(blocks.len())?;
        let ranges = Arc::new(Ranges {
            members,
            _metadata: metadata,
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
            blocks: Arc::new(blocks),
            segs: Arc::new(segments),
            data: None,
            uid: next_uid(),
            shift: d.shift,
            ranges: Some(ranges),
        })
    }
    pub(super) fn mapping(&self, b: usize) -> Result<Arc<Mmap>> {
        if let Some(r) = &self.ranges {
            return r.acquire(b, false);
        }
        self.data
            .clone()
            .ok_or_else(|| Error::Corrupt("no data".into()))
    }
    pub(super) fn identity(&self, b: usize) -> (u64, usize) {
        if let Some(r) = &self.ranges {
            let m = r.member(b);
            return (m.physical.uid, b - m.start);
        }
        (self.uid, b)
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

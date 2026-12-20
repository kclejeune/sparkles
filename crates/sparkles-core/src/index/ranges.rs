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
    map: Mutex<Weak<Mmap>>,
}
type Identity = (uuid::Uuid, u32, Perm);
static SHARED: LazyLock<Mutex<HashMap<Identity, Weak<Physical>>>> = LazyLock::new(Default::default);

struct Member {
    start: usize,
    path: PathBuf,
    physical: Arc<Physical>,
}

pub(super) struct Ranges {
    members: Vec<Member>,
    // One warm mapping per permutation. Concurrent readers keep their own
    // leases while the next range replaces this one.
    warm: Mutex<Option<(usize, Arc<Mmap>)>>,
}
impl Ranges {
    fn member(&self, b: usize) -> &Member {
        &self.members[self.members.partition_point(|m| m.start <= b) - 1]
    }
    fn acquire(&self, b: usize) -> Result<Arc<Mmap>> {
        let member = self.member(b);
        if let Some((start, map)) = &*self.warm.lock()
            && *start == member.start
        {
            return Ok(map.clone());
        }
        let mut weak = member.physical.map.lock();
        let data = if let Some(map) = weak.upgrade() {
            map
        } else {
            let file = File::open(&member.path)?;
            if file.metadata()?.len() != member.physical.descriptor.dat.bytes {
                return Err(bad("range data length"));
            }
            let map = Arc::new(map_random(&file)?);
            *weak = Arc::downgrade(&map);
            map
        };
        *self.warm.lock() = Some((member.start, data.clone()));
        Ok(data)
    }
}

impl PermIndex {
    pub(crate) fn open_ranges<C: crate::budgeted::BudgetControl>(
        dir: &Path,
        perm: Perm,
        d: &Directory,
        control: &mut C,
    ) -> Result<Self> {
        let mut blocks: Vec<BlockMeta> = Vec::new();
        let mut segments = Segments::empty();
        let mut members = Vec::new();
        let ranges = d.permutations.get(perm);
        control.reserve(&mut members, ranges.len())?;
        control.reserve(&mut segments.children, ranges.len())?;
        let mut rows = 0;
        for r in ranges {
            control.check(0)?;
            let stem = dir.join(r.owner.stem(perm.name()));
            let start = blocks.len();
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
            let child =
                Segments::open_with(&stem.with_extension("seg"), perm, &blocks[start..], control)?;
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
                    map: Mutex::default(),
                });
                table.insert(id, Arc::downgrade(&p));
                p
            };
            members.push(Member {
                start,
                path: stem.with_extension("dat"),
                physical,
            });
        }
        segments.hinted = control.filled(blocks.len().div_ceil(64))?;
        segments.sparse_reads = control.filled(blocks.len())?;
        let ranges = Ranges {
            members,
            warm: Mutex::default(),
        };
        Ok(Self {
            perm,
            rows,
            blocks: Arc::new(blocks),
            segs: Arc::new(segments),
            data: None,
            uid: next_uid(),
            shift: d.shift,
            ranges: Some(Arc::new(ranges)),
        })
    }
    pub(super) fn mapping(&self, b: usize) -> Result<Arc<Mmap>> {
        if let Some(r) = &self.ranges {
            return r.acquire(b);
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

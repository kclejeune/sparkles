//! Stored labels and dense ranks. Full builds need only arithmetic. The
//! exceptional cases retain a mapping of the validated little-endian table.
use super::*;
use crate::format6::{Partition, bad};

#[derive(Clone)]
pub(crate) struct VocabIds {
    pub(crate) len: u64,
    pub(super) shift: Option<u8>,
    pub(super) parts: Option<Arc<[Labels]>>,
}
pub(super) struct Labels {
    base: u64,
    first: u64,
    last: u64,
    start: u64,
    count: u64,
    table: Option<Bytes>,
    sparse: bool,
    entries: usize,
}
impl Labels {
    fn word(&self, i: usize) -> u64 {
        let at = 24 + i * 8;
        u64::from_le_bytes(
            self.table.as_ref().unwrap().as_slice()[at..at + 8]
                .try_into()
                .unwrap(),
        )
    }
    fn lower(&self, n: u64, column: usize) -> usize {
        partition_point_by(self.entries, |i| {
            self.word(i * (1 + usize::from(self.sparse)) + column) < n
        })
    }
    fn rank(&self, n: u64, g: u8) -> Option<u64> {
        if n < self.first || n > self.last {
            return None;
        }
        let i = self.lower(n, 0);
        if !self.sparse {
            return (i < self.entries && self.word(i) == n).then_some(i as u64);
        }
        if i < self.entries && self.word(i * 2) == n {
            return Some(self.word(i * 2 + 1));
        }
        let offset = (n >> g).checked_sub(self.start)?;
        (n.is_multiple_of(1 << g) && offset < self.count).then_some(offset + i as u64)
    }
    fn id(&self, r: u64, g: u8) -> u64 {
        if !self.sparse {
            return self.word(r as usize);
        }
        let i = self.lower(r, 1);
        if i < self.entries && self.word(2 * i + 1) == r {
            return self.word(i * 2);
        }
        (self.start + r - i as u64) << g
    }
    pub(super) fn open<C: BudgetControl>(
        dir: &Path,
        p: &Partition,
        base: u64,
        g: u8,
        control: &C,
    ) -> Result<Self> {
        let sparse = p.exceptions <= p.grid_count / 16;
        let entries = if sparse { p.exceptions } else { p.terms };
        let mut labels = Self {
            base,
            first: p.first_id,
            last: p.last_id,
            start: p.grid_start,
            count: p.grid_count,
            table: None,
            sparse,
            entries: usize::try_from(entries).map_err(|_| bad("ids count"))?,
        };
        if let Some(file) = &p.ids {
            let table = Bytes::open(
                &dir.join(p.owner.stem("v")).with_extension("ids"),
                true,
                Some(file),
            )?;
            let b = table.as_slice();
            if b.len() < 24 || &b[..8] != b"SPKVIDS\0" {
                return Err(bad("vocab-ids header"));
            }
            crate::formats::VOCAB_IDS.check(
                "vocab-ids",
                u32::from_le_bytes(b[8..12].try_into().unwrap()),
                None,
            )?;
            if b[12..16] != [if sparse { 1 } else { 2 }, 0, 0, 0]
                || b[16..24] != entries.to_le_bytes()
                || entries
                    .checked_mul(if sparse { 16 } else { 8 })
                    .and_then(|n| n.checked_add(24))
                    != Some(b.len() as u64)
                || crate::format6::key_hex(&control.sha256(b)?) != file.sha256
            {
                return Err(bad("vocab-ids mode, size or digest"));
            }
            labels.table = Some(table);
            let mut previous = 0;
            let mut grid = 0;
            for i in 0..labels.entries {
                if i % 4096 == 0 {
                    control.check(0)?;
                }
                let n = labels.word(i * (1 + usize::from(sparse)));
                if n <= previous || n > PAYLOAD_MASK {
                    return Err(bad("vocab-ids order"));
                }
                previous = n;
                if sparse {
                    let before = (n >> g)
                        .saturating_add(1)
                        .saturating_sub(p.grid_start)
                        .min(p.grid_count);
                    if n.is_multiple_of(1 << g) || labels.word(i * 2 + 1) != before + i as u64 {
                        return Err(bad("vocab-ids exception rank"));
                    }
                } else if n.is_multiple_of(1 << g) {
                    if n >> g != p.grid_start + grid {
                        return Err(bad("vocab-ids grid gap"));
                    }
                    grid += 1;
                }
            }
            if !sparse && grid != p.grid_count {
                return Err(bad("vocab-ids grid count"));
            }
        }
        if labels.id(0, g) != p.first_id || labels.id(p.terms - 1, g) != p.last_id {
            return Err(bad("vocab-ids endpoints"));
        }
        Ok(labels)
    }
}
impl VocabIds {
    pub(crate) fn format5(len: u64) -> Self {
        Self {
            len,
            shift: None,
            parts: None,
        }
    }
    #[inline]
    pub(crate) fn rank(&self, id: Id) -> Option<VocabRank> {
        if id.tag() != Tag::Vocab {
            return None;
        }
        let n = id.payload();
        let Some(g) = self.shift else {
            return (n < self.len).then_some(VocabRank(n));
        };
        self.label_rank(n, g)
    }

    // Keep the partition search out of the dense dictionary's inner loops.
    fn label_rank(&self, n: u64, g: u8) -> Option<VocabRank> {
        let parts = self.parts.as_deref().unwrap_or_default();
        if parts.is_empty() {
            return (n != 0 && n.is_multiple_of(1 << g) && n >> g <= self.len)
                .then(|| VocabRank((n >> g) - 1));
        }
        let p = parts.get(parts.partition_point(|p| p.last < n))?;
        Some(VocabRank(p.base + p.rank(n, g)?))
    }
    pub(super) fn id(&self, r: VocabRank) -> Option<Id> {
        if r.0 >= self.len {
            return None;
        }
        let Some(g) = self.shift else {
            return r.format5_id();
        };
        let parts = self.parts.as_deref().unwrap_or_default();
        let n = if parts.is_empty() {
            (r.0 + 1) << g
        } else {
            let p = &parts[parts.partition_point(|p| p.base <= r.0) - 1];
            p.id(r.0 - p.base, g)
        };
        Some(Id::new(Tag::Vocab, n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format6::{File, Origin};
    #[test]
    fn format6_label_modes_and_refusals() {
        let root = tempfile::tempdir().unwrap();
        for (grid_count, exceptions) in [(16u64, 1u64), (15, 2), (0, 5)] {
            let owner = Origin {
                dataset: uuid::Uuid::new_v4(),
                generation: 1,
                build: uuid::Uuid::new_v4(),
                slot: 0,
            };
            let path = root.path().join(owner.stem("v")).with_extension("ids");
            let sparse = exceptions * 16 <= grid_count;
            let mut labels = (1..=grid_count)
                .map(|i| i * 16)
                .chain(17..17 + exceptions)
                .collect::<Vec<_>>();
            labels.sort();
            let mut b = b"SPKVIDS\0".to_vec();
            b.extend(1u32.to_le_bytes());
            b.extend([if sparse { 1 } else { 2 }, 0, 0, 0]);
            b.extend(
                (if sparse {
                    exceptions
                } else {
                    labels.len() as u64
                })
                .to_le_bytes(),
            );
            for (i, &n) in labels.iter().enumerate() {
                if sparse && n % 16 == 0 {
                    continue;
                }
                b.extend(n.to_le_bytes());
                if sparse {
                    b.extend((i as u64).to_le_bytes())
                }
            }
            let dummy = File {
                bytes: 1,
                sha256: String::new(),
            };
            let mut p = Partition {
                owner,
                first: "00".into(),
                last: "ff".into(),
                terms: labels.len() as u64,
                first_id: labels[0],
                last_id: *labels.last().unwrap(),
                grid_start: 1,
                grid_count,
                exceptions,
                codec: crate::builder::VocabCodec::Front,
                dat: dummy.clone(),
                off: dummy.clone(),
                idx: dummy,
                fsst: None,
                num: None,
                ids: None,
            };
            let mut open = |bytes: &[u8]| {
                std::fs::write(&path, bytes).unwrap();
                p.ids = Some(File::read(&path, || Ok(())).unwrap());
                Labels::open(root.path(), &p, 0, 4, &Unlimited)
            };
            let map = open(&b).unwrap();
            for (i, n) in labels.iter().enumerate() {
                assert_eq!(map.id(i as u64, 4), *n);
                assert_eq!(map.rank(*n, 4), Some(i as u64))
            }
            for n in 0..300 {
                assert_eq!(
                    map.rank(n, 4),
                    labels.binary_search(&n).ok().map(|r| r as u64)
                )
            }
            drop(map);
            for at in [0, 8, 12, 13, 16, 24, b.len() - 1] {
                let mut wrong = b.clone();
                wrong[at] ^= 0x80;
                assert!(open(&wrong).is_err(), "accepted byte {at}");
            }
            assert!(open(&b[..b.len() - 1]).is_err());
            b.push(0);
            assert!(open(&b).is_err());
        }
    }
}

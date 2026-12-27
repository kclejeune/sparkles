//! Merge a delta into a block whose output still fits in one block. A frame
//! can pass through only at its original row boundary. A shifted suffix is
//! decoded until the merge catches up again.
use super::*;
use std::iter::Peekable;

pub(super) struct Reuse<'a> {
    pub source: &'a PermIndex,
    pub block: usize,
    pub mask: u16,
    pub data: Arc<Mmap>,
}

impl PermIndex {
    pub(crate) fn patchable(&self, b: usize, shift: u8) -> bool {
        self.layer.is_none()
            && !self.segs.default_gspo
            && self.shift == shift
            && self.segs.seg_rows == SEG_ROWS
            && self.segs.packed(b) == (shift != 0 && *bp128::WRITE)
    }
}

impl PermWriter {
    fn patch_row(&mut self, key: Key, rows: usize) -> Result<()> {
        if self.block.cols[0].len() >= rows || self.last.is_some_and(|last| key <= last) {
            return Err(Error::Corrupt("out-of-order or excess patch key".into()));
        }
        for (col, v) in self.block.cols.iter_mut().zip(key) {
            col.push(v);
        }
        self.last = Some(key);
        Ok(())
    }

    /// The cursors already point at the first change after the preceding
    /// block. Only the final block takes keys beyond its last fence.
    pub(crate) fn patch_block<'a>(
        &mut self,
        src: &PermIndex,
        b: usize,
        rows: usize,
        add: &mut Peekable<impl Iterator<Item = &'a Key>>,
        remove: &mut Peekable<impl Iterator<Item = &'a Key>>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<(Key, Key)> {
        debug_assert!(self.block.cols[0].is_empty() && src.patchable(b, self.shift));
        debug_assert!((1..=BLOCK_ROWS).contains(&rows));
        let m = &src.blocks[b];
        let mut reuse = Reuse {
            source: src,
            block: b,
            mask: 0,
            data: src.mapping(b)?,
        };
        let segments = src.segs.count(b);
        // `partitioned` checks coverage when opening its range directory. `flat`
        // also needs to reject unclaimed trailing bytes before a patch.
        if src.ranges.is_none() {
            for (c, len) in m.col_len.iter().enumerate() {
                let covered: u64 = (0..segments)
                    .map(|s| src.segs.frame_len(b, s, c) as u64)
                    .sum();
                if covered != u64::from(*len) {
                    return Err(Error::Corrupt("patch frames do not cover column".into()));
                }
            }
        }
        for s in 0..segments {
            check()?;
            let last = s + 1 == segments;
            let next = (!last).then(|| src.segment_first(b, s + 1));
            let belongs = |k: &&Key| match next {
                Some(upper) => **k < upper,
                None => b + 1 == src.blocks.len() || **k <= m.last,
            };
            let (from, to) = src.segment_rows(b, s);
            if self.block.cols[0].len() == from
                && (to < rows || (last && to == rows))
                && !add.peek().is_some_and(belongs)
                && !remove.peek().is_some_and(belongs)
            {
                let first = src.segment_first(b, s);
                if self.last.is_some_and(|key| key >= first) {
                    return Err(Error::Corrupt("overlapping patch frames".into()));
                }
                // Decode into the writer's existing buffers before copying any
                // compressed frame. A fresh range digest must never bless a
                // damaged group or a key outside its original fences.
                for (c, col) in self.block.cols.iter_mut().enumerate() {
                    let frame = src.bounded_frame(&reuse.data, b, c, s, check)?;
                    col.resize(to, 0);
                    let out = &mut col[from..to];
                    if src.segs.packed(b) {
                        bp128::decode(frame, out)?;
                    } else {
                        decode_frame_with_scratch(frame, out, &mut self.block.scratch)?;
                    }
                    ranges::restore(out, self.shift);
                }
                for row in from..to {
                    let key = std::array::from_fn(|c| self.block.cols[c][row]);
                    if (row == from && key != first)
                        || self.last.is_some_and(|last| last >= key)
                        || next.is_some_and(|fence| key >= fence)
                        || (last && row + 1 == to && key != m.last)
                    {
                        return Err(Error::Corrupt("invalid reused segment keys".into()));
                    }
                    self.last = Some(key);
                }
                reuse.mask |= 1 << s;
                continue;
            }
            let mut cols = std::array::from_fn(|_| empty_col());
            for (c, col) in cols.iter_mut().enumerate() {
                *col = src.decode_segment(b, c, s, false)?;
            }
            let data = Block {
                cols,
                rows: to - from,
            };
            for row in 0..data.len() {
                let key = data.key(row);
                while let Some(k) = add.next_if(|v| belongs(v) && **v < key) {
                    self.patch_row(*k, rows)?;
                }
                if add.peek().is_some_and(|v| **v == key)
                    || remove.peek().is_some_and(|v| **v < key)
                {
                    return Err(Error::Corrupt("inconsistent patch key".into()));
                }
                if remove.next_if(|v| **v == key).is_none() {
                    self.patch_row(key, rows)?;
                }
            }
            if remove.peek().is_some_and(belongs) {
                return Err(Error::Corrupt("absent deleted patch key".into()));
            }
            while let Some(k) = add.next_if(belongs) {
                self.patch_row(*k, rows)?;
            }
        }
        if self.block.cols[0].len() != rows {
            return Err(Error::Corrupt("patch row count".into()));
        }
        let first = std::array::from_fn(|c| self.block.cols[c][0]);
        let last = self.last.unwrap();
        self.flush_reusing(Some(reuse))?;
        Ok((first, last))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format5_patch_rejects_unclaimed_column_bytes() {
        let old = tempfile::tempdir().unwrap();
        let mut writer = PermWriter::create(old.path(), Perm::Spo).unwrap();
        writer.push([1, 2, 3, 4]).unwrap();
        writer.finish(old.path(), Perm::Spo).unwrap();
        // Keep the frame valid and the file length consistent with the block,
        // but give its final column one byte outside the segment directory.
        let path = old.path().join("spo.meta");
        let mut meta = BlockMeta::read(&std::fs::read(&path).unwrap());
        meta.col_len[3] += 1;
        let mut record = Vec::new();
        meta.write(&mut record);
        std::fs::write(path, record).unwrap();
        let path = old.path().join("spo.dat");
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.push(0);
        std::fs::write(path, bytes).unwrap();
        let src = PermIndex::open(old.path(), Perm::Spo).unwrap();
        let dest = tempfile::tempdir().unwrap();
        let mut writer = PermWriter::create(dest.path(), Perm::Spo).unwrap();
        let error = writer
            .patch_block(
                &src,
                0,
                1,
                &mut std::iter::empty().peekable(),
                &mut std::iter::empty().peekable(),
                &|| Ok(()),
            )
            .unwrap_err();
        assert!(error.to_string().contains("do not cover column"), "{error}");
    }

    #[test]
    fn aligned_replacement_and_shifted_suffix_match_full_rebuild() {
        let old = tempfile::tempdir().unwrap();
        let mut writer = PermWriter::create(old.path(), Perm::Spo).unwrap();
        let keys: Vec<Key> = (0..SEG_ROWS * 4 + 1)
            .map(|i| [i as u64 * 2, 4, 5, 6])
            .collect();
        for key in &keys {
            writer.push(*key).unwrap();
        }
        writer.finish(old.path(), Perm::Spo).unwrap();
        let src = PermIndex::open(old.path(), Perm::Spo).unwrap();
        for (add, remove) in [
            (vec![[4101, 4, 5, 6]], vec![keys[SEG_ROWS + 2]]),
            (vec![], vec![keys[SEG_ROWS]]),
            (vec![[1, 4, 5, 6]], vec![]),
            (vec![[u64::MAX; 4]], vec![keys[0]]),
            (vec![], vec![*keys.last().unwrap()]),
        ] {
            let mut expected = keys.clone();
            expected.retain(|k| !remove.contains(k));
            expected.extend_from_slice(&add);
            expected.sort_unstable();
            let dest = tempfile::tempdir().unwrap();
            let mut writer = PermWriter::create(dest.path(), Perm::Spo).unwrap();
            let (first, last) = writer
                .patch_block(
                    &src,
                    0,
                    expected.len(),
                    &mut add.iter().peekable(),
                    &mut remove.iter().peekable(),
                    &|| Ok(()),
                )
                .unwrap();
            assert_eq!((first, last), (expected[0], *expected.last().unwrap()));
            writer.finish(dest.path(), Perm::Spo).unwrap();
            let out = PermIndex::open(dest.path(), Perm::Spo).unwrap();
            let block = out.decode_block(0).unwrap();
            assert_eq!(block.len(), expected.len());
            for (i, key) in expected.iter().enumerate() {
                assert_eq!(block.key(i), *key);
            }
            for s in 0..out.segment_count(0).unwrap() {
                assert_eq!(out.segment_first(0, s), expected[s * SEG_ROWS]);
            }
        }
    }
}

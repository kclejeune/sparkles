//! Each child uses local front-code block, FSST and literal ordinals.
use super::*;
use crate::format6::{Directory, bad, key_hex};
pub(super) struct Part {
    pub base: u64,
    pub last: Vec<u8>,
    pub vocab: Vocab,
}

impl Vocab {
    #[cfg(all(test, unix))]
    pub(crate) fn shares_maps(&self, other: &Self) -> bool {
        !self.data.as_slice().is_empty()
            && self.data.as_slice().as_ptr() == other.data.as_slice().as_ptr()
            && self.offsets.as_slice().as_ptr() == other.offsets.as_slice().as_ptr()
    }
    pub(crate) fn open_partitioned<C: BudgetControl>(
        dir: &Path,
        d: &Directory,
        control: &mut C,
    ) -> Result<crate::store::cold::Loaded<Self>> {
        Self::open_parts(dir, d.shift, &d.partitions, control)
    }

    pub(crate) fn open_parts<C: BudgetControl>(
        dir: &Path,
        shift: u8,
        partitions: &[crate::format6::Partition],
        control: &mut C,
    ) -> Result<crate::store::cold::Loaded<Self>> {
        let start = control.used();
        let mut v = Vocab::empty();
        let mut maps = Vec::new();
        let mut metadata = crate::format6::mappings::Metadata::default();
        metadata
            .reserve((partitions.len() * (size_of::<Part>() + size_of::<ids::Labels>())) as u64)?;
        control.reserve(&mut v.parts, partitions.len())?;
        control.reserve(&mut maps, partitions.len())?;
        for p in partitions {
            control.check(0)?;
            let path = dir.join(p.owner.stem("v"));
            let idx = path.with_extension("idx");
            let version = sparse_index_version(&idx)?;
            crate::formats::VOCAB_INDEX.check("vocab.idx", version, None)?;
            if version != 2 {
                return Err(bad("partition needs SPKVIDX2"));
            }
            let local = Self::open_local(
                &path,
                p.fsst.is_some(),
                p.num.is_some(),
                true,
                Some(p),
                control,
            )?
            .value;
            if local.len != p.terms {
                return Err(bad("partition term count"));
            }
            let endpoint = |rank| {
                local
                    .get_with_fallible(rank, |n| control.check(n as u64), |k| k.to_vec())?
                    .ok_or_else(|| bad("partition endpoint"))
            };
            let first = endpoint(0)?;
            let last = endpoint(local.len - 1)?;
            if key_hex(&first) != p.first || key_hex(&last) != p.last {
                return Err(bad("partition key fences"));
            }
            control.charge(last.capacity() as u64)?;
            maps.push(ids::Labels::open(dir, p, v.len, shift, control)?);
            metadata.reserve(local.resident_bytes() + last.capacity() as u64)?;
            v.parts.push(Part {
                base: v.len,
                last,
                vocab: local,
            });
            v.len += p.terms;
        }
        let labels = VocabIds {
            len: v.len,
            shift: Some(shift),
            parts: partitions
                .iter()
                .any(|p| p.exceptions > 0)
                .then(|| maps.into()),
        };
        if v.parts.len() == 1 {
            v = v.parts.pop().unwrap().vocab;
        } else {
            v.first_iri = v.parts.iter().map(|p| p.vocab.first_iri).sum();
            v.first_triple = v.parts.iter().map(|p| p.vocab.first_triple).sum();
            let mut columns = Vec::new();
            control.reserve(&mut columns, v.parts.len())?;
            columns.extend(v.parts.iter_mut().map(|p| (p.base, p.vocab.num.take())));
            v.num = numeric::NumColumn::combine(columns, v.first_triple);
        }
        v.metadata = metadata;
        v.labels = Some(labels);
        Ok(crate::store::cold::Loaded {
            value: v,
            charge: control.used() - start,
        })
    }
    pub(super) fn local(&self, id: u64) -> Option<(&Self, u64)> {
        let i = self.parts.partition_point(|p| p.base <= id);
        let p = self.parts.get(i.checked_sub(1)?)?;
        Some((&p.vocab, id - p.base))
    }
    pub(super) fn by_key(&self, key: &[u8]) -> Option<&Part> {
        self.part_of_key(key).map(|i| &self.parts[i])
    }
    /// The partition that holds `key` or would, `None` without partitions.
    pub(super) fn part_of_key(&self, key: &[u8]) -> Option<usize> {
        let last = self.parts.len().checked_sub(1)?;
        Some(
            self.parts
                .partition_point(|p| p.last.as_slice() < key)
                .min(last),
        )
    }
}

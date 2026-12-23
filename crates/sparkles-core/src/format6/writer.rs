//! Full Format 6 build. The sort and statistics pass already uses final labels.
//! Its scratch permutations have normal IDs, just like the external sort runs.
use super::*;
use crate::{
    index::{BLOCK_ROWS, PermIndex, PermWriter},
    vocab::{Vocab, VocabRank, VocabWriter, fsst},
};
pub(crate) fn shift(n: u64) -> Result<u8> {
    if n >= 1 << 60 {
        return Err(bad("vocabulary payload exhausted"));
    }
    Ok(if n == 0 {
        0
    } else {
        (60 - (n + 1).next_power_of_two().ilog2()) as u8
    })
}
pub(crate) fn targets(terms: u64, quads: u64) -> (u64, u64) {
    (
        (16 * terms.div_ceil(16 * 1024)).max(1 << 20),
        quads.div_ceil(BLOCK_ROWS as u64).div_ceil(1024).max(256),
    )
}
pub(crate) fn sidecar(
    dir: &Path,
    interrupt: &dyn Fn() -> Result<()>,
    name: &str,
    present: bool,
) -> Result<Option<File>> {
    present
        .then(|| File::read(&dir.join(name), interrupt))
        .transpose()
}

pub(crate) fn binary_stats(dir: &Path, interrupt: &dyn Fn() -> Result<()>) -> Result<Option<File>> {
    sidecar(
        dir,
        interrupt,
        "stats.bin",
        dir.join("stats.bin").try_exists()?,
    )
}

pub(crate) struct Build<'a> {
    pub dir: &'a Path,
    pub scratch: &'a Path,
    pub dataset: Uuid,
    pub generation: u32,
    pub shift: u8,
    pub interrupt: &'a dyn Fn() -> Result<()>,
}
/// Full builds retain source block boundaries. New partial ranges pack
/// consecutive rows into full blocks except for the last one.
pub(crate) enum RangeShape {
    SourceBlocks(usize),
    PackedRows(u64),
}

impl Build<'_> {
    pub(crate) fn origin(&self, build: Uuid, slot: usize) -> Result<Origin> {
        Ok(Origin {
            dataset: self.dataset,
            generation: self.generation,
            build,
            slot: u32::try_from(slot).map_err(|_| bad("slot overflow"))?,
        })
    }

    /// Install only freshly encoded ranges. Relinking preserves the old
    /// owner, codec and digests and never passes through this writer.
    pub(crate) fn finish_range(
        &self,
        writer: PermWriter,
        perm: Perm,
        build: Uuid,
        slot: usize,
        bounds: (Key, Key),
        shape: RangeShape,
    ) -> Result<Range> {
        let codec = writer.codec();
        let rows = writer.finish(self.scratch, perm)?;
        let owner = self.origin(build, slot)?;
        let blocks = match shape {
            RangeShape::SourceBlocks(n) => u32::try_from(n).map_err(|_| bad("range blocks"))?,
            RangeShape::PackedRows(expected) => {
                if rows != expected {
                    return Err(bad("range count"));
                }
                u32::try_from(rows.div_ceil(BLOCK_ROWS as u64)).map_err(|_| bad("block count"))?
            }
        };
        let stem = owner.stem(perm.name());
        let install = |ext| self.install(&self.scratch.join(perm.name()), &stem, ext);
        Ok(Range {
            codec,
            owner,
            first: bounds.0,
            last: bounds.1,
            rows,
            blocks,
            dat: install("dat")?,
            meta: install("meta")?,
            seg: install("seg")?,
        })
    }

    pub fn finish(&self, m: &mut IndexMeta) -> Result<()> {
        let (terms, blocks) = targets(m.terms, m.quads);
        self.partition(m, terms, blocks)
    }
    pub(crate) fn install(&self, from: &Path, stem: &str, ext: &str) -> Result<File> {
        let path = self.dir.join(stem).with_extension(ext);
        fs::rename(from.with_extension(ext), &path)?;
        File::read(&path, self.interrupt)
    }
    pub(crate) fn vocab_writer(
        &self,
        codec: VocabCodec,
        base: u64,
        end: u64,
        key: impl Fn(u64) -> Result<Vec<u8>>,
    ) -> Result<VocabWriter> {
        Ok(if codec == VocabCodec::Fsst {
            let mut samples = [Vec::new(), Vec::new()];
            for i in (base..end).step_by((end - base).div_ceil(256) as usize) {
                let mut k = key(i)?;
                k.truncate(1024);
                samples[usize::from(!fsst::is_first_kind(&k))].push(k);
            }
            let refs = samples
                .each_ref()
                .map(|keys| keys.iter().map(Vec::as_slice).collect::<Vec<_>>());
            VocabWriter::create_fsst(self.scratch, fsst::Encoder::train([&refs[0], &refs[1]]))?
        } else {
            VocabWriter::create(self.scratch)?
        })
    }
    pub(crate) fn partition(&self, m: &mut IndexMeta, target: u64, blocks: u64) -> Result<()> {
        let build = Uuid::new_v4();
        let codec = if m.terms > 0 && m.has_feature(crate::builder::FEATURE_FSST_VOCAB) {
            VocabCodec::Fsst
        } else {
            VocabCodec::Front
        };
        let mut partitions = Vec::new();
        let mut fence_bytes = 0usize;
        let mut base = 0;
        let vocab = Vocab::open_codec(self.dir, m.has_feature(crate::builder::FEATURE_FSST_VOCAB))?;
        let key = |i| {
            vocab
                .get(VocabRank(i))
                .ok_or_else(|| bad("missing build key"))
        };
        while base < m.terms {
            (self.interrupt)()?;
            let mut end = (base + target).min(m.terms);
            // Prefer short adjacent occupied fences near the nominal cut.
            if end < m.terms && target >= 1024 {
                let mut best = usize::MAX;
                let nominal = end;
                for i in 0..32 {
                    let cut = nominal - i * 16;
                    let cost = key(cut - 1)?.len() + key(cut)?.len();
                    if cost < best {
                        best = cost;
                        end = cut;
                    }
                    if cost <= 128 {
                        break;
                    }
                }
            }
            let first = key(base)?;
            let last = key(end - 1)?;
            fence_bytes = fence_bytes
                .saturating_add(first.len())
                .saturating_add(last.len());
            if fence_bytes > LIMIT as usize / 2 {
                return Err(bad("partition keys exceed meta.json limit"));
            }
            let source = if base == 0 && end == m.terms {
                self.dir.join("vocab")
            } else {
                let mut w = self.vocab_writer(codec, base, end, key)?;
                for i in base..end {
                    if i % 4096 == 0 {
                        (self.interrupt)()?;
                    }
                    w.push(&key(i)?)?;
                }
                w.finish()?;
                self.scratch.join("vocab")
            };
            let owner = self.origin(build, partitions.len())?;
            let stem = owner.stem("v");
            let file = |ext| self.install(&source, &stem, ext);
            partitions.push(Partition {
                owner,
                first: key_hex(&first),
                last: key_hex(&last),
                terms: end - base,
                first_id: (base + 1) << self.shift,
                last_id: end << self.shift,
                grid_start: base + 1,
                grid_count: end - base,
                exceptions: 0,
                codec,
                dat: file("dat")?,
                off: file("off")?,
                idx: file("idx")?,
                fsst: (codec == VocabCodec::Fsst)
                    .then(|| file("fsst"))
                    .transpose()?,
                num: source
                    .with_extension("num")
                    .try_exists()?
                    .then(|| file("num"))
                    .transpose()?,
                ids: None,
            });
            base = end;
        }
        drop(vocab);
        for ext in ["dat", "idx", "off", "num", "fsst"] {
            let path = self.dir.join("vocab").with_extension(ext);
            if path.try_exists()? {
                fs::remove_file(path)?;
            }
        }
        let mut permutations = Permutations::default();
        for (perm, out) in permutations.outputs() {
            let input = PermIndex::open(self.dir, perm)?;
            let mut b = 0;
            for chunk in input.blocks.chunks(blocks as usize) {
                let mut writer = PermWriter::create(self.scratch, perm)?;
                writer.shift = self.shift;
                for _ in chunk {
                    (self.interrupt)()?;
                    let block = input.decode_block(b)?;
                    for row in 0..block.len() {
                        writer.push(block.key(row))?;
                    }
                    writer.end_block()?;
                    b += 1;
                }
                out.push(self.finish_range(
                    writer,
                    perm,
                    build,
                    out.len(),
                    (chunk[0].first, chunk.last().unwrap().last),
                    RangeShape::SourceBlocks(chunk.len()),
                )?);
            }
            drop(input);
            for ext in ["dat", "meta", "seg"] {
                fs::remove_file(self.dir.join(perm.name()).with_extension(ext))?;
            }
        }
        let file = |name: &str| File::read(&self.dir.join(name), self.interrupt);
        let d = Directory {
            build,
            shift: self.shift,
            partitions,
            permutations,
            stats: file("stats.json")?,
            stats_binary: binary_stats(self.dir, self.interrupt)?,
            patterns_file: sidecar(
                self.dir,
                self.interrupt,
                "patterns.bin",
                m.patterns.as_ref().is_some_and(|p| p.format != 0),
            )?,
            reifiers_file: sidecar(
                self.dir,
                self.interrupt,
                "reifiers.bin",
                m.reifiers.as_ref().is_some_and(|p| p.bytes > 0),
            )?,
        };
        m.features = codec.features();
        d.attach(m, || Ok(()))
    }
}

impl Directory {
    /// Negotiate from the completed directory, including inherited BP01
    /// ranges. A standalone build has no live store to upgrade here.
    pub(crate) fn attach(
        self,
        meta: &mut IndexMeta,
        require_packed: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        meta.format_version = VERSION;
        self.set_codec_feature(meta);
        self.validate(meta)?;
        if meta.has_feature(crate::builder::FEATURE_BP128) {
            require_packed()?;
        }
        meta.directory = Some(Box::new(self));
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{Id, Tag};
    use crate::index::BlockCache;
    #[test]
    fn format6_many_partitions_and_ranges() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let scratch = tempfile::tempdir_in(dir).unwrap();
        let n = 70;
        let g = shift(n).unwrap();
        let mut w = VocabWriter::create(dir).unwrap();
        let key = |r: u64| format!("<urn:test:{r:03}").into_bytes();
        for i in 0..n {
            w.push(&key(i)).unwrap();
        }
        w.finish().unwrap();
        let id = |r: u64| Id::new(Tag::Vocab, (r + 1) << g);
        for p in Perm::ALL {
            let mut w = PermWriter::create(dir, p).unwrap();
            for i in 0..n {
                w.push(p.to_key(&[id(i), id(0), id(i), Id::DEFAULT_GRAPH]))
                    .unwrap();
                if i % 9 == 8 {
                    w.end_block().unwrap();
                }
            }
            w.finish(dir, p).unwrap();
        }
        fs::write(dir.join("stats.json"), b"{}").unwrap();
        let mut m = IndexMeta {
            quads: n,
            terms: n,
            created: crate::builder::now_rfc3339(),
            ..Default::default()
        };
        Build {
            dir,
            scratch: scratch.path(),
            dataset: Uuid::new_v4(),
            generation: 2,
            shift: g,
            interrupt: &|| Ok(()),
        }
        .partition(&mut m, 16, 2)
        .unwrap();
        fs::write(dir.join("meta.json"), serde_json::to_vec(&m).unwrap()).unwrap();
        assert!(m.directory.as_ref().unwrap().partitions.len() > 1);
        check_codec_negotiation(&m);
        let vocab = Vocab::open(dir).unwrap();
        let ranks = (0..n).collect::<Vec<_>>();
        let mut decoded = Vec::new();
        vocab.get_sorted(&ranks, |r, k| {
            assert_eq!(key(r), k);
            decoded.push(r)
        });
        assert_eq!(ranks, decoded);
        for r in ranks {
            assert_eq!(vocab.find_id(&key(r)), Some(id(r)));
            assert_eq!(vocab.get(VocabRank(r)), Some(key(r)));
            // The root stores partition fences. The controlled decoder
            // must use the owning partition's offsets and local rank.
            let decoded = vocab
                .get_with_controlled_capacity::<_, crate::Error>(
                    VocabRank(r),
                    |_, _| Ok(()),
                    |_| Ok(()),
                    |bytes| Ok(bytes.to_vec()),
                )
                .unwrap();
            assert_eq!(decoded, Some(key(r)));
            assert_eq!(vocab.rank(id(r)), Some(VocabRank(r)));
            assert_eq!(vocab.rank(Id(id(r).0 - 1)), None);
        }
        let cache = BlockCache::new(1 << 20);
        for p in Perm::ALL {
            let index = PermIndex::open(dir, p).unwrap();
            let second = PermIndex::open(dir, p).unwrap();
            let mut rows = Vec::new();
            index
                .for_each_range(&cache, &[], |block, a, b| {
                    rows.extend((a..b).map(|i| p.to_quad(&block.key(i))[0]));
                    Ok(())
                })
                .unwrap();
            assert_eq!(rows, (0..n).map(id).collect::<Vec<_>>());
            for i in [0, 17, 18, n - 1] {
                let k = p.to_key(&[id(i), id(0), id(i), Id::DEFAULT_GRAPH]);
                assert!(second.contains(&cache, &k).unwrap());
                assert_eq!(index.count_between(&cache, &k, &k).unwrap(), 1);
            }
        }
    }
    fn check_codec_negotiation(original: &IndexMeta) {
        use crate::builder::{FEATURE_BP128, parse_index_meta};
        let parse = |m: &IndexMeta| parse_index_meta(&m.encoded().unwrap(), "test", None);
        // Start from an old directory with no per-range codec fields.
        let mut wire = serde_json::to_value(original).unwrap();
        for ranges in wire["permutations"].as_object_mut().unwrap().values_mut() {
            for r in ranges.as_array_mut().unwrap() {
                r.as_object_mut().unwrap().remove("codec");
            }
        }
        let mut legacy: IndexMeta = serde_json::from_value(wire).unwrap();
        legacy.features.retain(|f| f != FEATURE_BP128);
        assert_eq!(parse(&legacy).unwrap().directory.unwrap().reader(), READER);
        legacy.features.push(FEATURE_BP128.into());
        assert!(parse(&legacy).is_err());
        legacy.directory.as_mut().unwrap().permutations.spo[0].codec = Codec::Bp01;
        // A partial build can inherit one BP01 range and write all others as LZ4.
        legacy.features.retain(|f| f != FEATURE_BP128);
        assert!(parse(&legacy).is_err());
        let mut d = legacy.directory.take().unwrap();
        d.set_codec_feature(&mut legacy);
        legacy.directory = Some(d.clone());
        assert_eq!(
            parse(&legacy).unwrap().directory.unwrap().reader(),
            BP128_READER
        );
        let mut unknown = serde_json::to_value(&legacy).unwrap();
        unknown["permutations"]["spo"][0]["codec"] = "BP02".into();
        let error =
            parse_index_meta(&serde_json::to_vec(&unknown).unwrap(), "test", None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("unsupported range codec version"),
            "{error}"
        );
        d.permutations.spo[0].codec = Codec::Lz4;
        d.set_codec_feature(&mut legacy);
        legacy.directory = Some(d);
        assert!(!parse(&legacy).unwrap().has_feature(FEATURE_BP128));
    }

    #[test]
    fn format6_shift_and_rotation() {
        assert_eq!(shift(0).unwrap(), 0);
        assert_eq!(shift(1).unwrap(), 59);
        assert!(shift(1 << 60).is_err());
        for g in 0..60 {
            for n in [1, 7, 0x123456789abcdef, crate::id::PAYLOAD_MASK] {
                let value = Id::new(Tag::Vocab, n).0;
                let mut rotated = [crate::index::ranges::rotate(value, g)];
                crate::index::ranges::restore(&mut rotated, g);
                assert_eq!(rotated[0], value);
                assert_eq!(crate::index::ranges::rotate(n, g), n);
            }
        }
    }
}

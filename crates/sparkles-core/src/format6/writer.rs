//! `partitioned` member installation and directory publication.
pub(crate) mod full;
use super::*;
#[cfg(test)]
use crate::vocab::VocabRank;
use crate::{
    index::{BLOCK_ROWS, PermIndex, PermWriter},
    vocab::{Vocab, VocabWriter, fsst},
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

/// The keys a partition's FSST tables are trained on, and the bytes sampled of each.
const SAMPLES: u64 = 256;
const SAMPLE_BYTES: usize = 1024;

pub(crate) struct Build<'a> {
    pub dir: &'a Path,
    pub scratch: &'a Path,
    pub dataset: Uuid,
    pub generation: u32,
    pub shift: u8,
    pub interrupt: &'a dyn Fn() -> Result<()>,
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
        expected: u64,
    ) -> Result<Range> {
        let codec = writer.codec();
        let (rows, blocks, digests) = writer.finish_with_digests(self.scratch, perm)?;
        if rows != expected {
            return Err(bad("range count"));
        }
        let blocks = u32::try_from(blocks).map_err(|_| bad("block count"))?;
        let owner = self.origin(build, slot)?;
        let stem = owner.stem(perm.name());
        let from = self.scratch.join(perm.name());
        Ok(Range {
            codec,
            owner,
            first: bounds.0,
            last: bounds.1,
            rows,
            blocks,
            dat: self.install_hashed(&from, &stem, "dat", Some(digests.dat))?,
            meta: self.install_hashed(&from, &stem, "meta", Some(digests.meta))?,
            seg: self.install_hashed(&from, &stem, "seg", digests.seg)?,
        })
    }

    pub(crate) fn install(&self, from: &Path, stem: &str, ext: &str) -> Result<File> {
        self.install_hashed(from, stem, ext, None)
    }

    pub(crate) fn install_hashed(
        &self,
        from: &Path,
        stem: &str,
        ext: &str,
        precomputed: Option<File>,
    ) -> Result<File> {
        let path = self.dir.join(stem).with_extension(ext);
        fs::rename(from.with_extension(ext), &path)?;
        match precomputed {
            Some(file) => Ok(file),
            None => File::read(&path, self.interrupt),
        }
    }
    pub(crate) fn vocab_writer(
        &self,
        codec: VocabCodec,
        base: u64,
        end: u64,
        read: impl Fn(u64, &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()>,
    ) -> Result<VocabWriter> {
        Ok(if codec == VocabCodec::Fsst {
            let samples = fsst_samples(base, end, read)?;
            let refs = samples
                .each_ref()
                .map(|keys| keys.iter().map(Vec::as_slice).collect::<Vec<_>>());
            VocabWriter::create_fsst(self.scratch, fsst::Encoder::train([&refs[0], &refs[1]]))?
        } else {
            VocabWriter::create(self.scratch)?
        })
    }
    fn publish(
        &self,
        m: &mut IndexMeta,
        build: Uuid,
        partitions: Vec<Partition>,
        permutations: Permutations,
        codec: VocabCodec,
    ) -> Result<()> {
        debug_assert!(partitions.iter().all(|p| p.codec == codec));
        let empty_vocab_codec =
            (partitions.is_empty() && codec != VocabCodec::default()).then_some(codec);
        let file = |name: &str| File::read(&self.dir.join(name), self.interrupt);
        let d = Directory {
            layout: (*runs::WRITE).then(|| runs::Layout::seed(build, m.quads)),
            build,
            shift: self.shift,
            partitions,
            empty_vocab_codec,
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
        let virtual_gspo = m.virtual_gspo();
        // The feature list describes the files, so an empty vocabulary has no codec there.
        m.features = if d.partitions.is_empty() {
            VocabCodec::default().features()
        } else {
            codec.features()
        };
        if virtual_gspo {
            m.features.push(crate::builder::FEATURE_DEFAULT_GSPO.into());
        }
        d.attach(m)
    }
}

/// Sample the prefixes of evenly spaced keys of `base..end`, by the table that codes
/// them. `read` lends each key, of which only [`SAMPLE_BYTES`] are copied, so that the
/// samples of long keys keep no larger allocation.
fn fsst_samples(
    base: u64,
    end: u64,
    read: impl Fn(u64, &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()>,
) -> Result<[Vec<Vec<u8>>; 2]> {
    let mut samples = [Vec::new(), Vec::new()];
    for i in (base..end).step_by((end - base).div_ceil(SAMPLES) as usize) {
        read(i, &mut |key| {
            let prefix = &key[..key.len().min(SAMPLE_BYTES)];
            samples[usize::from(!fsst::is_first_kind(key))].push(prefix.to_vec());
            Ok(())
        })?;
    }
    Ok(samples)
}

impl Directory {
    /// Negotiate from the completed directory, including inherited BP01
    /// ranges. A standalone build has no live store to upgrade here.
    pub(crate) fn attach(self, meta: &mut IndexMeta) -> Result<()> {
        meta.features.retain(|s| s != runs::FEATURE);
        meta.format_version = if self.layout.is_some() {
            meta.features.push(runs::FEATURE.into());
            runs::VERSION
        } else {
            VERSION
        };
        self.set_codec_feature(meta);
        self.validate(meta)?;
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
    fn samples_of_long_keys_keep_only_their_prefixes() {
        let long = vec![b'x'; 1 << 20];
        let samples = fsst_samples(7, 1007, |_, read| read(&long)).unwrap();
        let keys: Vec<_> = samples.iter().flatten().collect();
        assert_eq!(keys.len(), 250);
        for key in keys {
            assert_eq!(key[..], long[..SAMPLE_BYTES]);
            assert!(key.capacity() <= SAMPLE_BYTES, "{}", key.capacity());
        }
    }

    #[test]
    fn format6_many_partitions_and_ranges() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let scratch = tempfile::tempdir_in(dir).unwrap();
        let n = 70;
        let g = shift(n).unwrap();
        let key = |r: u64| format!("<urn:test:{r:03}").into_bytes();
        let id = |r: u64| Id::new(Tag::Vocab, (r + 1) << g);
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
        .fixture(&mut m, key, 9, 18, VocabCodec::Fsst)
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

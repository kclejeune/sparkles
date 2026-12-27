//! Final output of a sorted build. Only the current member of each stream
//! has a scratch name. Readers for derived indexes use the finished members
//! directly, before the generation has a visible meta.json.
use super::*;
use crate::{
    history::{HistoryOptions, ReadLimit},
    store::cold::ColdBudget,
};

pub(crate) struct Full {
    dir: std::path::PathBuf,
    scratch: std::path::PathBuf,
    dataset: Uuid,
    generation: u32,
    build: Uuid,
    pub shift: u8,
    pub default_gspo: bool,
    rows: u64,
    pub permutations: Permutations,
    partitions: Vec<Partition>,
    fence_bytes: usize,
    allowance: usize,
}

impl Full {
    pub(crate) fn new(
        dir: &Path,
        scratch: &Path,
        (dataset, generation): (Uuid, u32),
        input: u64,
        allowance: usize,
    ) -> Self {
        Self {
            dir: dir.into(),
            scratch: scratch.into(),
            dataset,
            generation,
            build: Uuid::new_v4(),
            shift: 0,
            default_gspo: false,
            rows: targets(0, input).1.saturating_mul(BLOCK_ROWS as u64),
            partitions: Vec::new(),
            permutations: Permutations::default(),
            fence_bytes: 0,
            allowance,
        }
    }

    /// The retained directory and all live fence scratch share one allowance.
    fn check_fences(&self, extra: usize) -> Result<()> {
        let limit = self.allowance.min(LIMIT as usize);
        let requested = self.fence_bytes.saturating_add(extra);
        if requested > limit {
            return Err(crate::builder::memory::exceeded(limit, requested));
        }
        Ok(())
    }

    /// What the directory holds until the build ends, with the names and slots that its
    /// validation collects.
    pub(crate) fn directory_bytes(&self) -> u64 {
        const MEMBER_BYTES: u64 = 4 << 10;
        let ranges: usize = Perm::ALL
            .iter()
            .map(|p| self.permutations.get(*p).len())
            .sum();
        self.fence_bytes as u64 + (self.partitions.len() + ranges) as u64 * MEMBER_BYTES
    }

    fn files<'a>(&'a self, interrupt: &'a dyn Fn() -> Result<()>) -> Build<'a> {
        Build {
            dir: &self.dir,
            scratch: &self.scratch,
            dataset: self.dataset,
            generation: self.generation,
            shift: self.shift,
            interrupt,
        }
    }

    pub(crate) fn set_grid(&mut self, terms: u64) -> Result<()> {
        self.assign_shift(shift(terms)?);
        Ok(())
    }

    fn assign_shift(&mut self, shift: u8) {
        self.shift = shift;
        for p in &mut self.partitions {
            p.first_id = p.grid_start << self.shift;
            p.last_id = (p.grid_start + p.terms - 1) << self.shift;
        }
    }

    pub(crate) fn vocab(&self) -> Result<Vocab> {
        let options = HistoryOptions::default();
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(self.allowance as u64),
            held: 0,
        })?;
        Ok(Vocab::open_parts(&self.dir, self.shift, &self.partitions, &mut budget)?.value)
    }

    pub(crate) fn index(&self, perm: Perm, allowance: usize) -> Result<PermIndex> {
        let options = HistoryOptions::default();
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(allowance as u64),
            held: 0,
        })?;
        PermIndex::open_members(
            &self.dir,
            perm,
            self.shift,
            self.permutations.get(perm),
            &mut budget,
        )
    }

    pub(crate) fn finish(
        mut self,
        meta: &mut IndexMeta,
        codec: VocabCodec,
        interrupt: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        let partitions = std::mem::take(&mut self.partitions);
        let permutations = std::mem::take(&mut self.permutations);
        if self.default_gspo {
            meta.features
                .push(crate::builder::FEATURE_DEFAULT_GSPO.into());
        }
        self.files(interrupt)
            .publish(meta, self.build, partitions, permutations, codec)
    }
}

/// Both the ordered and multi-pass vocabulary merges count global ranks,
/// even as a new member resets front coding, numeric ranks and FSST offsets.
pub(crate) struct Vocabulary<'a> {
    full: Option<&'a mut Full>,
    writer: Option<VocabWriter>,
    interrupt: &'a (dyn Fn() -> Result<()> + Sync),
    target: u64,
    base: u64,
    first: Vec<u8>,
}

impl<'a> Vocabulary<'a> {
    pub(crate) fn new(
        full: Option<&'a mut Full>,
        writer: VocabWriter,
        interrupt: &'a (dyn Fn() -> Result<()> + Sync),
        target: u64,
    ) -> Self {
        Self {
            full,
            writer: Some(writer),
            interrupt,
            target,
            base: 0,
            first: Vec::new(),
        }
    }

    pub(crate) fn len(&self) -> u64 {
        self.base + self.writer.as_ref().unwrap().len()
    }

    pub(crate) fn push(&mut self, key: &[u8]) -> Result<()> {
        if let Some(full) = self.full.as_mut() {
            let current = self.writer.as_ref().unwrap();
            // Prefer short occupied fences near a nominal cut without
            // retaining a second window of potentially very long keys.
            if current.len() >= self.target
                && (current.len() >= self.target + 512
                    || current.last_len().saturating_add(key.len()) <= 128)
            {
                let (terms, encoder) = Self::install(
                    full,
                    self.interrupt,
                    self.base,
                    std::mem::take(&mut self.first),
                    self.writer.take().unwrap(),
                )?;
                self.base += terms;
                self.writer = Some(match encoder {
                    Some(enc) => VocabWriter::create_fsst(&full.scratch, enc)?,
                    None => VocabWriter::create(&full.scratch)?,
                });
            }
            if self.writer.as_ref().unwrap().is_empty() {
                // install takes ownership of the old buffer, so growing the
                // next fence never requires two allocations at once.
                full.check_fences(key.len())?;
                self.first = key.to_vec();
            }
        }
        self.writer.as_mut().unwrap().push(key)?;
        Ok(())
    }

    fn install(
        full: &mut Full,
        interrupt: &dyn Fn() -> Result<()>,
        base: u64,
        first: Vec<u8>,
        writer: VocabWriter,
    ) -> Result<(u64, Option<fsst::Encoder>)> {
        interrupt()?;
        let (terms, last, encoder, digests) = writer.finish_part_with_digests()?;
        let codec = if encoder.is_some() {
            VocabCodec::Fsst
        } else {
            VocabCodec::Front
        };
        let cost = first
            .len()
            .saturating_add(last.len())
            .saturating_mul(2)
            .saturating_add(1024);
        // Both raw keys are still live while producing the hex strings.
        full.check_fences(
            cost.saturating_add(first.capacity())
                .saturating_add(last.capacity()),
        )?;
        let build = full.files(interrupt);
        let owner = build.origin(full.build, full.partitions.len())?;
        let stem = owner.stem("v");
        let from = full.scratch.join("vocab");
        let partition = Partition {
            owner,
            first: key_hex(&first),
            last: key_hex(&last),
            terms,
            first_id: 0,
            last_id: 0,
            grid_start: base + 1,
            grid_count: terms,
            exceptions: 0,
            codec,
            dat: build.install_hashed(&from, &stem, "dat", Some(digests.dat))?,
            off: build.install_hashed(&from, &stem, "off", Some(digests.off))?,
            idx: build.install(&from, &stem, "idx")?,
            fsst: (codec == VocabCodec::Fsst)
                .then(|| build.install_hashed(&from, &stem, "fsst", digests.fsst))
                .transpose()?,
            num: from
                .with_extension("num")
                .try_exists()?
                .then(|| build.install(&from, &stem, "num"))
                .transpose()?,
            ids: None,
        };
        full.partitions.push(partition);
        full.fence_bytes += cost;
        Ok((terms, encoder))
    }

    pub(crate) fn finish(self) -> Result<u64> {
        let writer = self.writer.unwrap();
        match self.full {
            Some(full) if !writer.is_empty() => {
                Ok(self.base
                    + Self::install(full, self.interrupt, self.base, self.first, writer)?.0)
            }
            _ => writer.finish(),
        }
    }
}

pub(crate) struct Output<'a> {
    full: &'a Full,
    interrupt: &'a (dyn Fn() -> Result<()> + Sync),
    perm: Perm,
    writer: Option<PermWriter>,
    encoders: Option<std::sync::Arc<rayon::ThreadPool>>,
    ranges: Vec<Range>,
    first: Key,
    last: Key,
    count: u64,
}

impl<'a> Output<'a> {
    pub(crate) fn new(
        full: &'a Full,
        perm: Perm,
        interrupt: &'a (dyn Fn() -> Result<()> + Sync),
    ) -> Self {
        Self {
            full,
            interrupt,
            perm,
            writer: None,
            encoders: None,
            ranges: Vec::new(),
            first: [0; 4],
            last: [0; 4],
            count: 0,
        }
    }
    /// Let the threads of `pool` encode the blocks of every range.
    pub(crate) fn encode_on(&mut self, pool: std::sync::Arc<rayon::ThreadPool>) {
        self.encoders = Some(pool);
    }
    pub(crate) fn push(&mut self, key: Key) -> Result<()> {
        if self.full.default_gspo
            && self.perm == Perm::Spo
            && key[3] != crate::id::Id::DEFAULT_GRAPH.0
        {
            return Err(bad("named graph in default-only build"));
        }
        if self.writer.is_none() {
            let mut writer = PermWriter::create(&self.full.scratch, self.perm)?;
            writer.shift = self.full.shift;
            if let Some(pool) = &self.encoders {
                writer.encode_on(pool.clone());
            }
            self.writer = Some(writer);
            self.first = key;
        }
        self.writer.as_mut().unwrap().push(key)?;
        self.last = key;
        self.count += 1;
        if self.count == self.full.rows {
            self.flush()?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        if let Some(writer) = self.writer.take() {
            let range = self.full.files(self.interrupt).finish_range(
                writer,
                self.perm,
                self.full.build,
                self.ranges.len(),
                (self.first, self.last),
                self.count,
            )?;
            self.ranges.push(range);
            self.count = 0;
        }
        Ok(())
    }
    pub(crate) fn finish(mut self) -> Result<Vec<Range>> {
        self.flush()?;
        Ok(self.ranges)
    }
}

#[cfg(test)]
impl Build<'_> {
    /// Exercise the production stream with small members and irregular
    /// blocks, including a caller-selected shift for partial reuse tests.
    pub(crate) fn fixture(
        &self,
        meta: &mut IndexMeta,
        key: impl Fn(u64) -> Vec<u8>,
        block_rows: u64,
        range_rows: u64,
        codec: VocabCodec,
    ) -> Result<()> {
        use crate::id::{Id, Tag};
        let n = meta.terms;
        let mut full = Full::new(
            self.dir,
            self.scratch,
            (self.dataset, self.generation),
            n,
            32 << 20,
        );
        full.rows = range_rows;
        let writer = self.vocab_writer(codec, 0, n, |i, read| read(&key(i)))?;
        let mut vocabulary = Vocabulary::new(Some(&mut full), writer, &|| Ok(()), 16);
        for i in 0..n {
            vocabulary.push(&key(i))?;
        }
        assert_eq!(vocabulary.finish()?, n);
        full.assign_shift(self.shift);
        assert!(!self.dir.join("vocab.dat").exists());
        let id = |i| Id::new(Tag::Vocab, (i + 1) << self.shift);
        for perm in Perm::ALL {
            let mut output = Output::new(&full, perm, &|| Ok(()));
            for i in 0..n {
                output.push(perm.to_key(&[id(i), id(0), id(i), Id::DEFAULT_GRAPH]))?;
                if (i + 1) % block_rows == 0
                    && let Some(w) = &mut output.writer
                {
                    w.end_block()?;
                }
            }
            let ranges = output.finish()?;
            *full
                .permutations
                .outputs()
                .find(|(p, _)| *p == perm)
                .unwrap()
                .1 = ranges;
            assert!(!self.dir.join(format!("{}.dat", perm.name())).exists());
        }
        assert!(full.index(Perm::Spo, 1).is_err());
        assert_eq!(full.vocab()?.find_id(&key(n - 1)), Some(id(n - 1)));
        fs::write(self.dir.join("stats.json"), b"{}")?;
        full.finish(meta, codec, self.interrupt)
    }
}

#[cfg(test)]
#[test]
fn fence_refuses_before_copy_and_releases_scratch() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir_in(dir.path()).unwrap();
    let mut full = Full::new(dir.path(), scratch.path(), (Uuid::new_v4(), 1), 1, 4096);
    let writer = VocabWriter::create(scratch.path()).unwrap();
    let mut vocab = Vocabulary::new(Some(&mut full), writer, &|| Ok(()), 1);
    let result = vocab.push(&vec![b'x'; 8192]);
    assert_eq!(vocab.first.capacity(), 0, "copied a rejected fence");
    assert!(
        matches!(result, Err(Error::BudgetExceeded(b)) if b.limit == 4096 && b.requested > b.limit)
    );
    assert_eq!(vocab.len(), 0);
    drop(vocab);
    assert_eq!(full.fence_bytes, 0);
    assert!(full.partitions.is_empty());
}

#[cfg(test)]
#[test]
fn fence_includes_raw_key_during_hex_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir_in(dir.path()).unwrap();
    let mut full = Full::new(dir.path(), scratch.path(), (Uuid::new_v4(), 1), 1, 4096);
    let writer = VocabWriter::create(scratch.path()).unwrap();
    let mut vocab = Vocabulary::new(Some(&mut full), writer, &|| Ok(()), 1);
    // The two hex strings and directory entry fit alone, but the raw
    // first key remains live until the strings have been produced.
    vocab.push(&[b'x'; 700]).unwrap();
    assert!(matches!(vocab.finish(), Err(Error::BudgetExceeded(_))));
    assert_eq!(full.fence_bytes, 0);
    assert!(full.partitions.is_empty());
}

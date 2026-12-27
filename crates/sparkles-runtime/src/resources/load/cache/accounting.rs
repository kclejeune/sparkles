//! Storage figures, read from the object manifests and the chunk files (spec C30, phase
//! 3B). The stored bytes of an object count all of its chunks, whatever it shares with
//! others, so that its figure does not change when another object comes or goes.
use super::*;

/// One stored object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::resources) struct Stored {
    /// The raw size of the file.
    pub logical: u64,
    /// The stored sizes of its chunks.
    pub stored: u64,
}

/// The whole store, for server administrators.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::resources) struct Totals {
    pub objects: u64,
    /// The raw size of every object.
    pub logical_bytes: u64,
    pub chunks: u64,
    pub chunk_bytes: u64,
    pub manifest_bytes: u64,
    /// The bytes below `chunks/` and those of the object manifests, which the quota counts.
    pub stored_bytes: u64,
    /// What the store would hold more if objects shared no chunk. Chunks that a crash left
    /// without an object count as stored and never here.
    pub saved_bytes: u64,
    pub pinned_objects: u64,
    /// The unique chunks and the manifests of the pinned objects.
    pub pinned_bytes: u64,
    /// What evicting every other object would free.
    pub reclaimable_bytes: u64,
}

impl Chunks {
    /// Read to the end, which also proves that the sizes add up.
    fn each(mut self, opts: &WriteOptions, mut f: impl FnMut(&Chunk)) -> ApiResult<()> {
        let mut n = 0usize;
        while let Some(chunk) = self.next().map_err(fetch_error)? {
            f(&chunk);
            n += 1;
            if n.is_multiple_of(GROUP) {
                opts.check()?;
            }
        }
        Ok(())
    }
}

impl Cache {
    /// Open the store of a data directory that has one.
    pub(in crate::resources::load) fn existing(data: &Path) -> ApiResult<Option<Self>> {
        if data.join(STORE).try_exists().map_err(refused)? {
            Self::open(data, data).map(Some)
        } else {
            Ok(None)
        }
    }

    /// The sizes of the wanted objects, each with the SHA-256 digests of the URLs that ask
    /// for it. An object that none of them may read is left out like one that the store
    /// does not hold, and so is a damaged one.
    pub(in crate::resources::load) fn measure(
        &self,
        wanted: &BTreeMap<String, BTreeSet<String>>,
        opts: &WriteOptions,
    ) -> ApiResult<BTreeMap<String, Stored>> {
        let _lock = self.lock(true, opts)?;
        let mut out = BTreeMap::new();
        for (digest, urls) in wanted {
            opts.check()?;
            if !is_digest(digest) || !regular(&self.object_path(digest)).map_err(fetch_error)? {
                continue;
            }
            let readable = self
                .access(digest)
                .map_err(fetch_error)?
                .is_some_and(|a| urls.iter().any(|u| a.allows(u)));
            if !readable {
                continue;
            }
            let chunks = match self.chunks(digest) {
                Ok(chunks) => chunks,
                Err(e) => {
                    tracing::warn!(target: "sparkles::resources", error = %e, "a source store entry has no size");
                    continue;
                }
            };
            let logical = chunks.left;
            let mut stored = 0;
            match chunks.each(opts, |c| stored += c.stored) {
                Ok(()) => {
                    out.insert(digest.clone(), Stored { logical, stored });
                }
                // a deadline or a cancellation ends the request
                Err(e) if e.0 != StatusCode::BAD_GATEWAY => return Err(e),
                Err(_) => {}
            }
        }
        Ok(out)
    }

    /// Read every manifest and the size of every chunk file.
    pub(in crate::resources::load) fn totals(
        &self,
        pins: &BTreeSet<String>,
        meter: &Meter,
        opts: &WriteOptions,
    ) -> ApiResult<Totals> {
        let _lock = self.lock(true, opts)?;
        let mut totals = Totals::default();
        let mut referenced = 0;
        let mut lines = 0;
        let mut candidates = 0;
        for digest in self.objects().map_err(fetch_error)? {
            opts.check()?;
            let digest = digest.map_err(fetch_error)?;
            let chunks = self.chunks(&digest).map_err(fetch_error)?;
            let manifest = fs::metadata(self.object_path(&digest))
                .map_err(fetch_error)?
                .len();
            totals.objects += 1;
            totals.logical_bytes += chunks.left;
            totals.manifest_bytes += manifest;
            let pinned = pins.contains(&digest);
            if pinned {
                totals.pinned_objects += 1;
                totals.pinned_bytes += manifest;
            }
            chunks.each(opts, |c| {
                referenced += c.stored;
                lines += 1;
                candidates += u64::from(pinned);
            })?;
        }
        totals.pinned_bytes += self.unique(Some(pins), candidates, meter, opts)?;
        totals.saved_bytes = referenced - self.unique(None, lines, meter, opts)?;
        for fan in fs::read_dir(self.dir.join(CHUNKS)).map_err(fetch_error)? {
            opts.check()?;
            let fan = fan.map_err(fetch_error)?.path();
            if !fs::symlink_metadata(&fan).map_err(fetch_error)?.is_dir() {
                continue;
            }
            for entry in fs::read_dir(fan).map_err(fetch_error)? {
                let entry = entry.map_err(fetch_error)?;
                if entry_digest(&entry.path(), "zst").is_some() {
                    totals.chunks += 1;
                    totals.chunk_bytes += entry.metadata().map_err(fetch_error)?.len();
                }
            }
        }
        totals.stored_bytes = totals.chunk_bytes + totals.manifest_bytes;
        totals.reclaimable_bytes = totals.stored_bytes.saturating_sub(totals.pinned_bytes);
        Ok(totals)
    }

    /// The stored bytes of the distinct chunks that the objects `only`, or all objects,
    /// reach. At most `candidates`
    /// digests are read in as many passes as the available memory needs, and each pass
    /// takes the digests of one residue class.
    fn unique(
        &self,
        only: Option<&BTreeSet<String>>,
        candidates: u64,
        meter: &Meter,
        opts: &WriteOptions,
    ) -> ApiResult<u64> {
        if candidates == 0 {
            return Ok(0);
        }
        let room = (meter.reserve(0).map_err(|_| staging_busy())?.limit() / 4 / ENTRY as u64)
            .max(GROUP as u64);
        let passes = candidates.div_ceil(room);
        let _credit = meter
            .reserve(candidates.min(room) as usize * ENTRY)
            .map_err(|_| staging_busy())?;
        let mut bytes = 0;
        for pass in 0..passes {
            let mut seen = HashSet::new();
            for digest in self.objects().map_err(fetch_error)? {
                opts.check()?;
                let digest = digest.map_err(fetch_error)?;
                if only.is_some_and(|only| !only.contains(&digest)) {
                    continue;
                }
                self.chunks(&digest).map_err(fetch_error)?.each(opts, |c| {
                    let head = u32::from_le_bytes([c.id[0], c.id[1], c.id[2], c.id[3]]);
                    if u64::from(head) % passes == pass && seen.insert(c.id) {
                        bytes += c.stored;
                    }
                })?;
            }
        }
        Ok(bytes)
    }
}

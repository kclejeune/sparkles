//! Configured vector indexes in the store: creating, dropping and rebuilding them, their
//! status, and the hooks that build them at open and after a generation switch.
//!
//! * **Builds** pack a generation's base vectors and build the HNSW graph on a
//!   background thread, without the writer lock: an index depends only on the
//!   generation's base, and every search overlays its own snapshot's changes exactly. A
//!   build first publishes the packed vectors (searches then scan them exactly) and then
//!   the graph. Until then searches pack the predicate themselves, as without a
//!   configuration. Commits never wait for a build and do no index work.
//! * **Catch-up.** A thread per store ([`Store::start_vector_catch_up`]) wakes after
//!   each commit and after each build and inserts the rows that commits added to an
//!   indexed predicate into the graph's live layer ([`crate::vector::live`]), in batches,
//!   so searches find them through the graph instead of scoring them exactly. It works
//!   from the published snapshot, after the commit, so writes never wait for it.
//! * **Generation switches.** A compaction carries each index over to the new
//!   generation before it switches ([`Store::prebuild_vectors`]): the new segment takes
//!   the vectors of the rows the old index holds, and the old graph's links map onto the
//!   new rows, with the rows deleted since repaired around and the new rows inserted.
//!   Searches keep using the old generation's graph until the switch and the carried one
//!   right after it. A bulk commit starts a build for the new generation of every index
//!   after the switch, carrying the old one over in the same way when few rows changed.
//!   The replaced generation's files are written no more.
//! * **Files.** A persistent store writes each build to `gen-NNNN/vectors/<name>.spkv`
//!   and maps it from there, so opening the store again reads the index instead of
//!   building it. Files that are missing, damaged or made for another configuration or
//!   generation are removed and built again.

use super::index_health::{INDEX_BUILD_FAILED, failure_code};
use super::{AuxiliaryIndex, DegradedIndex, Snapshot, Store};
use crate::error::{Error, Result};
use crate::vector::config::{
    CONFIG_FILE, HnswStatus, MAX_INDEXES, VectorBuild, VectorConfigFile, VectorFiles,
    VectorIndexConfig, VectorIndexStatus, VectorMemory, VectorOverlay, validate_name,
};
use crate::vector::persist::{self, Identity};
use crate::vector::projection_file;
use crate::vector::{BuildCtl, Built, Carry, Outcome, build_index};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// The configured indexes of a store.
#[derive(Default)]
pub(crate) struct VectorRegistry {
    indexes: RwLock<BTreeMap<String, Arc<IndexEntry>>>,
    /// test hook: background builds wait before they publish
    paused: AtomicBool,
    /// test hook: builds insert graph nodes one at a time, so graphs are reproducible
    sequential: AtomicBool,
    /// the catch-up thread was started
    catch_up: AtomicBool,
    /// test hook: the catch-up thread inserts nothing
    catch_up_paused: AtomicBool,
    /// wakes the catch-up thread (a build was installed, or catch-up resumed)
    kick: Arc<tokio::sync::Notify>,
}

impl VectorRegistry {
    pub(super) fn append_failures(&self, failures: &mut Vec<DegradedIndex>) {
        for entry in self.indexes.read().values() {
            let info = entry.info.lock();
            if matches!(info.state, "failed" | "over-budget") {
                failures.push(DegradedIndex {
                    index: AuxiliaryIndex::Vector,
                    name: Some(entry.name.clone()),
                    reason: info.message.clone().unwrap_or_else(|| info.state.into()),
                });
            }
        }
    }
}

/// One configured index and the state of its builds.
struct IndexEntry {
    name: String,
    config: VectorIndexConfig,
    /// +1 per build started: a build of an older epoch publishes nothing
    epoch: AtomicU64,
    /// progress of the running build (`f32` bits)
    progress: AtomicU32,
    info: Mutex<EntryInfo>,
    done: Condvar,
    /// dropped or replaced: running builds publish nothing
    retired: AtomicBool,
}

#[derive(Default)]
struct EntryInfo {
    /// the last epoch whose build is over
    finished: u64,
    /// `building`, `ready`, `failed` or `over-budget`
    state: &'static str,
    message: Option<String>,
    last_build: Option<VectorBuild>,
}

impl IndexEntry {
    fn new(name: &str, config: VectorIndexConfig) -> IndexEntry {
        IndexEntry {
            name: name.to_string(),
            config,
            epoch: AtomicU64::new(0),
            progress: AtomicU32::new(0),
            info: Mutex::new(EntryInfo {
                state: "building",
                ..Default::default()
            }),
            done: Condvar::new(),
            retired: AtomicBool::new(false),
        }
    }

    fn finish(
        &self,
        epoch: u64,
        state: &'static str,
        message: Option<String>,
        last: Option<VectorBuild>,
    ) {
        let mut i = self.info.lock();
        if epoch >= i.finished && epoch == self.epoch.load(Ordering::SeqCst) {
            i.finished = epoch;
            i.state = state;
            i.message = message;
            if last.is_some() {
                i.last_build = last;
            }
        }
        self.done.notify_all();
    }

    fn wait(&self, epoch: u64) {
        let mut i = self.info.lock();
        while i.finished < epoch
            && !self.retired.load(Ordering::SeqCst)
            && self.epoch.load(Ordering::SeqCst) == epoch
        {
            self.done
                .wait_for(&mut i, std::time::Duration::from_millis(50));
        }
    }
}

impl Store {
    /// The configured vector indexes, as `vector.json` holds them.
    pub fn vector_configs(&self) -> BTreeMap<String, VectorIndexConfig> {
        self.vector
            .indexes
            .read()
            .iter()
            .map(|(n, e)| (n.clone(), e.config.clone()))
            .collect()
    }

    /// Create or replace vector index `name` and start building it in the background
    /// (writes go on meanwhile); `Ok(true)` when it was created. `409` when another
    /// index has the predicate.
    pub fn create_vector_index(&self, name: &str, cfg: VectorIndexConfig) -> Result<bool> {
        // Never overwrite an unreadable multi-index file with a partial registry.
        self.snapshot().check_index_config(AuxiliaryIndex::Vector)?;
        validate_name(name)?;
        cfg.validate()?;
        let _w = self.admitted_writer()?;
        let mut map = self.vector.indexes.write();
        if let Some((other, _)) = map
            .iter()
            .find(|(n, e)| n.as_str() != name && e.config.predicate == cfg.predicate)
        {
            return Err(Error::Conflict(format!(
                "<{}> is already indexed by vector index {other}",
                cfg.predicate
            )));
        }
        if !map.contains_key(name) && map.len() >= MAX_INDEXES {
            return Err(Error::invalid(format!(
                "a dataset has at most {MAX_INDEXES} vector indexes"
            )));
        }
        let created = !map.contains_key(name);
        let mut file = VectorConfigFile {
            indexes: map
                .iter()
                .map(|(n, e)| (n.clone(), e.config.clone()))
                .collect(),
            ..Default::default()
        };
        file.indexes.insert(name.to_string(), cfg.clone());
        self.write_vector_config(&file)?;
        let entry = Arc::new(IndexEntry::new(name, cfg.clone()));
        if let Some(old) = map.insert(name.to_string(), entry.clone()) {
            old.retired.store(true, Ordering::SeqCst);
            old.done.notify_all();
        }
        drop(map);
        let snap = self.snapshot();
        snap.generation
            .vectors
            .set_configured(Arc::new(self.vector_configs()));
        snap.generation.vectors.set_embedder(&self.embed);
        self.embed_configure(name, Some(&cfg));
        // an unchanged build (only efSearch, the threshold or the model differ) is kept
        let gv = &snap.generation.vectors;
        let kept = gv
            .built(name)
            .filter(|b| !b.hnsw_pending && b.config.build_hash() == cfg.build_hash());
        match kept {
            Some(b) => {
                gv.install_reconfigured(Arc::new(b.reconfigured(&cfg)));
                let e = entry.epoch.fetch_add(1, Ordering::SeqCst) + 1;
                let last = b.built_ms;
                entry.finish(
                    e,
                    "ready",
                    None,
                    Some(VectorBuild {
                        at: crate::commit::rfc3339_ms(crate::commit::now_ms()),
                        ms: last,
                        rows: b.segment.rows() as u64,
                        carried: b.carried,
                    }),
                );
            }
            None => {
                gv.remove_built(name);
                if let Some(dir) = self.own_vector_dir(&snap) {
                    gv.with_files(|| projection_file::remove(&dir, name));
                }
                self.spawn_vector_build(entry, snap, true, None);
            }
        }
        Ok(created)
    }

    /// Drop vector index `name`: its configuration and files go (`404` if unknown).
    pub fn drop_vector_index(&self, name: &str) -> Result<()> {
        self.snapshot().check_index_config(AuxiliaryIndex::Vector)?;
        let _w = self.admitted_writer()?;
        let mut map = self.vector.indexes.write();
        let Some(old) = map.remove(name) else {
            return Err(Error::NotFound(format!("no vector index {name}")));
        };
        old.retired.store(true, Ordering::SeqCst);
        old.done.notify_all();
        let file = VectorConfigFile {
            indexes: map
                .iter()
                .map(|(n, e)| (n.clone(), e.config.clone()))
                .collect(),
            ..Default::default()
        };
        drop(map);
        self.write_vector_config(&file)?;
        let snap = self.snapshot();
        let gv = &snap.generation.vectors;
        gv.set_configured(Arc::new(file.indexes));
        gv.remove_built(name);
        self.embed_configure(name, None);
        // a linked branch reads its base's index file, which stays the base's
        let borrowed = snap.generation.linked().is_some() || snap.generation._base.is_some();
        if !borrowed && let Some(dir) = self.vector_dir(&snap) {
            gv.with_files(|| persist::remove(&dir, Some(name)));
        }
        if let Some(dir) = self.own_vector_dir(&snap) {
            gv.with_files(|| projection_file::remove(&dir, name));
        }
        Ok(())
    }

    /// Rebuild vector index `name` of the current generation from RDF, in the
    /// background. The current build serves searches until the new one replaces it.
    pub fn rebuild_vector_index(&self, name: &str) -> Result<()> {
        self.snapshot().check_index_config(AuxiliaryIndex::Vector)?;
        let entry = self
            .vector
            .indexes
            .read()
            .get(name)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("no vector index {name}")))?;
        self.spawn_vector_build(entry, self.snapshot(), false, None);
        Ok(())
    }

    /// Wait for the running build of index `name` (`None`: no such index). Returns at
    /// once while builds are paused.
    pub fn wait_vector_index(&self, name: &str) -> Option<VectorIndexStatus> {
        let entry = self.vector.indexes.read().get(name).cloned()?;
        if !self.vector.paused.load(Ordering::SeqCst) {
            entry.wait(entry.epoch.load(Ordering::SeqCst));
        }
        self.vector_index(name)
    }

    /// Wait for every running build.
    pub fn wait_vector_indexes(&self) -> Vec<VectorIndexStatus> {
        let names: Vec<String> = self.vector.indexes.read().keys().cloned().collect();
        for n in &names {
            self.wait_vector_index(n);
        }
        self.vector_indexes()
    }

    /// The dimension of the vectors that `predicate` has at the head, from its first
    /// rows, or `None` when they hold no valid vector literal.
    pub fn vector_dimension_of(&self, predicate: &str) -> Result<Option<usize>> {
        crate::vector::first_dimension(&self.snapshot(), predicate)
    }

    /// Status of every configured index, by name.
    pub fn vector_indexes(&self) -> Vec<VectorIndexStatus> {
        let snap = self.snapshot();
        let entries: Vec<Arc<IndexEntry>> = self.vector.indexes.read().values().cloned().collect();
        entries
            .iter()
            .map(|e| self.entry_status(e, &snap))
            .collect()
    }

    /// Status of index `name`.
    pub fn vector_index(&self, name: &str) -> Option<VectorIndexStatus> {
        let e = self.vector.indexes.read().get(name).cloned()?;
        Some(self.entry_status(&e, &self.snapshot()))
    }

    /// Fail only operations requiring this configured index. Literal vector
    /// searches can still scan the underlying RDF exactly.
    pub fn check_vector_index(&self, name: &str) -> Result<()> {
        self.snapshot().check_index_config(AuxiliaryIndex::Vector)?;
        if let Some(entry) = self.vector.indexes.read().get(name)
            && matches!(entry.info.lock().state, "failed" | "over-budget")
        {
            return Err(DegradedIndex::error(AuxiliaryIndex::Vector));
        }
        Ok(())
    }

    /// A two-dimensional projection of index `name` at the head (spec U11 §3.3). `check`
    /// is called now and then and its error stops the work, and `progress` hears the share
    /// done.
    pub fn vector_projection(
        &self,
        name: &str,
        cfg: &crate::vector::ProjectionConfig,
        admit: crate::vector::projection::Admit<'_>,
        check: &(dyn Fn() -> Result<()> + Sync),
        progress: &(dyn Fn(f64) + Sync),
    ) -> Result<crate::vector::Projection> {
        self.check_vector_index(name)?;
        let readable = crate::vector::projection::Readable::default();
        self.project_vectors(
            name,
            cfg,
            self.snapshot(),
            &readable,
            admit,
            check,
            progress,
        )
    }

    /// [`vector_projection`](Self::vector_projection) of the vectors that `access` reads.
    /// Nothing in the projection or its refusals depends on a vector, a class or a graph
    /// that `access` hides, and an index without a vector it reads is refused as a missing
    /// one is. A view gets the PCA only.
    ///
    /// `preparation` pays for the view, its mask, the graphs it reads and the computation
    /// before any of them is allocated, and its cancellation and deadline stop each of
    /// these steps. The projection keeps the credit of what it retains until it is
    /// dropped. A memory refusal can depend on what the view hides, so a caller that
    /// answers a restricted user must not repeat its sizes.
    pub fn vector_projection_for(
        &self,
        name: &str,
        cfg: &crate::vector::ProjectionConfig,
        access: &crate::access::GraphAccess,
        preparation: &crate::access::Preparation,
        progress: &(dyn Fn(f64) + Sync),
    ) -> Result<crate::vector::Projection> {
        use crate::vector::projection::{Readable, unreadable};
        if cfg.method == crate::vector::ProjectionMethod::Neighbours {
            return Err(Error::NotPermitted(
                "the neighbour layout reads links between all vectors of the index, and your access is limited to some graphs or triples".into(),
            ));
        }
        preparation.check()?;
        self.check_vector_index(name)
            .map_err(|_| unreadable(name))?;
        // one evidence configuration for the mask and the key that names it
        let head = self.snapshot().pin_live_evidence();
        let (snap, readable) = Readable::of(access, &head, preparation)?;
        let credit = Mutex::new(preparation.reserve(0)?);
        let admit = |bytes: u64| credit.lock().grow_by(bytes);
        let check = || preparation.check();
        let mut projection =
            self.project_vectors(name, cfg, snap, &readable, &admit, &check, progress)?;
        // the computation's storage is gone: keep the credit of the points alone
        let mut credit = credit.into_inner();
        let kept = projection.bytes();
        credit.grow_to(kept)?;
        credit.release_to(kept);
        projection.readable.retain(credit);
        Ok(projection)
    }

    /// The projection of the rows of `snap` that `readable` reads.
    #[allow(clippy::too_many_arguments)]
    fn project_vectors(
        &self,
        name: &str,
        cfg: &crate::vector::ProjectionConfig,
        snap: Arc<Snapshot>,
        readable: &crate::vector::projection::Readable,
        admit: crate::vector::projection::Admit<'_>,
        check: &(dyn Fn() -> Result<()> + Sync),
        progress: &(dyn Fn(f64) + Sync),
    ) -> Result<crate::vector::Projection> {
        use crate::vector::projection::{Rows, deletion_bytes, keys_of, unreadable};
        let neighbours_wanted = cfg.method == crate::vector::ProjectionMethod::Neighbours;
        let b = snap.generation.vectors.built(name).ok_or_else(|| {
            if readable.restricted() {
                unreadable(name)
            } else if self.vector.indexes.read().contains_key(name) {
                Error::invalid(format!("vector index {name} is still being built"))
            } else {
                Error::NotFound(format!("no vector index {name}"))
            }
        })?;
        // an index built before its predicate had a vector names it from the snapshot
        let Some(pred) = crate::vector::live::pred_in(&b, &snap) else {
            if readable.restricted() {
                return Err(unreadable(name));
            }
            return Err(Error::invalid(format!(
                "vector index {name} has no vectors to project"
            )));
        };
        let graph = b.graph.clone();
        // the memory the computation holds, admitted before it is allocated, from the
        // same snapshot and build the computation reads. A view's charge counts the rows
        // it reads, so that it tells nothing about the others.
        let counted = Rows::count(&snap, readable, pred, &b.segment, check)?;
        let (rows, inserted) = (counted.base + counted.inserted, counted.inserted);
        if readable.restricted() && rows == 0 {
            return Err(unreadable(name));
        }
        admit(
            crate::vector::projection::working_bytes(crate::vector::projection::Work {
                rows,
                inserted,
                dim: b.segment.dim,
                sample: cfg.sample,
                method: Some(cfg.method),
                links: graph.as_ref().map_or(0, |g| 2 * g.m),
                live_nodes: if neighbours_wanted { inserted } else { 0 },
                threads: rayon::current_num_threads(),
            })
            .saturating_add(deletion_bytes(counted.deleted)),
        )?;
        let pi = crate::index::Perm::Pso.index();
        // the live layer's bottom layer, copied for the neighbour layout only, so that the
        // layout holds no lock, and only for the pairs this snapshot inserted, which the
        // admission counted: the layer is shared and may have grown since
        let layer = graph.as_ref().filter(|_| neighbours_wanted).map(|_| {
            let pairs: rustc_hash::FxHashSet<(u64, u64)> = snap.delta.ins[pi]
                .range(keys_of(pred))
                .map(|k| (k[1], k[2]))
                .collect();
            b.live.read().layer0(&|k| pairs.contains(&k))
        });
        let links = match (graph.as_ref(), layer.as_ref()) {
            (Some(g), Some(l)) => Some(move |x: u32, out: &mut Vec<u32>| l.links(g, x, out)),
            _ => None,
        };
        let neighbours = match (&links, &layer) {
            (Some(f), Some(l)) => Some(crate::vector::projection::Neighbours {
                links: f as &(dyn Fn(u32, &mut Vec<u32>) + Sync),
                node_rows: &b.node_rows,
                live: &l.live,
            }),
            _ => None,
        };
        crate::vector::projection::project_readable(
            &snap,
            readable,
            counted,
            name,
            pred,
            &b.segment,
            b.config.metric,
            cfg,
            neighbours.as_ref(),
            check,
            progress,
        )
    }

    /// The configured indexes, by name, with their configurations.
    pub fn vector_index_configs(&self) -> Result<Vec<(String, VectorIndexConfig)>> {
        self.snapshot().check_index_config(AuxiliaryIndex::Vector)?;
        Ok((self.vector.indexes.read().iter())
            .map(|(n, e)| (n.clone(), e.config.clone()))
            .collect())
    }

    /// The indexes that [`vector_projection_for`](Self::vector_projection_for) projects for
    /// `access`: those with a row it reads. An index it reads no vector of is left out
    /// whether it is hidden, being built or failed, since naming it would tell of its
    /// predicate. `preparation` pays for the view and stops the work, as it does there.
    pub fn vector_indexes_for(
        &self,
        access: &crate::access::GraphAccess,
        preparation: &crate::access::Preparation,
    ) -> Result<Vec<(String, VectorIndexConfig)>> {
        use crate::vector::projection::{Readable, any_row};
        preparation.check()?;
        let Ok(mut all) = self.vector_index_configs() else {
            return Ok(Vec::new());
        };
        all.retain(|(name, _)| self.check_vector_index(name).is_ok());
        if all.is_empty() {
            return Ok(all);
        }
        let head = self.snapshot().pin_live_evidence();
        let (snap, readable) = Readable::of(access, &head, preparation)?;
        let check = || preparation.check();
        let mut out = Vec::new();
        for (name, cfg) in all {
            let Some(b) = snap.generation.vectors.built(&name) else {
                continue;
            };
            // the build of an index since replaced names another predicate
            if b.config.predicate != cfg.predicate {
                continue;
            }
            let Some(pred) = crate::vector::live::pred_in(&b, &snap) else {
                continue;
            };
            if any_row(&snap, &readable, pred, &b.segment, &check)? {
                out.push((name, cfg));
            }
        }
        Ok(out)
    }

    /// The directory of `snap`'s projection files when this store keeps them. A branch keeps
    /// none. The files beside a linked one are its base's, and one that a compaction
    /// unlinked is treated the same, so that its projections do not depend on its history.
    fn own_vector_dir(&self, snap: &Snapshot) -> Option<std::path::PathBuf> {
        (self.opts.vector_files
            && !self.is_branch()
            && snap.generation.linked().is_none()
            && snap.generation._base.is_none())
        .then(|| self.vector_dir(snap))
        .flatten()
    }

    /// What a projection file of `snap`'s state records. `None` for a state without a
    /// commit record, whose projections are not written.
    fn projection_identity(&self, snap: &Snapshot) -> Option<projection_file::Identity> {
        if snap.historical || snap.mask.is_some() || !snap.cacheable {
            return None;
        }
        let c = self.commit(snap.commit)?;
        Some(projection_file::Identity {
            dataset: snap.dataset_id,
            branch: snap.branch_id,
            generation: snap.generation.name.clone(),
            commit: snap.commit,
            timestamp_ms: c.timestamp_ms,
            inserted: c.inserted,
            deleted: c.deleted,
            quads: c.quads,
        })
    }

    /// Write `p` beside its index's file, for [`load_vector_projection`](Self::load_vector_projection)
    /// after a restart. `false` when this store keeps no such files, as an in-memory store
    /// and a branch do not, when `p` was computed under a view, or when its generation was
    /// replaced meanwhile.
    pub fn save_vector_projection(&self, p: &crate::vector::Projection) -> Result<bool> {
        let snap = &p.snapshot;
        if p.readable.restricted() {
            return Ok(false);
        }
        let (Some(dir), Some(identity)) =
            (self.own_vector_dir(snap), self.projection_identity(snap))
        else {
            return Ok(false);
        };
        if !dir.is_dir() {
            return Ok(false);
        }
        let path = projection_file::file_of(&dir, &p.index, p.method);
        // the lock keeps the write and a drop or replacement of the index apart, so a
        // dropped index's projection is not written after its files went
        snap.generation
            .vectors
            .with_files(|| {
                let current = self.vector.indexes.read().get(&p.index).is_some_and(|e| {
                    e.config.predicate == p.predicate
                        && e.config.dimension == p.dimension
                        && e.config.metric == p.metric
                });
                if current {
                    projection_file::write(&path, &identity, p)?;
                }
                Ok(current)
            })
            .unwrap_or(Ok(false))
    }

    /// The projection of index `name` by `method` that was written at the head's own
    /// commit, or `None`. `admit` hears the bytes of a file that matches the head and the
    /// index before its points are read, and its error refuses them. `check` is called
    /// between the pieces read, and its error stops the read. A file of another state, a
    /// damaged one and one of an unknown format version are left alone, and the next
    /// projection computed replaces them.
    pub fn load_vector_projection(
        &self,
        name: &str,
        method: crate::vector::ProjectionMethod,
        admit: crate::vector::projection::Admit<'_>,
        check: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<Option<crate::vector::Projection>> {
        let snap = self.snapshot();
        let Some(cfg) = (self.vector.indexes.read().get(name)).map(|e| e.config.clone()) else {
            return Ok(None);
        };
        let (Some(dir), Some(identity)) =
            (self.own_vector_dir(&snap), self.projection_identity(&snap))
        else {
            return Ok(None);
        };
        let path = projection_file::file_of(&dir, name, method);
        let expect = projection_file::Expect {
            identity: &identity,
            index: name,
            method,
            predicate: &cfg.predicate,
            metric: cfg.metric,
            dimension: cfg.dimension,
        };
        use projection_file::{Failure, Problem};
        match projection_file::load(&path, &expect, &snap, admit, check) {
            Ok(p) => Ok(Some(p)),
            Err(Failure::Stopped(e)) => Err(e),
            Err(Failure::File(Problem::Missing | Problem::Other)) => Ok(None),
            Err(Failure::File(p)) => {
                tracing::warn!(target: "sparkles::store::vector", "projection file {}: {p}; it is not used", path.display());
                Ok(None)
            }
        }
    }

    /// Measure index `name`'s recall@k against the exact search: `samples` stored
    /// vectors, spread evenly over the base rows, are the queries. `ef` overrides the
    /// index's `efSearch`.
    pub fn vector_recall(
        &self,
        name: &str,
        samples: usize,
        k: usize,
        ef: Option<usize>,
    ) -> Result<crate::vector::config::VectorRecall> {
        use crate::vector::{Search, SearchMode, search};
        self.check_vector_index(name)?;
        let snap = self.snapshot();
        let b = snap
            .generation
            .vectors
            .built(name)
            .filter(|b| b.graph.is_some())
            .ok_or_else(|| {
                if self.vector.indexes.read().contains_key(name) {
                    Error::invalid(format!("vector index {name} has no graph ready"))
                } else {
                    Error::NotFound(format!("no vector index {name}"))
                }
            })?;
        let (Some(pred), true) = (b.pred, samples > 0 && k > 0) else {
            return Err(Error::invalid("the index is empty, or samples or k is 0"));
        };
        if let Some(ef) = ef {
            crate::vector::SearchMode::validate_ef(ef)?;
        }
        let seg = &b.segment;
        let rows = seg.rows();
        let samples = samples.min(rows).min(10_000);
        let all = |_: u64| true;
        let (mut hits, mut ann_ms, mut exact_ms, mut used_ef) = (0usize, 0.0, 0.0, 0);
        for j in 0..samples {
            let r = j * rows / samples;
            let query = seg.row(r).to_vec();
            let run = |exact: bool| {
                let t = std::time::Instant::now();
                let q = Search {
                    pred,
                    query: &query,
                    k,
                    metric: b.config.metric,
                    graph: &all,
                    dedup: false,
                    distinct_subject: false,
                    subjects: None,
                    mode: SearchMode { exact, ef },
                };
                search(&snap, &q, &|| Ok(())).map(|(h, i)| (h, i, t.elapsed().as_secs_f64() * 1e3))
            };
            let (truth, _, te) = match run(true) {
                Ok(x) => x,
                // a zero vector under cosine is no query
                Err(Error::Invalid(_)) => continue,
                Err(e) => return Err(e),
            };
            let (got, info, ta) = run(false)?;
            used_ef = used_ef.max(info.ef);
            exact_ms += te;
            ann_ms += ta;
            hits += got
                .iter()
                .filter(|g| truth.iter().any(|t| (t.s, t.o, t.g) == (g.s, g.o, g.g)))
                .count()
                .min(truth.len());
        }
        let n = samples.max(1) as f64;
        Ok(crate::vector::config::VectorRecall {
            k,
            samples,
            ef: used_ef,
            recall: hits as f64 / (n * k.min(rows) as f64),
            hnsw_ms: ann_ms / n,
            exact_ms: exact_ms / n,
        })
    }

    /// Test hook: hold (or release) background builds of vector indexes before they
    /// publish their result.
    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub fn pause_vector_builds(&self, on: bool) {
        self.vector.paused.store(on, Ordering::SeqCst);
    }

    /// Test hook: hold (or release) the background insertion of new rows into the
    /// graphs. While held, searches score the rows that commits added exactly.
    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub fn pause_vector_catch_up(&self, on: bool) {
        self.vector.catch_up_paused.store(on, Ordering::SeqCst);
        if !on {
            self.vector.kick.notify_one();
        }
    }

    /// Wait until the graphs of every ready index hold the rows of the current snapshot
    /// that they can hold (the overlay's `pending` count is 0) or stopped at the vector
    /// memory budget, or `timeout` passes. Returns whether they do.
    pub fn wait_vector_catch_up(&self, timeout: std::time::Duration) -> bool {
        let end = std::time::Instant::now() + timeout;
        loop {
            let snap = self.snapshot();
            let names: Vec<String> = self.vector.indexes.read().keys().cloned().collect();
            let done = names.iter().all(|n| {
                snap.generation.vectors.built(n).is_none_or(|b| {
                    crate::vector::live::overlay_split(&snap, &b).1 == 0
                        || crate::vector::live::at_budget(&snap, &b)
                })
            });
            if done {
                return true;
            }
            if std::time::Instant::now() >= end {
                return false;
            }
            self.vector.kick.notify_one();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Test hook: build the HNSW graphs of later builds one node at a time. A parallel
    /// build's graph depends on the order in which its threads insert nodes, and so on
    /// the machine's load; a sequential one is the same every time.
    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub fn sequential_vector_builds(&self, on: bool) {
        self.vector.sequential.store(on, Ordering::SeqCst);
    }

    fn entry_status(&self, e: &IndexEntry, snap: &Snapshot) -> VectorIndexStatus {
        let built = snap.generation.vectors.built(&e.name);
        let info = e.info.lock();
        let c = &e.config;
        let pred = snap.lookup_iri(&c.predicate).map(|i| i.0);
        let (inserts, deletes) = crate::vector::overlay_counts(snap, pred);
        let (indexed, pending) = built
            .as_ref()
            .map_or((0, 0), |b| crate::vector::live::overlay_split(snap, b));
        let state = if info.state == "ready" && built.as_ref().is_none_or(|b| b.hnsw_pending) {
            "building"
        } else {
            info.state
        };
        VectorIndexStatus {
            name: e.name.clone(),
            predicate: c.predicate.clone(),
            dimension: c.dimension,
            metric: c.metric,
            model: c.model.clone(),
            state: state.into(),
            progress: (state == "building")
                .then(|| f32::from_bits(e.progress.load(Ordering::Relaxed))),
            code: failure_code(state),
            message: info.message.clone(),
            generation: snap.generation.name.clone(),
            rows: built.as_ref().map_or(0, |b| b.segment.rows() as u64),
            overlay: VectorOverlay {
                inserts,
                deletes,
                indexed,
                pending,
                over_budget: pending > 0
                    && built
                        .as_ref()
                        .is_some_and(|b| crate::vector::live::at_budget(snap, b)),
            },
            skipped: built.as_ref().map(|b| b.skipped).unwrap_or_default(),
            memory: VectorMemory {
                segment_bytes: built.as_ref().map_or(0, |b| b.segment.bytes()),
                hnsw_bytes: built.as_ref().map_or(0, |b| {
                    b.graph.as_ref().map_or(0, |g| g.bytes())
                        + b.node_rows.len() as u64 * 4
                        + b.live.read().bytes()
                }),
                residency: if built.as_ref().is_some_and(|b| b.mapped()) {
                    "mmap"
                } else {
                    "heap"
                }
                .into(),
            },
            hnsw: c.hnsw.map(|h| HnswStatus {
                m: h.m,
                ef_construction: h.ef_construction,
                ef_search: h.ef_search,
                nodes: built.as_ref().map_or(0, |b| {
                    b.graph.as_ref().map_or(0, |g| g.nodes as u64) + b.live.read().nodes() as u64
                }),
                layers: built
                    .as_ref()
                    .and_then(|b| b.graph.as_ref())
                    .map_or(0, |g| g.top + 1),
            }),
            exact_threshold: c.exact_threshold,
            files: built.as_ref().filter(|b| b.mapped()).map(|b| VectorFiles {
                bytes: b.file_bytes,
                opened: b.opened,
            }),
            last_build: info.last_build.clone(),
            embedding: self.embedding_status(&e.name),
        }
    }

    fn write_vector_config(&self, file: &VectorConfigFile) -> Result<()> {
        let Some(root) = &self.root else {
            return Ok(());
        };
        let path = root.join(CONFIG_FILE);
        if file.indexes.is_empty() {
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            }
        } else {
            super::write_atomic(
                &path,
                &serde_json::to_vec_pretty(file).expect("serializable"),
            )
        }
    }

    /// At open: read `vector.json` and start a build (from the index files when they fit)
    /// of every configured index.
    pub(super) fn open_vectors(&self) {
        let Some(root) = &self.root else {
            return;
        };
        let file = match std::fs::read(root.join(CONFIG_FILE)) {
            Ok(b) => match serde_json::from_slice::<VectorConfigFile>(&b)
                .map_err(|e| Error::invalid(format!("{CONFIG_FILE}: {e}")))
                .and_then(|f| f.validate().map(|()| f))
            {
                Ok(f) => f,
                Err(e) => {
                    self.index_open_failed(AuxiliaryIndex::Vector, e);
                    return;
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                self.index_open_failed(AuxiliaryIndex::Vector, e.into());
                return;
            }
        };
        let entries: Vec<Arc<IndexEntry>> = file
            .indexes
            .iter()
            .map(|(n, c)| Arc::new(IndexEntry::new(n, c.clone())))
            .collect();
        *self.vector.indexes.write() = entries
            .iter()
            .map(|e| (e.name.clone(), e.clone()))
            .collect();
        let snap = self.snapshot();
        snap.generation.vectors.set_embedder(&self.embed);
        for (n, c) in &file.indexes {
            self.embed_configure(n, Some(c));
        }
        snap.generation
            .vectors
            .set_configured(Arc::new(file.indexes));
        for e in entries {
            self.spawn_vector_build(e, snap.clone(), true, None);
        }
    }

    /// After a generation switch (with the writer lock held): the replaced generation's
    /// files are written no more, and every index is built for the new one, unless the
    /// compaction carried it over already ([`Store::prebuild_vectors`]). A build carries
    /// the previous generation's index over when it can.
    pub(super) fn vectors_switched(&self, prev: &Snapshot) {
        prev.generation.vectors.retire();
        let entries: Vec<Arc<IndexEntry>> = self.vector.indexes.read().values().cloned().collect();
        let snap = self.snapshot();
        let gv = &snap.generation.vectors;
        // a carried index whose configuration was dropped or replaced meanwhile goes
        for name in gv.built_names() {
            let keep = entries
                .iter()
                .find(|e| e.name == name)
                .zip(gv.built(&name))
                .is_some_and(|(e, b)| b.config.build_hash() == e.config.build_hash());
            if !keep {
                gv.remove_built(&name);
                if let Some(dir) = self.vector_dir(&snap) {
                    gv.with_files(|| persist::remove(&dir, Some(&name)));
                }
            }
        }
        if entries.is_empty() {
            return;
        }
        gv.set_configured(Arc::new(self.vector_configs()));
        gv.set_embedder(&self.embed);
        let prev = Arc::new(prev.clone());
        for e in entries {
            if let Some(b) = gv.built(&e.name).filter(|b| !b.hnsw_pending) {
                // carried over before the switch
                let epoch = e.epoch.fetch_add(1, Ordering::SeqCst) + 1;
                e.finish(
                    epoch,
                    "ready",
                    None,
                    Some(VectorBuild {
                        at: crate::commit::rfc3339_ms(crate::commit::now_ms()),
                        ms: b.built_ms,
                        rows: b.segment.rows() as u64,
                        carried: b.carried,
                    }),
                );
                self.vector.kick.notify_one();
                continue;
            }
            let carry = prev.generation.vectors.built(&e.name).map(|old| Carry {
                old,
                snap: prev.clone(),
            });
            self.spawn_vector_build(e, snap.clone(), true, carry);
        }
    }

    /// During a compaction, before the switch: carry every index of `prev`'s generation
    /// over to the new generation, whose base `new` reads, and install the results there,
    /// so searches right after the switch use a graph. `base_seq` is the new generation's
    /// base commit. An index that cannot be carried (no graph yet, one built with other
    /// settings, or one whose nodes changed by more than the carry limit) is built after
    /// the switch instead, so this never runs a full graph build. Runs on the
    /// compaction's thread, without the writer lock.
    pub(super) fn prebuild_vectors(
        &self,
        new: &Snapshot,
        prev: &Arc<Snapshot>,
        base_seq: u64,
        cancel: &(dyn Fn() -> bool + Sync),
    ) {
        let entries: Vec<Arc<IndexEntry>> = self.vector.indexes.read().values().cloned().collect();
        let gv = &new.generation.vectors;
        for e in entries {
            let Some(old) =
                prev.generation.vectors.built(&e.name).filter(|b| {
                    b.graph.is_some() && b.config.build_hash() == e.config.build_hash()
                })
            else {
                continue;
            };
            let superseded = || cancel() || e.retired.load(Ordering::SeqCst);
            let (files, write) = self.vector_files(new, &e.config);
            // `commit.json`, which gives the files' base commit, is written at the switch
            let files = files.map(|(d, mut id)| {
                id.base_seq = base_seq;
                (d, id)
            });
            let ctl = BuildCtl {
                budget: crate::vector::budget(),
                progress: &|_| {},
                cancel: &superseded,
                files,
                load: false,
                write,
                sequential: self.vector.sequential.load(Ordering::SeqCst),
                carry: Some(Carry {
                    old,
                    snap: prev.clone(),
                }),
                carry_only: true,
            };
            let reading = new.without_cache_fill();
            let t0 = std::time::Instant::now();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                build_index(&reading, &e.name, &e.config, &ctl, &|_| {})
            }));
            match r {
                Ok(Ok(Outcome::Ready(b))) if !superseded() => {
                    let rows = b.segment.rows();
                    let carried = b.carried;
                    match gv.install(b) {
                        Ok(()) => {
                            tracing::info!(
                                target: "sparkles::store::vector",
                                "vector index {}: {} rows {} for the new generation in {:?}",
                                e.name,
                                rows,
                                if carried { "carried over" } else { "built" },
                                t0.elapsed()
                            );
                        }
                        Err(m) => {
                            tracing::warn!(
                                target: "sparkles::store::vector",
                                "vector index {}: {m}",
                                e.name
                            );
                        }
                    }
                }
                Ok(Err(err)) => {
                    tracing::warn!(target: "sparkles::store::vector", "vector index {}: carrying it over failed: {err}; it is built after the switch", e.name);
                }
                Err(_) => {
                    tracing::error!(target: "sparkles::store::vector", "vector index {}: carrying it over failed; it is built after the switch", e.name);
                }
                _ => {}
            }
            if cancel() {
                return;
            }
        }
    }

    /// Where `snap`'s generation keeps the files of an index configured as `cfg`, and
    /// what they must match, and whether this store writes them.
    fn vector_files(
        &self,
        snap: &Snapshot,
        cfg: &VectorIndexConfig,
    ) -> (Option<(std::path::PathBuf, Identity)>, bool) {
        let files = if persist::SUPPORTED {
            self.vector_dir(snap).map(|dir| {
                let gdir = snap
                    .generation
                    .linked()
                    .map(|l| l.base_dir().to_path_buf())
                    .or_else(|| snap.generation._base.as_ref().and_then(|b| b.dir.clone()))
                    .or_else(|| snap.generation.dir.clone())
                    .unwrap_or_default();
                (
                    dir,
                    Identity::of(
                        &gdir,
                        snap.generation.meta.quads,
                        snap.generation.meta.terms,
                        snap.generation.meta.derived_hash(cfg.build_hash()),
                    ),
                )
            })
        } else {
            None
        };
        let write = self.opts.vector_files
            && snap.generation.linked().is_none()
            && snap.generation._base.is_none();
        (files, write)
    }

    /// The directory of `snap`'s generation's index files (`None`: an in-memory store).
    fn vector_dir(&self, snap: &Snapshot) -> Option<std::path::PathBuf> {
        let gdir = if let Some(link) = snap.generation.linked() {
            link.base_dir()
        } else if let Some(base) = &snap.generation._base {
            base.dir.as_deref()?
        } else {
            let root = self.root.as_ref()?;
            snap.generation
                .dir
                .as_deref()
                .filter(|d| d.starts_with(root))?
        };
        Some(persist::dir_of(gdir))
    }

    /// Start the store's catch-up thread, once. It runs a pass over the current
    /// snapshot's ready indexes, inserting the rows their graphs lack, then sleeps until
    /// the next commit or a kick. It holds no strong reference to the store between
    /// passes and ends when the store's commit channel closes.
    fn start_vector_catch_up(&self) {
        if self.vector.catch_up.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut commits = self.commits.subscribe();
        let current = Arc::downgrade(&self.current);
        let registry = Arc::downgrade(&self.vector);
        let kick = self.vector.kick.clone();
        let spawned = std::thread::Builder::new()
            .name("vector-catch-up".into())
            .spawn(move || {
                crate::threads::started();
                loop {
                    let (Some(cur), Some(reg)) = (current.upgrade(), registry.upgrade()) else {
                        return;
                    };
                    if !reg.catch_up_paused.load(Ordering::SeqCst) {
                        let snap = cur.load_full();
                        let uid = snap.generation.uid;
                        drop(cur);
                        let names: Vec<String> = reg.indexes.read().keys().cloned().collect();
                        for name in names {
                            let Some(b) = snap.generation.vectors.built(&name) else {
                                continue;
                            };
                            let gv = &snap.generation.vectors;
                            let stop = || {
                                reg.catch_up_paused.load(Ordering::SeqCst)
                                    || current
                                        .upgrade()
                                        .is_none_or(|c| c.load().generation.uid != uid)
                                    || gv.built(&name).is_none_or(|n| !Arc::ptr_eq(&n, &b))
                            };
                            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                crate::vector::live::catch_up(&snap, &b, &stop)
                            }));
                            if r.is_err() {
                                tracing::error!(target: "sparkles::store::vector", "vector index {name}: inserting new rows failed");
                            }
                        }
                    } else {
                        drop(cur);
                    }
                    drop(reg);
                    if !wait_commit_or_kick(&mut commits, &kick) {
                        return;
                    }
                }
            });
        if let Err(e) = spawned {
            self.vector.catch_up.store(false, Ordering::SeqCst);
            tracing::error!(target: "sparkles::store::vector", "cannot start the vector catch-up thread: {e}");
        }
    }

    /// Build index `entry` for `snap`'s generation on a background thread (with `load`,
    /// from its file when it fits, and with `carry`, from the previous generation's build
    /// when few rows changed) and install it, unless it was superseded: by a newer build,
    /// a drop, a generation switch or the store's closing.
    fn spawn_vector_build(
        &self,
        entry: Arc<IndexEntry>,
        snap: Arc<Snapshot>,
        load: bool,
        carry: Option<Carry>,
    ) {
        if entry.config.hnsw.is_some() {
            self.start_vector_catch_up();
        }
        let kick = self.vector.kick.clone();
        let epoch = entry.epoch.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut i = entry.info.lock();
            i.state = "building";
            i.message = None;
        }
        entry.progress.store(0f32.to_bits(), Ordering::Relaxed);
        let (files, write) = self.vector_files(&snap, &entry.config);
        let sequential = self.vector.sequential.load(Ordering::SeqCst);
        let current = Arc::downgrade(&self.current);
        let registry = Arc::downgrade(&self.vector);
        let uid = snap.generation.uid;
        let failed = entry.clone();
        let spawned = std::thread::Builder::new()
            .name("vector-build".into())
            .spawn(move || {
                let superseded = || {
                    entry.retired.load(Ordering::SeqCst)
                        || entry.epoch.load(Ordering::SeqCst) != epoch
                        || current
                            .upgrade()
                            .is_none_or(|c| c.load().generation.uid != uid)
                };
                let progress = |f: f32| entry.progress.store(f.to_bits(), Ordering::Relaxed);
                let ctl = BuildCtl {
                    budget: crate::vector::budget(),
                    progress: &progress,
                    cancel: &superseded,
                    files,
                    load,
                    write,
                    sequential,
                    carry,
                    carry_only: false,
                };
                let gv = &snap.generation.vectors;
                let install_partial = |b: Arc<Built>| {
                    // under the entry's lock, so no older build replaces a newer one
                    let _i = entry.info.lock();
                    if !superseded() {
                        let _ = gv.install(b);
                    }
                };
                let reading = snap.without_cache_fill();
                let t0 = std::time::Instant::now();
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    build_index(&reading, &entry.name, &entry.config, &ctl, &install_partial)
                }));
                drop(reading);
                while registry
                    .upgrade()
                    .is_some_and(|r| r.paused.load(Ordering::SeqCst))
                    && !superseded()
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                match r {
                    Ok(Ok(Outcome::Ready(b))) => {
                        let rows = b.segment.rows() as u64;
                        let carried = b.carried;
                        let installed = {
                            let _i = entry.info.lock();
                            if superseded() {
                                None
                            } else {
                                match gv.install(b) {
                                    Ok(()) => Some(Ok(())),
                                    Err(m) => {
                                        gv.remove_built(&entry.name);
                                        Some(Err(m))
                                    }
                                }
                            }
                        };
                        match installed {
                            Some(Ok(())) => {
                                // the rows committed during the build go into the graph
                                kick.notify_one();
                                tracing::info!(
                                    target: "sparkles::store::vector",
                                    "vector index {}: {rows} rows ready in {:?}",
                                    entry.name,
                                    t0.elapsed()
                                );
                                entry.finish(
                                    epoch,
                                    "ready",
                                    None,
                                    Some(VectorBuild {
                                        at: crate::commit::rfc3339_ms(crate::commit::now_ms()),
                                        ms: t0.elapsed().as_secs_f64() * 1000.0,
                                        rows,
                                        carried,
                                    }),
                                );
                            }
                            Some(Err(m)) => {
                                tracing::warn!(
                                    target: "sparkles::store::vector",
                                    "vector index {}: {m}",
                                    entry.name
                                );
                                entry.finish(epoch, "over-budget", Some(m), None);
                            }
                            None => {
                                entry.done.notify_all();
                            }
                        }
                    }
                    Ok(Ok(Outcome::OverBudget(m))) => {
                        tracing::warn!(target: "sparkles::store::vector", "vector index {}: {m}", entry.name);
                        // searches scan exactly, as without a configuration
                        let _i = entry.info.lock();
                        if !superseded() {
                            gv.remove_built(&entry.name);
                        }
                        drop(_i);
                        entry.finish(epoch, "over-budget", Some(m), None);
                    }
                    Ok(Ok(Outcome::Cancelled)) => {
                        entry.done.notify_all();
                    }
                    Ok(Err(e)) => {
                        tracing::error!(target: "sparkles::store::vector", "vector index {} build failed: {e}", entry.name);
                        entry.finish(epoch, "failed", Some(INDEX_BUILD_FAILED.into()), None);
                    }
                    Err(p) => {
                        let m = p
                            .downcast_ref::<&str>()
                            .map(|s| s.to_string())
                            .or_else(|| p.downcast_ref::<String>().cloned())
                            .unwrap_or_else(|| "panic".into());
                        tracing::error!(target: "sparkles::store::vector", "vector index {} build failed: {m}", entry.name);
                        entry.finish(epoch, "failed", Some(INDEX_BUILD_FAILED.into()), None);
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::error!(target: "sparkles::store::vector", "cannot start the vector index build: {e}");
            failed.finish(epoch, "failed", Some(INDEX_BUILD_FAILED.into()), None);
        }
    }
}

/// Block until a commit is published or `kick` is notified (`false`: the store is gone).
fn wait_commit_or_kick(
    commits: &mut tokio::sync::watch::Receiver<u64>,
    kick: &tokio::sync::Notify,
) -> bool {
    use std::future::Future;
    use std::task::{Context, Poll, Wake};
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Arc::new(Unpark(std::thread::current())).into();
    let mut cx = Context::from_waker(&waker);
    let mut changed = std::pin::pin!(commits.changed());
    let mut notified = std::pin::pin!(kick.notified());
    loop {
        if let Poll::Ready(r) = changed.as_mut().poll(&mut cx) {
            return r.is_ok();
        }
        if notified.as_mut().poll(&mut cx).is_ready() {
            return true;
        }
        std::thread::park();
    }
}

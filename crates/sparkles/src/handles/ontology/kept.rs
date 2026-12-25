//! Immutable classification publications and read-only bounded class relations.
//!
//! The retained estimate is a between-run policy. Old reader Arcs and a publication
//! visible during a new flight can extend peak lifetime beyond that estimate.
use super::classify::{CACHE_MAX_BYTES, CacheEntry, ClassifiedExclusions, ClassifyRequest};
use super::{Ontologies, OntologyRequest, Opened, check};
use crate::dataset::DatasetState;
use crate::error::{Error, Result};
use crate::sparql::QueryOptions;
use crate::store::Snapshot;
use parking_lot::MutexGuard;
use serde::Serialize;
use serde_json::{Value as J, json};
use sha2::{Digest, Sha256};
use sparkles_owl::classify::{Classification, Excluded, Expansion, Gap};
use sparkles_reasoner::inputs::Import;
use std::io::{self, Write};
use std::sync::Arc;
use uuid::Uuid;

/// The exact bound input view, apart from its selected commit and producer policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InputKey {
    pub bound_store_id: Uuid,
    pub family_id: Uuid,
    pub graphs: Vec<String>,
    pub imports: &'static str,
    pub mode: &'static str,
    /// the digest of the import map and vocabulary resources that the imports resolve
    /// through, which can change without a commit, or zero when imports are not read
    #[serde(skip)]
    pub import_targets: u64,
}
impl InputKey {
    pub(super) fn of(h: &Ontologies, req: &OntologyRequest, snap: &Snapshot) -> Self {
        Self {
            bound_store_id: h.ds.store().branch_id(),
            family_id: snap.dataset_id,
            graphs: req
                .graphs()
                .iter()
                .map(|g| g.as_str().to_string())
                .collect(),
            imports: match req.imports {
                sparkles_reasoner::inputs::ImportMode::None => "none",
                sparkles_reasoner::inputs::ImportMode::Dataset => "dataset",
                sparkles_reasoner::inputs::ImportMode::Fetch => "fetch",
            },
            mode: req.mode.as_str(),
            import_targets: match req.imports {
                sparkles_reasoner::inputs::ImportMode::None => 0,
                _ => req.import_targets.digest(),
            },
        }
    }
    fn owned_bytes(&self) -> usize {
        self.graphs
            .capacity()
            .saturating_mul(size_of::<String>())
            .saturating_add(self.graphs.iter().map(String::capacity).sum::<usize>())
    }
}

/// Source data captured with a result, never read from later saturation inputs.
#[derive(Clone, Debug)]
pub(super) struct Provenance {
    pub input: InputKey,
    pub commit: u64,
    pub assertions: bool,
    pub el_only: bool,
    pub partial_requested: bool,
    pub expansion: &'static str,
    pub input_fingerprint: String,
    pub source_fingerprint: String,
    pub resolved: Vec<String>,
    pub requested: usize,
    pub imports: Vec<Import>,
    pub warnings: Vec<String>,
}

struct HashWriter(Sha256);
impl Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn hash_json(hash: &mut HashWriter, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *hash, value)
        .map_err(|e| Error::invalid(format!("classification identity: {e}")))?;
    hash.write_all(b"\n").map_err(Error::Io)
}
fn finish_hash(hash: HashWriter) -> String {
    format!(
        "sha256:{}",
        hash.0
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}
fn start_hash(domain: &[u8]) -> HashWriter {
    let mut h = Sha256::new();
    h.update(domain);
    HashWriter(h)
}
impl Provenance {
    pub(super) fn capture(
        h: &Ontologies,
        req: &OntologyRequest,
        c: &ClassifyRequest,
        o: &Opened,
        opts: &QueryOptions,
    ) -> Result<Self> {
        #[cfg(test)]
        assert!(
            h.ds.state().classify_cache.try_lock().is_some(),
            "source digest must run outside the slot lock"
        );
        check(opts)?;
        let input = InputKey::of(h, req, &o.snapshot);
        let mut hash = start_hash(b"sparkles-classification-input-v1\n");
        hash_json(
            &mut hash,
            &(&input, o.snapshot.commit, c.assertions, c.el_only),
        )?;
        let mut p = Self {
            input,
            commit: o.snapshot.commit,
            assertions: c.assertions,
            el_only: c.el_only,
            partial_requested: c.partial,
            expansion: match c.expansion {
                Expansion::Cautious => "cautious",
                Expansion::Eager => "eager",
            },
            input_fingerprint: finish_hash(hash),
            source_fingerprint: String::new(),
            resolved: o.graphs.iter().map(|g| g.as_str().to_string()).collect(),
            requested: o.requested,
            imports: o.imports.clone(),
            warnings: o.warnings.clone(),
        };
        let mut hash = start_hash(b"sparkles-classification-sources-v1\n");
        for i in 0..p.source_count() {
            check(opts)?;
            hash_json(&mut hash, &p.source_row(i).expect("source ordinal"))?;
        }
        p.source_fingerprint = finish_hash(hash);
        Ok(p)
    }
    pub fn source_count(&self) -> usize {
        self.input
            .graphs
            .len()
            .saturating_add(self.resolved.len())
            .saturating_add(self.imports.len())
            .saturating_add(self.warnings.len())
    }
    /// One canonical JSON row, with sorted object keys. Digest encoding is compact
    /// UTF-8 JSON plus LF for every row, following the v1 domain line.
    pub fn source_row(&self, mut i: usize) -> Option<J> {
        let ordinal = i;
        if let Some(graph) = self.input.graphs.get(i) {
            return Some(json!({"kind":"requestedGraph","ordinal":ordinal,"graph":graph}));
        }
        i = i.checked_sub(self.input.graphs.len())?;
        if let Some(graph) = self.resolved.get(i) {
            return Some(
                json!({"kind":"resolvedGraph","ordinal":ordinal,"graph":graph,"requested":i < self.requested}),
            );
        }
        i = i.checked_sub(self.resolved.len())?;
        if let Some(import) = self.imports.get(i) {
            return Some(
                json!({"kind":"import","ordinal":ordinal,"iri":import.iri,"location":import.location,"graph":import.graph}),
            );
        }
        i = i.checked_sub(self.imports.len())?;
        self.warnings
            .get(i)
            .map(|message| json!({"kind":"warning","ordinal":ordinal,"message":message}))
    }
    pub fn identity(&self, content: &str) -> J {
        json!({"boundStoreId":self.input.bound_store_id,"familyId":self.input.family_id,"commit":self.commit,
            "inputFingerprint":self.input_fingerprint,"contentFingerprint":content,
            "producer":{"assertions":self.assertions,"elOnly":self.el_only,"partialRequested":self.partial_requested,"expansion":self.expansion}})
    }
    fn owned_bytes(&self) -> usize {
        let strings = |v: &Vec<String>| {
            v.capacity()
                .saturating_mul(size_of::<String>())
                .saturating_add(v.iter().map(String::capacity).sum::<usize>())
        };
        size_of::<Self>()
            .saturating_add(self.input.owned_bytes())
            .saturating_add(strings(&self.resolved))
            .saturating_add(strings(&self.warnings))
            .saturating_add(self.imports.capacity().saturating_mul(size_of::<Import>()))
            .saturating_add(
                self.imports
                    .iter()
                    .map(|i| {
                        i.iri
                            .capacity()
                            .saturating_add(i.location.as_ref().map_or(0, String::capacity))
                            .saturating_add(i.graph.as_ref().map_or(0, String::capacity))
                    })
                    .sum::<usize>(),
            )
            .saturating_add(self.input_fingerprint.capacity())
            .saturating_add(self.source_fingerprint.capacity())
    }
}

struct ClassNames<'a>(&'a [sparkles_owl::Class]);
impl Serialize for ClassNames<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter().map(|c| c.as_str()))
    }
}
/// Fingerprint all paged taxonomy content and actual outcome, excluding timings,
/// labels, reuse flags and per-run IDs. No second taxonomy is materialized.
pub(super) fn content_fingerprint(
    cl: &Classification,
    excluded: &[Excluded],
    opts: &QueryOptions,
) -> Result<String> {
    let mut hash = start_hash(b"sparkles-classification-content-v2\n");
    hash_json(
        &mut hash,
        &(
            cl.stats.tier.as_str(),
            cl.consistent,
            consistency(cl),
            cl.complete,
            cl.complete_for_taken,
            ClassNames(&cl.incomplete),
            cl.stats.unmapped,
        ),
    )?;
    for (i, n) in cl.taxonomy.nodes().iter().enumerate() {
        check(opts)?;
        hash_json(
            &mut hash,
            &(i, ClassNames(&n.classes), &n.parents, &n.children),
        )?;
    }
    // A deterministic standard-prefix OFN axiom and typed coverage gap identify each retained exclusion.
    let r = sparkles_owl::ofn::Renderer::new(std::iter::empty::<(String, String)>());
    for e in excluded {
        check(opts)?;
        let ax = sparkles_owl::Axiom::new(e.axiom.clone());
        hash_json(&mut hash, &(r.axiom(&ax), gap_json(&e.gap)))?;
    }
    check(opts)?;
    Ok(finish_hash(hash))
}
pub(super) fn gap_json(gap: &Gap) -> J {
    match gap {
        Gap::Outside { rule, message } => json!({"kind":"omitted","rule":rule,"message":message}),
        Gap::Partial(reason) => json!({"kind":"partiallyUsed","reason":reason}),
    }
}
pub(super) fn consistency(cl: &Classification) -> &'static str {
    match cl.consistency {
        sparkles_owl::classify::Consistency::Consistent => "consistent",
        sparkles_owl::classify::Consistency::Inconsistent => "inconsistent",
        sparkles_owl::classify::Consistency::Unknown => "unknown",
    }
}

pub(super) fn cache_parent(
    pool: &Arc<sparkles_core::sparql::pool::QueryPool>,
) -> sparkles_budget::ParentHandle {
    if pool.domain_stats().retained_capacity > 0 {
        pool.retained_parent()
    } else {
        pool.work_parent()
    }
}

pub(super) mod entailments;
mod hierarchy;
pub(super) mod persist;
pub use hierarchy::{HierarchyGroup, KeptHierarchy};
pub(super) use persist::{LoadOutcome, SlotKey, SnapshotPin};

/// Acquire independent dataset cache credit before returning the caller's credit.
pub(super) fn admit_cached_memory_result(
    opts: &QueryOptions,
    pool: &Arc<sparkles_core::sparql::pool::QueryPool>,
    memory: &mut crate::reasoning::memory::Memory,
) -> Result<()> {
    if opts.grant.is_none()
        && opts.pool.as_ref().is_some_and(|p| Arc::ptr_eq(p, pool))
        && pool.domain_stats().retained_capacity == 0
    {
        return Ok(());
    }
    let mut cached = crate::reasoning::memory::Memory::new(None, Some(cache_parent(pool)));
    cached.grow(memory.bytes())?;
    *memory = cached;
    Ok(())
}

/// Acquire independent dataset cache credit before returning the caller's credit.
pub(super) fn admit_cached_memory(
    opts: &QueryOptions,
    pool: &Arc<sparkles_core::sparql::pool::QueryPool>,
    memory: &mut crate::reasoning::memory::Memory,
) -> bool {
    admit_cached_memory_result(opts, pool, memory).is_ok()
}

/// One immutable computation, published only when the retained policy permits it.
pub(super) struct KeptClassification {
    pub id: Uuid,
    pub source: Arc<Provenance>,
    pub(super) pin: SnapshotPin,
    pub classification: Arc<Classification>,
    pub excluded: Arc<ClassifiedExclusions>,
    pub content_fingerprint: String,
    /// the property hierarchies and individual types of the same run (item 1380)
    pub entailments: entailments::KeptEntailments,
    pub(super) auxiliary_bytes: usize,
    /// Pool reservation for `auxiliary_bytes` (provenance, exclusions, incomplete list, etc.).
    memory: Option<crate::reasoning::memory::Memory>,
    /// Dedicated pool reservation for `classification.taxonomy` when its shared
    /// `Arc<TaxonomyData>` does not yet carry a storage lease.
    taxonomy_memory: Option<crate::reasoning::memory::Memory>,
    _lease: Option<Arc<sparkles_budget::MemoryLease>>,
}
impl KeptClassification {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn capture(
        h: &Ontologies,
        req: &OntologyRequest,
        c: &ClassifyRequest,
        o: &Opened,
        answer: (Classification, Vec<Excluded>),
        entailments: entailments::KeptEntailments,
        opts: &QueryOptions,
        working: &super::classify::Working,
    ) -> Result<Self> {
        let (classification, excluded) = answer;
        let taxonomy_bytes = classification.stats.taxonomy_memory;
        let excluded_bytes = sparkles_owl::classify::excluded_copy_bytes(&excluded);
        // Admit the source strings and the source rows written during hashing.
        working
            .lock()
            .grow((1024 + o.source_bytes().saturating_mul(4)) as u64)?;
        let controls = super::classify::result_options(
            opts,
            !super::classify::acknowledged_stop(&classification),
        );
        let opts = &controls;
        let source = Arc::new(Provenance::capture(h, req, c, o, opts)?);
        let pin = SnapshotPin::of(&o.snapshot);
        let content_fingerprint = content_fingerprint(&classification, &excluded, opts)?;
        let auxiliary_bytes = size_of::<Self>()
            .saturating_add(source.owned_bytes())
            .saturating_add(pin.owned_bytes())
            .saturating_add(excluded_bytes)
            .saturating_add(classification.incomplete_bytes())
            .saturating_add(super::classify::unmapped_bytes(&classification.unmapped))
            .saturating_add(content_fingerprint.capacity())
            .saturating_add(entailments.bytes());
        let already_leased = classification.taxonomy.has_shared_memory();
        let taxonomy_memory = if already_leased {
            None
        } else {
            Some(working.lock().split(taxonomy_bytes as u64)?)
        };
        let memory = working.lock().split(auxiliary_bytes as u64)?;
        Ok(Self {
            id: Uuid::new_v4(),
            source,
            pin,
            classification: Arc::new(classification),
            excluded: Arc::new(ClassifiedExclusions::new(excluded)),
            content_fingerprint,
            entailments,
            auxiliary_bytes,
            memory: Some(memory),
            taxonomy_memory,
            _lease: None,
        })
    }

    pub(super) fn admit_retention_result(
        &mut self,
        opts: &QueryOptions,
        pool: Option<&Arc<sparkles_core::sparql::pool::QueryPool>>,
    ) -> Result<()> {
        if let Some(pool) = pool {
            let needs_transfer = !(opts.grant.is_none()
                && opts.pool.as_ref().is_some_and(|p| Arc::ptr_eq(p, pool))
                && pool.domain_stats().retained_capacity == 0);
            if needs_transfer {
                let aux_bytes = self.memory.as_ref().expect("unpublished memory").bytes();
                let mut new_aux =
                    crate::reasoning::memory::Memory::new(None, Some(cache_parent(pool)));
                new_aux.grow(aux_bytes)?;
                let new_tax = if let Some(tax_mem) = self.taxonomy_memory.as_ref() {
                    let mut m =
                        crate::reasoning::memory::Memory::new(None, Some(cache_parent(pool)));
                    m.grow(tax_mem.bytes())?;
                    Some(m)
                } else {
                    None
                };
                self.memory = Some(new_aux);
                if let Some(m) = new_tax {
                    self.taxonomy_memory = Some(m);
                }
            }
        }
        Ok(())
    }

    pub(super) fn admit_retention(
        &mut self,
        opts: &QueryOptions,
        pool: Option<&Arc<sparkles_core::sparql::pool::QueryPool>>,
    ) -> bool {
        self.admit_retention_result(opts, pool).is_ok()
    }

    /// Release any caller-owned memory lease before sealing into an unpooled dataset cache.
    pub(super) fn clear_memory(&mut self) {
        self.memory = None;
        self.taxonomy_memory = None;
    }

    /// Whether this publication's pinned snapshot invariants (`quad_count` and `dvocab_len`
    /// floor) are consistent with `snap` when both refer to the same commit.
    pub(super) fn matches_snapshot(&self, snap: &Snapshot) -> bool {
        self.pin.quad_count == snap.len()
            && (self.pin.generation != snap.generation.name
                || snap.dvocab_len >= self.pin.dvocab_len)
    }

    pub(super) fn seal(mut self) -> Arc<Self> {
        let aux_lease = self
            .memory
            .take()
            .and_then(|memory| memory.into_lease())
            .map(Arc::new);
        let tax_lease = self
            .taxonomy_memory
            .take()
            .and_then(|memory| memory.into_lease())
            .map(Arc::new);
        let taxonomy = &mut Arc::get_mut(&mut self.classification)
            .expect("unpublished classification")
            .taxonomy;
        if let Some(lease) = tax_lease {
            taxonomy.keep_shared_memory(lease);
        }
        taxonomy.keep_memory(aux_lease.clone());
        Arc::get_mut(&mut self.excluded)
            .expect("unpublished exclusions")
            .memory = aux_lease.clone();
        self._lease = aux_lease;
        Arc::new(self)
    }

    pub fn identity(&self) -> J {
        self.source.identity(&self.content_fingerprint)
    }
}
#[derive(Clone)]
pub(super) struct Active {
    pub token: Uuid,
    pub key: InputKey,
    pub assertions: bool,
    pub el_only: bool,
    pub commit: u64,
    pub kind: &'static str,
    retained_bytes: usize,
}
/// On-disk reload state of one kept classification slot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum DiskState {
    /// Persisted disk file has not been inspected yet.
    #[default]
    Unchecked,
    /// No persisted file exists (absent or in-memory store).
    Absent,
    /// The persisted file was read and is corrupt. A read that can do without a result
    /// treats it as absent and does not read it again.
    Corrupt,
    /// Checked against the named generation and found pinned to another generation.
    MismatchedGen(String),
    /// Loaded from disk or populated by a live classification in this process.
    Loaded,
}

/// One `(assertions, el_only)` slot of the dataset's kept cache.
#[derive(Default)]
pub(super) struct KeptSlot {
    pub(super) entry: Option<CacheEntry>,
    pub(super) publication: Option<Arc<KeptClassification>>,
    pub(super) active: Option<Arc<Active>>,
    pub(super) disk_state: DiskState,
    last_used: u64,
}
type EvictedSlots = Vec<(CacheEntry, Option<Arc<KeptClassification>>)>;

/// The cache owns separate slots for each `(assertions, el_only)` mode so they never
/// clobber or mis-serve each other, while total retained bytes stay within [`retention_cap`].
#[derive(Default)]
pub(crate) struct KeptCache {
    slots: [KeptSlot; 4],
    clock: u64,
}
impl KeptCache {
    pub(super) fn slot_for(&self, key: SlotKey) -> &KeptSlot {
        &self.slots[key.index()]
    }
    pub(super) fn slot_for_mut(&mut self, key: SlotKey) -> &mut KeptSlot {
        &mut self.slots[key.index()]
    }
    pub(super) fn slot(&self, assertions: bool, el_only: bool) -> &KeptSlot {
        self.slot_for(SlotKey::new(assertions, el_only))
    }
    pub(super) fn slot_mut(&mut self, assertions: bool, el_only: bool) -> &mut KeptSlot {
        self.slot_for_mut(SlotKey::new(assertions, el_only))
    }
    pub(super) fn touch(&mut self, assertions: bool, el_only: bool) {
        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;
        self.slot_mut(assertions, el_only).last_used = tick;
    }

    /// Evict the least recently used other slots until the incoming entry fits.
    fn evict_others_for_cap(
        &mut self,
        keep_idx: usize,
        incoming_bytes: usize,
    ) -> Result<EvictedSlots> {
        let cap = retention_cap();
        let mut other_total = 0usize;
        let mut required = incoming_bytes;
        for (i, slot) in self.slots.iter().enumerate() {
            if i != keep_idx {
                if let Some(active) = &slot.active {
                    required = required.saturating_add(active.retained_bytes);
                }
                if let Some(entry) = &slot.entry {
                    other_total = other_total.saturating_add(entry.retained_bytes);
                }
            }
        }
        // A concurrent classifying request may need to restore its borrowed entry.
        if required > cap {
            return Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Memory,
                limit: cap as u64,
                requested: required as u64,
            }));
        }
        let mut evicted = Vec::new();
        if required.saturating_add(other_total) <= cap {
            return Ok(evicted);
        }
        let mut others = [0, 1, 2, 3];
        others.sort_by_key(|&i| self.slots[i].last_used);
        for i in others {
            if i == keep_idx || required.saturating_add(other_total) <= cap {
                continue;
            }
            let slot = &mut self.slots[i];
            if let Some(entry) = slot.entry.take() {
                other_total = other_total.saturating_sub(entry.retained_bytes);
                let publication = slot.publication.take();
                slot.disk_state = DiskState::Unchecked;
                evicted.push((entry, publication));
            }
        }
        Ok(evicted)
    }
}

pub(super) struct KeptFlight<'a> {
    state: &'a DatasetState,
    assertions: bool,
    el_only: bool,
    entry: Option<CacheEntry>,
    /// Prior entry and publication from an incompatible key in the same slot, held aside
    /// until this flight mutates or finishes so a pre-mutation refusal restores the proven
    /// slot intact while preserving any concurrent read's LRU touch.
    prior: Option<(CacheEntry, Option<Arc<KeptClassification>>)>,
    token: Uuid,
    finalized: bool,
    _flight: MutexGuard<'a, ()>,
}
impl<'a> KeptFlight<'a> {
    pub fn begin(
        state: &'a DatasetState,
        flight: MutexGuard<'a, ()>,
        key: InputKey,
        assertions: bool,
        el_only: bool,
        commit: u64,
        kind: &'static str,
    ) -> Self {
        let token = Uuid::new_v4();
        let mut active = Active {
            token,
            key: key.clone(),
            assertions,
            el_only,
            commit,
            kind,
            retained_bytes: 0,
        };
        let (entry, prior) = {
            let mut cache = state.classify_cache.lock();
            let slot = cache.slot_mut(assertions, el_only);
            let existing = slot.entry.take();
            let same = existing.as_ref().is_some_and(|e| {
                e.key == key && e.assertions == assertions && e.el_only == el_only
            });
            active.retained_bytes = existing.as_ref().map_or(0, |e| e.retained_bytes);
            slot.active = Some(Arc::new(active));
            if same {
                (existing.expect("same implies existing"), None)
            } else {
                let prior = existing.map(|e| (e, slot.publication.clone()));
                (CacheEntry::new(key, assertions, el_only), prior)
            }
        };
        let mut entry = entry;
        entry.mutated = false;
        Self {
            state,
            assertions,
            el_only,
            entry: Some(entry),
            prior,
            token,
            finalized: false,
            _flight: flight,
        }
    }
    pub fn entry(&mut self) -> &mut CacheEntry {
        self.entry.as_mut().expect("owned flight")
    }
    /// Commit to mutating or replacing the slot: release any incompatible prior entry
    /// and its published slot pointer outside the cache lock before saturation runs so
    /// its retained pool credit is available to the replacement. Then release the
    /// slot's reservation for those bytes so other slots can reload.
    pub fn begin_mutation(&mut self) {
        self.entry().mutated = true;
        if let Some((prior_entry, prior_pub)) = self.prior.take() {
            let detached_pub = {
                let mut cache = self.state.classify_cache.lock();
                let slot = cache.slot_mut(self.assertions, self.el_only);
                if prior_pub
                    .as_ref()
                    .is_some_and(|p| slot.publication.as_ref().is_some_and(|cur| cur.id == p.id))
                {
                    slot.publication.take()
                } else {
                    None
                }
            };
            drop((prior_entry, prior_pub, detached_pub));
            let mut cache = self.state.classify_cache.lock();
            let slot = cache.slot_mut(self.assertions, self.el_only);
            let active = slot.active.as_mut().expect("owned flight");
            assert_eq!(active.token, self.token);
            Arc::make_mut(active).retained_bytes = 0;
        }
    }
    pub fn finish(mut self, keep: bool, head: Option<sparkles_core::store::PublishedWriter>) {
        let entry = if keep { self.entry.take() } else { None };
        let publication = entry.as_ref().and_then(|e| e.result.clone());
        let prior = self.prior.take();
        let this_idx = SlotKey::new(self.assertions, self.el_only).index();
        let retired = {
            let mut cache = self.state.classify_cache.lock();
            let evicted = entry.as_ref().map_or_else(Vec::new, |kept| {
                cache
                    .evict_others_for_cap(this_idx, kept.retained_bytes)
                    .expect("the only active flight has already admitted its retained size")
            });
            cache.clock = cache.clock.wrapping_add(1);
            let tick = cache.clock;
            let slot = &mut cache.slots[this_idx];
            assert!(slot.active.as_ref().is_some_and(|a| a.token == self.token));
            let old_entry = std::mem::replace(&mut slot.entry, entry);
            let old_result = std::mem::replace(&mut slot.publication, publication);
            let old_active = slot.active.take();
            if slot.publication.is_some() {
                slot.disk_state = DiskState::Loaded;
            } else if matches!(slot.disk_state, DiskState::Loaded) {
                slot.disk_state = DiskState::Unchecked;
            }
            if slot.entry.is_some() || slot.publication.is_some() {
                slot.last_used = tick;
            }
            (old_entry, old_result, old_active, evicted)
        };
        self.finalized = true;
        drop(head);
        drop((retired, prior, self.entry.take()));
    }
    /// Finalize a failed flight. When `preserve` is true (pre-mutation refusal), restore
    /// the prior proven slot (including an incompatible key's entry and publication) while
    /// preserving the slot's live recency tick from any concurrent read of the still-visible
    /// publication; otherwise discard the slot conservatively.
    pub fn finish_err(mut self, preserve: bool) {
        if !preserve {
            self.finish(false, None);
            return;
        }
        let (restored_entry, restored_pub, unused) =
            if let Some((prior_entry, prior_pub)) = self.prior.take() {
                (Some(prior_entry), prior_pub, self.entry.take())
            } else {
                let entry = self.entry.take();
                let publication = entry.as_ref().and_then(|e| e.result.clone());
                (entry, publication, None)
            };
        let retired = {
            let mut cache = self.state.classify_cache.lock();
            let slot = cache.slot_mut(self.assertions, self.el_only);
            assert!(slot.active.as_ref().is_some_and(|a| a.token == self.token));
            let old_entry = std::mem::replace(&mut slot.entry, restored_entry);
            let old_result = std::mem::replace(&mut slot.publication, restored_pub);
            let old_active = slot.active.take();
            (old_entry, old_result, old_active)
        };
        self.finalized = true;
        drop((retired, unused));
    }
}
impl Drop for KeptFlight<'_> {
    fn drop(&mut self) {
        if self.finalized {
            return;
        }
        let retired = {
            let mut cache = self.state.classify_cache.lock();
            let slot = cache.slot_mut(self.assertions, self.el_only);
            if slot.active.as_ref().is_some_and(|a| a.token == self.token) {
                let entry = slot.entry.take();
                let publication = slot.publication.take();
                let active = slot.active.take();
                if matches!(slot.disk_state, DiskState::Loaded) {
                    slot.disk_state = DiskState::Unchecked;
                }
                (entry, publication, active)
            } else {
                (None, None, None)
            }
        };
        drop(retired);
        // The taken entries are dropped before the field's flight guard is released.
        drop((self.entry.take(), self.prior.take()));
    }
}

pub(super) fn entry_aux_bytes(e: &CacheEntry) -> usize {
    size_of::<CacheEntry>()
        .saturating_add(e.key.owned_bytes())
        .saturating_add(e.assertions_bytes())
        .saturating_add(e.extra_bytes())
}
pub(super) fn classification_retained_bytes(e: &CacheEntry, p: &KeptClassification) -> usize {
    p.classification
        .stats
        .memory
        .saturating_sub(p.classification.incomplete_bytes())
        .saturating_add(entry_aux_bytes(e))
        .saturating_add(p.auxiliary_bytes)
}
pub(super) fn dl_retained_bytes(e: &CacheEntry, saturation: usize) -> usize {
    saturation
        .saturating_add(entry_aux_bytes(e))
        .saturating_add(e.taxonomy_memory())
        .saturating_add(e.result.as_ref().map_or(0, |p| p.auxiliary_bytes))
}
#[cfg(test)]
thread_local! { static TEST_RETENTION_CAP: std::cell::Cell<usize> = const { std::cell::Cell::new(CACHE_MAX_BYTES) }; }
pub(super) fn retention_cap() -> usize {
    #[cfg(test)]
    {
        TEST_RETENTION_CAP.with(|c| c.get())
    }
    #[cfg(not(test))]
    {
        CACHE_MAX_BYTES
    }
}
pub(super) fn retain_dl(e: &mut CacheEntry, saturation: usize) -> bool {
    if dl_retained_bytes(e, saturation) > retention_cap() {
        e.drop_taxonomy();
    }
    let bytes = dl_retained_bytes(e, saturation);
    let keep = bytes <= retention_cap();
    if keep {
        e.retained_bytes = bytes;
    }
    keep
}

/// Bounded portions of an immutable kept result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    #[default]
    Status,
    Parents,
    Children,
    Roots,
    Equivalents,
    Sources,
    Excluded,
    /// the roots of the kept object property hierarchy (item 1380)
    #[serde(rename = "objectRoots")]
    ObjectRoots,
    /// the direct superproperties of the object property `about`
    #[serde(rename = "objectParents")]
    ObjectParents,
    /// the direct subproperties of the object property `about`
    #[serde(rename = "objectChildren")]
    ObjectChildren,
    /// the object properties equivalent to `about`
    #[serde(rename = "objectEquivalents")]
    ObjectEquivalents,
    #[serde(rename = "dataRoots")]
    DataRoots,
    #[serde(rename = "dataParents")]
    DataParents,
    #[serde(rename = "dataChildren")]
    DataChildren,
    #[serde(rename = "dataEquivalents")]
    DataEquivalents,
    /// Classes with direct members in the assertion-inclusive result.
    #[serde(rename = "typeRoots")]
    TypeRoots,
    /// Direct named types of the named individual `about`.
    Types,
    /// the named individuals whose direct types include the class `about`
    Members,
}

impl Part {
    /// Whether the part reads a property hierarchy, and then whether the object one.
    fn property(self) -> Option<bool> {
        match self {
            Part::ObjectRoots
            | Part::ObjectParents
            | Part::ObjectChildren
            | Part::ObjectEquivalents => Some(true),
            Part::DataRoots | Part::DataParents | Part::DataChildren | Part::DataEquivalents => {
                Some(false)
            }
            _ => None,
        }
    }
    /// The entailments a part reads: `Some(Some(object))` for a property hierarchy,
    /// `Some(None)` for the individual types, and `None` for a class part.
    fn entailment(self) -> Option<Option<bool>> {
        match self {
            Part::TypeRoots | Part::Types | Part::Members => Some(None),
            p => p.property().map(Some),
        }
    }
    /// Whether `about` names a class: for the class parts and `members`.
    fn names_a_class(self) -> bool {
        self.property().is_none() && self != Part::Types
    }
    /// Whether the part pages the relatives of the entity `about`.
    fn needs_about(self) -> bool {
        matches!(
            self,
            Part::Parents
                | Part::Children
                | Part::Equivalents
                | Part::ObjectParents
                | Part::ObjectChildren
                | Part::ObjectEquivalents
                | Part::DataParents
                | Part::DataChildren
                | Part::DataEquivalents
                | Part::Types
                | Part::Members
        )
    }
}
#[derive(Clone, Debug)]
pub struct KeptQuery {
    pub part: Part,
    pub about: Option<String>,
    pub offset: usize,
    pub limit: usize,
    pub result_id: Option<Uuid>,
    pub languages: Vec<String>,
    /// Read the kept classification with assertions instead of the terminology-only classification.
    pub assertions: bool,
    /// Read the kept EL-only classification instead of the default classification.
    pub el_only: bool,
}
impl Default for KeptQuery {
    fn default() -> Self {
        Self {
            part: Part::Status,
            about: None,
            offset: 0,
            limit: 100,
            result_id: None,
            languages: Vec::new(),
            assertions: false,
            el_only: false,
        }
    }
}
impl KeptQuery {
    pub fn validate(&self, req: &OntologyRequest) -> Result<()> {
        self.validate_for(req, false)
    }
    /// [`validate`](Self::validate), where `pinned` says that the handle answers at a
    /// pinned snapshot, which names the commit of a continuation as `at=commit:N` does.
    pub(super) fn validate_for(&self, req: &OntologyRequest, pinned: bool) -> Result<()> {
        req.validate()?;
        if req.inferences {
            return Err(Error::invalid(
                "a kept classification reads asserted inputs, not inferences",
            ));
        }
        if !(1..=1000).contains(&self.limit) {
            return Err(Error::invalid("limit must be from 1 to 1000"));
        }
        if let Some(iri) = &self.about {
            oxrdf::NamedNode::new(iri)
                .map_err(|_| Error::invalid("about must be an absolute named IRI"))?;
        }
        if self.part.needs_about() && self.about.is_none() {
            return Err(Error::invalid(
                "parents/children/equivalents, their property forms, types and members require about",
            ));
        }
        if matches!(
            self.part,
            Part::Sources
                | Part::Excluded
                | Part::Roots
                | Part::ObjectRoots
                | Part::DataRoots
                | Part::TypeRoots
        ) && self.about.is_some()
        {
            return Err(Error::invalid("sources/excluded/roots do not take about"));
        }
        if matches!(self.part, Part::TypeRoots | Part::Types | Part::Members) && !self.assertions {
            return Err(Error::invalid(
                "types and members read a classification with assertions: add assertions=true",
            ));
        }
        if self.part == Part::Status && self.offset != 0 {
            return Err(Error::invalid("status has no offset"));
        }
        continuation(self.offset, self.result_id, req, pinned)
    }
}
/// A nonzero offset continues one immutable result at one exact commit.
fn continuation(
    offset: usize,
    result_id: Option<Uuid>,
    req: &OntologyRequest,
    pinned: bool,
) -> Result<()> {
    if offset != 0
        && (result_id.is_none()
            || !(pinned || matches!(req.at, Some(crate::history::At::Commit(_)))))
    {
        return Err(Error::invalid(
            "a continuation requires resultId and at=commit:N",
        ));
    }
    Ok(())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Available,
    Running,
    Mismatch,
    Unavailable,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCounts {
    pub requested_graphs: usize,
    pub resolved_graphs: usize,
    pub imports: usize,
    pub warnings: usize,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultMetadata {
    pub result_id: Uuid,
    pub classified_commit: u64,
    pub bound_store_id: Uuid,
    pub family_id: Uuid,
    pub input_fingerprint: String,
    pub source_fingerprint: String,
    pub content_fingerprint: String,
    pub imports: &'static str,
    pub mode: &'static str,
    pub assertions: bool,
    pub el_only: bool,
    pub partial_requested: bool,
    pub expansion: &'static str,
    pub source_counts: SourceCounts,
    pub capabilities: Vec<&'static str>,
    pub justifications: &'static str,
    /// what the result keeps of the entailments beyond the class taxonomy (item 1380)
    pub entailments: EntailmentsMetadata,
}
/// What a kept result says of its property hierarchies and individual types.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntailmentsMetadata {
    pub object_properties: &'static str,
    pub data_properties: &'static str,
    pub individuals: &'static str,
    /// how the property hierarchies were derived: the classifier's role closure,
    /// including chain inclusions derived from reflexivity
    pub property_basis: &'static str,
    pub object_property_count: usize,
    pub data_property_count: usize,
    pub individual_count: usize,
}
impl KeptClassification {
    pub fn metadata(&self) -> ResultMetadata {
        let p = &self.source;
        ResultMetadata {
            result_id: self.id,
            classified_commit: p.commit,
            bound_store_id: p.input.bound_store_id,
            family_id: p.input.family_id,
            input_fingerprint: p.input_fingerprint.clone(),
            source_fingerprint: p.source_fingerprint.clone(),
            content_fingerprint: self.content_fingerprint.clone(),
            imports: p.input.imports,
            mode: p.input.mode,
            assertions: p.assertions,
            el_only: p.el_only,
            partial_requested: p.partial_requested,
            expansion: p.expansion,
            source_counts: SourceCounts {
                requested_graphs: p.input.graphs.len(),
                resolved_graphs: p.resolved.len(),
                imports: p.imports.len(),
                warnings: p.warnings.len(),
            },
            capabilities: {
                let mut c = vec![
                    "namedClassDirectParents",
                    "namedClassDirectChildren",
                    "namedClassRoots",
                    "namedClassEquivalents",
                    "namedClassUnsatisfiability",
                ];
                if self.entailments.object.is_some() {
                    c.push("objectPropertyHierarchy");
                }
                if self.entailments.data.is_some() {
                    c.push("dataPropertyHierarchy");
                }
                if self.entailments.individuals.is_some() {
                    c.push("namedIndividualTypes");
                }
                c
            },
            justifications: if self.classification.consistent {
                "partial"
            } else {
                "unavailable"
            },
            entailments: EntailmentsMetadata {
                object_properties: self.entailments.object_kept.as_str(),
                data_properties: self.entailments.data_kept.as_str(),
                individuals: self.entailments.individuals_kept.as_str(),
                property_basis: "roleClosure",
                object_property_count: self
                    .entailments
                    .object
                    .as_ref()
                    .map_or(0, |t| t.names.len()),
                data_property_count: self.entailments.data.as_ref().map_or(0, |t| t.names.len()),
                individual_count: self
                    .entailments
                    .individuals
                    .as_ref()
                    .map_or(0, |i| i.individuals.len()),
            },
        }
    }
    pub fn outcome(&self) -> Outcome {
        let c = &self.classification;
        Outcome {
            tier: c.stats.tier.as_str(),
            partial: !c.complete_for_taken,
            complete: c.complete && self.excluded.is_empty(),
            consistency: consistency(c),
            excluded_count: self.excluded.len(),
            incomplete_count: c.incomplete.len(),
            unmapped_count: c.stats.unmapped,
        }
    }
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub tier: &'static str,
    pub partial: bool,
    pub complete: bool,
    pub consistency: &'static str,
    pub excluded_count: usize,
    pub incomplete_count: usize,
    /// The triples of the input that map to no axiom, each of which leaves the answer
    /// incomplete although no `excluded` entry names it
    pub unmapped_count: usize,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityStatus {
    pub iri: String,
    pub present: bool,
    pub unsatisfiable: Option<bool>,
    pub incomplete: Option<bool>,
    pub representative: Option<String>,
    pub equivalence_count: Option<usize>,
    pub children: Option<usize>,
    pub parents: Option<usize>,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Activity {
    pub kind: &'static str,
    pub commit: u64,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub part: Part,
    pub about: Option<String>,
    pub offset: usize,
    pub limit: usize,
    pub total: usize,
    pub items: Vec<J>,
    pub next_offset: Option<usize>,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeptRead {
    pub commit: u64,
    pub status: Status,
    pub reason: Option<&'static str>,
    pub result: Option<ResultMetadata>,
    pub outcome: Option<Outcome>,
    pub entity: Option<EntityStatus>,
    pub activity: Option<Activity>,
    pub page: Option<Page>,
    pub stale_commit: Option<u64>,
}
/// The refusal of an entailment part that a kept result does not hold (roadmap item
/// 1380): a result reloaded from disk, a capture past its bounds or its memory, or a run
/// without saturated state.
fn entailments_unavailable(part: Part, status: entailments::Kept) -> Error {
    let what = match part.entailment() {
        Some(Some(true)) => "object property hierarchy",
        Some(Some(false)) => "data property hierarchy",
        _ => "individual types",
    };
    let why = match status {
        entailments::Kept::TooLarge => "passed the bounds of a kept result",
        entailments::Kept::NotRequested => "were not classified with the assertions",
        _ => {
            "are not held, because keeping them ran out of the request's memory or time or the result was reloaded from a version 1 file; classify again after the next commit"
        }
    };
    Error::Component(Box::new(crate::error::ComponentError::new(
        "classifier",
        "entailments-unavailable",
        format!("the kept result's {what} {why}"),
    )))
}
fn corrupt_slot(slot: SlotKey) -> Error {
    Error::Corrupt(format!(
        "the persisted kept classification {} is corrupt",
        slot.file_name()
    ))
}
impl KeptRead {
    fn unavailable(commit: u64, reason: &'static str) -> Self {
        Self {
            commit,
            status: Status::Unavailable,
            reason: Some(reason),
            result: None,
            outcome: None,
            entity: None,
            activity: None,
            page: None,
            stale_commit: None,
        }
    }
}
impl Ontologies {
    /// Lazily reload a persisted kept classification for `slot_key` from disk into the
    /// in-memory cache when the slot has not yet been populated or checked for this
    /// generation. Never touches disk for in-memory stores, restricted graph views, or
    /// uncacheable snapshots.
    ///
    /// Propagates [`Error::Unsupported`] (unknown newer format version, leaving the file
    /// untouched), caller stops (`Cancelled` / `Timeout`), and memory budget refusals.
    /// Logs and ignores corrupt or unreadable files as a cache miss without modifying them.
    pub(super) fn ensure_kept_loaded(
        &self,
        snapshot: &Snapshot,
        slot_key: SlotKey,
        expected_input: &InputKey,
        opts: &QueryOptions,
    ) -> Result<()> {
        match self.reload_slot(snapshot, slot_key, expected_input, opts, false) {
            Err(Error::Io(err)) => {
                tracing::warn!(
                    slot = slot_key.file_name(),
                    error = %err,
                    "could not read persisted kept classification"
                );
                Ok(())
            }
            // logged when it was found
            Err(Error::Corrupt(_)) => Ok(()),
            other => other,
        }
    }

    /// [`ensure_kept_loaded`](Self::ensure_kept_loaded) for a caller that must tell a
    /// result that is absent from one that could not be read: it also propagates
    /// [`Error::Io`] and [`Error::Corrupt`], after which a later call reads the file
    /// again, whichever caller found it corrupt.
    pub(super) fn reload_kept(
        &self,
        snapshot: &Snapshot,
        slot_key: SlotKey,
        expected_input: &InputKey,
        opts: &QueryOptions,
    ) -> Result<()> {
        self.reload_slot(snapshot, slot_key, expected_input, opts, true)
    }

    /// Reload a slot, reading a file known to be corrupt again only with `reread`.
    fn reload_slot(
        &self,
        snapshot: &Snapshot,
        slot_key: SlotKey,
        expected_input: &InputKey,
        opts: &QueryOptions,
        reread: bool,
    ) -> Result<()> {
        if opts.graphs.is_some() || !snapshot.cacheable {
            return Ok(());
        }
        let state = self.ds.state();
        let should_check = {
            let mut cache = state.classify_cache.lock();
            let slot = cache.slot_for_mut(slot_key);
            if slot.publication.is_some() || slot.active.is_some() {
                // a classification that is under way has not replaced the corrupt file
                if reread && slot.publication.is_none() && slot.disk_state == DiskState::Corrupt {
                    return Err(corrupt_slot(slot_key));
                }
                false
            } else {
                match &slot.disk_state {
                    DiskState::Absent => false,
                    DiskState::Corrupt => reread,
                    DiskState::MismatchedGen(gen_name) if gen_name == &snapshot.generation.name => {
                        false
                    }
                    DiskState::Unchecked | DiskState::Loaded | DiskState::MismatchedGen(_) => {
                        if self.ds.store().root().is_none() {
                            slot.disk_state = DiskState::Absent;
                            false
                        } else {
                            true
                        }
                    }
                }
            }
        };
        if !should_check {
            return Ok(());
        }
        let Some(root) = self.ds.store().root() else {
            return Ok(());
        };
        // Acquire and drop `classify_reload[slot]` inside `with_deferred_release_wakes` so
        // any pool wake triggered when dropping credit on an error or eviction runs only
        // after the reload mutex is unlocked.
        sparkles_core::sparql::pool::QueryPool::with_deferred_release_wakes(|| {
            let _reload = loop {
                if let Some(g) = state.classify_reload[slot_key.index()]
                    .try_lock_for(std::time::Duration::from_millis(20))
                {
                    break g;
                }
                check(opts)?;
            };
            check(opts)?;
            // Double-check after acquiring the per-slot reload lock.
            {
                let cache = state.classify_cache.lock();
                let slot = cache.slot_for(slot_key);
                if slot.publication.is_some() || slot.active.is_some() {
                    if reread && slot.publication.is_none() && slot.disk_state == DiskState::Corrupt
                    {
                        return Err(corrupt_slot(slot_key));
                    }
                    return Ok(());
                }
                match &slot.disk_state {
                    DiskState::Absent => return Ok(()),
                    DiskState::Corrupt if !reread => return Ok(()),
                    DiskState::MismatchedGen(gen_name) if gen_name == &snapshot.generation.name => {
                        return Ok(());
                    }
                    DiskState::Unchecked
                    | DiskState::Corrupt
                    | DiskState::Loaded
                    | DiskState::MismatchedGen(_) => {}
                }
            }

            let pool = self.ds.pool();
            let head_commit = self.ds.store().snapshot().commit;
            let same_work_only_grant = opts.grant.as_ref().filter(|g| {
                pool.is_some_and(|p| {
                    p.domain_stats().retained_capacity == 0 && Arc::ptr_eq(g.pool(), p)
                })
            });
            match persist::read_slot(persist::ReadSlotRequest {
                root,
                slot: slot_key,
                bound_store_id: self.ds.store().branch_id(),
                snap: snapshot,
                head_commit,
                expected_input,
                opts,
                pool,
            }) {
                Ok(LoadOutcome::NotFound) => {
                    let mut cache = state.classify_cache.lock();
                    let slot = cache.slot_for_mut(slot_key);
                    if slot.publication.is_none() && slot.active.is_none() {
                        slot.disk_state = DiskState::Absent;
                    }
                    Ok(())
                }
                Ok(LoadOutcome::MismatchedPin) => {
                    let mut cache = state.classify_cache.lock();
                    let slot = cache.slot_for_mut(slot_key);
                    if slot.publication.is_none() && slot.active.is_none() {
                        slot.disk_state =
                            DiskState::MismatchedGen(snapshot.generation.name.clone());
                    }
                    Ok(())
                }
                Ok(LoadOutcome::MismatchedScope) => Ok(()),
                Ok(LoadOutcome::Loaded(p)) => {
                    let mut p = *p;
                    check(opts)?;
                    let mut entry = CacheEntry::new(
                        p.source.input.clone(),
                        p.source.assertions,
                        p.source.el_only,
                    );
                    let entry_aux = entry_aux_bytes(&entry);
                    let pub_bytes = p
                        .classification
                        .stats
                        .taxonomy_memory
                        .saturating_add(p.auxiliary_bytes);
                    let total = entry_aux.saturating_add(pub_bytes);
                    if total > retention_cap() {
                        return Err(Error::BudgetExceeded(crate::Budget {
                            kind: crate::BudgetKind::Memory,
                            limit: retention_cap() as u64,
                            requested: total as u64,
                        }));
                    }
                    if let Some(grant) = same_work_only_grant {
                        // `read_slot` already charged `p` through `grant.report_memory_parent()`,
                        // transferring work ownership without double-reserving the pool.
                        entry.admit_retention_bytes_from_grant(grant, entry_aux as u64)?;
                    } else {
                        if opts.grant.is_some() || opts.pool.is_some() {
                            if pool.is_some() {
                                // Acquire independent dataset cache credit before returning caller credit.
                                p.admit_retention_result(opts, pool)?;
                            } else {
                                // Unpooled dataset: decode already enforced the caller's budget;
                                // release the caller lease so the cache never pins a PoolGrant.
                                p.clear_memory();
                            }
                        }
                        entry.admit_retention_bytes_result(pool, entry_aux as u64)?;
                    }
                    entry.retained_bytes = total;
                    let sealed = p.seal();
                    entry.result = Some(sealed.clone());
                    let retired = {
                        let mut cache = state.classify_cache.lock();
                        check(opts)?;
                        let slot_idx = slot_key.index();
                        let slot = cache.slot_for(slot_key);
                        if slot.publication.is_some() || slot.active.is_some() {
                            // A live classification published or started while we read disk.
                            (Some(entry), Some(sealed), Vec::new())
                        } else {
                            let evicted = cache.evict_others_for_cap(slot_idx, total)?;
                            let slot = cache.slot_for_mut(slot_key);
                            let old_entry = slot.entry.replace(entry);
                            let old_pub = slot.publication.replace(sealed);
                            slot.disk_state = DiskState::Loaded;
                            cache.touch(slot_key.assertions, slot_key.el_only);
                            (old_entry, old_pub, evicted)
                        }
                    };
                    drop(retired);
                    Ok(())
                }
                Err(e @ Error::Unsupported(_)) => Err(e),
                Err(e @ (Error::Cancelled | Error::Timeout | Error::BudgetExceeded(_))) => Err(e),
                Err(Error::Corrupt(msg)) => {
                    let known = {
                        let mut cache = state.classify_cache.lock();
                        let slot = cache.slot_for_mut(slot_key);
                        let known = slot.disk_state == DiskState::Corrupt;
                        if slot.publication.is_none() {
                            slot.disk_state = DiskState::Corrupt;
                        }
                        known
                    };
                    if !known {
                        tracing::warn!(
                            slot = slot_key.file_name(),
                            error = %msg,
                            "corrupt persisted kept classification"
                        );
                    }
                    Err(Error::Corrupt(msg))
                }
                Err(other) => Err(other),
            }
        })
    }

    /// Whether the kept classification for `req` at `commit` (reloading from disk if
    /// needed) is available for the assertion mode of the durable run.
    #[doc(hidden)]
    pub fn kept_covers_durable(
        &self,
        req: &OntologyRequest,
        commit: u64,
        assertions: bool,
        el_only: bool,
        opts: &QueryOptions,
    ) -> Result<bool> {
        let mut pinned_req = req.clone();
        if self.ds.store().snapshot().commit != commit {
            pinned_req.at = Some(crate::history::At::Commit(commit));
        }
        let (snapshot, opts) = self.state(&pinned_req, opts)?;
        if snapshot.commit != commit {
            return Ok(false);
        }
        let expected = InputKey::of(self, &pinned_req, &snapshot);
        self.ensure_kept_loaded(
            &snapshot,
            SlotKey::new(assertions, el_only),
            &expected,
            &opts,
        )?;
        let (_, selected) =
            self.kept_select(&pinned_req, &snapshot, &opts, None, assertions, el_only);
        Ok(selected.is_some_and(|p| p.source.commit == commit))
    }

    /// Inspect an existing immutable classification without starting or waiting for
    /// classification, mapping the ontology or admitting algorithm workers.
    pub fn kept_classification(
        &self,
        req: &OntologyRequest,
        query: &KeptQuery,
        opts: &QueryOptions,
    ) -> Result<KeptRead> {
        if req.imports == sparkles_reasoner::inputs::ImportMode::Fetch {
            let mut effective = req.clone();
            effective.imports = sparkles_reasoner::inputs::ImportMode::Dataset;
            query.validate(&effective)?;
            return self.with_fetched(req, opts, |effective, controls, _| {
                self.kept_classification(effective, query, controls)
            });
        }
        query.validate_for(req, self.pinned.is_some())?;
        let (snapshot, opts) = self.state(req, opts)?;
        check(&opts)?;
        let expected = InputKey::of(self, req, &snapshot);
        self.ensure_kept_loaded(
            &snapshot,
            SlotKey::new(query.assertions, query.el_only),
            &expected,
            &opts,
        )?;
        let (mut reply, selected) = self.kept_select(
            req,
            &snapshot,
            &opts,
            query.result_id,
            query.assertions,
            query.el_only,
        );
        let Some(p) = selected else {
            return Ok(reply);
        };
        // the status of a class: a property or an individual part names no class
        if let Some(iri) = &query.about
            && query.part.names_a_class()
        {
            reply.entity = Some(entity_status(&p, iri));
        }
        // an entailment part the result does not hold is refused, not read as empty, so
        // that a continuation of a result reloaded without its entailments says so
        if let Some(kind) = query.part.entailment() {
            let status = p.entailments.status(kind);
            if status != entailments::Kept::Available {
                return Err(entailments_unavailable(query.part, status));
            }
        }
        if query.part != Part::Status {
            reply.page = Some(Self::kept_page(req, query, &snapshot, &p, &opts, None)?);
        }
        check(&opts)?;
        Ok(reply)
    }
    /// The kept result that a read of `req` at `snapshot` selects, with the reply that
    /// describes the selection. Only pointers are cloned under the slot lock, and a
    /// restricted view or a synthetic snapshot never observes the shared slot.
    pub(super) fn kept_select(
        &self,
        req: &OntologyRequest,
        snapshot: &Arc<Snapshot>,
        opts: &QueryOptions,
        result_id: Option<Uuid>,
        assertions: bool,
        el_only: bool,
    ) -> (KeptRead, Option<Arc<KeptClassification>>) {
        let mut reply = KeptRead::unavailable(snapshot.commit, "notKept");
        if opts.graphs.is_some() || !snapshot.cacheable {
            reply.reason = Some("unsupportedScope");
            return (reply, None);
        }
        let key = InputKey::of(self, req, snapshot);
        // Only clone pointers under the slot lock. Keys, names, counts and all
        // fingerprint/estimate work are inspected outside it.
        let (publication, active) = {
            let cache = self.ds.state().classify_cache.lock();
            let slot = cache.slot(assertions, el_only);
            (slot.publication.clone(), slot.active.clone())
        };
        let publication = publication.filter(|p| {
            p.source.input == key
                && p.source.assertions == assertions
                && p.source.el_only == el_only
                && (p.source.commit != snapshot.commit || p.matches_snapshot(snapshot))
        });
        let active = active.filter(|a| {
            a.key == key
                && a.assertions == assertions
                && a.el_only == el_only
                && a.commit == snapshot.commit
        });
        let selected = if let Some(id) = result_id {
            match publication {
                Some(p) if p.id == id && p.source.commit == snapshot.commit => Some(p),
                Some(p) => {
                    reply.status = Status::Mismatch;
                    reply.reason = Some(if p.id == id {
                        "commitMismatch"
                    } else {
                        "resultChanged"
                    });
                    return (reply, None);
                }
                None => return (reply, None),
            }
        } else if let Some(p) = publication
            .as_ref()
            .filter(|p| p.source.commit == snapshot.commit)
        {
            Some(p.clone())
        } else if let Some(a) = active.as_ref() {
            reply.status = Status::Running;
            reply.reason = None;
            reply.activity = Some(Activity {
                kind: a.kind,
                commit: a.commit,
            });
            return (reply, None);
        } else if let Some(p) = publication {
            reply.status = Status::Mismatch;
            reply.reason = Some("commitMismatch");
            reply.stale_commit = Some(p.source.commit);
            return (reply, None);
        } else {
            None
        };
        let Some(p) = selected else {
            return (reply, None);
        };
        {
            let mut cache = self.ds.state().classify_cache.lock();
            if cache
                .slot(assertions, el_only)
                .publication
                .as_ref()
                .is_some_and(|cur| cur.id == p.id)
            {
                cache.touch(assertions, el_only);
            }
        }
        reply.status = Status::Available;
        reply.reason = None;
        reply.result = Some(p.metadata());
        reply.outcome = Some(p.outcome());
        reply.activity = active.map(|a| Activity {
            kind: a.kind,
            commit: a.commit,
        });
        (reply, Some(p))
    }
    /// What the kept classification says about one named class (item 588): its status
    /// and the first pages of its direct parents, direct children and equivalent named
    /// classes, with the selection's exact source and outcome. A miss classifies
    /// nothing and maps nothing, and answers the selection's status with no pages.
    pub fn kept_entity(
        &self,
        req: &OntologyRequest,
        query: &KeptEntityQuery,
        opts: &QueryOptions,
    ) -> Result<KeptEntityRead> {
        if req.imports == sparkles_reasoner::inputs::ImportMode::Fetch {
            let mut effective = req.clone();
            effective.imports = sparkles_reasoner::inputs::ImportMode::Dataset;
            query.validate(&effective)?;
            return self.with_fetched(req, opts, |effective, controls, _| {
                self.kept_entity(effective, query, controls)
            });
        }
        query.validate(req)?;
        let (snapshot, opts) = self.state(req, opts)?;
        self.kept_entity_at(req, &snapshot, query, &opts)
    }
    /// [`kept_entity`](Self::kept_entity) at the snapshot and caller options of an
    /// opened ontology, so that a read of the asserted entity and of its classification
    /// share one commit and one deadline.
    pub fn kept_entity_at_opened(
        &self,
        req: &OntologyRequest,
        o: &Opened,
        query: &KeptEntityQuery,
        opts: &QueryOptions,
    ) -> Result<KeptEntityRead> {
        query.validate(req)?;
        self.check_pinned_opened(o, req)?;
        self.kept_entity_at(req, &o.snapshot, query, opts)
    }
    fn kept_entity_at(
        &self,
        req: &OntologyRequest,
        snapshot: &Arc<Snapshot>,
        query: &KeptEntityQuery,
        opts: &QueryOptions,
    ) -> Result<KeptEntityRead> {
        check(opts)?;
        let expected = InputKey::of(self, req, snapshot);
        self.ensure_kept_loaded(
            snapshot,
            SlotKey::new(query.assertions, query.el_only),
            &expected,
            opts,
        )?;
        let (mut read, selected) = self.kept_select(
            req,
            snapshot,
            opts,
            query.result_id,
            query.assertions,
            query.el_only,
        );
        let mut answer = KeptEntityRead {
            read: KeptRead::unavailable(snapshot.commit, "notKept"),
            parents: None,
            children: None,
            equivalents: None,
        };
        if let Some(p) = selected {
            let status = entity_status(&p, &query.iri);
            if status.present {
                let mut page = KeptQuery {
                    part: Part::Parents,
                    about: Some(query.iri.clone()),
                    offset: 0,
                    limit: query.limit,
                    result_id: Some(p.id),
                    languages: query.languages.clone(),
                    assertions: query.assertions,
                    el_only: query.el_only,
                };
                answer.parents = Some(Self::kept_page(req, &page, snapshot, &p, opts, None)?);
                page.part = Part::Children;
                answer.children = Some(Self::kept_page(req, &page, snapshot, &p, opts, None)?);
                page.part = Part::Equivalents;
                answer.equivalents = Some(Self::kept_page(req, &page, snapshot, &p, opts, None)?);
            }
            read.entity = Some(status);
        }
        answer.read = read;
        check(opts)?;
        Ok(answer)
    }
    /// A page of the axioms that the kept classification infers (item 588): an
    /// `EquivalentClasses` axiom for each group of several equivalent classes and a
    /// `SubClassOf` axiom from the first class of each group to the first class of each
    /// direct parent group, in the order of the taxonomy's groups, as a classification
    /// written with `format=ofn` lists them. The page walks the retained taxonomy and
    /// builds only its own rows, whose estimated bytes it charges to the memory budget.
    /// A miss classifies nothing and maps nothing, and answers no axioms.
    pub fn kept_axioms(
        &self,
        req: &OntologyRequest,
        query: &KeptAxiomQuery,
        opts: &QueryOptions,
    ) -> Result<KeptAxioms> {
        if req.imports == sparkles_reasoner::inputs::ImportMode::Fetch {
            let mut effective = req.clone();
            effective.imports = sparkles_reasoner::inputs::ImportMode::Dataset;
            query.validate(&effective)?;
            return self.with_fetched(req, opts, |effective, controls, _| {
                self.kept_axioms(effective, query, controls)
            });
        }
        query.validate_for(req, self.pinned.is_some())?;
        let (snapshot, opts) = self.state(req, opts)?;
        check(&opts)?;
        let expected = InputKey::of(self, req, &snapshot);
        self.ensure_kept_loaded(
            &snapshot,
            SlotKey::new(query.assertions, query.el_only),
            &expected,
            &opts,
        )?;
        let (read, selected) = self.kept_select(
            req,
            &snapshot,
            &opts,
            query.result_id,
            query.assertions,
            query.el_only,
        );
        let mut answer = KeptAxioms {
            read,
            axioms: None,
            total: None,
            offset: query.offset,
            limit: query.limit,
            next_offset: None,
            _charge: None,
        };
        let Some(p) = selected else {
            return Ok(answer);
        };
        // an absent class reads as `present: false`, not as an empty inference
        if let Some(iri) = &query.about {
            answer.read.entity = Some(entity_status(&p, iri));
        }
        let t = &p.classification.taxonomy;
        let wants =
            |ty: sparkles_owl::AxiomType| query.types.as_ref().is_none_or(|s| s.contains(&ty));
        let (eq, sub) = (
            wants(sparkles_owl::AxiomType::EquivalentClasses),
            wants(sparkles_owl::AxiomType::SubClassOf),
        );
        // the groups whose axioms can mention `about`, in the taxonomy's order
        let about = query.about.as_deref().map(sparkles_owl::Class::new);
        let about_node = about.as_ref().and_then(|c| t.node_of(c));
        // a subclass axiom names only the first class of each group
        let about_is_rep = matches!((&about, about_node), (Some(c), Some(n)) if t.node(n).classes.first() == Some(c));
        let end = query.offset.saturating_add(query.limit);
        let mut total = 0usize;
        let mut items: Vec<sparkles_owl::Axiom> = Vec::new();
        let mut charged = 0u64;
        let charge = Charge::new(&opts);
        let mut work = 0usize;
        // one group's axioms, polling the request's controls inside large groups
        let mut visit = |i: usize| -> Result<()> {
            poll(&opts, &mut work)?;
            let n = t.node(i);
            let own = about_node.is_none_or(|a| a == i);
            if eq && own && n.classes.len() > 1 {
                if total >= query.offset && total < end {
                    let mut bytes = 64u64;
                    for c in &n.classes {
                        poll(&opts, &mut work)?;
                        bytes = bytes.saturating_add(class_bytes(c));
                    }
                    charged += charge.take(bytes)?;
                    let mut members = Vec::with_capacity(n.classes.len());
                    for c in &n.classes {
                        poll(&opts, &mut work)?;
                        members.push(sparkles_owl::ClassExpression::Class(c.clone()));
                    }
                    items.push(sparkles_owl::Axiom::equivalent_classes(members));
                }
                total += 1;
            }
            // node 1 is the bottom group, below every class, with no parents listed
            if !sub || i == 1 {
                return Ok(());
            }
            let Some(rep) = n.classes.first() else {
                return Ok(());
            };
            for &parent in &n.parents {
                poll(&opts, &mut work)?;
                let mentions = about_node.is_none()
                    || (about_is_rep
                        && (i == about_node.unwrap_or(usize::MAX) || Some(parent) == about_node));
                if !mentions {
                    continue;
                }
                let Some(q) = t.node(parent).classes.first() else {
                    continue;
                };
                if total >= query.offset && total < end {
                    charged += charge.take(64 + class_bytes(rep) + class_bytes(q))?;
                    items.push(sparkles_owl::Axiom::sub_class_of(rep.clone(), q.clone()));
                }
                total += 1;
            }
            Ok(())
        };
        match about_node {
            // an absent class is in no axiom
            None if about.is_some() => {}
            // every group, in the taxonomy's order, without copying the node list
            None => {
                for i in 0..t.nodes().len() {
                    visit(i)?;
                }
            }
            // the class's own group, and for a first class the groups of its direct
            // children, which name it as their parent, merged in the taxonomy's order.
            // The children are in ascending node order, so the merge reads them in
            // place, and each visit polls the request's controls.
            Some(n) if about_is_rep => {
                let mut own = Some(n);
                let mut rest = t.node(n).children.iter().copied().peekable();
                loop {
                    let next = match (own, rest.peek().copied()) {
                        (Some(a), Some(b)) if b < a => rest.next(),
                        (Some(_), _) => own.take(),
                        (None, _) => rest.next(),
                    };
                    let Some(i) = next else { break };
                    visit(i)?;
                }
            }
            Some(n) => visit(n)?,
        }
        answer.axioms = Some(items);
        answer.total = Some(total);
        answer.next_offset = (end < total).then_some(end);
        answer._charge = charge.hold(charged);
        check(&opts)?;
        Ok(answer)
    }
    pub(super) fn kept_page(
        req: &OntologyRequest,
        q: &KeptQuery,
        snapshot: &Arc<Snapshot>,
        p: &KeptClassification,
        opts: &QueryOptions,
        prepared: Option<&crate::access::PreparedView>,
    ) -> Result<Page> {
        let mut page = Page {
            part: q.part,
            about: q.about.clone(),
            offset: q.offset,
            limit: q.limit,
            total: 0,
            items: Vec::new(),
            next_offset: None,
        };
        let end = q.offset.saturating_add(q.limit);
        match q.part {
            Part::Status => (),
            Part::Sources => {
                page.total = p.source.source_count();
                for i in q.offset..end.min(page.total) {
                    check(opts)?;
                    #[cfg(test)]
                    diagnostic::visit(diagnostic::Visit::Source);
                    page.items
                        .push(p.source.source_row(i).expect("source ordinal"));
                }
            }
            Part::Excluded => {
                page.total = p.excluded.len();
                let renderer =
                    sparkles_owl::ofn::Renderer::new(std::iter::empty::<(String, String)>());
                for e in p.excluded.iter().skip(q.offset).take(q.limit) {
                    check(opts)?;
                    #[cfg(test)]
                    diagnostic::visit(diagnostic::Visit::Excluded);
                    let ax = sparkles_owl::Axiom::new(e.axiom.clone());
                    page.items.push(json!({"type":ax.axiom_type().name(),"ofn":renderer.axiom(&ax),"axiom":sparkles_owl::json::axiom(&ax),"gap":gap_json(&e.gap)}));
                }
            }
            Part::Roots | Part::Children => {
                let t = &p.classification.taxonomy;
                let top_group = [0usize];
                let relatives = if q.part == Part::Roots {
                    // A nontrivial top-equivalence group is a root of its own.
                    // Otherwise expose its direct children without a redundant
                    // owl:Thing row. Bottom is a separate diagnostic root.
                    Some(if t.top().classes.len() > 1 {
                        top_group.as_slice()
                    } else {
                        t.top().children.as_slice()
                    })
                } else {
                    q.about
                        .as_deref()
                        .and_then(|iri| t.node_of(&sparkles_owl::Class::new(iri)))
                        .map(|node| t.node(node).children.as_slice())
                };
                let bottom =
                    (q.part == Part::Roots && t.bottom().classes.len() > 1).then_some(1usize);
                let relatives = relatives.unwrap_or_default();
                page.total = relatives.len() + usize::from(bottom.is_some());
                let ids: Vec<_> = relatives
                    .iter()
                    .copied()
                    .chain(bottom)
                    .skip(q.offset)
                    .take(q.limit)
                    .collect();
                let mut iris = Vec::with_capacity(ids.len());
                for &id in &ids {
                    check(opts)?;
                    if let Some(class) = t.node(id).classes.first() {
                        iris.push(class.as_str().to_string());
                    }
                }
                let names = Self::kept_names_at(
                    req,
                    snapshot.clone(),
                    &iris,
                    &q.languages,
                    opts.clone(),
                    prepared,
                )?;
                for (id, name) in ids.into_iter().zip(names) {
                    let node = t.node(id);
                    page.items.push(json!({
                        "iri":name.iri,"label":name.label,"labelLang":name.label_lang,
                        "equivalenceCount":node.classes.len(),
                        "children":node.children.len(),"parents":node.parents.len(),
                    }));
                }
            }
            Part::Parents | Part::Equivalents => {
                let about = q.about.as_deref().expect("validated about");
                let t = &p.classification.taxonomy;
                if let Some(node) = t.node_of(&sparkles_owl::Class::new(about)) {
                    let mut iris = Vec::with_capacity(q.limit);
                    let mut counts = Vec::with_capacity(q.limit);
                    if q.part == Part::Parents {
                        // Parent IDs are sorted. Ordinary nodes have canonical IRI
                        // order; TOP is the sole parent when no ordinary parent exists.
                        page.total = t.node(node).parents.len();
                        for &parent in t.node(node).parents.iter().skip(q.offset).take(q.limit) {
                            check(opts)?;
                            #[cfg(test)]
                            diagnostic::visit(diagnostic::Visit::Parent);
                            let n = t.node(parent);
                            if let Some(c) = n.classes.first() {
                                iris.push(c.as_str().to_string());
                                counts.push((n.classes.len(), n.children.len(), n.parents.len()));
                            }
                        }
                    } else {
                        page.total = t.node(node).classes.len().saturating_sub(1);
                        let mut index = 0;
                        for c in ordered_classes(&t.node(node).classes) {
                            check(opts)?;
                            #[cfg(test)]
                            diagnostic::visit(diagnostic::Visit::Equivalent);
                            if c.as_str() == about {
                                continue;
                            }
                            if index >= q.offset && index < end {
                                iris.push(c.as_str().to_string());
                            }
                            index += 1;
                            if index >= end {
                                break;
                            }
                        }
                    }
                    let names = Self::kept_names_at(
                        req,
                        snapshot.clone(),
                        &iris,
                        &q.languages,
                        opts.clone(),
                        prepared,
                    )?;
                    for (i, n) in names.into_iter().enumerate() {
                        let mut name =
                            json!({"iri":n.iri,"label":n.label,"labelLang":n.label_lang});
                        if q.part == Part::Parents {
                            name["equivalenceCount"] = json!(counts[i].0);
                            name["children"] = json!(counts[i].1);
                            name["parents"] = json!(counts[i].2);
                        }
                        page.items.push(name);
                    }
                }
            }
            Part::ObjectRoots
            | Part::ObjectParents
            | Part::ObjectChildren
            | Part::DataRoots
            | Part::DataParents
            | Part::DataChildren => {
                let object = q.part.property().expect("a property part");
                if let Some(t) = p.entailments.properties(object) {
                    let groups: &[u32] = match q.part {
                        Part::ObjectRoots | Part::DataRoots => &t.roots,
                        _ => {
                            let about = q.about.as_deref().expect("validated about");
                            match t.group_of(about) {
                                Some(g)
                                    if matches!(
                                        q.part,
                                        Part::ObjectParents | Part::DataParents
                                    ) =>
                                {
                                    &t.groups[g as usize].parents
                                }
                                Some(g) => &t.groups[g as usize].children,
                                None => &[],
                            }
                        }
                    };
                    page.total = groups.len();
                    let ids: Vec<u32> = groups
                        .iter()
                        .copied()
                        .skip(q.offset)
                        .take(q.limit)
                        .collect();
                    let mut iris = Vec::with_capacity(ids.len());
                    for &g in &ids {
                        check(opts)?;
                        iris.push(t.representative(g).to_string());
                    }
                    let names = Self::kept_names_at(
                        req,
                        snapshot.clone(),
                        &iris,
                        &q.languages,
                        opts.clone(),
                        prepared,
                    )?;
                    for (g, n) in ids.into_iter().zip(names) {
                        let group = &t.groups[g as usize];
                        page.items.push(json!({
                            "iri":n.iri,"label":n.label,"labelLang":n.label_lang,
                            "equivalenceCount":group.properties.len(),
                            "children":group.children.len(),"parents":group.parents.len(),
                            "empty":t.is_empty_property(group.properties[0]),
                        }));
                    }
                }
            }
            Part::ObjectEquivalents | Part::DataEquivalents => {
                let object = q.part.property().expect("a property part");
                let about = q.about.as_deref().expect("validated about");
                if let Some(t) = p.entailments.properties(object)
                    && let Some(g) = t.group_of(about)
                {
                    let others: Vec<&String> = t.groups[g as usize]
                        .properties
                        .iter()
                        .map(|&i| &t.names[i as usize])
                        .filter(|p| p.as_str() != about)
                        .collect();
                    page.total = others.len();
                    let iris: Vec<String> = others
                        .into_iter()
                        .skip(q.offset)
                        .take(q.limit)
                        .cloned()
                        .collect();
                    let names = Self::kept_names_at(
                        req,
                        snapshot.clone(),
                        &iris,
                        &q.languages,
                        opts.clone(),
                        prepared,
                    )?;
                    for n in names {
                        page.items
                            .push(json!({"iri":n.iri,"label":n.label,"labelLang":n.label_lang}));
                    }
                }
            }
            Part::Types => {
                let about = q.about.as_deref().expect("validated about");
                let t = &p.classification.taxonomy;
                if let Some(types) = p
                    .entailments
                    .individuals
                    .as_ref()
                    .and_then(|i| i.types_of(about))
                {
                    page.total = types.len();
                    // a type is named as the taxonomy names its node: a class equivalent
                    // to owl:Thing names the top node
                    let nodes: Vec<usize> = types
                        .iter()
                        .skip(q.offset)
                        .take(q.limit)
                        .map(|&n| n as usize)
                        .collect();
                    let mut iris = Vec::with_capacity(nodes.len());
                    for &n in &nodes {
                        check(opts)?;
                        let class = entailments::type_name(t.node(n)).expect("a named type");
                        iris.push(class.as_str().to_string());
                    }
                    let names = Self::kept_names_at(
                        req,
                        snapshot.clone(),
                        &iris,
                        &q.languages,
                        opts.clone(),
                        prepared,
                    )?;
                    for (n, name) in nodes.into_iter().zip(names) {
                        page.items.push(json!({
                            "iri":name.iri,"label":name.label,"labelLang":name.label_lang,
                            "equivalenceCount":t.node(n).classes.len(),
                        }));
                    }
                }
            }
            Part::TypeRoots => {
                let t = &p.classification.taxonomy;
                let mut iris = Vec::with_capacity(q.limit);
                if let Some(i) = &p.entailments.individuals {
                    let mut previous = None;
                    for &(node, _) in &i.members {
                        check(opts)?;
                        if previous == Some(node) {
                            continue;
                        }
                        previous = Some(node);
                        if (q.offset..end).contains(&page.total) {
                            let class = entailments::type_name(t.node(node as usize))
                                .expect("a named type");
                            iris.push(class.as_str().to_owned());
                        }
                        page.total += 1;
                    }
                }
                for n in Self::kept_names_at(
                    req,
                    snapshot.clone(),
                    &iris,
                    &q.languages,
                    opts.clone(),
                    prepared,
                )? {
                    page.items
                        .push(json!({"iri":n.iri,"label":n.label,"labelLang":n.label_lang}));
                }
            }
            Part::Members => {
                let about = q.about.as_deref().expect("validated about");
                let t = &p.classification.taxonomy;
                // a class reads the members of its taxonomy node, which every class of
                // its equivalence group names
                let node = t.node_of_iri(about);
                if let (Some(i), Some(node)) = (p.entailments.individuals.as_ref(), node) {
                    let members = i.members_of(node);
                    page.total = members.len();
                    let mut iris = Vec::with_capacity(q.limit.min(members.len()));
                    for (_, k) in members.iter().skip(q.offset).take(q.limit) {
                        check(opts)?;
                        iris.push(i.individuals[*k as usize].clone());
                    }
                    let names = Self::kept_names_at(
                        req,
                        snapshot.clone(),
                        &iris,
                        &q.languages,
                        opts.clone(),
                        prepared,
                    )?;
                    for n in names {
                        page.items
                            .push(json!({"iri":n.iri,"label":n.label,"labelLang":n.label_lang}));
                    }
                }
            }
        }
        page.next_offset = (end < page.total).then_some(end);
        check(opts)?;
        Ok(page)
    }
}

/// The status of one named class in a kept result.
fn entity_status(p: &KeptClassification, iri: &str) -> EntityStatus {
    let class = sparkles_owl::Class::new(iri);
    let taxonomy = &p.classification.taxonomy;
    let node = taxonomy.node_of(&class).map(|id| taxonomy.node(id));
    let present = node.is_some();
    EntityStatus {
        iri: iri.to_string(),
        present,
        unsatisfiable: present.then(|| taxonomy.is_unsatisfiable(&class)),
        incomplete: present.then(|| p.classification.incomplete.binary_search(&class).is_ok()),
        representative: node
            .and_then(|node| node.classes.first())
            .map(|class| class.as_str().to_string()),
        equivalence_count: node.map(|node| node.classes.len()),
        children: node.map(|node| node.children.len()),
        parents: node.map(|node| node.parents.len()),
    }
}

/// A read of one named class from the kept classification
/// ([`Ontologies::kept_entity`]).
#[derive(Clone, Debug)]
pub struct KeptEntityQuery {
    /// the absolute IRI of the named class
    pub iri: String,
    /// the most rows of each page, from 1 to 1,000
    pub limit: usize,
    /// the immutable result to read, which a miss refuses instead of switching results
    pub result_id: Option<Uuid>,
    /// the preferred label languages, most preferred first
    pub languages: Vec<String>,
    /// read the kept classification with assertions instead of the terminology-only classification
    pub assertions: bool,
    /// read the kept EL-only classification instead of the default classification
    pub el_only: bool,
}
impl KeptEntityQuery {
    pub fn new(iri: impl Into<String>) -> Self {
        Self {
            iri: iri.into(),
            limit: 100,
            result_id: None,
            languages: Vec::new(),
            assertions: false,
            el_only: false,
        }
    }
    pub fn validate(&self, req: &OntologyRequest) -> Result<()> {
        KeptQuery {
            part: Part::Status,
            about: Some(self.iri.clone()),
            offset: 0,
            limit: self.limit,
            result_id: self.result_id,
            languages: Vec::new(),
            assertions: self.assertions,
            el_only: self.el_only,
        }
        .validate(req)
    }
}
/// What [`Ontologies::kept_entity`] answers: the selection's status, source, outcome
/// and class status in `read`, and the first page of each relation of a present class.
#[derive(Clone, Debug)]
pub struct KeptEntityRead {
    pub read: KeptRead,
    pub parents: Option<Page>,
    pub children: Option<Page>,
    pub equivalents: Option<Page>,
}
/// A listing of the axioms a kept classification infers ([`Ontologies::kept_axioms`]).
#[derive(Clone, Debug)]
pub struct KeptAxiomQuery {
    /// keep only these axiom types, of which `SubClassOf` and `EquivalentClasses` occur
    pub types: Option<std::collections::BTreeSet<sparkles_owl::AxiomType>>,
    /// keep only the axioms that mention this named class
    pub about: Option<String>,
    pub offset: usize,
    /// the most axioms of the page, from 1 to 1,000
    pub limit: usize,
    /// the immutable result to read, required with `at=commit:N` for a nonzero offset
    pub result_id: Option<Uuid>,
    /// read the kept classification with assertions instead of the terminology-only classification
    pub assertions: bool,
    /// read the kept EL-only classification instead of the default classification
    pub el_only: bool,
}
impl Default for KeptAxiomQuery {
    fn default() -> Self {
        Self {
            types: None,
            about: None,
            offset: 0,
            limit: 100,
            result_id: None,
            assertions: false,
            el_only: false,
        }
    }
}
impl KeptAxiomQuery {
    pub fn validate(&self, req: &OntologyRequest) -> Result<()> {
        self.validate_for(req, false)
    }
    fn validate_for(&self, req: &OntologyRequest, pinned: bool) -> Result<()> {
        req.validate()?;
        if req.inferences {
            return Err(Error::invalid(
                "a kept classification reads asserted inputs, not inferences",
            ));
        }
        if !(1..=1000).contains(&self.limit) {
            return Err(Error::invalid("limit must be from 1 to 1000"));
        }
        if let Some(iri) = &self.about {
            oxrdf::NamedNode::new(iri)
                .map_err(|_| Error::invalid("about must be an absolute named IRI"))?;
        }
        continuation(self.offset, self.result_id, req, pinned)
    }
}
/// What [`Ontologies::kept_axioms`] answers. `axioms` and `total` are `None` unless
/// `read.status` is available, so a miss never reads as an empty inference, and
/// `read.entity` gives the status of an `about` class in an available result.
#[derive(Debug)]
pub struct KeptAxioms {
    pub read: KeptRead,
    pub axioms: Option<Vec<sparkles_owl::Axiom>>,
    pub total: Option<usize>,
    pub offset: usize,
    pub limit: usize,
    pub next_offset: Option<usize>,
    /// the page's bytes, charged to the memory pool's grant while the answer lives
    _charge: Option<super::dl_query::Charged>,
}
/// The estimated bytes of one class of an axiom, for the memory budget.
fn class_bytes(c: &sparkles_owl::Class) -> u64 {
    c.as_str().len() as u64 + 64
}

/// How many steps of a kept axiom scan run between polls of the request's controls.
const POLL_EVERY: usize = 1024;

/// Count one step of a kept axiom scan and poll the request's controls every
/// [`POLL_EVERY`] steps, so that a large group cannot outlast a cancellation.
pub(super) fn poll(opts: &QueryOptions, work: &mut usize) -> Result<()> {
    #[cfg(test)]
    SCAN_STEPS.with(|n| {
        let steps = n.get() + 1;
        n.set(steps);
        if CANCEL_AT_STEP.with(|c| c.get()) == Some(steps)
            && let Some(flag) = &opts.cancel
        {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    if (*work).is_multiple_of(POLL_EVERY) {
        check(opts)?;
    }
    *work += 1;
    Ok(())
}
#[cfg(test)]
thread_local! {
    /// the steps of kept axiom scans on this thread
    static SCAN_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// the step at which a test's scan raises its cancellation flag
    static CANCEL_AT_STEP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}
/// The memory charge of a page of kept axioms: the request's own memory limit and the
/// server pool's grant, asked before each row is built.
struct Charge {
    grant: Option<Arc<sparkles_core::sparql::pool::PoolGrant>>,
    limit: Option<u64>,
    used: std::cell::Cell<u64>,
}
impl Charge {
    fn new(opts: &QueryOptions) -> Self {
        Self {
            grant: opts.grant.clone(),
            limit: opts.max_memory_bytes,
            used: std::cell::Cell::new(0),
        }
    }
    fn take(&self, bytes: u64) -> Result<u64> {
        let used = self.used.get().saturating_add(bytes);
        if let Some(limit) = self.limit
            && used > limit
        {
            self.release();
            return Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Memory,
                limit,
                requested: used,
            }));
        }
        // the pool's own refusal says whether a retry can pass: more than the whole
        // pool, or memory that other requests hold for now
        if let Some(g) = &self.grant
            && let Err(err) = g.charge(bytes)
        {
            self.release();
            return Err(err);
        }
        self.used.set(used);
        Ok(bytes)
    }
    fn release(&self) {
        if let Some(g) = &self.grant {
            g.release(self.used.get());
        }
        self.used.set(0);
    }
    /// Hand the page's charge to the answer, which releases it when it drops.
    fn hold(self, bytes: u64) -> Option<super::dl_query::Charged> {
        debug_assert_eq!(bytes, self.used.get());
        let grant = self.grant.clone()?;
        self.used.set(0);
        Some(super::dl_query::Charged(grant, bytes))
    }
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.release();
    }
}

/// Deterministic test accounting for taxonomy/source rows and per-page name
/// requests only. This is not a counter for underlying RDF/index work or latency.
#[cfg(test)]
pub(super) mod diagnostic {
    use std::cell::Cell;
    #[derive(Clone, Copy, Debug, Default, serde::Serialize)]
    pub struct Work {
        pub equivalence_candidates: usize,
        pub parent_candidates: usize,
        pub name_requests: usize,
        pub source_rows: usize,
        pub excluded_rows: usize,
    }
    thread_local! { static WORK: Cell<Work> = Cell::new(Work::default()); }
    pub enum Visit {
        Equivalent,
        Parent,
        Name,
        Source,
        Excluded,
    }
    pub fn visit(visit: Visit) {
        WORK.with(|cell| {
            let mut work = cell.get();
            match visit {
                Visit::Equivalent => work.equivalence_candidates += 1,
                Visit::Parent => work.parent_candidates += 1,
                Visit::Name => work.name_requests += 1,
                Visit::Source => work.source_rows += 1,
                Visit::Excluded => work.excluded_rows += 1,
            }
            cell.set(work);
        });
    }
    pub fn take() -> Work {
        WORK.with(|cell| cell.replace(Work::default()))
    }
}
/// TOP/BOTTOM have one or two built-ins first, followed by IRI-sorted named
/// members. Merge those short prefixes without copying a large equivalence node.
fn ordered_classes(classes: &[sparkles_owl::Class]) -> impl Iterator<Item = &sparkles_owl::Class> {
    let builtin = |c: &&sparkles_owl::Class| {
        matches!(
            c.as_str(),
            sparkles_owl::vocab::OWL_THING | sparkles_owl::vocab::OWL_NOTHING
        )
    };
    let prefix = classes.iter().take_while(builtin).count();
    let mut a = classes[..prefix].iter().peekable();
    let mut b = classes[prefix..].iter().peekable();
    std::iter::from_fn(move || match (a.peek(), b.peek()) {
        (Some(x), Some(y)) if x.as_str() <= y.as_str() => a.next(),
        (Some(_), Some(_)) | (None, Some(_)) => b.next(),
        (Some(_), None) => a.next(),
        (None, None) => None,
    })
}

#[cfg(test)]
mod entailments_tests;
#[cfg(test)]
mod persist_tests;
#[cfg(test)]
mod tests;

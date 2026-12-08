//! Incremental bottom-locality coverage maintenance for [`super::coverage_refs`].
//!
//! A kept classification that leaves axioms out would otherwise rebuild the full locality
//! index and re-extract bottom-locality modules for every class on every edit.
//! [`RetainedCoverage`] persists the mutable locality index, the frozen base module
//! (`bottom_mod(∅)`), and per-entity clean/dirty status across edits. On an edit
//! `(added, removed)`, it patches the index in `O(|added| + |removed|)` time using O(1)
//! positional swap-remove adjacency lists and running physical-capacity accounting, then
//! computes the exact set of entities that can reach any trigger of a changed or toggled
//! left-out axiom via backward traversal of the entity-to-trigger dependency graph,
//! re-extracting only those affected classes. An edit that toggles no exclusion and only
//! removes axioms, or only adds axioms with no base or clean trigger, keeps every clean
//! class and re-extracts only the affected dirty ones, since bottom modules only grow
//! with the ontology. Whenever Layer 2 consistency, Layer 3 base, terminology mode,
//! work-budget headroom, or the affected closure threshold of the other edits is
//! exceeded, it falls back cleanly to recomputing on the patched index or a fresh
//! deterministic pass.

use super::{
    CoverageRefs, Halt, Index, Lits, Meter, Mode, POLL_EVERY, Sig, Stopped, Work, assertion_or_key,
    bottom_deps, bottom_local_with, bottom_needs, names_nominal, polled, top_local_with,
    walk_bound,
};
use crate::classify::{axiom_retained_heap_bytes, hash_table_size, next_hash_table_bytes};
use crate::model::{AxiomKind, Class, Signature};
use crate::vocab;
use rustc_hash::FxHashMap;
use std::cell::Cell;
use std::sync::Arc;

/// Floor of the cap on the backward affected closure, a quarter of the entities, past
/// which an edit that cannot keep the clean classes falls back to a full re-extraction
/// pass on the retained index. An edit that keeps them walks the whole closure.
const AFFECTED_FLOOR: usize = 4096;

/// Sentinel for `Slot::empty_pos` when the slot is not in `empty_triggers`.
const NO_EMPTY_POS: u32 = u32::MAX;

#[cfg(test)]
thread_local! {
    /// The dirty classes on this thread whose charge the seed certificate of
    /// [`RetainedCoverage::seed_certificate`] gave (roadmap item 955).
    pub(crate) static CERTIFIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The patches on this thread that kept the status of every clean class because the
    /// edit only removed axioms or only added axioms that no clean extension reaches
    /// (roadmap item 955).
    pub(crate) static NARROWED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The entities on this thread that [`RetainedCoverage::seed_certificate`] read in the
    /// alternatives and signatures of the seed lists' axioms (roadmap item 955).
    pub(crate) static SEED_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One logical non-declaration axiom stored in [`RetainedCoverage`].
struct Slot {
    kind: Arc<AxiomKind>,
    /// Cached immutable bytes for `size_of::<AxiomKind>() + axiom_retained_heap_bytes(&kind)`.
    payload_bytes: usize,
    sig: Vec<u32>,
    /// Position of this slot in `by_entity[sig[i]]`, parallel to `sig`.
    entity_pos: Vec<u32>,
    triggers: Vec<u32>,
    /// Position of this slot in `by_trigger[triggers[i]]`, parallel to `triggers`.
    trigger_pos: Vec<u32>,
    needs: Option<Vec<Vec<u32>>>,
    /// Cached immutable heap bytes of `needs`.
    needs_bytes: usize,
    lits: Lits,
    assertion_or_key: bool,
    names_nominal: bool,
    left: bool,
    /// Index in `empty_triggers`, or [`NO_EMPTY_POS`] if absent.
    empty_pos: u32,
}

impl Slot {
    fn has_empty_trigger(&self) -> bool {
        match &self.needs {
            None => true,
            Some(alts) => alts.iter().any(Vec::is_empty),
        }
    }

    fn heap_bytes(&self) -> usize {
        self.payload_bytes
            .saturating_add(self.sig.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.entity_pos.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.triggers.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.trigger_pos.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.needs_bytes)
    }
}

/// Retained mutable locality index and coverage state for incremental edits.
pub(crate) struct RetainedCoverage {
    axioms: Vec<Option<Slot>>,
    free_slots: Vec<u32>,
    axiom_map: FxHashMap<Arc<AxiomKind>, (u32, u32)>,
    /// Monotonic physical bucket capacity of `axiom_map` (independent of usable `capacity()`,
    /// which shrinks as hashbrown tombstones accumulate while the backing table stays in place).
    axiom_map_phys_cap: usize,
    axiom_map_table_bytes: usize,
    /// Total indexed logical non-declaration axioms currently live, including multiplicity.
    indexed_count: usize,
    /// Number of duplicate occurrences (`indexed_count - live_unique_slots`).
    duplicate_count: usize,
    /// Total entries across all `by_trigger` adjacency lists (unique slots).
    total_trigger_edges: usize,
    /// Total entries across all `by_entity` adjacency lists (unique slots).
    total_entity_edges: usize,
    ids: FxHashMap<Arc<str>, u32>,
    ids_table_bytes: usize,
    names: Vec<Arc<str>>,
    /// `(slot_id, idx_in_slot_triggers)` for O(1) swap-remove.
    by_trigger: Vec<Vec<(u32, u32)>>,
    /// `(slot_id, idx_in_slot_sig)` for O(1) swap-remove.
    by_entity: Vec<Vec<(u32, u32)>>,
    top_op_count: u32,
    tbox_nominal_count: u32,
    assertion_count: u32,
    empty_triggers: Vec<u32>,
    left_slots: Vec<u32>,
    all_left_found: bool,
    consistency_known: bool,
    terminology_mode: bool,
    bottom_hit: bool,
    base_hit: bool,
    base_sig: Vec<bool>,
    base_mod: Vec<bool>,
    /// Signature of `bottom_mod(∅, O)` (Layer 2) when `terminology_mode && assertion_count > 0`
    /// and `!bottom_hit`, empty otherwise.
    layer2_sig: Vec<bool>,
    /// Reusable extraction stamps for frozen base extensions.
    sig_stamp: Vec<u32>,
    mod_stamp: Vec<u32>,
    stamp: u32,
    /// Per-entity cached status from the last pass: 0 = unknown, 1 = clean, 2 = dirty.
    status: Vec<u8>,
    /// Per-entity share of `full_work_used` from the class passes: the bound on the cold
    /// extension of a class the pass extended, and for each entity that a clean extension
    /// found clean, the bound on that extension, which a later cold pass may need for the
    /// entity's own class once the class that covered it is no longer clean. An edit
    /// takes the shares of the entities it resets out of `full_work_used` before it
    /// extends them again, so that the class shares of the bound follow the ontology
    /// instead of growing with each edit. The part for the base passes still grows with
    /// each added axiom (roadmap item 955).
    charge: Vec<usize>,
    /// Per-entity place of its class in the class order of the current pass, `u32::MAX`
    /// for an entity that is no class of it. A dirty class stops a cold extension only
    /// when its turn came before the extended class's, since the cold pass marks it dirty
    /// at its own turn, while a patch keeps the status of a class that nothing affected
    /// whatever its turn (roadmap item 955).
    turn: Vec<u32>,
    /// Proven upper bound on work a fresh cold pass over the current ontology would perform.
    /// Warm status reuse is only permitted when `full_work_used <= budget` and incremental
    /// work fits within `budget - full_work_used`, preserving cold bounded results identically.
    full_work_used: usize,
    /// Running physical heap-capacity bytes retained by this struct (maintained in O(1) per
    /// allocation/deallocation without scanning the whole ontology).
    bytes: usize,
}

impl RetainedCoverage {
    /// Running retained physical heap bytes of this incremental coverage cache.
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(crate) fn compute_bytes_full(&self) -> usize {
        let map_entry = size_of::<(Arc<AxiomKind>, (u32, u32))>();
        debug_assert!(self.axiom_map_phys_cap >= self.axiom_map.capacity());
        debug_assert_eq!(
            self.axiom_map_table_bytes,
            hash_table_size(self.axiom_map_phys_cap, map_entry)
        );
        let mut total = size_of::<Self>()
            .saturating_add(
                self.axioms
                    .capacity()
                    .saturating_mul(size_of::<Option<Slot>>()),
            )
            .saturating_add(self.free_slots.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.axiom_map_table_bytes)
            .saturating_add(self.ids_table_bytes)
            .saturating_add(self.names.capacity().saturating_mul(size_of::<Arc<str>>()))
            .saturating_add(
                self.by_trigger
                    .capacity()
                    .saturating_mul(size_of::<Vec<(u32, u32)>>()),
            )
            .saturating_add(
                self.by_entity
                    .capacity()
                    .saturating_mul(size_of::<Vec<(u32, u32)>>()),
            )
            .saturating_add(
                self.empty_triggers
                    .capacity()
                    .saturating_mul(size_of::<u32>()),
            )
            .saturating_add(self.left_slots.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.base_sig.capacity())
            .saturating_add(self.base_mod.capacity())
            .saturating_add(self.layer2_sig.capacity())
            .saturating_add(self.sig_stamp.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.mod_stamp.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.status.capacity())
            .saturating_add(self.charge.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.turn.capacity().saturating_mul(size_of::<u32>()));
        for s in self.axioms.iter().flatten() {
            total = total.saturating_add(s.heap_bytes());
        }
        for name in &self.names {
            total = total.saturating_add(16usize.saturating_add(name.len()));
        }
        for list in &self.by_trigger {
            total = total.saturating_add(list.capacity().saturating_mul(size_of::<(u32, u32)>()));
        }
        for list in &self.by_entity {
            total = total.saturating_add(list.capacity().saturating_mul(size_of::<(u32, u32)>()));
        }
        total
    }

    fn cold_mult(&self) -> usize {
        1usize.saturating_add(self.duplicate_count)
    }

    #[cfg(test)]
    pub(crate) fn axiom_map_table_bytes(&self) -> usize {
        self.axiom_map_table_bytes
    }

    #[cfg(test)]
    pub(crate) fn axiom_map_phys_cap(&self) -> usize {
        self.axiom_map_phys_cap
    }

    #[cfg(test)]
    pub(crate) fn full_work_used(&self) -> usize {
        self.full_work_used
    }

    fn id(&self, iri: &str) -> Option<u32> {
        self.ids.get(iri).copied()
    }

    /// Pushes `x` onto a retained `Vec<T>` via `meter` and updates `running_bytes` with the
    /// exact physical capacity delta.
    fn push_retained<T>(
        v: &mut Vec<T>,
        x: T,
        running_bytes: &mut usize,
        meter: &Meter<'_>,
    ) -> Result<(), Stopped> {
        let old_bytes = v.capacity().saturating_mul(size_of::<T>());
        if !meter.push(v, x) {
            return Err(Stopped::Memory);
        }
        let new_bytes = v.capacity().saturating_mul(size_of::<T>());
        *running_bytes = running_bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        Ok(())
    }

    /// Resizes a retained `Vec<T>` via `meter.resize_vec` and updates `running_bytes` with
    /// the exact physical capacity delta.
    fn resize_retained<T: Clone>(
        v: &mut Vec<T>,
        new_len: usize,
        val: T,
        running_bytes: &mut usize,
        meter: &Meter<'_>,
    ) -> Result<(), Stopped> {
        let old_bytes = v.capacity().saturating_mul(size_of::<T>());
        if !meter.resize_vec(v, new_len, val) {
            return Err(Stopped::Memory);
        }
        let new_bytes = v.capacity().saturating_mul(size_of::<T>());
        *running_bytes = running_bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        Ok(())
    }

    /// Replaces a retained `Vec<T>` with `replacement`, adjusting `running_bytes` and freeing
    /// the dropped buffer from `meter` (assuming `replacement` was already admitted into `meter`).
    fn replace_retained<T>(
        dst: &mut Vec<T>,
        replacement: Vec<T>,
        running_bytes: &mut usize,
        meter: &Meter<'_>,
    ) {
        let old_bytes = dst.capacity().saturating_mul(size_of::<T>());
        let new_bytes = replacement.capacity().saturating_mul(size_of::<T>());
        *dst = replacement;
        meter.free(old_bytes);
        *running_bytes = running_bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
    }

    /// Clears and shrinks a retained `Vec<T>` to capacity 0, freeing its buffer from both
    /// `running_bytes` and `meter`.
    fn drop_retained_vec<T>(v: &mut Vec<T>, running_bytes: &mut usize, meter: &Meter<'_>) {
        let old_bytes = v.capacity().saturating_mul(size_of::<T>());
        *v = Vec::new();
        meter.free(old_bytes);
        *running_bytes = running_bytes.saturating_sub(old_bytes);
    }

    fn intern_entity(&mut self, iri: &str, meter: &Meter<'_>) -> Result<u32, Stopped> {
        if let Some(&id) = self.ids.get(iri) {
            return Ok(id);
        }
        let str_bytes = 16usize.saturating_add(iri.len());
        if !meter.grow(str_bytes) {
            return Err(Stopped::Memory);
        }
        let id = u32::try_from(self.names.len()).map_err(|_| Stopped::Memory)?;
        let arc: Arc<str> = Arc::from(iri);
        self.bytes = self.bytes.saturating_add(str_bytes);
        Self::push_retained(&mut self.names, Arc::clone(&arc), &mut self.bytes, meter)?;
        Self::push_retained(&mut self.by_entity, Vec::new(), &mut self.bytes, meter)?;
        Self::push_retained(&mut self.by_trigger, Vec::new(), &mut self.bytes, meter)?;
        let entry = size_of::<(Arc<str>, u32)>();
        let mut admitted_new = None;
        if self.ids.len() == self.ids.capacity() {
            let cap = self.ids.capacity();
            let old = self.ids_table_bytes;
            let new = next_hash_table_bytes(cap, entry).unwrap_or(usize::MAX);
            if !meter.regrow(old, new) {
                return Err(Stopped::Memory);
            }
            admitted_new = Some((old, new));
        }
        self.ids.insert(arc, id);
        if let Some((old, new)) = admitted_new {
            let actual = hash_table_size(self.ids.capacity(), entry);
            if actual < new {
                meter.free(new - actual);
            } else if actual > new && !meter.grow(actual - new) {
                return Err(Stopped::Memory);
            }
            self.bytes = self.bytes.saturating_sub(old).saturating_add(actual);
            self.ids_table_bytes = actual;
        }
        Ok(id)
    }

    /// Inserts one logical non-declaration axiom `k` into the mutable index.
    /// Returns `Ok(Some(slot_id))` when a new distinct axiom slot was created,
    /// or `Ok(None)` when `k` was already present (its multiplicity was incremented).
    fn insert_axiom(
        &mut self,
        k: &AxiomKind,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Option<u32>, Stopped> {
        if let Some((_, count)) = self.axiom_map.get_mut(k) {
            *count = count.saturating_add(1);
            self.indexed_count = self.indexed_count.saturating_add(1);
            self.duplicate_count = self.duplicate_count.saturating_add(1);
            return Ok(None);
        }
        let walk = walk_bound(k);
        if !meter.grow(walk) {
            return Err(Stopped::Memory);
        }
        let mut s = Signature::default();
        s.axiom(k);
        let lits = Lits::of(k);
        let alts = bottom_needs(k).filter(|_| !lits.ill);
        let mut dep_count = 0usize;
        bottom_deps(k, &mut |_| dep_count += 1);
        let mut deps: Vec<&str> = Vec::with_capacity(dep_count);
        bottom_deps(k, &mut |iri| deps.push(iri));
        deps.sort_unstable();
        deps.dedup();

        let slot_id = if let Some(free) = self.free_slots.pop() {
            free
        } else {
            let next = u32::try_from(self.axioms.len()).map_err(|_| Stopped::Memory)?;
            if Self::push_retained(&mut self.axioms, None, &mut self.bytes, meter).is_err() {
                meter.free(walk);
                return Err(Stopped::Memory);
            }
            next
        };

        let mut has_top_op = false;
        let sig_init_bytes = s.0.len().saturating_mul(size_of::<u32>()).saturating_mul(2);
        if !meter.grow(sig_init_bytes) {
            meter.free(walk);
            let _ = Self::push_retained(&mut self.free_slots, slot_id, &mut self.bytes, meter);
            return Err(Stopped::Memory);
        }
        let mut sig = Vec::with_capacity(s.0.len());
        let mut entity_pos = Vec::with_capacity(s.0.len());
        for (i, e) in s.0.into_iter().enumerate() {
            if polled(i, stop) {
                meter.free(walk.saturating_add(sig_init_bytes));
                return Err(Stopped::Caller);
            }
            let iri = e.iri().as_str();
            if iri == vocab::OWL_TOP_OBJECT_PROPERTY {
                has_top_op = true;
            }
            let id = match self.intern_entity(iri, meter) {
                Ok(id) => id,
                Err(err) => {
                    meter.free(walk.saturating_add(sig_init_bytes));
                    return Err(err);
                }
            };
            if !sig.contains(&id) {
                let sig_idx = sig.len() as u32;
                let pos = self.by_entity[id as usize].len() as u32;
                if Self::push_retained(
                    &mut self.by_entity[id as usize],
                    (slot_id, sig_idx),
                    &mut self.bytes,
                    meter,
                )
                .is_err()
                {
                    meter.free(walk.saturating_add(sig_init_bytes));
                    return Err(Stopped::Memory);
                }
                sig.push(id);
                entity_pos.push(pos);
            }
        }
        self.bytes = self
            .bytes
            .saturating_add(sig.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(entity_pos.capacity().saturating_mul(size_of::<u32>()));

        let (needs, needs_bytes) = match alts {
            None => (None, 0usize),
            Some(alts) => {
                let kept = |set: &Vec<&str>| set.iter().all(|iri| self.ids.contains_key(*iri));
                let outer_cap = alts.len();
                let mut inner_bytes = 0usize;
                for (i, set) in alts.iter().enumerate() {
                    if polled(i, stop) {
                        meter.free(walk);
                        return Err(Stopped::Caller);
                    }
                    if kept(set) {
                        inner_bytes =
                            inner_bytes.saturating_add(set.len().saturating_mul(size_of::<u32>()));
                    }
                }
                let bytes = outer_cap
                    .saturating_mul(size_of::<Vec<u32>>())
                    .saturating_add(inner_bytes);
                if !meter.grow(bytes) {
                    meter.free(walk);
                    return Err(Stopped::Memory);
                }
                let mut out: Vec<Vec<u32>> = Vec::with_capacity(outer_cap);
                let mut actual_bytes = out.capacity().saturating_mul(size_of::<Vec<u32>>());
                for set in alts.iter().filter(|set| kept(set)) {
                    let mut ids = Vec::with_capacity(set.len());
                    ids.extend(set.iter().map(|iri| self.ids[*iri]));
                    actual_bytes = actual_bytes
                        .saturating_add(ids.capacity().saturating_mul(size_of::<u32>()));
                    out.push(ids);
                }
                if actual_bytes > bytes && !meter.grow(actual_bytes - bytes) {
                    meter.free(walk);
                    return Err(Stopped::Memory);
                } else if actual_bytes < bytes {
                    meter.free(bytes - actual_bytes);
                }
                self.bytes = self.bytes.saturating_add(actual_bytes);
                (Some(out), actual_bytes)
            }
        };

        let mut triggers = Vec::new();
        let mut trigger_pos = Vec::new();
        for (i, iri) in deps.into_iter().enumerate() {
            if polled(i, stop) {
                meter.free(walk);
                return Err(Stopped::Caller);
            }
            if let Some(&id) = self.ids.get(iri) {
                let trig_idx = triggers.len() as u32;
                let pos = self.by_trigger[id as usize].len() as u32;
                if Self::push_retained(&mut triggers, id, &mut self.bytes, meter).is_err()
                    || Self::push_retained(&mut trigger_pos, pos, &mut self.bytes, meter).is_err()
                    || Self::push_retained(
                        &mut self.by_trigger[id as usize],
                        (slot_id, trig_idx),
                        &mut self.bytes,
                        meter,
                    )
                    .is_err()
                {
                    meter.free(walk);
                    return Err(Stopped::Memory);
                }
            }
        }

        let is_assertion = assertion_or_key(k);
        let has_nom = names_nominal(k);
        let payload_bytes = size_of::<AxiomKind>().saturating_add(axiom_retained_heap_bytes(k));
        if !meter.grow(payload_bytes) {
            meter.free(walk);
            return Err(Stopped::Memory);
        }
        self.bytes = self.bytes.saturating_add(payload_bytes);
        let kind = Arc::new(k.clone());

        // Physical hash-table growth admission: hashbrown rehashes when `growth_left == 0`
        // (i.e. `len >= usable_capacity`), overlapping the live physical backing table
        // (`axiom_map_phys_cap`) with a doubled table. Usable `capacity()` shrinks across
        // tombstones while the backing table stays in place, so `axiom_map_phys_cap` and
        // `axiom_map_table_bytes` remain monotonic until the table actually shrinks or drops.
        let map_entry = size_of::<(Arc<AxiomKind>, (u32, u32))>();
        let old_usable_cap = self.axiom_map.capacity();
        let mut admitted_map = None;
        if self.axiom_map.len() >= old_usable_cap {
            let old = self.axiom_map_table_bytes;
            let new =
                next_hash_table_bytes(self.axiom_map_phys_cap, map_entry).unwrap_or(usize::MAX);
            if !meter.regrow(old, new) {
                meter.free(walk);
                return Err(Stopped::Memory);
            }
            admitted_map = Some((old, new));
        }
        self.axiom_map.insert(Arc::clone(&kind), (slot_id, 1));
        if let Some((old, new)) = admitted_map {
            let new_phys_cap = self.axiom_map_phys_cap.max(self.axiom_map.capacity());
            let actual = hash_table_size(new_phys_cap, map_entry);
            debug_assert!(actual >= old);
            if actual < new {
                meter.free(new - actual);
            } else if actual > new && !meter.grow(actual - new) {
                meter.free(walk);
                return Err(Stopped::Memory);
            }
            self.bytes = self.bytes.saturating_sub(old).saturating_add(actual);
            self.axiom_map_phys_cap = new_phys_cap;
            self.axiom_map_table_bytes = actual;
        }

        self.indexed_count = self.indexed_count.saturating_add(1);
        self.total_entity_edges = self.total_entity_edges.saturating_add(sig.len());
        self.total_trigger_edges = self.total_trigger_edges.saturating_add(triggers.len());

        let mut slot = Slot {
            kind,
            payload_bytes,
            sig,
            entity_pos,
            triggers,
            trigger_pos,
            needs,
            needs_bytes,
            lits,
            assertion_or_key: is_assertion,
            names_nominal: has_nom,
            left: false,
            empty_pos: NO_EMPTY_POS,
        };
        if slot.has_empty_trigger() {
            slot.empty_pos = self.empty_triggers.len() as u32;
            if Self::push_retained(&mut self.empty_triggers, slot_id, &mut self.bytes, meter)
                .is_err()
            {
                meter.free(walk);
                return Err(Stopped::Memory);
            }
        }
        if has_top_op {
            self.top_op_count = self.top_op_count.saturating_add(1);
        }
        if is_assertion {
            self.assertion_count = self.assertion_count.saturating_add(1);
        } else if has_nom {
            self.tbox_nominal_count = self.tbox_nominal_count.saturating_add(1);
        }

        self.axioms[slot_id as usize] = Some(slot);
        meter.free(walk);
        Ok(Some(slot_id))
    }

    /// Removes one occurrence of logical non-declaration axiom `k` in O(|sig(k)| + |triggers(k)|)
    /// time using O(1) swap-remove positional adjacency lists and metered free-list growth.
    ///
    /// Returns `Ok(Some((slot_id, removed_slot)))` if the axiom was completely removed,
    /// `Ok(None)` if multiplicity remained > 0, or `Err(RemoveErr::Missing)` if not found.
    /// The returned [`RemovedSlot`] keeps `slot.heap_bytes()` charged as live scratch on `meter`
    /// until the caller finishes inspecting `slot` and drops it.
    fn remove_axiom<'m, 'a>(
        &mut self,
        k: &AxiomKind,
        stop: &dyn Fn() -> bool,
        meter: &'m Meter<'a>,
    ) -> Result<Option<(u32, RemovedSlot<'m, 'a>)>, RemoveErr> {
        let Some((slot_id, count)) = self.axiom_map.get_mut(k) else {
            return Err(RemoveErr::Missing);
        };
        if *count > 1 {
            *count -= 1;
            self.indexed_count = self.indexed_count.saturating_sub(1);
            self.duplicate_count = self.duplicate_count.saturating_sub(1);
            return Ok(None);
        }
        let slot_id = *slot_id;
        // Meter `free_slots` growth BEFORE mutating state so a memory refusal leaves
        // nothing uncharged.
        Self::push_retained(&mut self.free_slots, slot_id, &mut self.bytes, meter)
            .map_err(RemoveErr::Stopped)?;

        // Physical hash-table bytes stay allocated across tombstones; do NOT subtract
        // `axiom_map_table_bytes` or shrink `axiom_map_phys_cap`.
        self.axiom_map.remove(k);

        let slot = self.axioms[slot_id as usize]
            .take()
            .ok_or(RemoveErr::Missing)?;
        let slot_bytes = slot.heap_bytes();
        self.bytes = self.bytes.saturating_sub(slot_bytes);
        self.indexed_count = self.indexed_count.saturating_sub(1);
        self.total_entity_edges = self.total_entity_edges.saturating_sub(slot.sig.len());
        self.total_trigger_edges = self.total_trigger_edges.saturating_sub(slot.triggers.len());
        // Keep `slot_bytes` charged as live scratch on `meter` until `live_slot` is dropped
        // after the caller finishes reading `slot.triggers`.
        let live_slot = RemovedSlot::new(slot, slot_bytes, meter);

        for (i, (&e, &pos)) in live_slot.sig.iter().zip(&live_slot.entity_pos).enumerate() {
            if polled(i, stop) {
                return Err(RemoveErr::Stopped(Stopped::Caller));
            }
            let list = &mut self.by_entity[e as usize];
            let p = pos as usize;
            debug_assert!(p < list.len() && list[p].0 == slot_id);
            list.swap_remove(p);
            if p < list.len() {
                let (moved_slot, moved_idx) = list[p];
                if let Some(ms) = self.axioms[moved_slot as usize].as_mut() {
                    ms.entity_pos[moved_idx as usize] = pos;
                }
            }
        }
        for (i, (&t, &pos)) in live_slot
            .triggers
            .iter()
            .zip(&live_slot.trigger_pos)
            .enumerate()
        {
            if polled(i, stop) {
                return Err(RemoveErr::Stopped(Stopped::Caller));
            }
            let list = &mut self.by_trigger[t as usize];
            let p = pos as usize;
            debug_assert!(p < list.len() && list[p].0 == slot_id);
            list.swap_remove(p);
            if p < list.len() {
                let (moved_slot, moved_idx) = list[p];
                if let Some(ms) = self.axioms[moved_slot as usize].as_mut() {
                    ms.trigger_pos[moved_idx as usize] = pos;
                }
            }
        }
        if live_slot.empty_pos != NO_EMPTY_POS {
            let p = live_slot.empty_pos as usize;
            debug_assert!(p < self.empty_triggers.len() && self.empty_triggers[p] == slot_id);
            self.empty_triggers.swap_remove(p);
            if p < self.empty_triggers.len() {
                let moved_slot = self.empty_triggers[p];
                if let Some(ms) = self.axioms[moved_slot as usize].as_mut() {
                    ms.empty_pos = live_slot.empty_pos;
                }
            }
        }
        if let Some(top_op_id) = self.id(vocab::OWL_TOP_OBJECT_PROPERTY)
            && live_slot.sig.contains(&top_op_id)
        {
            self.top_op_count = self.top_op_count.saturating_sub(1);
        }
        if live_slot.assertion_or_key {
            self.assertion_count = self.assertion_count.saturating_sub(1);
        } else if live_slot.names_nominal {
            self.tbox_nominal_count = self.tbox_nominal_count.saturating_sub(1);
        }
        Ok(Some((slot_id, live_slot)))
    }

    /// Builds a fresh [`RetainedCoverage`] from `axioms` and runs the full coverage pass.
    /// Returns `Ok(Some((cov, refs)))` when the cache is valid and the cold work upper bound
    /// is proven within `budget`, or `Ok(None)` when the pass is trivial, inconsistent, or
    /// cannot prove the cold work bound (in which case the caller falls back to deterministic
    /// cold [`super::coverage_refs`]).
    ///
    /// On `Ok(Some((cov, refs)))`, `meter` settles to retain
    /// `cov.bytes() + refs_incomplete_bytes`.
    pub(crate) fn build_and_cover<'c>(
        axioms: &[&AxiomKind],
        left_out: &[&AxiomKind],
        consistent: bool,
        classes: Vec<&'c Class>,
        budget: usize,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Option<(RetainedCoverage, CoverageRefs<'c>)>, Stopped> {
        let given = classes.capacity().saturating_mul(size_of::<&Class>());
        let mark = meter.mark();
        let res =
            Self::build_and_cover_inner(axioms, left_out, consistent, classes, budget, stop, meter);
        let kept = match &res {
            Ok(Some((cov, c))) => cov
                .bytes()
                .saturating_add(c.incomplete.capacity().saturating_mul(size_of::<&Class>())),
            Ok(None) | Err(_) => 0,
        };
        meter.settle(mark, given, kept);
        res
    }

    fn build_and_cover_inner<'c>(
        axioms: &[&AxiomKind],
        left_out: &[&AxiomKind],
        consistent: bool,
        mut classes: Vec<&'c Class>,
        budget: usize,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Option<(RetainedCoverage, CoverageRefs<'c>)>, Stopped> {
        classes.retain(|c| c.as_str() != vocab::OWL_THING && c.as_str() != vocab::OWL_NOTHING);
        if !consistent || left_out.is_empty() {
            return Ok(None);
        }
        if !meter.grow(size_of::<RetainedCoverage>()) {
            return Err(Stopped::Memory);
        }
        let mut cov = RetainedCoverage {
            axioms: Vec::new(),
            free_slots: Vec::new(),
            axiom_map: FxHashMap::default(),
            axiom_map_phys_cap: 0,
            axiom_map_table_bytes: 0,
            indexed_count: 0,
            duplicate_count: 0,
            total_trigger_edges: 0,
            total_entity_edges: 0,
            ids: FxHashMap::default(),
            ids_table_bytes: 0,
            names: Vec::new(),
            by_trigger: Vec::new(),
            by_entity: Vec::new(),
            top_op_count: 0,
            tbox_nominal_count: 0,
            assertion_count: 0,
            empty_triggers: Vec::new(),
            left_slots: Vec::new(),
            all_left_found: true,
            consistency_known: false,
            terminology_mode: false,
            bottom_hit: false,
            base_hit: false,
            base_sig: Vec::new(),
            base_mod: Vec::new(),
            layer2_sig: Vec::new(),
            sig_stamp: Vec::new(),
            mod_stamp: Vec::new(),
            stamp: 1,
            status: Vec::new(),
            charge: Vec::new(),
            turn: Vec::new(),
            full_work_used: 0,
            bytes: size_of::<RetainedCoverage>(),
        };
        for (i, &k) in axioms.iter().enumerate() {
            if polled(i, stop) {
                return Err(Stopped::Caller);
            }
            if Index::indexed(k) {
                let _ = cov.insert_axiom(k, stop, meter)?;
            }
        }
        let toggled = cov.sync_left_out(left_out, stop, meter)?;
        meter.free(toggled.capacity().saturating_mul(size_of::<u32>()));
        drop(toggled);
        let Some(out) = cov.recompute_all(&classes, budget, stop, meter)? else {
            return Ok(None);
        };
        Ok(Some((cov, out)))
    }

    /// Updates `left` flags on all slots from `left_out`, returning the list of toggled
    /// slot IDs (allocated through `meter`; caller frees the returned vector's capacity).
    fn sync_left_out(
        &mut self,
        left_out: &[&AxiomKind],
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Vec<u32>, Stopped> {
        let mut new_left: Vec<u32> = Vec::new();
        let mut all_found = true;
        for (i, &a) in left_out.iter().enumerate() {
            if polled(i, stop) {
                meter.free(new_left.capacity().saturating_mul(size_of::<u32>()));
                return Err(Stopped::Caller);
            }
            if !Index::indexed(a) {
                continue;
            }
            if let Some(&(slot_id, _)) = self.axiom_map.get(a) {
                if !meter.push(&mut new_left, slot_id) {
                    meter.free(new_left.capacity().saturating_mul(size_of::<u32>()));
                    return Err(Stopped::Memory);
                }
            } else {
                all_found = false;
            }
        }
        new_left.sort_unstable();
        new_left.dedup();
        let mut changed = Vec::new();
        for (i, &old_s) in self.left_slots.iter().enumerate() {
            if polled(i, stop) {
                meter.free(
                    new_left
                        .capacity()
                        .saturating_add(changed.capacity())
                        .saturating_mul(size_of::<u32>()),
                );
                return Err(Stopped::Caller);
            }
            if new_left.binary_search(&old_s).is_err() {
                if let Some(slot) = self.axioms.get_mut(old_s as usize).and_then(Option::as_mut) {
                    slot.left = false;
                }
                if !meter.push(&mut changed, old_s) {
                    meter.free(
                        new_left
                            .capacity()
                            .saturating_add(changed.capacity())
                            .saturating_mul(size_of::<u32>()),
                    );
                    return Err(Stopped::Memory);
                }
            }
        }
        for (i, &new_s) in new_left.iter().enumerate() {
            if polled(i, stop) {
                meter.free(
                    new_left
                        .capacity()
                        .saturating_add(changed.capacity())
                        .saturating_mul(size_of::<u32>()),
                );
                return Err(Stopped::Caller);
            }
            if self.left_slots.binary_search(&new_s).is_err() {
                if let Some(slot) = self.axioms.get_mut(new_s as usize).and_then(Option::as_mut) {
                    slot.left = true;
                }
                if !meter.push(&mut changed, new_s) {
                    meter.free(
                        new_left
                            .capacity()
                            .saturating_add(changed.capacity())
                            .saturating_mul(size_of::<u32>()),
                    );
                    return Err(Stopped::Memory);
                }
            }
        }
        Self::replace_retained(&mut self.left_slots, new_left, &mut self.bytes, meter);
        self.all_left_found = all_found;
        Ok(changed)
    }

    /// Recomputes Layer 2 consistency, Layer 3 terminology base, and per-class coverage
    /// on the current mutable index without rebuilding the index.
    ///
    /// Returns `Ok(None)` when the pass hits `over_budget` or when the traversal-order-independent
    /// cold work upper bound exceeds `budget` (so the caller falls back to deterministic cold
    /// [`super::coverage_refs`]).
    fn recompute_all<'c>(
        &mut self,
        classes: &[&'c Class],
        budget: usize,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Option<CoverageRefs<'c>>, Stopped> {
        let all = |classes: &[&'c Class]| -> Result<Vec<&'c Class>, Stopped> {
            if !meter.grow(std::mem::size_of_val(classes)) {
                return Err(Stopped::Memory);
            }
            let mut v: Vec<&'c Class> = classes.to_vec();
            v.sort_unstable();
            v.dedup();
            Ok(v)
        };
        if !self.all_left_found {
            self.consistency_known = false;
            self.base_hit = false;
            self.bottom_hit = false;
            Self::drop_retained_vec(&mut self.base_sig, &mut self.bytes, meter);
            Self::drop_retained_vec(&mut self.base_mod, &mut self.bytes, meter);
            Self::drop_retained_vec(&mut self.layer2_sig, &mut self.bytes, meter);
            Self::drop_retained_vec(&mut self.status, &mut self.bytes, meter);
            Self::drop_retained_vec(&mut self.charge, &mut self.bytes, meter);
            Self::drop_retained_vec(&mut self.turn, &mut self.bytes, meter);
            self.full_work_used = 0;
            return Ok(Some(CoverageRefs {
                consistency_known: false,
                incomplete: all(classes)?,
                over_budget: false,
            }));
        }
        // Place left-out axioms first in each trigger/entity list so hits stop early,
        // and refresh O(1) positional indices right after sorting.
        let mut sorted = 0usize;
        for list in &mut self.by_trigger {
            list.sort_unstable_by_key(|&(j, _)| {
                let left = self
                    .axioms
                    .get(j as usize)
                    .and_then(Option::as_ref)
                    .is_some_and(|s| s.left);
                (!left, j)
            });
            for (pos, &(slot_id, trig_idx)) in list.iter().enumerate() {
                if let Some(slot) = self.axioms[slot_id as usize].as_mut() {
                    slot.trigger_pos[trig_idx as usize] = pos as u32;
                }
                sorted = sorted.saturating_add(1);
                if sorted >= POLL_EVERY {
                    sorted = 0;
                    if stop() {
                        return Err(Stopped::Caller);
                    }
                }
            }
            sorted = sorted.saturating_add(1);
            if sorted >= POLL_EVERY {
                sorted = 0;
                if stop() {
                    return Err(Stopped::Caller);
                }
            }
        }
        for list in &mut self.by_entity {
            list.sort_unstable_by_key(|&(j, _)| {
                let left = self
                    .axioms
                    .get(j as usize)
                    .and_then(Option::as_ref)
                    .is_some_and(|s| s.left);
                (!left, j)
            });
            for (pos, &(slot_id, sig_idx)) in list.iter().enumerate() {
                if let Some(slot) = self.axioms[slot_id as usize].as_mut() {
                    slot.entity_pos[sig_idx as usize] = pos as u32;
                }
                sorted = sorted.saturating_add(1);
                if sorted >= POLL_EVERY {
                    sorted = 0;
                    if stop() {
                        return Err(Stopped::Caller);
                    }
                }
            }
            sorted = sorted.saturating_add(1);
            if sorted >= POLL_EVERY {
                sorted = 0;
                if stop() {
                    return Err(Stopped::Caller);
                }
            }
        }
        self.empty_triggers.sort_unstable_by_key(|&j| {
            let left = self
                .axioms
                .get(j as usize)
                .and_then(Option::as_ref)
                .is_some_and(|s| s.left);
            (!left, j)
        });
        for (pos, &slot_id) in self.empty_triggers.iter().enumerate() {
            if polled(pos, stop) {
                return Err(Stopped::Caller);
            }
            if let Some(slot) = self.axioms[slot_id as usize].as_mut() {
                slot.empty_pos = pos as u32;
            }
        }

        let work = Work {
            done: Cell::new(0),
            budget,
            stop,
            halted: Cell::new(None),
            meter,
        };
        let halted_err = |work: &Work<'_>| -> Result<Option<CoverageRefs<'c>>, Stopped> {
            match work.halted.get() {
                Some(Halt::Stopped) => Err(Stopped::Caller),
                Some(Halt::Memory) => Err(Stopped::Memory),
                Some(Halt::Budget) | None => Ok(None),
            }
        };
        let mult = self.cold_mult();
        let mut cold_upper = 0usize;

        // Layer 1 base & Layer 2 consistency check
        let mut bottom = self.new_extraction(Mode::Bottom, false, &work)?;
        let Some((bottom_hit, bottom_edges)) = self.extract_hits(&mut bottom, &work) else {
            meter.free(
                bottom
                    .sig
                    .capacity()
                    .saturating_add(bottom.in_mod.capacity()),
            );
            return halted_err(&work);
        };
        cold_upper = cold_upper
            .saturating_add(self.indexed_count)
            .saturating_add(mult.saturating_mul(if bottom_hit {
                self.total_trigger_edges
            } else {
                bottom_edges
            }));
        self.bottom_hit = bottom_hit;
        if bottom_hit {
            let mut top = self.new_extraction(Mode::Top, false, &work)?;
            let Some((top_hit, _)) = self.extract_hits(&mut top, &work) else {
                meter.free(
                    top.sig
                        .capacity()
                        .saturating_add(top.in_mod.capacity())
                        .saturating_add(bottom.sig.capacity())
                        .saturating_add(bottom.in_mod.capacity()),
                );
                return halted_err(&work);
            };
            cold_upper = cold_upper
                .saturating_add(self.indexed_count)
                .saturating_add(mult.saturating_mul(self.total_entity_edges));
            meter.free(top.sig.capacity().saturating_add(top.in_mod.capacity()));
            drop(top);
            if top_hit {
                meter.free(
                    bottom
                        .sig
                        .capacity()
                        .saturating_add(bottom.in_mod.capacity()),
                );
                drop(bottom);
                self.consistency_known = false;
                self.base_hit = false;
                Self::drop_retained_vec(&mut self.base_sig, &mut self.bytes, meter);
                Self::drop_retained_vec(&mut self.base_mod, &mut self.bytes, meter);
                Self::drop_retained_vec(&mut self.layer2_sig, &mut self.bytes, meter);
                Self::drop_retained_vec(&mut self.status, &mut self.bytes, meter);
                Self::drop_retained_vec(&mut self.charge, &mut self.bytes, meter);
                Self::drop_retained_vec(&mut self.turn, &mut self.bytes, meter);
                self.full_work_used = cold_upper;
                if cold_upper > budget {
                    return Ok(None);
                }
                return Ok(Some(CoverageRefs {
                    consistency_known: false,
                    incomplete: all(classes)?,
                    over_budget: false,
                }));
            }
        }
        self.consistency_known = true;
        let terminology = self.top_op_count == 0 && self.tbox_nominal_count == 0;
        self.terminology_mode = terminology;
        let (base, base_hit) = if terminology && self.assertion_count > 0 {
            if !bottom_hit {
                let l2_sig = std::mem::take(&mut bottom.sig);
                Self::replace_retained(&mut self.layer2_sig, l2_sig, &mut self.bytes, meter);
                meter.free(bottom.in_mod.capacity());
            } else {
                Self::drop_retained_vec(&mut self.layer2_sig, &mut self.bytes, meter);
                meter.free(
                    bottom
                        .sig
                        .capacity()
                        .saturating_add(bottom.in_mod.capacity()),
                );
            }
            drop(bottom);
            let mut t = self.new_extraction(Mode::Bottom, true, &work)?;
            let Some((hit, base_edges)) = self.extract_hits(&mut t, &work) else {
                meter.free(t.sig.capacity().saturating_add(t.in_mod.capacity()));
                return halted_err(&work);
            };
            cold_upper = cold_upper
                .saturating_add(self.indexed_count)
                .saturating_add(mult.saturating_mul(if hit {
                    self.total_trigger_edges
                } else {
                    base_edges
                }));
            (t, hit)
        } else {
            Self::drop_retained_vec(&mut self.layer2_sig, &mut self.bytes, meter);
            if terminology {
                // Cold `terminology_gate` still runs a separate Layer 3 bottom extraction
                // even when `assertion_count == 0`, incurring the full initial scan and
                // base-signature trigger-adjacency checks a second time.
                cold_upper = cold_upper
                    .saturating_add(self.indexed_count)
                    .saturating_add(mult.saturating_mul(if bottom_hit {
                        self.total_trigger_edges
                    } else {
                        bottom_edges
                    }));
            }
            (bottom, bottom_hit)
        };
        self.base_hit = base_hit;
        Self::replace_retained(&mut self.base_sig, base.sig, &mut self.bytes, meter);
        Self::replace_retained(&mut self.base_mod, base.in_mod, &mut self.bytes, meter);
        if base_hit {
            Self::drop_retained_vec(&mut self.status, &mut self.bytes, meter);
            Self::drop_retained_vec(&mut self.charge, &mut self.bytes, meter);
            Self::drop_retained_vec(&mut self.turn, &mut self.bytes, meter);
            self.full_work_used = cold_upper;
            if cold_upper > budget {
                return Ok(None);
            }
            return Ok(Some(CoverageRefs {
                consistency_known: true,
                incomplete: all(classes)?,
                over_budget: false,
            }));
        }
        if cold_upper > budget {
            return Ok(None);
        }
        self.ensure_stamps(meter)?;

        let n_names = self.names.len();
        self.status.clear();
        Self::resize_retained(&mut self.status, n_names, 0, &mut self.bytes, meter)?;
        self.charge.clear();
        Self::resize_retained(&mut self.charge, n_names, 0, &mut self.bytes, meter)?;
        for (e, &in_b) in self.base_sig.iter().enumerate() {
            if in_b {
                self.status[e] = 1;
            }
        }

        self.set_turns(classes, meter)?;
        let mut incomplete: Vec<&'c Class> = Vec::new();
        let mut added_ents: Vec<u32> = Vec::new();
        let mut queue: Vec<u32> = Vec::new();
        for (i, &c) in classes.iter().enumerate() {
            if polled(i, stop) {
                meter.free(
                    added_ents
                        .capacity()
                        .saturating_add(queue.capacity())
                        .saturating_mul(size_of::<u32>()),
                );
                return Err(Stopped::Caller);
            }
            let Some(id) = self.id(c.as_str()) else {
                continue;
            };
            match self.status[id as usize] {
                1 => continue,
                2 => {
                    if !meter.push(&mut incomplete, c) {
                        meter.free(
                            added_ents
                                .capacity()
                                .saturating_add(queue.capacity())
                                .saturating_mul(size_of::<u32>()),
                        );
                        return Err(Stopped::Memory);
                    }
                    continue;
                }
                _ => {}
            }
            let (dirty, popped_edges) =
                self.extend_frozen_class(id, i as u32, &work, &mut added_ents, &mut queue);
            if let Some(h) = work.halted.get()
                && !dirty
            {
                meter.free(
                    added_ents
                        .capacity()
                        .saturating_add(queue.capacity())
                        .saturating_mul(size_of::<u32>()),
                );
                return match h {
                    Halt::Stopped => Err(Stopped::Caller),
                    Halt::Memory => Err(Stopped::Memory),
                    Halt::Budget => Ok(None),
                };
            } else if dirty {
                self.status[id as usize] = 2;
                let share = mult.saturating_mul(popped_edges);
                self.charge[id as usize] = self.charge[id as usize].saturating_add(share);
                cold_upper = cold_upper.saturating_add(share);
                if !meter.push(&mut incomplete, c) {
                    meter.free(
                        added_ents
                            .capacity()
                            .saturating_add(queue.capacity())
                            .saturating_mul(size_of::<u32>()),
                    );
                    return Err(Stopped::Memory);
                }
            } else {
                let mut newly_clean = 0usize;
                for (ai, &e) in added_ents.iter().enumerate() {
                    if polled(ai, stop) {
                        meter.free(
                            added_ents
                                .capacity()
                                .saturating_add(queue.capacity())
                                .saturating_mul(size_of::<u32>()),
                        );
                        return Err(Stopped::Caller);
                    }
                    if self.status[e as usize] == 0 {
                        self.status[e as usize] = 1;
                        self.charge[e as usize] = self.charge[e as usize]
                            .saturating_add(mult.saturating_mul(popped_edges));
                        newly_clean += 1;
                    }
                }
                // each entity found clean holds the bound of this extension, and the class
                // holds it when the extension found nothing new
                if self.status[id as usize] == 0 || newly_clean == 0 {
                    self.charge[id as usize] =
                        self.charge[id as usize].saturating_add(mult.saturating_mul(popped_edges));
                }
                if self.status[id as usize] == 0 {
                    self.status[id as usize] = 1;
                    newly_clean += 1;
                }
                let class_upper = mult.saturating_mul(popped_edges);
                cold_upper =
                    cold_upper.saturating_add(class_upper.saturating_mul(newly_clean.max(1)));
            }
            if cold_upper > budget {
                meter.free(
                    added_ents
                        .capacity()
                        .saturating_add(queue.capacity())
                        .saturating_mul(size_of::<u32>()),
                );
                return Ok(None);
            }
        }
        meter.free(
            added_ents
                .capacity()
                .saturating_add(queue.capacity())
                .saturating_mul(size_of::<u32>()),
        );
        incomplete.sort_unstable();
        incomplete.dedup();
        self.full_work_used = cold_upper;
        Ok(Some(CoverageRefs {
            consistency_known: true,
            incomplete,
            over_budget: false,
        }))
    }

    /// Incrementally updates this [`RetainedCoverage`] for an edit `(added, removed)` and
    /// returns the exact [`CoverageRefs`] matching a fresh [`super::coverage_refs`] run.
    ///
    /// Expects `meter` to be initialized with `self.bytes()` already accounted in its live
    /// balance (unified retained + scratch ledger).
    ///
    /// Returns `Ok(None)` if the cache cannot be updated cleanly or cannot prove the work
    /// bound; the caller drops the cache and falls back to [`super::coverage_refs`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn patch_and_cover<'c>(
        &mut self,
        added: &[&AxiomKind],
        removed: &[&AxiomKind],
        left_out: &[&AxiomKind],
        consistent: bool,
        classes: Vec<&'c Class>,
        budget: usize,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Option<CoverageRefs<'c>>, Stopped> {
        let res = self.patch_and_cover_inner(
            added, removed, left_out, consistent, classes, budget, stop, meter,
        );
        // Settle `meter` to retain `self.bytes() + refs.incomplete` on `Ok(Some(_))`, or
        // `self.bytes()` on `Ok(None)` / `Err(_)` (the caller drops `self` and frees it).
        let kept_refs = res.as_ref().ok().and_then(|o| o.as_ref()).map_or(0, |c| {
            c.incomplete.capacity().saturating_mul(size_of::<&Class>())
        });
        meter.settle(0, 0, self.bytes.saturating_add(kept_refs));
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn patch_and_cover_inner<'c>(
        &mut self,
        added: &[&AxiomKind],
        removed: &[&AxiomKind],
        left_out: &[&AxiomKind],
        consistent: bool,
        mut classes: Vec<&'c Class>,
        budget: usize,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Option<CoverageRefs<'c>>, Stopped> {
        classes.retain(|c| c.as_str() != vocab::OWL_THING && c.as_str() != vocab::OWL_NOTHING);
        if !consistent || left_out.is_empty() {
            return Ok(None);
        }
        let prev_terminology = self.terminology_mode;
        let prev_assertions = self.assertion_count;
        let prev_dups = self.duplicate_count;
        let mut base_invalidated = !self.consistency_known || self.base_hit;
        let mut layer2_invalidated = false;
        let mut any_removed = false;
        let mut touched_triggers: Vec<u32> = Vec::new();
        let mut trigger_poll_steps = 0usize;

        // Apply removals first
        for (i, &k) in removed.iter().enumerate() {
            if polled(i, stop) {
                meter.free(touched_triggers.capacity().saturating_mul(size_of::<u32>()));
                return Err(Stopped::Caller);
            }
            if !Index::indexed(k) {
                continue;
            }
            let removed_slot = match self.remove_axiom(k, stop, meter) {
                Ok(slot) => slot,
                Err(RemoveErr::Missing) => {
                    meter.free(touched_triggers.capacity().saturating_mul(size_of::<u32>()));
                    return Ok(None);
                }
                Err(RemoveErr::Stopped(s)) => {
                    meter.free(touched_triggers.capacity().saturating_mul(size_of::<u32>()));
                    return Err(s);
                }
            };
            let Some((slot_id, slot)) = removed_slot else {
                continue;
            };
            any_removed = true;
            if slot.left
                && let Some(pos) = self.left_slots.iter().position(|&x| x == slot_id)
            {
                self.left_slots.remove(pos);
            }
            if self
                .base_mod
                .get(slot_id as usize)
                .copied()
                .unwrap_or(false)
            {
                base_invalidated = true;
            }
            if slot.empty_pos != NO_EMPTY_POS && (!prev_terminology || !slot.assertion_or_key) {
                base_invalidated = true;
            }
            if prev_terminology && slot.assertion_or_key {
                if self.bottom_hit {
                    layer2_invalidated = true;
                }
                // Removing an assertion when Layer 3 is active does not touch O \ A.
                continue;
            }
            // `slot` stays charged as live scratch on `meter` until dropped at end of scope.
            for &t in &slot.triggers {
                if polled(trigger_poll_steps, stop) {
                    meter.free(touched_triggers.capacity().saturating_mul(size_of::<u32>()));
                    return Err(Stopped::Caller);
                }
                trigger_poll_steps = trigger_poll_steps.saturating_add(1);
                if !meter.push(&mut touched_triggers, t) {
                    meter.free(touched_triggers.capacity().saturating_mul(size_of::<u32>()));
                    return Err(Stopped::Memory);
                }
            }
            drop(slot);
        }

        // Apply additions
        let mut newly_added_slots: Vec<u32> = Vec::new();
        for (i, &k) in added.iter().enumerate() {
            if polled(i, stop) {
                meter.free(
                    touched_triggers
                        .capacity()
                        .saturating_add(newly_added_slots.capacity())
                        .saturating_mul(size_of::<u32>()),
                );
                return Err(Stopped::Caller);
            }
            if !Index::indexed(k) {
                continue;
            }
            if let Some(slot_id) = self.insert_axiom(k, stop, meter)?
                && !meter.push(&mut newly_added_slots, slot_id)
            {
                meter.free(
                    touched_triggers
                        .capacity()
                        .saturating_add(newly_added_slots.capacity())
                        .saturating_mul(size_of::<u32>()),
                );
                return Err(Stopped::Memory);
            }
        }

        // Resize per-entity / per-slot arrays to match any newly interned entities/slots
        self.resize_state(meter)?;

        // Check whether any newly added slot invalidates base, Layer 2, or triggers, and count
        // the exact trigger-adjacency edges added to the retained Layer 2 and Layer 3 base
        // signatures (which a fresh cold pass pops and checks even when the new axiom stays
        // bottom-local for the base).
        let mut added_l2_trigger_edges = 0usize;
        let mut added_l3_trigger_edges = 0usize;
        // whether every added axiom stays local for the base and every clean entity
        // because none of its triggers is one of them, so that no clean extension takes
        // it or pops a longer list (roadmap item 955)
        let mut added_outside_clean = true;
        for (i, &slot_id) in newly_added_slots.iter().enumerate() {
            if polled(i, stop) {
                meter.free(
                    touched_triggers
                        .capacity()
                        .saturating_add(newly_added_slots.capacity())
                        .saturating_mul(size_of::<u32>()),
                );
                return Err(Stopped::Caller);
            }
            let Some(slot) = self.axioms[slot_id as usize].as_ref() else {
                continue;
            };
            if slot.has_empty_trigger()
                || slot
                    .triggers
                    .iter()
                    .any(|&t| self.status.get(t as usize).is_none_or(|&s| s == 1))
            {
                added_outside_clean = false;
            } else {
                debug_assert!(
                    {
                        let has = |iri: &str| {
                            self.id(iri).is_some_and(|e| {
                                self.base_sig.get(e as usize).copied().unwrap_or(false)
                                    || self.status.get(e as usize) == Some(&1)
                            })
                        };
                        bottom_local_with(&slot.kind, &Sig(&has), slot.lits)
                    },
                    "an added axiom with no base or clean trigger is local for every clean extension"
                );
            }
            let active_in_base = !prev_terminology || !slot.assertion_or_key;
            let mut local_for_base = true;
            if active_in_base {
                local_for_base = {
                    let has = |iri: &str| {
                        self.id(iri).is_some_and(|e| {
                            self.base_sig.get(e as usize).copied().unwrap_or(false)
                        })
                    };
                    bottom_local_with(&slot.kind, &Sig(&has), slot.lits)
                };
                if !local_for_base {
                    base_invalidated = true;
                }
            }
            let l2_sig = if !self.layer2_sig.is_empty() {
                &self.layer2_sig
            } else {
                &self.base_sig
            };
            for &t in &slot.triggers {
                if polled(trigger_poll_steps, stop) {
                    meter.free(
                        touched_triggers
                            .capacity()
                            .saturating_add(newly_added_slots.capacity())
                            .saturating_mul(size_of::<u32>()),
                    );
                    return Err(Stopped::Caller);
                }
                trigger_poll_steps = trigger_poll_steps.saturating_add(1);
                if l2_sig.get(t as usize).copied().unwrap_or(false) {
                    added_l2_trigger_edges = added_l2_trigger_edges.saturating_add(1);
                }
                if prev_terminology
                    && !slot.assertion_or_key
                    && self.base_sig.get(t as usize).copied().unwrap_or(false)
                {
                    added_l3_trigger_edges = added_l3_trigger_edges.saturating_add(1);
                }
                if active_in_base && local_for_base && !meter.push(&mut touched_triggers, t) {
                    meter.free(
                        touched_triggers
                            .capacity()
                            .saturating_add(newly_added_slots.capacity())
                            .saturating_mul(size_of::<u32>()),
                    );
                    return Err(Stopped::Memory);
                }
            }
            if prev_terminology
                && !self.bottom_hit
                && (prev_assertions > 0 || slot.assertion_or_key)
            {
                // Layer 2 checks bottom_mod(∅, O), which includes assertions.
                let local_for_l2 = {
                    let has = |iri: &str| {
                        self.id(iri)
                            .is_some_and(|e| l2_sig.get(e as usize).copied().unwrap_or(false))
                    };
                    bottom_local_with(&slot.kind, &Sig(&has), slot.lits)
                };
                if !local_for_l2 {
                    layer2_invalidated = true;
                }
            }
        }
        let gross_added_indexed = newly_added_slots.len();
        let any_added = gross_added_indexed > 0;
        meter.free(
            newly_added_slots
                .capacity()
                .saturating_mul(size_of::<u32>()),
        );
        drop(newly_added_slots);

        // Synchronize left_out marks
        let toggled_left = self.sync_left_out(left_out, stop, meter)?;
        let any_toggled = !toggled_left.is_empty();

        // Whenever Layer 2's consistency verdict relied on `top_mod(∅, O)` (`bottom_hit`),
        // any axiom addition, removal, or exclusion mark change can alter the empty top
        // module and expose or hide an exclusion. Recompute Layer 2 on the patched index.
        if self.bottom_hit && (any_added || any_removed || any_toggled) {
            layer2_invalidated = true;
        }
        // Any exclusion mark toggle when assertions are present can hit `bottom_mod(∅, O)`
        // outside `base_mod` (`O \ A`).
        if any_toggled && (prev_assertions > 0 || self.assertion_count > 0) {
            layer2_invalidated = true;
        }

        if !self.all_left_found {
            meter.free(
                touched_triggers
                    .capacity()
                    .saturating_add(toggled_left.capacity())
                    .saturating_mul(size_of::<u32>()),
            );
            drop((touched_triggers, toggled_left));
            return self.recompute_all(&classes, budget, stop, meter);
        }
        for (i, &s) in toggled_left.iter().enumerate() {
            if polled(i, stop) {
                meter.free(
                    touched_triggers
                        .capacity()
                        .saturating_add(toggled_left.capacity())
                        .saturating_mul(size_of::<u32>()),
                );
                return Err(Stopped::Caller);
            }
            if self.base_mod.get(s as usize).copied().unwrap_or(false) {
                base_invalidated = true;
            }
            if let Some(slot) = self.axioms.get(s as usize).and_then(Option::as_ref) {
                if slot.empty_pos != NO_EMPTY_POS {
                    base_invalidated = true;
                }
                if prev_terminology && slot.assertion_or_key {
                    layer2_invalidated = true;
                }
                for &t in &slot.triggers {
                    if polled(trigger_poll_steps, stop) {
                        meter.free(
                            touched_triggers
                                .capacity()
                                .saturating_add(toggled_left.capacity())
                                .saturating_mul(size_of::<u32>()),
                        );
                        return Err(Stopped::Caller);
                    }
                    trigger_poll_steps = trigger_poll_steps.saturating_add(1);
                    if !meter.push(&mut touched_triggers, t) {
                        meter.free(
                            touched_triggers
                                .capacity()
                                .saturating_add(toggled_left.capacity())
                                .saturating_mul(size_of::<u32>()),
                        );
                        return Err(Stopped::Memory);
                    }
                }
            }
        }
        meter.free(toggled_left.capacity().saturating_mul(size_of::<u32>()));
        drop(toggled_left);

        let new_terminology = self.top_op_count == 0 && self.tbox_nominal_count == 0;
        if new_terminology != prev_terminology
            || base_invalidated
            || layer2_invalidated
            || self.duplicate_count > prev_dups
        {
            meter.free(touched_triggers.capacity().saturating_mul(size_of::<u32>()));
            drop(touched_triggers);
            return self.recompute_all(&classes, budget, stop, meter);
        }

        // Preserve cold bounded results identically: account for both the initial-scan cost
        // and the new base-signature trigger-adjacency checks added to the cold Layer 2 and
        // Layer 3 bottom base passes by newly added axioms (even when they remain bottom-local
        // for the base). Fall back to a fresh deterministic cold pass if the bound exceeds `budget`.
        let mult = self.cold_mult();
        let base_passes = if new_terminology { 2usize } else { 1usize };
        let base_scan_delta = gross_added_indexed
            .saturating_mul(base_passes)
            .saturating_add(mult.saturating_mul(added_l2_trigger_edges))
            .saturating_add(mult.saturating_mul(added_l3_trigger_edges));
        let base_cold_used = self.full_work_used.saturating_add(base_scan_delta);
        if budget < base_cold_used {
            meter.free(touched_triggers.capacity().saturating_mul(size_of::<u32>()));
            return Ok(None);
        }

        // Fast incremental path: base, terminology gate, and Layer 2 consistency are provably
        // unchanged. Bound both backward reachability and incremental re-extraction against
        // the remaining cold-work headroom `budget - base_cold_used`.
        let remaining_budget = budget.saturating_sub(base_cold_used);
        let work = Work {
            done: Cell::new(0),
            budget: remaining_budget,
            stop,
            halted: Cell::new(None),
            meter,
        };

        touched_triggers.sort_unstable();
        touched_triggers.dedup();
        // Bottom modules only grow with the ontology. An edit that only removes axioms
        // and toggles no exclusion therefore leaves every clean class clean, and the
        // share of a clean entity still bounds its cold extension, whose entities and
        // lists only shrink. An edit that only adds axioms whose triggers are neither in
        // the base nor clean leaves every clean extension as it was, since each added
        // axiom is local for the signature of every clean extension, which holds only base
        // and clean entities. Such an edit leaves every dirty class dirty, but its cold
        // extension may grow, so the patch extends the affected dirty classes again, most
        // of which the seed certificate decides. In both cases the patch keeps the status
        // and the share of every clean entity and resets only the affected dirty classes
        // (roadmap item 955).
        let narrowed = !any_toggled
            && ((any_removed && !any_added) || (any_added && !any_removed && added_outside_clean));
        // A patch extends an affected class with the statuses that the classes nothing
        // affected kept, whatever their turn, so a dirty class whose turn comes later does
        // not stop the extension and the seed certificate holds less often than in a pass
        // in class order. Past a quarter of the entities, the pass over every class costs
        // less (roadmap item 955), unless the patch resets only dirty classes.
        let cap = if narrowed {
            usize::MAX
        } else {
            (self.names.len() / 4).max(AFFECTED_FLOOR)
        };
        let affected = self.backward_can_reach(&touched_triggers, cap, &work)?;
        meter.free(touched_triggers.capacity().saturating_mul(size_of::<u32>()));
        drop(touched_triggers);
        let affected = match affected {
            BackwardOutcome::Affected(v) => v,
            BackwardOutcome::OverCap => {
                // Affected closure exceeded threshold: run full extraction on the patched index.
                return self.recompute_all(&classes, budget, stop, meter);
            }
            BackwardOutcome::Budget => return Ok(None),
        };

        // Reset cached status ONLY for entities in `affected`, and take their shares of the
        // bound out of it, since the passes below charge them again. The cold extension of
        // a class that nothing affected pops the same entities with the same lists and
        // meets the same left-out axioms and dirty classes, which an entity it reaches
        // would otherwise have made affected, so its share stays as it was.
        let mut released = 0usize;
        for (i, &e) in affected.iter().enumerate() {
            if polled(i, stop) {
                meter.free(affected.capacity().saturating_mul(size_of::<u32>()));
                return Err(Stopped::Caller);
            }
            if !self.base_sig[e as usize] && (!narrowed || self.status[e as usize] == 2) {
                self.status[e as usize] = 0;
                released = released.saturating_add(std::mem::take(&mut self.charge[e as usize]));
            }
        }
        meter.free(affected.capacity().saturating_mul(size_of::<u32>()));
        drop(affected);
        #[cfg(test)]
        if narrowed {
            NARROWED.with(|c| c.set(c.get() + 1));
        }
        // The class order follows the taxonomy, so an edit may move a dirty class later or
        // take it out of the order, and the classes after it then lose a class that
        // stopped their cold extensions (roadmap item 955).
        released = released.saturating_add(self.reset_reordered(&classes, stop, meter)?);
        let base_cold_used = base_cold_used.saturating_sub(released);
        // the extensions below may use the headroom that the release gave back
        let work = Work {
            done: Cell::new(work.done.get()),
            budget: budget.saturating_sub(base_cold_used),
            stop,
            halted: Cell::new(work.halted.get()),
            meter,
        };

        // Re-extract ONLY classes whose status is 0 (affected or newly introduced).
        let mut inc_cold_upper = 0usize;
        let mut incomplete: Vec<&'c Class> = Vec::new();
        let mut added_ents: Vec<u32> = Vec::new();
        let mut queue: Vec<u32> = Vec::new();
        for (i, &c) in classes.iter().enumerate() {
            if polled(i, stop) {
                meter.free(
                    added_ents
                        .capacity()
                        .saturating_add(queue.capacity())
                        .saturating_mul(size_of::<u32>()),
                );
                return Err(Stopped::Caller);
            }
            let Some(id) = self.id(c.as_str()) else {
                continue;
            };
            match self.status[id as usize] {
                1 => continue,
                2 => {
                    if !meter.push(&mut incomplete, c) {
                        meter.free(
                            added_ents
                                .capacity()
                                .saturating_add(queue.capacity())
                                .saturating_mul(size_of::<u32>()),
                        );
                        return Err(Stopped::Memory);
                    }
                    continue;
                }
                _ => {}
            }
            let (dirty, popped_edges) =
                self.extend_frozen_class(id, i as u32, &work, &mut added_ents, &mut queue);
            if let Some(h) = work.halted.get()
                && !dirty
            {
                meter.free(
                    added_ents
                        .capacity()
                        .saturating_add(queue.capacity())
                        .saturating_mul(size_of::<u32>()),
                );
                return match h {
                    Halt::Stopped => Err(Stopped::Caller),
                    Halt::Memory => Err(Stopped::Memory),
                    // Deterministic budget semantics require a fresh full pass.
                    Halt::Budget => Ok(None),
                };
            }
            if dirty {
                self.status[id as usize] = 2;
                let share = mult.saturating_mul(popped_edges);
                self.charge[id as usize] = self.charge[id as usize].saturating_add(share);
                inc_cold_upper = inc_cold_upper.saturating_add(share);
                if !meter.push(&mut incomplete, c) {
                    meter.free(
                        added_ents
                            .capacity()
                            .saturating_add(queue.capacity())
                            .saturating_mul(size_of::<u32>()),
                    );
                    return Err(Stopped::Memory);
                }
            } else {
                let mut newly_clean = 0usize;
                for (ai, &e) in added_ents.iter().enumerate() {
                    if polled(ai, stop) {
                        meter.free(
                            added_ents
                                .capacity()
                                .saturating_add(queue.capacity())
                                .saturating_mul(size_of::<u32>()),
                        );
                        return Err(Stopped::Caller);
                    }
                    if self.status[e as usize] == 0 {
                        self.status[e as usize] = 1;
                        self.charge[e as usize] = self.charge[e as usize]
                            .saturating_add(mult.saturating_mul(popped_edges));
                        newly_clean += 1;
                    }
                }
                // each entity found clean holds the bound of this extension, and the class
                // holds it when the extension found nothing new
                if self.status[id as usize] == 0 || newly_clean == 0 {
                    self.charge[id as usize] =
                        self.charge[id as usize].saturating_add(mult.saturating_mul(popped_edges));
                }
                if self.status[id as usize] == 0 {
                    self.status[id as usize] = 1;
                    newly_clean += 1;
                }
                let class_upper = mult.saturating_mul(popped_edges);
                inc_cold_upper =
                    inc_cold_upper.saturating_add(class_upper.saturating_mul(newly_clean.max(1)));
            }
            if base_cold_used.saturating_add(inc_cold_upper) > budget {
                meter.free(
                    added_ents
                        .capacity()
                        .saturating_add(queue.capacity())
                        .saturating_mul(size_of::<u32>()),
                );
                return Ok(None);
            }
        }
        meter.free(
            added_ents
                .capacity()
                .saturating_add(queue.capacity())
                .saturating_mul(size_of::<u32>()),
        );
        incomplete.sort_unstable();
        incomplete.dedup();
        // Maintain the sound traversal-order-independent upper bound `cold_work <= full_work_used <= budget`.
        self.full_work_used = base_cold_used.saturating_add(inc_cold_upper);
        Ok(Some(CoverageRefs {
            consistency_known: true,
            incomplete,
            over_budget: false,
        }))
    }

    /// Computes all entities that can reach any seed in `seeds` along the forward
    /// trigger-to-signature dependency graph (via backward BFS in `by_entity`), avoiding
    /// entities already in `base_sig` and axioms in `base_mod` or excluded by
    /// `terminology_mode`. Polls cancellation and charges `work.step()` inside seeding,
    /// incoming adjacency lists, and inner trigger lists (including already-visited triggers).
    fn backward_can_reach(
        &mut self,
        seeds: &[u32],
        cap: usize,
        work: &Work<'_>,
    ) -> Result<BackwardOutcome, Stopped> {
        if seeds.is_empty() {
            return Ok(BackwardOutcome::Affected(Vec::new()));
        }
        if self.stamp == u32::MAX {
            self.sig_stamp.fill(0);
            self.mod_stamp.fill(0);
            self.stamp = 1;
        }
        self.stamp += 1;
        let visit_stamp = self.stamp;
        let mut queue: Vec<u32> = Vec::new();
        let mut out: Vec<u32> = Vec::new();
        let free_scratch = |q: &Vec<u32>, o: &Vec<u32>| {
            work.meter.free(
                q.capacity()
                    .saturating_add(o.capacity())
                    .saturating_mul(size_of::<u32>()),
            );
        };
        let halt_err = || match work.halted.get() {
            Some(Halt::Stopped) => Err(Stopped::Caller),
            Some(Halt::Memory) => Err(Stopped::Memory),
            Some(Halt::Budget) | None => Ok(BackwardOutcome::Budget),
        };
        for &s in seeds {
            if !work.step() {
                free_scratch(&queue, &out);
                return halt_err();
            }
            if self.base_sig.get(s as usize).copied().unwrap_or(false) {
                continue;
            }
            if self.sig_stamp[s as usize] != visit_stamp {
                self.sig_stamp[s as usize] = visit_stamp;
                if !work.meter.push(&mut queue, s) || !work.meter.push(&mut out, s) {
                    free_scratch(&queue, &out);
                    return Err(Stopped::Memory);
                }
            }
        }
        while let Some(e) = queue.pop() {
            for idx in 0..self.by_entity[e as usize].len() {
                if !work.step() {
                    free_scratch(&queue, &out);
                    return halt_err();
                }
                let (slot_id, _) = self.by_entity[e as usize][idx];
                if self
                    .base_mod
                    .get(slot_id as usize)
                    .copied()
                    .unwrap_or(false)
                {
                    continue;
                }
                let Some(slot) = self.axioms[slot_id as usize].as_ref() else {
                    continue;
                };
                if self.terminology_mode && slot.assertion_or_key {
                    continue;
                }
                for ti in 0..slot.triggers.len() {
                    if !work.step() {
                        free_scratch(&queue, &out);
                        return halt_err();
                    }
                    let t = slot.triggers[ti];
                    if self.base_sig.get(t as usize).copied().unwrap_or(false) {
                        continue;
                    }
                    if self.sig_stamp[t as usize] != visit_stamp {
                        self.sig_stamp[t as usize] = visit_stamp;
                        if out.len() >= cap {
                            free_scratch(&queue, &out);
                            return Ok(BackwardOutcome::OverCap);
                        }
                        if !work.meter.push(&mut queue, t) || !work.meter.push(&mut out, t) {
                            free_scratch(&queue, &out);
                            return Err(Stopped::Memory);
                        }
                    }
                }
            }
        }
        work.meter
            .free(queue.capacity().saturating_mul(size_of::<u32>()));
        Ok(BackwardOutcome::Affected(out))
    }

    fn ensure_stamps(&mut self, meter: &Meter<'_>) -> Result<(), Stopped> {
        let n_names = self.names.len();
        let n_axioms = self.axioms.len();
        self.sig_stamp.clear();
        self.mod_stamp.clear();
        Self::resize_retained(&mut self.sig_stamp, n_names, 0, &mut self.bytes, meter)?;
        Self::resize_retained(&mut self.mod_stamp, n_axioms, 0, &mut self.bytes, meter)?;
        self.stamp = 1;
        Ok(())
    }

    fn resize_state(&mut self, meter: &Meter<'_>) -> Result<(), Stopped> {
        let n_names = self.names.len();
        let n_axioms = self.axioms.len();
        if self.base_sig.len() < n_names {
            Self::resize_retained(&mut self.base_sig, n_names, false, &mut self.bytes, meter)?;
        }
        if self.base_mod.len() < n_axioms {
            Self::resize_retained(&mut self.base_mod, n_axioms, false, &mut self.bytes, meter)?;
        }
        if !self.layer2_sig.is_empty() && self.layer2_sig.len() < n_names {
            Self::resize_retained(&mut self.layer2_sig, n_names, false, &mut self.bytes, meter)?;
        }
        if self.status.len() < n_names {
            Self::resize_retained(&mut self.status, n_names, 0, &mut self.bytes, meter)?;
        }
        if self.charge.len() < n_names {
            Self::resize_retained(&mut self.charge, n_names, 0, &mut self.bytes, meter)?;
        }
        if self.turn.len() < n_names {
            Self::resize_retained(&mut self.turn, n_names, u32::MAX, &mut self.bytes, meter)?;
        }
        if self.sig_stamp.len() < n_names {
            Self::resize_retained(&mut self.sig_stamp, n_names, 0, &mut self.bytes, meter)?;
        }
        if self.mod_stamp.len() < n_axioms {
            Self::resize_retained(&mut self.mod_stamp, n_axioms, 0, &mut self.bytes, meter)?;
        }
        Ok(())
    }

    fn new_extraction(
        &self,
        mode: Mode,
        terminology_only: bool,
        work: &Work<'_>,
    ) -> Result<BaseExtraction, Stopped> {
        let bytes = self.names.len().saturating_add(self.axioms.len());
        if !work.grow(bytes) {
            return Err(Stopped::Memory);
        }
        Ok(BaseExtraction {
            mode,
            terminology_only,
            sig: vec![false; self.names.len()],
            in_mod: vec![false; self.axioms.len()],
        })
    }

    /// Runs an unfrozen extraction from the empty signature; returns `Some((hit_left, popped_edges))`
    /// where `popped_edges` is the sum of adjacency lengths over entities popped from the queue,
    /// or `None` if `work` halted before hitting a left-out axiom.
    fn extract_hits(&self, x: &mut BaseExtraction, work: &Work<'_>) -> Option<(bool, usize)> {
        let mut queue: Vec<u32> = Vec::new();
        let mut hit = false;
        let mut popped_edges = 0usize;
        let mut poll_steps = 0usize;
        (|| {
            if work.halted.get().is_some() {
                return;
            }
            match x.mode {
                Mode::Bottom => {
                    for &j in &self.empty_triggers {
                        if !self.take_base(
                            x,
                            j as usize,
                            work,
                            &mut queue,
                            &mut hit,
                            &mut poll_steps,
                        ) {
                            return;
                        }
                    }
                }
                Mode::Top => {
                    for j in 0..self.axioms.len() {
                        if self.axioms[j].is_none() {
                            if polled(poll_steps, work.stop) {
                                work.halted.set(Some(Halt::Stopped));
                                return;
                            }
                            poll_steps = poll_steps.saturating_add(1);
                            continue;
                        }
                        if !self.take_base(x, j, work, &mut queue, &mut hit, &mut poll_steps) {
                            return;
                        }
                    }
                }
            }
            let lists = match x.mode {
                Mode::Bottom => &self.by_trigger,
                Mode::Top => &self.by_entity,
            };
            while let Some(e) = queue.pop() {
                let adj = &lists[e as usize];
                popped_edges = popped_edges.saturating_add(adj.len());
                for &(j, _) in adj {
                    if !self.take_base(x, j as usize, work, &mut queue, &mut hit, &mut poll_steps) {
                        return;
                    }
                }
            }
        })();
        work.meter
            .free(queue.capacity().saturating_mul(size_of::<u32>()));
        if !hit && work.halted.get().is_some() {
            None
        } else {
            Some((hit, popped_edges))
        }
    }

    fn take_base(
        &self,
        x: &mut BaseExtraction,
        j: usize,
        work: &Work<'_>,
        queue: &mut Vec<u32>,
        hit: &mut bool,
        poll_steps: &mut usize,
    ) -> bool {
        if x.in_mod[j] {
            if polled(*poll_steps, work.stop) {
                work.halted.set(Some(Halt::Stopped));
                return false;
            }
            *poll_steps = poll_steps.saturating_add(1);
            return true;
        }
        let Some(slot) = self.axioms[j].as_ref() else {
            if polled(*poll_steps, work.stop) {
                work.halted.set(Some(Halt::Stopped));
                return false;
            }
            *poll_steps = poll_steps.saturating_add(1);
            return true;
        };
        if x.terminology_only && slot.assertion_or_key {
            if polled(*poll_steps, work.stop) {
                work.halted.set(Some(Halt::Stopped));
                return false;
            }
            *poll_steps = poll_steps.saturating_add(1);
            return true;
        }
        if !work.step() {
            return false;
        }
        if x.mode == Mode::Bottom
            && let Some(alts) = &slot.needs
            && !alts
                .iter()
                .any(|set| set.iter().all(|&e| x.sig[e as usize]))
        {
            return true;
        }
        let is_local = {
            let has = |iri: &str| self.id(iri).is_some_and(|e| x.sig[e as usize]);
            match x.mode {
                Mode::Bottom => bottom_local_with(&slot.kind, &Sig(&has), slot.lits),
                Mode::Top => top_local_with(&slot.kind, &Sig(&has), slot.lits),
            }
        };
        if is_local {
            return true;
        }
        if slot.left {
            *hit = true;
            return false;
        }
        x.in_mod[j] = true;
        for &e in &slot.sig {
            if polled(*poll_steps, work.stop) {
                work.halted.set(Some(Halt::Stopped));
                return false;
            }
            *poll_steps = poll_steps.saturating_add(1);
            if x.sig[e as usize] {
                continue;
            }
            x.sig[e as usize] = true;
            if !work.push(queue, e) {
                return false;
            }
        }
        true
    }

    /// Sets [`Self::turn`] to the class order of a pass over `classes`.
    fn set_turns(&mut self, classes: &[&Class], meter: &Meter<'_>) -> Result<(), Stopped> {
        let n_names = self.names.len();
        if self.turn.len() < n_names {
            Self::resize_retained(&mut self.turn, n_names, u32::MAX, &mut self.bytes, meter)?;
        }
        self.turn.fill(u32::MAX);
        for (i, c) in classes.iter().enumerate() {
            if let Some(id) = self.id(c.as_str()) {
                let t = &mut self.turn[id as usize];
                *t = (*t).min(u32::try_from(i).unwrap_or(u32::MAX));
            }
        }
        Ok(())
    }

    /// Sets [`Self::turn`] to the class order of a patch over `classes` and resets each
    /// dirty class that a dirty class before it in the last pass's order no longer
    /// precedes, together with each dirty class that the last pass did not order, and
    /// returns their shares. The share of a dirty class bounds a cold extension that
    /// stops at the dirty classes before it, so it holds while each of them stays dirty
    /// and before it. A class the edit affects has its share released already, and a
    /// dirty class before a class that nothing affected stays dirty, since that class
    /// reaches it and would otherwise be affected too. A dirty class that the new order
    /// moves earlier only stops the cold extension sooner. The patch extends the reset
    /// classes again in the new order (roadmap item 955).
    fn reset_reordered(
        &mut self,
        classes: &[&Class],
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<usize, Stopped> {
        let mut released = 0usize;
        let mut span = 0usize;
        for e in 0..self.status.len() {
            if polled(e, stop) {
                return Err(Stopped::Caller);
            }
            if self.status[e] != 2 {
                continue;
            }
            match self.turn.get(e).copied().unwrap_or(u32::MAX) {
                u32::MAX => {
                    self.status[e] = 0;
                    released = released.saturating_add(std::mem::take(&mut self.charge[e]));
                }
                t => span = span.max(t as usize + 1),
            }
        }
        // the dirty classes by their turn in the last pass, where distinct classes have
        // distinct turns
        let bytes = span.saturating_mul(size_of::<u32>());
        if !meter.grow(bytes) {
            return Err(Stopped::Memory);
        }
        let mut by_turn = vec![u32::MAX; span];
        for e in 0..self.status.len() {
            if polled(e, stop) {
                meter.free(bytes);
                return Err(Stopped::Caller);
            }
            if self.status[e] == 2 {
                by_turn[self.turn[e] as usize] = e as u32;
            }
        }
        if let Err(s) = self.set_turns(classes, meter) {
            meter.free(bytes);
            return Err(s);
        }
        // the latest new turn of the dirty classes before, `u32::MAX` once one has left
        // the order
        let mut latest: Option<u32> = None;
        for (i, &e) in by_turn.iter().enumerate() {
            if polled(i, stop) {
                meter.free(bytes);
                return Err(Stopped::Caller);
            }
            if e == u32::MAX {
                continue;
            }
            let now = self.turn[e as usize];
            if now == u32::MAX || latest.is_some_and(|l| l > now) {
                self.status[e as usize] = 0;
                released = released.saturating_add(std::mem::take(&mut self.charge[e as usize]));
            }
            latest = Some(latest.map_or(now, |l| l.max(now)));
        }
        meter.free(bytes);
        drop(by_turn);
        Ok(released)
    }

    /// Whether `x` is a dirty class whose turn came before the turn `cur`, which a cold
    /// extension at turn `cur` meets as dirty.
    fn dirty_before(&self, x: u32, cur: u32) -> bool {
        self.status[x as usize] == 2 && self.turn.get(x as usize).is_some_and(|&t| t < cur)
    }

    /// Whether the list of `seed_id` holds an axiom that ends the cold extension of the
    /// seed inside the scan of that list in every order of the list: outside the base
    /// module, not left out of a terminology run as an assertion or key, not local for
    /// the base signature and the seed alone (the signature that `stamp` marks when it is
    /// called), and left out or naming an entity outside the base with `status == 2`.
    /// `None` when the work of the pass halted.
    ///
    /// The scan counts each axiom of the list and each entity it reads as a step of the
    /// pass, which polls the caller's stop, since the seeds of a wide conjunction each
    /// read its whole signature.
    fn seed_certificate(
        &self,
        seed_id: u32,
        cur: u32,
        stamp: u32,
        work: &Work<'_>,
    ) -> Option<bool> {
        let terminology_only = self.terminology_mode;
        let in_sig = |x: u32| self.base_sig[x as usize] || self.sig_stamp[x as usize] == stamp;
        for &(j, _) in &self.by_trigger[seed_id as usize] {
            if !work.step() {
                return None;
            }
            let j = j as usize;
            if self.base_mod[j] {
                continue;
            }
            let Some(slot) = self.axioms[j].as_ref() else {
                continue;
            };
            if terminology_only && slot.assertion_or_key {
                continue;
            }
            // an axiom none of whose alternatives the base and the seed hold is local
            if let Some(alts) = &slot.needs {
                let mut held = false;
                for set in alts.iter() {
                    let mut all = true;
                    for &x in set.iter() {
                        if !work.step() {
                            return None;
                        }
                        #[cfg(test)]
                        SEED_READS.with(|c| c.set(c.get() + 1));
                        if !in_sig(x) {
                            all = false;
                            break;
                        }
                    }
                    if all {
                        held = true;
                        break;
                    }
                }
                if !held {
                    continue;
                }
            }
            // a left-out axiom ends the extension whatever it names
            if !slot.left {
                let mut names_dirty = false;
                for &x in slot.sig.iter() {
                    if !work.step() {
                        return None;
                    }
                    #[cfg(test)]
                    SEED_READS.with(|c| c.set(c.get() + 1));
                    if !self.base_sig[x as usize] && x != seed_id && self.dirty_before(x, cur) {
                        names_dirty = true;
                        break;
                    }
                }
                if !names_dirty {
                    continue;
                }
            }
            let has = |iri: &str| self.ids.get(iri).is_some_and(|&x| in_sig(x));
            if !bottom_local_with(&slot.kind, &Sig(&has), slot.lits) {
                return Some(true);
            }
        }
        Some(false)
    }

    /// Extends the frozen base module with single class entity `seed_id`. Populates
    /// `added_ents` with the non-base entities added during this extension. Returns
    /// `(dirty, popped_trigger_edges)` where `popped_trigger_edges` is the sum of
    /// `by_trigger[e].len()` across all entities popped from `queue`.
    ///
    /// The class is dirty when the extension reaches a left-out axiom or an entity with
    /// `status == 2`, where the cold pass ([`super::coverage_refs`]) stops. A dirty
    /// extension does not stop there. It goes on without the left-out axiom or the
    /// entity, so that it pops every entity the cold extension of the class can pop in
    /// any order of its lists before it stops, and `popped_trigger_edges` bounds the
    /// cold extension's work by an amount that no order changes. The bound used to be
    /// every trigger edge of the index for each dirty class, which passed the work
    /// budget on the Gene Ontology after about 1,250 of its 18,605 dirty classes, so the
    /// retained coverage was never kept there (roadmap item 955).
    fn extend_frozen_class(
        &mut self,
        seed_id: u32,
        cur: u32,
        work: &Work<'_>,
        added_ents: &mut Vec<u32>,
        queue: &mut Vec<u32>,
    ) -> (bool, usize) {
        if work.halted.get().is_some() {
            return (false, 0);
        }
        if self.stamp == u32::MAX {
            self.sig_stamp.fill(0);
            self.mod_stamp.fill(0);
            self.stamp = 1;
        }
        self.stamp += 1;
        let stamp = self.stamp;
        added_ents.clear();
        queue.clear();

        if self.status[seed_id as usize] == 2 {
            return (true, 0);
        }
        let mut dirty = false;
        if !self.base_sig[seed_id as usize] {
            if !work.push(added_ents, seed_id) || !work.push(queue, seed_id) {
                return (false, 0);
            }
            self.sig_stamp[seed_id as usize] = stamp;
            // The cold extension pops the seed first and checks its whole list before it
            // pops anything else. An axiom of the list outside the base module that is not
            // local for the base and the seed alone stays not local however the cold
            // extension grows the signature before it reaches the axiom, so the cold
            // extension stops there at the latest when the axiom is left out or names an
            // entity outside the base that a dirty class names. Its work is then at most
            // the length of the seed's list in every order of the list, which is the
            // charge, and the class is dirty without the closure below.
            match self.seed_certificate(seed_id, cur, stamp, work) {
                Some(true) => {
                    #[cfg(test)]
                    CERTIFIED.with(|c| c.set(c.get() + 1));
                    return (true, self.by_trigger[seed_id as usize].len());
                }
                Some(false) => {}
                None => return (false, 0),
            }
        }

        let terminology_only = self.terminology_mode;
        let mut popped_edges = 0usize;
        let mut poll_steps = 0usize;
        while let Some(e) = queue.pop() {
            let adj_len = self.by_trigger[e as usize].len();
            popped_edges = popped_edges.saturating_add(adj_len);
            for idx in 0..adj_len {
                let (j_u32, _) = self.by_trigger[e as usize][idx];
                let j = j_u32 as usize;
                if self.base_mod[j] || self.mod_stamp[j] == stamp {
                    if polled(poll_steps, work.stop) {
                        work.halted.set(Some(Halt::Stopped));
                        return (false, popped_edges);
                    }
                    poll_steps = poll_steps.saturating_add(1);
                    continue;
                }
                let Some(slot) = self.axioms[j].as_ref() else {
                    if polled(poll_steps, work.stop) {
                        work.halted.set(Some(Halt::Stopped));
                        return (false, popped_edges);
                    }
                    poll_steps = poll_steps.saturating_add(1);
                    continue;
                };
                if terminology_only && slot.assertion_or_key {
                    if polled(poll_steps, work.stop) {
                        work.halted.set(Some(Halt::Stopped));
                        return (false, popped_edges);
                    }
                    poll_steps = poll_steps.saturating_add(1);
                    continue;
                }
                if !work.step() {
                    return (false, popped_edges);
                }
                if let Some(alts) = &slot.needs
                    && !alts.iter().any(|set| {
                        set.iter().all(|&x| {
                            self.base_sig[x as usize] || self.sig_stamp[x as usize] == stamp
                        })
                    })
                {
                    continue;
                }
                let is_local = {
                    let has = |iri: &str| {
                        self.ids.get(iri).is_some_and(|&x| {
                            self.base_sig[x as usize] || self.sig_stamp[x as usize] == stamp
                        })
                    };
                    bottom_local_with(&slot.kind, &Sig(&has), slot.lits)
                };
                if is_local {
                    continue;
                }
                if slot.left {
                    // the cold extension stops at this axiom, so it takes none of the
                    // entities this one would add
                    dirty = true;
                    continue;
                }
                self.mod_stamp[j] = stamp;
                for si in 0..slot.sig.len() {
                    if polled(poll_steps, work.stop) {
                        work.halted.set(Some(Halt::Stopped));
                        return (false, popped_edges);
                    }
                    poll_steps = poll_steps.saturating_add(1);
                    let x = slot.sig[si];
                    if self.base_sig[x as usize] || self.sig_stamp[x as usize] == stamp {
                        continue;
                    }
                    if self.dirty_before(x, cur) {
                        // the cold extension stops before it adds the entity
                        dirty = true;
                        continue;
                    }
                    if !work.push(added_ents, x) || !work.push(queue, x) {
                        return (false, popped_edges);
                    }
                    self.sig_stamp[x as usize] = stamp;
                }
            }
        }
        (dirty, popped_edges)
    }
}

/// Keeps a removed [`Slot`]'s heap payload charged as live scratch on `meter` until the
/// caller finishes inspecting its triggers and drops it (deallocating the `Slot` first).
struct RemovedSlot<'m, 'a> {
    slot: Option<Slot>,
    bytes: usize,
    meter: &'m Meter<'a>,
}

impl<'m, 'a> RemovedSlot<'m, 'a> {
    fn new(slot: Slot, bytes: usize, meter: &'m Meter<'a>) -> Self {
        Self {
            slot: Some(slot),
            bytes,
            meter,
        }
    }
}

impl std::ops::Deref for RemovedSlot<'_, '_> {
    type Target = Slot;

    fn deref(&self) -> &Slot {
        self.slot.as_ref().expect("RemovedSlot alive until Drop")
    }
}

impl Drop for RemovedSlot<'_, '_> {
    fn drop(&mut self) {
        drop(self.slot.take());
        self.meter.free(self.bytes);
    }
}

enum RemoveErr {
    Missing,
    Stopped(Stopped),
}

enum BackwardOutcome {
    Affected(Vec<u32>),
    OverCap,
    Budget,
}

struct BaseExtraction {
    mode: Mode,
    terminology_only: bool,
    sig: Vec<bool>,
    in_mod: Vec<bool>,
}

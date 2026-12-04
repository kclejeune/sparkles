//! Incremental bottom-locality coverage maintenance for [`super::coverage_refs`].
//!
//! A kept classification that leaves axioms out would otherwise rebuild the full locality
//! index and re-extract bottom-locality modules for every class on every edit.
//! [`RetainedCoverage`] persists the mutable locality index, the frozen base module
//! (`bottom_mod(∅)`), and per-entity clean/dirty status across edits. On an edit
//! `(added, removed)`, it patches the index in `O(|added| + |removed|)` time and computes
//! the exact set of entities that can reach any trigger of a changed or toggled left-out
//! axiom via backward traversal of the entity-to-trigger dependency graph, re-extracting
//! only those affected classes. Whenever the base module, terminology gate, consistency
//! verdict, or work budget is affected, it cleanly falls back to recomputing on the
//! patched index or a full fresh pass.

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

/// Maximum fraction of entities (with floor) allowed in the backward affected closure
/// before falling back to a full re-extraction pass on the retained index.
const AFFECTED_FLOOR: usize = 4096;

/// One logical non-declaration axiom stored in [`RetainedCoverage`].
struct Slot {
    kind: Arc<AxiomKind>,
    sig: Vec<u32>,
    triggers: Vec<u32>,
    needs: Option<Vec<Vec<u32>>>,
    lits: Lits,
    assertion_or_key: bool,
    names_nominal: bool,
    left: bool,
    in_empty_triggers: bool,
}

impl Slot {
    fn has_empty_trigger(&self) -> bool {
        match &self.needs {
            None => true,
            Some(alts) => alts.iter().any(Vec::is_empty),
        }
    }

    fn bytes(&self) -> usize {
        let needs_bytes = match &self.needs {
            None => 0,
            Some(alts) => alts
                .capacity()
                .saturating_mul(size_of::<Vec<u32>>())
                .saturating_add(
                    alts.iter()
                        .map(|s| s.capacity().saturating_mul(size_of::<u32>()))
                        .fold(0usize, usize::saturating_add),
                ),
        };
        size_of::<Slot>()
            .saturating_add(size_of::<AxiomKind>())
            .saturating_add(axiom_retained_heap_bytes(&self.kind))
            .saturating_add(self.sig.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.triggers.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(needs_bytes)
    }
}

/// Retained mutable locality index and coverage state for incremental edits.
pub(crate) struct RetainedCoverage {
    axioms: Vec<Option<Slot>>,
    free_slots: Vec<u32>,
    axiom_map: FxHashMap<Arc<AxiomKind>, (u32, u32)>,
    ids: FxHashMap<Arc<str>, u32>,
    names: Vec<Arc<str>>,
    by_trigger: Vec<Vec<u32>>,
    by_entity: Vec<Vec<u32>>,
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
    /// Estimated heap bytes retained by this struct.
    bytes: usize,
}

impl RetainedCoverage {
    /// Estimated retained heap bytes of this incremental coverage cache.
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    fn compute_bytes(&self) -> usize {
        let mut total = size_of::<Self>()
            .saturating_add(
                self.axioms
                    .capacity()
                    .saturating_mul(size_of::<Option<Slot>>()),
            )
            .saturating_add(self.free_slots.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(hash_table_size(
                self.axiom_map.capacity(),
                size_of::<(Arc<AxiomKind>, (u32, u32))>(),
            ))
            .saturating_add(hash_table_size(
                self.ids.capacity(),
                size_of::<(Arc<str>, u32)>(),
            ))
            .saturating_add(self.names.capacity().saturating_mul(size_of::<Arc<str>>()))
            .saturating_add(
                self.by_trigger
                    .capacity()
                    .saturating_mul(size_of::<Vec<u32>>()),
            )
            .saturating_add(
                self.by_entity
                    .capacity()
                    .saturating_mul(size_of::<Vec<u32>>()),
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
            .saturating_add(self.status.capacity());
        for s in self.axioms.iter().flatten() {
            total = total.saturating_add(s.bytes());
        }
        for name in &self.names {
            // Arc<str> inner allocation (refcounts + UTF-8 bytes)
            total = total.saturating_add(16usize.saturating_add(name.len()));
        }
        for list in &self.by_trigger {
            total = total.saturating_add(list.capacity().saturating_mul(size_of::<u32>()));
        }
        for list in &self.by_entity {
            total = total.saturating_add(list.capacity().saturating_mul(size_of::<u32>()));
        }
        total
    }

    fn id(&self, iri: &str) -> Option<u32> {
        self.ids.get(iri).copied()
    }

    fn intern_entity(&mut self, iri: &str, meter: &Meter<'_>) -> Result<u32, Stopped> {
        if let Some(&id) = self.ids.get(iri) {
            return Ok(id);
        }
        // One Arc<str> allocation shared between `ids` and `names`.
        if !meter.grow(16usize.saturating_add(iri.len())) {
            return Err(Stopped::Memory);
        }
        let id = u32::try_from(self.names.len()).map_err(|_| Stopped::Memory)?;
        let arc: Arc<str> = Arc::from(iri);
        if !meter.push(&mut self.names, Arc::clone(&arc)) {
            return Err(Stopped::Memory);
        }
        if !meter.push(&mut self.by_entity, Vec::new()) {
            return Err(Stopped::Memory);
        }
        if !meter.push(&mut self.by_trigger, Vec::new()) {
            return Err(Stopped::Memory);
        }
        if self.ids.len() == self.ids.capacity() {
            let cap = self.ids.capacity();
            let entry = size_of::<(Arc<str>, u32)>();
            let old = hash_table_size(cap, entry);
            let new = next_hash_table_bytes(cap, entry).unwrap_or(usize::MAX);
            if !meter.regrow(old, new) {
                return Err(Stopped::Memory);
            }
        }
        self.ids.insert(arc, id);
        Ok(id)
    }

    /// Inserts one logical non-declaration axiom `k` into the mutable index.
    /// Returns `Ok(Some(slot_id))` when a new distinct axiom slot was created,
    /// or `Ok(None)` when `k` was already present (its multiplicity was incremented).
    fn insert_axiom(&mut self, k: &AxiomKind, meter: &Meter<'_>) -> Result<Option<u32>, Stopped> {
        if let Some((_, count)) = self.axiom_map.get_mut(k) {
            *count = count.saturating_add(1);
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
            if !meter.push(&mut self.axioms, None) {
                return Err(Stopped::Memory);
            }
            next
        };

        let mut has_top_op = false;
        if !meter.grow(s.0.len().saturating_mul(size_of::<u32>())) {
            meter.free(walk);
            self.free_slots.push(slot_id);
            return Err(Stopped::Memory);
        }
        let mut sig = Vec::with_capacity(s.0.len());
        for e in s.0 {
            let iri = e.iri().as_str();
            if iri == vocab::OWL_TOP_OBJECT_PROPERTY {
                has_top_op = true;
            }
            let id = match self.intern_entity(iri, meter) {
                Ok(id) => id,
                Err(err) => {
                    meter.free(walk);
                    return Err(err);
                }
            };
            if !sig.contains(&id) {
                sig.push(id);
                if !meter.push(&mut self.by_entity[id as usize], slot_id) {
                    meter.free(walk);
                    return Err(Stopped::Memory);
                }
            }
        }

        let needs = match alts {
            None => None,
            Some(alts) => {
                let kept = |set: &Vec<&str>| set.iter().all(|iri| self.ids.contains_key(*iri));
                let bytes = alts
                    .len()
                    .saturating_mul(size_of::<Vec<u32>>())
                    .saturating_add(
                        alts.iter()
                            .filter(|set| kept(set))
                            .map(|set| set.len().saturating_mul(size_of::<u32>()))
                            .fold(0usize, usize::saturating_add),
                    );
                if !meter.grow(bytes) {
                    meter.free(walk);
                    return Err(Stopped::Memory);
                }
                let mut out: Vec<Vec<u32>> = Vec::with_capacity(alts.len());
                for set in alts.iter().filter(|set| kept(set)) {
                    let mut ids = Vec::with_capacity(set.len());
                    ids.extend(set.iter().map(|iri| self.ids[*iri]));
                    out.push(ids);
                }
                Some(out)
            }
        };

        let mut triggers = Vec::new();
        for iri in deps {
            if let Some(&id) = self.ids.get(iri) {
                if !meter.push(&mut triggers, id) {
                    meter.free(walk);
                    return Err(Stopped::Memory);
                }
                if !meter.push(&mut self.by_trigger[id as usize], slot_id) {
                    meter.free(walk);
                    return Err(Stopped::Memory);
                }
            }
        }

        let is_assertion = assertion_or_key(k);
        let has_nom = names_nominal(k);
        let kind_bytes = size_of::<AxiomKind>().saturating_add(axiom_retained_heap_bytes(k));
        if !meter.grow(kind_bytes) {
            meter.free(walk);
            return Err(Stopped::Memory);
        }
        let kind = Arc::new(k.clone());
        if self.axiom_map.len() == self.axiom_map.capacity() {
            let cap = self.axiom_map.capacity();
            let entry = size_of::<(Arc<AxiomKind>, (u32, u32))>();
            let old = hash_table_size(cap, entry);
            let new = next_hash_table_bytes(cap, entry).unwrap_or(usize::MAX);
            if !meter.regrow(old, new) {
                meter.free(walk);
                return Err(Stopped::Memory);
            }
        }
        self.axiom_map.insert(Arc::clone(&kind), (slot_id, 1));

        let mut slot = Slot {
            kind,
            sig,
            triggers,
            needs,
            lits,
            assertion_or_key: is_assertion,
            names_nominal: has_nom,
            left: false,
            in_empty_triggers: false,
        };
        if slot.has_empty_trigger() {
            slot.in_empty_triggers = true;
            if !meter.push(&mut self.empty_triggers, slot_id) {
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

    /// Removes one occurrence of logical non-declaration axiom `k`.
    /// Returns `Ok(Some(removed_slot))` if the axiom was completely removed,
    /// `Ok(None)` if multiplicity remained > 0, or `Err(())` if `k` was not found.
    fn remove_axiom(&mut self, k: &AxiomKind) -> Result<Option<(u32, Slot)>, ()> {
        let Some((slot_id, count)) = self.axiom_map.get_mut(k) else {
            return Err(());
        };
        if *count > 1 {
            *count -= 1;
            return Ok(None);
        }
        let slot_id = *slot_id;
        self.axiom_map.remove(k);
        let slot = self.axioms[slot_id as usize].take().ok_or(())?;
        self.free_slots.push(slot_id);

        for &e in &slot.sig {
            let list = &mut self.by_entity[e as usize];
            if let Some(pos) = list.iter().position(|&x| x == slot_id) {
                list.swap_remove(pos);
            }
        }
        for &t in &slot.triggers {
            let list = &mut self.by_trigger[t as usize];
            if let Some(pos) = list.iter().position(|&x| x == slot_id) {
                list.swap_remove(pos);
            }
        }
        if slot.in_empty_triggers
            && let Some(pos) = self.empty_triggers.iter().position(|&x| x == slot_id)
        {
            self.empty_triggers.swap_remove(pos);
        }
        if let Some(top_op_id) = self.id(vocab::OWL_TOP_OBJECT_PROPERTY)
            && slot.sig.contains(&top_op_id)
        {
            self.top_op_count = self.top_op_count.saturating_sub(1);
        }
        if slot.assertion_or_key {
            self.assertion_count = self.assertion_count.saturating_sub(1);
        } else if slot.names_nominal {
            self.tbox_nominal_count = self.tbox_nominal_count.saturating_sub(1);
        }
        Ok(Some((slot_id, slot)))
    }

    /// Builds a fresh [`RetainedCoverage`] from `axioms` and runs the full coverage pass.
    /// Returns `(Some(cov), refs)` when the cache is valid and did not hit `over_budget`,
    /// or `(None, refs)` when the pass is trivial, inconsistent, or hit `over_budget`.
    pub(crate) fn build_and_cover<'c>(
        axioms: &[&AxiomKind],
        left_out: &[&AxiomKind],
        consistent: bool,
        classes: Vec<&'c Class>,
        budget: usize,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<(Option<RetainedCoverage>, CoverageRefs<'c>), Stopped> {
        let given = classes.capacity().saturating_mul(size_of::<&Class>());
        let mark = meter.mark();
        let res =
            Self::build_and_cover_inner(axioms, left_out, consistent, classes, budget, stop, meter);
        let kept = res.as_ref().map_or(0, |(_, c)| {
            c.incomplete.capacity().saturating_mul(size_of::<&Class>())
        });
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
    ) -> Result<(Option<RetainedCoverage>, CoverageRefs<'c>), Stopped> {
        classes.retain(|c| c.as_str() != vocab::OWL_THING && c.as_str() != vocab::OWL_NOTHING);
        if !consistent || left_out.is_empty() {
            return Ok((
                None,
                CoverageRefs {
                    consistency_known: true,
                    ..CoverageRefs::default()
                },
            ));
        }
        let mut cov = RetainedCoverage {
            axioms: Vec::new(),
            free_slots: Vec::new(),
            axiom_map: FxHashMap::default(),
            ids: FxHashMap::default(),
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
            bytes: 0,
        };
        for (i, &k) in axioms.iter().enumerate() {
            if polled(i, stop) {
                return Err(Stopped::Caller);
            }
            if Index::indexed(k) {
                let _ = cov.insert_axiom(k, meter)?;
            }
        }
        cov.sync_left_out(left_out, stop, meter)?;
        let out = cov.recompute_all(&classes, budget, stop, meter)?;
        if out.over_budget {
            return Ok((None, out));
        }
        cov.bytes = cov.compute_bytes();
        Ok((Some(cov), out))
    }

    /// Updates `left` flags on all slots from `left_out`, returning `(changed_slots, all_found)`.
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
                return Err(Stopped::Caller);
            }
            if !Index::indexed(a) {
                continue;
            }
            if let Some(&(slot_id, _)) = self.axiom_map.get(a) {
                if !meter.push(&mut new_left, slot_id) {
                    return Err(Stopped::Memory);
                }
            } else {
                all_found = false;
            }
        }
        new_left.sort_unstable();
        new_left.dedup();
        let mut changed = Vec::new();
        // Clear removed left-out marks
        for &old_s in &self.left_slots {
            if new_left.binary_search(&old_s).is_err() {
                if let Some(slot) = self.axioms.get_mut(old_s as usize).and_then(Option::as_mut) {
                    slot.left = false;
                }
                if !meter.push(&mut changed, old_s) {
                    return Err(Stopped::Memory);
                }
            }
        }
        // Set newly added left-out marks
        for &new_s in &new_left {
            if self.left_slots.binary_search(&new_s).is_err() {
                if let Some(slot) = self.axioms.get_mut(new_s as usize).and_then(Option::as_mut) {
                    slot.left = true;
                }
                if !meter.push(&mut changed, new_s) {
                    return Err(Stopped::Memory);
                }
            }
        }
        self.left_slots = new_left;
        self.all_left_found = all_found;
        Ok(changed)
    }

    /// Recomputes Layer 2 consistency, Layer 3 terminology base, and per-class coverage
    /// on the current mutable index without rebuilding the index.
    fn recompute_all<'c>(
        &mut self,
        classes: &[&'c Class],
        budget: usize,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<CoverageRefs<'c>, Stopped> {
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
            self.base_sig.clear();
            self.base_mod.clear();
            self.layer2_sig.clear();
            self.status.clear();
            return Ok(CoverageRefs {
                consistency_known: false,
                incomplete: all(classes)?,
                over_budget: false,
            });
        }
        // Place left-out axioms first in each trigger/entity list so hits stop early.
        let mut sorted = 0usize;
        let axioms_ref = &self.axioms;
        let is_left = |j: u32| {
            axioms_ref
                .get(j as usize)
                .and_then(Option::as_ref)
                .is_some_and(|s| s.left)
        };
        for list in self.by_trigger.iter_mut().chain(self.by_entity.iter_mut()) {
            list.sort_unstable_by_key(|&j| (!is_left(j), j));
            sorted = sorted.saturating_add(list.len().max(1));
            if sorted >= POLL_EVERY {
                sorted = 0;
                if stop() {
                    return Err(Stopped::Caller);
                }
            }
        }
        self.empty_triggers
            .sort_unstable_by_key(|&j| (!is_left(j), j));

        let work = Work {
            done: Cell::new(0),
            budget,
            stop,
            halted: Cell::new(None),
            meter,
        };
        let halted_err = |work: &Work<'_>| -> Result<CoverageRefs<'c>, Stopped> {
            match work.halted.get() {
                Some(Halt::Stopped) => Err(Stopped::Caller),
                Some(Halt::Memory) => Err(Stopped::Memory),
                Some(Halt::Budget) | None => Ok(CoverageRefs {
                    consistency_known: false,
                    incomplete: all(classes)?,
                    over_budget: true,
                }),
            }
        };

        // Layer 1 base & Layer 2 consistency check
        let mut bottom = self.new_extraction(Mode::Bottom, false, &work)?;
        let Some(bottom_hit) = self.extract_hits(&mut bottom, &work) else {
            return halted_err(&work);
        };
        self.bottom_hit = bottom_hit;
        if bottom_hit {
            let mut top = self.new_extraction(Mode::Top, false, &work)?;
            let Some(top_hit) = self.extract_hits(&mut top, &work) else {
                return halted_err(&work);
            };
            if top_hit {
                self.consistency_known = false;
                self.base_sig.clear();
                self.base_mod.clear();
                self.layer2_sig.clear();
                self.status.clear();
                return Ok(CoverageRefs {
                    consistency_known: false,
                    incomplete: all(classes)?,
                    over_budget: false,
                });
            }
        }
        self.consistency_known = true;
        let terminology = self.top_op_count == 0 && self.tbox_nominal_count == 0;
        self.terminology_mode = terminology;
        let (base, base_hit) = if terminology && self.assertion_count > 0 {
            // Keep Layer 2 bottom_mod(∅, O) signature when !bottom_hit so incremental edits
            // know if an added axiom could touch Layer 2 consistency.
            let freed = if !bottom_hit {
                self.layer2_sig = std::mem::take(&mut bottom.sig);
                bottom.in_mod.capacity()
            } else {
                self.layer2_sig.clear();
                bottom
                    .sig
                    .capacity()
                    .saturating_add(bottom.in_mod.capacity())
            };
            drop(bottom);
            meter.free(freed);
            let mut t = self.new_extraction(Mode::Bottom, true, &work)?;
            let Some(hit) = self.extract_hits(&mut t, &work) else {
                return halted_err(&work);
            };
            (t, hit)
        } else {
            self.layer2_sig.clear();
            (bottom, bottom_hit)
        };
        self.base_hit = base_hit;
        if base_hit {
            self.base_sig = base.sig;
            self.base_mod = base.in_mod;
            self.status.clear();
            return Ok(CoverageRefs {
                consistency_known: true,
                incomplete: all(classes)?,
                over_budget: false,
            });
        }
        self.base_sig = base.sig;
        self.base_mod = base.in_mod;
        self.ensure_stamps(meter)?;

        let n_names = self.names.len();
        let status_add = n_names.saturating_sub(self.status.capacity());
        if status_add > 0 && !meter.grow(status_add) {
            return Err(Stopped::Memory);
        }
        self.status.clear();
        self.status.resize(n_names, 0);
        for (e, &in_b) in self.base_sig.iter().enumerate() {
            if in_b {
                self.status[e] = 1;
            }
        }

        let mut incomplete: Vec<&'c Class> = Vec::new();
        let mut over_budget = false;
        let mut added_ents: Vec<u32> = Vec::new();
        let mut queue: Vec<u32> = Vec::new();
        for &c in classes {
            if over_budget {
                if self
                    .id(c.as_str())
                    .is_some_and(|id| self.status[id as usize] != 1)
                    && !meter.push(&mut incomplete, c)
                {
                    return Err(Stopped::Memory);
                }
                continue;
            }
            let Some(id) = self.id(c.as_str()) else {
                continue;
            };
            match self.status[id as usize] {
                1 => continue,
                2 => {
                    if !meter.push(&mut incomplete, c) {
                        return Err(Stopped::Memory);
                    }
                    continue;
                }
                _ => {}
            }
            let dirty = self.extend_frozen_class(id, &work, &mut added_ents, &mut queue);
            if let Some(h) = work.halted.get()
                && !dirty
            {
                match h {
                    Halt::Stopped => return Err(Stopped::Caller),
                    Halt::Memory => return Err(Stopped::Memory),
                    Halt::Budget => {}
                }
                over_budget = true;
                if !meter.push(&mut incomplete, c) {
                    return Err(Stopped::Memory);
                }
            } else if dirty {
                self.status[id as usize] = 2;
                if !meter.push(&mut incomplete, c) {
                    return Err(Stopped::Memory);
                }
            } else {
                for &e in &added_ents {
                    self.status[e as usize] = 1;
                }
                self.status[id as usize] = 1;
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
        Ok(CoverageRefs {
            consistency_known: true,
            incomplete,
            over_budget,
        })
    }

    /// Incrementally updates this [`RetainedCoverage`] for an edit `(added, removed)` and
    /// returns the exact [`CoverageRefs`] matching a fresh [`super::coverage_refs`] run.
    ///
    /// Returns `Ok(None)` if the cache cannot be updated cleanly (for example, an axiom
    /// mismatch or budget hit that needs a fresh deterministic pass); the caller should
    /// drop the cache and fall back to [`super::coverage_refs`].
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
        let given = classes.capacity().saturating_mul(size_of::<&Class>());
        let mark = meter.mark();
        let res = self.patch_and_cover_inner(
            added, removed, left_out, consistent, classes, budget, stop, meter,
        );
        let kept = res.as_ref().ok().and_then(|o| o.as_ref()).map_or(0, |c| {
            c.incomplete.capacity().saturating_mul(size_of::<&Class>())
        });
        meter.settle(mark, given, kept);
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
        let mut base_invalidated = !self.consistency_known || self.base_hit;
        let mut layer2_invalidated = false;
        let mut touched_triggers: Vec<u32> = Vec::new();

        // Apply removals first
        for (i, &k) in removed.iter().enumerate() {
            if polled(i, stop) {
                return Err(Stopped::Caller);
            }
            if !Index::indexed(k) {
                continue;
            }
            let removed_slot = match self.remove_axiom(k) {
                Ok(slot) => slot,
                Err(()) => return Ok(None),
            };
            let Some((slot_id, slot)) = removed_slot else {
                continue;
            };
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
            if slot.in_empty_triggers && (!prev_terminology || !slot.assertion_or_key) {
                base_invalidated = true;
            }
            if prev_terminology && slot.assertion_or_key {
                if self.bottom_hit {
                    layer2_invalidated = true;
                }
                // Removing an assertion when Layer 3 is active does not touch O \ A.
                continue;
            }
            for &t in &slot.triggers {
                if !meter.push(&mut touched_triggers, t) {
                    return Err(Stopped::Memory);
                }
            }
        }

        // Apply additions
        let mut newly_added_slots: Vec<u32> = Vec::new();
        for (i, &k) in added.iter().enumerate() {
            if polled(i, stop) {
                return Err(Stopped::Caller);
            }
            if !Index::indexed(k) {
                continue;
            }
            if let Some(slot_id) = self.insert_axiom(k, meter)?
                && !meter.push(&mut newly_added_slots, slot_id)
            {
                return Err(Stopped::Memory);
            }
        }

        // Resize per-entity / per-slot arrays to match any newly interned entities/slots
        self.resize_state(meter)?;

        // Check whether any newly added slot invalidates base, Layer 2, or triggers
        for &slot_id in &newly_added_slots {
            let Some(slot) = self.axioms[slot_id as usize].as_ref() else {
                continue;
            };
            let active_in_base = !prev_terminology || !slot.assertion_or_key;
            if active_in_base {
                let local_for_base = {
                    let has = |iri: &str| {
                        self.id(iri).is_some_and(|e| {
                            self.base_sig.get(e as usize).copied().unwrap_or(false)
                        })
                    };
                    bottom_local_with(&slot.kind, &Sig(&has), slot.lits)
                };
                if !local_for_base {
                    base_invalidated = true;
                } else {
                    for &t in &slot.triggers {
                        if !meter.push(&mut touched_triggers, t) {
                            return Err(Stopped::Memory);
                        }
                    }
                }
            }
            if prev_terminology
                && !self.bottom_hit
                && (prev_assertions > 0 || slot.assertion_or_key)
            {
                // Layer 2 checks bottom_mod(∅, O), which includes assertions.
                let l2_sig = if !self.layer2_sig.is_empty() {
                    &self.layer2_sig
                } else {
                    &self.base_sig
                };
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

        // Synchronize left_out marks
        let toggled_left = self.sync_left_out(left_out, stop, meter)?;
        if !self.all_left_found {
            let out = self.recompute_all(&classes, budget, stop, meter)?;
            self.bytes = self.compute_bytes();
            return Ok(Some(out));
        }
        for &s in &toggled_left {
            if self.base_mod.get(s as usize).copied().unwrap_or(false) {
                base_invalidated = true;
            }
            if let Some(slot) = self.axioms.get(s as usize).and_then(Option::as_ref) {
                if slot.in_empty_triggers {
                    base_invalidated = true;
                }
                if prev_terminology && slot.assertion_or_key {
                    layer2_invalidated = true;
                }
                for &t in &slot.triggers {
                    if !meter.push(&mut touched_triggers, t) {
                        return Err(Stopped::Memory);
                    }
                }
            }
        }

        let new_terminology = self.top_op_count == 0 && self.tbox_nominal_count == 0;
        if new_terminology != prev_terminology || base_invalidated || layer2_invalidated {
            let out = self.recompute_all(&classes, budget, stop, meter)?;
            if out.over_budget {
                return Ok(None);
            }
            self.bytes = self.compute_bytes();
            return Ok(Some(out));
        }

        // Fast incremental path: base, terminology gate, and Layer 2 consistency are provably
        // unchanged. Find all entities that can reach any trigger of a changed/toggled axiom
        // via backward BFS in `by_entity -> triggers`.
        touched_triggers.sort_unstable();
        touched_triggers.dedup();
        let cap = (self.names.len() / 4).max(AFFECTED_FLOOR);
        let affected = self.backward_can_reach(&touched_triggers, cap, stop, meter)?;
        let Some(affected) = affected else {
            // Affected closure exceeded threshold: run full extraction on the patched index.
            let out = self.recompute_all(&classes, budget, stop, meter)?;
            if out.over_budget {
                return Ok(None);
            }
            self.bytes = self.compute_bytes();
            return Ok(Some(out));
        };

        // Reset cached status ONLY for entities in `affected`.
        for &e in &affected {
            if !self.base_sig[e as usize] {
                self.status[e as usize] = 0;
            }
        }
        meter.free(affected.capacity().saturating_mul(size_of::<u32>()));
        drop(affected);

        // Re-extract ONLY classes whose status is 0 (affected or newly introduced).
        let work = Work {
            done: Cell::new(0),
            budget,
            stop,
            halted: Cell::new(None),
            meter,
        };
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
            let dirty = self.extend_frozen_class(id, &work, &mut added_ents, &mut queue);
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
                for &e in &added_ents {
                    self.status[e as usize] = 1;
                }
                self.status[id as usize] = 1;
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
        self.bytes = self.compute_bytes();
        Ok(Some(CoverageRefs {
            consistency_known: true,
            incomplete,
            over_budget: false,
        }))
    }

    /// Computes all entities that can reach any seed in `seeds` along the forward
    /// trigger-to-signature dependency graph (via backward BFS in `by_entity`), avoiding
    /// entities already in `base_sig` and axioms in `base_mod` or excluded by
    /// `terminology_mode`. Reuses `self.sig_stamp` for zero-allocation visited tracking.
    /// Returns `Ok(None)` if the closure exceeds `cap`.
    fn backward_can_reach(
        &mut self,
        seeds: &[u32],
        cap: usize,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Option<Vec<u32>>, Stopped> {
        if seeds.is_empty() {
            return Ok(Some(Vec::new()));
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
        for &s in seeds {
            if self.base_sig.get(s as usize).copied().unwrap_or(false) {
                continue;
            }
            if self.sig_stamp[s as usize] != visit_stamp {
                self.sig_stamp[s as usize] = visit_stamp;
                if !meter.push(&mut queue, s) || !meter.push(&mut out, s) {
                    meter.free(
                        queue
                            .capacity()
                            .saturating_add(out.capacity())
                            .saturating_mul(size_of::<u32>()),
                    );
                    return Err(Stopped::Memory);
                }
            }
        }
        let mut steps = 0usize;
        while let Some(e) = queue.pop() {
            for idx in 0..self.by_entity[e as usize].len() {
                let slot_id = self.by_entity[e as usize][idx];
                steps = steps.saturating_add(1);
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    meter.free(
                        queue
                            .capacity()
                            .saturating_add(out.capacity())
                            .saturating_mul(size_of::<u32>()),
                    );
                    return Err(Stopped::Caller);
                }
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
                    let t = slot.triggers[ti];
                    if self.base_sig.get(t as usize).copied().unwrap_or(false) {
                        continue;
                    }
                    if self.sig_stamp[t as usize] != visit_stamp {
                        self.sig_stamp[t as usize] = visit_stamp;
                        if out.len() >= cap {
                            meter.free(
                                queue
                                    .capacity()
                                    .saturating_add(out.capacity())
                                    .saturating_mul(size_of::<u32>()),
                            );
                            return Ok(None);
                        }
                        if !meter.push(&mut queue, t) || !meter.push(&mut out, t) {
                            meter.free(
                                queue
                                    .capacity()
                                    .saturating_add(out.capacity())
                                    .saturating_mul(size_of::<u32>()),
                            );
                            return Err(Stopped::Memory);
                        }
                    }
                }
            }
        }
        meter.free(queue.capacity().saturating_mul(size_of::<u32>()));
        Ok(Some(out))
    }

    fn ensure_stamps(&mut self, meter: &Meter<'_>) -> Result<(), Stopped> {
        let n_names = self.names.len();
        let n_axioms = self.axioms.len();
        let add = n_names
            .saturating_sub(self.sig_stamp.capacity())
            .saturating_add(n_axioms.saturating_sub(self.mod_stamp.capacity()))
            .saturating_mul(size_of::<u32>());
        if add > 0 && !meter.grow(add) {
            return Err(Stopped::Memory);
        }
        self.sig_stamp.clear();
        self.sig_stamp.resize(n_names, 0);
        self.mod_stamp.clear();
        self.mod_stamp.resize(n_axioms, 0);
        self.stamp = 1;
        Ok(())
    }

    fn resize_state(&mut self, meter: &Meter<'_>) -> Result<(), Stopped> {
        let n_names = self.names.len();
        let n_axioms = self.axioms.len();
        let add_bools = n_names
            .saturating_sub(self.base_sig.capacity())
            .saturating_add(n_axioms.saturating_sub(self.base_mod.capacity()))
            .saturating_add(n_names.saturating_sub(self.status.capacity()));
        let add_stamps = n_names
            .saturating_sub(self.sig_stamp.capacity())
            .saturating_add(n_axioms.saturating_sub(self.mod_stamp.capacity()))
            .saturating_mul(size_of::<u32>());
        let add_l2 = if !self.layer2_sig.is_empty() {
            n_names.saturating_sub(self.layer2_sig.capacity())
        } else {
            0
        };
        let total = add_bools.saturating_add(add_stamps).saturating_add(add_l2);
        if total > 0 && !meter.grow(total) {
            return Err(Stopped::Memory);
        }
        if self.base_sig.len() < n_names {
            self.base_sig.resize(n_names, false);
        }
        if self.base_mod.len() < n_axioms {
            self.base_mod.resize(n_axioms, false);
        }
        if !self.layer2_sig.is_empty() && self.layer2_sig.len() < n_names {
            self.layer2_sig.resize(n_names, false);
        }
        if self.status.len() < n_names {
            self.status.resize(n_names, 0);
        }
        if self.sig_stamp.len() < n_names {
            self.sig_stamp.resize(n_names, 0);
        }
        if self.mod_stamp.len() < n_axioms {
            self.mod_stamp.resize(n_axioms, 0);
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

    /// Runs an unfrozen extraction from the empty signature; returns `Some(hit_left)` or
    /// `None` if `work` halted before hitting a left-out axiom.
    fn extract_hits(&self, x: &mut BaseExtraction, work: &Work<'_>) -> Option<bool> {
        let mut queue: Vec<u32> = Vec::new();
        let mut hit = false;
        (|| {
            if work.halted.get().is_some() {
                return;
            }
            match x.mode {
                Mode::Bottom => {
                    for &j in &self.empty_triggers {
                        if !self.take_base(x, j as usize, work, &mut queue, &mut hit) {
                            return;
                        }
                    }
                }
                Mode::Top => {
                    for j in 0..self.axioms.len() {
                        if self.axioms[j].is_none() {
                            continue;
                        }
                        if !self.take_base(x, j, work, &mut queue, &mut hit) {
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
                for &j in &lists[e as usize] {
                    if !self.take_base(x, j as usize, work, &mut queue, &mut hit) {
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
            Some(hit)
        }
    }

    fn take_base(
        &self,
        x: &mut BaseExtraction,
        j: usize,
        work: &Work<'_>,
        queue: &mut Vec<u32>,
        hit: &mut bool,
    ) -> bool {
        if x.in_mod[j] {
            return true;
        }
        let Some(slot) = self.axioms[j].as_ref() else {
            return true;
        };
        if x.terminology_only && slot.assertion_or_key {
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

    /// Extends the frozen base module with single class entity `seed_id`, stopping early
    /// if a left-out axiom or an entity with `status == 2` is reached. Populates
    /// `added_ents` with the non-base entities added during this extension. Returns `true`
    /// if the class is dirty (hits a left-out axiom or a dirty entity).
    fn extend_frozen_class(
        &mut self,
        seed_id: u32,
        work: &Work<'_>,
        added_ents: &mut Vec<u32>,
        queue: &mut Vec<u32>,
    ) -> bool {
        if work.halted.get().is_some() {
            return false;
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
            return true;
        }
        if !self.base_sig[seed_id as usize] {
            if !work.push(added_ents, seed_id) || !work.push(queue, seed_id) {
                return false;
            }
            self.sig_stamp[seed_id as usize] = stamp;
        }

        let terminology_only = self.terminology_mode;
        while let Some(e) = queue.pop() {
            for idx in 0..self.by_trigger[e as usize].len() {
                let j = self.by_trigger[e as usize][idx] as usize;
                if self.base_mod[j] || self.mod_stamp[j] == stamp {
                    continue;
                }
                let Some(slot) = self.axioms[j].as_ref() else {
                    continue;
                };
                if terminology_only && slot.assertion_or_key {
                    continue;
                }
                if !work.step() {
                    return false;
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
                    return true;
                }
                self.mod_stamp[j] = stamp;
                for si in 0..slot.sig.len() {
                    let x = slot.sig[si];
                    if self.base_sig[x as usize] || self.sig_stamp[x as usize] == stamp {
                        continue;
                    }
                    if self.status[x as usize] == 2 {
                        return true;
                    }
                    if !work.push(added_ents, x) || !work.push(queue, x) {
                        return false;
                    }
                    self.sig_stamp[x as usize] = stamp;
                }
            }
        }
        false
    }
}

struct BaseExtraction {
    mode: Mode,
    terminology_only: bool,
    sig: Vec<bool>,
    in_mod: Vec<bool>,
}

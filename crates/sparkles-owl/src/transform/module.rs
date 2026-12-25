//! Syntactic locality modules (Cuenca Grau, Horrocks, Kazakov and Sattler, JAIR 2008).
//!
//! `reason --dump-unsatisfiable` writes the bottom-locality module of the unsatisfiable
//! classes, as ROBOT writes the `BOT` module that its `extract` computes. The module
//! holds every justification of each entailment over the signature.
//!
//! [`coverage_refs`] decides, for a classification that left axioms out, which classes still
//! have their complete answer and whether the run's consistency holds for the whole
//! ontology. Its soundness rests on the locality rules below, so a rule that is unsure
//! calls an axiom non-local, which only makes a module larger.
//!
//! # Why the coverage is sound
//!
//! Let `O` be the ontology, `L` the axioms the run left out or used only in part, and
//! `T = O \ L`. The run is sound for `O` and complete for `T`, with the caveats of the
//! rules it ran. For a set of axioms `S`, let `S(C)` be the named superclasses of `C` that
//! `S` entails, `owl:Nothing` included.
//!
//! An axiom is bottom-local for a signature `Σ` when every interpretation, with every
//! class and property outside `Σ` made empty, satisfies it. The bottom module `M` of `Σ`
//! in a set `S` is the least subset of `S` whose complement is bottom-local for
//! `Σ ∪ sig(M)`. A model `I` of `M` then extends to a model of `S` that agrees with `I`
//! on `Σ ∪ sig(M)` and makes every other class empty.
//!
//! *Layer 1.* Let `M_C` be the bottom module of `{C}` in `O`. When `L` and `M_C` are
//! disjoint, `M_C ⊆ T`, and `M_C(C) ⊆ T(C) ⊆ answer(C) ⊆ O(C)`. For a class `D` with
//! `O ⊨ C ⊑ D`, take a model `I` of `M_C` and its extension `J` to `O`. If `D` is outside
//! `sig(M_C) ∪ {C}`, `D` is empty in `J`, so `C` is empty in `J` and in `I`, and
//! `M_C ⊨ C ⊑ ⊥`. Otherwise `D^I = D^J ⊇ C^J = C^I`. So `O(C) = M_C(C)`, and the answer
//! for `C` is exact.
//!
//! *Equivalents.* A satisfiable class `D` equivalent to such a `C` is in `sig(M_C)` by the
//! same argument. The module of `{D}` is then contained in `M_C`, so `D` is complete too
//! and the run finds `D ⊑ C`. Every superclass of a satisfiable complete class is complete
//! for the same reason, so its direct superclasses are exact. An unsatisfiable complete
//! class is exact, but the other unsatisfiable classes, which share its node, need not
//! be, so when any class is incomplete
//! [`Classification::cover`](crate::classify::Classification::cover) lists every
//! unsatisfiable class as incomplete too.
//!
//! *Layer 2, consistency.* The run's verdict of inconsistent is sound for `O`. When it
//! finds `T` consistent, `O` is consistent if `L` misses the bottom module of the empty
//! signature in `O`, whose models extend to models of `O`, or the top module of the empty
//! signature in `O`. An axiom is top-local for `Σ` when every interpretation, with every
//! class outside `Σ` made the whole domain and every property outside `Σ` every pair, satisfies
//! it, and a model of the top module extends to a model of `O` in the same way. When
//! neither holds, the consistency is unknown and every class is incomplete, since an
//! inconsistent ontology makes every class unsatisfiable.
//!
//! *Layer 3, the terminology alone.* Let `A` be the assertions and keys of `O`, which
//! constrain only named individuals, and `M'_C` the bottom module of `{C}` in `O \ A`.
//! Suppose `O` is known consistent, no axiom of `O \ A` holds `ObjectOneOf` or
//! `ObjectHasValue`, and no axiom of `O` holds `owl:topObjectProperty`. Then the axioms
//! of `O \ A` are preserved by disjoint unions of interpretations. Take a model `K` of
//! `O` and a model `I` of `M'_C` with an element of `C` outside `D`, extend `I` to a model
//! `J` of `O \ A`, and interpret the individuals as `K` does. The disjoint union of `K`
//! and `J` is a model of `O`, since `K` satisfies `A` and every axiom of `O \ A` holds in
//! each part. It keeps the element of `C` outside `D`. So `O(C) = M'_C(C)`, and when `L`
//! misses `M'_C` the answer for `C` is exact. `M'_C ⊆ M_C`, so this layer decides more
//! classes, such as those of an ontology whose assertions reach a left-out axiom.

use crate::model::*;
use crate::vocab;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::Cell;

/// The logical axioms of the bottom-locality module of `seed` among `axioms`, and the
/// declarations of the entities of its signature, in the axioms' order. An axiom of a
/// kind the rules below do not cover counts as non-local, which only makes the module
/// larger.
pub fn bottom_module<'a>(
    axioms: impl IntoIterator<Item = &'a Axiom>,
    seed: impl IntoIterator<Item = &'a Class>,
) -> Vec<Axiom> {
    let axioms: Vec<&Axiom> = axioms.into_iter().collect();
    let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
    let ix = Index::new(&kinds);
    let mut x = Extraction::new(&ix, Mode::Bottom, None, None);
    let seed: Vec<&Class> = seed.into_iter().collect();
    let ids: Vec<u32> = seed.iter().filter_map(|c| ix.id(c.as_str())).collect();
    x.extend(&ids, &mut |_| Step::Go, &mut |_| Step::Go);
    // the seed's own declarations too, which no axiom may name
    let mut names: FxHashSet<&str> = x.signature().collect();
    names.extend(seed.iter().map(|c| c.as_str()));
    axioms
        .iter()
        .enumerate()
        .filter(|(i, a)| {
            ix.axiom_of(*i).is_some_and(|j| x.in_module(j))
                || matches!(&a.kind, AxiomKind::Declaration(e) if names.contains(e.iri().as_str()))
        })
        .map(|(_, a)| (*a).clone())
        .collect()
}

/// Extract one bottom module, borrowing its original rows. The caller supplies its
/// small seed and scratch meter. An exhausted extraction produces no module.
pub(crate) fn bottom_module_refs<'a>(
    given: &[&'a AxiomKind],
    seed: &[&Class],
    stop: &dyn Fn() -> bool,
    meter: &Meter<'_>,
) -> Result<Option<Vec<&'a AxiomKind>>, Stopped> {
    bottom_module_iter_refs(given, seed.iter().map(|c| c.as_str()), stop, meter)
}

/// Extract one bottom module seeded by arbitrary entity IRIs (classes and properties),
/// borrowing its original rows. The caller supplies its seed IRIs and scratch meter.
pub(crate) fn bottom_module_iris_refs<'a>(
    given: &[&'a AxiomKind],
    seed_iris: &[&str],
    stop: &dyn Fn() -> bool,
    meter: &Meter<'_>,
) -> Result<Option<Vec<&'a AxiomKind>>, Stopped> {
    bottom_module_iter_refs(given, seed_iris.iter().copied(), stop, meter)
}

fn bottom_module_iter_refs<'a, 's>(
    given: &[&'a AxiomKind],
    seed_iris: impl ExactSizeIterator<Item = &'s str> + Clone,
    stop: &dyn Fn() -> bool,
    meter: &Meter<'_>,
) -> Result<Option<Vec<&'a AxiomKind>>, Stopped> {
    let mark = meter.mark();
    let result = (|| -> Result<Option<Vec<&'a AxiomKind>>, Stopped> {
        let ix = Index::build(given, Some(meter), stop).map_err(|h| match h {
            Halt::Stopped => Stopped::Caller,
            _ => Stopped::Memory,
        })?;
        let work = Work::new(given.len().saturating_mul(128), stop, meter);
        let mut x = Extraction::new(&ix, Mode::Bottom, None, &work);
        let mut ids = Vec::new();
        let tick = module_scan(stop);
        for iri in seed_iris.clone() {
            tick()?;
            if let Some(id) = ix.id(iri)
                && !meter.push(&mut ids, id)
            {
                return Err(Stopped::Memory);
            }
        }
        x.extend(&ids, &mut |_| Step::Go, &mut |_| Step::Go);
        match work.halted.get() {
            Some(Halt::Budget) => return Ok(None),
            Some(Halt::Stopped) => return Err(Stopped::Caller),
            Some(Halt::Memory) => return Err(Stopped::Memory),
            None => {}
        }
        let mut seed_set: FxHashSet<&str> = FxHashSet::default();
        let seed_len = seed_iris.len();
        if seed_len > 0 {
            let set_bytes = crate::classify::hash_table_size(seed_len, size_of::<&str>());
            if !meter.grow(set_bytes) {
                return Err(Stopped::Memory);
            }
            seed_set = FxHashSet::with_capacity_and_hasher(seed_len, Default::default());
            for iri in seed_iris {
                tick()?;
                seed_set.insert(iri);
            }
        }
        let mut out = Vec::new();
        for (i, &ax) in given.iter().enumerate() {
            if polled(i, stop) {
                return Err(Stopped::Caller);
            }
            let declared = matches!(ax, AxiomKind::Declaration(e)
                if ix.id(e.iri().as_str()).is_some_and(|id| x.has_id(id))
                || seed_set.contains(e.iri().as_str()));
            if (declared || ix.axiom_of(i).is_some_and(|j| x.in_module(j)))
                && !meter.push(&mut out, ax)
            {
                return Err(Stopped::Memory);
            }
        }
        Ok(Some(out))
    })();
    meter.settle(
        mark,
        0,
        result
            .as_ref()
            .ok()
            .and_then(|r| r.as_ref())
            .map_or(0, |v| v.capacity() * size_of::<&AxiomKind>()),
    );
    result
}

/// A module extracted from a [`LocalityIndex`] together with its preserved entity IDs
/// (`seed ∪ sig(module)`). Any entailment over entities whose IDs lie in `preserved_ids`
/// (or are absent from the index) is preserved between the module and the indexed ontology.
pub(crate) struct ExtractedModule<'a> {
    pub(crate) axioms: Vec<&'a AxiomKind>,
    pub(crate) preserved_ids: Vec<u32>,
}

impl ExtractedModule<'_> {
    pub(crate) fn bytes(&self) -> usize {
        self.axioms
            .capacity()
            .saturating_mul(size_of::<&AxiomKind>())
            .saturating_add(
                self.preserved_ids
                    .capacity()
                    .saturating_mul(size_of::<u32>()),
            )
    }

    pub(crate) fn free(&mut self, meter: &Meter<'_>) {
        let b = self.bytes();
        self.axioms = Vec::new();
        self.preserved_ids = Vec::new();
        meter.free(b);
    }

    /// Whether `iri` is preserved by this module (either present in `seed ∪ sig(module)`
    /// or absent from every logical non-declaration axiom of `index`).
    pub(crate) fn preserves(&self, index: &LocalityIndex<'_>, iri: &str) -> bool {
        match index.id(iri) {
            None => true,
            Some(id) => self.preserved_ids.binary_search(&id).is_ok(),
        }
    }
}

/// Reusable, metered syntactic-locality index over a slice of original axioms.
///
/// Built once and queried across many arbitrary entity-IRI seeds (classes, properties,
/// named individuals) for both `⊥` and `⊤⊥*` (star) modules in time proportional to the
/// extracted module rather than the full ontology.
pub(crate) struct LocalityIndex<'a> {
    ix: Index<'a>,
    given_pos: Vec<usize>,
    decls: Vec<(&'a str, usize, &'a AxiomKind)>,
    empty_bottom_axioms: Vec<u32>,
    empty_bottom_sig: Vec<u32>,
    empty_top_axioms: Vec<u32>,
    empty_top_sig: Vec<u32>,
    sig_stamp: Vec<u32>,
    mod_stamp: Vec<u32>,
    active_stamp: Vec<u32>,
    stamp: u32,
    bytes: usize,
}

impl<'a> LocalityIndex<'a> {
    pub(crate) fn build(
        given: &[&'a AxiomKind],
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Self, Stopped> {
        let mark = meter.mark();
        let res = (|| -> Result<Self, Stopped> {
            let ix = Index::build(given, Some(meter), stop).map_err(|h| match h {
                Halt::Stopped => Stopped::Caller,
                _ => Stopped::Memory,
            })?;
            let n = ix.axioms.len();
            let e_len = ix.names.len();
            if !meter.grow(
                n.saturating_mul(size_of::<usize>())
                    .saturating_add(e_len.saturating_mul(size_of::<u32>()))
                    .saturating_add(n.saturating_mul(size_of::<u32>()).saturating_mul(2)),
            ) {
                return Err(Stopped::Memory);
            }
            let mut given_pos = vec![0usize; n];
            let mut decls: Vec<(&'a str, usize, &'a AxiomKind)> = Vec::new();
            for (i, &ax) in given.iter().enumerate() {
                if polled(i, stop) {
                    return Err(Stopped::Caller);
                }
                if let Some(j) = ix.axiom_of(i) {
                    given_pos[j] = i;
                } else if let AxiomKind::Declaration(e) = ax
                    && !meter.push(&mut decls, (e.iri().as_str(), i, ax))
                {
                    return Err(Stopped::Memory);
                }
            }
            sparkles_budget::sort_checked_by(&mut decls, module_scan(stop), |a, b| {
                Ok(a.0.cmp(b.0).then_with(|| a.1.cmp(&b.1)))
            })?;

            let work = Work::new(given.len().saturating_mul(64).max(16_384), stop, meter);
            let collect_empty = |mode: Mode| -> Result<(Vec<u32>, Vec<u32>), Stopped> {
                let mut x = Extraction::new(&ix, mode, None, &work);
                x.extend(&[], &mut |_| Step::Go, &mut |_| Step::Go);
                match work.halted.get() {
                    Some(Halt::Stopped) => return Err(Stopped::Caller),
                    Some(Halt::Memory) => return Err(Stopped::Memory),
                    Some(Halt::Budget) => return Err(Stopped::Memory),
                    None => {}
                }
                let mut axs = Vec::new();
                for j in 0..n {
                    if polled(j, stop) {
                        return Err(Stopped::Caller);
                    }
                    if x.in_module(j) && !meter.push(&mut axs, j as u32) {
                        return Err(Stopped::Memory);
                    }
                }
                let mut sig = Vec::new();
                for e in 0..e_len as u32 {
                    if polled(e as usize, stop) {
                        return Err(Stopped::Caller);
                    }
                    if x.has_id(e) && !meter.push(&mut sig, e) {
                        return Err(Stopped::Memory);
                    }
                }
                drop(x);
                Ok((axs, sig))
            };
            let (empty_bottom_axioms, empty_bottom_sig) = collect_empty(Mode::Bottom)?;
            let (empty_top_axioms, empty_top_sig) = collect_empty(Mode::Top)?;
            Ok(LocalityIndex {
                ix,
                given_pos,
                decls,
                empty_bottom_axioms,
                empty_bottom_sig,
                empty_top_axioms,
                empty_top_sig,
                sig_stamp: vec![0u32; e_len],
                mod_stamp: vec![0u32; n],
                active_stamp: vec![0u32; n],
                stamp: 0,
                bytes: 0,
            })
        })();
        match res {
            Ok(mut out) => {
                out.bytes = meter.mark().saturating_sub(mark);
                Ok(out)
            }
            Err(e) => {
                meter.settle(mark, 0, 0);
                Err(e)
            }
        }
    }

    pub(crate) fn free(&mut self, meter: &Meter<'_>) {
        if self.bytes == 0 {
            return;
        }
        self.given_pos = Vec::new();
        self.decls = Vec::new();
        self.empty_bottom_axioms = Vec::new();
        self.empty_bottom_sig = Vec::new();
        self.empty_top_axioms = Vec::new();
        self.empty_top_sig = Vec::new();
        self.sig_stamp = Vec::new();
        self.mod_stamp = Vec::new();
        self.active_stamp = Vec::new();
        self.ix = Index {
            axioms: Vec::new(),
            place: Vec::new(),
            sigs: Vec::new(),
            by_entity: Vec::new(),
            by_trigger: Vec::new(),
            needs: Vec::new(),
            lits: Vec::new(),
            ids: FxHashMap::default(),
            names: Vec::new(),
        };
        meter.free(self.bytes);
        self.bytes = 0;
    }

    pub(crate) fn id(&self, iri: &str) -> Option<u32> {
        self.ix.id(iri)
    }

    /// The IRI of an entity number of the index.
    pub(crate) fn name(&self, id: u32) -> Option<&str> {
        self.ix.names.get(id as usize).map(String::as_str)
    }

    fn next_stamp(&mut self) -> u32 {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.sig_stamp.fill(0);
            self.mod_stamp.fill(0);
            self.active_stamp.fill(0);
            self.stamp = 1;
        }
        self.stamp
    }

    /// Runs one stamped locality pass (`Mode::Bottom` or `Mode::Top`) starting from `seed_ids`.
    /// When `active` is `None`, extracts over the full indexed ontology starting from the
    /// precomputed empty-signature base in `O(|M_empty| + |M|)`. When `active` is `Some(cur)`,
    /// restricts to axioms in `cur` in `O(|cur|)`.
    #[allow(clippy::too_many_arguments)]
    fn extract_pass(
        &mut self,
        mode: Mode,
        seed_ids: &[u32],
        active: Option<&[u32]>,
        out_axioms: &mut Vec<u32>,
        out_sig: &mut Vec<u32>,
        work: &Work<'_>,
    ) -> Result<bool, Stopped> {
        out_axioms.clear();
        out_sig.clear();
        let active_st = if active.is_some() {
            self.next_stamp()
        } else {
            0
        };
        let st = self.next_stamp();
        let mut queue: Vec<u32> = Vec::new();
        // Local mini-adjacency when `active` is a small subset, avoiding scans of
        // high-degree global posting lists for top-level classes.
        let mut local_adj: FxHashMap<u32, (usize, usize)> = FxHashMap::default();
        let mut postings = Vec::new();
        let mut local_adj_bytes = 0usize;
        let use_local_adj = active.is_some_and(|cur| cur.len() <= 16_384);

        let res = (|| -> Result<bool, Stopped> {
            if let Some(cur) = active {
                for &j in cur {
                    if !work.poll_step() {
                        return Ok(false);
                    }
                    self.active_stamp[j as usize] = active_st;
                }
            } else {
                let (base_axs, base_sig) = match mode {
                    Mode::Bottom => (&self.empty_bottom_axioms, &self.empty_bottom_sig),
                    Mode::Top => (&self.empty_top_axioms, &self.empty_top_sig),
                };
                for &j in base_axs {
                    if !work.poll_step() {
                        return Ok(false);
                    }
                    self.mod_stamp[j as usize] = st;
                    if !work.push(out_axioms, j) {
                        return Ok(false);
                    }
                }
                for &e in base_sig {
                    if !work.poll_step() {
                        return Ok(false);
                    }
                    self.sig_stamp[e as usize] = st;
                    if !work.push(out_sig, e) {
                        return Ok(false);
                    }
                }
            }
            for &e in seed_ids {
                if !work.poll_step() {
                    return Ok(false);
                }
                if self.sig_stamp[e as usize] != st {
                    self.sig_stamp[e as usize] = st;
                    if !work.push(out_sig, e) || !work.push(&mut queue, e) {
                        return Ok(false);
                    }
                }
            }

            let check_and_take = |j: u32,
                                  ix: &Index<'a>,
                                  sig_stamp: &mut [u32],
                                  mod_stamp: &mut [u32],
                                  out_axioms: &mut Vec<u32>,
                                  out_sig: &mut Vec<u32>,
                                  queue: &mut Vec<u32>|
             -> bool {
                let ju = j as usize;
                if mod_stamp[ju] == st {
                    return work.poll_step();
                }
                if !work.step() {
                    return false;
                }
                if mode == Mode::Bottom
                    && let Some(alts) = &ix.needs[ju]
                    && !alts
                        .iter()
                        .any(|set| set.iter().all(|&e| sig_stamp[e as usize] == st))
                {
                    return true;
                }
                let local = {
                    let has = |iri: &str| ix.id(iri).is_some_and(|e| sig_stamp[e as usize] == st);
                    let k = ix.axioms[ju];
                    let lits = ix.lits[ju];
                    match mode {
                        Mode::Bottom => bottom_local_with(k, &Sig(&has), lits),
                        Mode::Top => top_local_with(k, &Sig(&has), lits),
                    }
                };
                if local {
                    return true;
                }
                mod_stamp[ju] = st;
                if !work.push(out_axioms, j) {
                    return false;
                }
                for &e in &ix.sigs[ju] {
                    if sig_stamp[e as usize] != st {
                        sig_stamp[e as usize] = st;
                        if !work.push(out_sig, e) || !work.push(queue, e) {
                            return false;
                        }
                    }
                }
                true
            };

            if let Some(cur) = active {
                for &j in cur {
                    if !check_and_take(
                        j,
                        &self.ix,
                        &mut self.sig_stamp,
                        &mut self.mod_stamp,
                        out_axioms,
                        out_sig,
                        &mut queue,
                    ) {
                        return Ok(false);
                    }
                }
                // Only axioms still outside the module can fire again.
                // Count their postings, then fill one admitted array in the
                // same per-entity order as the active list.
                if use_local_adj && out_axioms.len() != cur.len() && !queue.is_empty() {
                    let mark = work.meter.mark();
                    let built = (|| {
                        for &j in cur {
                            if !work.step() {
                                return false;
                            }
                            if self.mod_stamp[j as usize] == st {
                                continue;
                            }
                            for &e in &self.ix.sigs[j as usize] {
                                if !work.poll_step() {
                                    return false;
                                }
                                let Some(range) = work.hash_map_entry(&mut local_adj, e) else {
                                    return false;
                                };
                                range.1 += 1;
                            }
                        }
                        let mut total = 0usize;
                        for range in local_adj.values_mut() {
                            if !work.poll_step() {
                                return false;
                            }
                            let count = range.1;
                            *range = (total, total);
                            let Some(end) = total.checked_add(count) else {
                                return work.metered(false);
                            };
                            total = end;
                        }
                        if !work.metered(work.meter.resize_vec(&mut postings, total, 0u32)) {
                            return false;
                        }
                        for &j in cur {
                            if !work.poll_step() {
                                return false;
                            }
                            if self.mod_stamp[j as usize] == st {
                                continue;
                            }
                            for e in &self.ix.sigs[j as usize] {
                                if !work.poll_step() {
                                    return false;
                                }
                                let range = local_adj.get_mut(e).expect("counted entity");
                                postings[range.1] = j;
                                range.1 += 1;
                            }
                        }
                        true
                    })();
                    local_adj_bytes = work.meter.mark().saturating_sub(mark);
                    if !built {
                        return Ok(false);
                    }
                }
            }

            while let Some(e) = queue.pop() {
                if use_local_adj {
                    if let Some(&(start, end)) = local_adj.get(&e) {
                        for &j in &postings[start..end] {
                            if !check_and_take(
                                j,
                                &self.ix,
                                &mut self.sig_stamp,
                                &mut self.mod_stamp,
                                out_axioms,
                                out_sig,
                                &mut queue,
                            ) {
                                return Ok(false);
                            }
                        }
                    }
                } else {
                    let list = match mode {
                        Mode::Bottom => &self.ix.by_trigger[e as usize],
                        Mode::Top => &self.ix.by_entity[e as usize],
                    };
                    for &j in list {
                        if active.is_some() && self.active_stamp[j as usize] != active_st {
                            if !work.poll_step() {
                                return Ok(false);
                            }
                            continue;
                        }
                        if !check_and_take(
                            j,
                            &self.ix,
                            &mut self.sig_stamp,
                            &mut self.mod_stamp,
                            out_axioms,
                            out_sig,
                            &mut queue,
                        ) {
                            return Ok(false);
                        }
                    }
                }
            }
            Ok(true)
        })();
        drop((local_adj, postings));
        work.meter.free(local_adj_bytes);
        work.meter
            .free(queue.capacity().saturating_mul(size_of::<u32>()));
        match work.halted.get() {
            Some(Halt::Stopped) => Err(Stopped::Caller),
            Some(Halt::Memory) => Err(Stopped::Memory),
            Some(Halt::Budget) => Ok(false),
            None => res,
        }
    }

    fn seed_ids(
        &self,
        seed_iris: &[&str],
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Vec<u32>, Stopped> {
        let tick = module_scan(stop);
        let mut ids = Vec::new();
        for &iri in seed_iris {
            tick()?;
            if let Some(id) = self.ix.id(iri)
                && !meter.push(&mut ids, id)
            {
                return Err(Stopped::Memory);
            }
        }
        sort_unique_by_key(&mut ids, |&id| id, &tick)?;
        Ok(ids)
    }

    fn materialize_module(
        &self,
        axiom_ids: &[u32],
        mut sig_ids: Vec<u32>,
        seed_iris: &[&str],
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<ExtractedModule<'a>, Stopped> {
        let tick = module_scan(stop);
        sort_unique_by_key(&mut sig_ids, |&id| id, &tick)?;
        let mut entries: Vec<(usize, &'a AxiomKind)> = Vec::new();
        for &j in axiom_ids {
            tick()?;
            if !meter.push(
                &mut entries,
                (self.given_pos[j as usize], self.ix.axioms[j as usize]),
            ) {
                return Err(Stopped::Memory);
            }
        }
        let add_decls =
            |iri: &str, entries: &mut Vec<(usize, &'a AxiomKind)>| -> Result<(), Stopped> {
                let mut at = self.decls.partition_point(|d| d.0 < iri);
                while let Some(&(d_iri, pos, ax)) = self.decls.get(at) {
                    tick()?;
                    if d_iri != iri {
                        break;
                    }
                    if !meter.push(entries, (pos, ax)) {
                        return Err(Stopped::Memory);
                    }
                    at += 1;
                }
                Ok(())
            };
        for &e in &sig_ids {
            tick()?;
            add_decls(self.ix.names[e as usize].as_str(), &mut entries)?;
        }
        for &iri in seed_iris {
            tick()?;
            if self.ix.id(iri).is_none() {
                add_decls(iri, &mut entries)?;
            }
        }
        sort_unique_by_key(&mut entries, |e| e.0, &tick)?;
        let mut axioms = Vec::new();
        if !meter.reserve(&mut axioms, entries.len()) {
            return Err(Stopped::Memory);
        }
        for (_, ax) in entries {
            tick()?;
            axioms.push(ax);
        }
        Ok(ExtractedModule {
            axioms,
            preserved_ids: sig_ids,
        })
    }

    /// Extracts a `⊤⊥*` (star) locality module seeded by arbitrary entity IRIs (classes,
    /// properties, and named individuals). Returns `Ok(None)` when extraction hits its work
    /// bound or the converged module exceeds `max_axioms`.
    pub(crate) fn star_module_iris(
        &mut self,
        seed_iris: &[&str],
        max_axioms: Option<usize>,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Option<ExtractedModule<'a>>, Stopped> {
        let mark = meter.mark();
        let result = (|| -> Result<Option<ExtractedModule<'a>>, Stopped> {
            let work = Work::new(
                self.ix.axioms.len().saturating_mul(256).max(65_536),
                stop,
                meter,
            );
            let ids = self.seed_ids(seed_iris, stop, meter)?;
            // Start with whichever empty-signature base is smaller; both ⊥⊤* and ⊤⊥*
            // converge to the same unique star module.
            let mut mode = if self.empty_bottom_axioms.len() <= self.empty_top_axioms.len() {
                Mode::Bottom
            } else {
                Mode::Top
            };
            let mut active: Vec<u32> = Vec::new();
            let mut next_active: Vec<u32> = Vec::new();
            let mut active_sig: Vec<u32> = Vec::new();
            let mut next_sig: Vec<u32> = Vec::new();
            if !self.extract_pass(mode, &ids, None, &mut active, &mut active_sig, &work)? {
                return Ok(None);
            }
            let mut converged = false;
            for _step in 1..16 {
                mode = match mode {
                    Mode::Top => Mode::Bottom,
                    Mode::Bottom => Mode::Top,
                };
                if !self.extract_pass(
                    mode,
                    &ids,
                    Some(&active),
                    &mut next_active,
                    &mut next_sig,
                    &work,
                )? {
                    return Ok(None);
                }
                let stopped_shrinking = next_active.len() == active.len();
                std::mem::swap(&mut active, &mut next_active);
                std::mem::swap(&mut active_sig, &mut next_sig);
                if stopped_shrinking {
                    converged = true;
                    break;
                }
            }
            if !converged {
                // Recompute the exact preserved signature of the remaining module if 16
                // alternating steps did not yet hit fixpoint.
                active_sig.clear();
                for &id in &ids {
                    if !meter.push(&mut active_sig, id) {
                        return Err(Stopped::Memory);
                    }
                }
                for &j in &active {
                    for &e in &self.ix.sigs[j as usize] {
                        if !meter.push(&mut active_sig, e) {
                            return Err(Stopped::Memory);
                        }
                    }
                }
            }
            if max_axioms.is_some_and(|cap| active.len() > cap) {
                return Ok(None);
            }
            let extracted = self.materialize_module(&active, active_sig, seed_iris, stop, meter)?;
            Ok(Some(extracted))
        })();
        meter.settle(
            mark,
            0,
            result
                .as_ref()
                .ok()
                .and_then(|r| r.as_ref())
                .map_or(0, ExtractedModule::bytes),
        );
        result
    }

    /// Extracts a `⊥`-locality module seeded by arbitrary entity IRIs using the reusable
    /// precomputed empty-signature base.
    pub(crate) fn bottom_module_iris(
        &mut self,
        seed_iris: &[&str],
        max_axioms: Option<usize>,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Option<ExtractedModule<'a>>, Stopped> {
        self.one_sided_module_iris(Mode::Bottom, seed_iris, max_axioms, stop, meter)
    }

    /// Extracts a `⊤`-locality module seeded by arbitrary entity IRIs, as
    /// [`bottom_module_iris`](Self::bottom_module_iris) extracts a `⊥`-locality one.
    pub(crate) fn top_module_iris(
        &mut self,
        seed_iris: &[&str],
        max_axioms: Option<usize>,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Option<ExtractedModule<'a>>, Stopped> {
        self.one_sided_module_iris(Mode::Top, seed_iris, max_axioms, stop, meter)
    }

    fn one_sided_module_iris(
        &mut self,
        mode: Mode,
        seed_iris: &[&str],
        max_axioms: Option<usize>,
        stop: &dyn Fn() -> bool,
        meter: &Meter<'_>,
    ) -> Result<Option<ExtractedModule<'a>>, Stopped> {
        let mark = meter.mark();
        let result = (|| -> Result<Option<ExtractedModule<'a>>, Stopped> {
            let work = Work::new(
                self.ix.axioms.len().saturating_mul(128).max(65_536),
                stop,
                meter,
            );
            let ids = self.seed_ids(seed_iris, stop, meter)?;
            let mut active = Vec::new();
            let mut sig = Vec::new();
            if !self.extract_pass(mode, &ids, None, &mut active, &mut sig, &work)? {
                return Ok(None);
            }
            if max_axioms.is_some_and(|cap| active.len() > cap) {
                return Ok(None);
            }
            let extracted = self.materialize_module(&active, sig, seed_iris, stop, meter)?;
            Ok(Some(extracted))
        })();
        meter.settle(
            mark,
            0,
            result
                .as_ref()
                .ok()
                .and_then(|r| r.as_ref())
                .map_or(0, ExtractedModule::bytes),
        );
        result
    }
}

/// Extract a syntactic `⊤⊥*` (star) locality module, borrowing its original rows.
///
/// Alternating `Mode::Bottom` and `Mode::Top` extractions on the same index strictly shrinks
/// the axiom mask until a fixpoint. Every model of the returned module extends to a model of
/// `given` that agrees on `seed` and on every symbol remaining in the module, including when
/// the module mentions named individuals, nominals or ABox assertions.
pub(crate) fn star_module_refs<'a>(
    given: &[&'a AxiomKind],
    seed: &[&Class],
    stop: &dyn Fn() -> bool,
    meter: &Meter<'_>,
) -> Result<Option<Vec<&'a AxiomKind>>, Stopped> {
    let seed_iris: Vec<&str> = seed.iter().map(|c| c.as_str()).collect();
    star_module_iris_refs(given, &seed_iris, stop, meter)
}

/// Extract a syntactic `⊤⊥*` (star) locality module seeded by arbitrary entity IRIs (classes,
/// properties, and named individuals), borrowing its original rows.
pub(crate) fn star_module_iris_refs<'a>(
    given: &[&'a AxiomKind],
    seed_iris: &[&str],
    stop: &dyn Fn() -> bool,
    meter: &Meter<'_>,
) -> Result<Option<Vec<&'a AxiomKind>>, Stopped> {
    let mark = meter.mark();
    let result = (|| -> Result<Option<Vec<&'a AxiomKind>>, Stopped> {
        let mut index = LocalityIndex::build(given, stop, meter)?;
        let extracted = index.star_module_iris(seed_iris, None, stop, meter);
        index.free(meter);
        Ok(extracted?.map(|m| m.axioms))
    })();
    meter.settle(
        mark,
        0,
        result
            .as_ref()
            .ok()
            .and_then(|r| r.as_ref())
            .map_or(0, |v| v.capacity() * size_of::<&AxiomKind>()),
    );
    result
}

pub(crate) struct SourceModuleLimits {
    pub(crate) work: usize,
    pub(crate) rows: usize,
}

/// Builds one original-row index and collects the union of M(∅), the omitted rows,
/// and the singleton bottom modules that intersect an omitted row. Each remaining
/// source has its entire module in the retained ontology. A class in the signature
/// of a finished module has its singleton module inside that module by monotonicity.
pub(crate) fn source_modules<'a>(
    rows: &[&'a AxiomKind],
    sources: &[&Class],
    omitted: impl Fn(&AxiomKind) -> bool,
    bounds: SourceModuleLimits,
    reads: &mut usize,
    stop: &dyn Fn() -> bool,
    meter: &Meter<'_>,
) -> Result<Option<Vec<&'a AxiomKind>>, Stopped> {
    let mark = meter.mark();
    let work = Work::new(bounds.work, stop, meter);
    let result = (|| {
        let ix = Index::build(rows, Some(meter), stop).map_err(|h| match h {
            Halt::Stopped => Stopped::Caller,
            _ => Stopped::Memory,
        })?;
        source_union(&ix, sources, omitted, bounds.rows, &work)
    })();
    *reads = work.done.get();
    meter.settle(
        mark,
        0,
        result
            .as_ref()
            .ok()
            .and_then(|r| r.as_ref())
            .map_or(0, |v| v.capacity() * size_of::<&AxiomKind>()),
    );
    result
}

fn source_union<'a>(
    ix: &Index<'a>,
    sources: &[&Class],
    omitted: impl Fn(&AxiomKind) -> bool,
    max_rows: usize,
    work: &Work<'_>,
) -> Result<Option<Vec<&'a AxiomKind>>, Stopped> {
    let meter = work.meter;
    let stop = work.stop;
    let mut x = Extraction::new(ix, Mode::Bottom, None, work);
    x.count_postings = true;
    if !meter.grow(ix.axioms.len().saturating_add(ix.names.len())) {
        return Err(Stopped::Memory);
    }
    let mut member = Vec::with_capacity(ix.axioms.len());
    let mut count = 0;
    for (i, ax) in ix.axioms.iter().enumerate() {
        if polled(i, stop) {
            return Err(Stopped::Caller);
        }
        let selected = omitted(ax);
        member.push(selected);
        count += usize::from(selected);
    }
    let mut seen = vec![false; ix.names.len()];
    let mut global_hit = false;
    let mut take = |j: usize| {
        global_hit |= omitted(ix.axioms[j]);
        count += usize::from(!member[j]);
        member[j] = true;
        Step::Go
    };
    x.extend(&[], &mut take, &mut |_| Step::Go);
    if work.halted.get().is_none() && !x.freeze() {
        return Err(Stopped::Memory);
    }
    let mut visited = Vec::new();
    for (i, src) in sources.iter().enumerate() {
        if polled(i, stop) {
            return Err(Stopped::Caller);
        }
        if work.halted.get().is_some() || count > max_rows {
            break;
        }
        let Some(id) = ix.id(src.as_str()) else {
            continue;
        };
        if seen[id as usize] {
            continue;
        }
        x.begin();
        visited.clear();
        let mut dirty = false;
        x.extend(
            &[id],
            &mut |j| {
                dirty |= omitted(ix.axioms[j]);
                if work.push(&mut visited, j) {
                    Step::Go
                } else {
                    Step::Stop
                }
            },
            &mut |_| Step::Go,
        );
        // Rows shared with the empty module are already in the union. If it
        // intersects L, every singleton needs certification by its full module.
        if dirty || global_hit {
            for (k, &j) in visited.iter().enumerate() {
                if polled(k, stop) {
                    return Err(Stopped::Caller);
                }
                count += usize::from(!member[j]);
                member[j] = true;
            }
        }
        for (k, e) in x.added().enumerate() {
            if polled(k, stop) {
                return Err(Stopped::Caller);
            }
            seen[e as usize] = true;
        }
        seen[id as usize] = true;
    }
    match work.halted.get() {
        Some(Halt::Stopped) => return Err(Stopped::Caller),
        Some(Halt::Memory) => return Err(Stopped::Memory),
        Some(Halt::Budget) => return Ok(None),
        None => {}
    }
    if count > max_rows {
        return Ok(None);
    }
    let mut out = Vec::new();
    for (i, (&ax, selected)) in ix.axioms.iter().zip(member).enumerate() {
        if polled(i, stop) {
            return Err(Stopped::Caller);
        }
        if selected && !meter.push(&mut out, ax) {
            return Err(Stopped::Memory);
        }
    }
    Ok(Some(out))
}

/// What a classification that left axioms out still answers in full.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    /// whether the run's verdict on consistency holds for the whole ontology
    pub consistency_known: bool,
    /// the classes whose answer may miss entailments, in IRI order: every class when the
    /// consistency is not known
    pub incomplete: Vec<Class>,
    /// the extraction passed its work bound, and the classes it had not decided are
    /// incomplete
    pub over_budget: bool,
}

/// A stream of the axioms of an ontology that a run was not given at all, for
/// [`Classification::cover`](crate::classify::Classification::cover): it calls its
/// argument on each until that answers false, and answers false itself only when it
/// could not finish, such as at its caller's deadline. Each call starts again from the
/// first axiom, as a scan of a store's or a file's assertions does. The stream polls its
/// own deadline.
pub type Dropped<'d> = dyn FnMut(&mut dyn FnMut(&AxiomKind) -> bool) -> bool + 'd;

/// Why [`coverage_refs`] stopped before an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stopped {
    /// its caller's stop said so
    Caller,
    /// its [`Meter`] refused a growth of the pass's state
    Memory,
}

/// How often an extraction asks its caller whether to stop, in axioms it looks at.
const POLL_EVERY: usize = 32;

/// The memory that the modules' pass holds, in estimated bytes: its index, its
/// extractions, its sets of axioms and its lists of classes. The pass asks `admit` before
/// each growth that takes the estimate past its peak, so a refusal comes before the
/// allocation. `admit` sees the peak the pass would reach, and false refuses it. A meter
/// without `admit` refuses nothing and only counts.
///
/// A vector that reallocates holds its old and its new buffer at once, which the peak
/// counts. The walk of one axiom, which collects its signature, its needed sets and its
/// triggers and checks its literals, is admitted before it starts, by a bound that the
/// axiom's shape gives without allocating, and freed after the index has taken it.
pub(crate) struct Meter<'m> {
    admit: Option<&'m dyn Fn(usize) -> bool>,
    live: Cell<usize>,
    peak: Cell<usize>,
}

impl<'m> Meter<'m> {
    pub(crate) fn new(admit: Option<&'m dyn Fn(usize) -> bool>) -> Self {
        Self::new_with_live(admit, 0)
    }

    /// Creates a meter pre-seeded with `initial_live` bytes already held and admitted in
    /// the caller's ledger so retained buffers and transient scratch share one accounting
    /// ledger during incremental updates.
    pub(crate) fn new_with_live(
        admit: Option<&'m dyn Fn(usize) -> bool>,
        initial_live: usize,
    ) -> Self {
        Meter {
            admit,
            live: Cell::new(initial_live),
            peak: Cell::new(initial_live),
        }
    }

    /// The most the pass held at once.
    pub(crate) fn peak(&self) -> usize {
        self.peak.get()
    }

    /// What the pass holds now.
    #[cfg(test)]
    pub(crate) fn live(&self) -> usize {
        self.live.get()
    }

    /// What the meter counts now, for [`settle`](Meter::settle) when the state admitted
    /// after it drops.
    pub(crate) fn mark(&self) -> usize {
        self.live.get()
    }

    /// Counts what the meter counted at `mark`, less `dropped` bytes of it that are freed,
    /// and `kept` bytes admitted since that are still held, once everything else admitted
    /// since has dropped. Every exit of a phase that admits through the meter can then
    /// give back what the phase held without summing each container's size again.
    pub(crate) fn settle(&self, mark: usize, dropped: usize, kept: usize) {
        self.live
            .set(mark.saturating_sub(dropped).saturating_add(kept));
    }

    /// Whether the pass may hold `bytes` at once, which raises its peak when it may.
    fn reach(&self, bytes: usize) -> bool {
        if bytes <= self.peak.get() {
            return true;
        }
        if let Some(admit) = self.admit
            && !admit(bytes)
        {
            return false;
        }
        self.peak.set(bytes);
        true
    }

    /// Admits `bytes` more, held until [`free`](Meter::free) gives them back.
    pub(crate) fn grow(&self, bytes: usize) -> bool {
        let live = self.live.get().saturating_add(bytes);
        if !self.reach(live) {
            return false;
        }
        self.live.set(live);
        true
    }

    /// Admits a buffer of `old` bytes that moves to one of `new` bytes, both held while it
    /// moves.
    pub(crate) fn regrow(&self, old: usize, new: usize) -> bool {
        if !self.reach(self.live.get().saturating_add(new)) {
            return false;
        }
        self.live
            .set(self.live.get().saturating_sub(old).saturating_add(new));
        true
    }

    /// A failed reservation leaves the original buffer live. Restore the
    /// exact charge even if the estimate saturated during admission.
    fn try_regrow(
        &self,
        old: usize,
        new: usize,
        reserve: impl FnOnce() -> Result<(), std::collections::TryReserveError>,
    ) -> bool {
        let before = self.mark();
        if !self.regrow(old, new) {
            return false;
        }
        if reserve().is_err() {
            self.live.set(before);
            return false;
        }
        true
    }

    /// Inserts `val` into `set`, admitting hash-table backing slots and reallocation overlap
    /// before growing. Returns `None` on refusal without mutating `set`.
    pub(crate) fn hash_set_insert<T: Eq + std::hash::Hash>(
        &self,
        set: &mut FxHashSet<T>,
        val: T,
    ) -> Option<bool> {
        if set.contains(&val) {
            return Some(false);
        }
        let entry = size_of::<T>();
        if set.len() == set.capacity() {
            let cap = set.capacity();
            let old = crate::classify::hash_table_size(cap, entry);
            let new = crate::classify::next_hash_table_bytes(cap, entry).unwrap_or(usize::MAX);
            if !self.try_regrow(old, new, || set.try_reserve(1)) {
                return None;
            }
            let actual = crate::classify::hash_table_size(set.capacity(), entry);
            if actual < new {
                self.free(new - actual);
            } else if actual > new && !self.grow(actual - new) {
                return None;
            }
        }
        Some(set.insert(val))
    }

    /// Returns a mutable reference to `map[key]`, inserting `V::default()` if absent and
    /// admitting hash-table backing slots and reallocation overlap before growing. Returns
    /// `None` on refusal without inserting `key`.
    pub(crate) fn hash_map_entry<'a, K: Eq + std::hash::Hash, V: Default>(
        &self,
        map: &'a mut FxHashMap<K, V>,
        key: K,
    ) -> Option<&'a mut V> {
        if !map.contains_key(&key) && map.len() == map.capacity() {
            let entry = size_of::<(K, V)>();
            let cap = map.capacity();
            let old = crate::classify::hash_table_size(cap, entry);
            let new = crate::classify::next_hash_table_bytes(cap, entry).unwrap_or(usize::MAX);
            if !self.try_regrow(old, new, || map.try_reserve(1)) {
                return None;
            }
            let actual = crate::classify::hash_table_size(map.capacity(), entry);
            if actual < new {
                self.free(new - actual);
            } else if actual > new && !self.grow(actual - new) {
                return None;
            }
        }
        Some(map.entry(key).or_default())
    }

    /// Inserts `(key, val)` into `map`, admitting hash-table backing slots and reallocation
    /// overlap before growing. Returns `false` on refusal without inserting `key`.
    pub(crate) fn hash_map_insert<K: Eq + std::hash::Hash, V>(
        &self,
        map: &mut FxHashMap<K, V>,
        key: K,
        val: V,
    ) -> bool {
        if !map.contains_key(&key) && map.len() == map.capacity() {
            let entry = size_of::<(K, V)>();
            let cap = map.capacity();
            let old = crate::classify::hash_table_size(cap, entry);
            let new = crate::classify::next_hash_table_bytes(cap, entry).unwrap_or(usize::MAX);
            if !self.try_regrow(old, new, || map.try_reserve(1)) {
                return false;
            }
            let actual = crate::classify::hash_table_size(map.capacity(), entry);
            if actual < new {
                self.free(new - actual);
            } else if actual > new && !self.grow(actual - new) {
                return false;
            }
        }
        map.insert(key, val);
        true
    }

    pub(crate) fn free(&self, bytes: usize) {
        self.live.set(self.live.get().saturating_sub(bytes));
    }

    /// Pushes `x` onto `v`, admitting the growth of a full vector before it reallocates.
    pub(crate) fn push<T>(&self, v: &mut Vec<T>, x: T) -> bool {
        if v.len() == v.capacity() && !self.reserve(v, 1) {
            return false;
        }
        v.push(x);
        true
    }

    /// Makes room for `additional` more elements of `v`, admitting the growth and the
    /// reallocation overlap before allocating when the vector's capacity is too small.
    pub(crate) fn reserve<T>(&self, v: &mut Vec<T>, additional: usize) -> bool {
        let Some(need) = v.len().checked_add(additional) else {
            return false;
        };
        if need > v.capacity() {
            let size = std::mem::size_of::<T>();
            let old_cap = v.capacity();
            let new_cap = need.max(next_cap(old_cap, size));
            let new_bytes = new_cap.saturating_mul(size);
            if !self.try_regrow(old_cap.saturating_mul(size), new_bytes, || {
                v.try_reserve_exact(new_cap - v.len())
            }) {
                return false;
            }
            let actual_bytes = v.capacity().saturating_mul(size);
            if actual_bytes > new_bytes && !self.grow(actual_bytes - new_bytes) {
                return false;
            }
        }
        true
    }

    /// Resizes `v` to `new_len` filled with `val`, admitting conservative growth and
    /// reallocation overlap before allocating when `new_len > v.capacity()`.
    pub(crate) fn resize_vec<T: Clone>(&self, v: &mut Vec<T>, new_len: usize, val: T) -> bool {
        if new_len > v.capacity() && !self.reserve(v, new_len - v.len()) {
            return false;
        }
        v.resize(new_len, val);
        true
    }
}

/// The capacity a full vector of `cap` elements of `size` bytes grows to, as the standard
/// library's vectors grow on a push.
fn next_cap(cap: usize, size: usize) -> usize {
    if cap == 0 {
        match size {
            1 => 8,
            0..=1024 => 4,
            _ => 1,
        }
    } else {
        cap.saturating_mul(2)
    }
}

/// Pushes `x` onto `v` through `meter` when there is one, and plainly otherwise.
fn push<T>(meter: Option<&Meter<'_>>, v: &mut Vec<T>, x: T) -> bool {
    match meter {
        Some(m) => m.push(v, x),
        None => {
            v.push(x);
            true
        }
    }
}

fn grow(meter: Option<&Meter<'_>>, bytes: usize) -> bool {
    meter.is_none_or(|m| m.grow(bytes))
}

/// Borrowed result of [`coverage_refs`], allowing callers to admit the retained
/// `Vec<Class>` bytes before cloning any class IRI strings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CoverageRefs<'c> {
    /// whether the run's verdict on consistency holds for the whole ontology
    pub consistency_known: bool,
    /// the classes whose answer may miss entailments, in IRI order: every class when the
    /// consistency is not known
    pub incomplete: Vec<&'c Class>,
    /// the extraction passed its work bound, and the classes it had not decided are
    /// incomplete
    pub over_budget: bool,
}

/// Which of `classes` keep their complete answer when a run over `axioms` left out or
/// used only in part the axioms `left_out`, and found the rest consistent or not. See the
/// [module documentation](self) for the argument. `owl:Thing` and `owl:Nothing` are never
/// listed. A left-out axiom that is not among `axioms` leaves the consistency unknown.
///
/// The extractions look at no more than `budget` axioms in all, after which the classes
/// not yet decided are incomplete, so that the answer depends on the input alone. `stop`
/// is asked every few thousand axioms, while the index is counted and built, while the
/// left-out axioms are marked and the terminology's gates are checked, and while the
/// extractions run, and true ends the pass with [`Stopped::Caller`]. `meter` admits every
/// growth of the pass's state, and a refusal ends the pass with [`Stopped::Memory`]. The
/// state the pass held is freed when it returns, and with it `classes`, which the meter
/// is taken to count already. The meter then counts the list the pass answers and no
/// more of the pass.
///
/// Returns borrowed references into `classes` without cloning class IRIs so callers can
/// enforce memory admission before materializing an owned `Vec<Class>`.
pub(crate) fn coverage_refs<'c>(
    axioms: &[&AxiomKind],
    left_out: &[&AxiomKind],
    consistent: bool,
    classes: Vec<&'c Class>,
    budget: usize,
    stop: &dyn Fn() -> bool,
    meter: &Meter<'_>,
) -> Result<CoverageRefs<'c>, Stopped> {
    let given = classes.capacity().saturating_mul(size_of::<&Class>());
    let mark = meter.mark();
    let c = coverage_pass(axioms, left_out, consistent, classes, budget, stop, meter);
    let kept = c.as_ref().map_or(0, |c| {
        c.incomplete.capacity().saturating_mul(size_of::<&Class>())
    });
    meter.settle(mark, given, kept);
    c
}

/// Share a poll counter across seed collection, ordering and materialization.
fn module_scan(stop: &dyn Fn() -> bool) -> impl Fn() -> Result<(), Stopped> + '_ {
    let steps = Cell::new(0usize);
    move || {
        let i = steps.get();
        steps.set(i.wrapping_add(1));
        if polled(i, stop) {
            return Err(Stopped::Caller);
        }
        Ok(())
    }
}

fn sort_unique_by_key<T: Copy, K: Ord>(
    values: &mut Vec<T>,
    key: impl Fn(&T) -> K,
    tick: &impl Fn() -> Result<(), Stopped>,
) -> Result<(), Stopped> {
    sparkles_budget::sort_checked_by(values, tick, |a, b| Ok(key(a).cmp(&key(b))))?;
    let mut kept = 0;
    for i in 0..values.len() {
        tick()?;
        if kept == 0 || key(&values[i]) != key(&values[kept - 1]) {
            values[kept] = values[i];
            kept += 1;
        }
    }
    values.truncate(kept);
    Ok(())
}

/// Whether `stop` says to stop at the `i`th step of a scan, which asks it once every
/// [`POLL_EVERY`] steps.
fn polled(i: usize, stop: &dyn Fn() -> bool) -> bool {
    i.saturating_add(1).is_multiple_of(POLL_EVERY) && stop()
}

#[cfg(test)]
thread_local! {
    /// The work of the last cold pass on this thread, which the tests of the retained
    /// coverage's bound read (roadmap item 955).
    pub(crate) static COLD_DONE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Whether the extractions are asking this thread's pass to stop, so that a test can
    /// tell their polls from the index's.
    pub(crate) static EXTRACTION_POLLS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Records the work of a cold pass in [`COLD_DONE`] however the pass returns.
#[cfg(test)]
struct RecordDone<'w, 's>(&'w Work<'s>);

#[cfg(test)]
impl Drop for RecordDone<'_, '_> {
    fn drop(&mut self) {
        COLD_DONE.with(|c| c.set(self.0.done.get()));
    }
}

/// [`coverage_refs`], whose state the meter still counts when it returns.
fn coverage_pass<'c>(
    axioms: &[&AxiomKind],
    left_out: &[&AxiomKind],
    consistent: bool,
    mut classes: Vec<&'c Class>,
    budget: usize,
    stop: &dyn Fn() -> bool,
    meter: &Meter<'_>,
) -> Result<CoverageRefs<'c>, Stopped> {
    classes.retain(|c| c.as_str() != vocab::OWL_THING && c.as_str() != vocab::OWL_NOTHING);
    let all = |classes: &[&'c Class]| -> Result<Vec<&'c Class>, Stopped> {
        if !meter.grow(std::mem::size_of_val(classes)) {
            return Err(Stopped::Memory);
        }
        let mut v: Vec<&'c Class> = classes.to_vec();
        v.sort_unstable();
        v.dedup();
        Ok(v)
    };
    if !consistent || left_out.is_empty() {
        // nothing left out, or an inconsistency, which is sound and makes every class
        // unsatisfiable whatever was left out
        return Ok(CoverageRefs {
            consistency_known: true,
            ..CoverageRefs::default()
        });
    }
    let mut ix = Index::build(axioms, Some(meter), stop).map_err(|h| match h {
        Halt::Memory => Stopped::Memory,
        Halt::Stopped | Halt::Budget => Stopped::Caller,
    })?;
    let set_bytes = crate::classify::hash_table_size(left_out.len(), size_of::<&AxiomKind>());
    if !meter.grow(set_bytes.saturating_mul(2).saturating_add(ix.axioms.len())) {
        return Err(Stopped::Memory);
    }
    let mut wanted: FxHashSet<&AxiomKind> =
        FxHashSet::with_capacity_and_hasher(left_out.len(), Default::default());
    for (i, &a) in left_out.iter().enumerate() {
        if polled(i, stop) {
            return Err(Stopped::Caller);
        }
        wanted.insert(a);
    }
    let mut left = vec![false; ix.axioms.len()];
    // no more distinct axioms than `wanted` holds, so it never grows
    let mut found: FxHashSet<&AxiomKind> =
        FxHashSet::with_capacity_and_hasher(left_out.len(), Default::default());
    for (j, a) in ix.axioms.iter().enumerate() {
        if polled(j, stop) {
            return Err(Stopped::Caller);
        }
        if wanted.contains(a) {
            left[j] = true;
            found.insert(a);
        }
    }
    // the left-out axioms first in each list, so that an extension that reaches one
    // stops before it checks the others. Each list is in ascending order, so ordering by
    // the axiom's number after its mark keeps the order a stable sort would, without
    // the stable sort's buffer. The lists hold an entry for each entity of each axiom,
    // and the stop is asked once their entries since it was last asked pass the poll's
    // count.
    let mut sorted = 0usize;
    for list in ix.by_trigger.iter_mut().chain(ix.by_entity.iter_mut()) {
        list.sort_unstable_by_key(|&j| (!left[j as usize], j));
        sorted = sorted.saturating_add(list.len().max(1));
        if sorted >= POLL_EVERY {
            sorted = 0;
            if stop() {
                return Err(Stopped::Caller);
            }
        }
    }
    let ix = ix;
    let work = Work::new(budget, stop, meter);
    #[cfg(test)]
    let _done = RecordDone(&work);
    // the answer when the consistency is not known: every class incomplete
    let unknown = |over_budget| {
        Ok(CoverageRefs {
            consistency_known: false,
            incomplete: all(&classes)?,
            over_budget,
        })
    };
    // a left-out declaration or annotation is no logical content
    for (i, a) in wanted.iter().enumerate() {
        if polled(i, stop) {
            return Err(Stopped::Caller);
        }
        if !found.contains(a) && Index::indexed(a) {
            return unknown(false);
        }
    }
    // whether the extraction reached a left-out axiom, or None when it halted
    let hits = |x: &mut Extraction<'_>| -> Option<bool> {
        let mut hit = false;
        x.extend(
            &[],
            &mut |j| {
                if left[j] {
                    hit = true;
                    Step::Stop
                } else {
                    Step::Go
                }
            },
            &mut |_| Step::Go,
        );
        if !hit && work.halted.get().is_some() {
            None
        } else {
            Some(hit)
        }
    };
    // the answer of a pass that halted: every class incomplete past the bound, and an
    // error after the caller's stop or a refusal of memory
    let halted = || match work.halted.get() {
        Some(Halt::Stopped) => Err(Stopped::Caller),
        Some(Halt::Memory) => Err(Stopped::Memory),
        Some(Halt::Budget) | None => unknown(true),
    };
    // layer 1's base, which is also the first test of layer 2
    let mut bottom = Extraction::new(&ix, Mode::Bottom, None, &work);
    let Some(bottom_hit) = hits(&mut bottom) else {
        return halted();
    };
    if bottom_hit {
        let mut t = Extraction::new(&ix, Mode::Top, None, &work);
        let Some(top_hit) = hits(&mut t) else {
            return halted();
        };
        if top_hit {
            return unknown(false);
        }
    }
    let consistency_known = true;
    // layer 3 when its gates hold, which decides every class layer 1 decides and more
    if !meter.grow(ix.axioms.len()) {
        return Err(Stopped::Memory);
    }
    let terminology = ix.terminology_gate(stop)?;
    if terminology.is_none() {
        meter.free(ix.axioms.len());
    }
    let (mut base, base_hit) = match &terminology {
        Some(mask) => {
            let mut t = Extraction::new(&ix, Mode::Bottom, Some(mask), &work);
            let Some(hit) = hits(&mut t) else {
                return halted();
            };
            (t, hit)
        }
        None => (bottom, bottom_hit),
    };
    if base_hit {
        return Ok(CoverageRefs {
            consistency_known,
            incomplete: all(&classes)?,
            ..CoverageRefs::default()
        });
    }
    if !base.freeze() {
        return Err(Stopped::Memory);
    }
    // what is known of each entity's module: 1 holds no left-out axiom, 2 holds one
    if !meter.grow(ix.names.len()) {
        return Err(Stopped::Memory);
    }
    let mut status = vec![0u8; ix.names.len()];
    for e in base.signature_ids() {
        status[e as usize] = 1;
    }
    let mut incomplete: Vec<&'c Class> = Vec::new();
    let mut over_budget = false;
    for &c in &classes {
        if over_budget {
            // past the bound, a class no clean module covered is incomplete
            if ix.id(c.as_str()).is_some_and(|id| status[id as usize] != 1)
                && !meter.push(&mut incomplete, c)
            {
                return Err(Stopped::Memory);
            }
            continue;
        }
        let Some(id) = ix.id(c.as_str()) else {
            // named by no axiom: its module is the base's
            continue;
        };
        match status[id as usize] {
            1 => continue,
            2 => {
                if !meter.push(&mut incomplete, c) {
                    return Err(Stopped::Memory);
                }
                continue;
            }
            _ => {}
        }
        let dirty = std::cell::Cell::new(false);
        base.begin();
        base.extend(
            &[id],
            &mut |j| {
                if left[j] {
                    dirty.set(true);
                    Step::Stop
                } else {
                    Step::Go
                }
            },
            &mut |e| {
                if status[e as usize] == 2 {
                    dirty.set(true);
                    Step::Stop
                } else {
                    Step::Go
                }
            },
        );
        if let Some(h) = work.halted.get()
            && !dirty.get()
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
        } else if dirty.get() {
            status[id as usize] = 2;
            if !meter.push(&mut incomplete, c) {
                return Err(Stopped::Memory);
            }
        } else {
            // the module of each entity of a clean module is inside it, so clean too
            for e in base.added() {
                status[e as usize] = 1;
            }
            status[id as usize] = 1;
        }
    }
    incomplete.sort_unstable();
    incomplete.dedup();
    Ok(CoverageRefs {
        consistency_known,
        incomplete,
        over_budget,
    })
}

/// Owned wrapper over [`coverage_refs`] used by module coverage tests, with a meter that
/// refuses nothing.
#[cfg(test)]
pub(crate) fn coverage<'c>(
    axioms: &[&AxiomKind],
    left_out: &[&AxiomKind],
    consistent: bool,
    classes: impl IntoIterator<Item = &'c Class>,
    budget: usize,
    stop: &dyn Fn() -> bool,
) -> Result<Coverage, Stopped> {
    let meter = Meter::new(None);
    let classes = classes.into_iter().collect();
    let c = coverage_refs(axioms, left_out, consistent, classes, budget, stop, &meter)?;
    Ok(Coverage {
        consistency_known: c.consistency_known,
        incomplete: c.incomplete.into_iter().cloned().collect(),
        over_budget: c.over_budget,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Halt {
    Budget,
    Stopped,
    Memory,
}

/// The work of a pass: the axioms its extractions looked at, the bound on them, the
/// caller's stop and the meter of its memory, which every extraction of the pass shares.
struct Work<'s> {
    done: std::cell::Cell<usize>,
    poll_ticks: std::cell::Cell<usize>,
    budget: usize,
    stop: &'s dyn Fn() -> bool,
    halted: std::cell::Cell<Option<Halt>>,
    meter: &'s Meter<'s>,
}

impl<'s> Work<'s> {
    fn new(budget: usize, stop: &'s dyn Fn() -> bool, meter: &'s Meter<'s>) -> Self {
        Self {
            done: std::cell::Cell::new(0),
            poll_ticks: std::cell::Cell::new(0),
            budget,
            stop,
            halted: std::cell::Cell::new(None),
            meter,
        }
    }

    /// Admits `bytes` more through the meter; false halts the pass.
    fn grow(&self, bytes: usize) -> bool {
        self.metered(self.meter.grow(bytes))
    }

    fn push<T>(&self, v: &mut Vec<T>, x: T) -> bool {
        self.metered(self.meter.push(v, x))
    }

    fn hash_map_entry<'a, K: Eq + std::hash::Hash, V: Default>(
        &self,
        map: &'a mut FxHashMap<K, V>,
        key: K,
    ) -> Option<&'a mut V> {
        let out = self.meter.hash_map_entry(map, key);
        if out.is_none() {
            self.halted.set(Some(Halt::Memory));
        }
        out
    }

    fn metered(&self, admitted: bool) -> bool {
        if !admitted {
            self.halted.set(Some(Halt::Memory));
        }
        admitted
    }

    /// Counts one visited or rejected posting toward the cooperative poll cadence; false
    /// when the pass halts.
    fn poll_step(&self) -> bool {
        if self.halted.get().is_some() {
            return false;
        }
        let p = self.poll_ticks.get().saturating_add(1);
        self.poll_ticks.set(p);
        if p.is_multiple_of(POLL_EVERY) {
            #[cfg(test)]
            EXTRACTION_POLLS.set(true);
            let stopped = (self.stop)();
            #[cfg(test)]
            EXTRACTION_POLLS.set(false);
            if stopped {
                self.halted.set(Some(Halt::Stopped));
                return false;
            }
        }
        true
    }

    /// Counts one axiom looked at; false when the pass halts.
    fn step(&self) -> bool {
        if self.halted.get().is_some() {
            return false;
        }
        let n = self.done.get() + 1;
        self.done.set(n);
        if n > self.budget {
            self.halted.set(Some(Halt::Budget));
            return false;
        }
        self.poll_step()
    }
}

/// The logical axioms with the entities of each, by numbers.
struct Index<'a> {
    /// the logical axioms other than declarations
    axioms: Vec<&'a AxiomKind>,
    /// the place in `axioms` of each axiom given
    place: Vec<Option<u32>>,
    /// the entities of each axiom
    sigs: Vec<Vec<u32>>,
    /// the axioms of each entity
    by_entity: Vec<Vec<u32>>,
    /// the axioms whose bottom-locality each entity can change ([`bottom_deps`]): an
    /// entity outside this list enters the signature without changing it
    by_trigger: Vec<Vec<u32>>,
    /// for each axiom, the sets of entities one of which must lie in the signature for
    /// the axiom not to be bottom-local ([`bottom_needs`]), or None when there are none
    needs: Vec<Option<Vec<Vec<u32>>>>,
    /// what the literals of each axiom are, found once when the index is built, so that
    /// the locality rules never check a literal again
    lits: Vec<Lits>,
    ids: FxHashMap<String, u32>,
    names: Vec<String>,
}

/// What the literals of an axiom are, for the locality rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Lits {
    /// the axiom holds a literal outside its datatype's lexical space ([`ill_literal`])
    ill: bool,
    /// the axiom is a data property assertion whose literal is in its datatype's lexical
    /// space
    typed: bool,
}

impl Lits {
    fn of(k: &AxiomKind) -> Lits {
        // a positive data property assertion holds one literal, checked once for both
        if let AxiomKind::DataPropertyAssertion(_, _, l) = k {
            let v = crate::datatypes::lexical(l.datatype(), l.value());
            return Lits {
                ill: v == Some(false),
                typed: v == Some(true),
            };
        }
        Lits {
            ill: ill_literal(k),
            typed: false,
        }
    }
}

impl<'a> Index<'a> {
    fn indexed(k: &AxiomKind) -> bool {
        crate::classify::logical(k) && !matches!(k, AxiomKind::Declaration(_))
    }

    fn new(given: &[&'a AxiomKind]) -> Index<'a> {
        match Index::build(given, None, &|| false) {
            Ok(ix) => ix,
            Err(_) => unreachable!("an index without a meter or a stop always finishes"),
        }
    }

    /// The index of `given`, with each growth admitted through `meter` when there is one.
    /// `stop` is asked every [`POLL_EVERY`] axioms, while the axioms are counted and
    /// while they are indexed.
    fn build(
        given: &[&'a AxiomKind],
        meter: Option<&Meter<'_>>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Index<'a>, Halt> {
        let refused = |admitted: bool| if admitted { Ok(()) } else { Err(Halt::Memory) };
        let mut n = 0usize;
        for (i, k) in given.iter().enumerate() {
            if polled(i, stop) {
                return Err(Halt::Stopped);
            }
            if Index::indexed(k) {
                n += 1;
            }
        }
        refused(grow(
            meter,
            size_of::<Option<u32>>()
                .saturating_mul(given.len())
                .saturating_add(
                    size_of::<&AxiomKind>()
                        .saturating_add(size_of::<Vec<u32>>())
                        .saturating_add(size_of::<Option<Vec<Vec<u32>>>>())
                        .saturating_add(size_of::<Lits>())
                        .saturating_mul(n),
                ),
        ))?;
        let mut ix = Index {
            axioms: Vec::with_capacity(n),
            place: Vec::with_capacity(given.len()),
            sigs: Vec::with_capacity(n),
            by_entity: Vec::new(),
            by_trigger: Vec::new(),
            needs: Vec::with_capacity(n),
            lits: Vec::with_capacity(n),
            ids: FxHashMap::default(),
            names: Vec::new(),
        };
        let id_entry = size_of::<(String, u32)>();
        for (i, k) in given.iter().enumerate() {
            if polled(i, stop) {
                return Err(Halt::Stopped);
            }
            if !Index::indexed(k) {
                ix.place.push(None);
                continue;
            }
            let j = ix.axioms.len() as u32;
            ix.place.push(Some(j));
            ix.axioms.push(k);
            // The walk of the axiom is admitted before it allocates anything, and held
            // until the index has taken the axiom.
            let walk = if meter.is_some() { walk_bound(k) } else { 0 };
            refused(grow(meter, walk))?;
            let mut s = Signature::default();
            s.axiom(k);
            let lits = Lits::of(k);
            ix.lits.push(lits);
            // an axiom with an ill-typed literal is never local, so nothing it needs
            let alts = bottom_needs(k).filter(|_| !lits.ill);
            // counted first, so that the list is allocated once at its size
            let mut count = 0usize;
            bottom_deps(k, &mut |_| count += 1);
            let mut deps: Vec<&str> = Vec::with_capacity(count);
            bottom_deps(k, &mut |iri| deps.push(iri));
            deps.sort_unstable();
            deps.dedup();
            refused(grow(meter, s.0.len().saturating_mul(size_of::<u32>())))?;
            let mut sig = Vec::with_capacity(s.0.len());
            for e in s.0 {
                let iri = e.iri().as_str();
                let id = match ix.ids.get(iri) {
                    Some(&id) => id,
                    None => {
                        // the key and the name are two copies of the IRI
                        refused(grow(meter, iri.len().saturating_mul(2)))?;
                        let id = ix.names.len() as u32;
                        refused(push(meter, &mut ix.names, iri.to_string()))?;
                        refused(push(meter, &mut ix.by_entity, Vec::new()))?;
                        refused(push(meter, &mut ix.by_trigger, Vec::new()))?;
                        // the table moves on the insert, beside everything above
                        if let Some(m) = meter
                            && ix.ids.len() == ix.ids.capacity()
                        {
                            let cap = ix.ids.capacity();
                            let old = crate::classify::hash_table_size(cap, id_entry);
                            let new = crate::classify::next_hash_table_bytes(cap, id_entry)
                                .unwrap_or(usize::MAX);
                            refused(m.regrow(old, new))?;
                        }
                        ix.ids.insert(iri.to_string(), id);
                        id
                    }
                };
                // A punned IRI contributes once. The posting tail already
                // records membership, including for very wide signatures.
                if ix.by_entity[id as usize].last() != Some(&j) {
                    sig.push(id);
                    refused(push(meter, &mut ix.by_entity[id as usize], j))?;
                }
            }
            ix.sigs.push(sig);
            // an IRI without a number is in no signature, so a set holding it is never
            // inside one and drops out
            let needs = match alts {
                None => None,
                Some(alts) => {
                    let kept = |set: &Vec<&str>| set.iter().all(|iri| ix.ids.contains_key(*iri));
                    let bytes = alts
                        .len()
                        .saturating_mul(size_of::<Vec<u32>>())
                        .saturating_add(
                            alts.iter()
                                .filter(|set| kept(set))
                                .map(|set| set.len().saturating_mul(size_of::<u32>()))
                                .fold(0usize, usize::saturating_add),
                        );
                    refused(grow(meter, bytes))?;
                    let mut out: Vec<Vec<u32>> = Vec::with_capacity(alts.len());
                    for set in alts.iter().filter(|set| kept(set)) {
                        let mut ids = Vec::with_capacity(set.len());
                        ids.extend(set.iter().map(|iri| ix.ids[*iri]));
                        out.push(ids);
                    }
                    Some(out)
                }
            };
            ix.needs.push(needs);
            for iri in deps {
                // an entity the signature walk does not name, such as owl:Thing, is never
                // in a signature that the extraction grows
                if let Some(&id) = ix.ids.get(iri) {
                    refused(push(meter, &mut ix.by_trigger[id as usize], j))?;
                }
            }
            if let Some(m) = meter {
                m.free(walk);
            }
        }
        Ok(ix)
    }

    fn id(&self, iri: &str) -> Option<u32> {
        self.ids.get(iri).copied()
    }

    fn axiom_of(&self, given: usize) -> Option<usize> {
        self.place[given].map(|j| j as usize)
    }

    /// The axioms of the terminology, when layer 3's syntactic gates hold: no axiom
    /// outside the assertions and keys holds a nominal, and no axiom holds the universal
    /// object property.
    /// `stop` is asked every [`POLL_EVERY`] axioms, and true answers
    /// [`Stopped::Caller`], which is not a gate that fails.
    fn terminology_gate(&self, stop: &dyn Fn() -> bool) -> Result<Option<Vec<bool>>, Stopped> {
        if self.ids.contains_key(vocab::OWL_TOP_OBJECT_PROPERTY) {
            return Ok(None);
        }
        let mut mask = Vec::with_capacity(self.axioms.len());
        for (j, k) in self.axioms.iter().enumerate() {
            if polled(j, stop) {
                return Err(Stopped::Caller);
            }
            let assertion = assertion_or_key(k);
            if !assertion && names_nominal(k) {
                return Ok(None);
            }
            mask.push(!assertion);
        }
        Ok(Some(mask))
    }
}

/// Whether an axiom is an assertion or a key, the axioms that constrain only named
/// individuals and that layer 3 leaves out.
fn assertion_or_key(k: &AxiomKind) -> bool {
    matches!(
        k,
        AxiomKind::ClassAssertion(..)
            | AxiomKind::ObjectPropertyAssertion(..)
            | AxiomKind::NegativeObjectPropertyAssertion(..)
            | AxiomKind::DataPropertyAssertion(..)
            | AxiomKind::NegativeDataPropertyAssertion(..)
            | AxiomKind::SameIndividual(..)
            | AxiomKind::DifferentIndividuals(..)
            | AxiomKind::HasKey(..)
    )
}

/// Whether an axiom holds `ObjectOneOf` or `ObjectHasValue`, the class expressions that
/// name individuals, named or anonymous.
fn names_nominal(k: &AxiomKind) -> bool {
    use AxiomKind as K;
    match k {
        K::SubClassOf(a, b) => nominal(a) || nominal(b),
        K::EquivalentClasses(cs) => cs.iter().any(nominal),
        K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => cs.iter().any(nominal),
        K::ObjectPropertyDomain(_, c)
        | K::ObjectPropertyRange(_, c)
        | K::DataPropertyDomain(_, c)
        | K::ClassAssertion(c, _)
        | K::HasKey(c, _, _) => nominal(c),
        _ => false,
    }
}

fn nominal(c: &ClassExpression) -> bool {
    use ClassExpression as C;
    match c {
        C::ObjectOneOf(_) | C::ObjectHasValue(..) => true,
        C::Class(_) | C::ObjectHasSelf(_) => false,
        C::ObjectComplementOf(c) => nominal(c),
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => cs.iter().any(nominal),
        C::ObjectSomeValuesFrom(_, c) | C::ObjectAllValuesFrom(_, c) => nominal(c),
        C::ObjectMinCardinality(_, _, c)
        | C::ObjectMaxCardinality(_, _, c)
        | C::ObjectExactCardinality(_, _, c) => c.as_deref().is_some_and(nominal),
        C::DataSomeValuesFrom(..)
        | C::DataAllValuesFrom(..)
        | C::DataHasValue(..)
        | C::DataMinCardinality(..)
        | C::DataMaxCardinality(..)
        | C::DataExactCardinality(..) => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Bottom,
    Top,
}

enum Step {
    Go,
    Stop,
}

/// A module being extracted, which can be kept as the base of several extensions: the
/// state of the base is frozen, and each extension after [`begin`](Extraction::begin)
/// adds to it by stamps that the next one forgets.
struct Extraction<'i> {
    ix: &'i Index<'i>,
    work: Option<&'i Work<'i>>,
    mode: Mode,
    include: Option<&'i [bool]>,
    base_sig: Vec<bool>,
    base_mod: Vec<bool>,
    sig_stamp: Vec<u32>,
    mod_stamp: Vec<u32>,
    stamp: u32,
    frozen: bool,
    count_postings: bool,
    added: Vec<u32>,
}

impl<'i> Extraction<'i> {
    fn new(
        ix: &'i Index<'i>,
        mode: Mode,
        include: Option<&'i Vec<bool>>,
        work: impl Into<Option<&'i Work<'i>>>,
    ) -> Extraction<'i> {
        let work = work.into();
        // a refusal halts the pass, which then extends nothing
        let admitted = work.is_none_or(|w| w.grow(ix.names.len().saturating_add(ix.axioms.len())));
        let (base_sig, base_mod) = if admitted {
            (vec![false; ix.names.len()], vec![false; ix.axioms.len()])
        } else {
            (Vec::new(), Vec::new())
        };
        Extraction {
            ix,
            work,
            mode,
            include: include.map(|v| v.as_slice()),
            base_sig,
            base_mod,
            sig_stamp: Vec::new(),
            mod_stamp: Vec::new(),
            stamp: 0,
            frozen: false,
            count_postings: false,
            added: Vec::new(),
        }
    }

    /// Keeps the module as the base of later extensions; false when the meter refused
    /// the stamps, which leaves the extraction unfrozen and the pass halted.
    fn freeze(&mut self) -> bool {
        let bytes = self
            .ix
            .names
            .len()
            .saturating_add(self.ix.axioms.len())
            .saturating_mul(size_of::<u32>());
        if self.work.is_some_and(|w| !w.grow(bytes)) {
            return false;
        }
        self.frozen = true;
        // no stamp is current until the first extension begins
        self.stamp = 1;
        self.sig_stamp = vec![0; self.ix.names.len()];
        self.mod_stamp = vec![0; self.ix.axioms.len()];
        true
    }

    /// Whether the meter refused a growth of the pass, which then extends nothing more.
    fn refused(&self) -> bool {
        self.work
            .is_some_and(|w| w.halted.get() == Some(Halt::Memory))
    }

    /// The bytes the meter counts for this extraction.
    fn bytes(&self) -> usize {
        let stamps = self
            .sig_stamp
            .capacity()
            .saturating_add(self.mod_stamp.capacity())
            .saturating_add(self.added.capacity())
            .saturating_mul(size_of::<u32>());
        self.base_sig
            .capacity()
            .saturating_add(self.base_mod.capacity())
            .saturating_add(stamps)
    }

    /// Starts an extension of the frozen base.
    fn begin(&mut self) {
        self.stamp += 1;
        self.added.clear();
    }

    /// The entities an extension added to the base.
    fn added(&self) -> impl Iterator<Item = u32> + '_ {
        self.added.iter().copied()
    }

    fn signature_ids(&self) -> impl Iterator<Item = u32> + '_ {
        (0..self.ix.names.len() as u32).filter(|&e| self.has_id(e))
    }

    fn signature(&self) -> impl Iterator<Item = &str> + '_ {
        self.signature_ids()
            .map(|e| self.ix.names[e as usize].as_str())
    }

    fn has_id(&self, e: u32) -> bool {
        self.base_sig[e as usize] || (self.frozen && self.sig_stamp[e as usize] == self.stamp)
    }

    fn in_module(&self, j: usize) -> bool {
        self.base_mod[j] || (self.frozen && self.mod_stamp[j] == self.stamp)
    }

    /// Adds `e` to the signature; false when it was there already or when the meter
    /// refused the list of added entities, which [`refused`](Extraction::refused) tells.
    fn add_entity(&mut self, e: u32) -> bool {
        if self.has_id(e) {
            return false;
        }
        if self.frozen {
            let admitted = match self.work {
                Some(w) => w.push(&mut self.added, e),
                None => {
                    self.added.push(e);
                    true
                }
            };
            if !admitted {
                return false;
            }
            self.sig_stamp[e as usize] = self.stamp;
        } else {
            self.base_sig[e as usize] = true;
        }
        true
    }

    fn add_axiom(&mut self, j: usize) {
        if self.frozen {
            self.mod_stamp[j] = self.stamp;
        } else {
            self.base_mod[j] = true;
        }
    }

    fn local(&self, j: usize) -> bool {
        let has = |iri: &str| self.ix.id(iri).is_some_and(|e| self.has_id(e));
        let k = self.ix.axioms[j];
        let lits = self.ix.lits[j];
        match self.mode {
            Mode::Bottom => bottom_local_with(k, &Sig(&has), lits),
            Mode::Top => top_local_with(k, &Sig(&has), lits),
        }
    }

    /// Adds `seed` to the signature and the axioms that are then not local, until none
    /// is. An unfrozen extraction first takes the axioms that are not local for the
    /// empty signature. `axiom` sees each axiom before it enters, and `entity` each
    /// entity, and either can stop the extraction.
    fn extend(
        &mut self,
        seed: &[u32],
        axiom: &mut dyn FnMut(usize) -> Step,
        entity: &mut dyn FnMut(u32) -> Step,
    ) {
        // a pass that halted extends nothing more
        if self.work.is_some_and(|w| w.halted.get().is_some()) {
            return;
        }
        let mut queue: Vec<u32> = Vec::new();
        self.extend_with(&mut queue, seed, axiom, entity);
        if let Some(w) = self.work {
            w.meter
                .free(queue.capacity().saturating_mul(size_of::<u32>()));
        }
    }

    fn extend_with(
        &mut self,
        queue: &mut Vec<u32>,
        seed: &[u32],
        axiom: &mut dyn FnMut(usize) -> Step,
        entity: &mut dyn FnMut(u32) -> Step,
    ) {
        for &e in seed {
            if self.work.is_some_and(|w| !w.poll_step()) {
                return;
            }
            if let Step::Stop = entity(e) {
                return;
            }
            if self.add_entity(e) {
                if !self.queue(queue, e) {
                    return;
                }
            } else if self.refused() {
                return;
            }
        }
        if !self.frozen {
            for j in 0..self.ix.axioms.len() {
                if !self.take(j, axiom, entity, queue) {
                    return;
                }
            }
        }
        // an axiom whose locality the new entity cannot change needs no check
        let ix: &'i Index<'i> = self.ix;
        let lists = match self.mode {
            Mode::Bottom => &ix.by_trigger,
            Mode::Top => &ix.by_entity,
        };
        while let Some(e) = queue.pop() {
            for &j in &lists[e as usize] {
                if !self.take(j as usize, axiom, entity, queue) {
                    return;
                }
            }
        }
    }

    /// Pushes `e` onto the queue of an extension, through the meter when there is one.
    fn queue(&self, queue: &mut Vec<u32>, e: u32) -> bool {
        match self.work {
            Some(w) => w.push(queue, e),
            None => {
                queue.push(e);
                true
            }
        }
    }

    /// Takes the axiom `j` into the module when it is included and not local; false when
    /// a callback stopped the extraction.
    fn take(
        &mut self,
        j: usize,
        axiom: &mut dyn FnMut(usize) -> Step,
        entity: &mut dyn FnMut(u32) -> Step,
        queue: &mut Vec<u32>,
    ) -> bool {
        let skip = self.include.is_some_and(|m| !m[j]) || self.in_module(j);
        if let Some(w) = self.work {
            if !skip || self.count_postings {
                if !w.step() {
                    return false;
                }
            } else if !w.poll_step() {
                return false;
            }
        }
        if skip {
            return true;
        }
        // the cheap necessary condition first, then the rules
        if self.mode == Mode::Bottom
            && let Some(alts) = &self.ix.needs[j]
            && !alts.iter().any(|set| set.iter().all(|&e| self.has_id(e)))
        {
            return true;
        }
        if self.local(j) {
            return true;
        }
        if let Step::Stop = axiom(j) {
            return false;
        }
        self.add_axiom(j);
        for i in 0..self.ix.sigs[j].len() {
            let e = self.ix.sigs[j][i];
            if self.has_id(e) {
                continue;
            }
            if let Step::Stop = entity(e) {
                return false;
            }
            if !self.add_entity(e) || !self.queue(queue, e) {
                // the entity was not in the signature, so only a refusal stops its add
                return false;
            }
        }
        true
    }
}

impl Drop for Extraction<'_> {
    fn drop(&mut self) {
        if let Some(w) = self.work {
            w.meter.free(self.bytes());
        }
    }
}

struct Sig<'s>(&'s dyn Fn(&str) -> bool);

impl Sig<'_> {
    fn has(&self, iri: &str) -> bool {
        (self.0)(iri)
    }

    /// Bottom mode: whether the property is empty once the entities outside the
    /// signature are. The universal property never is.
    fn outside_ope(&self, p: &ObjectPropertyExpression) -> bool {
        let n = p.named().as_str();
        n != vocab::OWL_TOP_OBJECT_PROPERTY && !self.has(n)
    }

    fn outside_dp(&self, p: &DataProperty) -> bool {
        p.as_str() != vocab::OWL_TOP_DATA_PROPERTY && !self.has(p.as_str())
    }

    /// Bottom mode: whether the class is empty once the entities outside the signature
    /// are.
    fn bottom_class(&self, c: &Class) -> bool {
        c.as_str() == vocab::OWL_NOTHING || c.as_str() != vocab::OWL_THING && !self.has(c.as_str())
    }

    /// Bottom mode: whether the expression is empty once the entities outside the
    /// signature are.
    fn bottom(&self, c: &ClassExpression) -> bool {
        use ClassExpression as C;
        match c {
            C::Class(c) => self.bottom_class(c),
            C::ObjectComplementOf(c) => self.top(c),
            C::ObjectIntersectionOf(cs) => cs.iter().any(|c| self.bottom(c)),
            C::ObjectUnionOf(cs) => cs.iter().all(|c| self.bottom(c)),
            C::ObjectSomeValuesFrom(p, c) => self.outside_ope(p) || self.bottom(c),
            C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => self.outside_ope(p),
            C::ObjectMinCardinality(n, p, c) | C::ObjectExactCardinality(n, p, c) => {
                *n > 0 && (self.outside_ope(p) || c.as_deref().is_some_and(|c| self.bottom(c)))
            }
            C::DataSomeValuesFrom(ps, _) => ps.iter().any(|p| self.outside_dp(p)),
            C::DataHasValue(p, _) => self.outside_dp(p),
            C::DataMinCardinality(n, p, _) | C::DataExactCardinality(n, p, _) => {
                *n > 0 && self.outside_dp(p)
            }
            C::ObjectOneOf(is) => is.is_empty(),
            C::ObjectAllValuesFrom(..)
            | C::ObjectMaxCardinality(..)
            | C::DataAllValuesFrom(..)
            | C::DataMaxCardinality(..) => false,
        }
    }

    /// Bottom mode: whether the expression is everything once the entities outside the
    /// signature are empty.
    fn top(&self, c: &ClassExpression) -> bool {
        use ClassExpression as C;
        match c {
            C::Class(c) => c.as_str() == vocab::OWL_THING,
            C::ObjectComplementOf(c) => self.bottom(c),
            C::ObjectIntersectionOf(cs) => cs.iter().all(|c| self.top(c)),
            C::ObjectUnionOf(cs) => cs.iter().any(|c| self.top(c)),
            C::ObjectAllValuesFrom(p, c) => self.outside_ope(p) || self.top(c),
            C::ObjectMaxCardinality(_, p, c) => {
                self.outside_ope(p) || c.as_deref().is_some_and(|c| self.bottom(c))
            }
            C::ObjectMinCardinality(0, ..) | C::DataMinCardinality(0, ..) => true,
            C::DataAllValuesFrom(ps, _) => ps.iter().any(|p| self.outside_dp(p)),
            C::DataMaxCardinality(_, p, _) => self.outside_dp(p),
            _ => false,
        }
    }

    /// Top mode: whether the property is every pair once the entities outside the
    /// signature are. The empty property never is.
    fn full_ope(&self, p: &ObjectPropertyExpression) -> bool {
        let n = p.named().as_str();
        n == vocab::OWL_TOP_OBJECT_PROPERTY
            || n != vocab::OWL_BOTTOM_OBJECT_PROPERTY && !self.has(n)
    }

    fn full_dp(&self, p: &DataProperty) -> bool {
        let n = p.as_str();
        n == vocab::OWL_TOP_DATA_PROPERTY || n != vocab::OWL_BOTTOM_DATA_PROPERTY && !self.has(n)
    }

    /// Top mode: whether the expression is everything once the classes outside the
    /// signature are everything and the properties outside it every pair.
    fn t_top(&self, c: &ClassExpression) -> bool {
        use ClassExpression as C;
        match c {
            C::Class(c) => {
                c.as_str() == vocab::OWL_THING
                    || c.as_str() != vocab::OWL_NOTHING && !self.has(c.as_str())
            }
            C::ObjectComplementOf(c) => self.t_bottom(c),
            C::ObjectIntersectionOf(cs) => cs.iter().all(|c| self.t_top(c)),
            C::ObjectUnionOf(cs) => cs.iter().any(|c| self.t_top(c)),
            // every element has every element as a successor, and the domain is not empty
            C::ObjectSomeValuesFrom(p, c) => self.full_ope(p) && self.t_top(c),
            C::ObjectAllValuesFrom(_, c) => self.t_top(c),
            C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => self.full_ope(p),
            C::ObjectMinCardinality(0, ..) | C::DataMinCardinality(0, ..) => true,
            C::ObjectMinCardinality(1, p, c) => {
                self.full_ope(p) && c.as_deref().is_none_or(|c| self.t_top(c))
            }
            C::ObjectMaxCardinality(_, _, c) => c.as_deref().is_some_and(|c| self.t_bottom(c)),
            // a data property every pair would need every literal well typed, so the data
            // expressions are not decided
            _ => false,
        }
    }

    /// Top mode: whether the expression is empty once the classes outside the signature
    /// are everything and the properties outside it every pair.
    fn t_bottom(&self, c: &ClassExpression) -> bool {
        use ClassExpression as C;
        match c {
            C::Class(c) => c.as_str() == vocab::OWL_NOTHING,
            C::ObjectComplementOf(c) => self.t_top(c),
            C::ObjectIntersectionOf(cs) => cs.iter().any(|c| self.t_bottom(c)),
            C::ObjectUnionOf(cs) => cs.iter().all(|c| self.t_bottom(c)),
            C::ObjectSomeValuesFrom(_, c) => self.t_bottom(c),
            C::ObjectMinCardinality(n, _, Some(c)) | C::ObjectExactCardinality(n, _, Some(c)) => {
                *n > 0 && self.t_bottom(c)
            }
            // every element has a successor, none of them in the filler
            C::ObjectAllValuesFrom(p, c) => self.full_ope(p) && self.t_bottom(c),
            C::ObjectOneOf(is) => is.is_empty(),
            _ => false,
        }
    }
}

/// The IRIs whose presence in the signature [`bottom_local`] can read for the axiom, in
/// any branch: its answer is a function of them alone, so an entity outside them enters
/// the signature without changing it. Each case mirrors one of [`bottom_local`].
fn bottom_deps<'k>(k: &'k AxiomKind, out: &mut dyn FnMut(&'k str)) {
    use AxiomKind as K;
    let ope =
        |p: &'k ObjectPropertyExpression, out: &mut dyn FnMut(&'k str)| out(p.named().as_str());
    match k {
        K::SubClassOf(a, b) => {
            ce_bottom_deps(a, out);
            ce_top_deps(b, out);
        }
        K::EquivalentClasses(cs) => {
            for c in cs {
                ce_bottom_deps(c, out);
                ce_top_deps(c, out);
            }
        }
        K::DisjointClasses(cs) => cs.iter().for_each(|c| ce_bottom_deps(c, out)),
        K::DisjointUnion(c, cs) => {
            out(c.as_str());
            cs.iter().for_each(|c| ce_bottom_deps(c, out));
        }
        K::SubObjectPropertyOf(p, _) => match p {
            SubObjectPropertyExpression::Expression(p) => ope(p, out),
            SubObjectPropertyExpression::Chain(ps) => ps.iter().for_each(|p| ope(p, out)),
        },
        K::EquivalentObjectProperties(ps) => ps.iter().for_each(|p| ope(p, out)),
        K::DisjointObjectProperties(ps) => ps.iter().for_each(|p| ope(p, out)),
        K::InverseObjectProperties(p, q) => {
            ope(p, out);
            ope(q, out);
        }
        K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
            ope(p, out);
            ce_top_deps(c, out);
        }
        K::FunctionalObjectProperty(p)
        | K::InverseFunctionalObjectProperty(p)
        | K::IrreflexiveObjectProperty(p)
        | K::SymmetricObjectProperty(p)
        | K::AsymmetricObjectProperty(p)
        | K::TransitiveObjectProperty(p)
        | K::NegativeObjectPropertyAssertion(p, _, _) => ope(p, out),
        K::SubDataPropertyOf(p, _)
        | K::DataPropertyRange(p, _)
        | K::FunctionalDataProperty(p)
        | K::NegativeDataPropertyAssertion(p, _, _) => out(p.as_str()),
        K::EquivalentDataProperties(ps) => ps.iter().for_each(|p| out(p.as_str())),
        K::DisjointDataProperties(ps) => ps.iter().for_each(|p| out(p.as_str())),
        K::DataPropertyDomain(p, c) => {
            out(p.as_str());
            ce_top_deps(c, out);
        }
        K::ClassAssertion(c, _) => ce_top_deps(c, out),
        K::HasKey(c, ps, ds) => {
            ce_bottom_deps(c, out);
            ps.iter().for_each(|p| ope(p, out));
            ds.iter().for_each(|p| out(p.as_str()));
        }
        // local for every signature, or for none
        _ => {}
    }
}

/// Sets of IRIs one of which must lie wholly in the signature for the axiom not to be
/// bottom-local, or None when [`bottom_local`] can call it non-local whatever the
/// signature holds. Each case follows from one of [`bottom_local`]: an axiom about classes
/// needs a class expression that is not empty, and one about properties a property that
/// is not. An empty list means the axiom is local for every signature. Each set is built
/// in place by pushes, and the list of sets has room for one per operand, which
/// [`walk_bound`] counts.
fn bottom_needs(k: &AxiomKind) -> Option<Vec<Vec<&str>>> {
    use AxiomKind as K;
    fn ope(p: &ObjectPropertyExpression) -> Vec<&str> {
        named_ope(p).into_iter().collect()
    }
    fn dp(p: &DataProperty) -> Vec<&str> {
        named_dp(p).into_iter().collect()
    }
    fn nonempty(c: &ClassExpression) -> Option<Vec<&str>> {
        let mut set = Vec::new();
        nonempty_needs(c, &mut set).then_some(set)
    }
    fn each<'c>(
        first: Option<Vec<&'c str>>,
        cs: impl ExactSizeIterator<Item = &'c ClassExpression>,
    ) -> Vec<Vec<&'c str>> {
        let mut sets = Vec::with_capacity(cs.len().saturating_add(usize::from(first.is_some())));
        sets.extend(first);
        for c in cs {
            sets.extend(nonempty(c));
        }
        sets
    }
    Some(match k {
        K::SubClassOf(a, _) => nonempty(a).into_iter().collect(),
        K::EquivalentClasses(cs) => each(None, cs.iter()),
        K::DisjointClasses(cs) => each(None, cs.iter()),
        K::DisjointUnion(c, cs) => {
            let first = class_needs(c).map(|iri| iri.into_iter().collect());
            each(first, cs.iter())
        }
        K::SubObjectPropertyOf(p, _) => vec![match p {
            SubObjectPropertyExpression::Expression(p) => ope(p),
            SubObjectPropertyExpression::Chain(ps) => ps.iter().filter_map(named_ope).collect(),
        }],
        K::EquivalentObjectProperties(ps) => ps.iter().map(ope).collect(),
        K::DisjointObjectProperties(ps) => ps.iter().map(ope).collect(),
        K::InverseObjectProperties(p, q) => vec![ope(p), ope(q)],
        K::ObjectPropertyDomain(p, _)
        | K::ObjectPropertyRange(p, _)
        | K::FunctionalObjectProperty(p)
        | K::InverseFunctionalObjectProperty(p)
        | K::IrreflexiveObjectProperty(p)
        | K::SymmetricObjectProperty(p)
        | K::AsymmetricObjectProperty(p)
        | K::TransitiveObjectProperty(p)
        | K::NegativeObjectPropertyAssertion(p, _, _) => vec![ope(p)],
        K::SubDataPropertyOf(p, _)
        | K::DataPropertyDomain(p, _)
        | K::DataPropertyRange(p, _)
        | K::FunctionalDataProperty(p)
        | K::NegativeDataPropertyAssertion(p, _, _) => vec![dp(p)],
        K::EquivalentDataProperties(ps) => ps.iter().map(dp).collect(),
        K::DisjointDataProperties(ps) => ps.iter().map(dp).collect(),
        K::HasKey(c, ps, ds) => nonempty(c)
            .map(|mut set| {
                set.extend(ps.iter().filter_map(named_ope));
                set.extend(ds.iter().filter_map(named_dp));
                set
            })
            .into_iter()
            .collect(),
        K::Declaration(_)
        | K::AnnotationAssertion(..)
        | K::SubAnnotationPropertyOf(..)
        | K::AnnotationPropertyDomain(..)
        | K::AnnotationPropertyRange(..) => Vec::new(),
        _ => return None,
    })
}

/// The property's IRI, which a signature must hold for the property not to be empty, or
/// None for the universal property, which never is.
fn named_ope(p: &ObjectPropertyExpression) -> Option<&str> {
    let n = p.named().as_str();
    (n != vocab::OWL_TOP_OBJECT_PROPERTY).then_some(n)
}

fn named_dp(p: &DataProperty) -> Option<&str> {
    let n = p.as_str();
    (n != vocab::OWL_TOP_DATA_PROPERTY).then_some(n)
}

/// Pushes onto `set` the IRIs that must all lie in the signature for [`Sig::bottom`] to
/// be false of the expression, and answers false when it is true whatever the signature,
/// as for owl:Nothing, in which case `set` holds no answer.
fn nonempty_needs<'c>(c: &'c ClassExpression, set: &mut Vec<&'c str>) -> bool {
    use ClassExpression as C;
    match c {
        C::Class(c) => match class_needs(c) {
            None => false,
            Some(iris) => {
                set.extend(iris);
                true
            }
        },
        C::ObjectIntersectionOf(cs) => cs.iter().all(|c| nonempty_needs(c, set)),
        C::ObjectSomeValuesFrom(p, c) => {
            if !nonempty_needs(c, set) {
                return false;
            }
            set.extend(named_ope(p));
            true
        }
        C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => {
            set.extend(named_ope(p));
            true
        }
        C::ObjectMinCardinality(n, p, c) | C::ObjectExactCardinality(n, p, c) if *n > 0 => {
            if let Some(c) = c
                && !nonempty_needs(c, set)
            {
                return false;
            }
            set.extend(named_ope(p));
            true
        }
        C::DataSomeValuesFrom(ps, _) => {
            set.extend(ps.iter().filter_map(named_dp));
            true
        }
        C::DataHasValue(p, _) => {
            set.extend(named_dp(p));
            true
        }
        C::DataMinCardinality(n, p, _) | C::DataExactCardinality(n, p, _) if *n > 0 => {
            set.extend(named_dp(p));
            true
        }
        C::ObjectOneOf(is) if is.is_empty() => false,
        // a union, a complement, a universal or an upper bound can be non-empty with no
        // entity of its own in the signature
        _ => true,
    }
}

/// The IRIs a signature must hold for a class not to be empty, or None for owl:Nothing,
/// which always is.
fn class_needs(c: &Class) -> Option<Option<&str>> {
    match c.as_str() {
        vocab::OWL_NOTHING => None,
        vocab::OWL_THING => Some(None),
        iri => Some(Some(iri)),
    }
}

/// An upper bound, found without allocating, on what the index's walk of one axiom holds
/// at once: the signature's set with its copies of the axiom's IRIs, the needed sets of
/// [`bottom_needs`], the triggers of [`bottom_deps`] and the scratch of the literals'
/// checks ([`Lits::of`]). The walk names each entity reference of the axiom at most once
/// in each of them.
///
/// The set's copies, and the copy of an IRI the axiom names twice, which the set drops,
/// are within twice the axiom's own heap. Each needed set grows by pushes, so it holds at
/// most twice its entries, or the least capacity of a vector, with its old buffer beside
/// the new one while it moves, and the list of needed sets has room for one set for each
/// operand. The list of triggers is counted first and allocated at its size.
fn walk_bound(k: &AxiomKind) -> usize {
    use crate::classify::btree_set_bytes;
    let own = crate::classify::axiom_retained_heap_bytes(k);
    let refs = entity_refs(k);
    let sets = need_sets(k);
    let iri = size_of::<&str>();
    let signature = btree_set_bytes::<Entity>(refs).saturating_add(own.saturating_mul(2));
    // Each set holds at most twice its entries or four, and the one that moves holds its
    // old buffer of at most its entries beside the new one.
    let set_entries = sets
        .saturating_mul(4)
        .saturating_add(refs.saturating_mul(3));
    let needs = sets
        .saturating_mul(size_of::<Vec<&str>>())
        .saturating_add(set_entries.saturating_mul(iri));
    // the triggers are counted first and allocated once
    let mut triggers = 0usize;
    bottom_deps(k, &mut |_| triggers += 1);
    signature
        .saturating_add(needs)
        .saturating_add(triggers.saturating_mul(iri))
        .saturating_add(literal_scratch(k))
}

/// The most needed sets that [`bottom_needs`] builds for an axiom, one for each operand
/// of a list and one or two otherwise.
fn need_sets(k: &AxiomKind) -> usize {
    use AxiomKind as K;
    match k {
        K::EquivalentClasses(cs) => cs.len(),
        K::DisjointClasses(cs) => cs.len(),
        K::DisjointUnion(_, cs) => cs.len().saturating_add(1),
        K::EquivalentObjectProperties(ps) => ps.len(),
        K::DisjointObjectProperties(ps) => ps.len(),
        K::EquivalentDataProperties(ps) => ps.len(),
        K::DisjointDataProperties(ps) => ps.len(),
        K::InverseObjectProperties(..) => 2,
        _ => 1,
    }
}

fn sum<T>(xs: impl IntoIterator<Item = T>, f: impl Fn(T) -> usize) -> usize {
    xs.into_iter().map(f).fold(0, usize::saturating_add)
}

/// The entity references of an axiom that the signature walk ([`Signature::axiom`])
/// visits, each of which adds at most one entity to it, one trigger and one entry to a
/// needed set.
fn entity_refs(k: &AxiomKind) -> usize {
    use AxiomKind as K;
    match k {
        K::Declaration(_) => 1,
        K::SubClassOf(a, b) => ce_refs(a).saturating_add(ce_refs(b)),
        K::EquivalentClasses(cs) => sum(cs, ce_refs),
        K::DisjointClasses(cs) => sum(cs, ce_refs),
        K::DisjointUnion(_, cs) => sum(cs, ce_refs).saturating_add(1),
        K::SubObjectPropertyOf(sub, _) => match sub {
            SubObjectPropertyExpression::Expression(_) => 2,
            SubObjectPropertyExpression::Chain(ps) => ps.len().saturating_add(1),
        },
        K::EquivalentObjectProperties(ps) => ps.len(),
        K::DisjointObjectProperties(ps) => ps.len(),
        K::InverseObjectProperties(..) => 2,
        K::ObjectPropertyDomain(_, c) | K::ObjectPropertyRange(_, c) => {
            ce_refs(c).saturating_add(1)
        }
        K::FunctionalObjectProperty(_)
        | K::InverseFunctionalObjectProperty(_)
        | K::ReflexiveObjectProperty(_)
        | K::IrreflexiveObjectProperty(_)
        | K::SymmetricObjectProperty(_)
        | K::AsymmetricObjectProperty(_)
        | K::TransitiveObjectProperty(_)
        | K::FunctionalDataProperty(_) => 1,
        K::SubDataPropertyOf(..) => 2,
        K::EquivalentDataProperties(ps) => ps.len(),
        K::DisjointDataProperties(ps) => ps.len(),
        K::DataPropertyDomain(_, c) => ce_refs(c).saturating_add(1),
        K::DataPropertyRange(_, r) | K::DatatypeDefinition(_, r) => dr_refs(r).saturating_add(1),
        K::HasKey(c, ops, dps) => ce_refs(c)
            .saturating_add(ops.len())
            .saturating_add(dps.len()),
        K::SameIndividual(is) => is.len(),
        K::DifferentIndividuals(is) => is.len(),
        K::ClassAssertion(c, _) => ce_refs(c).saturating_add(1),
        K::ObjectPropertyAssertion(..)
        | K::NegativeObjectPropertyAssertion(..)
        | K::DataPropertyAssertion(..)
        | K::NegativeDataPropertyAssertion(..) => 3,
        K::AnnotationAssertion(..) | K::SubAnnotationPropertyOf(..) => 2,
        K::AnnotationPropertyDomain(..) | K::AnnotationPropertyRange(..) => 1,
        K::DlSafeRule(rule) => {
            rule.body
                .iter()
                .chain(rule.head.iter())
                .fold(0usize, |acc, atom| {
                    let n = match atom {
                        SwrlAtom::ClassAtom(c, _) => ce_refs(c).saturating_add(1),
                        SwrlAtom::DataRangeAtom(r, _) => dr_refs(r).saturating_add(1),
                        SwrlAtom::ObjectPropertyAtom(..) | SwrlAtom::DataPropertyAtom(..) => 3,
                        SwrlAtom::BuiltInAtom(_, args) => args.len().saturating_add(1),
                        SwrlAtom::SameIndividualAtom(..)
                        | SwrlAtom::DifferentIndividualsAtom(..) => 2,
                    };
                    acc.saturating_add(n)
                })
        }
    }
}

fn ce_refs(c: &ClassExpression) -> usize {
    use ClassExpression as C;
    match c {
        C::Class(_) | C::ObjectHasSelf(_) => 1,
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => sum(cs, ce_refs),
        C::ObjectComplementOf(c) => ce_refs(c),
        C::ObjectOneOf(is) => is.len(),
        C::ObjectSomeValuesFrom(_, c) | C::ObjectAllValuesFrom(_, c) => {
            ce_refs(c).saturating_add(1)
        }
        C::ObjectHasValue(..) | C::DataHasValue(..) => 2,
        C::ObjectMinCardinality(_, _, c)
        | C::ObjectMaxCardinality(_, _, c)
        | C::ObjectExactCardinality(_, _, c) => c.as_deref().map_or(0, ce_refs).saturating_add(1),
        C::DataSomeValuesFrom(ps, r) | C::DataAllValuesFrom(ps, r) => {
            dr_refs(r).saturating_add(ps.len())
        }
        C::DataMinCardinality(_, _, r)
        | C::DataMaxCardinality(_, _, r)
        | C::DataExactCardinality(_, _, r) => r.as_ref().map_or(0, dr_refs).saturating_add(1),
    }
}

fn dr_refs(r: &DataRange) -> usize {
    match r {
        DataRange::Datatype(_) => 1,
        DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => sum(rs, dr_refs),
        DataRange::ComplementOf(r) => dr_refs(r),
        DataRange::OneOf(ls) => ls.len(),
        DataRange::DatatypeRestriction(_, fs) => fs.len().saturating_add(1),
    }
}

/// The most that checking one literal of an axiom holds ([`Lits::of`]), which checks
/// them one at a time.
pub(crate) fn literal_scratch(k: &AxiomKind) -> usize {
    use AxiomKind as K;
    match k {
        K::SubClassOf(a, b) => ce_literal_scratch(a).max(ce_literal_scratch(b)),
        K::EquivalentClasses(cs) => cs.iter().map(ce_literal_scratch).max().unwrap_or(0),
        K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => {
            cs.iter().map(ce_literal_scratch).max().unwrap_or(0)
        }
        K::ObjectPropertyDomain(_, c)
        | K::ObjectPropertyRange(_, c)
        | K::DataPropertyDomain(_, c)
        | K::ClassAssertion(c, _)
        | K::HasKey(c, _, _) => ce_literal_scratch(c),
        K::DataPropertyRange(_, r) | K::DatatypeDefinition(_, r) => dr_literal_scratch(r),
        K::DataPropertyAssertion(_, _, l) | K::NegativeDataPropertyAssertion(_, _, l) => {
            lit_scratch(l)
        }
        K::DlSafeRule(rule) => rule
            .body
            .iter()
            .chain(rule.head.iter())
            .map(|atom| match atom {
                SwrlAtom::ClassAtom(c, _) => ce_literal_scratch(c),
                SwrlAtom::DataRangeAtom(r, a) => {
                    let s = dr_literal_scratch(r);
                    match a {
                        SwrlDArg::Literal(l) => s.max(lit_scratch(l)),
                        SwrlDArg::Variable(_) => s,
                    }
                }
                SwrlAtom::DataPropertyAtom(_, _, SwrlDArg::Literal(l)) => lit_scratch(l),
                SwrlAtom::BuiltInAtom(_, args) => args
                    .iter()
                    .filter_map(|a| match a {
                        SwrlDArg::Literal(l) => Some(lit_scratch(l)),
                        SwrlDArg::Variable(_) => None,
                    })
                    .max()
                    .unwrap_or(0),
                _ => 0,
            })
            .max()
            .unwrap_or(0),
        _ => 0,
    }
}

fn lit_scratch(l: &Literal) -> usize {
    crate::datatypes::lexical_scratch(l.datatype(), l.value())
}

fn dr_literal_scratch(r: &DataRange) -> usize {
    match r {
        DataRange::Datatype(_) => 0,
        DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
            rs.iter().map(dr_literal_scratch).max().unwrap_or(0)
        }
        DataRange::ComplementOf(r) => dr_literal_scratch(r),
        DataRange::OneOf(ls) => ls.iter().map(lit_scratch).max().unwrap_or(0),
        DataRange::DatatypeRestriction(_, fs) => {
            fs.iter().map(|f| lit_scratch(&f.value)).max().unwrap_or(0)
        }
    }
}

fn ce_literal_scratch(c: &ClassExpression) -> usize {
    use ClassExpression as C;
    match c {
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            cs.iter().map(ce_literal_scratch).max().unwrap_or(0)
        }
        C::ObjectComplementOf(c) => ce_literal_scratch(c),
        C::ObjectSomeValuesFrom(_, c) | C::ObjectAllValuesFrom(_, c) => ce_literal_scratch(c),
        C::ObjectMinCardinality(_, _, c)
        | C::ObjectMaxCardinality(_, _, c)
        | C::ObjectExactCardinality(_, _, c) => c.as_deref().map_or(0, ce_literal_scratch),
        C::DataSomeValuesFrom(_, r) | C::DataAllValuesFrom(_, r) => dr_literal_scratch(r),
        C::DataHasValue(_, l) => lit_scratch(l),
        C::DataMinCardinality(_, _, r)
        | C::DataMaxCardinality(_, _, r)
        | C::DataExactCardinality(_, _, r) => r.as_ref().map_or(0, dr_literal_scratch),
        _ => 0,
    }
}

/// The IRIs [`Sig::bottom`] can read for the expression.
fn ce_bottom_deps<'k>(c: &'k ClassExpression, out: &mut dyn FnMut(&'k str)) {
    use ClassExpression as C;
    match c {
        C::Class(c) => out(c.as_str()),
        C::ObjectComplementOf(c) => ce_top_deps(c, out),
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            cs.iter().for_each(|c| ce_bottom_deps(c, out))
        }
        C::ObjectSomeValuesFrom(p, c) => {
            out(p.named().as_str());
            ce_bottom_deps(c, out);
        }
        C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => out(p.named().as_str()),
        C::ObjectMinCardinality(_, p, c) | C::ObjectExactCardinality(_, p, c) => {
            out(p.named().as_str());
            if let Some(c) = c {
                ce_bottom_deps(c, out);
            }
        }
        C::DataSomeValuesFrom(ps, _) => ps.iter().for_each(|p| out(p.as_str())),
        C::DataHasValue(p, _)
        | C::DataMinCardinality(_, p, _)
        | C::DataExactCardinality(_, p, _) => out(p.as_str()),
        C::ObjectOneOf(_)
        | C::ObjectAllValuesFrom(..)
        | C::ObjectMaxCardinality(..)
        | C::DataAllValuesFrom(..)
        | C::DataMaxCardinality(..) => {}
    }
}

/// The IRIs [`Sig::top`] can read for the expression.
fn ce_top_deps<'k>(c: &'k ClassExpression, out: &mut dyn FnMut(&'k str)) {
    use ClassExpression as C;
    match c {
        C::ObjectComplementOf(c) => ce_bottom_deps(c, out),
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            cs.iter().for_each(|c| ce_top_deps(c, out))
        }
        C::ObjectAllValuesFrom(p, c) => {
            out(p.named().as_str());
            ce_top_deps(c, out);
        }
        C::ObjectMaxCardinality(_, p, c) => {
            out(p.named().as_str());
            if let Some(c) = c {
                ce_bottom_deps(c, out);
            }
        }
        C::DataAllValuesFrom(ps, _) => ps.iter().for_each(|p| out(p.as_str())),
        C::DataMaxCardinality(_, p, _) => out(p.as_str()),
        _ => {}
    }
}

/// Whether a literal is outside the lexical space of its datatype, which no
/// interpretation gives a value, so that an axiom holding it is never local.
fn ill_typed(l: &Literal) -> bool {
    crate::datatypes::lexical(l.datatype(), l.value()) == Some(false)
}

fn ill_range(r: &DataRange) -> bool {
    match r {
        DataRange::Datatype(_) => false,
        DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => rs.iter().any(ill_range),
        DataRange::ComplementOf(r) => ill_range(r),
        DataRange::OneOf(ls) => ls.iter().any(ill_typed),
        DataRange::DatatypeRestriction(_, fs) => fs.iter().any(|f| ill_typed(&f.value)),
    }
}

fn ill_class(c: &ClassExpression) -> bool {
    use ClassExpression as C;
    match c {
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => cs.iter().any(ill_class),
        C::ObjectComplementOf(c) => ill_class(c),
        C::ObjectSomeValuesFrom(_, c) | C::ObjectAllValuesFrom(_, c) => ill_class(c),
        C::ObjectMinCardinality(_, _, c)
        | C::ObjectMaxCardinality(_, _, c)
        | C::ObjectExactCardinality(_, _, c) => c.as_deref().is_some_and(ill_class),
        C::DataSomeValuesFrom(_, r) | C::DataAllValuesFrom(_, r) => ill_range(r),
        C::DataHasValue(_, l) => ill_typed(l),
        C::DataMinCardinality(_, _, r)
        | C::DataMaxCardinality(_, _, r)
        | C::DataExactCardinality(_, _, r) => r.as_ref().is_some_and(ill_range),
        _ => false,
    }
}

/// Whether an axiom holds an ill-typed literal ([`ill_typed`]).
fn ill_literal(k: &AxiomKind) -> bool {
    use AxiomKind as K;
    match k {
        K::SubClassOf(a, b) => ill_class(a) || ill_class(b),
        K::EquivalentClasses(cs) => cs.iter().any(ill_class),
        K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => cs.iter().any(ill_class),
        K::ObjectPropertyDomain(_, c)
        | K::ObjectPropertyRange(_, c)
        | K::DataPropertyDomain(_, c)
        | K::ClassAssertion(c, _)
        | K::HasKey(c, _, _) => ill_class(c),
        K::DataPropertyRange(_, r) | K::DatatypeDefinition(_, r) => ill_range(r),
        K::DataPropertyAssertion(_, _, l) | K::NegativeDataPropertyAssertion(_, _, l) => {
            ill_typed(l)
        }
        K::DlSafeRule(rule) => rule
            .body
            .iter()
            .chain(rule.head.iter())
            .any(|atom| match atom {
                SwrlAtom::ClassAtom(c, _) => ill_class(c),
                SwrlAtom::DataRangeAtom(r, a) => {
                    ill_range(r) || matches!(a, SwrlDArg::Literal(l) if ill_typed(l))
                }
                SwrlAtom::DataPropertyAtom(_, _, SwrlDArg::Literal(l)) => ill_typed(l),
                SwrlAtom::BuiltInAtom(_, args) => args
                    .iter()
                    .any(|a| matches!(a, SwrlDArg::Literal(l) if ill_typed(l))),
                _ => false,
            }),
        _ => false,
    }
}

/// The split cache supplies a single signature across both sets of postings.
pub(crate) fn split_local(k: &AxiomKind, top: bool, has: &dyn Fn(&str) -> bool) -> bool {
    if top {
        top_local_with(k, &Sig(has), Lits::of(k))
    } else {
        bottom_local_with(k, &Sig(has), Lits::of(k))
    }
}

/// Whether the axiom is bottom-local for the signature: a tautology once every entity
/// outside it is empty.
#[cfg(test)]
fn bottom_local(k: &AxiomKind, s: &Sig<'_>) -> bool {
    bottom_local_with(k, s, Lits::of(k))
}

/// [`bottom_local`], with what the axiom's literals are ([`Lits::of`]) found already.
fn bottom_local_with(k: &AxiomKind, s: &Sig<'_>, lits: Lits) -> bool {
    use AxiomKind as K;
    if lits.ill {
        return false;
    }
    let sub_ope = |p: &SubObjectPropertyExpression| match p {
        SubObjectPropertyExpression::Expression(p) => s.outside_ope(p),
        SubObjectPropertyExpression::Chain(ps) => ps.iter().any(|p| s.outside_ope(p)),
    };
    match k {
        K::SubClassOf(a, b) => s.bottom(a) || s.top(b),
        K::EquivalentClasses(cs) => cs.iter().all(|c| s.bottom(c)) || cs.iter().all(|c| s.top(c)),
        K::DisjointClasses(cs) => cs.iter().filter(|c| !s.bottom(c)).count() <= 1,
        // the class is the union of the others, which owl:Thing never is of empty ones
        K::DisjointUnion(c, cs) => s.bottom_class(c) && cs.iter().all(|c| s.bottom(c)),
        K::SubObjectPropertyOf(p, _) => sub_ope(p),
        K::EquivalentObjectProperties(ps) => ps.iter().all(|p| s.outside_ope(p)),
        K::DisjointObjectProperties(ps) => ps.iter().filter(|p| !s.outside_ope(p)).count() <= 1,
        K::InverseObjectProperties(p, q) => s.outside_ope(p) && s.outside_ope(q),
        K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
            s.outside_ope(p) || s.top(c)
        }
        K::FunctionalObjectProperty(p)
        | K::InverseFunctionalObjectProperty(p)
        | K::IrreflexiveObjectProperty(p)
        | K::SymmetricObjectProperty(p)
        | K::AsymmetricObjectProperty(p)
        | K::TransitiveObjectProperty(p) => s.outside_ope(p),
        K::SubDataPropertyOf(p, _) => s.outside_dp(p),
        K::EquivalentDataProperties(ps) => ps.iter().all(|p| s.outside_dp(p)),
        K::DisjointDataProperties(ps) => ps.iter().filter(|p| !s.outside_dp(p)).count() <= 1,
        K::DataPropertyDomain(p, c) => s.outside_dp(p) || s.top(c),
        K::DataPropertyRange(p, _) | K::FunctionalDataProperty(p) => s.outside_dp(p),
        K::ClassAssertion(c, _) => s.top(c),
        K::NegativeObjectPropertyAssertion(p, _, _) => s.outside_ope(p),
        K::NegativeDataPropertyAssertion(p, _, _) => s.outside_dp(p),
        // a key holds vacuously when its class is empty or a property of it has no
        // values; otherwise it can make named individuals equal, even with no property
        K::HasKey(c, ps, ds) => {
            s.bottom(c) || ps.iter().any(|p| s.outside_ope(p)) || ds.iter().any(|p| s.outside_dp(p))
        }
        K::Declaration(_) => true,
        K::AnnotationAssertion(..)
        | K::SubAnnotationPropertyOf(..)
        | K::AnnotationPropertyDomain(..)
        | K::AnnotationPropertyRange(..) => true,
        _ => false,
    }
}

/// Whether the axiom is top-local for the signature: a tautology once every class
/// outside it is everything and every property outside it every pair.
#[cfg(test)]
fn top_local(k: &AxiomKind, s: &Sig<'_>) -> bool {
    top_local_with(k, s, Lits::of(k))
}

/// [`top_local`], with what the axiom's literals are ([`Lits::of`]) found already.
fn top_local_with(k: &AxiomKind, s: &Sig<'_>, lits: Lits) -> bool {
    use AxiomKind as K;
    if lits.ill {
        return false;
    }
    match k {
        K::SubClassOf(a, b) => s.t_bottom(a) || s.t_top(b),
        K::EquivalentClasses(cs) => {
            cs.iter().all(|c| s.t_top(c)) || cs.iter().all(|c| s.t_bottom(c))
        }
        K::DisjointClasses(cs) => cs.iter().filter(|c| !s.t_bottom(c)).count() <= 1,
        K::SubObjectPropertyOf(_, sup) => s.full_ope(sup),
        K::EquivalentObjectProperties(ps) => ps.iter().all(|p| s.full_ope(p)),
        K::InverseObjectProperties(p, q) => s.full_ope(p) && s.full_ope(q),
        K::ObjectPropertyDomain(_, c) | K::ObjectPropertyRange(_, c) => s.t_top(c),
        K::ReflexiveObjectProperty(p)
        | K::SymmetricObjectProperty(p)
        | K::TransitiveObjectProperty(p) => s.full_ope(p),
        K::SubDataPropertyOf(_, sup) => s.full_dp(sup),
        K::EquivalentDataProperties(ps) => ps.iter().all(|p| s.full_dp(p)),
        K::DataPropertyDomain(_, c) => s.t_top(c),
        K::ClassAssertion(c, _) => s.t_top(c),
        K::ObjectPropertyAssertion(p, _, _) => s.full_ope(p),
        // every element has every data value, so a literal that has a value
        K::DataPropertyAssertion(p, _, _) => s.full_dp(p) && lits.typed,
        K::Declaration(_) => true,
        K::AnnotationAssertion(..)
        | K::SubAnnotationPropertyOf(..)
        | K::AnnotationPropertyDomain(..)
        | K::AnnotationPropertyRange(..) => true,
        // functional, irreflexive, asymmetric and disjoint properties fail for every
        // pair, keys can make individuals equal, and the data axioms are not decided
        _ => false,
    }
}

mod incremental;
pub(crate) use incremental::RetainedCoverage;
#[cfg(test)]
pub(crate) use incremental::{CERTIFIED, NARROWED, SEED_READS};

#[cfg(test)]
mod tests;

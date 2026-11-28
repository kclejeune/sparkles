//! The normalized axioms that a kept OWL 2 EL run holds between runs, so that an edit
//! normalizes only the axioms it adds and removes (roadmap item 1254).
//!
//! A run that keeps its EL contexts would otherwise normalize every axiom again after
//! each edit. [`RetainedNorm`] holds what the last normalization gave as counted
//! multisets, together with how many held axioms name each class, which is what makes
//! a class part of the run's signature. An edit normalizes its added and removed
//! axioms, patches the counts, and gives back the [`Axioms`] that a normalization of
//! every axiom would give, up to the order of the inclusions. The state is built only
//! by a run that came with an edit and normalized every axiom, and it is checked once
//! against that run's own signature before it is kept.

use super::index::{Axioms, Ex, Interner};
use super::{Error, Limits, poll};
use crate::model::AxiomKind;
use crate::vocab;
use rustc_hash::{FxHashMap, FxHashSet};

#[cfg(test)]
thread_local! {
    /// The kept runs on this thread that patched the retained state.
    pub(super) static PATCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Bytes that tests add to the retention estimate, so that a budget refuses it.
    pub(super) static EXTRA_ESTIMATE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Set by tests whose memory calibration does not take the kept state into account,
    /// so that their runs keep none.
    pub(super) static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The number of entries between polls in the loops over every retained entry.
const POLL_STEP: usize = 4096;

pub(super) struct RetainedNorm {
    /// how many held axioms gave each inclusion
    subs: FxHashMap<(Ex, Ex), u32>,
    /// the disjointness sets in the order the runs gave them, once for each axiom
    disjoint: Vec<Vec<Ex>>,
    /// the classes of declarations, once for each declaration
    declared: Vec<Ex>,
    /// what no class axiom changes: the role, data, key and individual parts, as the
    /// normalization of every axiom gave them
    rest: Axioms,
    /// for each class id, how many held axioms name the class in their signature
    mentions: Vec<u32>,
    /// the individuals the normalization met, which no class axiom changes
    met_individuals: Vec<bool>,
}

/// Whether the normalized delta holds only what a class axiom gives: inclusions,
/// disjointness sets and declared classes.
pub(super) fn class_only(ax: &Axioms) -> bool {
    ax.role_subs.is_empty()
        && ax.chains.is_empty()
        && ax.reflexive.is_empty()
        && ax.ranges.is_empty()
        && ax.data_ranges.is_empty()
        && ax.functional.is_empty()
        && ax.dt_ranges.is_empty()
        && ax.dt_disjoint.is_empty()
        && ax.keys.is_empty()
        && ax.individuals.is_empty()
        && ax.horn.is_none()
        && ax.dl.is_none()
}

/// The class ids that the signature of `k` names, each once, without the top and
/// bottom classes, which the interner never marks as met. `None` when the interner lacks
/// one of them. The walk allocates nothing beyond `out`.
fn class_ids(k: &AxiomKind, it: &Interner, out: &mut Vec<u32>) -> Option<()> {
    out.clear();
    let mut missing = false;
    crate::model::Signature::visit_classes_and_individuals(
        k,
        &mut |c| match c.as_str() {
            vocab::OWL_THING | vocab::OWL_NOTHING => {}
            _ => match it.classes.get(c) {
                Some(id) => out.push(id),
                None => missing = true,
            },
        },
        &mut |_| {},
    );
    if missing {
        return None;
    }
    out.sort_unstable();
    out.dedup();
    Some(())
}

/// Removes from `v` the last occurrence of each entry of `gone`, counting repeats, in one
/// pass from the end that keeps the order of the rest. `false` when `v` lacks one.
fn remove_last<T: Eq + std::hash::Hash>(
    v: &mut Vec<T>,
    gone: &[T],
    limits: &Limits,
) -> Result<bool, Error> {
    if gone.is_empty() {
        return Ok(true);
    }
    let mut want: FxHashMap<&T, u32> = FxHashMap::default();
    for g in gone {
        *want.entry(g).or_insert(0) += 1;
    }
    let mut left = gone.len();
    // positions to remove, found from the end and so in descending order
    let mut at = Vec::with_capacity(gone.len());
    for (i, e) in v.iter().enumerate().rev() {
        if left == 0 {
            break;
        }
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if let Some(c) = want.get_mut(e)
            && *c > 0
        {
            *c -= 1;
            left -= 1;
            at.push(i);
        }
    }
    if left > 0 {
        return Ok(false);
    }
    let mut i = 0;
    v.retain(|_| {
        let keep = at.last() != Some(&i);
        if !keep {
            at.pop();
        }
        i += 1;
        keep
    });
    Ok(true)
}

/// The capacity a hash table takes for `n` entries.
fn table_slots(n: usize) -> usize {
    if n == 0 {
        0
    } else {
        n.saturating_mul(8).div_ceil(7).next_power_of_two()
    }
}

impl RetainedNorm {
    /// An upper estimate of the most bytes [`RetainedNorm::retain`] holds at once for
    /// the state and its scratch, from the normalized axioms `ax`, the run's
    /// disjointness sets, the number of the run's axioms that the check for repeats
    /// reads, 0 when it does not run, and the interner's classes and individuals. The table of seen axioms is freed before the table of inclusions and
    /// the copies are made, so only the larger of the two counts beside the mention
    /// counts.
    pub fn retain_estimate(
        ax: &Axioms,
        disjoint: &[Vec<Ex>],
        axioms: usize,
        classes: usize,
        individuals: usize,
    ) -> usize {
        let entry = std::mem::size_of::<((Ex, Ex), u32)>() + 1;
        let seen = table_slots(axioms).saturating_mul(std::mem::size_of::<usize>() + 1);
        let subs = table_slots(ax.subs.len()).saturating_mul(entry);
        let rest = ax
            .bytes()
            .saturating_sub(ax.subs.capacity().saturating_mul(8))
            .saturating_sub(ax.classes.capacity().saturating_mul(4));
        let copies = rest
            .saturating_add(disjoint.len().saturating_mul(24))
            .saturating_add(disjoint.iter().map(|d| d.len() * 4).sum::<usize>())
            .saturating_add(ax.classes.len().saturating_mul(4))
            .saturating_add(individuals);
        classes
            .saturating_mul(4)
            .saturating_add(seen.max(subs.saturating_add(copies)))
            .saturating_add(256)
    }

    /// The state of a run that normalized every axiom of `axioms` into `ax` and the
    /// disjointness sets `disjoint`, which the run moved out of `ax`, and whose first
    /// `declared` classes are those of its declarations. `None` when the run cannot be kept
    /// this way: an axiom is held twice, which the counts would take for two axioms
    /// while an edit removes it once, or a held axiom's signature does not give the
    /// classes that the normalization met. `repeats` asks for the check for an axiom
    /// held twice, which a caller whose axioms are distinct skips.
    pub fn retain(
        ax: &Axioms,
        declared: usize,
        disjoint: &[Vec<Ex>],
        axioms: &[&AxiomKind],
        repeats: bool,
        it: &Interner,
        limits: &Limits,
    ) -> Result<Option<RetainedNorm>, Error> {
        let mut seen: FxHashSet<&AxiomKind> = if repeats {
            FxHashSet::with_capacity_and_hasher(axioms.len(), Default::default())
        } else {
            FxHashSet::default()
        };
        let mut mentions = vec![0u32; it.classes.len()];
        let mut ids = Vec::new();
        for (i, &k) in axioms.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            if !super::logical(k) {
                continue;
            }
            if repeats && !seen.insert(k) {
                return Ok(None);
            }
            if class_ids(k, it, &mut ids).is_none() {
                return Ok(None);
            }
            for &id in &ids {
                mentions[id as usize] += 1;
            }
        }
        drop(seen);
        // the classes the counts name are exactly those the normalization met
        let n = it.met.len().max(mentions.len());
        for id in 0..n {
            if id.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            let met = it.met.get(id).copied().unwrap_or(false);
            if met != (mentions.get(id).copied().unwrap_or(0) > 0) {
                return Ok(None);
            }
        }
        let mut subs: FxHashMap<(Ex, Ex), u32> =
            FxHashMap::with_capacity_and_hasher(ax.subs.len(), Default::default());
        for (i, &pair) in ax.subs.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            *subs.entry(pair).or_insert(0) += 1;
        }
        let rest = Axioms {
            role_subs: ax.role_subs.clone(),
            chains: ax.chains.clone(),
            reflexive: ax.reflexive.clone(),
            ranges: ax.ranges.clone(),
            data_ranges: ax.data_ranges.clone(),
            functional: ax.functional.clone(),
            dt_ranges: ax.dt_ranges.clone(),
            dt_disjoint: ax.dt_disjoint.clone(),
            keys: ax.keys.clone(),
            individuals: ax.individuals.clone(),
            ..Axioms::default()
        };
        Ok(Some(RetainedNorm {
            subs,
            disjoint: disjoint.to_vec(),
            declared: ax.classes[..declared].to_vec(),
            rest,
            mentions,
            met_individuals: it.met_individuals.clone(),
        }))
    }

    /// Takes the normalization `gone` of the removed axioms `removed` out of the
    /// state and adds the normalization `new` of the added axioms `added`. `false`
    /// when the state does not hold what the edit removes, or the interner lacks a
    /// class of the edit, after which the state is dropped. The work is linear in the
    /// edit, and in the kept disjointness sets and declared classes when the edit
    /// removes some of them.
    pub fn apply(
        &mut self,
        gone: &Axioms,
        removed: &[&AxiomKind],
        new: &Axioms,
        added: &[&AxiomKind],
        it: &Interner,
        limits: &Limits,
    ) -> Result<bool, Error> {
        debug_assert!(class_only(gone) && class_only(new));
        for pair in &gone.subs {
            match self.subs.get_mut(pair) {
                Some(c) if *c > 1 => *c -= 1,
                Some(_) => {
                    self.subs.remove(pair);
                }
                None => return Ok(false),
            }
        }
        if !remove_last(&mut self.disjoint, &gone.disjoint, limits)?
            || !remove_last(&mut self.declared, &gone.classes, limits)?
        {
            return Ok(false);
        }
        let mut ids = Vec::new();
        for &k in removed {
            if !super::logical(k) {
                continue;
            }
            if class_ids(k, it, &mut ids).is_none() {
                return Ok(false);
            }
            for &id in &ids {
                match self.mentions.get_mut(id as usize) {
                    Some(c) if *c > 0 => *c -= 1,
                    _ => return Ok(false),
                }
            }
        }
        for &pair in &new.subs {
            *self.subs.entry(pair).or_insert(0) += 1;
        }
        self.disjoint.extend(new.disjoint.iter().cloned());
        self.declared.extend(new.classes.iter().copied());
        for &k in added {
            if !super::logical(k) {
                continue;
            }
            if class_ids(k, it, &mut ids).is_none() {
                return Ok(false);
            }
            for &id in &ids {
                let id = id as usize;
                if self.mentions.len() <= id {
                    self.mentions.resize(id + 1, 0);
                }
                self.mentions[id] += 1;
            }
        }
        Ok(true)
    }

    /// An upper estimate of the bytes of the [`Axioms`] that
    /// [`RetainedNorm::flatten`] gives, before the met classes are added.
    pub fn flat_bytes(&self) -> usize {
        let count: usize = self.subs.values().map(|&c| c as usize).sum();
        count
            .saturating_mul(8)
            .saturating_add(self.rest.bytes())
            .saturating_add(self.disjoint.len().saturating_mul(24))
            .saturating_add(
                self.disjoint
                    .iter()
                    .map(|d| 24 + d.len() * 4)
                    .sum::<usize>(),
            )
            .saturating_add(self.declared.len().saturating_mul(4))
    }

    /// The [`Axioms`] of the held axioms, before the met classes are added, and the
    /// interner's met classes and individuals, which it marks as a normalization of
    /// every held axiom does. The interner's met flags are cleared before.
    pub fn flatten(&self, it: &mut Interner, limits: &Limits) -> Result<Axioms, Error> {
        let count: usize = self.subs.values().map(|&c| c as usize).sum();
        let mut subs = Vec::with_capacity(count);
        for (i, (&pair, &c)) in self.subs.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            for _ in 0..c {
                subs.push(pair);
            }
        }
        let r = &self.rest;
        let ax = Axioms {
            subs,
            disjoint: self.disjoint.clone(),
            role_subs: r.role_subs.clone(),
            chains: r.chains.clone(),
            reflexive: r.reflexive.clone(),
            ranges: r.ranges.clone(),
            data_ranges: r.data_ranges.clone(),
            functional: r.functional.clone(),
            dt_ranges: r.dt_ranges.clone(),
            dt_disjoint: r.dt_disjoint.clone(),
            keys: r.keys.clone(),
            individuals: r.individuals.clone(),
            classes: self.declared.clone(),
            horn: None,
            dl: None,
        };
        poll(limits)?;
        for (id, &c) in self.mentions.iter().enumerate() {
            if c > 0 {
                it.mark_met(id as u32);
            }
        }
        it.met_individuals.clone_from(&self.met_individuals);
        Ok(ax)
    }

    /// The bytes the state holds.
    pub fn bytes(&self) -> usize {
        let entry = std::mem::size_of::<((Ex, Ex), u32)>() + 1;
        let subs = if self.subs.capacity() == 0 {
            0
        } else {
            table_slots(self.subs.capacity()).saturating_mul(entry)
        };
        subs.saturating_add(self.disjoint.capacity().saturating_mul(24))
            .saturating_add(
                self.disjoint
                    .iter()
                    .map(|d| d.capacity() * 4)
                    .sum::<usize>(),
            )
            .saturating_add(self.declared.capacity().saturating_mul(4))
            .saturating_add(self.rest.bytes())
            .saturating_add(self.mentions.capacity().saturating_mul(4))
            .saturating_add(self.met_individuals.capacity())
    }

    /// The per-class mention counts, for tests that compare them with a fresh run.
    #[cfg(test)]
    pub fn mentions(&self) -> &[u32] {
        &self.mentions
    }
}

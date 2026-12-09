//! Source-signature bottom locality for individual-free mixed terminologies.
//!
//! Consider the core after the leaf elimination proved below. Write E for its
//! retained original rows and U for the subset classified by
//! DL. U includes every omitted row and the empty-signature module. A model
//! of U restricts to M(∅), whose bottom extension is a model of the original
//! core O. Conversely O entails every consequence of U, including a clash.
//! For each ordinary source C its bottom module lies in E or in U. A model of
//! M(C) extends to O while preserving C and every symbol in its module, and
//! emptying ordinary names outside it. Thus a satisfiable C can have no
//! ordinary superclass outside that signature. Thing's row follows from M(∅),
//! and Nothing's row holds by definition. These arguments cover non-entailments
//! as well as entailed pairs.
//!
//! Before syntactic extraction, a fresh ordinary class occurring just once in
//! the terminology, as the source of C ⊑ D for a named D, can be set to ∅ in
//! any model of the remaining rows. For a query with source C, set C = D
//! instead. D cannot be another removed source since it occurs as a target.
//! These simultaneous extensions preserve every non-leaf row and prove the
//! exact superclass row of C via D (including unsatisfiability). The original
//! inclusion stays in E. Declarations impose no constraints on a class.
//!
//! Adding U's named hierarchy to E gives a theory between E and O in logical
//! strength, with every named consequence of U available transitively. The
//! completed EL/Horn run therefore gives every source its exact original row.
//! Its ordinary query contexts also suffice: the omitted rows mention only
//! classes, all original role axioms survive, and there are no individuals.
//! Either subrun leaving a row out withdraws the certificate.
use super::certified::{Rows, Session, admit, sort};
use super::*;
use crate::transform::{Meter, SourceModuleLimits, Stopped, source_modules};
use AxiomKind as K;
use ClassExpression as C;
use std::cell::OnceCell;

pub(super) fn enabled(_limits: &Limits) -> bool {
    #[cfg(test)]
    if !_limits.locality {
        return false;
    }
    true
}

/// Constant-time screen shared with the original assertion scan. Full shape
/// and size checks run only on candidates.
pub(super) fn trigger(ax: &K) -> bool {
    let union = |e: &C| matches!(e,C::ObjectUnionOf(cs) if cs.len() >= 2);
    match ax {
        K::SubClassOf(C::Class(_), rhs) => union(rhs),
        K::EquivalentClasses(cs) if cs.len() == 2 => {
            matches!((cs.first(),cs.last()),(Some(C::Class(_)),Some(rhs)) if union(rhs))
        }
        _ => false,
    }
}

// Bound a single uninterruptible locality expression walk and its string
// comparisons. Explicitly exclude data, nominals, keys and built-in roles.
fn bounded(c: &C, left: &mut usize) -> bool {
    if *left == 0 {
        return false;
    }
    *left -= 1;
    match c {
        C::Class(_) => true,
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => cs.iter().all(|c| bounded(c, left)),
        C::ObjectSomeValuesFrom(_, c) | C::ObjectAllValuesFrom(_, c) | C::ObjectComplementOf(c) => {
            bounded(c, left)
        }
        _ => false,
    }
}

fn eligible(ax: &K) -> bool {
    let mut left = 64;
    match ax {
        K::SubClassOf(a, C::ObjectUnionOf(cs)) if trigger(ax) => {
            bounded(a, &mut left) && cs.len() <= 32 && cs.iter().all(|c| matches!(c, C::Class(_)))
        }
        K::SubClassOf(a, b) => bounded(a, &mut left) && bounded(b, &mut left),
        K::EquivalentClasses(cs) if trigger(ax) => {
            matches!(cs.last(),Some(C::ObjectUnionOf(ms)) if ms.len() <= 32 && ms.iter().all(|c| matches!(c,C::Class(_))))
        }
        K::EquivalentClasses(cs) => cs.iter().all(|c| bounded(c, &mut left)),
        K::DisjointClasses(cs) => cs.len() <= 64 && cs.iter().all(|c| bounded(c, &mut left)),
        K::ObjectPropertyRange(_, c) | K::ObjectPropertyDomain(_, c) => bounded(c, &mut left),
        K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), _) => ps.len() <= 64,
        K::SubObjectPropertyOf(..)
        | K::InverseObjectProperties(..)
        | K::TransitiveObjectProperty(_)
        | K::SymmetricObjectProperty(_)
        | K::Declaration(Entity::Class(_) | Entity::ObjectProperty(_)) => true,
        _ => false,
    }
}

fn difference<'a>(
    from: &'a Rows,
    other: &Rows,
    dst: &mut Vec<&'a K>,
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<(), Error> {
    for (i, k) in from.axioms.iter().enumerate() {
        if i.is_multiple_of(RANGE_POLL_STEP) {
            poll(limits)?;
        }
        if other.axioms.binary_search(k).is_err() {
            admit(meter.push(dst, k), limits)?;
        }
    }
    Ok(())
}

/// When an edit removes the last island, the assembled state already holds
/// the previous EL input plus its generators. Retract those generators and
/// the removed EL axioms through the ordinary incremental normalizer.
pub(super) fn return_to_el(
    sat: &mut Saturation,
    rows: &[&K],
    edit: Changes<'_>,
    old: &Rows,
    session: &Session<'_>,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    if any_outside_el_polled(rows, session.limits)? {
        return Ok(None);
    }
    let live =
        sat.pre_plan_live_bytes_poll(session.held.saturating_add(old.bytes()), session.limits)?;
    let accept = |n| {
        live.checked_add(n)
            .is_some_and(|total| session.accept(total))
    };
    let meter = Meter::new(Some(&accept));
    let mut removed = Vec::new();
    for (i, k) in edit.removed.iter().copied().chain(&old.axioms).enumerate() {
        if i.is_multiple_of(RANGE_POLL_STEP) {
            poll(session.limits)?;
        }
        if logical(k) && !trigger(k) {
            admit(meter.push(&mut removed, k), session.limits)?;
        }
    }
    let changes = Changes {
        added: edit.added,
        removed: &removed,
    };
    let beside = old.bytes().saturating_add(meter.mark());
    let result = session.exact(sat, rows, Some(changes), beside, true)?;
    Ok(result.map(|(ok, tax, mut stats)| {
        stats.memory = stats.memory.saturating_sub(beside);
        stats.peak_memory = session.peak.get();
        stats.added = edit.added.len();
        stats.removed = edit.removed.len();
        // The complete original input is EL. The DL switch could not
        // select different rules for any of the retained contexts.
        if let Some(k) = &mut sat.kept
            && k.tier == KeptTier::El
            && sat.kept_inside_el
        {
            k.key.skip_dl = false;
        }
        (ok, tax, stats)
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    changes: Option<Changes<'_>>,
    previous: Option<&Rows>,
    session: &Session<'_>,
    extraction_work: &mut usize,
    module_work: &mut usize,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let limits = session.limits;
    if rows.len() < 16 || rows.len() >= u32::MAX as usize / 64 {
        return Ok(None);
    }
    let start = Instant::now();
    let old_bytes = previous.map_or(0, Rows::bytes);
    let retained = sat.pre_plan_live_bytes_poll(session.held.saturating_add(old_bytes), limits)?;
    let accept = |n| {
        retained
            .checked_add(n)
            .is_some_and(|total| session.accept(total))
    };
    let meter = Meter::new(Some(&accept));
    let mut class_refs = 0usize;
    let mut logical_rows = 0;
    let mut retained_rows = Vec::new();
    let mut omitted = Vec::new();
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(128) {
            poll(limits)?;
        }
        if !logical(ax) {
            continue;
        }
        if !eligible(ax) {
            return Ok(None);
        }
        let mut valid = true;
        visit_axiom_entities(ax, &mut |e| {
            if e.iri_str().is_some_and(|s| {
                s.len() > 1024
                    || s.starts_with(dl_reduce::PREFIX)
                    || matches!(
                        s,
                        crate::vocab::OWL_TOP_OBJECT_PROPERTY
                            | crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY
                    )
            }) {
                valid = false;
            }
            if matches!(e, EntityRef::Class(_)) && !matches!(ax, K::Declaration(_)) {
                class_refs += 1;
            }
            Ok::<(), Error>(())
        })?;
        if !valid {
            return Ok(None);
        }
        logical_rows += usize::from(!matches!(ax, K::Declaration(_)));
        if trigger(ax) {
            admit(meter.push(&mut omitted, ax), limits)?;
        } else {
            admit(meter.push(&mut retained_rows, ax), limits)?;
        }
    }
    if omitted.is_empty() || omitted.len() > logical_rows / 4 {
        return Ok(None);
    }
    let mark = meter.mark();
    let map_bytes = dl_clause::checked_hash_table_bytes(class_refs, size_of::<(&Class, u8)>())
        .ok_or(Error::Memory {
            limit: limits.max_memory.unwrap_or(usize::MAX),
            used: usize::MAX,
        })?;
    admit(meter.grow(map_bytes), limits)?;
    let mut counts: FxHashMap<&Class, u8> =
        FxHashMap::with_capacity_and_hasher(class_refs, Default::default());
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(128) {
            poll(limits)?;
        }
        if !logical(ax) || matches!(ax, K::Declaration(_)) {
            continue;
        }
        visit_axiom_entities(ax, &mut |e| {
            if let EntityRef::Class(c) = e {
                let count = counts.entry(c).or_default();
                *count = (*count + 1).min(2);
            }
            Ok::<(), Error>(())
        })?;
    }
    let mut core = Vec::new();
    let mut sources = Vec::new();
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(128) {
            poll(limits)?;
        }
        if !logical(ax) || matches!(ax, K::Declaration(_)) {
            continue;
        }
        if let K::SubClassOf(C::Class(c), C::Class(_)) = ax
            && !matches!(
                c.as_str(),
                crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
            )
            && counts.get(c) == Some(&1)
        {
            continue;
        }
        admit(meter.push(&mut core, ax), limits)?;
        visit_axiom_entities(ax, &mut |e| {
            if let EntityRef::Class(c) = e {
                admit(meter.push(&mut sources, c), limits)?;
            }
            Ok::<(), Error>(())
        })?;
    }
    drop(counts);
    meter.free(map_bytes);
    sort(&mut sources, limits)?;
    let stopped = OnceCell::new();
    let stop = || record_stop(limits, &stopped);
    let budget = limits
        .coverage_work
        .unwrap_or_else(|| rows.len().saturating_mul(128));
    let module = match source_modules(
        &core,
        &sources,
        trigger,
        SourceModuleLimits {
            work: budget,
            rows: logical_rows / 4,
        },
        extraction_work,
        &stop,
        &meter,
    ) {
        Ok(Some(rs)) => rs,
        Err(Stopped::Caller) => return Err(stopped.into_inner().unwrap_or(Error::Cancelled)),
        Ok(None) | Err(Stopped::Memory) => return Ok(None),
    };
    drop((sources, core));
    meter.settle(mark, 0, vec_bytes(&module));
    let module_rows = module.len();
    admit(
        meter.grow(Interner::EMPTY_INIT_BYTES + size_of::<Saturation>()),
        limits,
    )?;
    let beside = retained
        .saturating_sub(session.held)
        .saturating_add(meter.mark());
    let work_bytes = 3 * size_of::<usize>();
    admit(meter.grow(work_bytes), limits)?;
    let spent = std::sync::Arc::new(AtomicUsize::new(0));
    let mut component = Saturation::new();
    component.module_work = Some(spent.clone());
    let result = session.exact(
        &mut component,
        &module,
        None,
        beside.saturating_add(work_bytes),
        false,
    );
    drop(component);
    *module_work = spent.load(Ordering::Relaxed);
    drop(spent);
    meter.free(work_bytes);
    let Some((consistent, hierarchy, arm)) = result? else {
        return Ok(None);
    };

    meter.free(Interner::EMPTY_INIT_BYTES + size_of::<Saturation>() + vec_bytes(&module));
    drop(module);
    admit(meter.grow(hierarchy.estimated_bytes()), limits)?;
    // Decline if a module classifier discarded a name that the EL input is
    // about to lose (including a name mentioned only in a tautology).
    sort(&mut omitted, limits)?;
    let mut original_outside = OutsideEl::default();
    for (i, &ax) in omitted.iter().enumerate() {
        if i.is_multiple_of(128) {
            poll(limits)?;
        }
        if i > 0 && ax == omitted[i - 1] {
            continue;
        }
        if visit_axiom_entities(ax, &mut |e| match e {
            EntityRef::Class(c) if hierarchy.node_of(c).is_some() => Ok(()),
            _ => Err(()),
        })
        .is_err()
        {
            return Ok(None);
        }
        original_outside.add(dl::shape(ax));
        original_outside.taken += 1;
    }
    meter.free(vec_bytes(&omitted));
    drop(omitted);
    let mut certified = Rows::from_taxonomy(&hierarchy, &meter, limits)?;
    meter.free(hierarchy.estimated_bytes());
    drop(hierarchy);
    certified.remove_asserted(&retained_rows, &meter, limits)?;
    for (i, k) in certified.axioms.iter().enumerate() {
        if i.is_multiple_of(RANGE_POLL_STEP) {
            poll(limits)?;
        }
        admit(meter.push(&mut retained_rows, k), limits)?;
    }
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut delta = None;
    if let Some(changes) = changes {
        if let Some(old) = previous {
            for (src, dst) in [(changes.added, &mut added), (changes.removed, &mut removed)] {
                for (i, &k) in src.iter().enumerate() {
                    if i.is_multiple_of(RANGE_POLL_STEP) {
                        poll(limits)?;
                    }
                    if logical(k) && !trigger(k) {
                        admit(meter.push(dst, k), limits)?;
                    }
                }
            }
            difference(&certified, old, &mut added, &meter, limits)?;
            difference(old, &certified, &mut removed, &meter, limits)?;
        } else {
            // Seed the existing cold incremental-EL path on the projected input.
            sat.dirty = true;
        }
        delta = Some(Changes {
            added: &added,
            removed: &removed,
        });
    }
    let planning = start
        .elapsed()
        .saturating_sub(arm.index + arm.saturation + arm.taxonomy);
    let beside = old_bytes.saturating_add(meter.mark());
    // From here a fallback must discard the projected contexts even on refusal.
    let answer = session.exact(sat, &retained_rows, delta, beside, true);
    let (tax, mut stats) = match answer {
        Ok(Some((ok, tax, stats))) if ok == consistent => (tax, stats),
        other => {
            sat.reset_empty();
            sat.dirty = true;
            return other.map(|_| None);
        }
    };
    stats.memory = stats.memory.saturating_sub(beside);
    stats.memory = stats.memory.saturating_add(certified.bytes());
    sat.locality_rows = Some(certified);
    stats.added = changes.map_or(rows.len(), |c| c.added.len());
    stats.removed = changes.map_or(0, |c| c.removed.len());
    // All generated inclusions are EL and the entire RBox is retained, so
    // the original profile report adds exactly the distinct omitted class rows.
    stats.outside_el.horn += original_outside.horn;
    stats.outside_el.disjunctive += original_outside.disjunctive;
    stats.outside_el.global += original_outside.global;
    stats.outside_el.taken += original_outside.taken;
    stats.tier = stats.outside_el.tier();
    stats.locality_rows = module_rows;
    stats.locality_work = *extraction_work;
    stats.peak_memory = session.peak.get();
    stats.index += arm.index + planning;
    stats.saturation += arm.saturation;
    stats.marking += arm.marking;
    stats.taxonomy += arm.taxonomy;
    stats.conclusions = stats.conclusions.saturating_add(arm.conclusions);
    stats.dl_work = arm.dl_work;
    stats.locality_discarded_dl_work = module_work.saturating_sub(arm.dl_work);
    stats.dl_contexts = arm.dl_contexts;
    stats.dl_stored = arm.dl_stored;
    stats.clauses = arm.clauses;
    stats.dl_tests = arm.dl_tests;
    stats.dl_tests_held = arm.dl_tests_held;
    stats.dl_testing = arm.dl_testing;
    Ok(Some((consistent, tax, stats)))
}

#[cfg(test)]
mod tests;

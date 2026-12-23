//! Shared admission and exact component runs for certified classifications.
use super::*;
use std::cell::Cell;

/// The private bounds share one ceiling across planning, all component
/// runs, settlement and publication, even on the large-input route.
pub(super) fn private_limits(limits: &Limits) -> Limits {
    let cap = HORN_MEMORY_CEILING
        .min(limits.horn_memory.unwrap_or(usize::MAX))
        .min(limits.max_memory.unwrap_or(usize::MAX));
    Limits {
        horn_memory: Some(cap),
        max_memory: Some(cap),
        ..limits.clone()
    }
}

pub(super) struct Session<'l> {
    pub(super) limits: &'l Limits,
    pub(super) admitted: &'l std::sync::Arc<AtomicUsize>,
    pub(super) peak: Cell<usize>,
    pub(super) held: usize,
    /// whether a Horn run of the call passed its memory budget and classified again with
    /// the states of the automata deferred, so that the session's Horn runs start so
    pub(super) defer: Cell<bool>,
}
impl Session<'_> {
    pub(super) fn accept(&self, used: usize) -> bool {
        let mut paid = self.admitted.load(Ordering::Relaxed);
        let f = self
            .limits
            .charge
            .as_deref()
            .map(|f| f as &(dyn Fn(usize) -> bool + Sync));
        if !cover_memory(used, self.limits.max_memory, f, &mut paid) {
            return false;
        }
        self.admitted.store(paid, Ordering::Relaxed);
        self.peak.set(self.peak.get().max(used));
        true
    }

    /// Classifies a component without reentering the optional planner. The caller
    /// includes every other live buffer in `beside`. Only a complete run can
    /// supply positive and negative rows. An inconsistent subset is a certificate too.
    pub(super) fn exact(
        &self,
        sat: &mut Saturation,
        rows: &[&AxiomKind],
        changes: Option<Changes<'_>>,
        beside: usize,
        horn: bool,
    ) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
        self.component(sat, rows, changes, beside, horn, None)
    }

    /// Like [`Session::exact`], but skips building the transitively reduced [`Taxonomy`]
    /// when the caller only reads saturated subsumptions and realizations directly from `sat`.
    pub(super) fn exact_without_taxonomy(
        &self,
        sat: &mut Saturation,
        rows: &[&AxiomKind],
        beside: usize,
        horn: bool,
    ) -> Result<Option<(bool, Stats)>, Error> {
        Ok(self
            .run_component(sat, rows, None, beside, horn, false)?
            .map(|(consistent, _, stats)| (consistent, stats)))
    }

    pub(super) fn component(
        &self,
        sat: &mut Saturation,
        rows: &[&AxiomKind],
        changes: Option<Changes<'_>>,
        beside: usize,
        horn: bool,
        certified_taxonomy: Option<Taxonomy>,
    ) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
        let Some((consistent, t, stats)) = self.run_component(
            sat,
            rows,
            changes,
            beside,
            horn,
            certified_taxonomy.is_none(),
        )?
        else {
            return Ok(None);
        };
        Ok(t.or(certified_taxonomy).map(|t| (consistent, t, stats)))
    }

    fn run_component(
        &self,
        sat: &mut Saturation,
        rows: &[&AxiomKind],
        changes: Option<Changes<'_>>,
        beside: usize,
        horn: bool,
        with_taxonomy: bool,
    ) -> Result<Option<(bool, Option<Taxonomy>, Stats)>, Error> {
        let mut peak = self.peak.get();
        sat.skip_dl = horn;
        // A Horn run of a session whose earlier Horn run passed its memory budget starts
        // with the states of the automata deferred, and one that passes the budget
        // starts again with them deferred, as the classification's own Horn run does
        // (F24, "Deferred states of the Horn rules"). A run that finds no state to defer
        // stops before its saturation, and the component runs without deferring.
        let first = horn && self.defer.get() && horn::defer_retries();
        sat.horn_defer = first;
        sat.predict_defer = horn
            && !first
            && horn::defer_retries()
            && changes.is_none()
            && sat.index.is_none()
            && sat.kept.is_none()
            && !sat.horn_lower
            && !self.limits.partial;
        let mut r = sat.run(
            rows,
            changes,
            self.held.saturating_add(beside),
            self.limits,
            self.admitted,
            &mut peak,
            with_taxonomy,
            AttemptProvenance::Ineligible,
        );
        let predicted = !first && sat.horn_defer;
        sat.predict_defer = false;
        sat.horn_defer = false;
        let again = match &r {
            // The owner of an optional bounded lower retries cold after
            // dropping all private state. Never defer on a retained graph.
            _ if sat.horn_lower && self.limits.horn_memory.is_some() => None,
            Err(Error::Memory { .. }) if predicted && !sat.numeric_halt && !sat.partial_over => {
                Some(false)
            }
            Err(Error::Memory { .. }) if first && sat.defer_found_none => Some(false),
            Err(Error::Memory { .. })
                if horn
                    && !first
                    && sat.horn_tried
                    && !sat.partial_over
                    && !sat.numeric_halt
                    && horn::defer_retries() =>
            {
                Some(true)
            }
            _ => None,
        };
        // The public flag records a budget retry, independent of which
        // schedule the successful attempt used.
        let mut retried_deferred = false;
        let mut discarded_peak = 0;
        if let Some(defer) = again {
            discarded_peak = sat.accepted_peak;
            sat.reset_empty();
            sat.horn_defer = defer;
            let next = sat.run(
                rows,
                None,
                self.held.saturating_add(beside),
                self.limits,
                self.admitted,
                &mut peak,
                with_taxonomy,
                AttemptProvenance::Ineligible,
            );
            sat.horn_defer = false;
            match next {
                // the run that found no state to defer leaves the first run's error
                Err(Error::Memory { .. }) if defer => {}
                next => {
                    if defer && next.is_ok() {
                        self.defer.set(true);
                    }
                    retried_deferred = defer;
                    r = next;
                }
            }
        }
        sat.skip_dl = false;
        self.peak.set(peak.max(sat.accepted_peak));
        match r {
            Ok((consistent, t, mut stats))
                if sat.excluded.is_empty()
                    && sat.partial.is_none()
                    && !sat.rooted_declined
                    && (!horn || stats.dl_work == 0) =>
            {
                stats.peak_memory = stats.peak_memory.max(discarded_peak);
                self.peak.set(self.peak.get().max(stats.peak_memory));
                stats.horn_deferred |= retried_deferred;
                Ok(Some((consistent, t, stats)))
            }
            Ok(_) | Err(Error::Incomplete(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(super) fn outside(&self, rows: &[&AxiomKind], beside: usize) -> Result<OutsideEl, Error> {
        let mut paid = self.admitted.load(Ordering::Relaxed);
        let mut peak = self.peak.get();
        let mut scratch = PostRunScratch {
            base: self.held.saturating_add(beside),
            peak: &mut peak,
            paid: &mut paid,
            limits: self.limits,
            charge: self.limits.charge.as_deref().map(|f| f as _),
            check_stop: true,
            scratch: 0,
        };
        let outside = dl_reduce::Reduction::outside_el(rows, &[], &mut scratch);
        self.admitted.store(paid, Ordering::Relaxed);
        self.peak.set(peak);
        outside
    }
}

/// Entailed named inclusions whose reflexive-transitive closure is the certified
/// hierarchy. Re-saturating the retained original axioms with these generators
/// computes equivalence and direct edges globally and backs all ordinary query APIs.
/// This adapter requires a separate proof of row completeness, consistency,
/// original name coverage, individual answers and the original role hierarchy.
#[derive(Default)]
pub(super) struct Rows {
    pub(super) axioms: Vec<AxiomKind>,
    heap: usize,
}

impl Rows {
    /// Inclusions that the caller proved, with the heap bytes of them that it admitted.
    pub(super) fn proved(axioms: Vec<AxiomKind>, heap: usize) -> Self {
        Self { axioms, heap }
    }

    pub(super) fn bytes(&self) -> usize {
        vec_bytes(&self.axioms).saturating_add(self.heap)
    }

    pub(super) fn from_taxonomy(
        tax: &Taxonomy,
        meter: &crate::transform::Meter<'_>,
        limits: &Limits,
    ) -> Result<Self, Error> {
        let mut out = Self::default();
        let mut steps = 0usize;
        let mut insert = |c: &Class, parent: Option<&Class>| -> Result<(), Error> {
            if steps.is_multiple_of(RANGE_POLL_STEP) {
                poll(limits)?;
            }
            steps += 1;
            let heap = c.as_str().len() + parent.map_or(0, |p| p.as_str().len());
            admit(meter.grow(heap), limits)?;
            let ax = match parent {
                Some(p) => AxiomKind::SubClassOf(c.clone().into(), p.clone().into()),
                None => AxiomKind::Declaration(Entity::Class(c.clone())),
            };
            admit(meter.push(&mut out.axioms, ax), limits)?;
            out.heap += heap;
            Ok(())
        };
        for node in tax.nodes() {
            let Some(first) = node.classes.first() else {
                continue;
            };
            // Preserve isolated names even when their only logical occurrence
            // was in an omitted axiom. Built-ins are present in every taxonomy.
            if node.classes.len() == 1
                && node.parents.is_empty()
                && !matches!(
                    first.as_str(),
                    crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
                )
            {
                insert(first, None)?;
            }
            for c in &node.classes[1..] {
                insert(c, Some(first))?;
                insert(first, Some(c))?;
            }
            for &p in &node.parents {
                insert(first, Some(&tax.node(p).classes[0]))?;
            }
        }
        sort(&mut out.axioms, limits)?;
        Ok(out)
    }

    /// The original retained rows may already assert a generator. Give that
    /// occurrence to the original input so removing it on a later edit creates
    /// the right structural difference for the EL normalization.
    pub(super) fn remove_asserted(
        &mut self,
        retained: &[&AxiomKind],
        meter: &crate::transform::Meter<'_>,
        limits: &Limits,
    ) -> Result<(), Error> {
        admit(meter.grow(self.axioms.len()), limits)?;
        let mut asserted = vec![false; self.axioms.len()];
        for (i, ax) in retained.iter().enumerate() {
            if i.is_multiple_of(RANGE_POLL_STEP) {
                poll(limits)?;
            }
            if let Ok(j) = self.axioms.binary_search(ax) {
                asserted[j] = true;
            }
        }
        let mut kept = 0;
        let mut heap = 0;
        for (i, present) in asserted.iter().enumerate() {
            if i.is_multiple_of(RANGE_POLL_STEP) {
                poll(limits)?;
            }
            if !present {
                self.axioms.swap(kept, i);
                heap += axiom_retained_heap_bytes(&self.axioms[kept]);
                kept += 1;
            }
        }
        while self.axioms.len() > kept {
            if self.axioms.len().is_multiple_of(RANGE_POLL_STEP) {
                poll(limits)?;
            }
            self.axioms.pop();
        }
        meter.free(asserted.len() + self.heap.saturating_sub(heap));
        self.heap = heap;
        Ok(())
    }
}

pub(super) fn admit(ok: bool, limits: &Limits) -> Result<(), Error> {
    ok.then_some(()).ok_or(Error::Memory {
        limit: limits.max_memory.unwrap_or(usize::MAX),
        used: usize::MAX,
    })
}

/// Drops each element that equals one of the two read before it, in place and in one
/// pass. The names that the axioms of a file mention repeat at short range: the subject
/// of an individual's assertions comes back after each object, and a class assertion is
/// stated beside the next of its individual. Every dropped element equals one that is
/// kept, so a list that is sorted and deduplicated next keeps the same members, and the
/// sort has about half as many names to compare. A stop leaves every member in the list.
pub(super) fn drop_near_repeats<T: PartialEq + Copy>(
    rows: &mut Vec<T>,
    limits: &Limits,
) -> Result<(), Error> {
    let mut kept = 0;
    let (mut last, mut before) = (None, None);
    for i in 0..rows.len() {
        if i.is_multiple_of(RANGE_POLL_STEP) {
            poll(limits)?;
        }
        let x = rows[i];
        let repeat = last == Some(x) || before == Some(x);
        before = last;
        last = Some(x);
        if !repeat {
            rows[kept] = x;
            kept += 1;
        }
    }
    rows.truncate(kept);
    Ok(())
}

pub(super) fn sort<T: Ord>(rows: &mut [T], limits: &Limits) -> Result<(), Error> {
    let mut work = 0;
    dl_rules::sort_polled(rows, &mut |n| {
        work += n;
        if work >= RANGE_POLL_STEP {
            work = 0;
            poll(limits)?;
        }
        Ok(())
    })
}

/// Records work even if a speculative component leaves the saturation through
/// cancellation, admission refusal or a late restart. Reads the existing
/// counter once after the workers join, including when the contexts are kept.
pub(super) struct Attempt {
    pub(super) run: Option<dl_rules::DlRun>,
    pub(super) spent: Option<std::sync::Arc<AtomicUsize>>,
}

impl Attempt {
    pub(super) fn take(&mut self) -> Option<dl_rules::DlRun> {
        if let (Some(run), Some(spent)) = (&self.run, &self.spent) {
            spent.fetch_add(run.work(), Ordering::Relaxed);
        }
        self.run.take()
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.take();
    }
}

#[cfg(test)]
mod near_repeat_tests {
    use super::*;

    #[test]
    fn near_repeats_leave_the_members_and_stop_at_a_poll() {
        // the subject comes back after each object, and one class is stated twice running
        let limits = Limits::default();
        let mut rows = vec!["a", "b", "a", "c", "a", "d", "d", "e", "b", "a", "a", "b"];
        let mut want = rows.clone();
        want.sort();
        want.dedup();
        drop_near_repeats(&mut rows, &limits).unwrap();
        assert_eq!(rows, ["a", "b", "c", "d", "e", "b", "a", "b"]);
        sort(&mut rows, &limits).unwrap();
        rows.dedup();
        assert_eq!(rows, want);
        for short in [vec![], vec!["a"], vec!["a", "a"], vec!["a", "b", "a"]] {
            let mut rows = short.clone();
            drop_near_repeats(&mut rows, &limits).unwrap();
            let mut want = short;
            want.dedup();
            want.truncate(2);
            assert_eq!(rows, want);
        }
        // a stop leaves every name in the list
        let cancelled = Limits {
            cancelled: Some(std::sync::Arc::new(|| true)),
            ..Limits::default()
        };
        let mut rows = vec!["a", "b", "a", "c"];
        assert!(matches!(
            drop_near_repeats(&mut rows, &cancelled),
            Err(Error::Cancelled)
        ));
        assert_eq!(rows, ["a", "b", "a", "c"]);
    }
}

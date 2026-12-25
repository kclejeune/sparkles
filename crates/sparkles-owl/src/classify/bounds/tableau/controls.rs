//! The settings and counters of a tableau in a test build.
//!
//! Each [`Kb`] owns its settings and gives them to the copies its workers use. There is no
//! process-wide switch, so tests with different settings run side by side. The defaults are
//! what a build without tests does.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

#[derive(Debug, Default)]
pub(super) struct Count(AtomicUsize);

impl Count {
    pub(super) fn add(&self, n: usize) {
        self.0.fetch_add(n, Relaxed);
    }
    pub(super) fn get(&self) -> usize {
        self.0.load(Relaxed)
    }
}

/// What the searches of one module did, summed over its workers.
#[derive(Debug, Default)]
pub(super) struct Tally {
    /// summaries taken of a model of a class, and of the complement of a class
    pub(super) positive_models: Count,
    pub(super) negative_models: Count,
    /// classes that a test found true everywhere, so that every class is below them
    pub(super) universal_classes: Count,
    pub(super) merges_tried: Count,
    pub(super) merges_made: Count,
    /// labels kept of a model, and rows that a kept label answered or narrowed
    pub(super) harvested: Count,
    pub(super) harvest_hits: Count,
    /// clashes that returned past the newest choice
    pub(super) backjumps: Count,
    pub(super) learned_cuts: Count,
    /// completions that the check accepted, and the direct blocks in them by kind
    pub(super) accepted: Count,
    pub(super) pairwise_blocks: Count,
    pub(super) core_blocks: Count,
    pub(super) subset_blocks: Count,
    /// elements that the check takes over from the checked graph of the assertions
    pub(super) elements_kept: Count,
    /// completions that the check refused
    pub(super) rejected: Count,
    /// entries that the checks of completions read
    pub(super) entries_checked: Count,
    /// searches that ended at the bound on nodes, at the deepest level of new nominals, or
    /// at a completion that no blocking condition made acceptable
    pub(super) full_graphs: Count,
    pub(super) deepest_nominals: Count,
    pub(super) refused: Count,
    /// refutations that a replay in chronological order repeated, contradicted or left open
    pub(super) replays_agreed: Count,
    pub(super) replays_flipped: Count,
    pub(super) replays_exhausted: Count,
}

/// A place in the search where a test can stop it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Site {
    Merge,
    NominalClique,
    NewNominals,
    Pairs,
    Clique,
    Validation,
}

/// A defect put into the search on purpose, to show that the checks report it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    None,
    /// a clash forgets the newest choice that it depends on
    DropLatestDependency,
    /// the subset condition holds for any label within the blocker's
    AnySubsetBlocks,
    /// a nominal's neighbours stay undecided while their number is within the maximum
    LeaveUndecided,
    /// every completion with a blocked node is refused
    RefuseBlocks,
}

#[derive(Clone, Debug)]
pub(super) struct Controls {
    pub(super) blocking: Blocking,
    pub(super) pseudo: bool,
    pub(super) harvest: bool,
    /// whether tests start from a snapshot of the completed ABox and share its verdict
    pub(super) reuse_abox: bool,
    pub(super) chronological: bool,
    /// the steps that the replay of a refutation may take, with no replay for none
    pub(super) replay_work: usize,
    /// whether a refused completion ends the test, as opposed to the recovery of a release
    pub(super) refusal_is_failure: bool,
    pub(super) fault: Fault,
    /// a flag to raise when the search reaches a place
    pub(super) alarm: Option<(Site, Arc<AtomicBool>)>,
    pub(super) tally: Arc<Tally>,
}

impl Default for Controls {
    fn default() -> Self {
        Controls {
            blocking: Blocking::Subset,
            pseudo: true,
            harvest: true,
            reuse_abox: true,
            chronological: false,
            replay_work: 0,
            refusal_is_failure: true,
            fault: Fault::None,
            alarm: None,
            tally: Arc::default(),
        }
    }
}

impl Controls {
    /// Pairwise blocking and chronological order, with nothing carried between tests.
    pub(super) fn reference() -> Self {
        Controls {
            blocking: Blocking::Pairwise,
            pseudo: false,
            harvest: false,
            reuse_abox: false,
            chronological: true,
            ..Controls::default()
        }
    }

    pub(super) fn visit(&self, site: Site) {
        if let Some((at, flag)) = &self.alarm
            && *at == site
        {
            flag.store(true, Relaxed);
        }
    }
}

impl Kb {
    pub(super) fn blocking(&self) -> Blocking {
        self.controls.blocking
    }
    pub(super) fn merges_pseudo_models(&self) -> bool {
        self.controls.pseudo
    }
    pub(super) fn harvests_models(&self) -> bool {
        self.controls.harvest
    }
    pub(super) fn reuses_abox(&self) -> bool {
        self.controls.reuse_abox
    }
    pub(super) fn chronological(&self) -> bool {
        self.controls.chronological
    }

    /// Reads a module for searches under `controls`.
    pub(super) fn read_controlled(
        module: &[&K],
        mode: CountedMode,
        controls: &Controls,
        s: &Scratch<'_>,
    ) -> Result<Option<Self>, Error> {
        let mut kb = Self::read_with_mode(module, mode, s)?;
        if let Some(kb) = &mut kb {
            kb.controls = controls.clone();
        }
        Ok(kb)
    }
}

/// Repeats a refuted test from the axioms, trying every choice in chronological order.
/// The replay has its own bound on steps and never replays itself.
pub(super) fn audit_refutation(
    kb: &mut Kb,
    root: &[u32],
    with_root: bool,
    ind_assert: Option<(u32, u32)>,
    skip_abox: bool,
    s: &Scratch<'_>,
) -> Result<(), Error> {
    if kb.controls.replay_work == 0 {
        return Ok(());
    }
    let replay = Controls {
        reuse_abox: false,
        chronological: true,
        replay_work: 0,
        fault: Fault::None,
        alarm: None,
        // The replay's own work must not look like the audited search's.
        tally: Arc::default(),
        ..kb.controls.clone()
    };
    let mut work = kb.controls.replay_work;
    let kept = std::mem::replace(&mut kb.controls, replay);
    let axioms_only = kb.read_inconsistent;
    let inconsistent = std::mem::replace(&mut kb.inconsistent, axioms_only);
    let verdict =
        Search::new(kb, s, &mut work).run_with(root, with_root, ind_assert, skip_abox, false);
    kb.controls = kept;
    kb.inconsistent = inconsistent;
    let tally = &kb.controls.tally;
    match verdict {
        Ok(Some(false)) => tally.replays_agreed.add(1),
        Ok(Some(true)) => tally.replays_flipped.add(1),
        Ok(None) | Err(Error::Memory { .. }) => tally.replays_exhausted.add(1),
        Err(e) => return Err(e),
    }
    Ok(())
}

/// What the probe of roadmap item 895 asks of one settlement.
pub(in super::super) struct Question<'a> {
    pub(in super::super) module: &'a [&'a K],
    pub(in super::super) low: &'a Taxonomy,
    pub(in super::super) rows: &'a Closure,
    /// the open classes, and whether `owl:Thing` is open
    pub(in super::super) seed: &'a [&'a Class],
    pub(in super::super) top: bool,
    /// every individual for a settlement of the whole module, in place of the classes
    pub(in super::super) whole: Option<&'a [&'a NamedIndividual]>,
    /// 0 for pairwise blocking, 1 with core blocking and 2 for what a release does
    pub(in super::super) blocking: usize,
}

/// The outcome of a measured settlement.
pub(in super::super) enum Settled {
    /// the module is outside what the tableau reads
    Outside,
    Declined,
    Inconsistent,
    Proved(Vec<K>),
}

#[derive(Default)]
pub(in super::super) struct Measured {
    pub(in super::super) read: std::time::Duration,
    pub(in super::super) search: std::time::Duration,
    pub(in super::super) tests: usize,
    pub(in super::super) merges_tried: usize,
    pub(in super::super) merges_made: usize,
    pub(in super::super) harvest_hits: usize,
    pub(in super::super) backjumps: usize,
    pub(in super::super) accepted: usize,
    pub(in super::super) rejected: usize,
    pub(in super::super) blocks: [usize; 3],
    /// searches that ended at the bound on nodes, at the deepest level of new nominals, and
    /// at a refused completion
    pub(in super::super) ends: [usize; 3],
}

/// Settles a question as a release does, with the check of each completion on and no
/// replay, and times the parts.
pub(in super::super) fn settle_measured(
    q: &Question<'_>,
    work: &mut usize,
    par: Option<&ParallelAdmit<'_>>,
    out: &mut Measured,
    s: &Scratch<'_>,
) -> Result<Settled, Error> {
    let controls = Controls {
        blocking: [Blocking::Pairwise, Blocking::Core, Blocking::Subset][q.blocking],
        refusal_is_failure: false,
        ..Controls::default()
    };
    let mark = s.meter.mark();
    let start = std::time::Instant::now();
    let kb = Kb::read_controlled(q.module, CountedMode::Auto, &controls, s)?;
    out.read = start.elapsed();
    let Some(mut kb) = kb else {
        return Ok(Settled::Outside);
    };
    let start = std::time::Instant::now();
    let found = if let Some(individuals) = q.whole {
        let found = full_of(
            &mut kb,
            q.module,
            q.low,
            q.rows,
            individuals,
            &[],
            None,
            None,
            work,
            par,
            s,
        );
        kb.free(s);
        found.map(|answer| match answer {
            None => Settled::Declined,
            Some(FullAnswer::Inconsistent(tests)) => {
                out.tests = tests;
                Settled::Inconsistent
            }
            Some(FullAnswer::Consistent(proved, tests)) => {
                out.tests = tests;
                Settled::Proved(proved)
            }
        })
    } else {
        let found = settle_kb(kb, mark, q.seed, q.top, q.low, q.rows, None, work, par, s);
        found.map(|answer| match answer {
            None => Settled::Declined,
            Some((proved, tests)) => {
                out.tests = tests;
                Settled::Proved(proved)
            }
        })
    };
    out.search = start.elapsed();
    let t = &controls.tally;
    out.merges_tried = t.merges_tried.get();
    out.merges_made = t.merges_made.get();
    out.harvest_hits = t.harvest_hits.get();
    out.backjumps = t.backjumps.get();
    out.accepted = t.accepted.get();
    out.rejected = t.rejected.get();
    out.blocks = [
        t.pairwise_blocks.get(),
        t.core_blocks.get(),
        t.subset_blocks.get(),
    ];
    out.ends = [
        t.full_graphs.get(),
        t.deepest_nominals.get(),
        t.refused.get(),
    ];
    found
}

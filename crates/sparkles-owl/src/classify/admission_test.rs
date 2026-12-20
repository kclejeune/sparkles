use parking_lot::Mutex;
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Point {
    HybridIndexRows,
    BeforeDebit,
    Observed,
    #[allow(dead_code)] // The test-only parent snapshot has no admission lock.
    Contended,
    WorldDataReserve,
    TopChainScratch,
    TopChainRetained,
    TopChainKeptPlan,
    TopChainWorldCheckpoint,
    TopChainWorldDestination,
    TopChainGlobalQueued {
        batched: bool,
    },
    TopChainGlobalTaken {
        tagged: usize,
        ordinary: usize,
    },
    TopChainGlobalOutbox {
        tagged: usize,
        ordinary: usize,
        ordinary_payloads: usize,
    },
    TopChainGlobalFiltered {
        tagged: usize,
    },
    TopChainGlobalJoin {
        tagged: usize,
        queued: isize,
    },
    TopChainScan,
    TopChainGlobalMessage,
    TopChainWorldMessage,
    PostRunStart {
        base: usize,
        with_rewrite: usize,
    },
    BuildRangeScanStart {
        base: usize,
        scratch: usize,
    },
    BuildMissingConsumeStart {
        peak: usize,
        scratch: usize,
    },
    SyntheticRootMeasure,
    DisjointBytes,
    SyntheticRootStart,
    SyntheticRootInserted,
    DataSelectionCount(usize),
    DataSelectionFill(usize),
    DataSelectionReserve {
        base: usize,
        scratch: usize,
        ledger: usize,
        peak: usize,
        original: usize,
        selected: usize,
    },
    DataSelectionNormalized {
        held: usize,
        interner: usize,
        axioms: usize,
        chain_ranges: usize,
        original: usize,
        base: usize,
        scratch: usize,
        pair: Option<usize>,
        pair_scratch: usize,
        ledger: usize,
        peak: usize,
        rules: usize,
        flags: usize,
    },
    DataSelectionPublish {
        base: usize,
        scratch: usize,
        ledger: usize,
        peak: usize,
        bytes: usize,
    },
    DataSelectionDropped {
        scratch: usize,
    },
    /// A poll of the checked comparison of a datatype definition in Tier D
    /// normalization (roadmap item 1599).
    TierDDefinitionComparePoll,
    /// The return of a typed stop latched during Tier D normalization, after the stop
    /// ended the bounded pair scope (roadmap items 1303 and 1599).
    DataSelectionStopped {
        projecting: bool,
        pair_before: Option<usize>,
        pair: Option<usize>,
        scratch: usize,
    },
    BuildDiagnosticAllocated,
    BuildMissingConsumeEnd {
        peak: usize,
    },
    BuildBeforeChainsDrop {
        base: usize,
    },
    BuildAfterChainsDrop {
        base: usize,
        scratch: usize,
    },
    OutsideElBeforeShape,
    DatatypeDefinitionVisit,
    DatatypeComponentsRetained {
        base: usize,
        scratch: usize,
    },
    AxiomCopySetComparePoll {
        operands: usize,
    },
    OutsideElBeforeDropBits,
    OutsideElAfterDropBits,
    OutsideElBeforeDropMissing,
    OutsideElAfterDropMissing,
    OutsideElBeforeDropChains,
    OutsideElAfterDropChains,
    OriginalRangeScan,
    OriginalRangeBeforeDropNeeded,
    OriginalRangeAfterDropNeeded,
    OriginalRangeSort,
    OriginalRangeAfterSort,
    OriginalRangeGroup,
    OriginalRangeAfterGroup,
    OriginalRangeSubGroup,
    OriginalRangeAfterSubGroup,
    OriginalRangeFill,
    OriginalRangeAfterFill,
    BeforePanicWake,
    /// The build allocated the directory of guarded rows: the bytes of the index that
    /// the build's budget held before it admitted the directory, the directory's own
    /// bytes, and the bytes of the index with the directory in it.
    GuardDirectory {
        charged: usize,
        directory: usize,
        index: usize,
    },
    /// The build kept the plain postings because the directory's admission, or the
    /// admission of the index that only the directory asked for, was refused.
    GuardRefused,
    /// A run that kept the directory stopped on memory and starts again with the plain
    /// postings.
    GuardPlainRetry,
    RebaseAccountStart,
    RebaseAccountAxiomsStart,
    RebaseAccountEnd,
    RebaseScratchStart,
    RebaseAdmit {
        live: usize,
        scratch: usize,
        paid: usize,
    },
    RebaseShift,
    RebaseDynamicStart,
    RebaseDynamicEnd,
    CompareScratchHeadChunk(usize),
    DlTableCompared,
    DlClauseKeysBuilt,
    DlClauseDifferenceWalked,
    GrowthTables {
        other: usize,
        live: usize,
    },
    CompareAdmit {
        live_base: usize,
        old_ix_bytes: usize,
        changed_scratch: usize,
        inv_peak: usize,
        held: usize,
    },
    /// The admission of a kept OWL 2 EL run that reads the changed expressions from its
    /// index patch rather than comparing two indexes (roadmap item 1365).
    PatchedAdmit {
        live_base: usize,
        held: usize,
    },
    InvalidateInitialStart,
    InvalidateInitialEnd,
    InvalidateLargeCoreStart,
    InvalidateLargeCoreEnd,
    InvalidateClosureStart,
    InvalidateClosureEnd,
    HornTopCleared,
    HornForwardScratch {
        real_broken: bool,
        slots: usize,
        len: usize,
        capacity: usize,
        peak_entries: usize,
    },
    HornPhase2Memory,
    NoTrackRetry,
    Phase2ReseedSource {
        target: super::Ex,
        parent: super::Ex,
        parent_real: bool,
    },
    Phase2InitialTransferAdmission {
        reseeds: usize,
        admitted: bool,
    },
    Phase2TransferReserve {
        later: bool,
        used: usize,
    },
    Phase2ReseedQueued {
        target: super::Ex,
        parent: super::Ex,
    },
    Phase2Marking {
        tracked: bool,
        sheddable: bool,
        later: bool,
        merge_pairs: usize,
        before: usize,
        peak: usize,
        stop: Option<super::saturate::Stop>,
    },
    WorldOptionalAdmission {
        proposed: usize,
    },
    Phase2KeyMerges {
        before: usize,
        peak: usize,
        tracked: bool,
        kept_deps: bool,
        optional_refused: bool,
        merges: usize,
    },
    BoundsFallbackShed,
    InvalidateScratch {
        slots: usize,
        affected_len: usize,
        affected_bytes: usize,
        queue_cap: usize,
        queue_bytes: usize,
        queue_ptr: usize,
        bound: usize,
        live_base: usize,
    },
    InvalidateBackListStart,
    InvalidateBackListEnd,
    InvalidateDlPredsStart,
    InvalidateDlPredsEnd,
    DisjointGrowthAdmit {
        live: usize,
        growth: usize,
        paid: usize,
    },
    DisjointReindex,
    DisjointReindexEnd,
    DisjointMembersStart,
    DisjointMembersEnd,
    InvalidateFinalStart,
    InvalidateFinalEnd,
    SaturationStart,
    KeptSaturationStart,
    KeptSaturationEnd {
        stopped_by_timeout: bool,
    },
    DlWidthStop,
    KeptRetry {
        dl_worked: bool,
    },
    Idle,
}

type Hook = Box<dyn FnMut(Point)>;

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

pub(super) fn set_hook(hook: impl FnMut(Point) + 'static) {
    HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
}

pub(super) fn with_hook<T>(hook: impl FnMut(Point) + 'static, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<Hook>);
    impl Drop for Restore {
        fn drop(&mut self) {
            HOOK.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let previous = HOOK.with(|slot| slot.borrow_mut().replace(Box::new(hook)));
    let _restore = Restore(previous);
    run()
}

pub(super) fn with_point_hook<T>(hook: impl FnMut(Point) + 'static, run: impl FnOnce() -> T) -> T {
    with_hook(hook, run)
}

pub(super) fn cancel_in_saturation<T>(
    attempt: usize,
    run: impl FnOnce(Arc<dyn Fn() -> bool + Send + Sync>) -> T,
) -> T {
    let armed = Arc::new(AtomicBool::new(false));
    let cancel = armed.clone();
    let mut starts = 0;
    let result = with_point_hook(
        move |point| {
            if point == Point::SaturationStart {
                starts += 1;
                if starts == attempt {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        },
        || {
            let polled = armed.clone();
            run(Arc::new(move || polled.load(Ordering::Relaxed)))
        },
    );
    assert!(
        armed.load(Ordering::Relaxed),
        "saturation attempt {attempt} never began"
    );
    result
}

pub(super) fn has_hook() -> bool {
    HOOK.with(|slot| slot.borrow().is_some())
}
pub(super) fn hit(point: Point) {
    HOOK.with(|h| {
        if let Some(hook) = h.borrow_mut().as_mut() {
            hook(point);
        }
    });
}

pub(super) const WAIT: Duration = Duration::from_secs(10);

static NEXT_DEADLINE_NS: AtomicU64 = AtomicU64::new(1);
static EXPIRED_DEADLINE_COUNT: AtomicUsize = AtomicUsize::new(0);
static EXPIRED_DEADLINES: Mutex<Vec<Instant>> = Mutex::new(Vec::new());

/// Controlled deadline for deterministic tests: starts 1 hour in the future with a unique
/// `Instant` so scheduling delays never cause premature expiry and concurrent tests never
/// interfere, and becomes immediately expired across all worker threads once [`Self::expire`]
/// is called.
pub(super) struct TestDeadline {
    deadline: Instant,
    expired: AtomicBool,
}

impl TestDeadline {
    pub(super) fn future() -> Self {
        let offset = NEXT_DEADLINE_NS.fetch_add(1, Ordering::Relaxed);
        Self {
            deadline: Instant::now() + Duration::from_secs(3600) + Duration::from_nanos(offset),
            expired: AtomicBool::new(false),
        }
    }

    pub(super) fn instant(&self) -> Instant {
        self.deadline
    }

    pub(super) fn expire(&self) {
        if !self.expired.swap(true, Ordering::SeqCst) {
            EXPIRED_DEADLINES.lock().push(self.deadline);
            EXPIRED_DEADLINE_COUNT.fetch_add(1, Ordering::Release);
        }
    }
}

impl Drop for TestDeadline {
    fn drop(&mut self) {
        if self.expired.load(Ordering::SeqCst) {
            let mut list = EXPIRED_DEADLINES.lock();
            if let Some(pos) = list.iter().position(|&d| d == self.deadline) {
                list.swap_remove(pos);
                EXPIRED_DEADLINE_COUNT.fetch_sub(1, Ordering::Release);
            }
        }
    }
}

pub(super) fn is_deadline_expired(deadline: Instant) -> bool {
    EXPIRED_DEADLINE_COUNT.load(Ordering::Acquire) > 0
        && EXPIRED_DEADLINES.lock().contains(&deadline)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Attempt {
    Probe {
        paid: usize,
    },
    Dependencies {
        messages: usize,
        peak: usize,
        paid: usize,
    },
    Pending {
        actual: usize,
        counted: usize,
    },
    Marking {
        before: usize,
        after: usize,
        seeds: usize,
        counted: usize,
    },
    Joined {
        base: usize,
        live: isize,
        rows: usize,
        paid: usize,
    },
    Marker {
        base: usize,
        rows: usize,
        paid: usize,
        contexts: usize,
    },
    Scan {
        scratch: usize,
        paid: usize,
    },
    Retained {
        actual: usize,
        pending: usize,
        bytes: usize,
        root_bytes: usize,
        paid: usize,
    },
    Taxonomy {
        scratch: usize,
        paid: usize,
    },
}

#[derive(Clone, Copy)]
pub(super) struct PendingProbe {
    pub(super) messages: usize,
    pub(super) after_merge: bool,
}

struct AttemptHook {
    observe: Box<dyn FnMut(Attempt)>,
    probe: Option<PendingProbe>,
    individuals: bool,
}

thread_local! {
    static ATTEMPT: RefCell<Option<AttemptHook>> = const { RefCell::new(None) };
}

pub(super) fn with_attempt<T>(
    probe: Option<PendingProbe>,
    individuals: bool,
    observe: impl FnMut(Attempt) + 'static,
    run: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ATTEMPT.with(|slot| slot.borrow_mut().take());
        }
    }
    ATTEMPT.with(|slot| {
        let mut slot = slot.borrow_mut();
        assert!(slot.is_none());
        *slot = Some(AttemptHook {
            observe: Box::new(observe),
            probe,
            individuals,
        });
    });
    let _reset = Reset;
    run()
}

pub(super) fn observing() -> bool {
    ATTEMPT.with(|slot| slot.borrow().is_some())
}

pub(super) fn observe(event: Attempt) {
    ATTEMPT.with(|slot| {
        if let Some(hook) = slot.borrow_mut().as_mut() {
            (hook.observe)(event);
        }
    });
}

pub(super) fn probe(merged: bool) -> Option<PendingProbe> {
    ATTEMPT.with(|slot| {
        let mut attempt = slot.borrow_mut();
        let probe = &mut attempt.as_mut()?.probe;
        if probe.is_some_and(|p| !p.after_merge || merged) {
            probe.take()
        } else {
            None
        }
    })
}

pub(super) fn individual_rules() -> bool {
    ATTEMPT.with(|slot| slot.borrow().as_ref().is_some_and(|h| h.individuals))
}

/// Inspect actual lists independently of the handoff's counted value.
pub(super) fn queued(ctx: &super::Contexts, dynamic: Option<&super::saturate::Dynamic>) -> usize {
    let mut messages: usize = ctx
        .iter()
        .filter_map(|c| c.get())
        .map(|c| c.todo.lock().len())
        .sum();
    if let Some(d) = dynamic {
        for i in 0..d.len() as super::Ex {
            if let Some(c) = d.get_ctx(d.base() + i) {
                messages += c.todo.lock().len();
            }
        }
    }
    messages
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ChargePanic;

/// Blocks the first charge until the controller has arranged the race. Any
/// re-entry during unwind records its request and refuses without panicking.
pub(super) struct FirstCharge {
    pub(super) entered: Receiver<usize>,
    pub(super) release: Sender<()>,
    pub(super) requests: Mutex<Vec<usize>>,
    send: Sender<usize>,
    proceed: Mutex<Receiver<()>>,
}

impl FirstCharge {
    pub(super) fn new() -> Self {
        let (send, entered) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        Self {
            entered,
            release,
            requests: Mutex::default(),
            send,
            proceed: Mutex::new(proceed),
        }
    }

    pub(super) fn charge(&self, panics: bool) -> impl Fn(usize) -> bool + Sync {
        let (send, proceed, requests) = (&self.send, &self.proceed, &self.requests);
        move |bytes| {
            let mut calls = requests.lock();
            let first = calls.is_empty();
            calls.push(bytes);
            drop(calls);
            if !first || send.send(bytes).is_err() || proceed.lock().recv_timeout(WAIT).is_err() {
                return false;
            }
            if panics {
                std::panic::panic_any(ChargePanic);
            }
            true
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Observed,
    Charge(usize),
    Contended,
    Returned(bool),
}

/// The controller is the only participant that releases the first pool call. All
/// expectations are checked after releasing the workers, including on a timeout.
pub(super) struct Race {
    send: Sender<Event>,
    events: Receiver<Event>,
    release: Sender<()>,
    pool: Mutex<Receiver<()>>,
    requests: Mutex<Vec<usize>>,
    accept: bool,
}

impl Race {
    pub(super) fn new(accept: bool) -> Self {
        let (send, events) = mpsc::channel();
        let (release, pool) = mpsc::channel();
        Self {
            send,
            events,
            release,
            pool: Mutex::new(pool),
            requests: Mutex::default(),
            accept,
        }
    }

    pub(super) fn charge(&self) -> impl Fn(usize) -> bool + Sync {
        // Capture the callback's fields so the controller receiver need not be Sync.
        let (send, requests, pool, accept) = (&self.send, &self.requests, &self.pool, self.accept);
        move |bytes| {
            let mut calls = requests.lock();
            let first = calls.is_empty();
            calls.push(bytes);
            drop(calls);
            send.send(Event::Charge(bytes)).unwrap();
            if first {
                pool.lock().recv_timeout(WAIT).unwrap();
            }
            accept
        }
    }

    pub(super) fn run(
        &self,
        first: impl FnOnce() -> bool + Send,
        second: impl FnOnce() -> bool + Send,
        smaller_first: bool,
    ) {
        let (resume, paused) = mpsc::channel();
        let (initial, callback, next, first, second) = thread::scope(|scope| {
            let a = self.send.clone();
            let first = scope.spawn(move || {
                let out = a.clone();
                set_hook(move |point| match point {
                    Point::Observed if !smaller_first => {
                        a.send(Event::Observed).unwrap();
                        paused.recv_timeout(WAIT).unwrap();
                    }
                    Point::Contended => a.send(Event::Contended).unwrap(),
                    _ => {}
                });
                let ok = first();
                out.send(Event::Returned(ok)).unwrap();
                ok
            });
            let initial = self.events.recv_timeout(WAIT);
            let b = self.send.clone();
            let second = scope.spawn(move || {
                let out = b.clone();
                set_hook(move |point| {
                    if point == Point::Contended {
                        b.send(Event::Contended).unwrap();
                    }
                });
                let ok = second();
                out.send(Event::Returned(ok)).unwrap();
                ok
            });
            let callback = (!smaller_first).then(|| self.events.recv_timeout(WAIT));
            let _ = resume.send(());
            let next = self.events.recv_timeout(WAIT);
            let _ = self.release.send(());
            (initial, callback, next, first.join(), second.join())
        });
        if smaller_first {
            assert_eq!(initial.unwrap(), Event::Charge(64));
        } else {
            assert_eq!(initial.unwrap(), Event::Observed);
            assert_eq!(callback.unwrap().unwrap(), Event::Charge(192));
        }
        assert_eq!(next.unwrap(), Event::Contended);
        assert_eq!(first.unwrap(), self.accept);
        assert_eq!(second.unwrap(), self.accept);
        let want = match (smaller_first, self.accept) {
            (true, true) => &[64, 128][..],
            (true, false) => &[64],
            (false, _) => &[192],
        };
        assert_eq!(&*self.requests.lock(), want);
    }

    /// Serialized admission race fixture (for `Run::admission: Mutex<MemLedger>`):
    /// drives `first` (64 B) and `second` (128 B) in the chosen order so the second waiter
    /// contends on `admission` while the first is inside `charge`, then verifies their
    /// separate serialized outcomes.
    pub(super) fn run_serial(
        &self,
        first: impl FnOnce() -> bool + Send,
        second: impl FnOnce() -> bool + Send,
        smaller_first: bool,
    ) {
        let (resume, paused) = mpsc::channel();
        let (initial, next, first_res, second_res) = thread::scope(|scope| {
            let a = self.send.clone();
            let first = scope.spawn(move || {
                let out = a.clone();
                set_hook(move |point| match point {
                    Point::BeforeDebit if !smaller_first => {
                        a.send(Event::Observed).unwrap();
                        paused.recv_timeout(WAIT).unwrap();
                    }
                    Point::Contended => a.send(Event::Contended).unwrap(),
                    _ => {}
                });
                let ok = first();
                out.send(Event::Returned(ok)).unwrap();
                ok
            });
            let first_evt = self.events.recv_timeout(WAIT).unwrap();
            let b = self.send.clone();
            let second = scope.spawn(move || {
                let out = b.clone();
                set_hook(move |point| {
                    if point == Point::Contended {
                        b.send(Event::Contended).unwrap();
                    }
                });
                let ok = second();
                out.send(Event::Returned(ok)).unwrap();
                ok
            });
            let initial = if smaller_first {
                first_evt
            } else {
                assert_eq!(first_evt, Event::Observed);
                let second_charge = self.events.recv_timeout(WAIT).unwrap();
                let _ = resume.send(());
                second_charge
            };
            let next = self.events.recv_timeout(WAIT).unwrap();
            let _ = self.release.send(());
            (initial, next, first.join(), second.join())
        });
        assert_eq!(initial, Event::Charge(if smaller_first { 64 } else { 128 }));
        assert_eq!(next, Event::Contended);
        assert_eq!(first_res.unwrap(), self.accept);
        assert_eq!(second_res.unwrap(), self.accept);
        let want: &[usize] = match (smaller_first, self.accept) {
            (true, true) => &[64, 128],
            (true, false) => &[64],
            (false, true) => &[128, 64],
            (false, false) => &[128],
        };
        assert_eq!(&*self.requests.lock(), want);
    }
}

/// Outcome of a `dl_reduce::plan_budgeted` call observed by [`with_merge_probe`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlanKind {
    NotNeeded,
    Declined,
    Ready,
    PollErr,
}

/// Named allocation sites inside `Saturation::run_splitting` for site-specific refusal tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SplitAllocSite {
    OrigSigTable,
    OrigSig,
    RootStack,
    SynthAxioms,
    LeafLive,
    StopHandoff,
    TopHandoff,
    TopCloneNeq,
    TopSingleCaseScratch,
    MergeHandoff,
    ForkStack,
    ForkMergeClone,
    ForkNeq,
    ForkEqUnion,
    ForkEqRemap,
    ForkEqCanon,
    MergeRemap,
    MergeCanon,
}

/// Which `SplitLedger` entry point invoked `cover_memory`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LedgerChargeSource {
    Delta,
    Cover,
}

/// Phase-specific events emitted during rooted constant merging and post-merge replanning
/// so regression tests can verify exact phases, stop winners, and helper participation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MergePhase {
    PlanStart {
        restarts: usize,
    },
    PlanBlockedScan {
        restarts: usize,
    },
    PlanBlockedScanDone {
        restarts: usize,
    },
    PlanHornCheck {
        restarts: usize,
    },
    PlanHornCheckDone {
        restarts: usize,
    },
    PlanIndsDrain {
        restarts: usize,
    },
    PlanIndsDrainDone {
        restarts: usize,
    },
    PlanRetarget {
        restarts: usize,
    },
    PlanRetargetDone {
        restarts: usize,
    },
    PlanDisjointDedup {
        restarts: usize,
    },
    PlanDisjointDedupDone {
        restarts: usize,
    },
    PlanKeyBody {
        restarts: usize,
    },
    PlanKeyBodyDone {
        restarts: usize,
    },
    PlanDone {
        restarts: usize,
        outcome: PlanKind,
    },
    SplitHelperHandoff,
    SatStop {
        stop: u8,
        helper_ran: bool,
        helper_worked: bool,
    },
    MergeRestart {
        restarts: usize,
    },
    BetweenRoundsTestStart,
    BetweenRoundsTestRefused,
    SplitFork {
        splits: usize,
        depth: usize,
        prio: u8,
    },
    TopFallback {
        depth: usize,
        cases: usize,
        neq_len: usize,
    },
    SplitLeafDone {
        depth: usize,
        top_case: bool,
        consistent: bool,
        tier: super::Tier,
        work: usize,
        spent: usize,
        neq_len: usize,
    },
    SplitAlloc {
        site: SplitAllocSite,
        proposed: usize,
        admitted: bool,
    },
    LedgerCharge {
        source: LedgerChargeSource,
        used: usize,
        paid_before: usize,
        paid_after: usize,
        requested: usize,
        admitted: bool,
    },
    SplitLeafExportStart {
        leaves: usize,
    },
    SplitLeafExportRefused,
    SplitLeafExportDone {
        leaves: usize,
    },
    SplitExcludedAbort {
        spent: usize,
        bound: usize,
        remaining: usize,
    },
    SplitPostLeafReset {
        canon_want_none: bool,
        leaf_inds_cap: usize,
        interner_bytes: usize,
        residual_bytes: usize,
    },
}

type MergeProbe = Box<dyn FnMut(MergePhase)>;
type SplitPairProbe = Box<dyn FnMut(usize, usize, u8, &str, &str)>;

thread_local! {
    static MERGE_PROBE: RefCell<Option<MergeProbe>> = const { RefCell::new(None) };
    static SPLIT_PAIR_PROBE: RefCell<Option<SplitPairProbe>> = const { RefCell::new(None) };
    static PLAN_RESTARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn with_merge_probe<T>(
    observe: impl FnMut(MergePhase) + 'static,
    run: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            MERGE_PROBE.with(|slot| slot.borrow_mut().take());
            PLAN_RESTARTS.with(|r| r.set(0));
        }
    }
    MERGE_PROBE.with(|slot| {
        let mut slot = slot.borrow_mut();
        assert!(slot.is_none());
        *slot = Some(Box::new(observe));
    });
    let _reset = Reset;
    run()
}

pub(super) fn emit_merge_phase(phase: MergePhase) {
    MERGE_PROBE.with(|slot| {
        if let Some(hook) = slot.borrow_mut().as_mut() {
            hook(phase);
        }
    });
}

pub(super) fn with_split_pair_probe<T>(
    observe: impl FnMut(usize, usize, u8, &str, &str) + 'static,
    run: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SPLIT_PAIR_PROBE.with(|slot| slot.borrow_mut().take());
        }
    }
    SPLIT_PAIR_PROBE.with(|slot| {
        let mut slot = slot.borrow_mut();
        assert!(slot.is_none());
        *slot = Some(Box::new(observe));
    });
    let _reset = Reset;
    run()
}

pub(super) fn emit_split_pair(splits: usize, depth: usize, prio: u8, u: &str, v: &str) {
    SPLIT_PAIR_PROBE.with(|slot| {
        if let Some(hook) = slot.borrow_mut().as_mut() {
            hook(splits, depth, prio, u, v);
        }
    });
}

pub(super) struct PlanPhaseGuard {
    prev: usize,
}

impl Drop for PlanPhaseGuard {
    fn drop(&mut self) {
        PLAN_RESTARTS.with(|r| r.set(self.prev));
    }
}

pub(super) fn enter_plan(restarts: usize) -> PlanPhaseGuard {
    let prev = PLAN_RESTARTS.with(|r| r.replace(restarts));
    emit_merge_phase(MergePhase::PlanStart { restarts });
    PlanPhaseGuard { prev }
}

pub(super) fn merge_phase_blocked_scan() {
    let restarts = PLAN_RESTARTS.with(std::cell::Cell::get);
    emit_merge_phase(MergePhase::PlanBlockedScan { restarts });
}

pub(super) fn merge_phase_blocked_scan_done() {
    let restarts = PLAN_RESTARTS.with(std::cell::Cell::get);
    emit_merge_phase(MergePhase::PlanBlockedScanDone { restarts });
}

pub(super) fn merge_phase_horn_check() {
    let restarts = PLAN_RESTARTS.with(std::cell::Cell::get);
    emit_merge_phase(MergePhase::PlanHornCheck { restarts });
}

pub(super) fn merge_phase_horn_check_done() {
    let restarts = PLAN_RESTARTS.with(std::cell::Cell::get);
    emit_merge_phase(MergePhase::PlanHornCheckDone { restarts });
}

pub(super) fn merge_phase_inds_drain() {
    let restarts = PLAN_RESTARTS.with(std::cell::Cell::get);
    emit_merge_phase(MergePhase::PlanIndsDrain { restarts });
}

pub(super) fn merge_phase_inds_drain_done() {
    let restarts = PLAN_RESTARTS.with(std::cell::Cell::get);
    emit_merge_phase(MergePhase::PlanIndsDrainDone { restarts });
}

pub(super) fn merge_phase_retarget() {
    let restarts = PLAN_RESTARTS.with(std::cell::Cell::get);
    emit_merge_phase(MergePhase::PlanRetarget { restarts });
}

pub(super) fn merge_phase_retarget_done() {
    let restarts = PLAN_RESTARTS.with(std::cell::Cell::get);
    emit_merge_phase(MergePhase::PlanRetargetDone { restarts });
}

pub(super) fn merge_phase_disjoint_dedup() {
    let restarts = PLAN_RESTARTS.with(std::cell::Cell::get);
    emit_merge_phase(MergePhase::PlanDisjointDedup { restarts });
}

pub(super) fn merge_phase_disjoint_dedup_done() {
    let restarts = PLAN_RESTARTS.with(std::cell::Cell::get);
    emit_merge_phase(MergePhase::PlanDisjointDedupDone { restarts });
}

pub(super) fn merge_phase_key_body() {
    let restarts = PLAN_RESTARTS.with(std::cell::Cell::get);
    emit_merge_phase(MergePhase::PlanKeyBody { restarts });
}

pub(super) fn merge_phase_key_body_done() {
    let restarts = PLAN_RESTARTS.with(std::cell::Cell::get);
    emit_merge_phase(MergePhase::PlanKeyBodyDone { restarts });
}

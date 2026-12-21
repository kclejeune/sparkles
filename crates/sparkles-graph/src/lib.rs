//! Whole-graph algorithms on a projection of a dataset (spec F14).
//!
//! The library works on dense `u32` node indexes and knows nothing of SPARQL. A
//! [`Graph`] holds compressed sparse rows built from edges, and each algorithm module
//! takes a graph, its parameters, a [`Par`] for parallel loops and a [`Control`] that
//! carries the cancel flag, the deadline and the memory budget.

// the reference implementations in the tests index several arrays by one counter
#![cfg_attr(test, allow(clippy::needless_range_loop))]

pub mod betweenness;
pub mod cache;
#[cfg(test)]
mod cancel_tests;
pub mod community;
pub mod components;
pub mod fastrp;
pub mod graph;
pub mod kcore;
pub mod labelprop;
#[doc(hidden)]
pub mod memory;
pub mod node2vec;
pub mod pagerank;
pub mod pool;
pub mod similarity;
pub mod traverse;
pub mod triangles;

pub use graph::{Aggregate, Csr, Graph, RawEdges};
pub use pool::Par;

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

/// Maximum embedding vector dimension supported by FastRP (matches `sparkles_core::vector::MAX_DIM`).
pub const MAX_VECTOR_DIM: usize = 16_384;

/// A memory-budget refusal reported by a graph algorithm or its workspace reservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryBudget {
    pub limit: u64,
    pub requested: u64,
    pub server_memory: bool,
}

/// Errors produced by graph algorithm validation, cancellation, deadlines, or memory caps.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("query cancelled")]
    Cancelled,
    #[error("query timed out")]
    Timeout,
    #[error("memory budget exceeded: requested {0:?}")]
    BudgetExceeded(MemoryBudget),
}

impl Error {
    #[cold]
    #[inline(never)]
    pub fn invalid(s: impl Into<String>) -> Self {
        Error::Invalid(s.into())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// External cancellation handle polled by [`Control::check`].
pub trait CancelCheck: Send + Sync {
    fn is_cancelled(&self) -> bool;
}

impl CancelCheck for AtomicBool {
    #[inline]
    fn is_cancelled(&self) -> bool {
        self.load(Ordering::Relaxed)
    }
}

struct CombinedCancel {
    flag: Arc<AtomicBool>,
    other: Arc<dyn CancelCheck>,
}

impl CancelCheck for CombinedCancel {
    #[inline]
    fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed) || self.other.is_cancelled()
    }
}

fn combine_cancel<C: CancelCheck + 'static>(
    flag: Arc<AtomicBool>,
    cancellation: Option<C>,
) -> Option<Arc<dyn CancelCheck>> {
    match cancellation {
        None => Some(flag),
        Some(other) => Some(Arc::new(CombinedCancel {
            flag,
            other: Arc::new(other),
        })),
    }
}

/// External service-memory accounting hook attached to a [`Control`] for query execution.
#[doc(hidden)]
pub trait MemoryHook: Send + Sync {
    fn reserve(&self, bytes: u64, local_used: &AtomicU64) -> Result<()>;
    fn require(&self, bytes: u64) -> Result<()>;
    fn release(&self, bytes: u64, local_used: &AtomicU64);
    fn peak(&self) -> u64;
    fn used(&self) -> u64;
    fn limit(&self) -> u64;
    fn on_drop(&self, local_used: &AtomicU64);
    fn start_frame(&self) -> Result<()>;
    fn as_any(&self) -> &(dyn Any + Send + Sync);
}

/// The cancel flag, the deadline and the memory budget of one algorithm call. Cheap to
/// clone, and shared by the worker threads of the call.
#[derive(Clone)]
pub struct Control {
    inner: Arc<Inner>,
}

struct Inner {
    cancel: Option<Arc<dyn CancelCheck>>,
    deadline: Option<Instant>,
    limit: u64,
    used: AtomicU64,
    peak: AtomicU64,
    query: Option<Arc<dyn MemoryHook>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(query) = &self.query {
            query.on_drop(&self.used);
        }
    }
}

/// A test-only observation of a native control check at its actual call site.
#[cfg(feature = "failpoints")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    Before,
    Passed,
    Cancelled,
    Timeout,
}

#[cfg(feature = "failpoints")]
pub type CheckObserver =
    Arc<dyn Fn(&'static str, u32, CheckOutcome, Option<Instant>) + Send + Sync>;

#[cfg(feature = "failpoints")]
thread_local! {
    static CHECK_OBSERVER: std::cell::RefCell<Option<CheckObserver>> = const { std::cell::RefCell::new(None) };
}

/// Install a native check observer on this thread only, for bounded control tests.
#[cfg(feature = "failpoints")]
pub fn set_check_observer(observer: Option<CheckObserver>) {
    CHECK_OBSERVER.with(|slot| *slot.borrow_mut() = observer);
}

#[cfg(feature = "failpoints")]
fn observe_check(
    at: &'static std::panic::Location<'static>,
    outcome: CheckOutcome,
    deadline: Option<Instant>,
) {
    let observer = CHECK_OBSERVER.with(|slot| slot.borrow().clone());
    if let Some(observer) = observer {
        observer(at.file(), at.line(), outcome, deadline);
    }
}

/// Bounded actual projection allocation/scan observations for regression tests only.
#[cfg(any(test, feature = "failpoints"))]
#[derive(Clone, Copy, Debug)]
pub enum ProjectionEvent {
    Allocation(&'static str, usize, u64, u64),
    Materialized(&'static str, usize),
}
#[cfg(any(test, feature = "failpoints"))]
type ProjectionObserver = Arc<dyn Fn(ProjectionEvent) + Send + Sync>;
#[cfg(any(test, feature = "failpoints"))]
thread_local! {
    static PROJECTION_OBSERVER: std::cell::RefCell<Option<ProjectionObserver>> = const { std::cell::RefCell::new(None) };
}
#[cfg(any(test, feature = "failpoints"))]
pub fn set_projection_observer(observer: Option<ProjectionObserver>) {
    PROJECTION_OBSERVER.with(|s| *s.borrow_mut() = observer);
}
#[cfg(any(test, feature = "failpoints"))]
#[doc(hidden)]
pub fn observe_projection(event: ProjectionEvent) {
    let f = PROJECTION_OBSERVER.with(|s| s.borrow().clone());
    if let Some(f) = f {
        f(event);
    }
}

impl Control {
    #[doc(hidden)]
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub fn observed_used(&self) -> u64 {
        self.inner
            .query
            .as_ref()
            .map_or_else(|| self.inner.used.load(Ordering::Relaxed), |q| q.used())
    }

    /// A call that stops when `cancel` is set or the deadline passes, and holds at most
    /// `mem_limit` bytes of estimated memory (`u64::MAX`: no limit).
    pub fn new(cancel: Arc<AtomicBool>, deadline: Option<Instant>, mem_limit: u64) -> Control {
        Control {
            inner: Arc::new(Inner {
                cancel: Some(cancel),
                deadline,
                limit: mem_limit,
                used: AtomicU64::new(0),
                peak: AtomicU64::new(0),
                query: None,
            }),
        }
    }

    /// A call stopped by a single unified [`CancelCheck`] handle or deadline, bounded by
    /// `mem_limit` bytes of estimated memory (`u64::MAX`: no limit).
    pub fn with_cancel<C: CancelCheck + 'static>(
        cancel: Option<C>,
        deadline: Option<Instant>,
        mem_limit: u64,
    ) -> Control {
        Control {
            inner: Arc::new(Inner {
                cancel: cancel.map(|c| Arc::new(c) as Arc<dyn CancelCheck>),
                deadline,
                limit: mem_limit,
                used: AtomicU64::new(0),
                peak: AtomicU64::new(0),
                query: None,
            }),
        }
    }

    /// [`new`](Self::new) that also stops when any flag of `cancellation` is set.
    pub fn with_cancellation<C: CancelCheck + 'static>(
        cancel: Arc<AtomicBool>,
        cancellation: Option<C>,
        deadline: Option<Instant>,
        mem_limit: u64,
    ) -> Control {
        Control {
            inner: Arc::new(Inner {
                cancel: combine_cancel(cancel, cancellation),
                deadline,
                limit: mem_limit,
                used: AtomicU64::new(0),
                peak: AtomicU64::new(0),
                query: None,
            }),
        }
    }

    #[doc(hidden)]
    pub fn with_memory_hook<C: CancelCheck + 'static>(
        cancel: Arc<AtomicBool>,
        cancellation: Option<C>,
        deadline: Option<Instant>,
        mem_limit: u64,
        hook: Arc<dyn MemoryHook>,
    ) -> Control {
        Control {
            inner: Arc::new(Inner {
                cancel: combine_cancel(cancel, cancellation),
                deadline,
                limit: mem_limit,
                used: AtomicU64::new(0),
                peak: AtomicU64::new(0),
                query: Some(hook),
            }),
        }
    }

    #[doc(hidden)]
    pub fn with_cancel_and_memory_hook<C: CancelCheck + 'static>(
        cancel: Option<C>,
        deadline: Option<Instant>,
        mem_limit: u64,
        hook: Arc<dyn MemoryHook>,
    ) -> Control {
        Control {
            inner: Arc::new(Inner {
                cancel: cancel.map(|c| Arc::new(c) as Arc<dyn CancelCheck>),
                deadline,
                limit: mem_limit,
                used: AtomicU64::new(0),
                peak: AtomicU64::new(0),
                query: Some(hook),
            }),
        }
    }

    #[doc(hidden)]
    pub fn memory_hook(&self) -> Option<&Arc<dyn MemoryHook>> {
        self.inner.query.as_ref()
    }

    #[doc(hidden)]
    pub fn local_used(&self) -> &AtomicU64 {
        &self.inner.used
    }

    #[doc(hidden)]
    pub fn new_frame(&self) -> Result<Self> {
        self.check()?;
        let query = self
            .inner
            .query
            .as_ref()
            .ok_or_else(|| Error::invalid("query frame needs a SERVICE owner"))?;
        query.start_frame()?;
        Ok(Self {
            inner: Arc::new(Inner {
                cancel: self.inner.cancel.clone(),
                deadline: self.inner.deadline,
                limit: query.limit(),
                used: AtomicU64::new(0),
                peak: AtomicU64::new(0),
                query: Some(query.clone()),
            }),
        })
    }

    /// A call without a deadline, cancel flag or memory limit.
    pub fn unlimited() -> Control {
        Control {
            inner: Arc::new(Inner {
                cancel: None,
                deadline: None,
                limit: u64::MAX,
                used: AtomicU64::new(0),
                peak: AtomicU64::new(0),
                query: None,
            }),
        }
    }

    /// Fail when the call is cancelled or past its deadline.
    #[inline]
    #[cfg_attr(feature = "failpoints", track_caller)]
    pub fn check(&self) -> Result<()> {
        #[cfg(feature = "failpoints")]
        let at = std::panic::Location::caller();
        #[cfg(feature = "failpoints")]
        observe_check(at, CheckOutcome::Before, self.inner.deadline);
        if self.inner.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            #[cfg(feature = "failpoints")]
            observe_check(at, CheckOutcome::Cancelled, self.inner.deadline);
            return Err(Error::Cancelled);
        }
        if let Some(d) = self.inner.deadline
            && Instant::now() >= d
        {
            #[cfg(feature = "failpoints")]
            observe_check(at, CheckOutcome::Timeout, self.inner.deadline);
            return Err(Error::Timeout);
        }
        #[cfg(feature = "failpoints")]
        observe_check(at, CheckOutcome::Passed, self.inner.deadline);
        Ok(())
    }

    /// Hold `bytes` more estimated memory. Fails, holding nothing more, when that would
    /// pass the limit. Call it before the allocation it accounts for.
    pub fn charge(&self, bytes: u64) -> Result<()> {
        let i = &self.inner;
        if let Some(query) = &i.query {
            return query.reserve(bytes, &i.used);
        }
        let prior = i
            .used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |u| {
                u.checked_add(bytes).filter(|n| *n <= i.limit)
            })
            .map_err(|u| {
                Error::BudgetExceeded(MemoryBudget {
                    limit: i.limit,
                    requested: u.saturating_add(bytes),
                    server_memory: false,
                })
            })?;
        i.peak.fetch_max(prior + bytes, Ordering::Relaxed);
        Ok(())
    }

    /// Fail when `bytes` more would pass the limit, without holding them.
    pub fn require(&self, bytes: u64) -> Result<()> {
        let i = &self.inner;
        if let Some(query) = &i.query {
            return query.require(bytes);
        }
        let used = i.used.load(Ordering::Relaxed);
        if used.checked_add(bytes).is_none_or(|n| n > i.limit) {
            return Err(Error::BudgetExceeded(MemoryBudget {
                limit: i.limit,
                requested: used.saturating_add(bytes),
                server_memory: false,
            }));
        }
        Ok(())
    }

    /// Give back `bytes` of the memory charged.
    pub fn release(&self, bytes: u64) {
        if let Some(query) = &self.inner.query {
            query.release(bytes, &self.inner.used);
            return;
        }
        let _ = self
            .inner
            .used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |u| {
                Some(u.saturating_sub(bytes))
            });
    }

    /// The most estimated memory the call held at once.
    pub fn peak(&self) -> u64 {
        self.inner
            .query
            .as_ref()
            .map_or_else(|| self.inner.peak.load(Ordering::Relaxed), |q| q.peak())
    }

    /// The memory the call may still charge.
    pub fn remaining(&self) -> u64 {
        self.inner.query.as_ref().map_or_else(
            || {
                self.inner
                    .limit
                    .saturating_sub(self.inner.used.load(Ordering::Relaxed))
            },
            |q| q.limit().saturating_sub(q.used()),
        )
    }
}

/// A small seeded generator (splitmix64), so that a seed gives the same numbers in every
/// build of the library.
#[derive(Clone, Debug)]
pub(crate) struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    /// A generator for one item (a node, a walk) of a run, whatever order items run in.
    pub fn for_item(seed: u64, item: u64) -> Rng {
        let mut r = Rng::new(seed.wrapping_add(item.wrapping_mul(0xD1B5_4A32_D192_ED03)));
        r.next_u64();
        r
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `[0, 1)`.
    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// A number in `0..n` (`n` above zero).
    #[inline]
    pub fn below(&mut self, n: usize) -> usize {
        ((self.next_u64() as u128 * n as u128) >> 64) as usize
    }
}

/// An error for a parameter or an input of an algorithm.
pub(crate) fn bad(algo: &str, m: impl std::fmt::Display) -> Error {
    Error::invalid(format!("algo:{algo}: {m}"))
}

/// The statistics of a run, as the entries of the summary literal.
pub type Stats = serde_json::Map<String, serde_json::Value>;

/// How often a loop over nodes checks the cancel flag and the deadline.
#[doc(hidden)]
pub const CHECK_EVERY: usize = 1 << 16;

/// The work of one block of a parallel loop over `n` nodes.
pub(crate) const BLOCK: usize = 4096;

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;

    /// A graph of `n` nodes with directed edges.
    pub fn digraph(n: u32, edges: &[(u32, u32)]) -> Graph {
        let raw = RawEdges {
            nodes: (0..n as u64).collect(),
            src: edges.iter().map(|e| e.0 as u64).collect(),
            dst: edges.iter().map(|e| e.1 as u64).collect(),
            w: None,
            symmetric: false,
        };
        Graph::build(raw, Aggregate::None, &Par::single(), &Control::unlimited()).unwrap()
    }

    /// A graph of `n` nodes that reads each edge both ways.
    pub fn ugraph(n: u32, edges: &[(u32, u32)]) -> Graph {
        let mut src = Vec::new();
        let mut dst = Vec::new();
        for &(a, b) in edges {
            src.push(a as u64);
            dst.push(b as u64);
            if a != b {
                src.push(b as u64);
                dst.push(a as u64);
            }
        }
        let raw = RawEdges {
            nodes: (0..n as u64).collect(),
            src,
            dst,
            w: None,
            symmetric: true,
        };
        Graph::build(raw, Aggregate::None, &Par::single(), &Control::unlimited()).unwrap()
    }

    /// Zachary's karate club (78 edges).
    pub fn karate() -> Vec<(u32, u32)> {
        let rows: [(u32, &[u32]); 26] = [
            (0, &[1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 17, 19, 21, 31]),
            (1, &[2, 3, 7, 13, 17, 19, 21, 30]),
            (2, &[3, 7, 8, 9, 13, 27, 28, 32]),
            (3, &[7, 12, 13]),
            (4, &[6, 10]),
            (5, &[6, 10, 16]),
            (6, &[16]),
            (8, &[30, 32, 33]),
            (9, &[33]),
            (13, &[33]),
            (14, &[32, 33]),
            (15, &[32, 33]),
            (18, &[32, 33]),
            (19, &[33]),
            (20, &[32, 33]),
            (22, &[32, 33]),
            (23, &[25, 27, 29, 32, 33]),
            (24, &[25, 27, 31]),
            (25, &[31]),
            (26, &[29, 33]),
            (27, &[33]),
            (28, &[31, 33]),
            (29, &[32, 33]),
            (30, &[32, 33]),
            (31, &[32, 33]),
            (32, &[33]),
        ];
        let mut e = Vec::new();
        for (a, bs) in rows {
            for &b in bs {
                e.push((a, b));
            }
        }
        e
    }

    #[test]
    fn unified_control_cancellation_handles_flag_and_trait() {
        struct Custom(Arc<AtomicBool>);
        impl CancelCheck for Custom {
            fn is_cancelled(&self) -> bool {
                self.0.load(Ordering::Relaxed)
            }
        }

        assert!(Control::unlimited().check().is_ok());

        let custom_flag = Arc::new(AtomicBool::new(false));
        let ctl = Control::with_cancel(Some(Custom(custom_flag.clone())), None, u64::MAX);
        assert!(ctl.check().is_ok());
        custom_flag.store(true, Ordering::Relaxed);
        assert!(matches!(ctl.check(), Err(Error::Cancelled)));

        let raw = Arc::new(AtomicBool::new(false));
        let other = Arc::new(AtomicBool::new(false));
        let combined =
            Control::with_cancellation(raw.clone(), Some(Custom(other.clone())), None, u64::MAX);
        assert!(combined.check().is_ok());
        other.store(true, Ordering::Relaxed);
        assert!(matches!(combined.check(), Err(Error::Cancelled)));

        let raw2 = Arc::new(AtomicBool::new(true));
        let other2 = Arc::new(AtomicBool::new(false));
        let combined2 = Control::with_cancellation(raw2, Some(Custom(other2)), None, u64::MAX);
        assert!(matches!(combined2.check(), Err(Error::Cancelled)));
    }
}

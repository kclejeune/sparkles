//! Whole-graph algorithms backed by `sparkles-graph`, preserving the `sparkles_core::Result`
//! signatures, concrete cancellation handles, dataset projection catalog (`catalog`), and
//! query-memory adapter.

pub mod catalog;

pub use graph::{Aggregate, Csr, Graph, RawEdges};
pub use pool::Par;
#[cfg(test)]
pub(crate) use sparkles_graph::CHECK_EVERY;
pub use sparkles_graph::Stats;

#[cfg(feature = "failpoints")]
pub use sparkles_graph::{CheckObserver, CheckOutcome, set_check_observer};
#[cfg(any(test, feature = "failpoints"))]
pub use sparkles_graph::{ProjectionEvent, observe_projection, set_projection_observer};

use crate::error::{Budget, BudgetKind, Error, Result};
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

pub(crate) struct ServiceMemory {
    pub(crate) ledger: Arc<crate::sparql::query_memory::QueryMemoryLedger>,
    pub(crate) owner: Arc<crate::sparql::query_memory::MemoryOwner>,
    pub(crate) query_limit: u64,
    pub(crate) limit: u64,
    pub(crate) used: AtomicU64,
    pub(crate) peak: AtomicU64,
    pub(crate) frames: AtomicUsize,
    pub(crate) closed: AtomicBool,
}

fn to_algo_error(e: Error) -> sparkles_graph::Error {
    match e {
        Error::Cancelled => sparkles_graph::Error::Cancelled,
        Error::Timeout => sparkles_graph::Error::Timeout,
        Error::BudgetExceeded(Budget {
            kind,
            limit,
            requested,
        }) => sparkles_graph::Error::BudgetExceeded(sparkles_graph::MemoryBudget {
            limit,
            requested,
            server_memory: kind == BudgetKind::ServerMemory,
        }),
        other => sparkles_graph::Error::Invalid(other.to_string()),
    }
}

struct ServiceMemoryHandle(Arc<ServiceMemory>);

impl sparkles_graph::MemoryHook for ServiceMemoryHandle {
    fn reserve(&self, bytes: u64, local_used: &AtomicU64) -> sparkles_graph::Result<()> {
        self.0
            .ledger
            .reserve_service(&self.0, bytes, Some(local_used))
            .map_err(to_algo_error)
    }

    fn require(&self, bytes: u64) -> sparkles_graph::Result<()> {
        self.0
            .ledger
            .require_service(&self.0, bytes)
            .map_err(to_algo_error)
    }

    fn release(&self, bytes: u64, local_used: &AtomicU64) {
        self.0
            .ledger
            .release_service(&self.0, bytes, Some(local_used));
    }

    fn peak(&self) -> u64 {
        self.0.peak.load(Ordering::Relaxed)
    }

    fn used(&self) -> u64 {
        self.0.used.load(Ordering::Relaxed)
    }

    fn limit(&self) -> u64 {
        self.0.limit
    }

    fn on_drop(&self, local_used: &AtomicU64) {
        // Plain Vec outputs and immutable projection data do not retain Control.
        // The call's residual ownership ends only after its other owners drop.
        self.0.ledger.release_service(
            &self.0,
            local_used.load(Ordering::Relaxed),
            Some(local_used),
        );
        self.0.ledger.end_service_frame(&self.0);
    }

    fn start_frame(&self) -> sparkles_graph::Result<()> {
        self.0
            .ledger
            .start_service_frame(&self.0)
            .map_err(to_algo_error)
    }

    fn as_any(&self) -> &(dyn Any + Send + Sync) {
        self
    }
}

/// The cancel flag, the deadline and the memory budget of one algorithm call. Cheap to
/// clone, and shared by the worker threads of the call.
#[derive(Clone)]
pub struct Control(sparkles_graph::Control);

impl Control {
    #[inline]
    pub(crate) fn as_inner(&self) -> &sparkles_graph::Control {
        &self.0
    }

    /// A call that stops when `cancel` is set or the deadline passes, and holds at most
    /// `mem_limit` bytes of estimated memory (`u64::MAX`: no limit).
    pub fn new(cancel: Arc<AtomicBool>, deadline: Option<Instant>, mem_limit: u64) -> Control {
        Control(sparkles_graph::Control::new(cancel, deadline, mem_limit))
    }

    /// [`new`](Self::new) that also stops when any flag of `cancellation` is set.
    pub fn with_cancellation(
        cancel: Arc<AtomicBool>,
        cancellation: Option<crate::task::Cancellation>,
        deadline: Option<Instant>,
        mem_limit: u64,
    ) -> Control {
        Control(sparkles_graph::Control::with_cancellation(
            cancel,
            cancellation,
            deadline,
            mem_limit,
        ))
    }

    /// A call without a deadline, cancel flag or memory limit.
    pub fn unlimited() -> Control {
        Control(sparkles_graph::Control::unlimited())
    }

    /// Fail when the call is cancelled or past its deadline.
    #[inline]
    #[cfg_attr(feature = "failpoints", track_caller)]
    pub fn check(&self) -> Result<()> {
        Ok(self.0.check()?)
    }

    /// Hold `bytes` more estimated memory. Fails, holding nothing more, when that would
    /// pass the limit. Call it before the allocation it accounts for.
    pub fn charge(&self, bytes: u64) -> Result<()> {
        Ok(self.0.charge(bytes)?)
    }

    /// Fail when `bytes` more would pass the limit, without holding them.
    pub fn require(&self, bytes: u64) -> Result<()> {
        Ok(self.0.require(bytes)?)
    }

    /// Give back `bytes` of the memory charged.
    pub fn release(&self, bytes: u64) {
        self.0.release(bytes);
    }

    /// The most estimated memory the call held at once.
    pub fn peak(&self) -> u64 {
        self.0.peak()
    }

    /// The memory the call may still charge.
    pub fn remaining(&self) -> u64 {
        self.0.remaining()
    }

    pub(crate) fn for_query(ctx: &crate::sparql::Ctx, limit: u64) -> Result<Self> {
        let ledger = ctx.memory().clone();
        let owner = ledger.owner(ctx.grant())?;
        ledger.start_call();
        let service = Arc::new(ServiceMemory {
            ledger,
            owner,
            query_limit: ctx.mem_limit,
            limit,
            used: AtomicU64::new(0),
            peak: AtomicU64::new(0),
            frames: AtomicUsize::new(1),
            closed: AtomicBool::new(false),
        });
        Ok(Control(sparkles_graph::Control::with_memory_hook(
            ctx.cancel.clone(),
            ctx.cancellation.clone(),
            ctx.current_deadline(),
            limit,
            Arc::new(ServiceMemoryHandle(service)),
        )))
    }

    pub(crate) fn query_frame(&self) -> Result<Self> {
        Ok(Control(self.0.new_frame()?))
    }

    pub(crate) fn output_lease(
        &self,
        bytes: u64,
    ) -> Result<Option<crate::sparql::query_memory::QueryMemoryLease>> {
        let Some(hook) = self.0.memory_hook() else {
            return Ok(None);
        };
        let wrapper = hook
            .as_any()
            .downcast_ref::<ServiceMemoryHandle>()
            .ok_or_else(|| Error::invalid("unexpected algo memory hook"))?;
        wrapper
            .0
            .ledger
            .transfer_native(&wrapper.0, bytes, self.0.local_used())
            .map(Some)
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub(crate) fn observed_used(&self) -> u64 {
        self.0.observed_used()
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn same(&self, other: &Self) -> bool {
        self.0.same(&other.0)
    }
}

pub mod pool {
    use super::Control;
    use crate::error::Result;

    pub use sparkles_graph::pool::{
        capacity, configure, max_exact_betweenness, max_per_call, set_exact_betweenness_max,
    };
    #[cfg(test)]
    pub(crate) use sparkles_graph::pool::{notify_freed, set_wait_observer, slots_in_use};

    /// The threads of one call. The threads go back to the process when it drops.
    pub struct Par(sparkles_graph::Par);

    impl Par {
        #[inline]
        pub(crate) fn as_inner(&self) -> &sparkles_graph::Par {
            &self.0
        }

        /// One thread outside process admission, which runs every loop in the caller.
        pub fn single() -> Par {
            Par(sparkles_graph::Par::single())
        }

        /// A call with exactly `n` threads, outside the process-wide count (tests, benches).
        pub fn with_threads(n: usize) -> Par {
            Par(sparkles_graph::Par::with_threads(n))
        }

        /// Take `requested` threads (0: the call limit), capped by the call limit and the
        /// process capacity, waiting while they are in use.
        pub fn acquire(requested: usize, ctl: &Control) -> Result<Par> {
            Ok(Par(sparkles_graph::Par::acquire(
                requested,
                ctl.as_inner(),
            )?))
        }

        /// The threads of this call.
        pub fn threads(&self) -> usize {
            self.0.threads()
        }

        /// Run `f(lo, hi)` for each block of `block` indexes of `0..n`, on the call's
        /// threads, and return the results in block order. Fails with the first error.
        pub fn blocks<T: Send>(
            &self,
            n: usize,
            block: usize,
            f: impl Fn(usize, usize) -> Result<T> + Sync + Send,
        ) -> Result<Vec<T>> {
            self.0.try_blocks(n, block, f)
        }

        /// Sort `data`; equal elements are indistinguishable to the caller.
        pub fn sort<T: Ord + Send>(&self, data: &mut [T]) {
            self.0.sort(data);
        }

        /// Run `f(lo, chunk)` on disjoint chunks of `data` of `block` elements, `lo` being
        /// the index of the chunk's first element.
        pub fn chunks_mut<T: Send>(
            &self,
            data: &mut [T],
            block: usize,
            f: impl Fn(usize, &mut [T]) -> Result<()> + Sync + Send,
        ) -> Result<()> {
            self.0.try_chunks_mut(data, block, f)
        }
    }
}

pub mod graph {
    use super::{Control, Par, memory};
    use crate::error::Result;

    pub use sparkles_graph::graph::{Aggregate, Csr, Incoming, RawEdges};

    /// A projection: the nodes and the rows of their out-edges, with the in-edges built when
    /// an algorithm asks for them.
    #[derive(Debug)]
    pub struct Graph {
        /// the store ids of the nodes, in index order
        pub ids: Vec<u64>,
        pub out: Csr,
        /// every edge is present in both directions
        pub symmetric: bool,
        inn: sparkles_graph::graph::IncomingCache,
    }

    impl Graph {
        #[inline]
        pub(crate) fn as_view(&self) -> sparkles_graph::graph::GraphView<'_> {
            sparkles_graph::graph::GraphView::new(&self.ids, &self.out, self.symmetric, &self.inn)
        }

        #[inline]
        fn from_inner(inner: sparkles_graph::Graph) -> Self {
            let (ids, out, symmetric, inn) = inner.into_parts();
            Self {
                ids,
                out,
                symmetric,
                inn,
            }
        }

        #[inline]
        pub fn n(&self) -> usize {
            self.ids.len()
        }

        #[inline]
        pub fn m(&self) -> usize {
            self.out.nnz()
        }

        #[inline]
        pub fn weighted(&self) -> bool {
            self.out.w.is_some()
        }

        pub fn inn(&self, ctl: &Control) -> Result<Incoming<'_>> {
            Ok(self.as_view().inn(ctl.as_inner())?)
        }

        pub fn bytes(&self) -> u64 {
            self.as_view().bytes()
        }

        pub fn estimate(n: u64, m: u64, weighted: bool) -> u64 {
            sparkles_graph::Graph::estimate(n, m, weighted)
        }

        pub fn build(raw: RawEdges, agg: Aggregate, par: &Par, ctl: &Control) -> Result<Graph> {
            Ok(Self::from_inner(sparkles_graph::Graph::build(
                raw,
                agg,
                par.as_inner(),
                ctl.as_inner(),
            )?))
        }

        pub(crate) fn build_owned(
            raw: OwnedRawEdges,
            agg: Aggregate,
            par: &Par,
            ctl: &Control,
        ) -> Result<Graph> {
            let owned = sparkles_graph::graph::OwnedRawEdges {
                nodes: raw.nodes.into_inner(),
                src: raw.src.into_inner(),
                dst: raw.dst.into_inner(),
                w: raw.w.map(memory::Buffer::into_inner),
                symmetric: raw.symmetric,
            };
            Ok(Self::from_inner(sparkles_graph::Graph::build_owned(
                owned,
                agg,
                par.as_inner(),
                ctl.as_inner(),
            )?))
        }

        pub fn simple(&self, ctl: &Control) -> Result<Csr> {
            Ok(self.as_view().simple(ctl.as_inner())?)
        }

        pub fn weighted_sym(&self, ctl: &Control) -> Result<Csr> {
            Ok(self.as_view().weighted_sym(ctl.as_inner())?)
        }

        pub(crate) fn base_bytes(&self) -> Result<u64> {
            Ok(self.as_view().base_bytes(self.ids.capacity())?)
        }

        pub(crate) fn cache_bytes(&self) -> Result<u64> {
            Ok(self.as_view().cache_bytes(self.ids.capacity())?)
        }
    }

    pub(crate) struct OwnedRawEdges {
        pub(crate) nodes: memory::Buffer<u64>,
        pub(crate) src: memory::Buffer<u64>,
        pub(crate) dst: memory::Buffer<u64>,
        pub(crate) w: Option<memory::Buffer<f32>>,
        pub(crate) symmetric: bool,
    }
}

pub mod cache {
    use super::Graph;
    use std::sync::Arc;

    pub use sparkles_graph::cache::{clear, set_limit, stats};

    /// The cached projection under `key`.
    pub fn get(key: &str) -> Option<Arc<Graph>> {
        sparkles_graph::cache::get_owner::<Graph>(key)
    }

    /// Keep `graph` under `key`, evicting the least recently used projections to make room.
    pub fn put(key: String, graph: Arc<Graph>) {
        let Ok(bytes) = graph.cache_bytes() else {
            return;
        };
        sparkles_graph::cache::put_owner(key, bytes, graph);
    }

    /// The value of type `T` cached under `key`.
    pub(crate) fn get_owner<T: Send + Sync + 'static>(key: &str) -> Option<Arc<T>> {
        sparkles_graph::cache::get_owner::<T>(key)
    }

    /// Keep `owner`, of `bytes`, under `key`, and say whether the cache admitted it. A
    /// value it does not admit is dropped.
    pub(crate) fn put_owner<T: Send + Sync + 'static>(
        key: String,
        bytes: u64,
        owner: Arc<T>,
    ) -> bool {
        sparkles_graph::cache::put_owner(key, bytes, owner)
    }
}

pub mod betweenness {
    use super::{Control, Graph, Par};
    use crate::error::Result;

    pub use sparkles_graph::betweenness::Params;

    pub fn run(g: &Graph, p: &Params, par: &Par, ctl: &Control) -> Result<Vec<f64>> {
        Ok(sparkles_graph::betweenness::run_view(
            g.as_view(),
            p,
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }
}

pub mod community {
    use super::{Control, Graph};
    use crate::error::Result;

    pub use sparkles_graph::community::{Output, Params};

    pub fn run(g: &Graph, p: &Params, ctl: &Control) -> Result<Output> {
        Ok(sparkles_graph::community::run_view(
            g.as_view(),
            p,
            ctl.as_inner(),
        )?)
    }
}

pub mod components {
    use super::{Control, Graph, Par};
    use crate::error::Result;

    pub use sparkles_graph::components::Components;

    pub fn wcc(g: &Graph, par: &Par, ctl: &Control) -> Result<Components> {
        Ok(sparkles_graph::components::wcc_view(
            g.as_view(),
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }

    pub fn scc(g: &Graph, ctl: &Control) -> Result<Components> {
        Ok(sparkles_graph::components::scc_view(
            g.as_view(),
            ctl.as_inner(),
        )?)
    }
}

pub mod fastrp {
    use super::{Control, Graph, Par};
    use crate::error::Result;

    pub use sparkles_graph::fastrp::Params;

    pub fn run(g: &Graph, p: &Params, par: &Par, ctl: &Control) -> Result<Vec<f32>> {
        Ok(sparkles_graph::fastrp::run_view(
            g.as_view(),
            p,
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }
}

pub mod kcore {
    use super::{Control, Graph};
    use crate::error::Result;

    pub fn run(g: &Graph, ctl: &Control) -> Result<Vec<u32>> {
        Ok(sparkles_graph::kcore::run_view(
            g.as_view(),
            ctl.as_inner(),
        )?)
    }
}

pub mod labelprop {
    use super::{Control, Graph, Par};
    use crate::error::Result;

    pub use sparkles_graph::labelprop::Output;

    pub fn run(g: &Graph, max_iterations: u32, par: &Par, ctl: &Control) -> Result<Output> {
        Ok(sparkles_graph::labelprop::run_view(
            g.as_view(),
            max_iterations,
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }
}

pub mod node2vec {
    use super::{Control, Graph, Par};
    use crate::error::Result;

    pub use sparkles_graph::node2vec::Params;

    pub fn run(g: &Graph, p: &Params, ctl: &Control) -> Result<Vec<f32>> {
        Ok(sparkles_graph::node2vec::run_view(
            g.as_view(),
            p,
            ctl.as_inner(),
        )?)
    }

    pub fn run_parallel(g: &Graph, p: &Params, par: &Par, ctl: &Control) -> Result<Vec<f32>> {
        Ok(sparkles_graph::node2vec::run_view_parallel(
            g.as_view(),
            p,
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }
}

pub mod pagerank {
    use super::{Control, Graph, Par};
    use crate::error::Result;

    pub use sparkles_graph::pagerank::{Output, Params};

    pub fn run(g: &Graph, p: &Params, par: &Par, ctl: &Control) -> Result<Output> {
        Ok(sparkles_graph::pagerank::run_view(
            g.as_view(),
            p,
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }
}

pub mod similarity {
    use super::{Control, Graph, Par};
    use crate::error::Result;

    pub use sparkles_graph::similarity::{Metric, Params};

    pub fn run(g: &Graph, p: &Params, par: &Par, ctl: &Control) -> Result<Vec<(u32, u32, f64)>> {
        Ok(sparkles_graph::similarity::run_view(
            g.as_view(),
            p,
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }
}

pub mod traverse {
    use super::{Control, Graph, Par};
    use crate::error::Result;

    pub use sparkles_graph::traverse::UNREACHED;

    pub fn bfs(g: &Graph, sources: &[u32], par: &Par, ctl: &Control) -> Result<Vec<u32>> {
        Ok(sparkles_graph::traverse::bfs_view(
            g.as_view(),
            sources,
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }

    pub fn sssp(g: &Graph, sources: &[u32], par: &Par, ctl: &Control) -> Result<Vec<f64>> {
        Ok(sparkles_graph::traverse::sssp_view(
            g.as_view(),
            sources,
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }
}

pub mod triangles {
    use super::{Control, Graph, Par};
    use crate::error::Result;

    pub use sparkles_graph::triangles::{Clustering, WideClustering};

    pub fn clustering_u64(g: &Graph, par: &Par, ctl: &Control) -> Result<WideClustering> {
        Ok(sparkles_graph::triangles::clustering_u64_view(
            g.as_view(),
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }

    /// The number of triangles at each node, including counts above u32::MAX.
    pub fn count_u64(g: &Graph, par: &Par, ctl: &Control) -> Result<Vec<u64>> {
        Ok(sparkles_graph::triangles::count_u64_view(
            g.as_view(),
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }

    pub fn count(g: &Graph, par: &Par, ctl: &Control) -> Result<Vec<u32>> {
        Ok(sparkles_graph::triangles::count_view(
            g.as_view(),
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }

    pub fn clustering(g: &Graph, par: &Par, ctl: &Control) -> Result<Clustering> {
        Ok(sparkles_graph::triangles::clustering_view(
            g.as_view(),
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }

    pub fn clustering_graphalytics(g: &Graph, par: &Par, ctl: &Control) -> Result<Vec<f64>> {
        Ok(sparkles_graph::triangles::clustering_graphalytics_view(
            g.as_view(),
            par.as_inner(),
            ctl.as_inner(),
        )?)
    }
}

pub(crate) mod memory {
    use super::Control;
    use crate::error::Result;
    use std::ops::{Deref, DerefMut};

    #[cfg(any(test, feature = "failpoints"))]
    #[allow(unused_imports)]
    pub use sparkles_graph::memory::probe;

    pub fn bytes<T>(capacity: usize) -> Result<u64> {
        Ok(sparkles_graph::memory::bytes::<T>(capacity)?)
    }

    pub fn sum(parts: &[u64]) -> Result<u64> {
        Ok(sparkles_graph::memory::sum(parts)?)
    }

    pub fn allocate<T>(name: &'static str, capacity: usize, ctl: &Control) -> Result<Vec<T>> {
        Ok(sparkles_graph::memory::allocate(
            name,
            capacity,
            ctl.as_inner(),
        )?)
    }

    pub struct Reservation(sparkles_graph::memory::Reservation);

    impl Reservation {
        pub fn new(ctl: &Control, bytes: u64) -> Result<Self> {
            Ok(Self(sparkles_graph::memory::Reservation::new(
                ctl.as_inner(),
                bytes,
            )?))
        }

        pub fn grow_to(&mut self, bytes: u64) -> Result<()> {
            Ok(self.0.grow_to(bytes)?)
        }

        #[allow(dead_code)]
        pub fn set(&mut self, bytes: u64) -> Result<()> {
            Ok(self.0.set(bytes)?)
        }

        pub fn belongs_to(&self, ctl: &Control) -> bool {
            self.0.belongs_to(ctl.as_inner())
        }
    }

    pub struct Buffer<T>(sparkles_graph::memory::Buffer<T>);

    impl<T> Buffer<T> {
        pub(super) fn into_inner(self) -> sparkles_graph::memory::Buffer<T> {
            self.0
        }

        pub fn new(name: &'static str, capacity: usize, ctl: &Control) -> Result<Self> {
            Ok(Self(sparkles_graph::memory::Buffer::new(
                name,
                capacity,
                ctl.as_inner(),
            )?))
        }

        #[allow(dead_code)]
        pub fn adopt(values: Vec<T>, ctl: &Control) -> Result<Self> {
            Ok(Self(sparkles_graph::memory::Buffer::adopt(
                values,
                ctl.as_inner(),
            )?))
        }

        pub fn capacity(&self) -> usize {
            self.0.capacity()
        }

        #[allow(dead_code)]
        pub fn truncate(&mut self, len: usize) {
            self.0.truncate(len);
        }

        pub fn dedup(&mut self, ctl: &Control) -> Result<()>
        where
            T: PartialEq,
        {
            Ok(self.0.dedup(ctl.as_inner())?)
        }

        pub fn reserve(&mut self, name: &'static str, need: usize, ctl: &Control) -> Result<()> {
            Ok(self.0.reserve(name, need, ctl.as_inner())?)
        }

        pub fn extend(&mut self, values: &[T]) -> Result<()>
        where
            T: Copy,
        {
            Ok(self.0.extend(values)?)
        }

        #[allow(dead_code)]
        pub fn clear(&mut self) {
            self.0.clear();
        }

        #[allow(dead_code)]
        pub fn drain(&mut self) -> std::vec::Drain<'_, T> {
            self.0.drain()
        }

        #[inline]
        pub fn push(&mut self, value: T) -> Result<()> {
            Ok(self.0.push(value)?)
        }

        pub fn filled(name: &'static str, capacity: usize, value: T, ctl: &Control) -> Result<Self>
        where
            T: Copy,
        {
            Ok(Self(sparkles_graph::memory::Buffer::filled(
                name,
                capacity,
                value,
                ctl.as_inner(),
            )?))
        }

        #[allow(dead_code)]
        pub fn into_output(self) -> Vec<T> {
            self.0.into_output()
        }
    }

    impl<T> Deref for Buffer<T> {
        type Target = [T];

        #[inline]
        fn deref(&self) -> &[T] {
            &self.0
        }
    }

    impl<T> DerefMut for Buffer<T> {
        #[inline]
        fn deref_mut(&mut self) -> &mut [T] {
            &mut self.0
        }
    }

    pub struct Work<'a>(sparkles_graph::memory::Work<'a>);

    impl<'a> Work<'a> {
        pub fn new(ctl: &'a Control) -> Result<Self> {
            Ok(Self(sparkles_graph::memory::Work::new(ctl.as_inner())?))
        }

        #[inline(always)]
        pub fn tick(&mut self, phase: &'static str) -> Result<()> {
            Ok(self.0.tick(phase)?)
        }

        #[inline(always)]
        #[allow(dead_code)]
        pub fn tick_n(&mut self, units: usize, phase: &'static str) -> Result<()> {
            Ok(self.0.tick_n(units, phase)?)
        }
    }
}

#[cfg(test)]
mod service_pool_admission_tests {
    use super::*;
    use crate::io::{RdfFormat, Source};
    use crate::sparql::{QueryOptions, query};
    use crate::store::{Store, StoreOptions};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[derive(Debug)]
    enum Event {
        Waiting,
        Returned(Result<usize>),
    }

    #[test]
    fn service_single_thread_waits_for_process_admission() {
        const CHILD: &str = "SPARKLES_ALGO_SERVICE_POOL_TEST_CASE";
        const CASE: &str = "service_single_thread_waits_for_process_admission";
        if std::env::var(CHILD).ok().as_deref() != Some(CASE) {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!("algo::service_pool_admission_tests::{CASE}"),
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(CHILD, CASE)
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(25);
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    assert!(status.success(), "isolated {CASE} returned {status}");
                    return;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("isolated {CASE} exceeded its process deadline");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        pool::configure(1, 1);
        let owner = Par::acquire(1, &Control::unlimited()).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let observation = tx.clone();
            let mut sent = false;
            pool::set_wait_observer(Some(Box::new(move || {
                if !sent {
                    observation.send(Event::Waiting).unwrap();
                    sent = true;
                }
            })));
            let store = Store::in_memory(StoreOptions::default());
            store
                .load(&[Source::from_bytes(
                    b"<urn:a> <urn:p> <urn:b> .".to_vec(),
                    RdfFormat::NTriples,
                    None,
                )])
                .unwrap();
            let result = query(
                store.snapshot(),
                "PREFIX algo: <urn:x-sparkles:algo#> SELECT ?n ?c WHERE { SERVICE algo:wcc { [] algo:concurrency 1 ; algo:node ?n ; algo:component ?c } }",
                &QueryOptions {
                    cancel: Some(flag),
                    ..Default::default()
                },
            )
            .map(|r| r.test_application_rows().len());
            pool::set_wait_observer(None);
            tx.send(Event::Returned(result)).unwrap();
        });
        let first = rx.recv_timeout(Duration::from_secs(5));
        let observed_wait = matches!(first, Ok(Event::Waiting));
        cancel.store(true, Ordering::Relaxed);
        pool::notify_freed();
        let result = match first {
            Ok(Event::Returned(result)) => Some(result),
            _ => match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Event::Returned(result)) => Some(result),
                _ => None,
            },
        };
        let reserved_before_release = pool::slots_in_use();
        drop(owner);
        pool::notify_freed();
        handle.join().unwrap();
        assert!(
            observed_wait,
            "service want1 bypassed occupied process slots"
        );
        assert_eq!(reserved_before_release, 1);
        assert!(matches!(result, Some(Err(Error::Cancelled))), "{result:?}");
        assert_eq!(pool::slots_in_use(), 0);
    }
}

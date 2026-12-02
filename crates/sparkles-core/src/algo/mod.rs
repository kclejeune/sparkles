//! Whole-graph algorithms re-exported from `sparkles-graph`, plus the dataset projection
//! catalog (`catalog`) and query-memory adapter (`QueryControlExt`).

pub mod catalog;

pub use sparkles_graph::{
    Aggregate, CHECK_EVERY, Control, Csr, Error as AlgoError, Graph, Par, RawEdges, Stats,
    betweenness, cache, community, components, fastrp, graph, kcore, labelprop, memory, node2vec,
    pagerank, pool, similarity, traverse, triangles,
};

#[cfg(feature = "failpoints")]
pub use sparkles_graph::{CheckObserver, CheckOutcome, set_check_observer};
#[cfg(any(test, feature = "failpoints"))]
pub use sparkles_graph::{ProjectionEvent, observe_projection, set_projection_observer};

use crate::error::{Budget, BudgetKind, Error, Result};
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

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

pub(crate) trait QueryControlExt: Sized {
    fn for_query(ctx: &crate::sparql::Ctx, limit: u64) -> Result<Self>;
    fn query_frame(&self) -> Result<Self>;
    fn output_lease(
        &self,
        bytes: u64,
    ) -> Result<Option<crate::sparql::query_memory::QueryMemoryLease>>;
}

impl QueryControlExt for Control {
    fn for_query(ctx: &crate::sparql::Ctx, limit: u64) -> Result<Self> {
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
        Ok(Control::with_memory_hook(
            ctx.cancel.clone(),
            ctx.cancellation.clone(),
            ctx.current_deadline(),
            limit,
            Arc::new(ServiceMemoryHandle(service)),
        ))
    }

    fn query_frame(&self) -> Result<Self> {
        Ok(self.new_frame()?)
    }

    fn output_lease(
        &self,
        bytes: u64,
    ) -> Result<Option<crate::sparql::query_memory::QueryMemoryLease>> {
        let Some(hook) = self.memory_hook() else {
            return Ok(None);
        };
        let wrapper = hook
            .as_any()
            .downcast_ref::<ServiceMemoryHandle>()
            .ok_or_else(|| Error::invalid("unexpected algo memory hook"))?;
        wrapper
            .0
            .ledger
            .transfer_native(&wrapper.0, bytes, self.local_used())
            .map(Some)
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

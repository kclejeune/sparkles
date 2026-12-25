//! Live progress of one query, which a server reads for its list of running queries
//! while the query runs.
//!
//! The thread that drives the query stores its counters at boundaries the executor
//! already has: the resource check of [`Ctx::check`](super::ctx::Ctx::check), a pull of
//! a sort or grouping operator and the end of an output batch. Nothing is stored per
//! row, and a query without telemetry tests one `Option` at each boundary. A resource
//! check stores the memory only when it moved by [`MEMORY_STEP`] or more since the last
//! store, while the start of execution and the end of a batch store it exactly. An eager
//! execution or a collected cursor has one batch, its whole result, and reports it once
//! nothing can fail any more. Every value is an independent relaxed
//! atomic, so a reader may see a count from one boundary beside a phase from the next.
//! No value refers to the query's text or its bindings.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

/// The change in a query's memory below which a resource check stores nothing.
const MEMORY_STEP: u64 = 64 << 10;

/// What a running query is doing, as coarsely as its operators tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum QueryPhase {
    /// Parsing, planning and opening the operators.
    Planning = 0,
    /// Running operators before the first output batch.
    Executing = 1,
    /// Reading the input of an ORDER BY or another sort, or ordering it.
    Sorting = 2,
    /// Reading the input of a grouping, or aggregating it.
    Aggregating = 3,
    /// Handing out result batches.
    Streaming = 4,
}

impl QueryPhase {
    /// The phase's name in the HTTP API.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Planning => "planning",
            Self::Executing => "executing",
            Self::Sorting => "sorting",
            Self::Aggregating => "aggregating",
            Self::Streaming => "streaming",
        }
    }

    const fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Planning,
            2 => Self::Sorting,
            3 => Self::Aggregating,
            4 => Self::Streaming,
            _ => Self::Executing,
        }
    }
}

/// The counters of one running query (see the [module](self)).
#[derive(Debug, Default)]
pub struct QueryTelemetry {
    rows_emitted: AtomicU64,
    memory_bytes: AtomicU64,
    phase: AtomicU8,
}

impl QueryTelemetry {
    pub fn new() -> Self {
        Self::default()
    }

    /// The solutions of a SELECT or ASK, or the triples and quads of a graph query, that
    /// the executor has handed to its consumer.
    pub fn rows_emitted(&self) -> u64 {
        self.rows_emitted.load(Ordering::Relaxed)
    }

    /// The bytes charged to the budget of the whole query, which include a graph view
    /// that its access policy prepared, within 64 KiB of the last resource check.
    pub fn memory_bytes(&self) -> u64 {
        self.memory_bytes.load(Ordering::Relaxed)
    }

    pub fn phase(&self) -> QueryPhase {
        QueryPhase::from_u8(self.phase.load(Ordering::Relaxed))
    }

    /// Publish the phase. An executor outside the engine, such as the maintained circuit
    /// that answers a provenance query, publishes its progress through these setters.
    pub fn set_phase(&self, phase: QueryPhase) {
        self.phase.store(phase as u8, Ordering::Relaxed);
    }

    /// Publish the rows handed out so far.
    pub fn set_rows_emitted(&self, rows: u64) {
        self.rows_emitted.store(rows, Ordering::Relaxed);
    }

    /// Publish the live memory exactly.
    pub fn set_memory_bytes(&self, bytes: u64) {
        self.memory_bytes.store(bytes, Ordering::Relaxed);
    }

    /// Publish the live memory if it moved by [`MEMORY_STEP`] since the last store.
    /// Workers of one query share the counter's cache line, so a check that stores
    /// nothing leaves the line shared between them.
    #[inline]
    pub(crate) fn sample_memory_bytes(&self, bytes: u64) {
        if self.memory_bytes.load(Ordering::Relaxed).abs_diff(bytes) >= MEMORY_STEP {
            self.memory_bytes.store(bytes, Ordering::Relaxed);
        }
    }

    /// Enter `phase` until the guard drops, which returns to the phase before it, so
    /// that a grouping below a sort shows its own phase while it runs.
    pub(crate) fn enter(&self, phase: QueryPhase) -> PhaseGuard<'_> {
        let before = self.phase();
        self.set_phase(phase);
        PhaseGuard {
            telemetry: self,
            before,
        }
    }
}

/// See [`QueryTelemetry::enter`].
#[must_use]
pub(crate) struct PhaseGuard<'a> {
    telemetry: &'a QueryTelemetry,
    before: QueryPhase,
}

impl Drop for PhaseGuard<'_> {
    fn drop(&mut self) {
        self.telemetry.set_phase(self.before);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sparql::{CursorOptions, ExecutionMode, QueryExecution, QueryOptions};
    use crate::store::{Store, StoreOptions};
    use std::sync::Arc;

    fn numbers(rows: usize) -> String {
        (0..rows).map(|n| format!("({n} {})", n % 7)).collect()
    }

    fn open(query: &str, telemetry: &Arc<QueryTelemetry>, batch_rows: usize) -> QueryExecution {
        let store = Store::in_memory(StoreOptions::default());
        let options = QueryOptions {
            telemetry: Some(telemetry.clone()),
            no_cache: true,
            ..Default::default()
        };
        crate::sparql::query_execution(
            store.snapshot(),
            query,
            &options,
            &CursorOptions {
                batch_rows,
                ..Default::default()
            },
            ExecutionMode::Streaming,
        )
        .unwrap()
    }

    #[test]
    fn nested_phases_return_to_the_phase_before() {
        let telemetry = QueryTelemetry::new();
        assert_eq!(telemetry.phase(), QueryPhase::Planning);
        telemetry.set_phase(QueryPhase::Executing);
        {
            let _sort = telemetry.enter(QueryPhase::Sorting);
            {
                let _group = telemetry.enter(QueryPhase::Aggregating);
                assert_eq!(telemetry.phase().as_str(), "aggregating");
            }
            assert_eq!(telemetry.phase(), QueryPhase::Sorting);
        }
        assert_eq!(telemetry.phase(), QueryPhase::Executing);
        for phase in [
            QueryPhase::Planning,
            QueryPhase::Executing,
            QueryPhase::Sorting,
            QueryPhase::Aggregating,
            QueryPhase::Streaming,
        ] {
            assert_eq!(QueryPhase::from_u8(phase as u8), phase);
        }
    }

    #[test]
    fn a_select_cursor_reports_its_rows_memory_and_phase() {
        let telemetry = Arc::new(QueryTelemetry::new());
        let query = format!("SELECT ?n {{ VALUES (?n ?k) {{ {} }} }}", numbers(100));
        let QueryExecution::Select(mut cursor) = open(&query, &telemetry, 10) else {
            panic!("a SELECT cursor");
        };
        assert_eq!(telemetry.phase(), QueryPhase::Executing);
        assert_eq!(telemetry.rows_emitted(), 0);
        let mut rows = 0;
        while let Some(batch) = cursor.next_batch().unwrap() {
            rows += batch.len() as u64;
            assert_eq!(telemetry.rows_emitted(), rows);
            assert_eq!(telemetry.phase(), QueryPhase::Streaming);
            assert!(telemetry.memory_bytes() > 0);
        }
        assert_eq!(telemetry.rows_emitted(), 100);
    }

    #[test]
    fn a_blocking_sort_over_a_grouping_ends_streaming() {
        let telemetry = Arc::new(QueryTelemetry::new());
        let query = format!(
            "SELECT ?k (COUNT(*) AS ?c) {{ VALUES (?n ?k) {{ {} }} }} GROUP BY ?k ORDER BY DESC(?k)",
            numbers(100)
        );
        let QueryExecution::Select(mut cursor) = open(&query, &telemetry, 3) else {
            panic!("a SELECT cursor");
        };
        assert_eq!(cursor.next_batch().unwrap().unwrap().len(), 3);
        assert_eq!(telemetry.phase(), QueryPhase::Streaming);
        assert_eq!(telemetry.rows_emitted(), 3);
    }

    #[test]
    fn a_graph_cursor_counts_triples_and_not_its_solutions() {
        let telemetry = Arc::new(QueryTelemetry::new());
        let query = format!(
            "CONSTRUCT {{ <urn:s> <urn:p> ?n . <urn:s> <urn:q> ?n }} \
             WHERE {{ VALUES (?n ?k) {{ {} }} }}",
            numbers(20)
        );
        let QueryExecution::Graph(mut cursor) = open(&query, &telemetry, 5) else {
            panic!("a graph cursor");
        };
        let mut triples = 0;
        while let Some(batch) = cursor.next_batch().unwrap() {
            triples += batch.len() as u64;
            assert_eq!(telemetry.rows_emitted(), triples);
        }
        assert_eq!(triples, 40);
        assert_eq!(telemetry.phase(), QueryPhase::Streaming);
    }

    #[test]
    fn a_resource_check_stores_memory_in_steps() {
        let telemetry = QueryTelemetry::new();
        telemetry.sample_memory_bytes(MEMORY_STEP - 1);
        assert_eq!(telemetry.memory_bytes(), 0);
        telemetry.sample_memory_bytes(MEMORY_STEP);
        assert_eq!(telemetry.memory_bytes(), MEMORY_STEP);
        telemetry.sample_memory_bytes(2 * MEMORY_STEP - 1);
        assert_eq!(telemetry.memory_bytes(), MEMORY_STEP);
        telemetry.sample_memory_bytes(0);
        assert_eq!(telemetry.memory_bytes(), 0);
        telemetry.set_memory_bytes(1);
        assert_eq!(telemetry.memory_bytes(), 1);
    }

    #[test]
    fn eager_execution_and_collection_report_the_whole_result() {
        let values = numbers(30);
        for (query, rows) in [
            (format!("SELECT ?n {{ VALUES (?n ?k) {{ {values} }} }}"), 30),
            (format!("ASK {{ VALUES (?n ?k) {{ {values} }} }}"), 1),
            ("ASK { FILTER(false) }".to_owned(), 0),
            (
                format!("CONSTRUCT {{ <urn:s> <urn:p> ?n }} {{ VALUES (?n ?k) {{ {values} }} }}"),
                30,
            ),
        ] {
            let telemetry = Arc::new(QueryTelemetry::new());
            let options = QueryOptions {
                telemetry: Some(telemetry.clone()),
                no_cache: true,
                ..Default::default()
            };
            let store = Store::in_memory(StoreOptions::default());
            let execution = crate::sparql::query_execution(
                store.snapshot(),
                &query,
                &options,
                &CursorOptions::default(),
                ExecutionMode::Eager,
            )
            .unwrap();
            assert!(matches!(execution, QueryExecution::Eager(_)), "{query}");
            assert_eq!(telemetry.rows_emitted(), rows, "{query}");
            assert_eq!(telemetry.phase(), QueryPhase::Streaming, "{query}");
        }

        let telemetry = Arc::new(QueryTelemetry::new());
        let query = format!("SELECT ?n {{ VALUES (?n ?k) {{ {values} }} }}");
        let QueryExecution::Select(cursor) = open(&query, &telemetry, 10) else {
            panic!("a SELECT cursor");
        };
        assert_eq!(cursor.collect().unwrap().table().len(), 30);
        assert_eq!(telemetry.rows_emitted(), 30);
        assert_eq!(telemetry.phase(), QueryPhase::Streaming);
    }

    #[test]
    fn a_guarded_query_reports_its_whole_budget_once() {
        use crate::access::{GraphAccess, GraphRule, Graphs};
        let store = Store::in_memory(StoreOptions::default());
        let telemetry = Arc::new(QueryTelemetry::new());
        let options = QueryOptions {
            telemetry: Some(telemetry.clone()),
            graphs: Some(Arc::new(GraphAccess::graphs(
                Graphs::Only(GraphRule::new(["urn:allowed"], &[])),
                Graphs::none(),
            ))),
            max_memory_bytes: Some(64 << 20),
            ..Default::default()
        };
        let ctx = crate::sparql::make_ctx(store.snapshot(), &options, None, None).unwrap();
        let allowance = ctx
            .source_preparation
            .as_ref()
            .expect("a guarded query draws on one allowance")
            .clone();
        // The prepared view and the context's setup, before the query charges anything.
        let prepared = allowance.inner_used();
        assert!(prepared > ctx.live_bytes());
        assert!(telemetry.memory_bytes() > 0);
        assert!(telemetry.memory_bytes().abs_diff(prepared) < MEMORY_STEP);

        let held = ctx.charge(1 << 20).unwrap();
        ctx.check().unwrap();
        assert_eq!(telemetry.memory_bytes(), allowance.inner_used());
        assert!(telemetry.memory_bytes() >= prepared + (1 << 20));
        assert!(telemetry.memory_bytes() < prepared + (2 << 20));
        drop(held);
    }

    #[test]
    fn a_stop_check_leaves_the_memory_as_last_reported() {
        let store = Store::in_memory(StoreOptions::default());
        let telemetry = Arc::new(QueryTelemetry::new());
        let options = QueryOptions {
            telemetry: Some(telemetry.clone()),
            ..Default::default()
        };
        let ctx = crate::sparql::make_ctx(store.snapshot(), &options, None, None).unwrap();
        let before = telemetry.memory_bytes();
        let _held = ctx.charge(4 * MEMORY_STEP).unwrap();
        ctx.check_stop().unwrap();
        assert_eq!(telemetry.memory_bytes(), before);
        ctx.check().unwrap();
        assert_eq!(telemetry.memory_bytes(), ctx.live_bytes());
        assert!(telemetry.memory_bytes() >= 4 * MEMORY_STEP);
    }
}

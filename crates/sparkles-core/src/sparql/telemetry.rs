//! Live progress of one query, which a server reads for its list of running queries
//! while the query runs.
//!
//! The thread that drives the query stores its counters at boundaries the executor
//! already has: the resource check of [`Ctx::check`](super::ctx::Ctx::check), a pull of
//! a sort or grouping operator and the end of an output batch. Nothing is stored per
//! row, and a query without telemetry tests one `Option` at each boundary. Every value
//! is an independent relaxed atomic, so a reader may see a count from one boundary
//! beside a phase from the next. No value refers to the query's text or its bindings.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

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

    /// The bytes charged to the query's memory budget at its last resource check.
    pub fn memory_bytes(&self) -> u64 {
        self.memory_bytes.load(Ordering::Relaxed)
    }

    pub fn phase(&self) -> QueryPhase {
        QueryPhase::from_u8(self.phase.load(Ordering::Relaxed))
    }

    pub(crate) fn set_phase(&self, phase: QueryPhase) {
        self.phase.store(phase as u8, Ordering::Relaxed);
    }

    pub(crate) fn set_rows_emitted(&self, rows: u64) {
        self.rows_emitted.store(rows, Ordering::Relaxed);
    }

    /// Workers of one query share the counter's cache line, so an unchanged value is
    /// not stored again.
    #[inline]
    pub(crate) fn set_memory_bytes(&self, bytes: u64) {
        if self.memory_bytes.load(Ordering::Relaxed) != bytes {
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
}

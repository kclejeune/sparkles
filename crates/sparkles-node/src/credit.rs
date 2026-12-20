//! Credit follows a binding allocation until it is copied into the runtime or freed.
use sparkles::Result;
use sparkles::sparql::QueryExecution;
use sparkles::sparql::output::{OutputBudget, OutputReservation};

#[derive(Clone)]
pub(crate) enum Budget {
    // A plain dataset scan has no query.
    Scan,
    Query(OutputBudget),
}

impl Budget {
    pub fn for_execution(exec: &QueryExecution) -> Self {
        match exec {
            QueryExecution::Select(c) => Self::Query(c.output_budget()),
            QueryExecution::Graph(c) => Self::Query(c.output_budget()),
            QueryExecution::Eager(r) | QueryExecution::Ask(r) => {
                Self::Query(r.result().output_budget())
            }
        }
    }

    pub fn reserve(&self, bytes: usize) -> Result<Credit> {
        match self {
            Self::Scan => Ok(Credit::Scan),
            Self::Query(budget) => Ok(Credit::Query(budget.reserve(bytes as u64)?)),
        }
    }
}

/// Always the last field, so the allocation retires before its reservation.
pub(crate) enum Credit {
    Scan,
    Query(OutputReservation),
}

impl Credit {
    pub fn add(&mut self, bytes: usize) -> Result<()> {
        match self {
            Self::Scan => Ok(()),
            Self::Query(c) => c.grow_to(c.bytes().saturating_add(bytes as u64)),
        }
    }
    pub fn release(&mut self, bytes: usize) -> Result<()> {
        match self {
            Self::Scan => Ok(()),
            Self::Query(c) => c.release_to(c.bytes() - bytes as u64),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::sparql::{CursorOptions, QueryOptions, pool::QueryPool, query_cursor};
    use sparkles::store::{Store, StoreOptions};
    use sparkles::{BudgetKind, Error};

    #[test]
    fn graph_buffers_share_the_original_grant_and_obey_both_limits() {
        for (local, shared, kind) in [
            (4 << 20, 8 << 20, BudgetKind::Memory),
            (8 << 20, 4 << 20, BudgetKind::ServerMemory),
        ] {
            let pool = QueryPool::new(shared);
            let store = Store::in_memory(StoreOptions::default());
            let exec = query_cursor(
                store.snapshot(),
                "CONSTRUCT { <urn:s> <urn:p> 1 } WHERE {}",
                &QueryOptions {
                    max_memory_bytes: Some(local),
                    pool: Some(pool.clone()),
                    ..Default::default()
                },
                &CursorOptions::default(),
            )
            .unwrap();
            let QueryExecution::Graph(cursor) = &exec else {
                panic!("expected graph")
            };
            let meter = cursor.memory_meter();
            let budget = Budget::for_execution(&exec);
            let before = meter.live_bytes();
            let mut output = budget.reserve(3072).unwrap();
            assert!(matches!(output.add(4 << 20), Err(Error::BudgetExceeded(b)) if b.kind == kind));
            assert_eq!(meter.live_bytes(), before + 3072);
            output.release(1024).unwrap();
            assert_eq!(meter.live_bytes(), before + 2048);
            drop(output);
            assert_eq!(meter.live_bytes(), before);
            drop((exec, meter, budget));
            assert_eq!(pool.granted(), 0);
        }
    }
}

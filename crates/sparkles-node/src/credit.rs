//! Credit follows a binding allocation until it is copied into the runtime or freed.
use sparkles::sparql::output::{OutputBudget, OutputReservation};
use sparkles::sparql::pool::{PoolGrant, QueryPool};
use sparkles::sparql::{QueryExecution, QueryOptions};
use sparkles::{BudgetKind, Error, Result};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) enum Budget {
    // A plain dataset scan has no query.
    Scan,
    Query(OutputBudget),
    Graph(GraphGrant),
}

// GraphCursor does not expose its OutputBudget. Share the cursor's actual grant
// with its encoder, including across pulls while a previous buffer is retained.
#[derive(Clone)]
pub(crate) struct GraphGrant {
    grant: Arc<PoolGrant>,
    local: bool,
    limit: u64,
}

impl GraphGrant {
    #[cfg(test)]
    pub fn used(&self) -> u64 {
        self.grant.used()
    }

    pub fn attach(opts: &mut QueryOptions) -> Self {
        let local = opts.grant.is_none() && opts.pool.is_none();
        let grant = opts.grant.get_or_insert_with(|| {
            let pool = opts
                .pool
                .clone()
                .unwrap_or_else(|| QueryPool::new(opts.max_memory_bytes.unwrap_or(u64::MAX)));
            Arc::new(pool.empty_grant())
        });
        Self {
            grant: grant.clone(),
            local,
            limit: opts.max_memory_bytes.unwrap_or(u64::MAX),
        }
    }

    fn charge(&self, bytes: u64) -> Result<()> {
        // With an existing shared grant its pool may be larger than this
        // query's own allowance. Enforce both at the output boundary.
        let requested = self.grant.used().saturating_add(bytes);
        if requested > self.limit {
            return Err(Error::BudgetExceeded(sparkles::Budget {
                kind: BudgetKind::Memory,
                limit: self.limit,
                requested,
            }));
        }
        self.grant.charge(bytes).map_err(|e| self.error(e))
    }

    // A grant used only to share the caller's local limit is not a server pool.
    pub fn error(&self, mut error: Error) -> Error {
        if self.local
            && let Error::BudgetExceeded(b) = &mut error
            && b.kind == BudgetKind::ServerMemory
        {
            b.kind = BudgetKind::Memory;
        }
        error
    }
}

impl Budget {
    pub fn for_execution(exec: &QueryExecution, graph: GraphGrant) -> Self {
        match exec {
            QueryExecution::Select(c) => Self::Query(c.output_budget()),
            QueryExecution::Graph(_) => Self::Graph(graph),
            QueryExecution::Eager(r) | QueryExecution::Ask(r) => {
                Self::Query(r.result().output_budget())
            }
        }
    }

    pub fn reserve(&self, bytes: usize) -> Result<Credit> {
        match self {
            Self::Scan => Ok(Credit::Scan),
            Self::Query(budget) => Ok(Credit::Query(budget.reserve(bytes as u64)?)),
            Self::Graph(graph) => {
                graph.charge(bytes as u64)?;
                Ok(Credit::Graph(graph.clone(), bytes as u64))
            }
        }
    }
}

/// Always the last field, so the allocation retires before its reservation.
pub(crate) enum Credit {
    Scan,
    Query(OutputReservation),
    Graph(GraphGrant, u64),
}

impl Credit {
    pub fn add(&mut self, bytes: usize) -> Result<()> {
        match self {
            Self::Scan => Ok(()),
            Self::Query(c) => c.grow_to(c.bytes().saturating_add(bytes as u64)),
            Self::Graph(graph, n) => {
                graph.charge(bytes as u64)?;
                *n += bytes as u64;
                Ok(())
            }
        }
    }
    pub fn release(&mut self, bytes: usize) -> Result<()> {
        match self {
            Self::Scan => Ok(()),
            Self::Query(c) => c.release_to(c.bytes() - bytes as u64),
            Self::Graph(graph, n) => {
                graph.grant.release(bytes as u64);
                *n -= bytes as u64;
                Ok(())
            }
        }
    }
}

impl Drop for Credit {
    fn drop(&mut self) {
        if let Self::Graph(graph, n) = self {
            graph.grant.release(*n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_buffers_share_the_original_grant_and_obey_both_limits() {
        for (local, shared, kind) in [
            (4096, 8192, BudgetKind::Memory),
            (8192, 4096, BudgetKind::ServerMemory),
        ] {
            let pool = QueryPool::new(shared);
            let grant = Arc::new(pool.empty_grant());
            let mut opts = QueryOptions {
                max_memory_bytes: Some(local),
                grant: Some(grant.clone()),
                ..Default::default()
            };
            let budget = Budget::Graph(GraphGrant::attach(&mut opts));
            grant.charge(1024).unwrap();
            let mut output = budget.reserve(3072).unwrap();
            assert!(matches!(output.add(1), Err(Error::BudgetExceeded(b)) if b.kind == kind));
            assert_eq!(grant.used(), 4096);
            output.release(1024).unwrap();
            assert_eq!(grant.used(), 3072);
            drop(output);
            assert_eq!(grant.used(), 1024);
            grant.release(1024);
            drop((opts, grant, budget));
            assert_eq!(pool.granted(), 0);
        }
    }
}

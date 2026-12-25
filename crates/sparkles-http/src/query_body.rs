//! A response body that is written while its query runs, on the query's memory account.
use axum::body::Bytes;
use sparkles::sparql::output::{DetachedReservation, OutputBudget, OutputReservation};
use sparkles::{Budget, BudgetKind, Error};
use std::io::{self, Write};

/// A body written while its query runs, on the query's own memory account.
pub struct QueryBuffer {
    data: Vec<u8>,
    held: OutputReservation,
    budget: OutputBudget,
    limit: Option<u64>,
    failure: Option<Error>,
}

impl QueryBuffer {
    fn append(&mut self, bytes: &[u8]) -> sparkles::Result<()> {
        let end = self.data.len().saturating_add(bytes.len());
        if let Some(limit) = self.limit
            && end as u64 > limit
        {
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::ResultBytes,
                limit,
                requested: end as u64,
            }));
        }
        let old = self.data.capacity();
        if end > old {
            // double while there is room, and otherwise grow by what is written
            let room = usize::try_from(self.budget.room()).unwrap_or(usize::MAX);
            let target = old
                .saturating_mul(2)
                .max(1024)
                .min(self.limit.map_or(usize::MAX, |l| l as usize))
                .min(old.saturating_add(room))
                .max(end);
            self.held.grow_to(target as u64)?;
            self.data.reserve_exact(target - self.data.len());
        }
        self.data.extend_from_slice(bytes);
        Ok(())
    }
}

impl Write for QueryBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.append(bytes).map_err(|error| {
            self.failure = Some(error);
            io::Error::other("response budget exhausted")
        })?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// An encoded body with the credit that a slow receiver keeps. It holds no part of the
/// query.
struct QueryBody {
    data: Vec<u8>,
    _credit: DetachedReservation,
}

impl AsRef<[u8]> for QueryBody {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

/// The body that `f` writes as it runs the query of `budget`. A limit that stopped it is
/// the error, whatever `f` makes of the failed write.
pub fn write<E: From<Error>>(
    budget: OutputBudget,
    limit: Option<u64>,
    f: impl FnOnce(&mut QueryBuffer) -> Result<(), E>,
) -> Result<Bytes, E> {
    let mut buf = QueryBuffer {
        data: Vec::new(),
        held: budget.reserve(0)?,
        budget,
        limit,
        failure: None,
    };
    if let Err(e) = f(&mut buf) {
        return Err(buf.failure.take().map_or(e, E::from));
    }
    let QueryBuffer {
        data, held, budget, ..
    } = buf;
    // the credit passes to an owner that does not keep the snapshot
    drop(held);
    let credit = budget.reserve_detached(data.capacity() as u64)?;
    Ok(Bytes::from_owner(QueryBody {
        data,
        _credit: credit,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::sparql::QueryOptions;
    use sparkles::sparql::pool::QueryPool;
    use sparkles::store::Store;

    #[test]
    fn a_body_keeps_its_own_bytes_and_no_query() {
        let pool = QueryPool::new(16 << 20);
        let grant = std::sync::Arc::new(pool.try_grant(0).unwrap());
        let store = Store::in_memory(Default::default());
        let snapshot = store.snapshot();
        let opts = QueryOptions {
            grant: Some(grant.clone()),
            ..Default::default()
        };
        let budget = OutputBudget::for_request(snapshot.clone(), &opts).unwrap();
        let text = vec![b'x'; 100_000];
        let body = write(budget, None, |buf| {
            buf.write_all(&text).map_err(Error::from)
        })
        .unwrap();
        grant.trim_to_used();
        assert_eq!(body.as_ref(), text);
        assert!(grant.used() >= 100_000, "{}", grant.used());
        // the store and this test
        let held = std::sync::Arc::strong_count(&snapshot);
        drop(body);
        assert_eq!(grant.used(), 0);
        assert_eq!(std::sync::Arc::strong_count(&snapshot), held);
    }

    #[test]
    fn a_limit_names_itself() {
        let store = Store::in_memory(Default::default());
        let run = |opts: &QueryOptions, limit| {
            let budget = OutputBudget::for_request(store.snapshot(), opts).unwrap();
            write(budget, limit, |buf| {
                buf.write_all(&vec![b'x'; 1 << 20]).map_err(Error::from)
            })
        };
        let kind = |r: Result<Bytes, Error>| match r {
            Err(Error::BudgetExceeded(b)) => Some(b.kind),
            _ => None,
        };
        let open = QueryOptions::default();
        assert_eq!(kind(run(&open, Some(100))), Some(BudgetKind::ResultBytes));
        assert!(run(&open, Some(1 << 20)).is_ok());
        let tight = QueryOptions {
            max_memory_bytes: Some(1 << 19),
            ..Default::default()
        };
        assert_eq!(kind(run(&tight, None)), Some(BudgetKind::Memory));
    }
}

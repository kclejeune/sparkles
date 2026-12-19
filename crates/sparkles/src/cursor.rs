//! Pull one detached row or a bounded page. Credit follows the last clone of
//! each exported allocation. Closing discards all unconsumed batches.
use crate::sparql::output::{DetachedReservation, OutputBudget, term_bytes, term_depth};
use crate::sparql::{GraphBatch, GraphCursor, QueryBatch, QueryCursor, depth};
use crate::{Budget, BudgetKind, Error, Result};
use oxrdf::{GraphName, NamedOrBlankNode, Quad, Term};
use parking_lot::Mutex;
use std::sync::Arc;

/// Maximum simultaneously retained items and estimated bytes, including aliases.
#[derive(Clone, Copy, Debug)]
pub struct CursorLimits {
    pub max_rows: usize,
    pub max_bytes: u64,
}

/// A row, quad or export buffer independent of its producer and snapshot.
#[derive(Clone)]
pub struct Detached<T>(Arc<Backing<T>>);

struct Backing<T> {
    value: Option<T>,
    nesting: usize,
    credit: Credit,
}

impl<T> Drop for Backing<T> {
    fn drop(&mut self) {
        depth::with_stack(self.nesting, || drop(self.value.take()));
    }
}

impl<T> AsRef<T> for Detached<T> {
    fn as_ref(&self) -> &T {
        self.0.value.as_ref().unwrap()
    }
}

impl<T> Detached<T> {
    pub fn charged_bytes(&self) -> u64 {
        self.0.credit.bytes
    }
}

#[derive(Default)]
struct Held {
    rows: usize,
    bytes: u64,
}
struct Credit {
    held: Arc<Mutex<Held>>,
    bytes: u64,
    _reservation: DetachedReservation,
}
impl Drop for Credit {
    fn drop(&mut self) {
        let mut held = self.held.lock();
        held.rows -= 1;
        held.bytes -= self.bytes;
    }
}

/// A full window is resumable. Release exported owners and pull again.
pub enum CursorStep<T> {
    Item(Detached<T>),
    Full,
    End,
}

struct Window {
    limits: CursorLimits,
    held: Arc<Mutex<Held>>,
}

fn backing_bytes<T>() -> u64 {
    (size_of::<Backing<T>>() + 2 * size_of::<usize>()) as u64
}

impl Window {
    fn admit<T>(
        &self,
        budget: &OutputBudget,
        payload: u64,
        nesting: usize,
        copy: impl FnOnce() -> T,
    ) -> Result<CursorStep<T>> {
        let bytes = payload.saturating_add(backing_bytes::<T>());
        let limit = self.limits.max_bytes;
        if bytes > limit {
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::ResultBytes,
                limit,
                requested: bytes,
            }));
        }
        // Only the cursor adds to the window. Consumers can release concurrently.
        {
            let held = self.held.lock();
            if held.rows >= self.limits.max_rows || bytes > limit - held.bytes {
                return Ok(CursorStep::Full);
            }
        }
        let reservation = budget.reserve_detached(bytes)?;
        {
            let mut held = self.held.lock();
            held.rows += 1;
            held.bytes += bytes;
        }
        let credit = Credit {
            held: self.held.clone(),
            bytes,
            _reservation: reservation,
        };
        let value = depth::with_stack(nesting, copy);
        Ok(CursorStep::Item(Detached(Arc::new(Backing {
            value: Some(value),
            nesting,
            credit,
        }))))
    }
}

type Pull<T> = Box<dyn FnMut(&Window, &OutputBudget) -> Result<CursorStep<T>> + Send>;

/// A single consumer with no background reader. EOF, error, close and drop all
/// release the producer. A full window leaves the next item unconsumed.
pub struct BoundedCursor<T> {
    producer: Option<(Pull<T>, OutputBudget)>,
    window: Window,
    variables: Vec<String>,
}

pub type DetachedRow = Detached<Vec<Option<Term>>>;

impl BoundedCursor<Vec<Option<Term>>> {
    /// Take over the unread batches of a SELECT cursor.
    pub fn select(mut cursor: QueryCursor, limits: CursorLimits) -> Result<Self> {
        let variables = cursor.variables().to_vec();
        let mut batch: Option<QueryBatch> = None;
        let mut index = 0;
        Self::new(
            limits,
            variables,
            cursor.output_budget(),
            Box::new(move |window, budget| {
                while batch.as_ref().is_none_or(|b| index == b.len()) {
                    drop(batch.take());
                    let Some(next) = cursor.next_batch()? else {
                        return Ok(CursorStep::End);
                    };
                    batch = Some(next);
                    index = 0;
                }
                let row = batch.as_ref().unwrap().row(index)?;
                let values = row.values();
                let mut bytes = size_of_val(values) as u64;
                let mut nesting = 0;
                for term in values.iter().flatten() {
                    bytes = bytes.saturating_add(term_bytes(term).unwrap_or(u64::MAX));
                    nesting = nesting.max(term_depth(term));
                }
                let step = window.admit(budget, bytes, nesting, || values.to_vec())?;
                if matches!(step, CursorStep::Item(_)) {
                    index += 1;
                }
                Ok(step)
            }),
        )
    }

    pub fn variables(&self) -> &[String] {
        &self.variables
    }
}

impl BoundedCursor<Quad> {
    /// Take over the unread batches of a CONSTRUCT or DESCRIBE cursor.
    pub fn graph(mut cursor: GraphCursor, limits: CursorLimits) -> Result<Self> {
        let mut batch: Option<GraphBatch> = None;
        let mut index = 0;
        Self::new(
            limits,
            vec![],
            cursor.output_budget(),
            Box::new(move |window, budget| {
                while batch.as_ref().is_none_or(|b| index == b.len()) {
                    drop(batch.take());
                    let Some(next) = cursor.next_batch()? else {
                        return Ok(CursorStep::End);
                    };
                    batch = Some(next);
                    index = 0;
                }
                let quad = &batch.as_ref().unwrap().quads()[index];
                let subject = match &quad.subject {
                    NamedOrBlankNode::NamedNode(n) => n.as_str(),
                    NamedOrBlankNode::BlankNode(b) => b.as_str(),
                };
                let graph = match &quad.graph_name {
                    GraphName::DefaultGraph => "",
                    GraphName::NamedNode(n) => n.as_str(),
                    GraphName::BlankNode(b) => b.as_str(),
                };
                let bytes = term_bytes(&quad.object).unwrap_or(u64::MAX).saturating_add(
                    (subject.len() + quad.predicate.as_str().len() + graph.len()) as u64,
                );
                let step =
                    window.admit(budget, bytes, term_depth(&quad.object), || quad.clone())?;
                if matches!(step, CursorStep::Item(_)) {
                    index += 1;
                }
                Ok(step)
            }),
        )
    }
}

impl<T> BoundedCursor<T> {
    fn new(
        limits: CursorLimits,
        variables: Vec<String>,
        budget: OutputBudget,
        pull: Pull<T>,
    ) -> Result<Self> {
        if limits.max_rows == 0 || limits.max_bytes == 0 {
            return Err(Error::invalid(
                "cursor row and byte limits must be positive",
            ));
        }
        Ok(Self {
            producer: Some((pull, budget)),
            variables,
            window: Window {
                limits,
                held: Default::default(),
            },
        })
    }

    pub fn close(&mut self) {
        self.producer = None;
    }

    pub fn is_closed(&self) -> bool {
        self.producer.is_none()
    }

    pub fn retained(&self) -> (usize, u64) {
        let held = self.window.held.lock();
        (held.rows, held.bytes)
    }

    pub fn pull(&mut self) -> Result<CursorStep<T>> {
        let Some((pull, budget)) = &mut self.producer else {
            return Ok(CursorStep::End);
        };
        let result = budget.check().and_then(|()| {
            {
                let held = self.window.held.lock();
                let limits = self.window.limits;
                // Don't fetch or decode a batch if even the backing cannot fit.
                // An empty window must still report an oversized first item.
                if held.rows >= limits.max_rows
                    || (held.rows != 0 && limits.max_bytes - held.bytes < backing_bytes::<T>())
                {
                    return Ok(CursorStep::Full);
                }
            }
            pull(&self.window, budget)
        });
        if matches!(result, Ok(CursorStep::End) | Err(_)) {
            self.close();
        }
        result
    }

    /// Stop on EOF or when an additional item would exceed either live limit.
    /// An empty page with an open cursor means earlier items still hold credit.
    pub fn collect_page(&mut self) -> Result<Vec<Detached<T>>> {
        let mut page = Vec::new();
        while let CursorStep::Item(item) = self.pull()? {
            page.push(item);
        }
        Ok(page)
    }

    /// Keep one term independently of the row that contains it.
    pub fn detach_term(&mut self, term: &Term) -> Result<CursorStep<Term>> {
        let Some((_, budget)) = &self.producer else {
            return Ok(CursorStep::End);
        };
        self.window.admit(
            budget,
            term_bytes(term).unwrap_or(u64::MAX),
            term_depth(term),
            || term.clone(),
        )
    }

    /// Copy an encoded frame into the same window, with its own query lease.
    pub fn detach_bytes(&mut self, bytes: &[u8]) -> Result<CursorStep<Vec<u8>>> {
        let Some((_, budget)) = &self.producer else {
            return Ok(CursorStep::End);
        };
        self.window
            .admit(budget, bytes.len() as u64, 0, || bytes.to_vec())
    }
}

impl crate::handles::Views {
    /// Pin one version at the head commit and decode at most `chunk_rows`
    /// weighted rows per pull. Dropping a chunk releases its output credit.
    pub fn read_chunks(
        &self,
        name: &str,
        chunk_rows: usize,
    ) -> Result<crate::incr::runtime::ViewChunks> {
        let state = self.ds.inner_state();
        crate::handles::views::start(state, None);
        let snap = state.store.snapshot();
        state.views.read_chunks(
            &crate::sparql::viewsvc::ViewRead {
                name,
                at: snap.commit,
                snap: Some(&snap),
                allow_stale: false,
                caller: None,
                deadline: None,
                aggregate_errors: None,
                memory_parent: None,
                memory_pool: self.ds.pool(),
                max_memory_bytes: None,
            },
            chunk_rows,
        )
    }
}

#[test]
fn view_chunks_preserve_order_multiplicity_and_snapshot() {
    let ds = crate::Dataset::memory();
    ds.update("INSERT DATA { <urn:a> <urn:p> 1, 2 . <urn:b> <urn:p> 3 }")
        .unwrap();
    let views = ds.views();
    views
        .put(
            "v",
            crate::incr::ViewDef::table("SELECT ?s WHERE { ?s <urn:p> ?o } ORDER BY ?s LIMIT 5"),
        )
        .unwrap();
    views
        .wait_built("v", std::time::Duration::from_secs(10))
        .unwrap();
    let expected = views.read("v").unwrap();
    let chunks = views.read_chunks("v", 1).unwrap();
    assert_eq!(chunks.columns(), expected.columns);
    assert_eq!(chunks.commit(), expected.commit);
    ds.update("INSERT DATA { <urn:c> <urn:p> 4 }").unwrap();
    let actual: Vec<_> = chunks
        .map(|page| {
            let mut page = page.unwrap();
            assert_eq!(page.commit, expected.commit);
            assert_eq!(page.rows.len(), 1);
            page.rows.pop().unwrap()
        })
        .collect();
    assert_eq!(actual, expected.rows);
    assert_eq!(actual.iter().map(|r| r.1).sum::<i64>(), 3);
}

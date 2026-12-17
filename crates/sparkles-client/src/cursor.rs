//! Pull-based limits for retained solutions, triples and quads. The parser may
//! hold one candidate in addition to exported data and its transport buffers.
use crate::{Error, Quads, QuerySolution, ResponseMeta, Solutions, Triples};
use futures_util::{Stream, StreamExt};
use oxrdf::{GraphName, NamedOrBlankNode, Quad, Term, Triple, Variable};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

/// Limits on live exported items, including copies of repeated projected terms.
#[derive(Clone, Copy, Debug)]
pub struct CursorLimits {
    pub max_rows: usize,
    pub max_bytes: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum CursorError {
    #[error(transparent)]
    Read(#[from] Error),
    #[error("one result needs {requested} bytes, limit {limit}")]
    TooLarge { requested: usize, limit: usize },
}

/// Full leaves the candidate pending until earlier owners release credit.
pub enum CursorStep<T> {
    Item(Detached<T>),
    Full,
    End,
}

/// One independently retained parser result. Clones share the same allocation.
pub struct Detached<T>(Arc<Backing<T>>);
impl<T> Clone for Detached<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

struct Backing<T> {
    value: T,
    credit: Credit,
}

impl<T> AsRef<T> for Detached<T> {
    fn as_ref(&self) -> &T {
        &self.0.value
    }
}

impl<T> Detached<T> {
    pub fn charged_bytes(&self) -> usize {
        self.0.credit.bytes
    }
}

#[derive(Default)]
struct Held {
    rows: usize,
    bytes: usize,
}

struct Credit {
    held: Arc<Mutex<Held>>,
    bytes: usize,
}

impl Drop for Credit {
    fn drop(&mut self) {
        let mut held = self.held.lock().unwrap();
        held.rows -= 1;
        held.bytes -= self.bytes;
    }
}

/// Each pull polls the response only as needed. Closing or dropping the cursor
/// releases the body immediately. Retained items remain valid independently.
pub struct BoundedCursor<T> {
    stream: Option<Pin<Box<dyn Stream<Item = crate::Result<T>> + Send>>>,
    pending: Option<(T, usize)>,
    limits: CursorLimits,
    held: Arc<Mutex<Held>>,
    measure: fn(&T) -> usize,
    meta: ResponseMeta,
    variables: Vec<Variable>,
}

impl<T> BoundedCursor<T> {
    fn new(
        stream: impl Stream<Item = crate::Result<T>> + Send + 'static,
        meta: ResponseMeta,
        variables: Vec<Variable>,
        limits: CursorLimits,
        measure: fn(&T) -> usize,
    ) -> crate::Result<Self> {
        if limits.max_rows == 0 || limits.max_bytes == 0 {
            return Err(Error::config("cursor row and byte limits must be positive"));
        }
        Ok(Self {
            stream: Some(Box::pin(stream)),
            pending: None,
            limits,
            held: Default::default(),
            measure,
            meta,
            variables,
        })
    }

    pub fn meta(&self) -> &ResponseMeta {
        &self.meta
    }

    pub fn retained(&self) -> (usize, usize) {
        let held = self.held.lock().unwrap();
        (held.rows, held.bytes)
    }

    pub fn close(&mut self) {
        self.pending = None;
        self.stream = None;
    }

    pub fn is_closed(&self) -> bool {
        self.stream.is_none()
    }

    pub async fn pull(&mut self) -> Result<CursorStep<T>, CursorError> {
        if self.is_closed() {
            return Ok(CursorStep::End);
        }
        if self.retained().0 == self.limits.max_rows {
            return Ok(CursorStep::Full);
        }
        let (value, bytes) = match self.pending.take() {
            Some(item) => item,
            None => match self.stream.as_mut().unwrap().next().await {
                Some(Ok(value)) => {
                    let bytes = (self.measure)(&value)
                        .saturating_add(size_of::<Backing<T>>() + 2 * size_of::<usize>());
                    (value, bytes)
                }
                other => {
                    self.close();
                    other.transpose()?;
                    return Ok(CursorStep::End);
                }
            },
        };
        let limit = self.limits.max_bytes;
        if bytes > limit {
            self.close();
            return Err(CursorError::TooLarge {
                requested: bytes,
                limit,
            });
        }
        let mut held = self.held.lock().unwrap();
        if bytes > limit - held.bytes {
            self.pending = Some((value, bytes));
            return Ok(CursorStep::Full);
        }
        held.rows += 1;
        held.bytes += bytes;
        drop(held);
        let credit = Credit {
            held: self.held.clone(),
            bytes,
        };
        Ok(CursorStep::Item(Detached(Arc::new(Backing {
            value,
            credit,
        }))))
    }

    /// Read until the live window fills or the response ends. A short page
    /// need not be the last. Check `is_closed` to distinguish EOF from pressure.
    pub async fn collect_page(&mut self) -> Result<Vec<Detached<T>>, CursorError> {
        let mut rows = Vec::new();
        while let CursorStep::Item(row) = self.pull().await? {
            rows.push(row);
        }
        Ok(rows)
    }
}

impl BoundedCursor<QuerySolution> {
    pub fn variables(&self) -> &[Variable] {
        &self.variables
    }
}

fn subject_bytes(subject: &NamedOrBlankNode) -> usize {
    match subject {
        NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
        NamedOrBlankNode::BlankNode(n) => n.as_str().len(),
    }
}

// Count nested boxes, lexical data, datatype and language without formatting.
fn term_bytes(mut term: &Term) -> usize {
    let mut n = 0usize;
    loop {
        let text = match term {
            Term::NamedNode(node) => node.as_str().len(),
            Term::BlankNode(node) => node.as_str().len(),
            Term::Literal(l) => {
                l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
            }
            Term::Triple(t) => {
                n = n.saturating_add(
                    size_of::<Triple>() + subject_bytes(&t.subject) + t.predicate.as_str().len(),
                );
                term = &t.object;
                continue;
            }
        };
        return n.saturating_add(text);
    }
}

fn solution_bytes(row: &QuerySolution) -> usize {
    let mut n = size_of_val(row.values()) + size_of_val(row.variables());
    for var in row.variables() {
        n = n.saturating_add(var.as_str().len());
    }
    for value in row.values().iter().flatten() {
        n = n.saturating_add(term_bytes(value));
    }
    n
}

fn triple_bytes(t: &Triple) -> usize {
    term_bytes(&t.object).saturating_add(subject_bytes(&t.subject) + t.predicate.as_str().len())
}

fn quad_bytes(q: &Quad) -> usize {
    let graph = match &q.graph_name {
        GraphName::DefaultGraph => 0,
        GraphName::NamedNode(n) => n.as_str().len(),
        GraphName::BlankNode(n) => n.as_str().len(),
    };
    term_bytes(&q.object)
        .saturating_add(subject_bytes(&q.subject) + q.predicate.as_str().len() + graph)
}

macro_rules! bounded {
    ($source:ty, $item:ty, $measure:ident, $vars:expr) => {
        impl $source {
            /// Release an unread response immediately.
            pub fn close(self) {
                drop(self);
            }

            /// Bound the retained portion of the remaining stream.
            pub fn bounded(self, limits: CursorLimits) -> crate::Result<BoundedCursor<$item>> {
                let meta = self.meta().clone();
                let variables = ($vars)(&self);
                BoundedCursor::new(self.into_stream(), meta, variables, limits, $measure)
            }
        }
    };
}
bounded!(Solutions, QuerySolution, solution_bytes, |s: &Solutions| s
    .variables()
    .to_vec());
bounded!(Triples, Triple, triple_bytes, |_| Vec::new());
bounded!(Quads, Quad, quad_bytes, |_| Vec::new());

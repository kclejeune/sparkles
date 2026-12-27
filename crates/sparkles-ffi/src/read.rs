//! Reads over one snapshot: `find` with its cursor, `contains`, `count` and the graph
//! names. A read transaction, a write transaction (on its view after a flush) and the
//! dataset outside a transaction (on the head snapshot) share them.

use crate::encode::{self, Borrowed, Indexed, Item, Reader, RowWriter, TermTable};
use crate::error::{ErrorKind, FfiError, FfiResult};
use crate::labels::Labels;
use oxrdf::{NamedOrBlankNode, Term, TermRef};
use parking_lot::Mutex;
use sparkles::QuadIter;
use sparkles::embed::{
    GraphMatch, IdGraph, IdPattern, QuadPattern, contains_by_ids, contains_in, count_in,
    quads_by_ids, quads_in, term_id_in,
};
use sparkles::id::Id;
use sparkles::store::Snapshot;
use std::sync::Arc;

/// Largest batch a cursor returns.
pub const MAX_FIND_ROWS: u32 = 1 << 16;

/// A pattern decoded from a batch, or `None` when a term is of a kind that cannot be in
/// its position (a literal subject), so nothing matches.
pub fn decode_pattern(
    batch: &[u8],
    resolve: &dyn Fn(&str) -> Option<oxrdf::BlankNode>,
) -> FfiResult<Option<QuadPattern>> {
    let mut r = Reader::new(batch, resolve);
    let g = r.item()?;
    let s = r.item()?;
    let p = r.item()?;
    let o = r.item()?;
    Ok(pattern_of(g, s, p, o))
}

/// The pattern of four items in the order graph, subject, predicate and object, or
/// `None` when a term is of a kind that cannot be in its position.
fn pattern_of(g: Item, s: Item, p: Item, o: Item) -> Option<QuadPattern> {
    let graph = match g {
        Item::None => GraphMatch::Any,
        Item::DefaultGraph => GraphMatch::Default,
        Item::UnionGraph => GraphMatch::Union,
        Item::Term(Term::NamedNode(n)) if n.as_str() == encode::DEFAULT_GRAPH_IRI => {
            GraphMatch::Default
        }
        Item::Term(Term::NamedNode(n)) if n.as_str() == encode::UNION_GRAPH_IRI => {
            GraphMatch::Union
        }
        Item::Term(Term::NamedNode(n)) => GraphMatch::Named(n.into()),
        Item::Term(Term::BlankNode(b)) => GraphMatch::Named(b.into()),
        Item::Term(_) => return None,
    };
    let subject = match s {
        Item::None => None,
        Item::Term(Term::NamedNode(n)) => Some(NamedOrBlankNode::NamedNode(n)),
        Item::Term(Term::BlankNode(b)) => Some(NamedOrBlankNode::BlankNode(b)),
        _ => return None,
    };
    let predicate = match p {
        Item::None => None,
        Item::Term(Term::NamedNode(n)) => Some(n),
        _ => return None,
    };
    let object = match o {
        Item::None => None,
        Item::Term(t) => Some(t),
        _ => return None,
    };
    Some(QuadPattern {
        graph,
        subject,
        predicate,
        object,
    })
}

/// A pattern whose terms were looked up where they lie in the batch.
enum Lookup {
    /// the snapshot does not know one of the terms, so nothing matches
    Absent,
    Ids(IdPattern),
    /// not looked up: the pattern has a term that needs an owned copy or a label, reads the
    /// union graph, or has a term that cannot be in its position
    Owned,
}

fn lookup_pattern(snap: &Snapshot, batch: &[u8]) -> Lookup {
    let no_labels = |_: &str| -> Option<oxrdf::BlankNode> { None };
    let mut r = Reader::new(batch, &no_labels);
    let mut items = [Borrowed::None; 4];
    for item in &mut items {
        match r.borrowed() {
            Some(read) => *item = read,
            None => return Lookup::Owned,
        }
    }
    let [g, s, p, o] = items;
    let node =
        |item: Borrowed<'_>| matches!(item, Borrowed::None | Borrowed::Term(TermRef::NamedNode(_)));
    let graph = match g {
        Borrowed::None => Some(IdGraph::Any),
        Borrowed::DefaultGraph => Some(IdGraph::Default),
        Borrowed::Term(TermRef::NamedNode(n)) if n.as_str() == encode::DEFAULT_GRAPH_IRI => {
            Some(IdGraph::Default)
        }
        Borrowed::Term(TermRef::NamedNode(n)) if n.as_str() != encode::UNION_GRAPH_IRI => None,
        _ => return Lookup::Owned,
    };
    if !node(s) || !node(p) || !matches!(o, Borrowed::None | Borrowed::Term(_)) {
        return Lookup::Owned;
    }
    // the id of a bound term, `None` for a wildcard, or an error for an unknown term
    let id = |item: Borrowed<'_>| match item {
        Borrowed::Term(t) => term_id_in(snap, t).map(Some).ok_or(()),
        _ => Ok(None),
    };
    let ids = || -> Result<IdPattern, ()> {
        let subject = id(s)?;
        let predicate = id(p)?;
        let object = id(o)?;
        let graph = match graph {
            Some(graph) => graph,
            None => id(g)?.map_or(IdGraph::Any, IdGraph::Named),
        };
        Ok(IdPattern {
            graph,
            subject,
            predicate,
            object,
        })
    };
    ids().map_or(Lookup::Absent, Lookup::Ids)
}

/// One position of a pattern in a batch of probes, with a term as its index among the
/// terms the batch has given so far.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Slot {
    None,
    DefaultGraph,
    UnionGraph,
    Term(usize),
}

/// What [`Probes`] makes of one pattern: its answer, or the one quad to look up for it.
enum Answer {
    Known(bool),
    Quad([Id; 4]),
}

/// The terms a batch of probes has given so far, with the id of each one that a probe
/// has looked up, so that a term shared by many quads of the batch is looked up once.
struct Probes<'a> {
    snap: &'a Arc<Snapshot>,
    terms: Vec<Term>,
    /// `None` until the term is looked up, then its id, or `None` when the snapshot does
    /// not know the term
    ids: Vec<Option<Option<Id>>>,
}

/// What stands for the id of a term that a snapshot does not know. No term has this id.
pub(crate) const ABSENT: Id = Id::MAX;

/// Whether `snap` has the quad of four ids (subject, predicate, object and graph) that
/// [`SnapReader::resolve_terms`] gave for the generation `uid`, or `None` when they say
/// nothing about `snap`.
///
/// The base vocabulary of a generation never changes, and a published term of its delta
/// vocabulary keeps its number. A snapshot whose delta vocabulary is shorter does not know
/// the term. An unknown term stays unknown while the delta vocabulary has the same length,
/// which was `added` when it was looked up.
pub(crate) fn contains_terms(
    snap: &Snapshot,
    uid: u64,
    added: u64,
    ids: &[Id; 4],
) -> FfiResult<Option<bool>> {
    use sparkles::id::Tag;
    if uid == 0 || snap.generation.uid != uid || snap.union_default_graph {
        return Ok(None);
    }
    let mut known = true;
    for (i, &id) in ids.iter().enumerate() {
        if id == ABSENT {
            if added != snap.dvocab_len {
                return Ok(None);
            }
            known = false;
            continue;
        }
        match id.tag() {
            Tag::Vocab => {}
            Tag::Delta => known &= id.payload() < snap.dvocab_len,
            _ if i == 2 && id.is_inline() => {}
            _ if i == 3 && id == Id::DEFAULT_GRAPH => {}
            _ => return Ok(None),
        }
    }
    Ok(Some(known && snap.contains(ids)?))
}

impl Probes<'_> {
    fn id(&mut self, term: usize) -> Option<Id> {
        *self.ids[term].get_or_insert_with(|| term_id_in(self.snap, self.terms[term].as_ref()))
    }

    /// Whether one pattern of the batch matches a quad, or the quad that decides it.
    fn answer(&mut self, [g, s, p, o]: [Slot; 4]) -> FfiResult<Answer> {
        // A quad whose four terms are given is looked up by its ids, without a copy of
        // its terms. It is the lookup that `contains_in` makes for such a pattern, except
        // where the default graph is read as the union of the named graphs.
        let graph = match g {
            Slot::DefaultGraph if !self.snap.union_default_graph => Some(None),
            Slot::Term(i) => match &self.terms[i] {
                Term::NamedNode(n)
                    if n.as_str() == encode::DEFAULT_GRAPH_IRI
                        || n.as_str() == encode::UNION_GRAPH_IRI =>
                {
                    None
                }
                Term::NamedNode(_) | Term::BlankNode(_) => Some(Some(i)),
                _ => None,
            },
            _ => None,
        };
        if let (Some(graph), Slot::Term(s), Slot::Term(p), Slot::Term(o)) = (graph, s, p, o)
            && matches!(self.terms[s], Term::NamedNode(_) | Term::BlankNode(_))
            && matches!(self.terms[p], Term::NamedNode(_))
        {
            let graph = match graph {
                None => Some(Id::DEFAULT_GRAPH),
                Some(i) => self.id(i),
            };
            // a term that the snapshot does not know is in no quad
            let (Some(g), Some(s)) = (graph, self.id(s)) else {
                return Ok(Answer::Known(false));
            };
            let (Some(p), Some(o)) = (self.id(p), self.id(o)) else {
                return Ok(Answer::Known(false));
            };
            return Ok(Answer::Quad([s, p, o, g]));
        }
        let item = |slot: Slot| match slot {
            Slot::None => Item::None,
            Slot::DefaultGraph => Item::DefaultGraph,
            Slot::UnionGraph => Item::UnionGraph,
            Slot::Term(i) => Item::Term(self.terms[i].clone()),
        };
        match pattern_of(item(g), item(s), item(p), item(o)) {
            Some(pattern) => Ok(Answer::Known(contains_in(self.snap, &pattern)?)),
            None => Ok(Answer::Known(false)),
        }
    }
}

/// The first batch of a `find`, with the cursor for the rest (absent when the first
/// batch held every match).
#[derive(uniffi::Record)]
pub struct FindResult {
    pub batch: Vec<u8>,
    pub cursor: Option<Arc<FfiCursor>>,
}

/// A batch of a cursor or a query result; `done` when no rows follow it.
#[derive(uniffi::Record)]
pub struct Batch {
    pub batch: Vec<u8>,
    pub done: bool,
}

struct CursorState {
    iter: QuadIter,
    table: TermTable<u64>,
    peeked: Option<[Id; 4]>,
    done: bool,
}

/// Outcome of delivering an encoded cursor batch across JNI.
pub(crate) enum DeliverResult<R> {
    /// Batch delivered cleanly; commit the advanced cursor state.
    Delivered(R),
    /// Transient delivery failure (such as JVM `OutOfMemoryError` or `out` write exception);
    /// keep the encoded batch staged for a compatible retry (`max_rows >= staged rows`).
    Retryable(Option<FfiError>),
    /// Permanent delivery failure (such as a batch exceeding JNI's `i32::MAX` `byte[]` limit);
    /// release the cursor and staged buffer immediately and refuse subsequent reads.
    Terminal(FfiError),
}

enum CursorInner {
    Open(CursorState),
    /// A batch already encoded against the cursor's shared `TermTable` whose delivery
    /// across JNI failed transiently (for example on JVM `OutOfMemoryError` or
    /// `SetLongArrayRegion` exception). Preserving it with its encoded `rows` count ensures
    /// a compatible retry (`max_rows >= rows`) returns the exact missing batch and its
    /// dictionary definitions, while a smaller `max_rows` is explicitly rejected before
    /// delivery instead of violating the caller's row limit.
    Staged {
        batch: Batch,
        rows: u32,
        rest: Option<CursorState>,
    },
    /// Permanent delivery failure; cursor state and buffers have been released.
    Failed(String),
    Done,
}

/// The rest of the quads of a `find`, read from one snapshot.
#[derive(uniffi::Object)]
pub struct FfiCursor {
    snap: Arc<Snapshot>,
    labels: Labels,
    state: Mutex<CursorInner>,
}

impl CursorState {
    /// Up to `max` quads as a batch of four columns, the graph first, with its row count.
    fn batch(
        &mut self,
        snap: &Snapshot,
        labels: &Labels,
        max: u32,
        max_bytes: usize,
    ) -> FfiResult<(Vec<u8>, u32)> {
        let mut w = RowWriter::new(&mut self.table, 4);
        labels.with(|_, label| -> FfiResult<()> {
            while w.rows() < max && w.bytes() < max_bytes {
                let q = match self.peeked.take() {
                    Some(q) => q,
                    None => match self.iter.next_ids() {
                        Some(q) => q?,
                        None => {
                            self.done = true;
                            break;
                        }
                    },
                };
                let g = if q[3] == Id::DEFAULT_GRAPH {
                    w.default_graph(q[3].0)
                } else {
                    w.cell(q[3].0, || snap.term(q[3]), label)
                };
                let s = w.cell(q[0].0, || snap.term(q[0]), label);
                let p = w.cell(q[1].0, || snap.term(q[1]), label);
                let o = w.cell(q[2].0, || snap.term(q[2]), label);
                w.push_row(&[g, s, p, o]);
            }
            Ok(())
        })?;
        // find out whether more follow, so that a cursor that is done says so
        if !self.done && self.peeked.is_none() {
            match self.iter.next_ids() {
                Some(q) => self.peeked = Some(q?),
                None => self.done = true,
            }
        }
        let rows = w.rows();
        Ok((w.finish(), rows))
    }
}

impl FfiCursor {
    /// Deliver the next batch through `deliver`, keeping it staged on transient failures
    /// (`DeliverResult::Retryable`), rejecting incompatible smaller retry row limits before
    /// delivery, and releasing cursor state on permanent failures (`DeliverResult::Terminal`).
    pub(crate) fn next_batch_deliver<R>(
        &self,
        max_rows: u32,
        deliver: impl FnOnce(&Batch) -> DeliverResult<R>,
    ) -> FfiResult<Option<R>> {
        let requested = max_rows.clamp(1, MAX_FIND_ROWS);
        let mut st = self.state.lock();
        let (batch, rows, rest) = match std::mem::replace(&mut *st, CursorInner::Done) {
            CursorInner::Staged { batch, rows, rest } => {
                if requested < rows {
                    *st = CursorInner::Staged { batch, rows, rest };
                    return Err(FfiError::new(
                        ErrorKind::Invalid,
                        format!(
                            "retry max_rows ({requested}) is smaller than the staged batch ({rows} rows)"
                        ),
                    ));
                }
                (batch, rows, rest)
            }
            CursorInner::Failed(msg) => {
                *st = CursorInner::Failed(msg.clone());
                return Err(FfiError::new(ErrorKind::Other, msg));
            }
            CursorInner::Open(mut s) => {
                match s.batch(&self.snap, &self.labels, requested, encode::MAX_BATCH_BYTES) {
                    Ok((batch, rows)) => {
                        let done = s.done;
                        let rest = (!done).then_some(s);
                        (Batch { batch, done }, rows, rest)
                    }
                    Err(e) => {
                        *st = CursorInner::Open(s);
                        return Err(e);
                    }
                }
            }
            CursorInner::Done => (
                Batch {
                    batch: encode::empty_batch(4),
                    done: true,
                },
                0,
                None,
            ),
        };
        match deliver(&batch) {
            DeliverResult::Delivered(val) => {
                *st = rest.map_or(CursorInner::Done, CursorInner::Open);
                Ok(Some(val))
            }
            DeliverResult::Retryable(err) => {
                *st = CursorInner::Staged { batch, rows, rest };
                match err {
                    Some(e) => Err(e),
                    None => Ok(None),
                }
            }
            DeliverResult::Terminal(err) => {
                // Drop `batch` and `rest` immediately so oversized buffers and snapshot
                // holds are not retained after a permanent delivery refusal.
                let msg = err.to_string();
                drop((batch, rest));
                *st = CursorInner::Failed(msg);
                Err(err)
            }
        }
    }
}

#[uniffi::export]
impl FfiCursor {
    /// The next batch of up to `max_rows` quads.
    pub fn next_batch(&self, max_rows: u32) -> FfiResult<Batch> {
        let requested = max_rows.clamp(1, MAX_FIND_ROWS);
        let mut st = self.state.lock();
        match std::mem::replace(&mut *st, CursorInner::Done) {
            CursorInner::Staged { batch, rows, rest } => {
                if requested < rows {
                    *st = CursorInner::Staged { batch, rows, rest };
                    return Err(FfiError::new(
                        ErrorKind::Invalid,
                        format!(
                            "retry max_rows ({requested}) is smaller than the staged batch ({rows} rows)"
                        ),
                    ));
                }
                *st = rest.map_or(CursorInner::Done, CursorInner::Open);
                Ok(batch)
            }
            CursorInner::Failed(msg) => {
                *st = CursorInner::Failed(msg.clone());
                Err(FfiError::new(ErrorKind::Other, msg))
            }
            CursorInner::Open(mut s) => {
                match s.batch(&self.snap, &self.labels, requested, encode::MAX_BATCH_BYTES) {
                    Ok((batch, _)) => {
                        let done = s.done;
                        if !done {
                            *st = CursorInner::Open(s);
                        }
                        Ok(Batch { batch, done })
                    }
                    Err(e) => {
                        *st = CursorInner::Open(s);
                        Err(e)
                    }
                }
            }
            CursorInner::Done => Ok(Batch {
                batch: encode::empty_batch(4),
                done: true,
            }),
        }
    }

    /// Free the cursor's state (and its hold on the snapshot's scan) before the object
    /// itself is freed.
    pub fn release(&self) {
        *self.state.lock() = CursorInner::Done;
    }
}

/// Reads over one snapshot.
pub struct SnapReader<'a> {
    pub snap: &'a Arc<Snapshot>,
    pub labels: &'a Labels,
    pub term_cache: Arc<encode::TermBudget>,
}

impl SnapReader<'_> {
    fn pattern(&self, batch: &[u8]) -> FfiResult<Option<QuadPattern>> {
        self.labels
            .with(|resolve, _| decode_pattern(batch, resolve))
    }

    pub fn find(&self, pattern: &[u8], first_rows: u32) -> FfiResult<FindResult> {
        self.find_filtered(pattern, first_rows, false)
    }

    pub(crate) fn find_filtered(
        &self,
        pattern: &[u8],
        first_rows: u32,
        named: bool,
    ) -> FfiResult<FindResult> {
        let iter = match lookup_pattern(self.snap, pattern) {
            Lookup::Absent => quads_by_ids(self.snap.clone(), None),
            Lookup::Ids(p) => quads_by_ids(self.snap.clone(), Some(&p)),
            Lookup::Owned => {
                let Some(p) = self.pattern(pattern)? else {
                    return Ok(FindResult {
                        batch: encode::empty_batch(4),
                        cursor: None,
                    });
                };
                quads_in(self.snap.clone(), &p)
            }
        };
        let mut st = CursorState {
            iter: if named {
                iter.named_graphs_only()
            } else {
                iter
            },
            table: TermTable::shared(&self.term_cache),
            peeked: None,
            done: false,
        };
        let (batch, _) = st.batch(
            self.snap,
            self.labels,
            first_rows.clamp(1, MAX_FIND_ROWS),
            encode::MAX_BATCH_BYTES,
        )?;
        let cursor = (!st.done).then(|| {
            Arc::new(FfiCursor {
                snap: self.snap.clone(),
                labels: self.labels.clone(),
                state: Mutex::new(CursorInner::Open(st)),
            })
        });
        Ok(FindResult { batch, cursor })
    }

    /// Every quad of a pattern in one batch, for a caller that copies a graph across the
    /// boundary in one call, such as the JVM's ontology model (spec F21 §2.3).
    pub fn find_all(&self, pattern: &[u8]) -> FfiResult<Vec<u8>> {
        let Some(p) = self.pattern(pattern)? else {
            return Ok(encode::empty_batch(4));
        };
        let mut st = CursorState {
            iter: quads_in(self.snap.clone(), &p),
            table: TermTable::shared(&self.term_cache),
            peeked: None,
            done: false,
        };
        Ok(st.batch(self.snap, self.labels, u32::MAX, usize::MAX)?.0)
    }

    /// Evaluate a small star of independent object variables or ground
    /// probes. No results escape on overflow, so ARQ may retry its standard
    /// stage. The caller keeps projection, joins, filters and slicing in ARQ.
    pub(crate) fn execute_one_shot(&self, bytes: &[u8]) -> FfiResult<Option<Vec<u8>>> {
        if self.snap.union_default_graph || bytes.len() > 65536 {
            return Ok(None);
        }
        self.labels.with(|resolve, label| {
            let mut reader = Reader::new(bytes, resolve);
            let mut columns = Vec::new();
            let mut rows = 1;
            let mut count = 0;
            while !reader.at_end() {
                count += 1;
                if count > 8 {
                    return Ok(None);
                }
                let Some(pattern) = pattern_of(
                    reader.item()?,
                    reader.item()?,
                    reader.item()?,
                    reader.item()?,
                ) else {
                    return Ok(None);
                };
                if !matches!(pattern.graph, GraphMatch::Default)
                    || !matches!(pattern.subject, Some(NamedOrBlankNode::NamedNode(_)))
                    || pattern.predicate.is_none()
                {
                    return Ok(None);
                }
                if pattern.object.is_some() {
                    if !contains_in(self.snap, &pattern)? {
                        rows = 0;
                    }
                    continue;
                }
                let mut column = Vec::new();
                let mut scan = quads_in(self.snap.clone(), &pattern);
                while let Some(q) = scan.next_ids() {
                    column.push(q?[2]);
                    if column.len() > 64 {
                        return Ok(None);
                    }
                }
                rows *= column.len();
                if rows > 64 {
                    return Ok(None);
                }
                columns.push(column);
            }
            if count == 0 {
                return Ok(None);
            }
            let mut table = TermTable::shared(&self.term_cache);
            let mut writer = RowWriter::new(&mut table, columns.len() as u16);
            let mut cells = vec![0; columns.len()];
            for row in 0..rows {
                let mut offset = row;
                for (column, cell) in columns.iter().zip(&mut cells).rev() {
                    let id = column[offset % column.len()];
                    offset /= column.len();
                    *cell = writer.cell(id.0, || self.snap.term(id), label);
                    if *cell == 0 || writer.bytes() > 65536 {
                        return Ok(None);
                    }
                }
                writer.push_row(&cells);
            }
            Ok(Some(writer.finish()))
        })
    }

    pub fn count(&self, pattern: &[u8]) -> FfiResult<u64> {
        match self.pattern(pattern)? {
            Some(p) => Ok(count_in(self.snap, &p)?),
            None => Ok(0),
        }
    }

    pub fn contains(&self, pattern: &[u8]) -> FfiResult<bool> {
        match lookup_pattern(self.snap, pattern) {
            Lookup::Absent => return Ok(false),
            Lookup::Ids(p) => return Ok(contains_by_ids(self.snap, &p)?),
            Lookup::Owned => {}
        }
        match self.pattern(pattern)? {
            Some(p) => Ok(contains_in(self.snap, &p)?),
            None => Ok(false),
        }
    }

    /// The ids of a pattern's subject, predicate, object and graph, each `None` when the
    /// snapshot does not know the term. There are none for a pattern with a wildcard, a
    /// blank node, a tagged or composite literal, a triple term or the union graph.
    fn four_ids(&self, pattern: &[u8]) -> Option<[Option<Id>; 4]> {
        if self.snap.union_default_graph {
            return None;
        }
        let no_labels = |_: &str| -> Option<oxrdf::BlankNode> { None };
        let mut r = Reader::new(pattern, &no_labels);
        let (g, s, p, o) = (r.borrowed()?, r.borrowed()?, r.borrowed()?, r.borrowed()?);
        let (Borrowed::Term(s), Borrowed::Term(p), Borrowed::Term(o)) = (s, p, o) else {
            return None;
        };
        if !matches!((s, p), (TermRef::NamedNode(_), TermRef::NamedNode(_))) {
            return None;
        }
        let graph = match g {
            Borrowed::DefaultGraph => Some(Id::DEFAULT_GRAPH),
            Borrowed::Term(TermRef::NamedNode(n)) => match n.as_str() {
                encode::DEFAULT_GRAPH_IRI => Some(Id::DEFAULT_GRAPH),
                encode::UNION_GRAPH_IRI => return None,
                _ => term_id_in(self.snap, n.into()),
            },
            _ => return None,
        };
        let id = |t| term_id_in(self.snap, t);
        Some([id(s), id(p), id(o), graph])
    }

    /// [`contains`](Self::contains), with the ids that a caller may keep for
    /// [`contains_terms`]: `out` gets the generation's unique id, the length of its delta
    /// vocabulary, and the ids in the order subject, predicate, object and graph, with
    /// [`ABSENT`] for an unknown term. It is left as it is when the pattern has none.
    pub(crate) fn resolve_terms(&self, pattern: &[u8], out: &mut [i64; 6]) -> FfiResult<bool> {
        let Some(ids) = self.four_ids(pattern) else {
            return self.contains(pattern);
        };
        out[0] = self.snap.generation.uid as i64;
        out[1] = self.snap.dvocab_len as i64;
        for (dest, id) in out[2..].iter_mut().zip(ids) {
            *dest = id.unwrap_or(ABSENT).0 as i64;
        }
        match ids {
            [Some(s), Some(p), Some(o), Some(g)] => Ok(self.snap.contains(&[s, p, o, g])?),
            _ => Ok(false),
        }
    }

    /// Whether each pattern of a batch matches a quad: one byte per pattern, 1 for a
    /// match, in the order of the batch. The batch holds the patterns one after another,
    /// four items each as [`decode_pattern`] reads them, and a term may repeat an earlier
    /// term of the batch, so a batch of quads sends each shared IRI once. Each answer is
    /// what [`contains`](Self::contains) gives for the pattern alone. The patterns that
    /// give all four terms are looked up together, in the order of the index.
    pub fn contains_all(&self, batch: &[u8]) -> FfiResult<Vec<u8>> {
        self.labels.with(|resolve, _| {
            let mut r = Reader::new(batch, resolve);
            let mut probes = Probes {
                snap: self.snap,
                terms: Vec::new(),
                ids: Vec::new(),
            };
            let mut found = Vec::new();
            let mut quads = Vec::new();
            while !r.at_end() {
                let mut slots = [Slot::None; 4];
                for slot in &mut slots {
                    *slot = match r.indexed()? {
                        Indexed::None => Slot::None,
                        Indexed::DefaultGraph => Slot::DefaultGraph,
                        Indexed::UnionGraph => Slot::UnionGraph,
                        Indexed::First(t) => {
                            probes.terms.push(t);
                            probes.ids.push(None);
                            Slot::Term(probes.terms.len() - 1)
                        }
                        Indexed::Repeat(i) => Slot::Term(i),
                    };
                }
                let (known, quad) = match probes.answer(slots)? {
                    Answer::Known(known) => (known, None),
                    Answer::Quad(quad) => (false, Some(quad)),
                };
                found.push(u8::from(known));
                quads.push(quad);
            }
            for (found, hit) in found.iter_mut().zip(self.snap.contains_all(&quads)?) {
                *found |= u8::from(hit);
            }
            Ok(found)
        })
    }

    /// The named graphs that have quads, as a batch of one column.
    pub fn graph_names(&self) -> FfiResult<Vec<u8>> {
        let ids = self.snap.graph_ids()?;
        let mut table = TermTable::<u64>::new(usize::MAX);
        let mut w = RowWriter::new(&mut table, 1);
        self.labels.with(|_, label| {
            for g in ids {
                let c = w.cell(g.0, || self.snap.term(g), label);
                if c != 0 {
                    w.push_row(&[c]);
                }
            }
        });
        Ok(w.finish())
    }
}

/// A pattern whose graph is the union graph cannot be written to.
pub fn not_writable(what: &str) -> FfiError {
    FfiError::new(ErrorKind::Invalid, format!("{what} the union graph"))
}

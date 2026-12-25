//! Terms that JavaScript sends in binary form (P05 §6.2), and each dataset's table of
//! the terms that JavaScript refers to by number.
//!
//! A request has the layout of a result batch (`wire.rs`): one string of term text and
//! one `Uint32Array` with four header words (flags, term entries including the unused
//! entry 0, rows and cells per row), four words per term entry and then the cells. The
//! first word of an entry is the kind of `wire.rs` plus a handle number shifted left by
//! 8. A handle that is not zero asks the dataset's table to keep the term under that
//! number, which JavaScript chose and will send instead of the term next time. A cell,
//! and the datatype or triple-term parts of an entry, is 0 for none, an entry index, or
//! a handle number with bit 31 set. Flag bit 0 empties the table before the request is
//! read.
//!
//! The table also keeps the engine id of each IRI and literal, which saves the
//! vocabulary lookup when the term comes again. An id is used only while the store has
//! the vocabulary generation it came from and the dataset's epoch is unchanged. The
//! epoch moves when a transaction ends without a commit, since a failed commit takes
//! back the terms it added.

use crate::wire::Cell;
use oxrdf::{
    BaseDirection, BlankNode, GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term, Triple,
};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use sparkles::embed::{GraphMatch, IdGraph, IdPattern, QuadPattern};
use sparkles::id::{Id, Tag};
use sparkles::store::Snapshot;
use sparkles::{Error, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Flag bit 0: empty the table first.
const RESET: u32 = 1;
/// A cell or part that names a handle rather than an entry of the request.
const HANDLE_BIT: u32 = 1 << 31;
/// Handles at most, which bounds the table's memory. JavaScript keeps the same limit.
const MAX_HANDLES: usize = 1 << 16;

const NAMED: u32 = 1;
const BLANK: u32 = 2;
const TYPED: u32 = 3;
const LANG: u32 = 4;
const LANG_LTR: u32 = 5;
const LANG_RTL: u32 = 6;
const DEFAULT_GRAPH: u32 = 7;
const TRIPLE: u32 = 8;

/// Where an id is valid: the vocabulary generation and the dataset's epoch.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub uid: u64,
    pub epoch: u64,
}

/// A term of a request, with the engine id it had when last used.
pub struct Handle {
    pub cell: Cell,
    /// no blank nodes, whose labels a transaction scopes, so the id may be kept
    keep: bool,
    id: Mutex<Known>,
}

/// What a handle knows of its term in the store.
#[derive(Clone, Copy)]
enum Known {
    Nothing,
    Id(Stamp, Id),
    /// Not in the vocabulary while the delta vocabulary had this many terms. The
    /// vocabulary of a generation only grows until a rollback, which changes the epoch.
    Absent(Stamp, u64),
}

impl Handle {
    fn new(cell: Cell) -> Handle {
        let keep = match &cell {
            Cell::DefaultGraph | Cell::Term(Term::NamedNode(_)) => true,
            Cell::Term(Term::Literal(l)) => !sparkles::sparql::cdt::may_name_bnodes(l),
            Cell::Term(_) => false,
        };
        Handle {
            cell,
            keep,
            id: Mutex::new(Known::Nothing),
        }
    }

    fn cached(&self, stamp: Stamp) -> Option<Id> {
        match *self.id.lock() {
            Known::Id(s, id) if s == stamp => Some(id),
            _ => None,
        }
    }

    fn remember(&self, stamp: Stamp, id: Id) {
        if self.keep {
            *self.id.lock() = Known::Id(stamp, id);
        }
    }

    /// Whether the term was missing from a vocabulary of the same length, so that a probe
    /// for an absent term, such as `has()` with a value that was never stored, skips the
    /// lookup of its text.
    fn known_absent(&self, stamp: Stamp, dvocab_len: u64) -> bool {
        matches!(*self.id.lock(), Known::Absent(s, n) if s == stamp && n == dvocab_len)
    }

    fn remember_absent(&self, stamp: Stamp, dvocab_len: u64) {
        if self.keep {
            *self.id.lock() = Known::Absent(stamp, dvocab_len);
        }
    }

    /// The term's id in `snap`, kept for the next request, or `None` when the snapshot
    /// does not know the term.
    fn find(&self, snap: &Snapshot, stamp: Stamp) -> Option<Id> {
        match self.cached(stamp) {
            // a term that a transaction added after this snapshot is not in it
            Some(id) if id.tag() == Tag::Delta && id.payload() >= snap.dvocab_len => {
                return None;
            }
            Some(id) => return Some(id),
            None => {}
        }
        if self.known_absent(stamp, snap.dvocab_len) {
            return None;
        }
        let found = match &self.cell {
            Cell::DefaultGraph => Some(Id::DEFAULT_GRAPH),
            Cell::Term(t) => snap.lookup_term(t),
        };
        match found {
            Some(id) => self.remember(stamp, id),
            None => self.remember_absent(stamp, snap.dvocab_len),
        }
        found
    }

    fn term(&self) -> Result<&Term> {
        match &self.cell {
            Cell::Term(t) => Ok(t),
            Cell::DefaultGraph => Err(Error::invalid("the default graph is not a term here")),
        }
    }

    fn subject(&self) -> Result<NamedOrBlankNode> {
        match &self.cell {
            Cell::Term(Term::NamedNode(n)) => Ok(n.clone().into()),
            Cell::Term(Term::BlankNode(b)) => Ok(b.clone().into()),
            _ => Err(Error::invalid(
                "subject and graph must be an IRI or blank node",
            )),
        }
    }

    fn predicate(&self) -> Result<NamedNode> {
        match &self.cell {
            Cell::Term(Term::NamedNode(n)) => Ok(n.clone()),
            _ => Err(Error::invalid("predicate must be an IRI")),
        }
    }

    fn graph(&self) -> Result<GraphName> {
        Ok(match &self.cell {
            Cell::DefaultGraph => GraphName::DefaultGraph,
            _ => match self.subject()? {
                NamedOrBlankNode::NamedNode(n) => n.into(),
                NamedOrBlankNode::BlankNode(b) => b.into(),
            },
        })
    }

    /// Whether the term can stand in position `pos` (0 to 3) of a quad.
    fn check(&self, pos: usize) -> Result<()> {
        // Validating a cached request must not clone its term text just to discard it.
        let (valid, message) = match pos {
            0 => (
                matches!(
                    &self.cell,
                    Cell::Term(Term::NamedNode(_) | Term::BlankNode(_))
                ),
                "subject and graph must be an IRI or blank node",
            ),
            1 => (
                matches!(&self.cell, Cell::Term(Term::NamedNode(_))),
                "predicate must be an IRI",
            ),
            2 => (
                matches!(&self.cell, Cell::Term(_)),
                "the default graph is not a term here",
            ),
            _ => (
                matches!(
                    &self.cell,
                    Cell::DefaultGraph | Cell::Term(Term::NamedNode(_) | Term::BlankNode(_))
                ),
                "subject and graph must be an IRI or blank node",
            ),
        };
        if valid {
            Ok(())
        } else {
            Err(Error::invalid(message))
        }
    }
}

/// A dataset's handles. Only the JavaScript thread reads requests, so the lock is never
/// contended.
#[derive(Default)]
pub struct Handles {
    table: Mutex<Vec<Option<Arc<Handle>>>>,
    epoch: AtomicU64,
}

impl Handles {
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Forget every kept id, after a transaction that may have taken back terms.
    pub fn invalidate(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }
}

/// A request's cells, `rows` rows of `width`, each a term or none. Each distinct term of
/// the request is held once in `handles`, and a cell is its index there plus one, or 0
/// for none, so that work per term, such as its id, is done once per request rather than
/// once per cell.
pub struct Request {
    pub rows: usize,
    pub width: usize,
    handles: Vec<Arc<Handle>>,
    cells: Cells,
}

/// How the presence of one row's quad in a snapshot is found out.
enum Probe {
    /// By looking up these ids.
    Quad([Id; 4]),
    /// Not at all: the snapshot does not know one of the terms.
    Absent,
    /// By the general pattern match: the row has a blank node or triple term, or reads the
    /// default graph as the union of the named graphs.
    Pattern,
}

/// A pattern looked up by the ids of its terms.
pub enum Ids {
    Pattern(IdPattern),
    /// The snapshot does not know one of the terms, so nothing matches.
    Absent,
    /// The pattern has a blank node or a triple term, and is matched by its terms.
    Unknown,
}

/// The most cells a request keeps inline. A request of one quad, such as a `has()` probe
/// or a single write, then allocates only its vector of handles, as before the requests
/// shared their terms, and finds repeated terms without a table.
const INLINE: usize = 4;

/// The cells of a request, inline for a request of at most [`INLINE`] cells.
enum Cells {
    Inline([u32; INLINE]),
    Heap(Vec<u32>),
}

/// One value per handle of a request, on the stack for a request of at most [`INLINE`]
/// handles and in `heap` otherwise.
fn scratch<'a, T: Copy>(
    len: usize,
    init: T,
    inline: &'a mut [T; INLINE],
    heap: &'a mut Vec<T>,
) -> &'a mut [T] {
    if len <= INLINE {
        &mut inline[..len]
    } else {
        heap.resize(len, init);
        heap
    }
}

/// The text of a request, cut by UTF-16 offsets.
enum Text<'a> {
    Ascii(&'a str),
    Wide(Vec<u16>),
}

impl Text<'_> {
    fn slice(&self, a: u32, b: u32) -> Result<String> {
        let (a, b) = (a as usize, b as usize);
        match self {
            Text::Ascii(s) => s
                .get(a..b)
                .map(str::to_owned)
                .ok_or_else(|| Error::invalid("term text out of range")),
            Text::Wide(units) => units
                .get(a..b)
                .and_then(|u| String::from_utf16(u).ok())
                .ok_or_else(|| Error::invalid("term text out of range")),
        }
    }
}

/// A hot quad contains four references to this dataset's current handle
/// table. Pin them together before any asynchronous work. The normal
/// request operations still check positions, vocabulary UID and rollback epoch.
pub fn quad_handles(handles: &Handles, values: [u32; 4]) -> Result<Request> {
    let table = handles.table.lock();
    let mut pinned = Vec::with_capacity(4);
    let mut cells = [0; 4];
    for (i, &value) in values.iter().enumerate() {
        if value & HANDLE_BIT == 0 {
            return Err(Error::invalid("expected a term handle"));
        }
        cells[i] = match values[..i].iter().position(|&v| v == value) {
            Some(j) => cells[j],
            None => {
                pinned.push(
                    resolve(&table, &[], value)?.ok_or_else(|| Error::invalid("missing handle"))?,
                );
                pinned.len() as u32
            }
        };
    }
    Ok(Request {
        rows: 1,
        width: 4,
        handles: pinned,
        cells: Cells::Inline(cells),
    })
}

/// Read a request, keeping the terms it gives handles. A request that fails empties the
/// table, and JavaScript then starts its own over.
pub fn read(handles: &Handles, text: &str, data: &[u32]) -> Result<Request> {
    let mut table = handles.table.lock();
    let r = read_into(&mut table, text, data);
    if r.is_err() {
        table.clear();
    }
    r
}

fn read_into(table: &mut Vec<Option<Arc<Handle>>>, text: &str, data: &[u32]) -> Result<Request> {
    let bad = || Error::invalid("malformed term request");
    let [flags, entries, rows, width] = *data.get(..4).ok_or_else(bad)? else {
        return Err(bad());
    };
    let (entries, rows, width) = (entries as usize, rows as usize, width as usize);
    let cells_at = entries
        .checked_mul(4)
        .and_then(|n| n.checked_add(4))
        .ok_or_else(bad)?;
    // The request is a prefix of `data`: JavaScript hands over its whole request buffer,
    // which saves making a view of the exact length for every call.
    let data = match rows
        .checked_mul(width)
        .and_then(|n| n.checked_add(cells_at))
    {
        Some(len) if entries > 0 && len <= data.len() => &data[..len],
        _ => return Err(bad()),
    };
    if flags & RESET != 0 {
        table.clear();
    }
    let text = if text.is_ascii() {
        Text::Ascii(text)
    } else {
        Text::Wide(text.encode_utf16().collect())
    };
    let mut terms: Vec<Option<Arc<Handle>>> = Vec::with_capacity(entries);
    terms.push(None);
    for i in 1..entries {
        let m = 4 + 4 * i;
        let (head, a, b, c) = (data[m], data[m + 1], data[m + 2], data[m + 3]);
        let (kind, handle) = (head & 0xff, (head >> 8) as usize);
        let part = |v: u32| resolve(table, &terms, v)?.ok_or_else(bad);
        let cell = match kind {
            NAMED => Cell::Term(
                NamedNode::new(text.slice(a, b)?)
                    .map_err(|e| Error::invalid(e.to_string()))?
                    .into(),
            ),
            BLANK => Cell::Term(
                BlankNode::new(text.slice(a, b)?)
                    .map_err(|e| Error::invalid(e.to_string()))?
                    .into(),
            ),
            TYPED => {
                let datatype = part(c)?.predicate()?;
                Cell::Term(Literal::new_typed_literal(text.slice(a, b)?, datatype).into())
            }
            LANG | LANG_LTR | LANG_RTL => {
                let value = text.slice(a, b)?;
                let language = text.slice(b, c)?;
                let literal = match kind {
                    LANG => Literal::new_language_tagged_literal(value, language),
                    _ => Literal::new_directional_language_tagged_literal(
                        value,
                        language,
                        if kind == LANG_LTR {
                            BaseDirection::Ltr
                        } else {
                            BaseDirection::Rtl
                        },
                    ),
                }
                .map_err(|e| Error::invalid(e.to_string()))?;
                Cell::Term(literal.into())
            }
            DEFAULT_GRAPH => Cell::DefaultGraph,
            TRIPLE => Cell::Term(Term::Triple(Box::new(Triple::new(
                part(a)?.subject()?,
                part(b)?.predicate()?,
                part(c)?.term()?.clone(),
            )))),
            _ => return Err(Error::invalid(format!("unknown term kind {kind}"))),
        };
        let h = Arc::new(Handle::new(cell));
        if handle != 0 {
            if handle >= MAX_HANDLES {
                return Err(bad());
            }
            if table.len() <= handle {
                table.resize(handle + 1, None);
            }
            table[handle] = Some(h.clone());
        }
        terms.push(Some(h));
    }
    let count = rows * width;
    if count <= INLINE {
        // A few cells find a repeated value among the ones before them.
        let mut handles = Vec::with_capacity(count);
        let mut cells = [0u32; INLINE];
        let values = &data[cells_at..];
        for (i, &v) in values.iter().enumerate() {
            if v == 0 {
                continue;
            }
            cells[i] = match values[..i].iter().position(|&u| u == v) {
                Some(j) => cells[j],
                None => {
                    handles.push(resolve(table, &terms, v)?.ok_or_else(bad)?);
                    handles.len() as u32
                }
            };
        }
        return Ok(Request {
            rows,
            width,
            handles,
            cells: Cells::Inline(cells),
        });
    }
    // Each distinct cell value names one handle, so it gets one slot of the request.
    let mut handles: Vec<Arc<Handle>> = Vec::new();
    let mut entry_slots = vec![0u32; entries];
    let mut handle_slots: FxHashMap<u32, u32> = FxHashMap::default();
    let mut cells = Vec::with_capacity(count);
    for &v in &data[cells_at..] {
        if v == 0 {
            cells.push(0);
            continue;
        }
        let known = if v & HANDLE_BIT != 0 {
            handle_slots.get(&v).copied()
        } else {
            entry_slots.get(v as usize).copied().filter(|&s| s != 0)
        };
        let slot = match known {
            Some(slot) => slot,
            None => {
                let h = resolve(table, &terms, v)?.ok_or_else(bad)?;
                handles.push(h);
                let slot = handles.len() as u32;
                if v & HANDLE_BIT != 0 {
                    handle_slots.insert(v, slot);
                } else {
                    entry_slots[v as usize] = slot;
                }
                slot
            }
        };
        cells.push(slot);
    }
    Ok(Request {
        rows,
        width,
        handles,
        cells: Cells::Heap(cells),
    })
}

fn resolve(
    table: &[Option<Arc<Handle>>],
    terms: &[Option<Arc<Handle>>],
    v: u32,
) -> Result<Option<Arc<Handle>>> {
    if v == 0 {
        return Ok(None);
    }
    let found = if v & HANDLE_BIT != 0 {
        table.get((v & !HANDLE_BIT) as usize)
    } else {
        terms.get(v as usize)
    };
    match found {
        Some(Some(h)) => Ok(Some(h.clone())),
        _ => Err(Error::invalid("unknown term in a request")),
    }
}

impl Request {
    fn row(&self, r: usize) -> &[u32] {
        let cells: &[u32] = match &self.cells {
            Cells::Inline(cells) => cells,
            Cells::Heap(cells) => cells,
        };
        &cells[r * self.width..(r + 1) * self.width]
    }

    fn handle(&self, slot: u32) -> Option<&Handle> {
        slot.checked_sub(1).map(|i| &*self.handles[i as usize])
    }

    /// The slots of row `r`'s four terms, each checked for its position in a quad.
    fn quad_slots(&self, r: usize) -> Result<[u32; 4]> {
        let row = self.row(r);
        if row.len() != 4 {
            return Err(Error::invalid("a quad has four terms"));
        }
        let mut out = [0; 4];
        for (i, (slot, &cell)) in out.iter_mut().zip(row).enumerate() {
            self.handle(cell)
                .ok_or_else(|| Error::invalid("a quad needs all four terms"))?
                .check(i)?;
            *slot = cell;
        }
        Ok(out)
    }

    fn quad_handles(&self, r: usize) -> Result<[&Handle; 4]> {
        let slots = self.quad_slots(r)?;
        Ok(slots.map(|s| &*self.handles[s as usize - 1]))
    }

    /// Row `r` as a quad.
    pub fn quad(&self, r: usize) -> Result<Quad> {
        let [s, p, o, g] = self.quad_handles(r)?;
        Ok(Quad::new(
            s.subject()?,
            p.predicate()?,
            o.term()?.clone(),
            g.graph()?,
        ))
    }

    /// Row `r` as a pattern, where a missing term matches any.
    pub fn pattern(&self, r: usize) -> Result<QuadPattern> {
        let row = self.row(r);
        if row.len() != 4 {
            return Err(Error::invalid("a quad pattern has four terms"));
        }
        let at = |i: usize| self.handle(row[i]);
        Ok(QuadPattern {
            subject: at(0).map(Handle::subject).transpose()?,
            predicate: at(1).map(Handle::predicate).transpose()?,
            object: at(2).map(|h| h.term().cloned()).transpose()?,
            graph: match at(3) {
                None => GraphMatch::Any,
                Some(h) => match &h.cell {
                    Cell::DefaultGraph => GraphMatch::Default,
                    _ => GraphMatch::Named(h.subject()?),
                },
            },
        })
    }

    /// Row `r` as a pattern of engine ids, through the kept ids where they are valid, so
    /// that a repeated `match()` neither copies nor looks up its terms.
    pub fn id_pattern(&self, r: usize, snap: &Snapshot, epoch: u64) -> Result<Ids> {
        let row = self.row(r);
        if row.len() != 4 {
            return Err(Error::invalid("a quad pattern has four terms"));
        }
        let stamp = Stamp {
            uid: snap.generation.uid,
            epoch,
        };
        let mut ids = [None; 4];
        let mut by_terms = false;
        for (i, &cell) in row.iter().enumerate() {
            if let Some(h) = self.handle(cell) {
                h.check(i)?;
                by_terms |= !h.keep;
            }
        }
        if by_terms {
            return Ok(Ids::Unknown);
        }
        for (id, &cell) in ids.iter_mut().zip(row) {
            if let Some(h) = self.handle(cell) {
                match h.find(snap, stamp) {
                    Some(found) => *id = Some(found),
                    None => return Ok(Ids::Absent),
                }
            }
        }
        let [subject, predicate, object, graph] = ids;
        Ok(Ids::Pattern(IdPattern {
            graph: match graph {
                None => IdGraph::Any,
                Some(Id::DEFAULT_GRAPH) => IdGraph::Default,
                Some(id) => IdGraph::Named(id),
            },
            subject,
            predicate,
            object,
        }))
    }

    /// Insert every row in `tx`, through the kept ids where they are valid; the number
    /// of quads that were not there. Each distinct term of the request is looked up or
    /// added once.
    pub fn insert(&self, tx: &mut sparkles::Transaction<'_>, epoch: u64) -> Result<u32> {
        let stamp = Stamp {
            uid: tx.vocab_uid(),
            epoch,
        };
        let (mut inline, mut heap) = ([None; INLINE], Vec::new());
        let known = scratch(self.handles.len(), None, &mut inline, &mut heap);
        let mut n = 0;
        for r in 0..self.rows {
            let slots = self.quad_slots(r)?;
            let mut ids = [Id::DEFAULT_GRAPH; 4];
            for (id, slot) in ids.iter_mut().zip(slots) {
                let i = slot as usize - 1;
                *id = match known[i] {
                    Some(id) => id,
                    None => {
                        let h = &self.handles[i];
                        let id = match h.cached(stamp) {
                            Some(id) => id,
                            None => {
                                let id = match &h.cell {
                                    Cell::DefaultGraph => Id::DEFAULT_GRAPH,
                                    Cell::Term(t) => tx.intern_term(t)?,
                                };
                                h.remember(stamp, id);
                                id
                            }
                        };
                        known[i] = Some(id);
                        id
                    }
                };
            }
            n += u32::from(tx.insert_ids(ids)?);
        }
        Ok(n)
    }

    /// Remove every row from `tx`; the number of quads that were there. A row whose four
    /// terms all have valid kept ids is removed by its ids, and any other by its terms.
    pub fn remove(&self, tx: &mut sparkles::Transaction<'_>, epoch: u64) -> Result<u32> {
        let stamp = Stamp {
            uid: tx.vocab_uid(),
            epoch,
        };
        // per distinct term: not looked at yet, or its kept id if it has one
        let (mut inline, mut heap) = ([None; INLINE], Vec::new());
        let known = scratch(self.handles.len(), None, &mut inline, &mut heap);
        let mut n = 0;
        for r in 0..self.rows {
            let slots = self.quad_slots(r)?;
            let mut ids = [Id::DEFAULT_GRAPH; 4];
            let mut all = true;
            for (id, slot) in ids.iter_mut().zip(slots) {
                let i = slot as usize - 1;
                let kept = *known[i].get_or_insert_with(|| {
                    let h = &self.handles[i];
                    match &h.cell {
                        Cell::DefaultGraph => Some(Id::DEFAULT_GRAPH),
                        Cell::Term(_) => h.cached(stamp),
                    }
                });
                match kept {
                    Some(k) => *id = k,
                    None => all = false,
                }
            }
            n += u32::from(if all {
                tx.remove_ids(ids)?
            } else {
                tx.remove(self.quad(r)?.as_ref())?
            });
        }
        Ok(n)
    }

    /// Whether `snap` has the quad of each row, as a bit array: bit `r % 32` of word
    /// `r / 32` is set when row `r` is there. A row that needs the general pattern match
    /// is answered by it, and the others are looked up together, in the order of the index.
    pub fn contains_all(&self, snap: &Arc<Snapshot>, epoch: u64) -> Result<Vec<u32>> {
        let mut found = vec![0u32; self.rows.div_ceil(32)];
        let mut quads = Vec::new();
        for r in 0..self.rows {
            quads.push(match self.probe(r, snap, epoch)? {
                Probe::Quad(ids) => Some(ids),
                Probe::Absent => None,
                Probe::Pattern => {
                    let there = sparkles::embed::contains_in(snap, &self.pattern(r)?)?;
                    found[r / 32] |= u32::from(there) << (r % 32);
                    None
                }
            });
        }
        for (r, there) in snap.contains_all(&quads)?.into_iter().enumerate() {
            found[r / 32] |= u32::from(there) << (r % 32);
        }
        Ok(found)
    }

    /// Whether `snap` has the quad of row `r`, looked up through the kept ids where they
    /// are valid. Returns `None` when the lookup needs the general pattern match.
    pub fn contains(&self, r: usize, snap: &Snapshot, epoch: u64) -> Result<Option<bool>> {
        match self.probe(r, snap, epoch)? {
            Probe::Quad(ids) => snap.contains(&ids).map(Some),
            Probe::Absent => Ok(Some(false)),
            Probe::Pattern => Ok(None),
        }
    }

    /// The lookup that tells whether `snap` has the quad of row `r`.
    fn probe(&self, r: usize, snap: &Snapshot, epoch: u64) -> Result<Probe> {
        let hs = self.quad_handles(r)?;
        if hs.iter().any(|h| !h.keep)
            || (snap.union_default_graph && matches!(hs[3].cell, Cell::DefaultGraph))
        {
            return Ok(Probe::Pattern);
        }
        let stamp = Stamp {
            uid: snap.generation.uid,
            epoch,
        };
        let mut ids = [Id::DEFAULT_GRAPH; 4];
        for (id, h) in ids.iter_mut().zip(hs) {
            *id = match h.find(snap, stamp) {
                Some(id) => id,
                None => return Ok(Probe::Absent),
            };
        }
        Ok(Probe::Quad(ids))
    }
}

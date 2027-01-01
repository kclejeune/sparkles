//! The batch encoding of P04 §2.4: RDF terms in both directions, as byte batches.
//!
//! A string is a LEB128 length followed by UTF-8 bytes, and integers are little-endian.
//! A term starts with a tag byte:
//!
//! | tag | term | payload |
//! |---|---|---|
//! | 0 | none (a wildcard in a pattern) | |
//! | 1 | IRI | string |
//! | 2 | blank node | label |
//! | 3 | `xsd:string` literal | lexical form |
//! | 4 | language-tagged string | lexical form, language tag |
//! | 5 | directional language-tagged string | lexical form, language tag, direction (0 `ltr`, 1 `rtl`) |
//! | 6 | literal of a common datatype | lexical form, index into [`DATATYPES`] |
//! | 7 | literal of another datatype | lexical form, datatype IRI |
//! | 8 | triple term | subject, predicate, object |
//! | 9 | the default graph | |
//! | 10 | the union graph (`urn:x-arq:UnionGraph`) | |
//! | 11 | a repeat of an earlier term of the batch | its position, LEB128 |
//!
//! Positions for tag 11 count the terms of a batch at its top level whose tag is 1 to 8,
//! from 0; terms inside a triple term and tags 0, 9, 10 and 11 take no position.
//!
//! Results go the other way as row batches ([`RowWriter`]): a header, the terms that
//! appear for the first time, then the rows as 32-bit cells that index the result's term
//! table (0 is unbound).

use oxrdf::{
    BaseDirection, BlankNode, Literal, LiteralRef, NamedNode, NamedNodeRef, NamedOrBlankNode,
    NamedOrBlankNodeRef, Term, TermRef, Triple,
};
use rustc_hash::FxBuildHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Stop after the row that crosses the target. A single large term stays intact.
pub(crate) const MAX_BATCH_BYTES: usize = 1 << 20;

/// The version of the encoding, which the Kotlin side checks when it loads the library.
pub const ENCODING_VERSION: u32 = 1;

pub const NONE: u8 = 0;
pub const IRI: u8 = 1;
pub const BNODE: u8 = 2;
pub const STRING: u8 = 3;
pub const LANG: u8 = 4;
pub const DIR_LANG: u8 = 5;
pub const COMMON: u8 = 6;
pub const TYPED: u8 = 7;
pub const TRIPLE: u8 = 8;
pub const DEFAULT_GRAPH: u8 = 9;
pub const UNION_GRAPH: u8 = 10;
pub const REPEAT: u8 = 11;

/// Operations of a write batch.
pub const OP_ADD: u8 = 1;
pub const OP_DELETE: u8 = 2;

/// Row batches start a new term table (both sides forget the terms sent before).
pub const FLAG_RESTART: u8 = 1;

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
pub const UNION_GRAPH_IRI: &str = "urn:x-arq:UnionGraph";
pub const DEFAULT_GRAPH_IRI: &str = "urn:x-arq:DefaultGraph";

/// The datatypes of tag 6, by index. The Kotlin side has the same table.
pub const DATATYPES: [&str; 24] = [
    "http://www.w3.org/2001/XMLSchema#integer",
    "http://www.w3.org/2001/XMLSchema#decimal",
    "http://www.w3.org/2001/XMLSchema#double",
    "http://www.w3.org/2001/XMLSchema#float",
    "http://www.w3.org/2001/XMLSchema#boolean",
    "http://www.w3.org/2001/XMLSchema#dateTime",
    "http://www.w3.org/2001/XMLSchema#date",
    "http://www.w3.org/2001/XMLSchema#time",
    "http://www.w3.org/2001/XMLSchema#duration",
    "http://www.w3.org/2001/XMLSchema#dayTimeDuration",
    "http://www.w3.org/2001/XMLSchema#yearMonthDuration",
    "http://www.w3.org/2001/XMLSchema#long",
    "http://www.w3.org/2001/XMLSchema#int",
    "http://www.w3.org/2001/XMLSchema#short",
    "http://www.w3.org/2001/XMLSchema#byte",
    "http://www.w3.org/2001/XMLSchema#nonNegativeInteger",
    "http://www.w3.org/2001/XMLSchema#positiveInteger",
    "http://www.w3.org/2001/XMLSchema#nonPositiveInteger",
    "http://www.w3.org/2001/XMLSchema#negativeInteger",
    "http://www.w3.org/2001/XMLSchema#unsignedLong",
    "http://www.w3.org/2001/XMLSchema#unsignedInt",
    "http://www.w3.org/2001/XMLSchema#gYear",
    "http://www.w3.org/2001/XMLSchema#anyURI",
    "http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON",
];

fn datatype_index(iri: &str) -> Option<u8> {
    if !(iri.starts_with(XSD) || iri.starts_with(RDF)) {
        return None;
    }
    DATATYPES.iter().position(|d| *d == iri).map(|i| i as u8)
}

/// A decoding error: the batch does not follow the encoding.
#[derive(Debug)]
pub struct Malformed(pub String);

impl std::fmt::Display for Malformed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "malformed batch: {}", self.0)
    }
}

#[cold]
#[inline(never)]
fn bad(m: impl Into<String>) -> Malformed {
    Malformed(m.into())
}

// ---------------------------------------------------------------------- writing ----

// Size a term with the same encoder used to write it. In particular an external
// blank-node label may be much longer than its stored name.
trait TermSink {
    fn push(&mut self, byte: u8);
    fn extend_from_slice(&mut self, bytes: &[u8]);
}

impl TermSink for Vec<u8> {
    fn push(&mut self, byte: u8) {
        Vec::push(self, byte);
    }
    fn extend_from_slice(&mut self, bytes: &[u8]) {
        Vec::extend_from_slice(self, bytes);
    }
}

impl TermSink for usize {
    fn push(&mut self, _: u8) {
        *self += 1;
    }
    fn extend_from_slice(&mut self, bytes: &[u8]) {
        *self += bytes.len();
    }
}

pub fn write_term(buf: &mut Vec<u8>, t: &Term, label: &dyn Fn(&str) -> Option<Arc<str>>) {
    encode_term(buf, t, label);
}

fn put_len(buf: &mut impl TermSink, mut n: u64) {
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            buf.push(b);
            return;
        }
        buf.push(b | 0x80);
    }
}

fn put_str(buf: &mut impl TermSink, s: &str) {
    put_len(buf, s.len() as u64);
    buf.extend_from_slice(s.as_bytes());
}

/// Write a term. `label` gives the label a blank node is sent with (the binding's label
/// table), given its stored label.
fn encode_term(buf: &mut impl TermSink, t: &Term, label: &dyn Fn(&str) -> Option<Arc<str>>) {
    match t {
        Term::NamedNode(n) => {
            buf.push(IRI);
            put_str(buf, n.as_str());
        }
        Term::BlankNode(b) => write_bnode(buf, b, label),
        Term::Literal(l) => write_literal(buf, l),
        Term::Triple(tr) => write_triple(buf, tr, label),
    }
}

fn write_bnode(buf: &mut impl TermSink, b: &BlankNode, label: &dyn Fn(&str) -> Option<Arc<str>>) {
    buf.push(BNODE);
    match label(b.as_str()) {
        Some(l) => put_str(buf, &l),
        None => put_str(buf, b.as_str()),
    }
}

fn write_triple(buf: &mut impl TermSink, tr: &Triple, label: &dyn Fn(&str) -> Option<Arc<str>>) {
    buf.push(TRIPLE);
    match &tr.subject {
        NamedOrBlankNode::NamedNode(n) => {
            buf.push(IRI);
            put_str(buf, n.as_str());
        }
        NamedOrBlankNode::BlankNode(b) => write_bnode(buf, b, label),
    }
    buf.push(IRI);
    put_str(buf, tr.predicate.as_str());
    encode_term(buf, &tr.object, label);
}

fn write_literal(buf: &mut impl TermSink, l: &Literal) {
    if let Some(lang) = l.language() {
        match l.direction() {
            Some(d) => {
                buf.push(DIR_LANG);
                put_str(buf, l.value());
                put_str(buf, lang);
                buf.push(match d {
                    BaseDirection::Ltr => 0,
                    BaseDirection::Rtl => 1,
                });
            }
            None => {
                buf.push(LANG);
                put_str(buf, l.value());
                put_str(buf, lang);
            }
        }
        return;
    }
    let dt = l.datatype().as_str();
    if dt == "http://www.w3.org/2001/XMLSchema#string" {
        buf.push(STRING);
        put_str(buf, l.value());
    } else if let Some(i) = datatype_index(dt) {
        buf.push(COMMON);
        put_str(buf, l.value());
        buf.push(i);
    } else {
        buf.push(TYPED);
        put_str(buf, l.value());
        put_str(buf, dt);
    }
}

/// A graph term of a row: the default graph has a tag of its own.
pub enum Cell<'a> {
    Term(&'a Term),
    DefaultGraph,
}

/// Credit for dictionaries retained between batches of all results on one dataset.
/// A batch being encoded may exceed this limit. It is then self-contained next time.
#[derive(Debug)]
pub(crate) struct TermBudget {
    limit: usize,
    used: AtomicUsize,
}

impl TermBudget {
    pub(crate) fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit: limit.max(1),
            used: AtomicUsize::new(0),
        })
    }

    #[cfg(test)]
    pub(crate) fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }
}

pub struct TermTable<K> {
    index: hashbrown::HashMap<K, u32, FxBuildHasher>,
    // The dictionary spans deliveries. Its backing retires before its own credit.
    index_credit: Option<OutputReservation>,
    budget: Option<Arc<TermBudget>>,
    retained: usize,
    restart: bool,
    limit: usize,
    stream_target: Option<u64>,
}

impl<K> TermTable<K> {
    pub fn new(limit: usize) -> Self {
        Self {
            index: hashbrown::HashMap::default(),
            index_credit: None,
            budget: None,
            retained: 0,
            restart: false,
            limit: limit.max(1),
            stream_target: None,
        }
    }

    pub(crate) fn shared(budget: &Arc<TermBudget>) -> Self {
        let mut table = Self::new(budget.limit);
        table.budget = Some(budget.clone());
        table
    }

    pub(crate) fn streaming(budget: &Arc<TermBudget>, max_memory_bytes: Option<u64>) -> Self {
        let mut table = Self::shared(budget);
        // Aim for at most an eighth each for the wire batch and the index. UniFFI
        // can need four wire copies in total, and rehashing holds both arrays.
        // A row is indivisible and all allocations still require actual credit.
        table.stream_target = max_memory_bytes.map(|bytes| (bytes / 8).max(1));
        table
    }

    fn index_full(&self) -> bool {
        self.stream_target.is_some_and(|target| {
            self.index_credit
                .as_ref()
                .is_some_and(|credit| credit.bytes() >= target)
        })
    }

    fn release(&mut self) {
        if self.retained != 0 {
            if let Some(budget) = &self.budget {
                budget.used.fetch_sub(self.retained, Ordering::Relaxed);
            }
            self.retained = 0;
        }
    }

    // Charge once per batch, never per term. The receiver keeps the current row
    // buffer until consumed and discards its dictionary on the next restart flag.
    fn retain_batch(&mut self) {
        let size = self.index.len();
        let Some(budget) = &self.budget else { return };
        let extra = size - self.retained;
        if size < self.limit
            && !self.index_full()
            && (extra == 0
                || budget
                    .used
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                        used.checked_add(extra).filter(|total| *total <= self.limit)
                    })
                    .is_ok())
        {
            self.retained = size;
            return;
        }
        self.release();
        self.index = hashbrown::HashMap::default();
        self.index_credit = None;
        self.restart = true;
    }
}

impl<K> Drop for TermTable<K> {
    fn drop(&mut self) {
        self.release();
    }
}

/// The key of a term of a graph result, `None` for the default graph. It hashes as its
/// borrowed form [`GraphProbe`] does, so a table is probed without a copy of the term.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphKey(Option<OwnedTerm>);

/// A borrowed [`GraphKey`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphProbe<'a>(pub Option<TermRef<'a>>);

fn hash_named_or_blank<H: Hasher>(n: NamedOrBlankNodeRef<'_>, h: &mut H) {
    match n {
        NamedOrBlankNodeRef::NamedNode(n) => {
            h.write_u8(0);
            n.as_str().hash(h);
        }
        NamedOrBlankNodeRef::BlankNode(b) => {
            h.write_u8(1);
            b.as_str().hash(h);
        }
    }
}

/// A hash of a term that depends only on what the term is, the same for a term and its
/// borrowed form.
fn hash_term_ref<H: Hasher>(t: TermRef<'_>, h: &mut H) {
    match t {
        TermRef::NamedNode(n) => hash_named_or_blank(n.into(), h),
        TermRef::BlankNode(b) => hash_named_or_blank(b.into(), h),
        TermRef::Literal(l) => {
            h.write_u8(2);
            l.value().hash(h);
            l.datatype().as_str().hash(h);
            l.language().hash(h);
            h.write_u8(match l.direction() {
                None => 0,
                Some(BaseDirection::Ltr) => 1,
                Some(BaseDirection::Rtl) => 2,
            });
        }
        TermRef::Triple(tr) => {
            h.write_u8(3);
            hash_named_or_blank(tr.subject.as_ref(), h);
            tr.predicate.as_str().hash(h);
            hash_term_ref(tr.object.as_ref(), h);
        }
    }
}

impl Hash for GraphProbe<'_> {
    fn hash<H: Hasher>(&self, h: &mut H) {
        match self.0 {
            None => h.write_u8(0xff),
            Some(t) => hash_term_ref(t, h),
        }
    }
}

impl Hash for GraphKey {
    fn hash<H: Hasher>(&self, h: &mut H) {
        GraphProbe(self.0.as_ref().map(|t| t.as_term().as_ref())).hash(h)
    }
}

impl hashbrown::Equivalent<GraphKey> for GraphProbe<'_> {
    fn equivalent(&self, key: &GraphKey) -> bool {
        self.0 == key.0.as_ref().map(|t| t.as_term().as_ref())
    }
}

/// Builds one row batch:
///
/// ```text
/// u8   version
/// u8   flags          bit 0: the term table restarts at this batch
/// u32  new terms      then that many terms
/// u32  rows
/// u16  columns
/// u32  cells[rows × columns]   0 = unbound, n = term n − 1 of the table
/// ```
pub struct RowWriter<'t, K> {
    table: &'t mut TermTable<K>,
    flags: u8,
    terms: Vec<u8>,
    new_terms: u32,
    cells: Vec<u32>,
    columns: u16,
    rows: u32,
    finished: bool,
}

impl<'t, K: Hash + Eq> RowWriter<'t, K> {
    pub fn new(table: &'t mut TermTable<K>, columns: u16) -> RowWriter<'t, K> {
        let mut flags = 0;
        if std::mem::take(&mut table.restart) || table.index.len() >= table.limit {
            table.release();
            table.index.clear();
            flags |= FLAG_RESTART;
        }
        RowWriter {
            table,
            flags,
            terms: Vec::new(),
            new_terms: 0,
            cells: Vec::new(),
            columns,
            rows: 0,
            finished: false,
        }
    }

    /// The cell of a term: its index in the table, plus one. `term` is called only for
    /// a key the table does not have yet, and `None` from it is an unbound cell.
    pub fn cell(
        &mut self,
        key: K,
        term: impl FnOnce() -> Option<Term>,
        label: &dyn Fn(&str) -> Option<Arc<str>>,
    ) -> u32 {
        if let Some(i) = self.table.index.get(&key) {
            return i + 1;
        }
        let Some(t) = term() else { return 0 };
        write_term(&mut self.terms, &t, label);
        self.add(key)
    }

    /// The cell of the default graph.
    pub fn default_graph(&mut self, key: K) -> u32 {
        if let Some(i) = self.table.index.get(&key) {
            return i + 1;
        }
        self.terms.push(DEFAULT_GRAPH);
        self.add(key)
    }

    fn add(&mut self, key: K) -> u32 {
        let i = self.table.index.len() as u32;
        self.table.index.insert(key, i);
        self.new_terms += 1;
        i + 1
    }

    /// Add a row of cells (as [`cell`](Self::cell) returns them).
    pub fn push_row(&mut self, cells: &[u32]) {
        debug_assert_eq!(cells.len(), self.columns as usize);
        self.cells.extend_from_slice(cells);
        self.rows += 1;
    }

    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// The bytes of terms and cells so far, to stop a batch at a size.
    pub fn bytes(&self) -> usize {
        self.terms.len() + self.cells.len() * 4
    }

    pub fn finish(mut self) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + self.bytes());
        out.push(ENCODING_VERSION as u8);
        out.push(self.flags);
        out.extend_from_slice(&self.new_terms.to_le_bytes());
        out.extend_from_slice(&self.terms);
        out.extend_from_slice(&self.rows.to_le_bytes());
        out.extend_from_slice(&self.columns.to_le_bytes());
        for c in &self.cells {
            out.extend_from_slice(&c.to_le_bytes());
        }
        self.table.retain_batch();
        self.finished = true;
        out
    }
}

impl<K> Drop for RowWriter<'_, K> {
    fn drop(&mut self) {
        if !self.finished {
            // A refused batch has definitions the decoder never saw.
            self.table.release();
            self.table.index = hashbrown::HashMap::default();
            self.table.index_credit = None;
            self.table.restart = true;
        }
    }
}

use sparkles::sparql::output::{OutputBudget, OutputReservation, OwnedTerm};

pub(crate) type SelectWriter<'a> = QueryWriter<'a, u64>;
pub(crate) type GraphWriter<'a> = QueryWriter<'a, GraphKey>;

/// Eager and streamed bindings use the same query account through delivery.
pub(crate) struct QueryWriter<'a, K> {
    rows: RowWriter<'a, K>,
    budget: Option<OutputBudget>,
    credit: Option<OutputReservation>,
}

fn grow<T>(
    buffer: &mut Vec<T>,
    extra: usize,
    credit: &mut OutputReservation,
) -> sparkles::Result<()> {
    let required = buffer.len() + extra;
    if required <= buffer.capacity() {
        return Ok(());
    }
    let capacity = required.max(buffer.capacity().saturating_mul(2)).max(8);
    let old = buffer.capacity() * size_of::<T>();
    // Reallocation can hold both buffers concurrently.
    credit.grow_to(credit.bytes() + (capacity * size_of::<T>()) as u64)?;
    buffer
        .try_reserve_exact(capacity - buffer.len())
        .map_err(|_| sparkles::Error::invalid("cannot allocate query buffer"))?;
    credit.release_to(credit.bytes() - old as u64)
}

impl<'a, K: Hash + Eq> QueryWriter<'a, K> {
    pub(crate) fn new(table: &'a mut TermTable<K>, columns: u16) -> Self {
        Self {
            rows: RowWriter::new(table, columns),
            budget: None,
            credit: None,
        }
    }

    pub(crate) fn full(&self, limit: u32) -> bool {
        let table = &self.rows.table;
        self.rows.rows() >= limit
            || self.rows.bytes() >= MAX_BATCH_BYTES
            || table
                .stream_target
                .is_some_and(|target| self.rows.bytes() as u64 >= target)
            || table.index_full()
    }

    pub(crate) fn admit(&mut self, budget: OutputBudget) -> sparkles::Result<()> {
        if self.credit.is_none() {
            self.credit = Some(budget.reserve(0)?);
            self.budget = Some(budget);
        }
        Ok(())
    }

    pub(crate) fn finish(mut self) -> sparkles::Result<crate::Delivery<Vec<u8>>> {
        if let Some(credit) = &mut self.credit {
            credit.grow_to(credit.bytes() + (12 + self.rows.bytes()) as u64)?;
        }
        let payload = self.rows.finish();
        if let Some(credit) = &mut self.credit {
            // Both temporary arrays have now been freed.
            credit.release_to(payload.capacity() as u64)?;
        }
        Ok(crate::Delivery {
            payload,
            credit: self.credit,
        })
    }
}

impl<K: Hash + Eq> RowWriter<'_, K> {
    fn reserve_key(&mut self, budget: &OutputBudget) -> sparkles::Result<()> {
        let table = &mut self.table;
        if table.index.len() < table.index.capacity() {
            return Ok(());
        }
        // hashbrown doubles the bucket array at its load limit. Admit both
        // arrays and the control bytes, then settle to its actual allocation.
        let old = table.index.allocation_size();
        let extra = (old * 2).max(4 * (size_of::<(K, u32)>() + 1) + 32);
        let credit = match &mut table.index_credit {
            Some(credit) => credit,
            None => table.index_credit.insert(budget.reserve(old as u64)?),
        };
        credit.grow_to((old + extra) as u64)?;
        table
            .index
            .try_reserve(1)
            .map_err(|_| sparkles::Error::invalid("cannot allocate query term dictionary"))?;
        credit.release_to(table.index.allocation_size() as u64)
    }
}

impl SelectWriter<'_> {
    /// Write directly into the admitted cells, without a second row-sized vector.
    pub(crate) fn row(
        &mut self,
        mut key: impl FnMut(usize) -> sparkles::Result<Option<u64>>,
        mut decode: impl FnMut(usize, u64) -> sparkles::Result<Option<OwnedTerm>>,
        label: &dyn Fn(&str) -> Option<Arc<str>>,
    ) -> sparkles::Result<()> {
        let credit = self.credit.as_mut().expect("admitted SELECT");
        let w = &mut self.rows;
        grow(&mut w.cells, usize::from(w.columns), credit)?;
        for column in 0..usize::from(w.columns) {
            let cell = if let Some(id) = key(column)? {
                if let Some(i) = w.table.index.get(&id) {
                    i + 1
                } else if let Some(term) = decode(column, id)? {
                    let mut bytes = 0usize;
                    encode_term(&mut bytes, term.as_term(), label);
                    grow(&mut w.terms, bytes, credit)?;
                    write_term(&mut w.terms, term.as_term(), label);
                    w.reserve_key(self.budget.as_ref().expect("admitted SELECT"))?;
                    w.add(id)
                } else {
                    0
                }
            } else {
                0
            };
            w.cells.push(cell);
        }
        w.rows += 1;
        Ok(())
    }
}

impl GraphWriter<'_> {
    pub(crate) fn row(
        &mut self,
        cells: [Option<TermRef<'_>>; 4],
        label: &dyn Fn(&str) -> Option<Arc<str>>,
    ) -> sparkles::Result<()> {
        let budget = self.budget.as_ref().expect("admitted graph");
        let credit = self.credit.as_mut().expect("admitted graph");
        let w = &mut self.rows;
        grow(&mut w.cells, cells.len(), credit)?;
        for cell in cells {
            let slot = if let Some(i) = w.table.index.get(&GraphProbe(cell)) {
                i + 1
            } else {
                w.reserve_key(budget)?;
                let key = cell.map(|t| budget.copy_term(t)).transpose()?;
                if let Some(term) = &key {
                    let mut bytes = 0;
                    encode_term(&mut bytes, term.as_term(), label);
                    grow(&mut w.terms, bytes, credit)?;
                    write_term(&mut w.terms, term.as_term(), label);
                } else {
                    grow(&mut w.terms, 1, credit)?;
                    w.terms.push(DEFAULT_GRAPH);
                }
                w.add(GraphKey(key))
            };
            w.cells.push(slot);
        }
        w.rows += 1;
        Ok(())
    }
}

/// An empty batch of `columns` columns.
pub fn empty_batch(columns: u16) -> Vec<u8> {
    let mut out = vec![ENCODING_VERSION as u8, 0];
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&columns.to_le_bytes());
    out
}

// ---------------------------------------------------------------------- reading ----

/// One item of an incoming batch.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// a wildcard
    None,
    DefaultGraph,
    UnionGraph,
    Term(Term),
}

/// One item of a pattern whose text stays in the batch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Borrowed<'a> {
    /// a wildcard
    None,
    DefaultGraph,
    UnionGraph,
    /// an IRI, or a literal without a language tag
    Term(TermRef<'a>),
}

/// One item of an incoming batch whose reader keeps the batch's terms, such as a batch
/// of probes: a term arrives once, and a repeat names it by its index among the terms
/// written in full at the top level.
#[derive(Clone, Debug, PartialEq)]
pub enum Indexed {
    /// a wildcard
    None,
    DefaultGraph,
    UnionGraph,
    /// a term written in full, which takes the next index
    First(Term),
    /// the term at this index
    Repeat(usize),
}

/// Reads the terms of an incoming batch. `resolve` maps a blank node label the caller
/// sent to the stored label it stands for, if any (the binding's label table).
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    /// Where each term written in full at the top level starts, for the repeats of it.
    /// A repeat reads the term again from there, so a batch without repeats, such as
    /// a pattern, keeps no second copy of its terms.
    seen: Vec<usize>,
    resolve: &'a dyn Fn(&str) -> Option<BlankNode>,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8], resolve: &'a dyn Fn(&str) -> Option<BlankNode>) -> Reader<'a> {
        Reader {
            buf,
            pos: 0,
            seen: Vec::new(),
            resolve,
        }
    }

    #[cfg(test)]
    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    pub fn at_end(&self) -> bool {
        self.pos >= self.buf.len()
    }

    pub fn byte(&mut self) -> Result<u8, Malformed> {
        let b = *self
            .buf
            .get(self.pos)
            .ok_or_else(|| bad("unexpected end"))?;
        self.pos += 1;
        Ok(b)
    }

    /// A length or a position, which must fit the address space.
    fn index(&mut self) -> Result<usize, Malformed> {
        usize::try_from(self.len()?).map_err(|_| bad("length too long"))
    }

    fn len(&mut self) -> Result<u64, Malformed> {
        let mut n: u64 = 0;
        let mut shift = 0;
        loop {
            let b = self.byte()?;
            // a tenth byte holds the one bit left of 64, and there is no eleventh
            if shift >= 64 || (shift == 63 && b & 0x7f > 1) {
                return Err(bad("length too long"));
            }
            n |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(n);
            }
            shift += 7;
        }
    }

    pub fn string(&mut self) -> Result<&'a str, Malformed> {
        let n = self.index()?;
        let end = self
            .pos
            .checked_add(n)
            .filter(|e| *e <= self.buf.len())
            .ok_or_else(|| bad("string past the end"))?;
        let s = std::str::from_utf8(&self.buf[self.pos..end]).map_err(|_| bad("not UTF-8"))?;
        self.pos = end;
        Ok(s)
    }

    /// The next item of the batch.
    pub fn item(&mut self) -> Result<Item, Malformed> {
        let tag = self.byte()?;
        Ok(match tag {
            NONE => Item::None,
            DEFAULT_GRAPH => Item::DefaultGraph,
            UNION_GRAPH => Item::UnionGraph,
            REPEAT => {
                let i = self.index()?;
                let at = *self
                    .seen
                    .get(i)
                    .ok_or_else(|| bad(format!("repeat of term {i}, which is not there")))?;
                let after = std::mem::replace(&mut self.pos, at);
                let tag = self.byte()?;
                let t = self.term_of(tag);
                self.pos = after;
                Item::Term(t?)
            }
            _ => {
                let at = self.pos - 1;
                let t = self.term_of(tag)?;
                self.seen.push(at);
                Item::Term(t)
            }
        })
    }

    /// The next item of a pattern without a copy of its text. `None` when the item is of a
    /// kind that needs an owned term, which are blank nodes, tagged and composite literals,
    /// triple terms and repeats, or when it is malformed. The caller then reads the pattern
    /// again with [`item`](Self::item), which decodes it or reports what is wrong.
    pub fn borrowed(&mut self) -> Option<Borrowed<'a>> {
        let tag = self.byte().ok()?;
        let typed = |v: &'a str, datatype: &'a str| {
            (!sparkles::sparql::cdt::is_cdt(datatype))
                .then(|| LiteralRef::new_typed_literal(v, NamedNodeRef::new_unchecked(datatype)))
        };
        Some(match tag {
            NONE => Borrowed::None,
            DEFAULT_GRAPH => Borrowed::DefaultGraph,
            UNION_GRAPH => Borrowed::UnionGraph,
            IRI => Borrowed::Term(NamedNodeRef::new_unchecked(self.string().ok()?).into()),
            STRING => Borrowed::Term(LiteralRef::new_simple_literal(self.string().ok()?).into()),
            COMMON => {
                let v = self.string().ok()?;
                let i = self.byte().ok()? as usize;
                Borrowed::Term(typed(v, DATATYPES.get(i).copied()?)?.into())
            }
            TYPED => {
                let v = self.string().ok()?;
                Borrowed::Term(typed(v, self.string().ok()?)?.into())
            }
            _ => return None,
        })
    }

    /// The next item of the batch, for a caller that keeps the terms it has read. A
    /// repeat is not decoded again.
    pub fn indexed(&mut self) -> Result<Indexed, Malformed> {
        let tag = self.byte()?;
        Ok(match tag {
            NONE => Indexed::None,
            DEFAULT_GRAPH => Indexed::DefaultGraph,
            UNION_GRAPH => Indexed::UnionGraph,
            REPEAT => {
                let i = self.index()?;
                if i >= self.seen.len() {
                    return Err(bad(format!("repeat of term {i}, which is not there")));
                }
                Indexed::Repeat(i)
            }
            _ => {
                let at = self.pos - 1;
                let t = self.term_of(tag)?;
                self.seen.push(at);
                Indexed::First(t)
            }
        })
    }

    fn term_of(&mut self, mut tag: u8) -> Result<Term, Malformed> {
        // Only the object may itself be a triple. Keep its parents off the host's
        // call stack, including when the input is a long run of TRIPLE tags.
        let mut parents = Vec::new();
        while tag == TRIPLE {
            if parents.len() == sparkles::nesting::MAX_TRIPLE_TERMS {
                return Err(bad("triple term nesting limit exceeded"));
            }
            let subject = match self.byte()? {
                IRI => NamedOrBlankNode::NamedNode(NamedNode::new_unchecked(self.string()?)),
                BNODE => NamedOrBlankNode::BlankNode(self.bnode()?),
                _ => return Err(bad("a triple term's subject is an IRI or a blank node")),
            };
            if self.byte()? != IRI {
                return Err(bad("a triple term's predicate is an IRI"));
            }
            parents.push((subject, NamedNode::new_unchecked(self.string()?)));
            tag = self.byte()?;
        }
        let mut term = self.atomic_term(tag)?;
        for (subject, predicate) in parents.into_iter().rev() {
            term = Triple::new(subject, predicate, term).into();
        }
        Ok(term)
    }

    fn atomic_term(&mut self, tag: u8) -> Result<Term, Malformed> {
        match tag {
            // Jena accepts any string as an IRI, relative ones included, and so does the
            // store; the parsers are where IRIs are checked
            IRI => Ok(NamedNode::new_unchecked(self.string()?).into()),
            BNODE => Ok(self.bnode()?.into()),
            STRING => Ok(Literal::new_simple_literal(self.string()?).into()),
            LANG => {
                let v = self.string()?;
                let l = self.string()?;
                Literal::new_language_tagged_literal(v, l)
                    .map(Term::Literal)
                    .map_err(|e| bad(format!("language tag {l:?}: {e}")))
            }
            DIR_LANG => {
                let v = self.string()?;
                let l = self.string()?;
                let d = match self.byte()? {
                    0 => BaseDirection::Ltr,
                    1 => BaseDirection::Rtl,
                    d => return Err(bad(format!("direction {d}"))),
                };
                Literal::new_directional_language_tagged_literal(v, l, d)
                    .map(Term::Literal)
                    .map_err(|e| bad(format!("language tag {l:?}: {e}")))
            }
            COMMON => {
                let v = self.string()?;
                let i = self.byte()? as usize;
                let dt = DATATYPES
                    .get(i)
                    .ok_or_else(|| bad(format!("datatype index {i}")))?;
                Ok(Literal::new_typed_literal(v, NamedNode::new_unchecked(*dt)).into())
            }
            TYPED => {
                let v = self.string()?;
                let dt = NamedNode::new_unchecked(self.string()?);
                Ok(Literal::new_typed_literal(v, dt).into())
            }
            t => Err(bad(format!("tag {t}"))),
        }
    }

    fn bnode(&mut self) -> Result<BlankNode, Malformed> {
        let label = self.string()?;
        if let Some(b) = (self.resolve)(label) {
            return Ok(b);
        }
        BlankNode::new(label).map_err(|e| bad(format!("blank node label {label:?}: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triple_terms_are_bounded_on_the_wire() {
        let tags = vec![TRIPLE; 100_000];
        assert!(Reader::new(&tags, &|_| None).item().is_err());

        let parent = [TRIPLE, IRI, 1, b's', IRI, 1, b'p'];
        let mut bytes = parent.repeat(sparkles::nesting::MAX_TRIPLE_TERMS);
        bytes.extend([STRING, 0]);
        let mut reader = Reader::new(&bytes, &|_| None);
        assert!(matches!(reader.item(), Ok(Item::Term(Term::Triple(_)))));
        assert!(reader.at_end());

        let over = [parent.as_slice(), &bytes].concat();
        let deep = parent.repeat(100_000);
        for error in [
            Reader::new(&over, &|_| None).item().unwrap_err(),
            Reader::new(&deep, &|_| None).indexed().unwrap_err(),
        ] {
            assert_eq!(error.0, "triple term nesting limit exceeded");
        }
    }

    /// A length takes at most ten bytes, and the tenth holds one bit. A longer or larger
    /// one is refused and not cut down to 64 bits.
    #[test]
    fn a_length_that_overflows_is_refused() {
        let read = |bytes: &[u8]| Reader::new(bytes, &|_| None).len();
        assert_eq!(read(&[0x05]).unwrap(), 5);
        assert_eq!(read(&[0x80, 0x01]).unwrap(), 128);
        let mut max = vec![0xff; 9];
        max.push(0x01);
        assert_eq!(read(&max).unwrap(), u64::MAX);
        let mut over = vec![0x80; 9];
        over.push(0x02);
        assert!(read(&over).is_err());
        let mut eleven = vec![0x80; 10];
        eleven.push(0x01);
        assert!(read(&eleven).is_err());
        // a string whose length overflows is refused as well
        let mut text = vec![STRING];
        text.extend(&over);
        text.push(b'x');
        assert!(Reader::new(&text, &|_| None).item().is_err());
    }

    fn every_kind() -> Vec<Term> {
        let mut terms: Vec<Term> = vec![
            NamedNode::new_unchecked("http://ex.org/a").into(),
            BlankNode::new_unchecked("x1").into(),
            Literal::new_simple_literal("plain é").into(),
            Literal::new_language_tagged_literal_unchecked("chat", "fr").into(),
            Literal::new_directional_language_tagged_literal_unchecked(
                "שלום",
                "he",
                BaseDirection::Rtl,
            )
            .into(),
            Literal::new_typed_literal("x", NamedNode::new_unchecked("http://ex.org/dt")).into(),
        ];
        for dt in DATATYPES {
            terms.push(Literal::new_typed_literal("1", NamedNode::new_unchecked(dt)).into());
        }
        terms.push(
            Triple::new(
                BlankNode::new_unchecked("t"),
                NamedNode::new_unchecked("http://ex.org/p"),
                Triple::new(
                    NamedNode::new_unchecked("http://ex.org/s"),
                    NamedNode::new_unchecked("http://ex.org/p"),
                    Literal::from(3),
                ),
            )
            .into(),
        );
        terms
    }

    #[test]
    fn terms_round_trip() {
        let terms = every_kind();
        let mut buf = Vec::new();
        for t in &terms {
            write_term(&mut buf, t, &|_| None);
        }
        // a repeat of the first and the third term, and the special items
        buf.push(REPEAT);
        put_len(&mut buf, 0);
        buf.push(REPEAT);
        put_len(&mut buf, 2);
        buf.extend([NONE, DEFAULT_GRAPH, UNION_GRAPH]);
        let none = |_: &str| None;
        let mut r = Reader::new(&buf, &none);
        for t in &terms {
            assert_eq!(r.item().unwrap(), Item::Term(t.clone()));
        }
        assert_eq!(r.item().unwrap(), Item::Term(terms[0].clone()));
        assert_eq!(r.item().unwrap(), Item::Term(terms[2].clone()));
        assert_eq!(r.item().unwrap(), Item::None);
        assert_eq!(r.item().unwrap(), Item::DefaultGraph);
        assert_eq!(r.item().unwrap(), Item::UnionGraph);
        assert!(r.at_end());
        assert!(r.item().is_err());
    }

    #[test]
    fn labels_are_mapped_both_ways() {
        let b: Term = BlankNode::new_unchecked("b1f").into();
        let mut buf = Vec::new();
        write_term(&mut buf, &b, &|l| {
            (l == "b1f").then(|| Arc::from("jena-label"))
        });
        let resolve = |l: &str| (l == "jena-label").then(|| BlankNode::new_unchecked("b1f"));
        assert_eq!(Reader::new(&buf, &resolve).item().unwrap(), Item::Term(b));
    }

    #[test]
    fn long_strings_and_bad_input() {
        let s = "x".repeat(70_000);
        let mut buf = Vec::new();
        write_term(&mut buf, &Literal::new_simple_literal(&s).into(), &|_| None);
        let none = |_: &str| None;
        assert_eq!(
            Reader::new(&buf, &none).item().unwrap(),
            Item::Term(Literal::new_simple_literal(s).into())
        );
        for bad in [&[42u8][..], &[IRI, 5, b'a'], &[REPEAT, 0], &[IRI, 1, 0xff]] {
            assert!(Reader::new(bad, &none).item().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn row_batches_send_each_term_once() {
        let mut table = TermTable::<u64>::new(3);
        let a: Term = NamedNode::new_unchecked("http://ex.org/a").into();
        let mut w = RowWriter::new(&mut table, 2);
        let c1 = w.cell(1, || Some(a.clone()), &|_| None);
        let c2 = w.default_graph(0);
        let c3 = w.cell(1, || unreachable!(), &|_| None);
        let c4 = w.cell(7, || None, &|_| None);
        w.push_row(&[c1, c2]);
        w.push_row(&[c3, c4]);
        assert_eq!((c1, c2, c3, c4), (1, 2, 1, 0));
        let b = w.finish();
        assert_eq!(b[0], ENCODING_VERSION as u8);
        assert_eq!(b[1], 0);
        assert_eq!(u32::from_le_bytes(b[2..6].try_into().unwrap()), 2);
        // a full table restarts at the next batch
        let mut w = RowWriter::new(&mut table, 1);
        let c = w.cell(2, || Some(a.clone()), &|_| None);
        w.push_row(&[c]);
        let _ = w.finish();
        let w = RowWriter::new(&mut table, 1);
        assert_eq!(w.flags, FLAG_RESTART);
        assert_eq!(empty_batch(4).len(), 12);
    }
}

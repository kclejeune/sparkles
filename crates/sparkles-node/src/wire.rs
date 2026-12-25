//! The binary form of a result batch that JavaScript decodes (P05 §6.2).
//!
//! A batch is one string of term text and one `Uint32Array`. The array starts with four
//! header words: the number of term entries (entry 0 stands for unbound), the number of
//! rows, the cells per row and a flags word whose bit 0 says the result is drained. Four
//! words per term entry follow, then the cells of every row in order. A cell is the index
//! of a term entry, or 0 when the variable is unbound. With SELECT dictionary
//! continuation, flags >> 1 gives the number of preceding nonzero entries.
//! Cells and term references use global indexes, text offsets remain frame-local.
//! A zero base starts a new dictionary.
//!
//! A term entry is `kind, a, b, c`, where `a` and `b` are UTF-16 offsets into the text,
//! so that JavaScript can cut the term's text with `slice` and need not decode bytes.
//!
//! | kind | term | `a..b` | `c` |
//! |---|---|---|---|
//! | 1 | IRI | the IRI | 0 |
//! | 2 | blank node | the label | 0 |
//! | 3 | typed literal | the lexical form | the entry of the datatype IRI |
//! | 4 | language-tagged string | the lexical form | the end of the tag, which starts at `b` |
//! | 5 | the same with direction `ltr` | as 4 | as 4 |
//! | 6 | the same with direction `rtl` | as 4 | as 4 |
//! | 7 | the default graph | 0, 0 | 0 |
//! | 8 | triple term | `a`, `b` and `c` are the entries of its subject, predicate and object | |

use crate::credit::{Budget, Credit};
use napi::{
    Env, JsValue,
    bindgen_prelude::{ToNapiValue, TypeName, Uint32Array, Uint32ArraySlice, ValidateNapiValue},
};
use napi_derive::napi;
use oxrdf::{BaseDirection, Term, TermRef};
use rustc_hash::FxHashMap;
use sparkles::id::Id;
use sparkles::sparql::output::OwnedTerm;
use sparkles::store::Snapshot;

pub const HEADER: usize = 4;
const NAMED: u32 = 1;
const BLANK: u32 = 2;
const TYPED: u32 = 3;
const LANG: u32 = 4;
const LANG_LTR: u32 = 5;
const LANG_RTL: u32 = 6;
const DEFAULT_GRAPH: u32 = 7;
const TRIPLE: u32 = 8;

/// A cell of a wire row: a term, or the default graph in the fourth cell of a quad.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Cell {
    Term(Term),
    DefaultGraph,
}

/// One batch as JavaScript receives it.
#[napi(object)]
pub struct WireBatch {
    pub text: Text,
    #[napi(ts_type = "Uint32Array")]
    pub data: Words,
}

/// The words of a batch. A small batch, such as a lookup's, is copied into a new
/// `ArrayBuffer`, which V8 frees with less work than an external buffer that calls back
/// into Rust. A larger one is handed over without a copy.
pub struct Words {
    values: Vec<u32>,
    _credit: Credit,
}

impl Words {
    fn into_external(mut self) -> Uint32Array {
        // SAFETY: the finalizer takes the entire owner. Rust never accesses the
        // words again, and the vector and its credit live until the backing
        // ArrayBuffer is freed (or N-API copies it on a non-external runtime).
        unsafe {
            Uint32Array::with_external_data(
                self.values.as_mut_ptr(),
                self.values.len(),
                move |_, _| drop(self),
            )
        }
    }
}

impl From<Vec<u32>> for Words {
    fn from(words: Vec<u32>) -> Words {
        Words {
            values: words,
            _credit: Credit::Scan,
        }
    }
}

/// The largest batch, in words, that is copied rather than handed over.
const COPY_WORDS: usize = 4096;

impl TypeName for Words {
    fn type_name() -> &'static str {
        "Uint32Array"
    }
    fn value_type() -> napi::ValueType {
        napi::ValueType::Object
    }
}

impl ValidateNapiValue for Words {}

impl ToNapiValue for Words {
    unsafe fn to_napi_value(
        env: napi::sys::napi_env,
        val: Self,
    ) -> napi::Result<napi::sys::napi_value> {
        let len = val.values.len();
        if len == 0 {
            // SAFETY: the runtime handles an empty array without a data pointer.
            return unsafe { Uint32Array::to_napi_value(env, Uint32Array::new(val.values)) };
        }
        if len > COPY_WORDS {
            let data = val.into_external();
            // SAFETY: the caller supplied a valid env and data owns its backing.
            return unsafe { Uint32Array::to_napi_value(env, data) };
        }
        let array = Uint32ArraySlice::copy_from(&Env::from_raw(env), &val.values)
            .map_err(|e| napi::Error::new(e.status, "failed to create a result array"))?;
        Ok(array.raw())
    }
}

impl napi::bindgen_prelude::FromNapiValue for Words {
    unsafe fn from_napi_value(
        env: napi::sys::napi_env,
        value: napi::sys::napi_value,
    ) -> napi::Result<Self> {
        // SAFETY: caller upholds `FromNapiValue` preconditions (`env` and `value` are valid N-API handles).
        let array = unsafe { Uint32Array::from_napi_value(env, value)? };
        Ok(Words::from(array.to_vec()))
    }
}

/// The text of a batch. Text that is all ASCII, as IRIs nearly always are, becomes a
/// JavaScript string through `napi_create_string_latin1`, which copies the bytes without
/// decoding UTF-8.
pub struct Text {
    text: String,
    ascii: bool,
    _credit: Credit,
}

impl TypeName for Text {
    fn type_name() -> &'static str {
        "String"
    }
    fn value_type() -> napi::ValueType {
        napi::ValueType::String
    }
}

impl ValidateNapiValue for Text {}

impl ToNapiValue for Text {
    unsafe fn to_napi_value(
        env: napi::sys::napi_env,
        val: Self,
    ) -> napi::Result<napi::sys::napi_value> {
        if !val.ascii {
            // SAFETY: caller upholds `ToNapiValue` preconditions (`env` is a valid N-API env).
            return unsafe { String::to_napi_value(env, val.text) };
        }
        // ASCII bytes are also valid Latin-1.
        let env = Env::from_raw(env);
        let text = env
            .create_string_latin1(&val.text)
            .map_err(|e| napi::Error::new(e.status, "failed to create a result string"))?;
        Ok(text.raw())
    }
}

impl napi::bindgen_prelude::FromNapiValue for Text {
    unsafe fn from_napi_value(
        env: napi::sys::napi_env,
        value: napi::sys::napi_value,
    ) -> napi::Result<Self> {
        // SAFETY: caller upholds `FromNapiValue` preconditions (`env` and `value` are valid N-API handles).
        let text = unsafe { String::from_napi_value(env, value)? };
        Ok(Text {
            ascii: text.is_ascii(),
            _credit: Credit::Scan,
            text,
        })
    }
}

/// Builds the term entries of a batch, each distinct term once.
pub struct TermTable {
    text: String,
    /// the length of `text` in UTF-16 code units
    units: u32,
    /// `text` is all ASCII
    ascii: bool,
    entries: Vec<u32>,
    index: FxHashMap<Cell, u32>,
    /// the entries of the engine ids that `quad_ids` decoded
    ids: FxHashMap<u64, u32>,
    /// the entries of the keys that `keyed` decoded, each with the round of the query
    /// batch that last asked the memory budget for it
    keys: FxHashMap<u64, (u32, u64)>,
    round: u64,
    // Only SELECT consumers that negotiate continuation keep dictionary
    // numbers across frames. Text and the cell buffer still move to N-API.
    base: u32,
    prior_bytes: usize,
    /// the entries of the datatype IRIs, which few batches have more than a handful of
    datatypes: Vec<(std::ops::Range<usize>, u32)>,
    budget: Budget,
    text_credit: Credit,
    scratch: Credit,
}

/// The key and the entry of each column's cell in the row above, for
/// [`TermTable::repeated`]. Its memory is admitted by the budget of the table that sizes
/// it and is given back when it is dropped, which also covers a pull that fails.
#[derive(Default)]
pub(crate) struct RowAbove {
    cells: Vec<Option<(u64, u32)>>,
    /// after `cells`, so that the allocation retires before its reservation
    credit: Option<Credit>,
}

impl RowAbove {
    /// Forget the row. The next one has no cell above it.
    pub fn clear(&mut self) {
        self.cells.clear();
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TableMark {
    text_len: usize,
    units: u32,
    ascii: bool,
    entries_len: usize,
    datatypes_len: usize,
}

// Admit the peak of a reallocation before touching the allocator. Only the
// old capacity can be refunded once the replacement is in place.
fn grow<T>(values: &mut Vec<T>, extra: usize, credit: &mut Credit) -> sparkles::Result<()> {
    let old = values.capacity();
    let need = values.len() + extra;
    if need > old {
        let next = need.max(2 * old).max(8);
        credit.add(next * size_of::<T>())?;
        values
            .try_reserve_exact(next - values.len())
            .map_err(|_| sparkles::Error::invalid("cannot allocate result batch"))?;
        credit.release(old * size_of::<T>())?;
    }
    Ok(())
}

// The hash table includes spare buckets and control bytes. Use the same
// power-of-two estimate for both sides of a resize.
fn reserve_key<K: Eq + std::hash::Hash, V>(
    map: &mut FxHashMap<K, V>,
    credit: &mut Credit,
) -> sparkles::Result<()> {
    if map.len() == map.capacity() {
        let old = if map.is_empty() {
            0
        } else {
            map.capacity().next_power_of_two()
        };
        let next = (2 * old).max(4);
        let bytes = |buckets| {
            if buckets == 0 {
                0
            } else {
                buckets * (size_of::<(K, V)>() + 1) + 16
            }
        };
        credit.add(bytes(next))?;
        map.try_reserve(1)
            .map_err(|_| sparkles::Error::invalid("cannot allocate result dictionary"))?;
        credit.release(bytes(old))?;
    }
    Ok(())
}

impl TermTable {
    pub fn new(budget: Budget) -> sparkles::Result<Self> {
        let scratch = budget.reserve(4 * size_of::<u32>())?;
        Ok(TermTable {
            text: String::new(),
            units: 0,
            ascii: true,
            entries: vec![0; 4],
            index: FxHashMap::default(),
            ids: FxHashMap::default(),
            keys: FxHashMap::default(),
            round: 0,
            base: 0,
            prior_bytes: 0,
            datatypes: Vec::new(),
            text_credit: budget.reserve(0)?,
            budget,
            scratch,
        })
    }

    pub fn reserve_row(&mut self, cells: &mut Vec<u32>, width: usize) -> sparkles::Result<()> {
        grow(cells, width, &mut self.scratch)
    }

    /// The cells of `above` for a row of `width` columns.
    pub(crate) fn above<'a>(
        &self,
        above: &'a mut RowAbove,
        width: usize,
    ) -> sparkles::Result<&'a mut [Option<(u64, u32)>]> {
        if width > above.cells.capacity() {
            if above.credit.is_none() {
                above.credit = Some(self.budget.reserve(0)?);
            }
            if let Some(credit) = &mut above.credit {
                let extra = width - above.cells.len();
                grow(&mut above.cells, extra, credit)?;
            }
        }
        above.cells.resize(width, None);
        Ok(&mut above.cells)
    }

    pub(crate) fn mark(&self) -> TableMark {
        TableMark {
            text_len: self.text.len(),
            units: self.units,
            ascii: self.ascii,
            entries_len: self.entries.len(),
            datatypes_len: self.datatypes.len(),
        }
    }

    fn rollback(&mut self, m: TableMark) {
        let old_count = self.base + (m.entries_len / 4) as u32;
        self.text.truncate(m.text_len);
        self.units = m.units;
        self.ascii = m.ascii;
        self.entries.truncate(m.entries_len);
        self.datatypes.truncate(m.datatypes_len);
        self.index.retain(|_, id| *id < old_count);
        self.ids.retain(|_, id| *id < old_count);
        self.keys.retain(|_, (id, _)| *id < old_count);
    }

    pub fn len(&self) -> usize {
        self.entries.len() / 4
    }

    /// Wire size includes the header, the unbound entry, the dictionary and every cell.
    pub fn bytes(&self, cells: usize) -> usize {
        self.text.len() + size_of::<u32>() * (HEADER + self.entries.len() + cells)
    }

    pub fn trim_last(&mut self, mark: TableMark) {
        self.rollback(mark);
    }

    fn push_text(&mut self, s: &str) -> sparkles::Result<(u32, u32)> {
        let start = self.units;
        let is_ascii = s.is_ascii();
        let units = if is_ascii {
            s.len()
        } else {
            s.encode_utf16().count()
        };
        let end = u32::try_from(units)
            .ok()
            .and_then(|n| self.units.checked_add(n))
            .ok_or_else(|| {
                sparkles::Error::Invalid("wire batch text exceeds u32 UTF-16 offset limit".into())
            })?;
        if !is_ascii {
            self.ascii = false;
        }
        let old = self.text.capacity();
        let need = self.text.len() + s.len();
        if need > old {
            let next = need.max(2 * old).max(8);
            self.text_credit.add(next)?;
            self.text
                .try_reserve_exact(next - self.text.len())
                .map_err(|_| sparkles::Error::invalid("cannot allocate result text"))?;
            self.text_credit.release(old)?;
        }
        self.text.push_str(s);
        self.units = end;
        Ok((start, end))
    }

    fn push_entry(&mut self, kind: u32, a: u32, b: u32, c: u32) -> sparkles::Result<u32> {
        grow(&mut self.entries, 4, &mut self.scratch)?;
        let id = self.base + self.len() as u32;
        self.entries.extend([kind, a, b, c]);
        Ok(id)
    }

    /// The entry of a cell, added if the batch does not have it yet.
    /// Rolls back all partial text/entry writes if a composite term overflows.
    pub fn cell(&mut self, term: Option<TermRef<'_>>) -> sparkles::Result<u32> {
        // The graph dictionary owns its keys. Admit each clone while the
        // borrowed graph batch (or decoded triple) still owns the source.
        let bytes = match term {
            None => 0,
            Some(TermRef::NamedNode(n)) => n.as_str().len(),
            Some(TermRef::BlankNode(n)) => n.as_str().len(),
            Some(TermRef::Literal(l)) => {
                l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
            }
            Some(TermRef::Triple(t)) => {
                let subject = match &t.subject {
                    oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                    oxrdf::NamedOrBlankNode::BlankNode(n) => n.as_str().len(),
                };
                subject
                    + t.predicate.as_str().len()
                    + size_of::<oxrdf::Triple>()
                    + sparkles::sparql::output::term_bytes(&t.object)
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or_else(|| sparkles::Error::invalid("result term too large"))?
            }
        };
        self.scratch.add(bytes)?;
        let cell = term.map_or(Cell::DefaultGraph, |t| Cell::Term(t.into_owned()));
        if let Some(&id) = self.index.get(&cell) {
            drop(cell);
            self.scratch.release(bytes)?;
            return Ok(id);
        }
        let mark = self.mark();
        let res = match term {
            None => self.push_entry(DEFAULT_GRAPH, 0, 0, 0),
            Some(t) => self.term(t),
        };
        match res {
            Ok(id) => {
                reserve_key(&mut self.index, &mut self.scratch)?;
                self.index.insert(cell, id);
                Ok(id)
            }
            Err(e) => {
                self.rollback(mark);
                Err(e)
            }
        }
    }

    fn term(&mut self, t: TermRef<'_>) -> sparkles::Result<u32> {
        match t {
            TermRef::NamedNode(n) => {
                let (a, b) = self.push_text(n.as_str())?;
                self.push_entry(NAMED, a, b, 0)
            }
            TermRef::BlankNode(n) => {
                let (a, b) = self.push_text(n.as_str())?;
                self.push_entry(BLANK, a, b, 0)
            }
            TermRef::Literal(l) => match l.language() {
                Some(language) => {
                    let kind = match l.direction() {
                        None => LANG,
                        Some(BaseDirection::Ltr) => LANG_LTR,
                        Some(BaseDirection::Rtl) => LANG_RTL,
                    };
                    let (a, b) = self.push_text(l.value())?;
                    let (_, c) = self.push_text(language)?;
                    self.push_entry(kind, a, b, c)
                }
                None => {
                    let datatype = self.datatype(l.datatype().as_str())?;
                    let (a, b) = self.push_text(l.value())?;
                    self.push_entry(TYPED, a, b, datatype)
                }
            },
            TermRef::Triple(t) => {
                let subject = self.cell(Some(t.subject.as_ref().into()))?;
                let predicate = self.cell(Some(t.predicate.as_ref().into()))?;
                let object = self.cell(Some(t.object.as_ref()))?;
                self.push_entry(TRIPLE, subject, predicate, object)
            }
        }
    }

    /// The entries of a quad of engine ids, each id decoded once per batch; `None` when
    /// one of them has no term. Rolls back partial additions if encoding overflows.
    pub fn quad_ids(&mut self, snap: &Snapshot, q: [Id; 4]) -> sparkles::Result<Option<[u32; 4]>> {
        let mark = self.mark();
        let mut out = [0; 4];
        for (cell, id) in out.iter_mut().zip(q) {
            *cell = match self.ids.get(&id.0) {
                Some(e) => *e,
                None => {
                    let res = if id == Id::DEFAULT_GRAPH {
                        self.cell(None)
                    } else {
                        // an id is one term, so the id map alone keeps it once
                        let Some(term) = snap.term(id) else {
                            self.rollback(mark);
                            return Ok(None);
                        };
                        self.term(term.as_ref())
                    };
                    match res {
                        Ok(e) => {
                            self.ids.insert(id.0, e);
                            e
                        }
                        Err(err) => {
                            self.rollback(mark);
                            return Err(err);
                        }
                    }
                }
            };
        }
        Ok(Some(out))
    }

    /// Start the cells of another batch of the query. Its first cell of each key asks the
    /// query's memory budget again, since what the query holds can differ from one of its
    /// batches to the next.
    pub fn next_query_batch(&mut self) {
        self.round += 1;
    }

    /// The entry of the term that a query batch knows by `key`; 0 when the key has no
    /// term. `decode` runs for the first cell of the key in each batch of the query: it
    /// asks the query's memory budget for the term, and its error, such as a refusal, is
    /// returned. The term's text is written once per wire batch. Two keys can name equal
    /// terms, which then have an entry each.
    pub fn keyed(
        &mut self,
        key: u64,
        decode: impl FnOnce() -> sparkles::Result<Option<OwnedTerm>>,
    ) -> sparkles::Result<u32> {
        let round = self.round;
        if let Some((entry, asked)) = self.keys.get_mut(&key) {
            if *asked != round {
                decode()?;
                *asked = round;
            }
            return Ok(*entry);
        }
        let mark = self.mark();
        let entry = match decode()? {
            Some(t) => match self.term(t.as_term().as_ref()) {
                Ok(entry) => entry,
                Err(e) => {
                    self.rollback(mark);
                    return Err(e);
                }
            },
            None => 0,
        };
        reserve_key(&mut self.keys, &mut self.scratch)?;
        self.keys.insert(key, (entry, round));
        Ok(entry)
    }

    /// [`keyed`](Self::keyed) for a cell of a result column, whose `last` is the key of
    /// the row above and its entry. The rows of a scan repeat a subject or predicate many
    /// times in a run, and such a cell needs no search of the dictionary. The caller drops
    /// `last` when a query batch or a wire batch begins, so that the first cell of a key in
    /// each still asks the memory budget.
    pub fn repeated(
        &mut self,
        last: &mut Option<(u64, u32)>,
        key: u64,
        decode: impl FnOnce() -> sparkles::Result<Option<OwnedTerm>>,
    ) -> sparkles::Result<u32> {
        if let Some((k, entry)) = *last
            && k == key
        {
            return Ok(entry);
        }
        let entry = self.keyed(key, decode)?;
        *last = Some((key, entry));
        Ok(entry)
    }

    fn datatype(&mut self, iri: &str) -> sparkles::Result<u32> {
        if let Some((_, id)) = self
            .datatypes
            .iter()
            .find(|(d, _)| &self.text[d.clone()] == iri)
        {
            return Ok(*id);
        }
        let start = self.text.len();
        let (a, b) = self.push_text(iri)?;
        let id = self.push_entry(NAMED, a, b, 0)?;
        grow(&mut self.datatypes, 1, &mut self.scratch)?;
        self.datatypes.push((start..self.text.len(), id));
        Ok(id)
    }

    /// The finished batch: `cells` holds `rows` rows of `width` cells.
    pub fn finish(
        self,
        cells: Vec<u32>,
        rows: usize,
        width: usize,
        done: bool,
    ) -> sparkles::Result<WireBatch> {
        self.publish(cells, rows, width, done, None)
    }

    pub fn publish(
        mut self,
        cells: Vec<u32>,
        rows: usize,
        width: usize,
        done: bool,
        retain: Option<&mut Option<Self>>,
    ) -> sparkles::Result<WireBatch> {
        let words = HEADER + self.entries.len() + cells.len();
        let credit = self.budget.reserve(words * size_of::<u32>())?;
        let mut data = Vec::with_capacity(words);
        data.extend([
            self.len() as u32,
            rows as u32,
            width as u32,
            u32::from(done) | (self.base << 1),
        ]);
        data.extend_from_slice(&self.entries);
        data.extend_from_slice(&cells);
        let text = Text {
            text: std::mem::take(&mut self.text),
            ascii: self.ascii,
            _credit: std::mem::replace(&mut self.text_credit, Credit::Scan),
        };
        let cell_bytes = cells.capacity() * size_of::<u32>();
        drop(cells);
        if let Some(slot) = retain {
            self.base += self.len() as u32 - 1;
            self.prior_bytes += text.text.len();
            // Reset between frames only. Oversized frames remain deliverable.
            if self.base <= 65536
                && self.keys.len() <= 65536
                && self.prior_bytes <= 4 << 20
                && self.index.is_empty()
            {
                self.scratch.release(cell_bytes)?;
                self.text_credit = self.budget.reserve(0)?;
                self.units = 0;
                self.ascii = true;
                self.entries.truncate(4);
                self.datatypes.clear();
                self.next_query_batch();
                *slot = Some(self);
            }
        }
        Ok(WireBatch {
            text,
            data: Words {
                values: data,
                _credit: credit,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_text_rejects_u32_utf16_offset_overflow_without_wrapping() {
        let mut table = TermTable::new(Budget::Scan).unwrap();
        table.units = u32::MAX - 2;
        assert_eq!(table.push_text("ab").unwrap(), (u32::MAX - 2, u32::MAX));
        assert!(table.ascii);

        let err = table.push_text("c").unwrap_err();
        assert!(err.to_string().contains("UTF-16 offset"), "{err}");
        assert_eq!(table.units, u32::MAX);
        assert_eq!(table.text, "ab");

        // A supplementary scalar value encodes as 2 UTF-16 code units.
        table.units = u32::MAX - 1;
        let err = table.push_text("😀").unwrap_err();
        assert!(err.to_string().contains("UTF-16 offset"), "{err}");
        assert_eq!(table.units, u32::MAX - 1);
        assert!(
            table.ascii,
            "failed non-ASCII push must not mutate ascii flag"
        );

        // Composite terms (e.g. language-tagged literals) must roll back earlier fields
        // when a later field overflows.
        let mut table = TermTable::new(Budget::Scan).unwrap();
        table.units = u32::MAX - 1;
        let lit = oxrdf::Literal::new_language_tagged_literal("a", "en").unwrap();
        let err = table.cell(Some(lit.as_ref().into())).unwrap_err();
        assert!(err.to_string().contains("UTF-16 offset"), "{err}");
        assert_eq!(table.units, u32::MAX - 1);
        assert!(table.text.is_empty());
        assert_eq!(table.len(), 1);
    }

    fn answer(shared: bool) -> sparkles::sparql::QueryResult {
        let ds = sparkles::Dataset::memory();
        let options = sparkles::sparql::QueryOptions {
            no_cache: true,
            max_memory_bytes: Some(if shared { 32 << 20 } else { 1 << 20 }),
            pool: shared.then(|| sparkles::sparql::pool::QueryPool::new(8 << 20)),
            ..Default::default()
        };
        sparkles::sparql::query(
            ds.snapshot(),
            "SELECT ?x WHERE { VALUES ?x { <urn:x> } }",
            &options,
        )
        .unwrap()
    }

    #[test]
    fn wire_text_and_final_words_refuse_before_allocation_and_refund_scratch() {
        for shared in [false, true] {
            let r = answer(shared);
            let before = r.live_memory_bytes();
            let kind = if shared {
                sparkles::BudgetKind::ServerMemory
            } else {
                sparkles::BudgetKind::Memory
            };
            let limit = if shared { 8 << 20 } else { 1 << 20 };
            let budget = Budget::Query(r.output_budget());
            let mut table = TermTable::new(budget.clone()).unwrap();
            table.push_text("held").unwrap();
            let err = table.push_text(&"x".repeat(limit)).unwrap_err();
            assert!(
                matches!(err, sparkles::Error::BudgetExceeded(b) if b.kind == kind && b.limit == limit as u64)
            );
            assert_eq!(table.text, "held");
            drop(table);
            assert_eq!(r.live_memory_bytes(), before);
            let table = TermTable::new(budget).unwrap();
            let err = table
                .finish(vec![0; limit / 4], 1, limit / 4, true)
                .err()
                .unwrap();
            assert!(
                matches!(err, sparkles::Error::BudgetExceeded(b) if b.kind == kind && b.limit == limit as u64)
            );
            assert_eq!(r.live_memory_bytes(), before);
        }
    }

    #[test]
    fn cursor_close_leaves_the_wire_owners_charged() {
        use crate::{NativeResult, open_query_cursor, pull};
        use sparkles::sparql::{ExecutionMode, QueryExecution};
        use std::sync::{Arc, atomic::AtomicBool};

        let ds = sparkles::Dataset::memory();
        for text in [
            "SELECT ?s WHERE { VALUES ?s { <urn:s> } }",
            "CONSTRUCT { ?s <urn:p> 1 } WHERE { VALUES ?s { <urn:s> } }",
            "CONSTRUCT { GRAPH <urn:g> { ?s <urn:p> 1 } } WHERE { VALUES ?s { <urn:s> } }",
        ] {
            let flag = Arc::new(AtomicBool::new(false));
            let opened = open_query_cursor(
                None,
                &ds,
                text,
                &serde_json::json!({}),
                flag.clone(),
                ExecutionMode::Streaming,
            )
            .unwrap();
            let live: Box<dyn Fn() -> u64> = match &opened {
                QueryExecution::Select(c) => {
                    let meter = c.memory_meter();
                    Box::new(move || meter.live_bytes())
                }
                QueryExecution::Graph(c) => {
                    let meter = c.memory_meter();
                    Box::new(move || meter.live_bytes())
                }
                _ => panic!("expected a streaming query"),
            };
            let result = NativeResult::streaming(opened, flag).unwrap();
            let WireBatch { text, data } = pull(
                &result.cursor,
                &result.statistics,
                &result.cancel,
                &result.close_requested,
                1,
                65536,
            )
            .unwrap()
            .unwrap();
            drop(result);
            let held = live();
            let bytes = text.text.capacity() as u64;
            let words = (size_of::<u32>() * data.values.capacity()) as u64;
            assert!(text.text.contains("urn:s"));
            drop(text);
            assert_eq!(live(), held - bytes);
            let external = data.into_external();
            assert_eq!(live(), held - bytes);
            assert_eq!(external[1], 1);
            drop(external);
            assert_eq!(live(), held - bytes - words);
        }
    }

    #[test]
    fn the_row_above_is_admitted_before_it_is_allocated_and_refunded_with_its_owner() {
        for shared in [false, true] {
            let r = answer(shared);
            let table = TermTable::new(Budget::Query(r.output_budget())).unwrap();
            let before = r.live_memory_bytes();
            let mut above = RowAbove::default();
            assert_eq!(table.above(&mut above, 100).unwrap(), [None; 100]);
            let held = (above.cells.capacity() * size_of::<Option<(u64, u32)>>()) as u64;
            assert!(held >= 100 * size_of::<Option<(u64, u32)>>() as u64);
            assert_eq!(r.live_memory_bytes(), before + held);
            // the rows after the first, also of the next query batch, allocate nothing
            table.above(&mut above, 100).unwrap()[99] = Some((1, 2));
            above.clear();
            assert_eq!(table.above(&mut above, 100).unwrap(), [None; 100]);
            assert_eq!(r.live_memory_bytes(), before + held);
            // a row that the budget refuses leaves the old allocation and its charge
            let err = table.above(&mut above, 1 << 20).unwrap_err();
            assert!(matches!(err, sparkles::Error::BudgetExceeded(_)));
            assert_eq!(r.live_memory_bytes(), before + held);
            drop(above);
            assert_eq!(r.live_memory_bytes(), before);
        }
    }

    /// A cell that repeats the one above it is answered without a decode, and only that
    /// cell is.
    #[test]
    fn a_repeated_cell_keeps_the_entry_above_it() {
        let r = answer(false);
        let id = r.table().get(0, 0).unwrap();
        let mut table = TermTable::new(Budget::Scan).unwrap();
        let mut last = None;
        let first = table.repeated(&mut last, id.0, || r.term(id)).unwrap();
        let again = table
            .repeated(&mut last, id.0, || panic!("decoded a repeat"))
            .unwrap();
        assert_eq!(again, first);
        // another key has an entry of its own, and coming back finds the first
        let other = table.repeated(&mut last, id.0 + 1, || Ok(None)).unwrap();
        assert_ne!(other, first);
        assert_eq!(
            table.keyed(id.0, || panic!("decoded twice")).unwrap(),
            first
        );
        // a new query batch asks the budget again, once the caller drops the cell above
        table.next_query_batch();
        last = None;
        let err = table
            .repeated(&mut last, id.0, || Err(sparkles::Error::Cancelled))
            .unwrap_err();
        assert!(matches!(err, sparkles::Error::Cancelled));
        assert!(last.is_none());
    }

    #[test]
    fn published_buffers_hold_only_their_own_capacity_until_retired() {
        for shared in [false, true] {
            let r = answer(shared);
            let before = r.live_memory_bytes();
            let mut table = TermTable::new(Budget::Query(r.output_budget())).unwrap();
            let id = r.table().get(0, 0).unwrap();
            let entry = table.keyed(id.0, || r.term(id)).unwrap();
            let mut cells = Vec::new();
            table.reserve_row(&mut cells, COPY_WORDS).unwrap();
            cells.resize(COPY_WORDS, entry);
            let WireBatch { text, data } = table.finish(cells, COPY_WORDS, 1, true).unwrap();
            let words = (size_of::<u32>() * data.values.capacity()) as u64;
            assert_eq!(text.text, "urn:x");
            assert_eq!(
                r.live_memory_bytes(),
                before + words + text.text.capacity() as u64
            );
            drop(text);
            assert_eq!(r.live_memory_bytes(), before + words);
            let external = data.into_external();
            assert_eq!(r.live_memory_bytes(), before + words);
            drop(external);
            assert_eq!(r.live_memory_bytes(), before);
        }
    }
}

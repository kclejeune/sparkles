//! Materialization (spec F19 §5): the plan, the joins and the quad sink.
//!
//! Each logical source is read once, and every triples map that reads it generates its
//! triples from the same rows. A referencing object map takes the parent's subject from
//! the same row when the parent reads the same logical source without join conditions.
//! When both sides are tables of one SQL connection, the join runs in the database as
//! one statement. Otherwise the parent's subjects are built into a hash table keyed by
//! the parent's join values, charged to the memory budget, and the child's rows probe
//! it.

use super::functions::{self, CallRow, CallSite, RunContext};
use super::model::{Dt, JoinKey, Lang, Mapping, ObjectMap, SourceKind, TermMap, TermType, Value};
use super::source::{self, Cell, Dt as Nat, Row};
use super::template::{Encoding, Part, iri_safe, uri_safe};
use super::{DEFAULT_GRAPH_RML, DEFAULT_GRAPH_RR, Inputs, RunOptions};
use oxrdf::vocab::rdf;
use oxrdf::{BlankNode, GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term};
use rustc_hash::{FxHashMap, FxHasher};
use sparkles_core::error::{Error, Result};
use std::cell::Cell as StdCell;
use std::hash::Hasher;
use std::ops::Range;
use std::rc::Rc;

fn base_of(b: &Option<String>) -> Option<Rc<str>> {
    b.as_deref().map(Rc::from)
}

/// The most values one term map may generate for one row, and the most key combinations
/// a join probes or indexes for one row. Multi-valued references multiply, so the bound
/// stops a small row from allocating a huge product before anything is written.
pub const MAX_ROW_VALUES: usize = 100_000;

fn too_many(map: &str, row: &dyn Row, what: &str) -> Error {
    Error::invalid(format!(
        "triples map {map}: {}: {what} would generate more than {MAX_ROW_VALUES} values for one row",
        row.position()
    ))
}

/// What a run did.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Stats {
    /// Quads written (a quad generated twice is counted twice; the loader removes the
    /// copy).
    pub quads: u64,
    /// Rows or iterations read, over all sources and joins.
    pub rows: u64,
    pub warnings: Vec<String>,
    /// How each join ran.
    pub joins: Vec<String>,
}

/// Checks that need no data: references to triples maps, join conditions, term types
/// and functions.
pub fn validate(m: &Mapping) -> Result<()> {
    for tm in &m.maps {
        let fail = |what: String| Err(Error::invalid(format!("triples map {}: {what}", tm.id)));
        if tm.subject.term_type == TermType::Literal {
            return fail("a subject map cannot generate literals".into());
        }
        check_term_map(&tm.subject, &tm.id)?;
        for g in &tm.graphs {
            if g.term_type != TermType::Iri {
                return fail("a graph map generates IRIs only".into());
            }
            check_term_map(g, &tm.id)?;
        }
        for po in &tm.predicate_objects {
            if po.predicates.is_empty() {
                return fail("a predicate-object map has no predicate".into());
            }
            if po.objects.is_empty() {
                return fail("a predicate-object map has no object".into());
            }
            for p in &po.predicates {
                if p.term_type != TermType::Iri {
                    return fail("a predicate map generates IRIs only".into());
                }
                check_term_map(p, &tm.id)?;
            }
            for g in &po.graphs {
                if g.term_type != TermType::Iri {
                    return fail("a graph map generates IRIs only".into());
                }
                check_term_map(g, &tm.id)?;
            }
            for o in &po.objects {
                match o {
                    ObjectMap::Term(t) => check_term_map(t, &tm.id)?,
                    ObjectMap::Join { parent, conditions } => {
                        let Some(p) = m.maps.get(*parent) else {
                            return fail("a referencing object map names a missing parent".into());
                        };
                        if conditions.is_empty() && p.source != tm.source {
                            return fail(format!(
                                "the join with {} needs a join condition, since the two read different sources",
                                p.id
                            ));
                        }
                        for (c, pa) in conditions {
                            for k in [c, pa] {
                                if let JoinKey::Map(t) = k {
                                    check_term_map(t, &tm.id)?;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn check_term_map(t: &TermMap, map: &str) -> Result<()> {
    if let Value::Function(f) = &t.value {
        let Some(def) = functions::lookup(f.function.as_str()) else {
            return Err(Error::invalid(format!(
                "triples map {map}: the function <{}> is not one Sparkles implements (see `sparkles map check --functions`); a CONSTRUCT template can use every SPARQL function",
                f.function.as_str()
            )));
        };
        for (p, v) in &f.args {
            if !def.params.iter().any(|q| q == p.as_str()) {
                return Err(Error::invalid(format!(
                    "triples map {map}: the function <{}> has no parameter <{}>",
                    f.function.as_str(),
                    p.as_str()
                )));
            }
            check_term_map(v, map)?;
        }
        for q in def.params.iter().take(def.required) {
            if !f.args.iter().any(|(p, _)| p.as_str() == q) {
                return Err(Error::invalid(format!(
                    "triples map {map}: the function <{}> needs the parameter <{q}>",
                    f.function.as_str()
                )));
            }
        }
    }
    if let Some(Dt::Map(d)) = &t.datatype {
        check_term_map(d, map)?;
    }
    if let Some(Lang::Map(l)) = &t.language {
        check_term_map(l, map)?;
    }
    Ok(())
}

// ------------------------------------------------------------------- compiling ----

/// References of one scan, interned to indexes into the source's reference list.
#[derive(Default)]
struct Refs {
    list: Vec<String>,
    /// (side, reference) → index; side 0 is the scan's own source, 1 the parent of a
    /// pushed-down join
    index: FxHashMap<(u8, String), usize>,
}

impl Refs {
    fn get(&mut self, side: u8, r: &str) -> usize {
        if let Some(&i) = self.index.get(&(side, r.to_string())) {
            return i;
        }
        self.list.push(r.to_string());
        self.index
            .insert((side, r.to_string()), self.list.len() - 1);
        self.list.len() - 1
    }
}

#[derive(Clone, Debug)]
enum CValue {
    Const(Term),
    Ref(usize),
    /// the parts, and whether values are URI-safe rather than IRI-safe encoded
    Tpl(Vec<CPart>, Encoding),
    Fn(String, Vec<(usize, CTerm)>, CallSite),
    /// a blank node per row, labelled by the generating site and the row number, so that
    /// a parent's subject read again for a join is the same node
    Fresh(usize),
}

#[derive(Clone, Debug)]
enum CPart {
    Text(String),
    Ref(usize),
}

#[derive(Clone, Debug)]
struct CTerm {
    value: CValue,
    tt: TermType,
    dt: Option<CDt>,
    lang: Option<CLang>,
    desc: String,
    /// a reference's natural datatype applies (R2RML: column-valued literals)
    natural: bool,
}

#[derive(Clone, Debug)]
enum CDt {
    Const(NamedNode),
    Map(Box<CTerm>),
}

#[derive(Clone, Debug)]
enum CLang {
    Const(String),
    Map(Box<CTerm>),
}

/// Compile a term map. `site` names the term map for blank nodes made per row: a
/// subject map's site is its triples map's index, so that the parent's subject compiled
/// again for a join gives the same node.
fn compile(t: &TermMap, refs: &mut Refs, side: u8, site: usize) -> CTerm {
    compile_calls(t, refs, side, site, &mut 0)
}

/// [`compile`], numbering the function calls of the whole term map from `calls`.
fn compile_calls(t: &TermMap, refs: &mut Refs, side: u8, site: usize, calls: &mut usize) -> CTerm {
    let value = match &t.value {
        Value::Constant(c) => CValue::Const(c.clone()),
        Value::Reference(r) => CValue::Ref(refs.get(side, r)),
        Value::Template(tpl) => CValue::Tpl(
            tpl.parts
                .iter()
                .map(|p| match p {
                    Part::Text(s) => CPart::Text(s.clone()),
                    Part::Ref(r) => CPart::Ref(refs.get(side, r)),
                })
                .collect(),
            tpl.encoding(),
        ),
        Value::Function(f) => {
            let def = functions::lookup(f.function.as_str());
            let params = def.map(|d| d.params).unwrap_or_default();
            let call = *calls;
            *calls += 1;
            CValue::Fn(
                f.function.as_str().to_string(),
                f.args
                    .iter()
                    .map(|(p, v)| {
                        (
                            params.iter().position(|q| q == p.as_str()).unwrap_or(0),
                            compile_calls(v, refs, side, site, calls),
                        )
                    })
                    .collect(),
                CallSite {
                    term_map: site,
                    call,
                },
            )
        }
        Value::Fresh => CValue::Fresh(site),
    };
    CTerm {
        natural: matches!(t.value, Value::Reference(_) | Value::Function(_)),
        value,
        tt: t.term_type,
        dt: t.datatype.as_ref().map(|d| match d {
            Dt::Constant(n) => CDt::Const(n.clone()),
            Dt::Map(m) => CDt::Map(Box::new(compile_calls(m, refs, side, site, calls))),
        }),
        lang: t.language.as_ref().map(|l| match l {
            Lang::Constant(s) => CLang::Const(s.clone()),
            Lang::Map(m) => CLang::Map(Box::new(compile_calls(m, refs, side, site, calls))),
        }),
        desc: t.describe(),
    }
}

/// Whether a term map's value depends on the row of its own source rather than on the
/// row's values alone.
fn row_scoped(t: &TermMap) -> bool {
    let value = match &t.value {
        Value::Fresh => true,
        Value::Function(f) => {
            functions::row_function(f.function.as_str())
                || f.args.iter().any(|(_, a)| row_scoped(a))
        }
        _ => false,
    };
    value
        || matches!(&t.datatype, Some(Dt::Map(m)) if row_scoped(m))
        || matches!(&t.language, Some(Lang::Map(m)) if row_scoped(m))
}

/// How an object of a scan's row is made.
#[derive(Clone, Debug)]
enum CObj {
    Term(CTerm),
    /// the parent's subject from the same row
    SameRow(CTerm, Option<Rc<str>>),
    /// a probe of hash table `table` with the child's join values
    Probe {
        table: usize,
        keys: Vec<CTerm>,
    },
    /// the parent's subject, from the parent's columns of a pushed-down join scan
    Joined(CTerm, Option<Rc<str>>),
    /// made by another scan (a pushed-down join)
    Skip,
}

#[derive(Clone, Debug)]
struct CPo {
    preds: Vec<CTerm>,
    objs: Vec<CObj>,
    graphs: Vec<CTerm>,
}

#[derive(Clone, Debug)]
struct CMap {
    id: String,
    base: Option<Rc<str>>,
    subject: CTerm,
    classes: Vec<NamedNode>,
    graphs: Vec<CTerm>,
    pos: Vec<CPo>,
}

/// A parent table of an in-memory join.
struct Table {
    parent: usize,
    keys: Vec<JoinKey>,
    /// the call site of each key, apart from every other term map's
    sites: Vec<usize>,
    /// the keys as written, which tell apart the tables of one parent
    key_id: String,
    rows: ParentTable,
    desc: String,
}

const EMPTY_SLOT: u32 = u32::MAX;

/// Shared memory budget tracker across all in-memory parent tables of a run.
struct MemoryTracker {
    limit: Option<u64>,
    used: StdCell<u64>,
    #[cfg(test)]
    peak: StdCell<u64>,
}

impl MemoryTracker {
    fn new(limit: Option<u64>) -> Rc<Self> {
        Rc::new(Self {
            limit,
            used: StdCell::new(0),
            #[cfg(test)]
            peak: StdCell::new(0),
        })
    }

    fn try_reserve(&self, bytes: u64) -> std::result::Result<(), u64> {
        let cur = self.used.get();
        let next = cur.checked_add(bytes);
        match (self.limit, next) {
            (Some(limit), None) => Err(limit),
            (Some(limit), Some(n)) if n > limit => Err(limit),
            (_, Some(n)) => {
                self.used.set(n);
                #[cfg(test)]
                if n > self.peak.get() {
                    self.peak.set(n);
                }
                Ok(())
            }
            (None, None) => {
                self.used.set(u64::MAX);
                #[cfg(test)]
                self.peak.set(u64::MAX);
                Ok(())
            }
        }
    }

    fn release(&self, bytes: u64) {
        self.used.set(self.used.get().saturating_sub(bytes));
    }

    #[cfg(test)]
    fn used(&self) -> u64 {
        self.used.get()
    }

    #[cfg(test)]
    fn peak(&self) -> u64 {
        self.peak.get()
    }
}

/// RAII charge holding admitted bytes for one parent table; releases automatically on drop.
#[derive(Default)]
struct MemoryCharge {
    tracker: Option<Rc<MemoryTracker>>,
    held: u64,
}

impl MemoryCharge {
    fn new(tracker: Rc<MemoryTracker>) -> Self {
        Self {
            tracker: Some(tracker),
            held: 0,
        }
    }

    fn try_admit(&mut self, bytes: u64) -> bool {
        if bytes == 0 {
            return true;
        }
        if let Some(tracker) = &self.tracker
            && tracker.try_reserve(bytes).is_err()
        {
            return false;
        }
        self.held = self.held.saturating_add(bytes);
        true
    }

    fn reserve(&mut self, bytes: u64, desc: &str, row_no: u64) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        if let Some(tracker) = &self.tracker
            && let Err(limit) = tracker.try_reserve(bytes)
        {
            return Err(Error::invalid(format!(
                "{desc} needs more than the memory budget of {} for the parent's subjects, after {row_no} parent rows; put both sides on one database so the join runs there, or raise the budget",
                sparkles_core::error::human_bytes(limit)
            )));
        }
        self.held = self.held.saturating_add(bytes);
        Ok(())
    }

    fn release(&mut self, bytes: u64) {
        let delta = bytes.min(self.held);
        self.held -= delta;
        if let Some(tracker) = &self.tracker {
            tracker.release(delta);
        }
    }
}

impl Drop for MemoryCharge {
    fn drop(&mut self) {
        if self.held > 0
            && let Some(tracker) = &self.tracker
        {
            tracker.release(self.held);
        }
        self.held = 0;
    }
}

/// Admit capacity growth for `v` BEFORE allocating, charging the full replacement
/// buffer size as relocation peak (while old and new buffers coexist) and releasing the
/// old buffer's bytes once reallocation finishes. Prefers doubling for amortized O(1)
/// growth, falling back to exact `len + additional` capacity when a tight budget cannot
/// admit the doubled relocation peak.
fn reserve_vec_growth<T>(
    v: &mut Vec<T>,
    additional: usize,
    charge: &mut MemoryCharge,
    desc: &str,
    row_no: u64,
) -> Result<()> {
    let needed = v.len().checked_add(additional).ok_or_else(|| {
        Error::invalid(format!(
            "{desc}: parent table size overflow after {row_no} parent rows"
        ))
    })?;
    if needed <= v.capacity() {
        return Ok(());
    }
    let elem = std::mem::size_of::<T>();
    let old_cap = v.capacity();
    let old_bytes = old_cap.saturating_mul(elem) as u64;
    let min_cap = if elem <= 1 { 64 } else { 8 };
    let target_cap = if old_cap == 0 {
        needed.max(min_cap)
    } else {
        old_cap.saturating_mul(2).max(needed)
    };
    let doubled_peak = target_cap.checked_mul(elem).map(|b| b as u64);
    let growth_cap = if let Some(peak_bytes) = doubled_peak
        && charge.try_admit(peak_bytes)
    {
        target_cap
    } else {
        let exact_peak = needed.checked_mul(elem).ok_or_else(|| {
            Error::invalid(format!(
                "{desc}: parent table size overflow after {row_no} parent rows"
            ))
        })? as u64;
        charge.reserve(exact_peak, desc, row_no)?;
        needed
    };
    v.reserve_exact(growth_cap - v.len());
    charge.release(old_bytes);
    let actual_cap = v.capacity();
    if actual_cap > growth_cap {
        let extra = (actual_cap - growth_cap).saturating_mul(elem) as u64;
        charge.reserve(extra, desc, row_no)?;
    }
    Ok(())
}

/// Admit capacity growth for `s` BEFORE allocating, charging the full replacement buffer
/// during relocation and releasing the old buffer after reallocation.
fn reserve_string_growth(
    s: &mut String,
    additional: usize,
    charge: &mut MemoryCharge,
    desc: &str,
    row_no: u64,
) -> Result<()> {
    let needed = s.len().checked_add(additional).ok_or_else(|| {
        Error::invalid(format!(
            "{desc}: parent table size overflow after {row_no} parent rows"
        ))
    })?;
    if needed <= s.capacity() {
        return Ok(());
    }
    let old_cap = s.capacity();
    let target_cap = if old_cap == 0 {
        needed.max(64)
    } else {
        old_cap.saturating_mul(2).max(needed)
    };
    let growth_cap = if charge.try_admit(target_cap as u64) {
        target_cap
    } else {
        charge.reserve(needed as u64, desc, row_no)?;
        needed
    };
    s.reserve_exact(growth_cap - s.len());
    charge.release(old_cap as u64);
    let actual_cap = s.capacity();
    if actual_cap > growth_cap {
        charge.reserve((actual_cap - growth_cap) as u64, desc, row_no)?;
    }
    Ok(())
}

fn compact_named_or_blank(s: NamedOrBlankNode) -> NamedOrBlankNode {
    match s {
        NamedOrBlankNode::NamedNode(n) => {
            NamedOrBlankNode::NamedNode(NamedNode::new_unchecked(n.as_str().to_owned()))
        }
        NamedOrBlankNode::BlankNode(b) => {
            NamedOrBlankNode::BlankNode(BlankNode::new_unchecked(b.as_str().to_owned()))
        }
    }
}

/// Rebuild an extra (non-IRI, non-blank-node) `Term` with exact-sized string buffers so
/// retained heap memory never carries uncharged over-capacity slack.
fn compact_extra_term(t: Term) -> Term {
    match t {
        Term::NamedNode(n) => Term::NamedNode(NamedNode::new_unchecked(n.as_str().to_owned())),
        Term::BlankNode(b) => Term::BlankNode(BlankNode::new_unchecked(b.as_str().to_owned())),
        Term::Literal(l) => {
            let val = l.value().to_owned();
            if let (Some(lang), Some(dir)) = (l.language(), l.direction()) {
                Term::Literal(Literal::new_directional_language_tagged_literal_unchecked(
                    val,
                    lang.to_owned(),
                    dir,
                ))
            } else if let Some(lang) = l.language() {
                Term::Literal(Literal::new_language_tagged_literal_unchecked(
                    val,
                    lang.to_owned(),
                ))
            } else if l.datatype() == oxrdf::vocab::xsd::STRING {
                Term::Literal(Literal::new_simple_literal(val))
            } else {
                let dt = NamedNode::new_unchecked(l.datatype().as_str().to_owned());
                Term::Literal(Literal::new_typed_literal(val, dt))
            }
        }
        Term::Triple(tr) => {
            let oxrdf::Triple {
                subject,
                predicate,
                object,
            } = *tr;
            Term::Triple(Box::new(oxrdf::Triple::new(
                compact_named_or_blank(subject),
                NamedNode::new_unchecked(predicate.as_str().to_owned()),
                compact_extra_term(object),
            )))
        }
    }
}

/// Exact heap bytes owned by a compacted extra `Term` outside its inline `size_of::<Term>()` slot.
fn extra_term_heap_bytes(t: &Term) -> u64 {
    match t {
        Term::NamedNode(n) => n.as_str().len() as u64,
        Term::BlankNode(b) => b.as_str().len() as u64,
        Term::Literal(l) => {
            let dt = if l.datatype() == oxrdf::vocab::xsd::STRING || l.language().is_some() {
                0
            } else {
                l.datatype().as_str().len()
            };
            let lang = l.language().map_or(0, str::len);
            (l.value().len() + dt + lang) as u64
        }
        Term::Triple(tr) => {
            let subj = match &tr.subject {
                NamedOrBlankNode::NamedNode(n) => n.as_str().len() as u64,
                NamedOrBlankNode::BlankNode(b) => b.as_str().len() as u64,
            };
            let pred = tr.predicate.as_str().len() as u64;
            let obj = extra_term_heap_bytes(&tr.object);
            (std::mem::size_of::<oxrdf::Triple>() as u64)
                .saturating_add(subj)
                .saturating_add(pred)
                .saturating_add(obj)
        }
    }
}

#[inline]
fn encode_varint(mut n: u64, out: &mut Vec<u8>) {
    while n >= 0x80 {
        out.push((n as u8) | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// Append one optional string field in prefix-free length-delimited form:
/// - `None` (NULL) -> varint `0`
/// - `Some(s)` -> varint `s.len() + 1` followed by `s.as_bytes()`
///
/// This encoding is injective over arbitrary slices of `Option<&str>`, so field
/// boundaries, embedded NUL bytes, empty strings `Some("")`, and `None` are never
/// conflated.
#[inline]
fn encode_opt_field(field: Option<&str>, out: &mut Vec<u8>) {
    match field {
        None => out.push(0),
        Some(s) => {
            encode_varint((s.len() as u64) + 1, out);
            out.extend_from_slice(s.as_bytes());
        }
    }
}

#[inline]
fn hash_tuple(bytes: &[u8]) -> u64 {
    let mut h = FxHasher::default();
    h.write(bytes);
    let x = h.finish();
    // Avalanche upper bits into lower bits so power-of-two bucket masking stays uniform.
    let x = (x ^ (x >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^ (x >> 33)
}

/// One link in a key tuple's parent-subject posting chain.
#[derive(Clone, Copy, Debug)]
struct Posting {
    term_id: u32,
    next: u32,
}

/// Compact handle for one retained parent subject term.
#[derive(Clone, Copy, Debug)]
enum StoredTerm {
    Iri { start: usize, end: usize },
    Blank { start: usize, end: usize },
    Extra(usize),
}

/// Compact in-memory parent table for an RML/R2RML hash join.
///
/// Distinct key tuples are interned as length-prefixed byte slices in one contiguous
/// arena (`key_arena`) and indexed by an open-addressed table (`buckets`) storing
/// 32-bit tuple IDs. Parent subject IRI/blank-node strings are packed into one
/// contiguous `term_arena` (eliminating per-subject `String` allocations and capacity
/// slack) and linked per tuple ID via `heads_tails` + `postings`, preserving insertion
/// order and duplicate parent rows.
#[derive(Default)]
struct ParentTable {
    key_arena: Vec<u8>,
    key_offsets: Vec<usize>,
    key_hashes: Vec<u64>,
    buckets: Vec<u32>,
    heads_tails: Vec<(u32, u32)>,
    term_arena: String,
    term_entries: Vec<StoredTerm>,
    extra_terms: Vec<Term>,
    postings: Vec<Posting>,
    charge: MemoryCharge,
}

impl ParentTable {
    fn with_tracker(tracker: Rc<MemoryTracker>) -> Self {
        Self {
            charge: MemoryCharge::new(tracker),
            ..Self::default()
        }
    }

    #[inline]
    fn tuple_bytes(&self, id: usize) -> &[u8] {
        &self.key_arena[self.key_offsets[id]..self.key_offsets[id + 1]]
    }

    fn find_tuple(
        &self,
        encoded: &[u8],
        hash: u64,
        check: Option<&super::Check>,
    ) -> Result<Option<u32>> {
        if self.buckets.is_empty() {
            return Ok(None);
        }
        let mask = self.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        let mut scanned = 0u64;
        loop {
            scanned += 1;
            if scanned.is_multiple_of(4096)
                && let Some(c) = check
            {
                c()?;
            }
            let entry = self.buckets[slot];
            if entry == EMPTY_SLOT {
                return Ok(None);
            }
            let idx = entry as usize;
            if self.key_hashes[idx] == hash && self.tuple_bytes(idx) == encoded {
                return Ok(Some(entry));
            }
            slot = (slot + 1) & mask;
        }
    }

    fn grow_buckets(
        &mut self,
        desc: &str,
        row_no: u64,
        check: Option<&super::Check>,
    ) -> Result<()> {
        let old_cap = self.buckets.len();
        let new_cap = if old_cap == 0 {
            16usize
        } else {
            old_cap.checked_mul(2).ok_or_else(|| {
                Error::invalid(format!(
                    "{desc}: parent table index overflow after {row_no} parent rows"
                ))
            })?
        };
        let new_bytes = new_cap
            .checked_mul(std::mem::size_of::<u32>())
            .ok_or_else(|| {
                Error::invalid(format!(
                    "{desc}: parent table index overflow after {row_no} parent rows"
                ))
            })? as u64;
        // Admit the full replacement bucket table BEFORE allocating so transient rehash
        // memory is accounted for, then release the replaced table once dropped.
        self.charge.reserve(new_bytes, desc, row_no)?;
        let mut new_buckets = vec![EMPTY_SLOT; new_cap];
        let mask = new_cap - 1;
        let mut scanned = 0u64;
        for (id, &hash) in self.key_hashes.iter().enumerate() {
            let mut slot = (hash as usize) & mask;
            loop {
                scanned += 1;
                if scanned.is_multiple_of(4096)
                    && let Some(c) = check
                    && let Err(err) = c()
                {
                    drop(new_buckets);
                    self.charge.release(new_bytes);
                    return Err(err);
                }
                if new_buckets[slot] == EMPTY_SLOT {
                    break;
                }
                slot = (slot + 1) & mask;
            }
            new_buckets[slot] = id as u32;
        }
        let old_buckets = std::mem::replace(&mut self.buckets, new_buckets);
        let old_bytes = (old_buckets.len().saturating_mul(std::mem::size_of::<u32>())) as u64;
        drop(old_buckets);
        self.charge.release(old_bytes);
        Ok(())
    }

    fn intern_tuple(
        &mut self,
        encoded: &[u8],
        desc: &str,
        row_no: u64,
        check: Option<&super::Check>,
    ) -> Result<u32> {
        let hash = hash_tuple(encoded);
        if let Some(id) = self.find_tuple(encoded, hash, check)? {
            return Ok(id);
        }
        let id = self.key_hashes.len();
        if id >= EMPTY_SLOT as usize {
            return Err(Error::invalid(format!(
                "{desc}: parent table exceeded {} distinct join keys after {row_no} parent rows",
                EMPTY_SLOT
            )));
        }
        if self.buckets.is_empty()
            || ((id as u64) + 1).saturating_mul(10) > (self.buckets.len() as u64).saturating_mul(7)
        {
            self.grow_buckets(desc, row_no, check)?;
        }
        let mask = self.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        let mut scanned = 0u64;
        while self.buckets[slot] != EMPTY_SLOT {
            scanned += 1;
            if scanned.is_multiple_of(4096)
                && let Some(c) = check
            {
                c()?;
            }
            slot = (slot + 1) & mask;
        }
        let offsets_add = if self.key_offsets.is_empty() { 2 } else { 1 };
        reserve_vec_growth(
            &mut self.key_arena,
            encoded.len(),
            &mut self.charge,
            desc,
            row_no,
        )?;
        reserve_vec_growth(
            &mut self.key_offsets,
            offsets_add,
            &mut self.charge,
            desc,
            row_no,
        )?;
        reserve_vec_growth(&mut self.key_hashes, 1, &mut self.charge, desc, row_no)?;
        reserve_vec_growth(&mut self.heads_tails, 1, &mut self.charge, desc, row_no)?;

        if self.key_offsets.is_empty() {
            self.key_offsets.push(0);
        }
        self.key_arena.extend_from_slice(encoded);
        self.key_offsets.push(self.key_arena.len());
        self.key_hashes.push(hash);
        self.heads_tails.push((EMPTY_SLOT, EMPTY_SLOT));

        self.buckets[slot] = id as u32;
        Ok(id as u32)
    }

    fn push_terms(
        &mut self,
        row_terms: &mut Vec<Term>,
        desc: &str,
        row_no: u64,
    ) -> Result<Range<u32>> {
        let start = self.term_entries.len();
        let end = start
            .checked_add(row_terms.len())
            .filter(|&e| e <= EMPTY_SLOT as usize)
            .ok_or_else(|| {
                Error::invalid(format!(
                    "{desc}: parent table exceeded {} subjects after {row_no} parent rows",
                    EMPTY_SLOT
                ))
            })?;
        let mut arena_bytes = 0usize;
        let mut extra_count = 0usize;
        let mut extra_heap = 0u64;
        for t in row_terms.iter() {
            match t {
                Term::NamedNode(n) => {
                    arena_bytes = arena_bytes.checked_add(n.as_str().len()).ok_or_else(|| {
                        Error::invalid(format!(
                            "{desc}: parent table subject arena overflow after {row_no} parent rows"
                        ))
                    })?;
                }
                Term::BlankNode(b) => {
                    arena_bytes = arena_bytes.checked_add(b.as_str().len()).ok_or_else(|| {
                        Error::invalid(format!(
                            "{desc}: parent table subject arena overflow after {row_no} parent rows"
                        ))
                    })?;
                }
                other => {
                    extra_count += 1;
                    extra_heap = extra_heap.saturating_add(extra_term_heap_bytes(other));
                }
            }
        }
        // Admit non-negotiable extra-term heap bytes first, then arena & vector growth.
        self.charge.reserve(extra_heap, desc, row_no)?;
        let grow_res = (|| -> Result<()> {
            reserve_string_growth(
                &mut self.term_arena,
                arena_bytes,
                &mut self.charge,
                desc,
                row_no,
            )?;
            reserve_vec_growth(
                &mut self.term_entries,
                row_terms.len(),
                &mut self.charge,
                desc,
                row_no,
            )?;
            if extra_count > 0 {
                reserve_vec_growth(
                    &mut self.extra_terms,
                    extra_count,
                    &mut self.charge,
                    desc,
                    row_no,
                )?;
            }
            Ok(())
        })();
        if let Err(e) = grow_res {
            self.charge.release(extra_heap);
            return Err(e);
        }
        for t in row_terms.drain(..) {
            match t {
                Term::NamedNode(n) => {
                    let s = self.term_arena.len();
                    self.term_arena.push_str(n.as_str());
                    let e = self.term_arena.len();
                    self.term_entries.push(StoredTerm::Iri { start: s, end: e });
                }
                Term::BlankNode(b) => {
                    let s = self.term_arena.len();
                    self.term_arena.push_str(b.as_str());
                    let e = self.term_arena.len();
                    self.term_entries
                        .push(StoredTerm::Blank { start: s, end: e });
                }
                other => {
                    let idx = self.extra_terms.len();
                    self.extra_terms.push(compact_extra_term(other));
                    self.term_entries.push(StoredTerm::Extra(idx));
                }
            }
        }
        Ok(start as u32..end as u32)
    }

    fn link_terms(
        &mut self,
        tuple_id: u32,
        term_range: Range<u32>,
        desc: &str,
        row_no: u64,
    ) -> Result<()> {
        let count = (term_range.end - term_range.start) as usize;
        if count == 0 {
            return Ok(());
        }
        let next_len = self.postings.len().checked_add(count).ok_or_else(|| {
            Error::invalid(format!(
                "{desc}: parent table posting count overflow after {row_no} parent rows"
            ))
        })?;
        if next_len > EMPTY_SLOT as usize {
            return Err(Error::invalid(format!(
                "{desc}: parent table exceeded {} parent-subject postings after {row_no} parent rows",
                EMPTY_SLOT
            )));
        }
        reserve_vec_growth(&mut self.postings, count, &mut self.charge, desc, row_no)?;
        let (head, tail) = &mut self.heads_tails[tuple_id as usize];
        for term_id in term_range {
            let posting_id = self.postings.len() as u32;
            self.postings.push(Posting {
                term_id,
                next: EMPTY_SLOT,
            });
            if *head == EMPTY_SLOT {
                *head = posting_id;
                *tail = posting_id;
            } else {
                self.postings[*tail as usize].next = posting_id;
                *tail = posting_id;
            }
        }
        Ok(())
    }

    #[inline]
    fn materialize_term(&self, term_id: usize) -> Term {
        match self.term_entries[term_id] {
            StoredTerm::Iri { start, end } => {
                Term::NamedNode(NamedNode::new_unchecked(&self.term_arena[start..end]))
            }
            StoredTerm::Blank { start, end } => {
                Term::BlankNode(BlankNode::new_unchecked(&self.term_arena[start..end]))
            }
            StoredTerm::Extra(idx) => self.extra_terms[idx].clone(),
        }
    }

    /// Stream every parent subject matching `encoded` in insertion order without
    /// buffering the posting chain, checking `check` periodically and stopping early
    /// when `f` returns `Ok(false)` or `Err`.
    fn probe_each(
        &self,
        encoded: &[u8],
        check: Option<&super::Check>,
        mut f: impl FnMut(Term) -> Result<bool>,
    ) -> Result<()> {
        let hash = hash_tuple(encoded);
        let Some(tuple_id) = self.find_tuple(encoded, hash, check)? else {
            return Ok(());
        };
        let mut cur = self.heads_tails[tuple_id as usize].0;
        let mut visited = 0u64;
        while cur != EMPTY_SLOT {
            visited += 1;
            if visited.is_multiple_of(4096)
                && let Some(c) = check
            {
                c()?;
            }
            let posting = self.postings[cur as usize];
            if !f(self.materialize_term(posting.term_id as usize))? {
                break;
            }
            cur = posting.next;
        }
        Ok(())
    }

    #[cfg(test)]
    fn probe(&self, encoded: &[u8], out: &mut Vec<Term>) {
        let _ = self.probe_each(encoded, None, |t| {
            out.push(t);
            Ok(true)
        });
    }
}

/// Reusable per-row scratch buffers for evaluating and length-prefix encoding join key
/// tuples without per-row or per-lookup heap allocations.
#[derive(Default)]
struct KeyScratch {
    text: String,
    val_ranges: Vec<(usize, usize)>,
    col_ranges: Vec<(usize, usize)>,
    vals: Vec<(String, Nat)>,
    encoded: Vec<u8>,
    odometer: Vec<usize>,
}

impl KeyScratch {
    /// Total number of key tuple combinations for this row, or `None` if it exceeds
    /// [`MAX_ROW_VALUES`].
    fn combo_count(&self) -> Option<usize> {
        let mut product = 1usize;
        for &(start, end) in &self.col_ranges {
            let count = end - start;
            product = product.saturating_mul(count);
            if product > MAX_ROW_VALUES {
                return None;
            }
        }
        Some(product)
    }

    /// Visit every tuple combination in lexicographical order (last column varying
    /// fastest), passing the compact length-prefixed byte slice to `f`.
    fn for_each_encoded_tuple(&mut self, mut f: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let ncols = self.col_ranges.len();
        if self.col_ranges.iter().all(|&(s, e)| e - s == 1) {
            self.encoded.clear();
            for &(s, _) in &self.col_ranges {
                let (vs, ve) = self.val_ranges[s];
                encode_opt_field(Some(&self.text[vs..ve]), &mut self.encoded);
            }
            return f(&self.encoded);
        }
        self.odometer.clear();
        self.odometer.resize(ncols, 0);
        loop {
            self.encoded.clear();
            for col in 0..ncols {
                let (cs, _) = self.col_ranges[col];
                let (vs, ve) = self.val_ranges[cs + self.odometer[col]];
                encode_opt_field(Some(&self.text[vs..ve]), &mut self.encoded);
            }
            f(&self.encoded)?;
            let mut col = ncols;
            let mut advanced = false;
            while col > 0 {
                col -= 1;
                let (cs, ce) = self.col_ranges[col];
                let len = ce - cs;
                self.odometer[col] += 1;
                if self.odometer[col] < len {
                    advanced = true;
                    break;
                }
                self.odometer[col] = 0;
            }
            if !advanced {
                break;
            }
        }
        Ok(())
    }
}

/// One read of a source.
struct Scan {
    kind: ScanKind,
    refs: Refs,
    maps: Vec<CMap>,
}

enum ScanKind {
    Source(usize),
    /// a join of two SQL tables on one connection
    Join {
        child_source: usize,
        parent_source: usize,
        child_refs: usize,
        conditions: Vec<(String, String)>,
    },
}

/// The conditions of a join as column names, when every key is a plain reference. Only
/// those joins can run in SQL.
fn plain_conditions(conditions: &[(JoinKey, JoinKey)]) -> Option<Vec<(String, String)>> {
    conditions
        .iter()
        .map(|(a, b)| Some((a.reference()?.to_string(), b.reference()?.to_string())))
        .collect()
}

fn is_sql(m: &Mapping, s: usize) -> Option<&str> {
    match &m.sources[s].kind {
        SourceKind::Sql { connection, .. } => Some(connection),
        _ => None,
    }
}

/// The plan of a mapping: the scans and the parent tables they need.
struct Plan {
    scans: Vec<Scan>,
    tables: Vec<Table>,
    /// how each join runs, for messages and `check`
    joins: Vec<String>,
}

/// The site of the term maps of a join that SQL runs, none of which has a value of one row.
const NO_SITE: usize = usize::MAX;

fn next(site: &mut usize) -> usize {
    *site += 1;
    *site - 1
}

fn plan(m: &Mapping) -> Plan {
    // the other term maps get sites after the subjects of the triples maps
    let mut next_site = m.maps.len();
    let mut tables: Vec<Table> = Vec::new();
    let mut joins = Vec::new();
    let mut scans: Vec<Scan> = Vec::new();
    for s in 0..m.sources.len() {
        let mut refs = Refs::default();
        let mut maps = Vec::new();
        for (mi, tm) in m.maps.iter().enumerate().filter(|(_, t)| t.source == s) {
            let subject = compile(&tm.subject, &mut refs, 0, mi);
            let graphs = tm
                .graphs
                .iter()
                .map(|g| compile(g, &mut refs, 0, next(&mut next_site)))
                .collect();
            let mut pos = Vec::new();
            for (pi, po) in tm.predicate_objects.iter().enumerate() {
                let preds = po
                    .predicates
                    .iter()
                    .map(|p| compile(p, &mut refs, 0, next(&mut next_site)))
                    .collect();
                let pgraphs = po
                    .graphs
                    .iter()
                    .map(|g| compile(g, &mut refs, 0, next(&mut next_site)))
                    .collect();
                let mut objs = Vec::new();
                for o in &po.objects {
                    objs.push(match o {
                        ObjectMap::Term(t) => {
                            CObj::Term(compile(t, &mut refs, 0, next(&mut next_site)))
                        }
                        ObjectMap::Join { parent, conditions } => {
                            let p = &m.maps[*parent];
                            if conditions.is_empty() && p.source == s {
                                joins.push(format!(
                                    "{} → {}: the parent's subject from the same row",
                                    tm.id, p.id
                                ));
                                CObj::SameRow(
                                    compile(&p.subject, &mut refs, 0, *parent),
                                    base_of(&p.base),
                                )
                            } else if let (Some(a), Some(b), Some(plain)) =
                                (is_sql(m, s), is_sql(m, p.source), plain_conditions(conditions))
                                && a == b
                                // a value of one row, such as a blank node per row, comes
                                // from the row of its own source, which a joined
                                // statement does not keep
                                && ![&tm.subject, &p.subject]
                                    .into_iter()
                                    .chain(&tm.graphs)
                                    .chain(&po.predicates)
                                    .chain(&po.graphs)
                                    .any(row_scoped)
                            {
                                joins.push(format!(
                                    "{} → {}: one SQL statement on connection {}: {}",
                                    tm.id,
                                    p.id,
                                    if a.is_empty() { "default" } else { a },
                                    join_sketch(m, s, p.source, &plain)
                                ));
                                scans.push(join_scan(m, mi, pi, *parent, &plain));
                                CObj::Skip
                            } else {
                                let keys: Vec<JoinKey> =
                                    conditions.iter().map(|(_, b)| b.clone()).collect();
                                let key_id = format!("{keys:?}");
                                // the calls of two joins are independent, so a random key
                                // is not shared
                                let shared = !keys.iter().any(|k| row_scoped(&k.term_map()));
                                let t = match tables.iter().position(|t| {
                                    shared && t.parent == *parent && t.key_id == key_id
                                }) {
                                    Some(t) => t,
                                    None => {
                                        tables.push(Table {
                                            parent: *parent,
                                            keys: keys.clone(),
                                            sites: keys
                                                .iter()
                                                .map(|_| next(&mut next_site))
                                                .collect(),
                                            key_id,
                                            rows: ParentTable::default(),
                                            desc: format!("the join of {} with {}", tm.id, p.id),
                                        });
                                        tables.len() - 1
                                    }
                                };
                                joins.push(format!(
                                    "{} → {}: an in-memory hash table of {}'s subjects by {}",
                                    tm.id,
                                    p.id,
                                    p.id,
                                    keys.iter()
                                        .map(JoinKey::describe)
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ));
                                CObj::Probe {
                                    table: t,
                                    keys: conditions
                                        .iter()
                                        .map(|(a, _)| {
                                            let site = next(&mut next_site);
                                            compile(&a.term_map(), &mut refs, 0, site)
                                        })
                                        .collect(),
                                }
                            }
                        }
                    });
                }
                pos.push(CPo {
                    preds,
                    objs,
                    graphs: pgraphs,
                });
            }
            maps.push(CMap {
                id: tm.id.clone(),
                base: base_of(&tm.base),
                subject,
                classes: tm.classes.clone(),
                graphs,
                pos,
            });
        }
        if !maps.is_empty() {
            scans.push(Scan {
                kind: ScanKind::Source(s),
                refs,
                maps,
            });
        }
    }
    // a parent table reads its source with the same references as the parent's own
    // scan, so that both reads are the same statement and see the rows in the same
    // order: a blank node made per row is labelled by its row number
    for t in &tables {
        let p = &m.maps[t.parent];
        let scan = scans
            .iter_mut()
            .find(|sc| matches!(sc.kind, ScanKind::Source(s) if s == p.source))
            .expect("the parent's own scan");
        compile(&p.subject, &mut scan.refs, 0, t.parent);
        for (k, site) in t.keys.iter().zip(&t.sites) {
            compile(&k.term_map(), &mut scan.refs, 0, *site);
        }
    }
    Plan {
        scans,
        tables,
        joins,
    }
}

/// The scan of a join pushed into SQL: the child's subject, predicate and graphs with
/// the parent's subject as the object.
fn join_scan(
    m: &Mapping,
    mi: usize,
    pi: usize,
    parent: usize,
    conditions: &[(String, String)],
) -> Scan {
    let tm = &m.maps[mi];
    let po = &tm.predicate_objects[pi];
    let p = &m.maps[parent];
    let mut refs = Refs::default();
    let subject = compile(&tm.subject, &mut refs, 0, mi);
    let graphs = tm
        .graphs
        .iter()
        .map(|g| compile(g, &mut refs, 0, NO_SITE))
        .collect();
    let preds = po
        .predicates
        .iter()
        .map(|x| compile(x, &mut refs, 0, NO_SITE))
        .collect();
    let pgraphs = po
        .graphs
        .iter()
        .map(|g| compile(g, &mut refs, 0, NO_SITE))
        .collect();
    // the child's references come first in the statement
    let child_refs = refs.list.len();
    let obj = compile(&p.subject, &mut refs, 1, parent);
    Scan {
        kind: ScanKind::Join {
            child_source: tm.source,
            parent_source: p.source,
            child_refs,
            conditions: conditions.to_vec(),
        },
        refs,
        maps: vec![CMap {
            id: tm.id.clone(),
            base: base_of(&tm.base),
            subject,
            classes: Vec::new(),
            graphs,
            pos: vec![CPo {
                preds,
                objs: vec![CObj::Joined(obj, base_of(&p.base))],
                graphs: pgraphs,
            }],
        }],
    }
}

fn sql_text(m: &Mapping, s: usize) -> String {
    match &m.sources[s].kind {
        SourceKind::Sql { query, .. } => match query {
            super::model::SqlQuery::Table(t) => format!("SELECT * FROM {t}"),
            super::model::SqlQuery::Query(q) => q.trim().trim_end_matches(';').to_string(),
        },
        _ => String::new(),
    }
}

/// The statement of a pushed-down join, before its columns are resolved.
fn join_sketch(
    m: &Mapping,
    child: usize,
    parent: usize,
    conditions: &[(String, String)],
) -> String {
    format!(
        "SELECT … FROM ({}) AS c JOIN ({}) AS p ON {}",
        sql_text(m, child),
        sql_text(m, parent),
        conditions
            .iter()
            .map(|(a, b)| format!("c.{a} = p.{b}"))
            .collect::<Vec<_>>()
            .join(" AND ")
    )
}

/// How each join of a mapping would run, for `sparkles map check`.
pub fn describe_joins(m: &Mapping) -> Vec<String> {
    plan(m).joins
}

// ------------------------------------------------------------------- generating ----

struct Gen<'a> {
    /// the run's base (`--base`) or else the mapping document's
    base: Option<&'a str>,
    /// the base of the triples map being generated, over `base`
    map_base: Option<Rc<str>>,
    /// the number of the current row in its source, from 1
    row_no: u64,
    /// the source of the current row
    source: usize,
    /// what the functions that need a run read
    run: RunContext,
    only_graph: Option<&'a NamedNode>,
    check: Option<&'a super::Check>,
}

/// An error about a row, naming the triples map, the row and the term map.
fn data_error(map: &str, row: &dyn Row, t: &CTerm, m: impl std::fmt::Display) -> Error {
    Error::invalid(format!(
        "triples map {map}: {}: {}: {m}",
        row.position(),
        t.desc
    ))
}

fn blank_label(s: &str) -> String {
    let mut out = String::from("m");
    functions::escape_label(s, &mut out);
    out
}

impl Gen<'_> {
    /// The string values of a term map's value: none when a reference is NULL.
    fn values(
        &mut self,
        t: &CTerm,
        row: &dyn Row,
        map: &str,
        out: &mut Vec<(String, Nat)>,
    ) -> Result<()> {
        match &t.value {
            CValue::Const(c) => {
                let cell = functions::lexical(c);
                out.push((cell.lex.into_owned(), cell.dt));
            }
            CValue::Ref(i) => {
                let mut cells = Vec::new();
                row.get(*i, &mut cells)?;
                for c in cells {
                    out.push((c.lex.into_owned(), c.dt));
                }
            }
            CValue::Tpl(parts, enc) => {
                let iri = t.tt == TermType::Iri;
                // every reference first: a NULL anywhere generates nothing, before the
                // size of the product is checked
                let mut values: Vec<Vec<Cell<'_>>> = Vec::new();
                let mut product = 1usize;
                let mut scratch = Vec::new();
                for p in parts {
                    if let CPart::Ref(i) = p {
                        if product > MAX_ROW_VALUES {
                            // past the bound only a NULL matters: nothing is kept
                            scratch.clear();
                            row.get(*i, &mut scratch)?;
                            if scratch.is_empty() {
                                return Ok(());
                            }
                            continue;
                        }
                        let mut cells = Vec::new();
                        row.get(*i, &mut cells)?;
                        if cells.is_empty() {
                            return Ok(());
                        }
                        product = product.saturating_mul(cells.len());
                        if product > MAX_ROW_VALUES {
                            values = Vec::new();
                        } else {
                            values.push(cells);
                        }
                    }
                }
                if product > MAX_ROW_VALUES {
                    return Err(too_many(map, row, &t.desc));
                }
                let mut values = values.into_iter();
                let mut acc: Vec<String> = vec![String::new()];
                for p in parts {
                    match p {
                        CPart::Text(s) => acc.iter_mut().for_each(|a| a.push_str(s)),
                        CPart::Ref(_) => {
                            let cells = values.next().expect("one value set per reference");
                            let mut next = Vec::with_capacity(acc.len() * cells.len());
                            for a in &acc {
                                for c in &cells {
                                    let mut s = a.clone();
                                    match (iri, enc) {
                                        (true, Encoding::Uri) => uri_safe(&c.lex, &mut s),
                                        (true, Encoding::Iri) => iri_safe(&c.lex, &mut s),
                                        _ => s.push_str(&c.lex),
                                    }
                                    next.push(s);
                                }
                            }
                            acc = next;
                        }
                    }
                }
                out.extend(acc.into_iter().map(|s| (s, Nat::Str)));
            }
            CValue::Fn(iri, args, site) => {
                let n = args.iter().map(|(k, _)| k + 1).max().unwrap_or(0);
                if Self::returns_term(iri) {
                    if let Some(term) = self.function_term(t, iri, args, *site, row, map)? {
                        let cell = functions::lexical(&term);
                        out.push((cell.lex.into_owned(), cell.dt));
                    }
                    return Ok(());
                }
                let mut vals: Vec<Vec<String>> = vec![Vec::new(); n];
                for (k, a) in args {
                    let mut v = Vec::new();
                    self.values(a, row, map, &mut v)?;
                    vals[*k].extend(v.into_iter().map(|(s, _)| s));
                }
                let r = functions::call(iri, &vals).map_err(|e| data_error(map, row, t, e))?;
                for c in r {
                    out.push((c.lex.into_owned(), c.dt));
                }
            }
            CValue::Fresh(site) => {
                out.push((format!("f{site}r{}", self.row_no), Nat::Str));
            }
        }
        Ok(())
    }

    fn returns_term(iri: &str) -> bool {
        functions::term_function(iri)
            || functions::run_function(iri)
            || matches!(iri.strip_prefix(functions::SPK), Some("IF" | "COALESCE"))
    }

    /// Evaluate the selected parameter's entire term map, including any
    /// language or datatype map. Unselected IF arms must never be evaluated.
    fn function_term(
        &mut self,
        t: &CTerm,
        iri: &str,
        args: &[(usize, CTerm)],
        site: CallSite,
        row: &dyn Row,
        map: &str,
    ) -> Result<Option<Term>> {
        let n = args.iter().map(|(k, _)| k + 1).max().unwrap_or(0);
        let mut first = |index| -> Result<Option<Term>> {
            for (_, arg) in args.iter().filter(|(k, _)| *k == index) {
                let mut terms = Vec::new();
                self.terms(arg, row, map, &mut terms)?;
                if let Some(v) = terms.into_iter().next() {
                    return Ok(Some(v));
                }
            }
            Ok(None)
        };
        match iri.strip_prefix(functions::SPK) {
            Some("IF") => {
                let Some(condition) = first(0)? else {
                    return Ok(None);
                };
                match functions::lexical(&condition).lex.as_ref() {
                    "true" | "1" => first(1),
                    "false" | "0" => first(2),
                    _ => Err(data_error(map, row, t, "IF needs a boolean condition")),
                }
            }
            Some("COALESCE") => {
                for k in 0..n {
                    match first(k) {
                        Ok(None) | Err(Error::Invalid(_)) => continue,
                        other => return other,
                    }
                }
                Ok(None)
            }
            _ => {
                let terms = (0..n).map(first).collect::<Result<Vec<_>>>()?;
                let result = if functions::run_function(iri) {
                    let base = self.map_base.as_deref().or(self.base);
                    let at = CallRow {
                        source: self.source,
                        row: self.row_no,
                    };
                    self.run.call(iri, &terms, base, site, at)
                } else {
                    functions::call_terms(iri, &terms)
                };
                result.map_err(|e| data_error(map, row, t, e))
            }
        }
    }

    /// The terms a term map generates for a row.
    fn terms(&mut self, t: &CTerm, row: &dyn Row, map: &str, out: &mut Vec<Term>) -> Result<()> {
        if let CValue::Const(c) = &t.value {
            // a constant literal with a datatype or language of its own, as YARRRML
            // writes them, takes them through the literal path
            if !(matches!(c, Term::Literal(_)) && (t.dt.is_some() || t.lang.is_some())) {
                out.push(c.clone());
                return Ok(());
            }
        }
        if let CValue::Fn(iri, args, site) = &t.value
            && Self::returns_term(iri)
            && t.dt.is_none()
            && t.lang.is_none()
        {
            let Some(term) = self.function_term(t, iri, args, *site, row, map)? else {
                return Ok(());
            };
            out.push(match (t.tt, term) {
                (TermType::Literal, term)
                | (TermType::Iri, term @ Term::NamedNode(_))
                | (TermType::BlankNode, term @ Term::BlankNode(_)) => term,
                (TermType::Iri, Term::BlankNode(_)) => {
                    return Err(data_error(
                        map,
                        row,
                        t,
                        "the function gives a blank node and the term map makes an IRI; set the blank node term type",
                    ));
                }
                (TermType::Iri, term) => {
                    let s = functions::lexical(&term).lex.into_owned();
                    Term::NamedNode(self.iri(s, t, row, map)?)
                }
                (TermType::BlankNode, term) => Term::BlankNode(BlankNode::new_unchecked(
                    blank_label(&functions::lexical(&term).lex),
                )),
            });
            return Ok(());
        }
        let mut vals = Vec::new();
        self.values(t, row, map, &mut vals)?;
        for (s, nat) in vals {
            out.push(match t.tt {
                TermType::Iri => Term::NamedNode(self.iri(s, t, row, map)?),
                TermType::BlankNode => Term::BlankNode(if matches!(t.value, CValue::Fresh(_)) {
                    BlankNode::new_unchecked(s)
                } else {
                    BlankNode::new_unchecked(blank_label(&s))
                }),
                TermType::Literal => Term::Literal(self.literal(s, nat, t, row, map)?),
            });
        }
        Ok(())
    }

    fn iri(&self, s: String, t: &CTerm, row: &dyn Row, map: &str) -> Result<NamedNode> {
        if oxiri::Iri::parse(s.as_str()).is_ok() {
            return NamedNode::new(s).map_err(|e| data_error(map, row, t, e));
        }
        // a triples map's own base wins, as RML-Core requires
        let Some(base) = self.map_base.as_deref().or(self.base) else {
            return Err(data_error(
                map,
                row,
                t,
                format!("{s:?} is not an absolute IRI, and the mapping has no base IRI"),
            ));
        };
        let abs = format!("{base}{s}");
        if oxiri::Iri::parse(abs.as_str()).is_err() {
            return Err(data_error(
                map,
                row,
                t,
                format!("{s:?} does not make a valid IRI with the base {base}"),
            ));
        }
        NamedNode::new(abs).map_err(|e| data_error(map, row, t, e))
    }

    fn literal(
        &mut self,
        s: String,
        nat: Nat,
        t: &CTerm,
        row: &dyn Row,
        map: &str,
    ) -> Result<Literal> {
        if let Some(l) = &t.lang {
            let tag = match l {
                CLang::Const(c) => c.clone(),
                CLang::Map(m) => {
                    let mut v = Vec::new();
                    self.values(m, row, map, &mut v)?;
                    match v.into_iter().next() {
                        Some((s, _)) => s,
                        None => return Ok(Literal::new_simple_literal(s)),
                    }
                }
            };
            return Literal::new_language_tagged_literal(s, &tag).map_err(|e| {
                data_error(
                    map,
                    row,
                    t,
                    format!("{tag:?} is not a well-formed language tag: {e}"),
                )
            });
        }
        let dt = match &t.dt {
            Some(CDt::Const(n)) => Some(n.clone()),
            Some(CDt::Map(m)) => {
                let mut v = Vec::new();
                self.values(m, row, map, &mut v)?;
                match v.into_iter().next() {
                    Some((d, _)) => Some(self.iri(d, m, row, map)?),
                    None => None,
                }
            }
            None => None,
        };
        if let Some(dt) = dt {
            let l = Literal::new_typed_literal(s, dt);
            if l.datatype()
                .as_str()
                .starts_with("http://www.w3.org/2001/XMLSchema#")
                && !sparkles_core::xsd::is_valid(&l)
            {
                return Err(data_error(
                    map,
                    row,
                    t,
                    format!("{l} is not a valid literal of its datatype"),
                ));
            }
            return Ok(l);
        }
        if !t.natural {
            return Ok(Literal::new_simple_literal(s));
        }
        Ok(match nat {
            Nat::Str => Literal::new_simple_literal(s),
            Nat::Lang(tag) => Literal::new_language_tagged_literal_unchecked(s, tag),
            other => match other.xsd() {
                Some(x) => Literal::new_typed_literal(s, NamedNode::new_unchecked(x)),
                None => Literal::new_simple_literal(s),
            },
        })
    }

    fn graph_names(
        &mut self,
        gs: &[CTerm],
        row: &dyn Row,
        map: &str,
        out: &mut Vec<GraphName>,
    ) -> Result<()> {
        let mut terms = Vec::new();
        for g in gs {
            terms.clear();
            self.terms(g, row, map, &mut terms)?;
            for t in terms.drain(..) {
                if let Term::NamedNode(n) = t {
                    if n.as_str() == DEFAULT_GRAPH_RR || n.as_str() == DEFAULT_GRAPH_RML {
                        out.push(GraphName::DefaultGraph);
                    } else {
                        out.push(GraphName::NamedNode(n));
                    }
                }
            }
        }
        Ok(())
    }

    /// Evaluate every join key of one row into `scratch`.
    /// Returns `Ok(false)` when any join key is NULL (produces no values), since NULL
    /// never joins. When `short_circuit_null` is true (parent build), evaluation stops
    /// at the first NULL key; when false (child probe), all keys are evaluated first so
    /// row errors on later keys are still reported.
    fn eval_join_keys(
        &mut self,
        keys: &[CTerm],
        row: &dyn Row,
        map: &str,
        scratch: &mut KeyScratch,
        short_circuit_null: bool,
    ) -> Result<bool> {
        scratch.text.clear();
        scratch.val_ranges.clear();
        scratch.col_ranges.clear();
        let mut any_null = false;
        for k in keys {
            let col_start = scratch.val_ranges.len();
            match &k.value {
                CValue::Const(c) => {
                    let start = scratch.text.len();
                    match c {
                        Term::NamedNode(n) => scratch.text.push_str(n.as_str()),
                        Term::BlankNode(b) => scratch.text.push_str(b.as_str()),
                        Term::Literal(l) => scratch.text.push_str(l.value()),
                        #[allow(unreachable_patterns)]
                        _ => {
                            use std::fmt::Write;
                            let _ = write!(&mut scratch.text, "{c}");
                        }
                    }
                    scratch.val_ranges.push((start, scratch.text.len()));
                }
                CValue::Ref(i) => {
                    let mut cells = Vec::new();
                    row.get(*i, &mut cells)?;
                    for c in cells {
                        let start = scratch.text.len();
                        scratch.text.push_str(&c.lex);
                        scratch.val_ranges.push((start, scratch.text.len()));
                    }
                }
                CValue::Tpl(..) | CValue::Fn(..) | CValue::Fresh(..) => {
                    scratch.vals.clear();
                    self.values(k, row, map, &mut scratch.vals)?;
                    for (s, _) in scratch.vals.drain(..) {
                        let start = scratch.text.len();
                        scratch.text.push_str(&s);
                        scratch.val_ranges.push((start, scratch.text.len()));
                    }
                }
            }
            let col_end = scratch.val_ranges.len();
            scratch.col_ranges.push((col_start, col_end));
            if col_start == col_end {
                if short_circuit_null {
                    return Ok(false);
                }
                any_null = true;
            }
        }
        Ok(!any_null)
    }

    /// The quads of map `cm` for one row.
    fn row(
        &mut self,
        cm: &CMap,
        row: &dyn Row,
        tables: &[Table],
        key_scratch: &mut KeyScratch,
        sink: &mut dyn FnMut(Quad) -> Result<()>,
        stats: &mut Stats,
    ) -> Result<()> {
        self.map_base = cm.base.clone();
        let mut subjects = Vec::new();
        self.terms(&cm.subject, row, &cm.id, &mut subjects)?;
        if subjects.is_empty() {
            return Ok(());
        }
        let subjects: Vec<NamedOrBlankNode> = subjects
            .into_iter()
            .map(|t| match t {
                Term::NamedNode(n) => Ok(n.into()),
                Term::BlankNode(b) => Ok(b.into()),
                other => Err(data_error(
                    &cm.id,
                    row,
                    &cm.subject,
                    format!("{other} cannot be a subject"),
                )),
            })
            .collect::<Result<_>>()?;
        let mut sgraphs = Vec::new();
        self.graph_names(&cm.graphs, row, &cm.id, &mut sgraphs)?;
        let only_graph = self.only_graph;
        let check = self.check;
        let mut emit = |s: &NamedOrBlankNode,
                        p: &NamedNode,
                        o: &Term,
                        g: &GraphName,
                        stats: &mut Stats|
         -> Result<()> {
            let g = match (only_graph, g) {
                (Some(only), GraphName::DefaultGraph) => GraphName::NamedNode(only.clone()),
                (Some(only), GraphName::NamedNode(n)) if n == only => g.clone(),
                (Some(_), g) => {
                    return Err(Error::invalid(format!(
                        "mapping-graph-conflict: triples map {} writes into the graph {g}, and the request addresses one graph",
                        cm.id
                    )));
                }
                (None, g) => g.clone(),
            };
            stats.quads += 1;
            if stats.quads.is_multiple_of(4096)
                && let Some(c) = check
            {
                c()?;
            }
            sink(Quad::new(s.clone(), p.clone(), o.clone(), g))
        };
        // with no graph map the default graph, and with graph maps that generate nothing
        // for this row no triple
        let default = [GraphName::DefaultGraph];
        let class_graphs: &[GraphName] = if cm.graphs.is_empty() {
            &default
        } else {
            &sgraphs
        };
        for c in &cm.classes {
            let o = Term::NamedNode(c.clone());
            for s in &subjects {
                for g in class_graphs {
                    emit(s, &rdf::TYPE.into_owned(), &o, g, stats)?;
                }
            }
        }
        let mut preds = Vec::new();
        let mut named_preds = Vec::new();
        let mut objs = Vec::new();
        let mut graphs = Vec::new();
        for po in &cm.pos {
            preds.clear();
            for p in &po.preds {
                self.terms(p, row, &cm.id, &mut preds)?;
            }
            named_preds.clear();
            for p in preds.drain(..) {
                if let Term::NamedNode(p) = p {
                    named_preds.push(p);
                }
            }
            if named_preds.is_empty() {
                continue;
            }
            let mut graphs_ready = false;
            let mut graphs_empty = false;
            if !cm.graphs.is_empty() && po.graphs.is_empty() && sgraphs.is_empty() {
                graphs_ready = true;
                graphs_empty = true;
            }
            for o in &po.objs {
                match o {
                    CObj::Term(t) => {
                        objs.clear();
                        self.terms(t, row, &cm.id, &mut objs)?;
                        if objs.is_empty() {
                            continue;
                        }
                        if !graphs_ready {
                            graphs.clear();
                            graphs.extend(sgraphs.iter().cloned());
                            self.graph_names(&po.graphs, row, &cm.id, &mut graphs)?;
                            if graphs.is_empty() {
                                if !cm.graphs.is_empty() || !po.graphs.is_empty() {
                                    graphs_empty = true;
                                } else {
                                    graphs.push(GraphName::DefaultGraph);
                                }
                            }
                            graphs_ready = true;
                        }
                        if graphs_empty {
                            continue;
                        }
                        for s in &subjects {
                            for p in &named_preds {
                                for obj in &objs {
                                    for g in &graphs {
                                        emit(s, p, obj, g, stats)?;
                                    }
                                }
                            }
                        }
                    }
                    CObj::SameRow(t, base) | CObj::Joined(t, base) => {
                        objs.clear();
                        // the parent's subject, under the parent's base
                        let own = std::mem::replace(&mut self.map_base, base.clone());
                        let r = self.terms(t, row, &cm.id, &mut objs);
                        self.map_base = own;
                        r?;
                        if objs.is_empty() {
                            continue;
                        }
                        if !graphs_ready {
                            graphs.clear();
                            graphs.extend(sgraphs.iter().cloned());
                            self.graph_names(&po.graphs, row, &cm.id, &mut graphs)?;
                            if graphs.is_empty() {
                                if !cm.graphs.is_empty() || !po.graphs.is_empty() {
                                    graphs_empty = true;
                                } else {
                                    graphs.push(GraphName::DefaultGraph);
                                }
                            }
                            graphs_ready = true;
                        }
                        if graphs_empty {
                            continue;
                        }
                        for s in &subjects {
                            for p in &named_preds {
                                for obj in &objs {
                                    for g in &graphs {
                                        emit(s, p, obj, g, stats)?;
                                    }
                                }
                            }
                        }
                    }
                    CObj::Probe { table, keys } => {
                        if !self.eval_join_keys(keys, row, &cm.id, key_scratch, false)? {
                            continue;
                        }
                        if key_scratch.combo_count().is_none() {
                            return Err(too_many(&cm.id, row, "the join's key values"));
                        }
                        if graphs_empty {
                            continue;
                        }
                        let parent_table = &tables[*table].rows;
                        let mut probed = 0u64;
                        key_scratch.for_each_encoded_tuple(|encoded| {
                            probed += 1;
                            if probed.is_multiple_of(4096)
                                && let Some(c) = check
                            {
                                c()?;
                            }
                            if graphs_empty {
                                return Ok(());
                            }
                            parent_table.probe_each(encoded, check, |obj| {
                                if !graphs_ready {
                                    graphs.clear();
                                    graphs.extend(sgraphs.iter().cloned());
                                    self.graph_names(&po.graphs, row, &cm.id, &mut graphs)?;
                                    if graphs.is_empty() {
                                        if !cm.graphs.is_empty() || !po.graphs.is_empty() {
                                            graphs_empty = true;
                                        } else {
                                            graphs.push(GraphName::DefaultGraph);
                                        }
                                    }
                                    graphs_ready = true;
                                }
                                if graphs_empty {
                                    return Ok(false);
                                }
                                for s in &subjects {
                                    for p in &named_preds {
                                        for g in &graphs {
                                            emit(s, p, &obj, g, stats)?;
                                        }
                                    }
                                }
                                Ok(true)
                            })
                        })?;
                    }
                    CObj::Skip => {}
                }
            }
        }
        Ok(())
    }
}

/// Run a mapping: read every source once and hand each quad to `sink`. A failed run may
/// have handed some quads to the sink; the callers write them to a temporary file that
/// a failure discards, so nothing is committed.
pub fn run(
    m: &Mapping,
    inputs: &Inputs,
    opts: &RunOptions,
    sink: &mut dyn FnMut(Quad) -> Result<()>,
) -> Result<Stats> {
    let mut p = plan(m);
    let mut stats = Stats {
        warnings: m.warnings.clone(),
        joins: p.joins.clone(),
        ..Default::default()
    };
    let mut g = Gen {
        base: opts.base.as_deref().or(m.base.as_deref()),
        map_base: None,
        row_no: 0,
        source: 0,
        run: RunContext::new(),
        only_graph: opts.only_graph.as_ref(),
        check: opts.check.as_ref(),
    };
    // the parent tables of in-memory joins, before the children
    let tracker = MemoryTracker::new(opts.memory_budget);
    let mut key_scratch = KeyScratch::default();
    for ti in 0..p.tables.len() {
        let parent = p.tables[ti].parent;
        let pm = &m.maps[parent];
        // the references of the parent's own scan, which hold the subject's and the keys'
        let mut refs = Refs {
            list: Vec::new(),
            index: FxHashMap::default(),
        };
        if let Some(sc) = p
            .scans
            .iter()
            .find(|sc| matches!(sc.kind, ScanKind::Source(s) if s == pm.source))
        {
            refs.list = sc.refs.list.clone();
            refs.index = sc.refs.index.clone();
        }
        let subject = compile(&pm.subject, &mut refs, 0, parent);
        g.map_base = base_of(&pm.base);
        let keys: Vec<CTerm> = p.tables[ti]
            .keys
            .iter()
            .zip(&p.tables[ti].sites)
            .map(|(k, site)| compile(&k.term_map(), &mut refs, 0, *site))
            .collect();
        g.source = pm.source;
        let mut src = source::open(&m.sources[pm.source], &refs.list, inputs, opts)?;
        let mut table = ParentTable::with_tracker(Rc::clone(&tracker));
        let mut n = 0u64;
        let desc = p.tables[ti].desc.clone();
        let mut terms = Vec::new();
        src.scan(&mut |row| {
            n += 1;
            g.row_no = n;
            terms.clear();
            g.terms(&subject, row, &pm.id, &mut terms)?;
            if terms.is_empty() {
                return Ok(());
            }
            // NULL never joins
            if !g.eval_join_keys(&keys, row, &pm.id, &mut key_scratch, true)? {
                return Ok(());
            }
            // a multi-valued key indexes every combination of its values
            if key_scratch.combo_count().is_none() {
                return Err(too_many(&pm.id, row, "the join's key values"));
            }
            let term_range = table.push_terms(&mut terms, &desc, n)?;
            let mut combo_i = 0u64;
            key_scratch.for_each_encoded_tuple(|encoded| {
                combo_i += 1;
                if combo_i.is_multiple_of(4096)
                    && let Some(c) = &opts.check
                {
                    c()?;
                }
                let tuple_id = table.intern_tuple(encoded, &desc, n, opts.check.as_ref())?;
                table.link_terms(tuple_id, term_range.clone(), &desc, n)
            })?;
            Ok(())
        })?;
        stats.rows += n;
        p.tables[ti].rows = table;
    }
    let tables = std::mem::take(&mut p.tables);
    for scan in &p.scans {
        let mut src = match &scan.kind {
            ScanKind::Source(s) => source::open(&m.sources[*s], &scan.refs.list, inputs, opts)?,
            ScanKind::Join {
                child_source,
                parent_source,
                child_refs,
                conditions,
            } => open_join(
                m,
                *child_source,
                *parent_source,
                &scan.refs.list,
                *child_refs,
                conditions,
                inputs,
                opts,
            )?,
        };
        g.source = match &scan.kind {
            ScanKind::Source(s) => *s,
            // no value of a joined row depends on its source
            ScanKind::Join { child_source, .. } => *child_source,
        };
        let mut n = 0u64;
        src.scan(&mut |row| {
            n += 1;
            g.row_no = n;
            for cm in &scan.maps {
                g.row(cm, row, &tables, &mut key_scratch, sink, &mut stats)?;
            }
            Ok(())
        })?;
        stats.rows += n;
    }
    Ok(stats)
}

#[allow(clippy::too_many_arguments)]
fn open_join(
    m: &Mapping,
    child: usize,
    parent: usize,
    refs: &[String],
    child_refs: usize,
    conditions: &[(String, String)],
    inputs: &Inputs,
    opts: &RunOptions,
) -> Result<Box<dyn source::RowSource>> {
    let (
        SourceKind::Sql {
            connection,
            query: cq,
        },
        SourceKind::Sql { query: pq, .. },
    ) = (&m.sources[child].kind, &m.sources[parent].kind)
    else {
        return Err(Error::invalid("a pushed-down join needs two SQL sources"));
    };
    let conn = inputs.connection(connection)?;
    #[cfg(feature = "mapping-sqlite")]
    {
        let (src, _sql) = source::sqlite::open_join(
            conn,
            cq,
            pq,
            &refs[..child_refs],
            &refs[child_refs..],
            conditions,
            opts,
        )?;
        Ok(src)
    }
    #[cfg(not(feature = "mapping-sqlite"))]
    {
        let _ = (conn, cq, pq, refs, child_refs, conditions, opts);
        Err(Error::Unsupported(
            "this build has no SQL sources (cargo feature mapping-sqlite)".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_fields(fields: &[Option<&str>]) -> Vec<u8> {
        let mut out = Vec::new();
        for &f in fields {
            encode_opt_field(f, &mut out);
        }
        out
    }

    fn iri(s: &str) -> Term {
        Term::NamedNode(NamedNode::new_unchecked(s))
    }

    #[test]
    fn tuple_encoding_separates_boundaries_nulls_empty_strings_and_nul_bytes() {
        let cases: &[&[Option<&str>]] = &[
            &[Some("a"), Some("bc")],
            &[Some("ab"), Some("c")],
            &[Some(""), Some("a")],
            &[Some("a"), Some("")],
            &[Some("a")],
            &[Some("")],
            &[None],
            &[Some("\0")],
            &[None, Some("")],
            &[Some(""), None],
            &[Some(""), Some("")],
            &[None, None],
            &[Some("a\0b"), Some("c")],
            &[Some("a"), Some("b\0c")],
        ];
        let mut seen = std::collections::HashSet::new();
        for &case in cases {
            let enc = encode_fields(case);
            assert!(seen.insert(enc.clone()), "collision for {case:?}: {enc:?}");
        }
        // Multi-byte varint boundary (>126 bytes and >16383 bytes)
        let s127 = "x".repeat(127);
        let s128 = "x".repeat(128);
        let s20k = "y".repeat(20_000);
        assert_ne!(
            encode_fields(&[Some(&s127), Some("x")]),
            encode_fields(&[Some(&s128), Some("")])
        );
        assert_ne!(
            encode_fields(&[Some(&s20k), Some("y")]),
            encode_fields(&[Some("y"), Some(&s20k)])
        );
    }

    #[test]
    fn parent_table_interning_preserves_duplicates_order_and_rehashes() {
        let tracker = MemoryTracker::new(None);
        let mut table = ParentTable::with_tracker(Rc::clone(&tracker));

        // Insert 500 distinct composite keys to exercise multiple bucket rehashes.
        for i in 0..500usize {
            let k1 = format!("k{i}");
            let k2 = format!("v{}", i % 17);
            let enc = encode_fields(&[Some(&k1), Some(&k2)]);
            let mut row_terms = vec![iri(&format!("http://ex.org/p/{i}"))];
            let range = table
                .push_terms(&mut row_terms, "join", i as u64 + 1)
                .unwrap();
            let id = table
                .intern_tuple(&enc, "join", i as u64 + 1, None)
                .unwrap();
            table.link_terms(id, range, "join", i as u64 + 1).unwrap();
        }
        assert_eq!(table.key_hashes.len(), 500);
        assert!(table.buckets.len() >= 1024);

        // Boundary-ambiguous keys and duplicate parent rows on the same tuple.
        let k_a_bc = encode_fields(&[Some("a"), Some("bc")]);
        let k_ab_c = encode_fields(&[Some("ab"), Some("c")]);
        let k_empty = encode_fields(&[Some("")]);
        let k_null = encode_fields(&[None]);

        let id1 = table.intern_tuple(&k_a_bc, "join", 501, None).unwrap();
        let arena_len_after_first = table.key_arena.len();
        let id1_dup = table.intern_tuple(&k_a_bc, "join", 502, None).unwrap();
        assert_eq!(id1, id1_dup);
        assert_eq!(
            table.key_arena.len(),
            arena_len_after_first,
            "duplicate tuple must reuse interned arena slice"
        );

        let id2 = table.intern_tuple(&k_ab_c, "join", 503, None).unwrap();
        assert_ne!(id1, id2);
        let id_empty = table.intern_tuple(&k_empty, "join", 504, None).unwrap();
        let id_null = table.intern_tuple(&k_null, "join", 505, None).unwrap();
        assert_ne!(id_empty, id_null);

        for (id, uri) in [
            (id1, "http://ex.org/dup/1"),
            (id1, "http://ex.org/dup/2"),
            (id1, "http://ex.org/dup/1"),
            (id2, "http://ex.org/ab_c"),
            (id_empty, "http://ex.org/empty"),
            (id_null, "http://ex.org/null"),
        ] {
            let mut ts = vec![iri(uri)];
            let r = table.push_terms(&mut ts, "join", 600).unwrap();
            table.link_terms(id, r, "join", 600).unwrap();
        }

        let mut out = Vec::new();
        table.probe(&k_a_bc, &mut out);
        assert_eq!(
            out,
            vec![
                iri("http://ex.org/dup/1"),
                iri("http://ex.org/dup/2"),
                iri("http://ex.org/dup/1"),
            ]
        );
        out.clear();
        table.probe(&k_ab_c, &mut out);
        assert_eq!(out, vec![iri("http://ex.org/ab_c")]);
        out.clear();
        table.probe(&k_empty, &mut out);
        assert_eq!(out, vec![iri("http://ex.org/empty")]);
        out.clear();
        table.probe(&k_null, &mut out);
        assert_eq!(out, vec![iri("http://ex.org/null")]);

        assert!(tracker.used() > 0);
        drop(table);
        assert_eq!(
            tracker.used(),
            0,
            "dropping parent table must release all charges"
        );
    }

    #[test]
    fn parent_table_memory_budget_admits_before_alloc_combines_and_releases_on_drop() {
        let limit = 4096u64;
        let tracker = MemoryTracker::new(Some(limit));
        let mut t1 = ParentTable::with_tracker(Rc::clone(&tracker));
        let mut t2 = ParentTable::with_tracker(Rc::clone(&tracker));

        // Populate t1 partially within budget.
        for i in 0..8usize {
            let enc = encode_fields(&[Some(&format!("t1-{i}"))]);
            let mut ts = vec![iri(&format!("http://ex.org/t1/{i}"))];
            let r = t1.push_terms(&mut ts, "join t1", i as u64 + 1).unwrap();
            let id = t1
                .intern_tuple(&enc, "join t1", i as u64 + 1, None)
                .unwrap();
            t1.link_terms(id, r, "join t1", i as u64 + 1).unwrap();
        }
        let used_by_t1 = tracker.used();
        assert!(used_by_t1 > 0 && used_by_t1 <= limit);

        // Grow t2 until the combined budget refuses cleanly.
        let mut failed = false;
        for i in 0..500usize {
            let enc = encode_fields(&[Some(&format!("t2-{i}-padding-key"))]);
            let mut ts = vec![iri(&format!("http://ex.org/t2/subject/{i}"))];
            let res = t2
                .push_terms(&mut ts, "join t2", i as u64 + 1)
                .and_then(|r| {
                    let id = t2.intern_tuple(&enc, "join t2", i as u64 + 1, None)?;
                    t2.link_terms(id, r, "join t2", i as u64 + 1)
                });
            assert!(
                tracker.used() <= limit,
                "charged memory {} exceeded limit {}",
                tracker.used(),
                limit
            );
            assert!(
                tracker.peak() <= limit,
                "peak memory {} exceeded limit {}",
                tracker.peak(),
                limit
            );
            if let Err(err) = res {
                let msg = err.to_string();
                assert!(msg.contains("join t2"), "{msg}");
                assert!(msg.contains("memory budget"), "{msg}");
                failed = true;
                break;
            }
        }
        assert!(failed, "combined parent tables should hit the tight budget");

        drop(t2);
        assert_eq!(
            tracker.used(),
            used_by_t1,
            "dropping t2 must leave exactly t1's charge"
        );
        drop(t1);
        assert_eq!(
            tracker.used(),
            0,
            "dropping all parent tables must release every charged byte"
        );
    }

    #[test]
    fn retained_subjects_drop_caller_overcapacity_slack_and_charge_exact_bytes() {
        let tracker = MemoryTracker::new(Some(1024));
        let mut table = ParentTable::with_tracker(Rc::clone(&tracker));

        // Build NamedNode, BlankNode, and Literal backed by huge over-allocated Strings.
        let mut big_iri = String::with_capacity(8192);
        big_iri.push_str("http://ex.org/s/1");
        let mut big_blank = String::with_capacity(8192);
        big_blank.push_str("f0r1");
        let mut big_lit = String::with_capacity(8192);
        big_lit.push_str("hello");
        let mut big_dt = String::with_capacity(8192);
        big_dt.push_str("http://ex.org/dt");

        let mut row_terms = vec![
            Term::NamedNode(NamedNode::new_unchecked(big_iri)),
            Term::BlankNode(BlankNode::new_unchecked(big_blank)),
            Term::Literal(Literal::new_typed_literal(
                big_lit,
                NamedNode::new_unchecked(big_dt),
            )),
        ];
        // Fits easily inside the 1 KiB budget because caller over-capacity is not retained.
        let range = table.push_terms(&mut row_terms, "join", 1).unwrap();
        assert_eq!(range, 0..3);
        assert!(table.term_arena.capacity() <= 64);
        assert_eq!(table.extra_terms.len(), 1);
        assert!(tracker.peak() <= 1024);

        let key = encode_fields(&[Some("k")]);
        let tid = table.intern_tuple(&key, "join", 1, None).unwrap();
        table.link_terms(tid, range, "join", 1).unwrap();

        let mut out = Vec::new();
        table.probe(&key, &mut out);
        assert_eq!(
            out,
            vec![
                iri("http://ex.org/s/1"),
                Term::BlankNode(BlankNode::new_unchecked("f0r1")),
                Term::Literal(Literal::new_typed_literal(
                    "hello",
                    NamedNode::new_unchecked("http://ex.org/dt"),
                )),
            ]
        );
        drop(table);
        assert_eq!(tracker.used(), 0);
    }

    #[test]
    fn reserve_vec_growth_admits_relocation_peak_before_reallocation() {
        // Element size is 8 bytes (u64). Initial capacity = 8 (64 bytes).
        // Growing to 9 elements (exact fallback) has relocation peak 64 + 72 = 136 bytes.
        let tracker_tight = MemoryTracker::new(Some(120));
        let mut charge_tight = MemoryCharge::new(Rc::clone(&tracker_tight));
        let mut v_tight: Vec<u64> = Vec::new();
        reserve_vec_growth(&mut v_tight, 8, &mut charge_tight, "join", 1).unwrap();
        v_tight.extend(0..8);
        assert_eq!(tracker_tight.used(), 64);
        // Steady-state 9 * 8 = 72 <= 120, but relocation peak 64 + 72 = 136 > 120 must refuse!
        let err = reserve_vec_growth(&mut v_tight, 1, &mut charge_tight, "join", 2)
            .unwrap_err()
            .to_string();
        assert!(err.contains("memory budget"), "{err}");
        assert_eq!(
            v_tight.capacity(),
            8,
            "vector must not reallocate on refusal"
        );
        assert_eq!(tracker_tight.used(), 64);
        drop(charge_tight);
        assert_eq!(tracker_tight.used(), 0);

        // With 136 bytes budget, exact relocation peak (64 + 72 = 136) succeeds and settles at 72.
        let tracker_ok = MemoryTracker::new(Some(136));
        let mut charge_ok = MemoryCharge::new(Rc::clone(&tracker_ok));
        let mut v_ok: Vec<u64> = Vec::new();
        reserve_vec_growth(&mut v_ok, 8, &mut charge_ok, "join", 1).unwrap();
        v_ok.extend(0..8);
        reserve_vec_growth(&mut v_ok, 1, &mut charge_ok, "join", 2).unwrap();
        v_ok.push(8);
        assert_eq!(tracker_ok.peak(), 136);
        assert_eq!(tracker_ok.used(), (v_ok.capacity() * 8) as u64);
        drop(charge_ok);
        assert_eq!(tracker_ok.used(), 0);
    }

    #[test]
    fn rehash_and_probe_each_honor_cancellation() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        // 1. Cancellation fires inside grow_buckets rehash loop (>4096 entries) and releases peak.
        let tracker = MemoryTracker::new(None);
        let mut table = ParentTable::with_tracker(Rc::clone(&tracker));
        let cancel_rehash = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel_rehash);
        let check: super::super::Check = Arc::new(move || {
            if flag.load(Ordering::Relaxed) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        // Insert 5,734 distinct keys (fills 8,192 buckets right up to 70% load: 5734*10 <= 8192*7).
        for i in 0..5734usize {
            let enc = encode_fields(&[Some(&format!("k{i}"))]);
            table
                .intern_tuple(&enc, "join", i as u64 + 1, Some(&check))
                .unwrap();
        }
        assert_eq!(table.buckets.len(), 8192);
        let used_before_rehash = tracker.used();
        // Next distinct key triggers grow_buckets (8192 -> 16384) over 5734 entries (>4096).
        cancel_rehash.store(true, Ordering::Relaxed);
        let enc_trigger = encode_fields(&[Some("k-trigger")]);
        let res = table.intern_tuple(&enc_trigger, "join", 5735, Some(&check));
        assert!(matches!(res, Err(Error::Cancelled)), "{res:?}");
        assert_eq!(table.buckets.len(), 8192);
        assert_eq!(
            tracker.used(),
            used_before_rehash,
            "cancelled rehash must release replacement bucket charge"
        );
        drop(table);
        assert_eq!(tracker.used(), 0);

        // 2. Cancellation fires inside probe_each posting-chain traversal (>4096 postings).
        let tracker2 = MemoryTracker::new(None);
        let mut table2 = ParentTable::with_tracker(Rc::clone(&tracker2));
        let shared_key = encode_fields(&[Some("hot")]);
        let tid = table2.intern_tuple(&shared_key, "join", 1, None).unwrap();
        for i in 0..6000usize {
            let mut ts = vec![iri(&format!("http://ex.org/p/{i}"))];
            let r = table2.push_terms(&mut ts, "join", i as u64 + 1).unwrap();
            table2.link_terms(tid, r, "join", i as u64 + 1).unwrap();
        }
        let cancel_probe = Arc::new(AtomicBool::new(true));
        let flag2 = Arc::clone(&cancel_probe);
        let check2: super::super::Check = Arc::new(move || {
            if flag2.load(Ordering::Relaxed) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        let seen = AtomicUsize::new(0);
        let res = table2.probe_each(&shared_key, Some(&check2), |_| {
            seen.fetch_add(1, Ordering::Relaxed);
            Ok(true)
        });
        assert!(matches!(res, Err(Error::Cancelled)), "{res:?}");
        assert!(
            seen.load(Ordering::Relaxed) < 4096,
            "probe_each should stop at the 4096 cancellation checkpoint, saw {}",
            seen.load(Ordering::Relaxed)
        );
        drop(table2);
        assert_eq!(tracker2.used(), 0);
    }

    #[test]
    fn bucket_collision_scans_in_find_tuple_and_grow_buckets_honor_cancellation() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        // Construct a single contiguous 5,000-slot collision cluster sharing hash 0.
        let tracker = MemoryTracker::new(None);
        let mut table = ParentTable::with_tracker(Rc::clone(&tracker));
        table.buckets = vec![EMPTY_SLOT; 8192];
        table.charge.reserve(8192 * 4, "join", 1).unwrap();
        table.key_offsets.push(0);
        for i in 0..5000usize {
            let k = encode_fields(&[Some(&format!("c{i}"))]);
            table.key_arena.extend_from_slice(&k);
            table.key_offsets.push(table.key_arena.len());
            table.key_hashes.push(0);
            table.heads_tails.push((EMPTY_SLOT, EMPTY_SLOT));
            table.buckets[i] = i as u32;
        }
        let used_before = tracker.used();

        let cancelled = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&cancelled);
        let check: super::super::Check = Arc::new(move || {
            if flag.load(Ordering::Relaxed) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });

        // 1. find_tuple scanning past 4,096 colliding slots cancels cleanly.
        let missing = encode_fields(&[Some("missing")]);
        let res = table.find_tuple(&missing, 0, Some(&check));
        assert!(matches!(res, Err(Error::Cancelled)), "{res:?}");

        // 2. grow_buckets inner collision scan cancels cleanly and releases peak charge.
        let res = table.grow_buckets("join", 5001, Some(&check));
        assert!(matches!(res, Err(Error::Cancelled)), "{res:?}");
        assert_eq!(table.buckets.len(), 8192);
        assert_eq!(tracker.used(), used_before);

        drop(table);
        assert_eq!(tracker.used(), 0);
    }

    #[test]
    fn compact_extra_term_preserves_directional_literals_and_charges_nested_triples() {
        let mut big_val = String::with_capacity(4096);
        big_val.push_str("مرحبا");
        let mut big_lang = String::with_capacity(4096);
        big_lang.push_str("ar");
        let dir_lit = Term::Literal(Literal::new_directional_language_tagged_literal_unchecked(
            big_val,
            big_lang,
            oxrdf::BaseDirection::Rtl,
        ));

        let mut big_s = String::with_capacity(4096);
        big_s.push_str("http://ex.org/s");
        let mut big_p = String::with_capacity(4096);
        big_p.push_str("http://ex.org/p");
        let nested_triple = Term::Triple(Box::new(oxrdf::Triple::new(
            NamedNode::new_unchecked(big_s),
            NamedNode::new_unchecked(big_p),
            dir_lit.clone(),
        )));

        let expected_dir_bytes = "مرحبا".len() as u64 + "ar".len() as u64;
        assert_eq!(extra_term_heap_bytes(&dir_lit), expected_dir_bytes);
        let expected_triple_bytes = (std::mem::size_of::<oxrdf::Triple>() as u64)
            + "http://ex.org/s".len() as u64
            + "http://ex.org/p".len() as u64
            + expected_dir_bytes;
        assert_eq!(extra_term_heap_bytes(&nested_triple), expected_triple_bytes);

        let tracker = MemoryTracker::new(Some(2048));
        let mut table = ParentTable::with_tracker(Rc::clone(&tracker));
        let mut row_terms = vec![dir_lit, nested_triple];
        let range = table.push_terms(&mut row_terms, "join", 1).unwrap();
        let key = encode_fields(&[Some("k")]);
        let tid = table.intern_tuple(&key, "join", 1, None).unwrap();
        table.link_terms(tid, range, "join", 1).unwrap();

        let mut out = Vec::new();
        table.probe(&key, &mut out);
        assert_eq!(out.len(), 2);
        match &out[0] {
            Term::Literal(l) => {
                assert_eq!(l.value(), "مرحبا");
                assert_eq!(l.language(), Some("ar"));
                assert_eq!(l.direction(), Some(oxrdf::BaseDirection::Rtl));
            }
            other => panic!("expected directional literal, got {other:?}"),
        }
        match &out[1] {
            Term::Triple(tr) => {
                assert_eq!(
                    tr.subject,
                    NamedNode::new_unchecked("http://ex.org/s").into()
                );
                assert_eq!(tr.predicate, NamedNode::new_unchecked("http://ex.org/p"));
                assert_eq!(tr.object, out[0]);
            }
            other => panic!("expected nested triple term, got {other:?}"),
        }
        drop(table);
        assert_eq!(tracker.used(), 0);
    }
}

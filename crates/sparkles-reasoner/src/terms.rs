//! Term handling for the engine: classification and decoding of ids, plus a local
//! dictionary for terms that do not exist in the store yet (head constants, literals
//! computed by builtins, blank nodes from `makeTemp` / `makeSkolem`).
//!
//! The local dictionary is charged to the run's budget ([`Terms::set_budget`]): each
//! term's key twice (the map's and the table's copy), its map entry, the map's growth
//! and each segment of the table when it is first used, before they are allocated; and
//! the regular expressions it compiled, at an estimate each.

use crate::budget::{Budget, BudgetFailure, Held, table_bytes, table_grown};
mod key;
mod regex;
use oxrdf::{BlankNode, Literal, NamedNode, Term};
pub(crate) use regex::BudgetRegex;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::id::{self, Id, Tag};
use sparkles_core::sparql::value::Value;
use sparkles_core::store::Snapshot;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

#[cfg(test)]
thread_local! {
    pub(crate) static TAIL_COLUMN_WRITTEN: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
    // One-shot interleaving at the unlocked, fully prepared publication boundary.
    static REGEX_PREPARED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// Regular expressions compiled for `regex` with a pattern that is not a constant, kept
/// at most: a full cache starts over.
const REGEX_CACHE: usize = 256;
/// The heap of a key's map entry besides the key's bytes, and of a table slot.
const ENTRY_BYTES: usize = size_of::<(Vec<u8>, u64)>();
const SLOT_BYTES: usize = size_of::<OnceLock<LocalTerm>>();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Iri,
    BNode,
    Literal,
    /// RDF 1.2 triple term: valid as an object only
    Triple,
    Other,
}

/// Kind of a vocabulary key (`<iri`, `"literal`, `(triple`).
fn key_kind(k: &[u8]) -> Kind {
    match k.first() {
        Some(b'<') => Kind::Iri,
        Some(b'"') => Kind::Literal,
        Some(b'(') => Kind::Triple,
        _ => Kind::Other,
    }
}

#[derive(Clone, Debug)]
pub(crate) enum LocalTerm {
    /// vocabulary key of an IRI or literal
    Key(Vec<u8>),
    /// an unkeyed fresh blank node (`makeTemp` or restricted chase null)
    BNode,
    /// a deterministically keyed blank node (`makeSkolem` `\0sk` or chase null `\0ch`),
    /// retaining its canonical key for thread-count-independent ordering while rendering as `r<hex>`
    KeyedBNode(Vec<u8>),
    /// A rule-level constant, keyed by its original label rather than a session slot.
    RuleBNode(Vec<u8>),
    /// The tail of a relation fact of arity 3 or more (item 839): its key, `\0tl`, the
    /// relation's key and the columns after the first, as little-endian `u64`s. It has no
    /// RDF term and is never written.
    Tail(Vec<u8>),
}

/// The prefix of a tail's key.
pub(crate) const TAIL: &[u8] = b"\0tl";

/// The prefix of a `makeSkolem` blank node's key (`\0sk`).
pub(crate) const SKOLEM_BNODE: &[u8] = b"\0sk";

/// The prefix of a deterministic existential chase null's key (`\0ch`).
pub(crate) const CHASE_NULL: &[u8] = b"\0ch";

#[derive(Default)]
struct Locals {
    map: FxHashMap<Vec<u8>, u64>,
    /// local ids handed out
    len: u64,
    /// whether any local blank node (`LocalTerm::BNode` or `LocalTerm::RuleBNode`) was allocated
    has_bnode: bool,
}

/// The local terms by local id, append-only, read without a lock: segment `k` holds
/// `SEGMENT << k` slots.
struct LocalTable {
    segments: Vec<OnceLock<Box<[OnceLock<LocalTerm>]>>>,
}

const SEGMENT: u64 = 1024;

impl LocalTable {
    fn new() -> LocalTable {
        LocalTable {
            segments: (0..40).map(|_| OnceLock::new()).collect(),
        }
    }

    fn at(i: u64) -> (usize, usize) {
        let k = 63 - (i / SEGMENT + 1).leading_zeros() as u64;
        (k as usize, (i - SEGMENT * ((1 << k) - 1)) as usize)
    }

    fn get(&self, i: u64) -> Option<&LocalTerm> {
        let (k, off) = Self::at(i);
        self.segments.get(k)?.get()?.get(off)?.get()
    }

    /// The bytes slot `i` makes the table allocate: its segment's, when it is the
    /// segment's first.
    fn growth(&self, i: u64) -> usize {
        let (k, _) = Self::at(i);
        match self.segments.get(k) {
            Some(s) if s.get().is_none() => (SEGMENT << k) as usize * SLOT_BYTES,
            _ => 0,
        }
    }

    /// Set slot `i` (each slot once, by the holder of the write lock).
    fn set(&self, i: u64, t: LocalTerm) {
        let (k, off) = Self::at(i);
        let seg =
            self.segments[k].get_or_init(|| (0..(SEGMENT << k)).map(|_| OnceLock::new()).collect());
        let _ = seg[off].set(t);
    }
}

/// The length of a tail's key with `cols` columns.
fn tail_len(cols: usize) -> Option<usize> {
    cols.checked_add(1)?.checked_mul(8)?.checked_add(TAIL.len())
}

/// Write a tail's key (`TAIL`, `rel`, and `cols`) into `dst`, whose length must equal
/// `tail_len(cols.len())`. A stopped lookup must discard the partial key.
fn write_tail_key(
    dst: &mut [u8],
    rel: u64,
    cols: &[u64],
    mut poll_stop: impl FnMut() -> bool,
) -> Option<()> {
    dst[..TAIL.len()].copy_from_slice(TAIL);
    let mut off = TAIL.len();
    dst[off..off + 8].copy_from_slice(&rel.to_le_bytes());
    off += 8;
    for c in cols {
        if poll_stop() {
            return None;
        }
        dst[off..off + 8].copy_from_slice(&c.to_le_bytes());
        off += 8;
        #[cfg(test)]
        TAIL_COLUMN_WRITTEN.with_borrow_mut(|hook| {
            if let Some(f) = hook {
                f();
            }
        });
    }
    Some(())
}

/// Write a chase-null key (`CHASE_NULL`, `rule_id`, `exist_idx`, and `frontier`) into `dst`.
fn write_chase_null_key(dst: &mut [u8], rule_id: usize, exist_idx: usize, frontier: &[u64]) {
    dst[..CHASE_NULL.len()].copy_from_slice(CHASE_NULL);
    let mut off = CHASE_NULL.len();
    dst[off..off + 8].copy_from_slice(&(rule_id as u64).to_le_bytes());
    off += 8;
    dst[off..off + 8].copy_from_slice(&(exist_idx as u64).to_le_bytes());
    off += 8;
    for &a in frontier {
        dst[off..off + 8].copy_from_slice(&a.to_le_bytes());
        off += 8;
    }
}

/// The key of a tail: [`TAIL`], the relation's key and the columns.
fn tail_key(rel: u64, cols: &[u64], poll_stop: impl FnMut() -> bool) -> Option<Vec<u8>> {
    let n = tail_len(cols.len())?;
    let mut key = Vec::new();
    key.try_reserve_exact(n).ok()?;
    key.resize(n, 0);
    write_tail_key(&mut key, rel, cols, poll_stop)?;
    Some(key)
}

/// The relation key and the columns of a tail's key, or `None` when `key` is not one.
pub(crate) fn split_tail_key(key: &[u8]) -> Option<(u64, Vec<u64>)> {
    let rest = key.strip_prefix(TAIL)?;
    let (words, extra) = rest.as_chunks::<8>();
    let (rel, cols) = words.split_first()?;
    extra.is_empty().then(|| {
        (
            u64::from_le_bytes(*rel),
            cols.iter().map(|c| u64::from_le_bytes(*c)).collect(),
        )
    })
}

fn rule_bnode_label_len(key: &[u8]) -> usize {
    8 + 2 * (key.len() - 3)
}

fn rule_bnode_term(key: &[u8]) -> Term {
    use std::fmt::Write;
    let mut label = String::with_capacity(rule_bnode_label_len(key));
    label.push_str("spkrule_");
    for byte in &key[3..] {
        write!(label, "{byte:02x}").expect("String write");
    }
    Term::BlankNode(BlankNode::new_unchecked(label))
}

/// Decode a serialized vocabulary key after charging its RDF heap estimate to `budget`.
pub(crate) fn decode_key_controlled(
    key: &[u8],
    budget: &Arc<Budget>,
) -> Result<(Term, Held), BudgetFailure> {
    let mut decoded = Held::new(budget);
    decoded.try_grow(key.len().saturating_mul(8).saturating_add(256))?;
    Ok((id::key_to_term(key), decoded))
}

/// Decode a store-backed (non-local) term id from `snap` after reserving reconstruction
/// and RDF heap space in `budget`.
pub(crate) fn decode_store_term_controlled(
    snap: &Snapshot,
    raw: u64,
    budget: &Arc<Budget>,
) -> Result<(Option<Term>, Held), BudgetFailure> {
    let id = Id(raw);
    let mut decoded = Held::new(budget);
    let mut decode = |key: &[u8]| -> Result<Term, BudgetFailure> {
        decoded.try_grow(key.len().saturating_mul(8).saturating_add(256))?;
        Ok(id::key_to_term(key))
    };
    let term = match id.tag() {
        Tag::Vocab => {
            let mut reconstruction = Held::new(budget);
            snap.generation
                .vocab
                .get_with_checked(
                    snap.generation.vocab.rank_or_end(id),
                    |capacity| reconstruction.try_set(capacity.saturating_mul(2)),
                    decode,
                )?
                .transpose()?
        }
        Tag::Delta => snap
            .generation
            .dvocab
            .with(|vocab| vocab.get(id.payload()).map(&mut decode).transpose())?,
        _ => {
            decoded.try_grow(id::inline_decode_peak_bytes(id.tag()))?;
            snap.term(id)
        }
    };
    Ok((term, decoded))
}

/// Term context shared by all evaluation threads.
pub(crate) struct Terms {
    pub snap: Arc<Snapshot>,
    analysis: Option<Arc<crate::analysis::AnalysisContext>>,
    analysis_round: AtomicUsize,
    /// base vocabulary id range `[lo, hi)` holding literals
    lit_range: (u64, u64),
    locals: RwLock<Locals>,
    table: LocalTable,
    regex_cache: Mutex<RegexCache>,
    pub rdf_first: u64,
    pub rdf_rest: u64,
    pub rdf_nil: u64,
    pub now: u64,
    // Payload fields above are destroyed before the final owned credit returns.
    credit: TermCredit,
}

/// Optional cache payload owns its keys/table separately from dictionary credit.
/// Compiled expressions have their own last-Arc owner.
#[derive(Default)]
pub(crate) struct RegexCache {
    values: FxHashMap<String, Option<Arc<BudgetRegex>>>,
    held: Option<Held>,
}

struct TermCredit {
    budget: RwLock<Arc<Budget>>,
    charged: AtomicUsize,
}
impl Drop for TermCredit {
    fn drop(&mut self) {
        self.budget
            .get_mut()
            .unwrap()
            .release(*self.charged.get_mut());
    }
}

impl Terms {
    #[cfg(test)]
    pub fn new(snap: Arc<Snapshot>) -> Terms {
        Self::new_in(snap, &Budget::unlimited()).expect("unpooled initial terms")
    }

    /// Construct in the receiving budget before allocating the segment index or
    /// initial RDF/NOW keys. Temporary formatting overlaps its permanent copies.
    pub fn new_in(snap: Arc<Snapshot>, budget: &Arc<Budget>) -> Result<Terms, BudgetFailure> {
        let fixed = 40 * size_of::<OnceLock<Box<[OnceLock<LocalTerm>]>>>();
        let fixed_credit = Held::try_new_exact(budget, fixed)?;
        let lit_range = (0, snap.generation.vocab.first_triple());
        let mut t = Terms {
            snap,
            analysis: None,
            analysis_round: AtomicUsize::new(0),
            lit_range,
            locals: RwLock::new(Locals::default()),
            table: LocalTable::new(),
            regex_cache: Mutex::new(RegexCache::default()),
            credit: TermCredit {
                budget: RwLock::new(budget.clone()),
                charged: AtomicUsize::new(fixed),
            },
            rdf_first: 0,
            rdf_rest: 0,
            rdf_nil: 0,
            now: 0,
        };
        let _ = fixed_credit.into_bytes();
        let mut rdf = [0; 3];
        for (i, suffix) in ["first", "rest", "nil"].iter().enumerate() {
            let bytes = crate::parser::RDF_NS
                .len()
                .checked_add(suffix.len())
                .and_then(|n| n.checked_mul(2))
                .and_then(|n| n.checked_add(size_of::<Term>()))
                .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
            let temporary = Held::try_new_exact(budget, bytes)?;
            let term = Term::NamedNode(NamedNode::new_unchecked(format!(
                "{}{suffix}",
                crate::parser::RDF_NS
            )));
            rdf[i] = t.try_id_for(&term)?;
            drop(term);
            drop(temporary);
        }
        [t.rdf_first, t.rdf_rest, t.rdf_nil] = rdf;
        // The existing scalar decode envelope uses256 bytes for an inline value.
        // It also covers the current DateTime's lexical formatting and typed value.
        let temporary = Held::try_new_exact(budget, 256)?;
        let now = Term::Literal(Literal::new_typed_literal(
            oxsdatatypes::DateTime::now().to_string(),
            oxrdf::vocab::xsd::DATE_TIME,
        ));
        t.now = t.try_id_for(&now)?;
        drop(now);
        drop(temporary);
        Ok(t)
    }

    /// Construct in the receiving budget before allocating the segment index or
    /// initial RDF/NOW keys, admitting vocabulary lookup scratch and polling live controls.
    pub(crate) fn new_in_controlled(
        snap: Arc<Snapshot>,
        budget: &Arc<Budget>,
        mut check: impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Terms> {
        check()?;
        let fixed = 40 * size_of::<OnceLock<Box<[OnceLock<LocalTerm>]>>>();
        let fixed_credit = match Held::try_new_exact(budget, fixed) {
            Ok(held) => held,
            Err(err) => {
                check()?;
                return Err(err.into());
            }
        };
        let lit_range = (0, snap.generation.vocab.first_triple());
        let mut t = Terms {
            snap,
            analysis: None,
            analysis_round: AtomicUsize::new(0),
            lit_range,
            locals: RwLock::new(Locals::default()),
            table: LocalTable::new(),
            regex_cache: Mutex::new(RegexCache::default()),
            credit: TermCredit {
                budget: RwLock::new(budget.clone()),
                charged: AtomicUsize::new(fixed),
            },
            rdf_first: 0,
            rdf_rest: 0,
            rdf_nil: 0,
            now: 0,
        };
        let _ = fixed_credit.into_bytes();
        let mut rdf = [0; 3];
        for (i, suffix) in ["first", "rest", "nil"].iter().enumerate() {
            check()?;
            let bytes = crate::parser::RDF_NS
                .len()
                .checked_add(suffix.len())
                .and_then(|n| n.checked_mul(2))
                .and_then(|n| n.checked_add(size_of::<Term>()))
                .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
            let temporary = match Held::try_new_exact(budget, bytes) {
                Ok(held) => held,
                Err(err) => {
                    check()?;
                    return Err(err.into());
                }
            };
            let term = Term::NamedNode(NamedNode::new_unchecked(format!(
                "{}{suffix}",
                crate::parser::RDF_NS
            )));
            rdf[i] = t.try_id_for_controlled(&term, &mut check)?;
            drop(term);
            drop(temporary);
        }
        [t.rdf_first, t.rdf_rest, t.rdf_nil] = rdf;
        check()?;
        let temporary = match Held::try_new_exact(budget, 256) {
            Ok(held) => held,
            Err(err) => {
                check()?;
                return Err(err.into());
            }
        };
        let now = Term::Literal(Literal::new_typed_literal(
            oxsdatatypes::DateTime::now().to_string(),
            oxrdf::vocab::xsd::DATE_TIME,
        ));
        t.now = t.try_id_for_controlled(&now, &mut check)?;
        drop(now);
        drop(temporary);
        Ok(t)
    }

    pub fn set_analysis(
        &mut self,
        context: Arc<crate::analysis::AnalysisContext>,
    ) -> Result<(), BudgetFailure> {
        self.now = self.try_id_for(&context.now)?;
        self.analysis = Some(context);
        Ok(())
    }

    pub fn analysis_round(&self, round: usize) {
        if self.analysis.is_some() {
            self.analysis_round.store(round, Ordering::Relaxed);
        }
    }

    pub fn analysis_witness(
        &self,
        rule: &crate::engine::CRule,
        builtin: usize,
        output: usize,
        bindings: &[u64],
        skolem: Option<&[u64]>,
    ) -> Option<Result<u64, BudgetFailure>> {
        let context = self.analysis.as_ref()?;
        let mut key = Vec::new();
        if let Some(inputs) = skolem {
            // makeSkolem is shared by argument tuple throughout an ordinary program.
            key.push("skolem".into());
            key.extend(inputs.iter().map(|id| {
                self.term(*id)
                    .map_or_else(|| "unbound".into(), |term| term.to_string())
            }));
        } else {
            key.push(format!(
                "temp:{}:{output}:round:{}",
                rule.builtins[builtin].origin,
                self.analysis_round.load(Ordering::Relaxed)
            ));
            key.extend(bindings.iter().map(|id| {
                self.term(*id)
                    .map_or_else(|| "unbound".into(), |term| term.to_string())
            }));
        }
        Some(context.witness(key))
    }

    /// Preserve every slot, including old slots whose lookup keys moved to
    /// the store. The source charge covers both copies of the remaining keys,
    /// all allocated segments and a map at least as large as the copy.
    pub(crate) fn try_copy_for_update(
        &mut self,
        budget: &Arc<Budget>,
        opts: &crate::ReasonOptions,
    ) -> anyhow::Result<Self> {
        let held = Held::try_new_exact(budget, self.heap_bytes())?;
        let old = self.locals.get_mut().unwrap();
        let table = LocalTable::new();
        for i in 0..old.len {
            if i.is_multiple_of(32) {
                crate::check_run_controls(opts)?;
            }
            table.set(i, self.table.get(i).expect("allocated local slot").clone());
        }
        let mut map = FxHashMap::with_capacity_and_hasher(old.map.capacity(), Default::default());
        for (i, (key, id)) in old.map.iter().enumerate() {
            if i.is_multiple_of(32) {
                crate::check_run_controls(opts)?;
            }
            map.insert(key.clone(), *id);
        }
        Ok(Self {
            snap: self.snap.clone(),
            analysis: None,
            analysis_round: AtomicUsize::new(0),
            lit_range: self.lit_range,
            locals: RwLock::new(Locals {
                map,
                len: old.len,
                has_bnode: old.has_bnode,
            }),
            table,
            regex_cache: Mutex::new(RegexCache::default()),
            rdf_first: self.rdf_first,
            rdf_rest: self.rdf_rest,
            rdf_nil: self.rdf_nil,
            now: self.now,
            credit: TermCredit {
                budget: RwLock::new(budget.clone()),
                charged: AtomicUsize::new(held.into_bytes()),
            },
        })
    }

    /// Charge the local terms to `budget` from now on, or fail when they do not fit.
    #[cfg(test)]
    pub fn set_budget(&self, budget: &Arc<Budget>) -> Result<(), BudgetFailure> {
        loop {
            let (old, bytes) = {
                let old = self.credit.budget.read().unwrap();
                if Arc::ptr_eq(&old, budget) {
                    return Ok(());
                }
                (old.clone(), self.credit.charged.load(Ordering::Relaxed))
            };
            let prepared = Held::try_new_exact(budget, bytes)?;
            let mut current = self.credit.budget.write().unwrap();
            if !Arc::ptr_eq(&current, &old) || self.credit.charged.load(Ordering::Relaxed) != bytes
            {
                drop(current);
                drop(prepared);
                continue;
            }
            let retired_cache = std::mem::take(&mut *self.regex_cache.lock().unwrap());
            *current = budget.clone();
            drop(current);
            let _ = prepared.into_bytes();
            drop(retired_cache);
            old.release(bytes);
            return Ok(());
        }
    }

    /// Commit a whole-closure preparation. Its exclusive owner checked this
    /// source before changing any component; no charge or release occurs here.
    pub(crate) fn replace_credit(
        &self,
        source: &Arc<Budget>,
        held: Held,
    ) -> (Arc<Budget>, usize, RegexCache) {
        let bytes = self.heap_bytes();
        assert_eq!(held.bytes(), bytes);
        let mut current = self.credit.budget.write().unwrap();
        assert!(
            Arc::ptr_eq(&current, source),
            "unchanged prepared term owner"
        );
        let retired_cache = std::mem::take(&mut *self.regex_cache.lock().unwrap());
        let old = std::mem::replace(&mut *current, held.budget().clone());
        drop(current);
        let _ = held.into_bytes();
        (old, bytes, retired_cache)
    }

    /// The budget the local terms are charged to.
    pub fn budget(&self) -> Arc<Budget> {
        self.credit.budget.read().unwrap().clone()
    }

    /// The bytes the local terms are charged.
    pub fn heap_bytes(&self) -> usize {
        self.credit.charged.load(Ordering::Relaxed)
    }

    fn release(&self, n: usize) {
        let current = self.credit.budget.read().unwrap();
        let n = n.min(self.credit.charged.load(Ordering::Relaxed));
        self.credit.charged.fetch_sub(n, Ordering::Relaxed);
        let budget = current.clone();
        drop(current);
        budget.release(n);
    }

    /// Look up the existing id of `t` in the snapshot or local table without interning
    /// a new local term.
    pub(crate) fn lookup_id(&self, t: &Term) -> Option<u64> {
        if let Some(id) = id::inline_id(t) {
            return Some(id.0);
        }
        if let Term::BlankNode(b) = t {
            if let Some(id) = sparkles_core::store::parse_bnode_label(b.as_str()) {
                return Some(id.0);
            }
            let mut key = Vec::with_capacity(3 + b.as_str().len());
            key.extend_from_slice(b"\0bn");
            key.extend_from_slice(b.as_str().as_bytes());
            return self.locals.read().unwrap().map.get(&key).copied();
        }
        if let Some(id) = self.snap.lookup_term(t) {
            return Some(id.0);
        }
        let key = sparkles_core::id::term_key(t);
        self.locals.read().unwrap().map.get(&key).copied()
    }

    /// Resolve a cached explanation root without interning or charging
    /// temporary keys to the retained closure.
    pub(crate) fn lookup_triple_admitted(
        &self,
        t: &oxrdf::Triple,
        budget: &Arc<Budget>,
        mut check: impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<[u64; 3]>> {
        let mut ids = [0; 3];
        for (i, term) in [
            t.subject.as_ref().into(),
            t.predicate.as_ref().into(),
            t.object.as_ref(),
        ]
        .into_iter()
        .enumerate()
        {
            check()?;
            if let oxrdf::TermRef::BlankNode(b) = term {
                if let Some(id) = sparkles_core::store::parse_bnode_label(b.as_str()) {
                    ids[i] = id.0;
                    continue;
                }
                let len = 3 + b.as_str().len();
                let _held = Held::try_new(budget, len)?;
                let mut key = Vec::with_capacity(len);
                key.extend_from_slice(b"\0bn");
                key.extend_from_slice(b.as_str().as_bytes());
                let Some(&id) = self.locals.read().unwrap().map.get(&key) else {
                    return Ok(None);
                };
                ids[i] = id;
                continue;
            }
            if i == 2 {
                let _scratch = Held::try_new(budget, id::inline_id_scratch_bytes(&t.object))?;
                if let Some(id) = id::inline_id(&t.object) {
                    ids[i] = id.0;
                    continue;
                }
            }
            let key = key::WorkingKey::from_ref(term, budget, true)?;
            let Some(id) = self
                .lookup_key_controlled(key.as_slice(), &mut check)?
                .map(|id| id.0)
                .or_else(|| self.locals.read().unwrap().map.get(key.as_slice()).copied())
            else {
                return Ok(None);
            };
            ids[i] = id;
        }
        Ok(Some(ids))
    }

    /// Id of a term: inline, existing in the store, or a (new) local id, charged to the
    /// budget even past its limit (for the run to find at its next check).
    pub fn id_for(&self, t: &Term) -> Result<u64, BudgetFailure> {
        self.id_charged(t, false)
    }

    /// [`id_for`](Self::id_for), failing without a new term when it does not fit the
    /// budget.
    pub fn try_id_for(&self, t: &Term) -> Result<u64, BudgetFailure> {
        self.id_charged(t, true)
    }

    /// Strict [`try_id_for`](Self::try_id_for) that admits vocabulary reconstruction
    /// scratch against the term table's budget and polls live controls.
    pub(crate) fn try_id_for_controlled(
        &self,
        t: &Term,
        mut check: impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<u64> {
        check()?;
        if let Some(id) = id::inline_id(t) {
            return Ok(id.0);
        }
        if matches!(t, Term::BlankNode(_)) {
            return match self.id_charged(t, true) {
                Ok(id) => Ok(id),
                Err(err) => {
                    check()?;
                    Err(err.into())
                }
            };
        }
        let budget = self.budget();
        let key = match key::WorkingKey::new(t, &budget, true) {
            Ok(key) => key,
            Err(err) => {
                check()?;
                return Err(err.into());
            }
        };
        if let Some(id) = self.lookup_key_controlled(key.as_slice(), &mut check)? {
            return Ok(id.0);
        }
        check()?;
        match key.intern(self, true) {
            Ok(id) => Ok(id),
            Err(err) => {
                check()?;
                Err(err.into())
            }
        }
    }

    /// Strict [`try_id_for_key`](Self::try_id_for_key) that polls live controls
    /// and admits a new local key against the term table's budget.
    pub(crate) fn try_id_for_key_controlled(
        &self,
        key: &[u8],
        mut check: impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<u64> {
        let budget = self.budget();
        if let Some(id) = self.lookup_key_controlled(key, &mut check)? {
            return Ok(id.0);
        }
        check()?;
        let temporary = match Held::try_new_exact(&budget, key.len()) {
            Ok(held) => held,
            Err(err) => {
                check()?;
                return Err(err.into());
            }
        };
        match self.local_keyed(
            Some(temporary),
            key.to_vec(),
            LocalTerm::Key(Vec::new()),
            true,
        ) {
            Ok(id) => Ok(id),
            Err(err) => {
                check()?;
                Err(err.into())
            }
        }
    }

    fn lookup_key_controlled(
        &self,
        key: &[u8],
        check: &mut impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<Id>> {
        self.snap
            .lookup_key_controlled(key, |_, _| Ok(()), |_| Ok(()), check)
    }

    /// The id of the IRI or literal with vocabulary key `key`: in the store, else a
    /// (new) local id, failing without a new term when it does not fit the budget.
    pub fn try_id_for_key(&self, key: &[u8]) -> Result<u64, BudgetFailure> {
        if let Some(id) = self.snap.lookup_key(key) {
            return Ok(id.0);
        }
        let temporary = Held::try_new_exact(&self.budget(), key.len())?;
        self.local_keyed(
            Some(temporary),
            key.to_vec(),
            LocalTerm::Key(Vec::new()),
            true,
        )
    }

    fn id_charged(&self, t: &Term, strict: bool) -> Result<u64, BudgetFailure> {
        if let Some(id) = id::inline_id(t) {
            return Ok(id.0);
        }
        if let Term::BlankNode(b) = t {
            if let Some(id) = sparkles_core::store::parse_bnode_label(b.as_str()) {
                return Ok(id.0);
            }
            // Returned rule constants name their original lexical source. Build
            // that one lookup buffer directly, rather than a separate decoded Vec.
            if let Some(encoded) = b.as_str().strip_prefix("spkrule_")
                && encoded.len().is_multiple_of(2)
                && encoded.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                let bytes = encoded
                    .len()
                    .checked_div(2)
                    .and_then(|n| n.checked_add(3))
                    .ok_or_else(|| {
                        BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow)
                    })?;
                let mut temporary = Held::new_exact_mode(&self.budget(), bytes, strict)?;
                let mut key = Vec::with_capacity(bytes);
                if key.capacity() > bytes {
                    if strict {
                        temporary.try_grow(key.capacity() - bytes)?;
                    } else {
                        temporary.grow(key.capacity() - bytes)?;
                    }
                }
                key.extend_from_slice(b"\0bn");
                for pair in encoded.as_bytes().as_chunks::<2>().0 {
                    let hex = |byte: u8| {
                        if byte.is_ascii_digit() {
                            byte - b'0'
                        } else {
                            byte.to_ascii_lowercase() - b'a' + 10
                        }
                    };
                    key.push(hex(pair[0]) * 16 + hex(pair[1]));
                }
                let existing = { self.locals.read().unwrap().map.get(&key).copied() };
                if let Some(id) = existing {
                    return Ok(id);
                }
            }
            return self.rule_bnode(b, strict);
        }
        let key = key::WorkingKey::new(t, &self.budget(), strict)?;
        if let Some(id) = self.snap.lookup_key(key.as_slice()) {
            return Ok(id.0);
        }
        key.intern(self, strict)
    }

    /// Compile a source constant without interpreting a response's encoded label.
    pub fn id_for_rule(&self, term: &Term) -> Result<u64, BudgetFailure> {
        match term {
            Term::BlankNode(node) => self.rule_bnode(node, false),
            _ => self.id_for(term),
        }
    }

    /// Strict [`id_for_rule`](Self::id_for_rule) that admits vocabulary reconstruction
    /// scratch against the term table's budget and polls live controls, while preserving
    /// rule blank-node handling without interpreting encoded response labels.
    pub(crate) fn try_id_for_rule_controlled(
        &self,
        term: &Term,
        mut check: impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<u64> {
        if let Term::BlankNode(node) = term {
            check()?;
            return match self.rule_bnode(node, true) {
                Ok(id) => Ok(id),
                Err(err) => {
                    check()?;
                    Err(err.into())
                }
            };
        }
        self.try_id_for_controlled(term, check)
    }

    fn rule_bnode(&self, node: &BlankNode, strict: bool) -> Result<u64, BudgetFailure> {
        if let Some(id) = sparkles_core::store::parse_bnode_label(node.as_str()) {
            return Ok(id.0);
        }
        if let Some(context) = &self.analysis {
            let bytes = (2 * size_of::<String>())
                .checked_add("rule-blank".len())
                .and_then(|n| n.checked_add(node.as_str().len()))
                .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
            let temporary = Held::new_exact_mode(&self.budget(), bytes, strict)?;
            let result = context.witness(vec!["rule-blank".into(), node.as_str().into()]);
            drop(temporary);
            return result;
        }
        let bytes = node
            .as_str()
            .len()
            .checked_add(3)
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        let temporary = Held::new_exact_mode(&self.budget(), bytes, strict)?;
        let mut key = Vec::with_capacity(bytes);
        key.extend_from_slice(b"\0bn");
        key.extend_from_slice(node.as_str().as_bytes());
        self.local_keyed(
            Some(temporary),
            key,
            LocalTerm::RuleBNode(Vec::new()),
            strict,
        )
    }

    /// The local id of `key`, made with `term` (a key term gets a copy of `key`) when
    /// it is new: its bytes, its entry, the map's growth and a new segment of the table
    /// are charged first. A `carried` credit on the same budget that already pays for
    /// the key buffer moves into the permanent credit, so the buffer the map keeps is
    /// not charged twice.
    fn local_keyed(
        &self,
        // Parameters drop in reverse order, so on every early return the key buffer
        // is freed before the carried credit that pays for it.
        mut carried: Option<Held>,
        key: Vec<u8>,
        term: LocalTerm,
        strict: bool,
    ) -> Result<u64, BudgetFailure> {
        loop {
            let (n, cap, len, grow, bytes) = {
                let l = self.locals.read().unwrap();
                if let Some(&id) = l.map.get(&key) {
                    return Ok(id);
                }
                let (cap, len) = (l.map.capacity(), l.map.len());
                let grow = if len == cap {
                    table_bytes(table_grown(cap, len, 1), ENTRY_BYTES)
                } else {
                    0
                };
                let copy = matches!(
                    term,
                    LocalTerm::Key(_)
                        | LocalTerm::KeyedBNode(_)
                        | LocalTerm::RuleBNode(_)
                        | LocalTerm::Tail(_)
                );
                let bytes = key
                    .len()
                    .checked_mul(1 + usize::from(copy))
                    .and_then(|n| n.checked_add(self.table.growth(l.len)))
                    .and_then(|n| n.checked_add(grow))
                    .ok_or_else(|| {
                        BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow)
                    })?;
                (l.len, cap, len, grow, bytes)
            };
            let budget = self.budget();
            let reuse = carried
                .as_ref()
                .filter(|held| Arc::ptr_eq(held.budget(), &budget))
                .map_or(0, |held| held.bytes().min(key.len()));
            let mut prepared = Held::new_exact_mode(&budget, bytes - reuse, strict)?;
            let current = self.credit.budget.read().unwrap();
            let mut l = self.locals.write().unwrap();
            if !Arc::ptr_eq(&current, &budget)
                || l.len != n
                || l.map.len() != len
                || l.map.capacity() != cap
            {
                drop(l);
                drop(current);
                drop(prepared);
                continue;
            }
            let is_bnode = matches!(
                term,
                LocalTerm::BNode | LocalTerm::KeyedBNode(_) | LocalTerm::RuleBNode(_)
            );
            let value = match &term {
                LocalTerm::Key(_) => LocalTerm::Key(key.clone()),
                LocalTerm::KeyedBNode(_) => LocalTerm::KeyedBNode(key.clone()),
                LocalTerm::RuleBNode(_) => LocalTerm::RuleBNode(key.clone()),
                LocalTerm::BNode => LocalTerm::BNode,
                LocalTerm::Tail(_) => LocalTerm::Tail(key.clone()),
            };
            self.table.set(n, value);
            l.len += 1;
            if is_bnode {
                l.has_bnode = true;
            }
            let id = Id::local(n).0;
            l.map.insert(key, id);
            if reuse > 0
                && let Some(held) = carried.take()
            {
                prepared.absorb(held);
            }
            self.credit
                .charged
                .fetch_add(prepared.bytes(), Ordering::Relaxed);
            drop(l);
            drop(current);
            let _ = prepared.into_bytes();
            if grow > 0 {
                self.release(table_bytes(cap, ENTRY_BYTES));
            }
            return Ok(id);
        }
    }

    /// A fresh blank node (`makeTemp`), failing when it does not fit the budget.
    pub fn try_fresh_bnode(&self) -> Result<u64, BudgetFailure> {
        loop {
            let n = self.locals.read().unwrap().len;
            let bytes = self.table.growth(n);
            let budget = self.budget();
            let prepared = Held::try_new_exact(&budget, bytes)?;
            let current = self.credit.budget.read().unwrap();
            let mut l = self.locals.write().unwrap();
            if !Arc::ptr_eq(&current, &budget) || l.len != n {
                drop(l);
                drop(current);
                drop(prepared);
                continue;
            }
            self.table.set(n, LocalTerm::BNode);
            l.len += 1;
            l.has_bnode = true;
            self.credit.charged.fetch_add(bytes, Ordering::Relaxed);
            drop(l);
            drop(current);
            let _ = prepared.into_bytes();
            return Ok(Id::local(n).0);
        }
    }

    /// A blank node determined by `args` (`makeSkolem`), failing when it does not fit
    /// the budget.
    pub fn try_skolem(&self, args: &[u64]) -> Result<u64, BudgetFailure> {
        let bytes = args
            .len()
            .checked_mul(8)
            .and_then(|n| n.checked_add(3))
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        let temporary = Held::try_new_exact(&self.budget(), bytes)?;
        let mut key = Vec::with_capacity(bytes);
        key.extend_from_slice(SKOLEM_BNODE);
        for a in args {
            key.extend_from_slice(&a.to_le_bytes());
        }
        self.local_keyed(
            Some(temporary),
            key,
            LocalTerm::KeyedBNode(Vec::new()),
            true,
        )
    }

    /// Look up a previously allocated chase null keyed by `(rule_id, exist_idx, frontier)`,
    /// using stack storage for short frontiers and pre-admitting temporary key storage for
    /// wide frontiers.
    pub fn try_find_chase_null(
        &self,
        rule_id: usize,
        exist_idx: usize,
        frontier: &[u64],
    ) -> Result<Option<u64>, BudgetFailure> {
        let Some(n) = frontier
            .len()
            .checked_add(2)
            .and_then(|c| c.checked_mul(8))
            .and_then(|c| c.checked_add(CHASE_NULL.len()))
        else {
            return Ok(None);
        };
        let mut stack = [0u8; 128];
        if n <= stack.len() {
            write_chase_null_key(&mut stack[..n], rule_id, exist_idx, frontier);
            return Ok(self.locals.read().unwrap().map.get(&stack[..n]).copied());
        }
        let _temporary = Held::try_new_exact(&self.budget(), n)?;
        let mut key = Vec::new();
        if key.try_reserve_exact(n).is_err() {
            return Ok(None);
        }
        key.resize(n, 0);
        write_chase_null_key(&mut key, rule_id, exist_idx, frontier);
        Ok(self.locals.read().unwrap().map.get(key.as_slice()).copied())
    }

    /// A deterministic blank node for existential chase slot `(rule_id, exist_idx)` over
    /// `frontier`, keyed separately from Jena `makeSkolem` (`\0sk`) and rule blank node
    /// constants (`\0bn`). Fails when it does not fit the budget.
    pub fn try_chase_null(
        &self,
        rule_id: usize,
        exist_idx: usize,
        frontier: &[u64],
    ) -> Result<u64, BudgetFailure> {
        if let Some(context) = &self.analysis {
            let mut key = Vec::with_capacity(frontier.len() + 1);
            key.push(format!("chase:{rule_id}:{exist_idx}"));
            key.extend(frontier.iter().map(|id| {
                self.term(*id)
                    .map_or_else(|| "unbound".into(), |term| term.to_string())
            }));
            return context.witness(key);
        }
        let bytes = frontier
            .len()
            .checked_add(2)
            .and_then(|n| n.checked_mul(8))
            .and_then(|n| n.checked_add(CHASE_NULL.len()))
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        let temporary = Held::try_new_exact(&self.budget(), bytes)?;
        let mut key = Vec::with_capacity(bytes);
        key.extend_from_slice(CHASE_NULL);
        key.extend_from_slice(&(rule_id as u64).to_le_bytes());
        key.extend_from_slice(&(exist_idx as u64).to_le_bytes());
        for &a in frontier {
            key.extend_from_slice(&a.to_le_bytes());
        }
        self.local_keyed(
            Some(temporary),
            key,
            LocalTerm::KeyedBNode(Vec::new()),
            true,
        )
    }

    /// Whether an isolated entailment analysis context is attached.
    #[inline]
    pub(crate) fn has_analysis(&self) -> bool {
        self.analysis.is_some()
    }

    /// The handle of the tail `cols` of a fact of the relation with key `rel`, interned
    /// when it is new (item 839's plan, §10.2): its key, twice, its map entry and a new
    /// segment of the table are charged first. The same tail always has the same handle
    /// while the terms live, whichever thread interns it first.
    pub fn try_tail(&self, rel: u64, cols: &[u64]) -> Result<u64, BudgetFailure> {
        let overflow = || BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow);
        let n = tail_len(cols.len()).ok_or_else(overflow)?;
        let temporary = Held::try_new_exact(&self.budget(), n)?;
        let key = tail_key(rel, cols, || false).ok_or_else(overflow)?;
        self.local_keyed(Some(temporary), key, LocalTerm::Tail(Vec::new()), true)
    }

    /// The key of the tail with handle `h`, which [`split_tail_key`] reads back, or `None`
    /// when `h` is not a tail.
    pub(crate) fn tail_entry(&self, h: u64) -> Option<Vec<u8>> {
        let (rel, cols) = self.tail(h)?;
        let cols: Vec<u64> = cols.collect();
        tail_key(rel, &cols, || false)
    }

    /// Whether any local blank node (`LocalTerm::BNode` or `LocalTerm::RuleBNode`) has been
    /// allocated in this term table.
    pub(crate) fn has_local_blank_nodes(&self) -> bool {
        self.locals.read().unwrap().has_bnode
    }

    /// The handle of the tail `cols` of relation `rel` if it is interned, using a stack
    /// buffer for short tails to avoid heap allocation.
    pub fn find_tail(&self, rel: u64, cols: &[u64]) -> Option<u64> {
        let n = tail_len(cols.len())?;
        let mut stack = [0u8; 128];
        if n <= stack.len() {
            write_tail_key(&mut stack[..n], rel, cols, || false)?;
            return self.locals.read().unwrap().map.get(&stack[..n]).copied();
        }
        let key = tail_key(rel, cols, || false)?;
        self.locals.read().unwrap().map.get(key.as_slice()).copied()
    }

    /// Like [`find_tail`](Self::find_tail), but pre-admit any temporary heap key
    /// and poll once per serialized column, including on the stack path.
    /// The witness probe records a stop in its callback. Return no handle in
    /// that case, without looking up a partially written key.
    pub fn try_find_tail(
        &self,
        rel: u64,
        cols: &[u64],
        poll_stop: impl FnMut() -> bool,
    ) -> Result<Option<u64>, BudgetFailure> {
        let Some(n) = tail_len(cols.len()) else {
            return Ok(None);
        };
        let mut stack = [0u8; 128];
        if n <= stack.len() {
            if write_tail_key(&mut stack[..n], rel, cols, poll_stop).is_none() {
                return Ok(None);
            }
            return Ok(self.locals.read().unwrap().map.get(&stack[..n]).copied());
        }
        let _temporary = Held::try_new_exact(&self.budget(), n)?;
        let Some(key) = tail_key(rel, cols, poll_stop) else {
            return Ok(None);
        };
        Ok(self.locals.read().unwrap().map.get(key.as_slice()).copied())
    }

    /// The relation key and the columns of the tail with handle `h`, or `None` when `h`
    /// is not a tail.
    pub fn tail(&self, h: u64) -> Option<(u64, impl Iterator<Item = u64> + '_)> {
        let i = Id(h);
        if i.tag() != Tag::Local {
            return None;
        }
        let Some(LocalTerm::Tail(k)) = self.table.get(i.payload()) else {
            return None;
        };
        let (words, _) = k[TAIL.len()..].as_chunks::<8>();
        let (rel, cols) = words.split_first()?;
        Some((
            u64::from_le_bytes(*rel),
            cols.iter().map(|c| u64::from_le_bytes(*c)),
        ))
    }

    /// A program-local blank constant cannot be recreated by inserting an RDF blank.
    pub fn is_rule_bnode(&self, id: u64) -> bool {
        Id(id).tag() == Tag::Local
            && matches!(
                self.table.get(Id(id).payload()),
                Some(LocalTerm::RuleBNode(_))
            )
    }

    pub fn local(&self, id: u64) -> Option<LocalTerm> {
        let i = Id(id);
        (i.tag() == Tag::Local)
            .then(|| self.table.get(i.payload()).cloned())
            .flatten()
    }

    /// Borrow the local term metadata for `id` without cloning.
    pub(crate) fn local_ref(&self, id: u64) -> Option<&LocalTerm> {
        let i = Id(id);
        if i.tag() != Tag::Local {
            return None;
        }
        self.table.get(i.payload())
    }

    /// The vocabulary key of a local id's IRI or literal, without cloning it, or
    /// `None` for a blank node or an id that is not local.
    pub(crate) fn local_key(&self, id: u64) -> Option<&[u8]> {
        let i = Id(id);
        if i.tag() != Tag::Local {
            return None;
        }
        match self.table.get(i.payload())? {
            LocalTerm::Key(k) => Some(k),
            _ => None,
        }
    }

    /// The kind of a local id's term, without cloning it.
    fn local_kind(&self, id: u64) -> Kind {
        match self.table.get(Id(id).payload()) {
            Some(LocalTerm::BNode | LocalTerm::KeyedBNode(_) | LocalTerm::RuleBNode(_)) => {
                Kind::BNode
            }
            Some(LocalTerm::Key(k)) => key_kind(k),
            Some(LocalTerm::Tail(_)) | None => Kind::Other,
        }
    }

    pub fn kind(&self, id: u64) -> Kind {
        let i = Id(id);
        if i.is_inline() {
            // inline numbers, booleans, dates, … (whatever the library inlines)
            return Kind::Literal;
        }
        match i.tag() {
            Tag::BNode => Kind::BNode,
            Tag::Vocab => {
                let p = self.snap.generation.vocab.rank_or_end(i).0;
                let v = &self.snap.generation.vocab;
                if p >= self.lit_range.0 && p < self.lit_range.1 {
                    Kind::Literal
                } else if v.is_triple(i) {
                    Kind::Triple
                } else if v.is_iri(i) {
                    Kind::Iri
                } else {
                    Kind::Other
                }
            }
            Tag::Delta => self
                .snap
                .generation
                .dvocab
                .with(|v| v.get(i.payload()).map_or(Kind::Other, key_kind)),
            Tag::Local => self.local_kind(id),
            _ => Kind::Other,
        }
    }

    pub fn term(&self, id: u64) -> Option<Term> {
        let i = Id(id);
        if i.tag() == Tag::Local {
            return Some(match self.local(id)? {
                LocalTerm::Key(k) => id::key_to_term(&k),
                LocalTerm::BNode | LocalTerm::KeyedBNode(_) => {
                    Term::BlankNode(BlankNode::new_unchecked(format!("r{:x}", i.payload())))
                }
                LocalTerm::RuleBNode(key) => rule_bnode_term(&key),
                LocalTerm::Tail(_) => return None,
            });
        }
        self.snap.term(i)
    }

    /// Inspect the IRI string of `id` from a borrowed vocabulary key without cloning
    /// delta/local keys or allocating an owned `Term`, admitting base-vocabulary
    /// reconstruction scratch against the term table's budget and polling `check`.
    /// Returns `Ok(None)` immediately without reading vocabulary storage when `id` is
    /// not an IRI.
    pub(crate) fn with_iri_controlled<T>(
        &self,
        id: u64,
        mut check: impl FnMut() -> anyhow::Result<()>,
        mut f: impl FnMut(&str) -> T,
    ) -> anyhow::Result<Option<T>> {
        check()?;
        if self.kind(id) != Kind::Iri {
            return Ok(None);
        }
        let i = Id(id);
        match i.tag() {
            Tag::Local => {
                let Some(key) = self.local_key(id) else {
                    return Ok(None);
                };
                Ok(key
                    .strip_prefix(b"<")
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .map(&mut f))
            }
            Tag::Delta => Ok(self.snap.generation.dvocab.with(|v| {
                v.get(i.payload())
                    .and_then(|key| key.strip_prefix(b"<"))
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .map(&mut f)
            })),
            Tag::Vocab => {
                let budget = self.budget();
                let check = std::cell::RefCell::new(check);
                let scratch = std::cell::RefCell::new(Held::new(&budget));
                let result = self
                    .snap
                    .generation
                    .vocab
                    .get_with_controlled_capacity_checked(
                        self.snap.generation.vocab.rank_or_end(i),
                        |old, new| -> anyhow::Result<()> {
                            if let Err(err) = scratch.borrow_mut().try_set(old.saturating_add(new))
                            {
                                (check.borrow_mut())()?;
                                return Err(err.into());
                            }
                            Ok(())
                        },
                        |capacity| -> anyhow::Result<()> {
                            if let Err(err) = scratch.borrow_mut().try_set(capacity) {
                                (check.borrow_mut())()?;
                                return Err(err.into());
                            }
                            Ok(())
                        },
                        |_| (check.borrow_mut())(),
                        |key| -> anyhow::Result<Option<T>> {
                            Ok(key
                                .strip_prefix(b"<")
                                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                                .map(&mut f))
                        },
                    )?;
                Ok(result.flatten())
            }
            _ => Ok(None),
        }
    }

    /// Decode under the proof budget, keeping the value's credit with the result.
    pub(crate) fn term_admitted(
        &self,
        raw: u64,
        budget: &Arc<Budget>,
    ) -> anyhow::Result<(Option<Term>, Held)> {
        let id = Id(raw);
        let slot = std::mem::size_of::<Term>();
        let mut retained = Held::new(budget);
        let mut decode = |key: &[u8]| -> anyhow::Result<Term> {
            let bytes = usize::try_from(id::key_decode_bytes(key)?).unwrap_or(usize::MAX);
            retained.try_grow(bytes.saturating_add(slot))?;
            Ok(id::key_to_term(key))
        };
        let term = match id.tag() {
            Tag::Local => match self.table.get(id.payload()) {
                Some(LocalTerm::Key(key)) => Some(decode(key)?),
                Some(LocalTerm::RuleBNode(key)) => {
                    retained.try_grow(rule_bnode_label_len(key).saturating_add(slot))?;
                    Some(rule_bnode_term(key))
                }
                Some(LocalTerm::BNode | LocalTerm::KeyedBNode(_)) => {
                    retained.try_grow(32 + slot)?;
                    self.term(raw)
                }
                _ => None,
            },
            Tag::Vocab => {
                let scratch = std::cell::RefCell::new(Held::new(budget));
                self.snap.generation.vocab.get_with_controlled_capacity(
                    self.snap.generation.vocab.rank_or_end(id),
                    |old, new| -> anyhow::Result<()> {
                        Ok(scratch.borrow_mut().try_set(old.saturating_add(new))?)
                    },
                    |capacity| Ok(scratch.borrow_mut().try_set(capacity)?),
                    decode,
                )?
            }
            Tag::Delta => self
                .snap
                .generation
                .dvocab
                .with(|vocab| vocab.get(id.payload()).map(&mut decode).transpose())?,
            Tag::Undef | Tag::Special => None,
            _ => {
                retained.try_grow(id::inline_decode_peak_bytes(id.tag()))?;
                self.term(raw)
            }
        };
        let live = term.as_ref().map_or(0, sparkles_core::explain::term_bytes);
        debug_assert!(live <= retained.bytes());
        retained.shrink(retained.bytes().saturating_sub(live));
        Ok((term, retained))
    }

    /// Estimate the heap bytes an owned decoded term for `raw` will hold and the peak
    /// base-vocabulary reconstruction scratch required to decode it, without allocating an
    /// owned `Term`, admitting any base-vocabulary scratch against `budget` before
    /// allocating it.
    pub(crate) fn term_decode_bytes_admitted(
        &self,
        raw: u64,
        budget: &Arc<Budget>,
    ) -> anyhow::Result<Option<(usize, usize)>> {
        let id = Id(raw);
        let slot = size_of::<Term>();
        let key_bytes = |key: &[u8]| -> anyhow::Result<usize> {
            let bytes = usize::try_from(id::key_decode_bytes(key)?).unwrap_or(usize::MAX);
            Ok(bytes.saturating_add(slot))
        };
        match id.tag() {
            Tag::Local => match self.table.get(id.payload()) {
                Some(LocalTerm::Key(key)) => Ok(Some((key_bytes(key)?, 0))),
                Some(LocalTerm::RuleBNode(key)) => Ok(Some((
                    rule_bnode_label_len(key).max(32).saturating_add(slot),
                    0,
                ))),
                Some(LocalTerm::BNode | LocalTerm::KeyedBNode(_)) => Ok(Some((32 + slot, 0))),
                _ => Ok(None),
            },
            Tag::Vocab => {
                let scratch = std::cell::RefCell::new(Held::new(budget));
                let peak_scratch = std::cell::Cell::new(0usize);
                self.snap.generation.vocab.get_with_controlled_capacity(
                    self.snap.generation.vocab.rank_or_end(id),
                    |old, new| -> anyhow::Result<()> {
                        let need = old.saturating_add(new);
                        peak_scratch.set(peak_scratch.get().max(need));
                        Ok(scratch.borrow_mut().try_set(need)?)
                    },
                    |capacity| {
                        peak_scratch.set(peak_scratch.get().max(capacity));
                        Ok(scratch.borrow_mut().try_set(capacity)?)
                    },
                    |key| Ok((key_bytes(key)?, peak_scratch.get())),
                )
            }
            Tag::Delta => self.snap.generation.dvocab.with(|vocab| {
                vocab
                    .get(id.payload())
                    .map(|key| Ok((key_bytes(key)?, 0)))
                    .transpose()
            }),
            Tag::Undef | Tag::Special => Ok(None),
            _ => Ok(Some((id::inline_decode_peak_bytes(id.tag()), 0))),
        }
    }

    /// The vocabulary key of a term (`None` for a local blank node).
    pub fn key_of(&self, id: u64) -> Option<Vec<u8>> {
        let i = Id(id);
        match i.tag() {
            Tag::Local => match self.local(id)? {
                LocalTerm::Key(k) => Some(k),
                LocalTerm::BNode
                | LocalTerm::KeyedBNode(_)
                | LocalTerm::RuleBNode(_)
                | LocalTerm::Tail(_) => None,
            },
            Tag::Vocab | Tag::Delta => self.snap.key(i).map(|k| k.into_owned()),
            _ => self.snap.term(i).map(|t| id::term_key(&t)),
        }
    }

    /// Is this (possibly generalized) triple valid RDF?
    pub fn valid(&self, t: &[u64; 3]) -> bool {
        matches!(self.kind(t[0]), Kind::Iri | Kind::BNode)
            && self.kind(t[1]) == Kind::Iri
            && self.kind(t[2]) != Kind::Other
    }

    /// Read terms from a later snapshot of the same generation. Local terms that the
    /// store now has are returned with their store ids, for the caller to replace, and so
    /// is every relation tail whose columns hold one of them, with the handle of the tail
    /// of the moved columns (item 839), so that a relation row moves with its terms. The
    /// new tails are charged; past the limit the terms are unusable.
    pub fn rebase(&mut self, snap: Arc<Snapshot>) -> Result<FxHashMap<u64, u64>, BudgetFailure> {
        self.rebase_with(snap, FxHashMap::default())
    }

    /// [`rebase`](Self::rebase), where `seed` holds local ids that moved otherwise, such
    /// as the blank nodes a run wrote, whose tails move too.
    pub fn rebase_with(
        &mut self,
        snap: Arc<Snapshot>,
        mut seed: FxHashMap<u64, u64>,
    ) -> Result<FxHashMap<u64, u64>, BudgetFailure> {
        seed.extend(self.rebase_keys(snap));
        for field in [
            &mut self.rdf_first,
            &mut self.rdf_rest,
            &mut self.rdf_nil,
            &mut self.now,
        ] {
            if let Some(&new) = seed.get(field) {
                *field = new;
            }
        }
        self.move_tails(&mut seed)?;
        Ok(seed)
    }

    /// Re-intern the tails whose columns hold an id of `moved` with the moved columns, and
    /// add each old handle and its new one to `moved`. The old tail leaves the map, as a
    /// moved key does, and its handle stays in the table for the rows that still hold it.
    fn move_tails(&self, moved: &mut FxHashMap<u64, u64>) -> Result<(), BudgetFailure> {
        if moved.is_empty() {
            return Ok(());
        }
        // the copied keys stay charged until the loop below has consumed them, while it
        // interns the new tails beside them
        let (hit, held): (Vec<(Vec<u8>, u64)>, Held) = {
            let l = self.locals.read().unwrap();
            let tails = l.map.iter().filter(|(k, _)| k.starts_with(TAIL));
            let hit = tails.filter(|(k, _)| {
                let (words, _) = k[TAIL.len()..].as_chunks::<8>();
                words[1..]
                    .iter()
                    .any(|w| moved.contains_key(&u64::from_le_bytes(*w)))
            });
            // the keys are copied out, charged first
            let n = hit.clone().count();
            let bytes =
                hit.clone().map(|(k, _)| k.len()).sum::<usize>() + n * size_of::<(Vec<u8>, u64)>();
            let held = Held::try_new_exact(&self.budget(), bytes)?;
            (hit.map(|(k, &h)| (k.clone(), h)).collect(), held)
        };
        let mut freed = 0;
        for (key, old) in hit {
            let (words, _) = key[TAIL.len()..].as_chunks::<8>();
            let rel = u64::from_le_bytes(words[0]);
            let cols: smallvec::SmallVec<[u64; 8]> = words[1..]
                .iter()
                .map(|w| {
                    let x = u64::from_le_bytes(*w);
                    moved.get(&x).copied().unwrap_or(x)
                })
                .collect();
            let new = self.try_tail(rel, &cols)?;
            self.locals.write().unwrap().map.remove(&key);
            freed += key.len();
            moved.insert(old, new);
        }
        drop(held);
        self.release(freed);
        Ok(())
    }

    /// The interned tails whose columns hold a term of `demoted`, each with the handle of
    /// the tail whose columns are their representatives under `rep`, interned when it is
    /// new (item 517, `owl:sameAs` compression). The old tails stay interned, for the rows
    /// that still hold them until the caller replaces those rows.
    pub(crate) fn canonical_tails(
        &self,
        demoted: &FxHashSet<u64>,
        rep: &dyn Fn(u64) -> u64,
    ) -> Result<(Vec<(u64, u64)>, Held), BudgetFailure> {
        let mut held = Held::new(&self.budget());
        if demoted.is_empty() {
            return Ok((Vec::new(), held));
        }
        // the hits are copied out, charged first, before any new tail is interned
        let hit: Vec<(u64, smallvec::SmallVec<[u64; 8]>)> = {
            let l = self.locals.read().unwrap();
            let tails = l.map.iter().filter(|(k, _)| k.starts_with(TAIL));
            let hit = tails.filter(|(k, _)| {
                let (words, _) = k[TAIL.len()..].as_chunks::<8>();
                words[1..]
                    .iter()
                    .any(|w| demoted.contains(&u64::from_le_bytes(*w)))
            });
            let n = hit.clone().count();
            held.try_grow(
                n * (size_of::<(u64, smallvec::SmallVec<[u64; 8]>)>() + size_of::<(u64, u64)>()),
            )?;
            hit.map(|(k, &h)| {
                let (words, _) = k[TAIL.len()..].as_chunks::<8>();
                let cols = words.iter().map(|w| u64::from_le_bytes(*w)).collect();
                (h, cols)
            })
            .collect()
        };
        let mut out = Vec::with_capacity(hit.len());
        for (old, words) in hit {
            let (rel, cols) = words.split_first().expect("a tail names its relation");
            let cols: smallvec::SmallVec<[u64; 8]> = cols.iter().map(|&c| rep(c)).collect();
            out.push((old, self.try_tail(*rel, &cols)?));
        }
        Ok((out, held))
    }

    /// [`rebase`](Self::rebase) for the keyed local terms only.
    fn rebase_keys(&mut self, snap: Arc<Snapshot>) -> FxHashMap<u64, u64> {
        self.snap = snap;
        let mut moved = FxHashMap::default();
        let mut l = self.locals.write().unwrap();
        let Locals { map, .. } = &mut *l;
        let mut freed = 0;
        map.retain(|key, id| {
            if key.starts_with(b"\0") {
                return true;
            }
            match self.snap.lookup_key(key) {
                Some(s) => {
                    moved.insert(*id, s.0);
                    // the map's copy of the key; the table keeps its own
                    freed += key.len();
                    false
                }
                None => true,
            }
        });
        drop(l);
        self.release(freed);
        moved
    }

    pub fn value(&self, id: u64) -> Option<Value> {
        self.term(id).map(|t| Value::from_term(&t))
    }

    /// Lexical form used by `strConcat` / `uriConcat` / `regex` (Jena `lex()`).
    pub fn lexical(&self, id: u64) -> Option<String> {
        Some(match self.term(id)? {
            Term::NamedNode(n) => n.into_string(),
            Term::BlankNode(b) => b.into_string(),
            Term::Literal(l) => l.destruct().0,
            Term::Triple(t) => t.to_string(),
        })
    }

    /// Cache results share the expression's actual credit through the last Arc.
    pub fn try_regex(&self, pattern: &str) -> Result<Option<Arc<BudgetRegex>>, BudgetFailure> {
        type Entry = (String, Option<Arc<BudgetRegex>>);
        loop {
            let (len, cap) = {
                let mut cache = self.regex_cache.lock().unwrap();
                if let Some(regex) = cache.values.get(pattern) {
                    return Ok(regex.clone());
                }
                if cache.values.len() >= REGEX_CACHE {
                    let retired = std::mem::take(&mut *cache);
                    drop(cache);
                    drop(retired);
                    continue;
                }
                (cache.values.len(), cache.values.capacity())
            };
            let budget = self.budget();
            let next = table_grown(cap, len, 1);
            let table = if next != cap {
                table_bytes(next, size_of::<Entry>())
            } else {
                0
            };
            let bytes = pattern
                .len()
                .checked_add(table)
                .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
            let mut prepared = Held::try_new_exact(&budget, bytes)?;
            // Both the old and new table stay paid during replacement.
            let mut replacement = (next != cap)
                .then(|| FxHashMap::with_capacity_and_hasher(next, Default::default()));
            if let Some(map) = &replacement {
                let actual = table_bytes(map.capacity(), size_of::<Entry>());
                if actual > table {
                    prepared.try_grow(actual - table)?;
                } else {
                    prepared.shrink(table - actual);
                }
            }
            let regex = BudgetRegex::compile(pattern, &budget)?;
            let key = pattern.to_string();
            #[cfg(test)]
            {
                let hook = REGEX_PREPARED.with(|slot| slot.borrow_mut().take());
                if let Some(hook) = hook {
                    hook();
                }
            }
            let current = self.credit.budget.read().unwrap();
            let mut cache = self.regex_cache.lock().unwrap();
            if !Arc::ptr_eq(&current, &budget)
                || cache.values.len() != len
                || cache.values.capacity() != cap
            {
                drop(cache);
                drop(current);
                drop(key);
                drop(regex);
                drop(replacement);
                drop(prepared);
                continue;
            }
            // Another publication/eviction may restore the same len/capacity.
            // Preserve its canonical shared handle rather than overwrite it and
            // destroy its last regex owner while the cache is locked.
            if let Some(published) = cache.values.get(pattern) {
                let published = published.clone();
                drop(cache);
                drop(current);
                drop(key);
                drop(regex);
                drop(replacement);
                drop(prepared);
                return Ok(published);
            }
            let held = cache.held.get_or_insert_with(|| Held::new(&budget));
            // Arithmetic-only ownership transfer; no release callback under locks.
            if let Err(error) = held.try_merge(&mut prepared) {
                drop(cache);
                drop(current);
                return Err(error);
            }
            let retired_credit = replacement
                .as_ref()
                .map(|_| held.split(table_bytes(cap, size_of::<Entry>())));
            let retired_table = replacement.take().map(|mut replacement| {
                replacement.extend(cache.values.drain());
                std::mem::replace(&mut cache.values, replacement)
            });
            cache.values.insert(key, regex.clone());
            drop(cache);
            drop(current);
            drop(retired_table);
            drop(retired_credit);
            drop(prepared);
            return Ok(regex);
        }
    }
}

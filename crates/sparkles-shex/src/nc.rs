//! Node constraints on store ids: kind and datatype from the id's tag or term kind,
//! lexical validity through [`sparkles_core::xsd`], string facets in code points, patterns
//! with SPARQL `REGEX` semantics, numeric facets with XPath promotion, and value sets
//! as id sets, base-vocabulary id ranges for IRI stems, and language ranges. Results
//! for vocabulary ids are cached per constraint.

use crate::PrefixMap;
use crate::ShexFailure;
use crate::ast::{
    Exclusion, NodeConstraint, NodeKind, NumericLiteral, ObjectLiteral, ObjectValue, Stem,
    ValueSetValue,
};
use crate::ir::{NcId, NcIr};
use crate::report::compact_iri;
use oxrdf::vocab::{rdf, xsd};
use oxrdf::{Literal, NamedNode, Term};
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::id::{Id, Tag, unpack_decimal};
use sparkles_core::sparql::expr::{compile_regex, lang_matches};
use sparkles_core::sparql::value::{Value, compare};
use sparkles_core::store::{Snapshot, TermKind};
use std::cell::OnceCell;
use std::cmp::Ordering;
use std::sync::{Arc, Mutex};

/// Compile a node constraint's `pattern` with its flags (`s m i x q`), with the
/// semantics of SPARQL `REGEX`. The pattern is the ShExJ form (ShExC escapes undone).
pub fn compile_pattern(pattern: &str, flags: Option<&str>) -> Result<regex::Regex, String> {
    compile_regex(pattern, flags.unwrap_or(""))
        .map_err(|_| format!("invalid pattern /{pattern}/{}", flags.unwrap_or("")))
}

/// Undo the escapes of a ShExC regular expression (`/…/`): `\/` becomes `/` and
/// `\uXXXX`/`\UXXXXXXXX` the character; every other escape is the regular expression's
/// own and is kept. `None` for an invalid `\u` escape.
pub fn unescape_shexc_pattern(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut it = raw.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('/') => out.push('/'),
            Some(u @ ('u' | 'U')) => {
                let n = if u == 'u' { 4 } else { 8 };
                let hex: String = it.by_ref().take(n).collect();
                if hex.len() != n {
                    return None;
                }
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            }
            Some(e) => {
                out.push('\\');
                out.push(e);
            }
            None => out.push('\\'),
        }
    }
    Some(out)
}

/// A numeric facet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bound {
    MinInclusive,
    MinExclusive,
    MaxInclusive,
    MaxExclusive,
}

impl Bound {
    fn holds(self, o: Ordering) -> bool {
        match self {
            Bound::MinInclusive => o != Ordering::Less,
            Bound::MinExclusive => o == Ordering::Greater,
            Bound::MaxInclusive => o != Ordering::Greater,
            Bound::MaxExclusive => o == Ordering::Less,
        }
    }

    fn keyword(self) -> &'static str {
        match self {
            Bound::MinInclusive => "MININCLUSIVE",
            Bound::MinExclusive => "MINEXCLUSIVE",
            Bound::MaxInclusive => "MAXINCLUSIVE",
            Bound::MaxExclusive => "MAXEXCLUSIVE",
        }
    }
}

/// A datatype constraint.
struct Datatype {
    iri: String,
    /// the tag of inline ids of this datatype (inline ids are valid by construction)
    inline: Option<Tag>,
}

/// An item of a value set that is not a plain IRI or literal.
enum Item {
    Language(String),
    IriStem(Stemmed),
    LiteralStem(String),
    LanguageStem(String),
    IriRange {
        /// `None`: the wildcard
        stem: Option<Stemmed>,
        exclusions: Vec<IriExcl>,
    },
    LiteralRange {
        stem: Option<String>,
        exclusions: Vec<Exclusion>,
    },
    LanguageRange {
        stem: Option<String>,
        exclusions: Vec<Exclusion>,
    },
}

/// An IRI stem with the base-vocabulary ids of the IRIs that start with it.
struct Stemmed {
    stem: String,
    range: (Id, Id),
}

impl Stemmed {
    fn new(snap: &Snapshot, stem: &str) -> Stemmed {
        Stemmed {
            stem: stem.to_string(),
            range: snap.iri_prefix_range(stem),
        }
    }

    fn matches(&self, n: &Node<'_>) -> bool {
        if let Some(id) = n.id
            && id.tag() == Tag::Vocab
        {
            return self.range.0 <= id && id < self.range.1;
        }
        matches!(n.term(), Some(Term::NamedNode(i)) if i.as_str().starts_with(&self.stem))
    }
}

enum IriExcl {
    Value(String, Option<Id>),
    Stem(Stemmed),
}

impl IriExcl {
    fn matches(&self, n: &Node<'_>) -> bool {
        match self {
            IriExcl::Value(iri, id) => match (id, n.id) {
                (Some(a), Some(b)) => *a == b,
                (None, Some(_)) => false,
                _ => matches!(n.term(), Some(Term::NamedNode(i)) if i.as_str() == iri),
            },
            IriExcl::Stem(s) => s.matches(n),
        }
    }
}

/// A value set resolved against a snapshot.
struct Values {
    /// the plain IRIs and literals that are in the store
    ids: FxHashSet<Id>,
    /// all plain IRIs and literals (for terms that are not in the store)
    terms: FxHashSet<Term>,
    items: Vec<Item>,
}

impl Values {
    fn new(snap: &Snapshot, vs: &[ValueSetValue]) -> Values {
        let mut v = Values {
            ids: FxHashSet::default(),
            terms: FxHashSet::default(),
            items: Vec::new(),
        };
        let range = |stem: &Stem| match stem {
            Stem::Value(s) => Some(s.clone()),
            Stem::Wildcard => None,
        };
        for x in vs {
            match x {
                ValueSetValue::Object(o) => {
                    let t = object_term(o);
                    if let Some(id) = snap.lookup_term(&t) {
                        v.ids.insert(id);
                    }
                    v.terms.insert(t);
                }
                ValueSetValue::Language(l) => v.items.push(Item::Language(l.to_ascii_lowercase())),
                ValueSetValue::IriStem(s) => v.items.push(Item::IriStem(Stemmed::new(snap, s))),
                ValueSetValue::LiteralStem(s) => v.items.push(Item::LiteralStem(s.clone())),
                ValueSetValue::LanguageStem(s) => v.items.push(Item::LanguageStem(s.clone())),
                ValueSetValue::IriStemRange { stem, exclusions } => v.items.push(Item::IriRange {
                    stem: range(stem).map(|s| Stemmed::new(snap, &s)),
                    exclusions: exclusions
                        .iter()
                        .map(|e| match e {
                            Exclusion::Value(i) => IriExcl::Value(i.clone(), snap.lookup_iri(i)),
                            Exclusion::Stem(s) => IriExcl::Stem(Stemmed::new(snap, s)),
                        })
                        .collect(),
                }),
                ValueSetValue::LiteralStemRange { stem, exclusions } => {
                    v.items.push(Item::LiteralRange {
                        stem: range(stem),
                        exclusions: exclusions.clone(),
                    })
                }
                ValueSetValue::LanguageStemRange { stem, exclusions } => {
                    v.items.push(Item::LanguageRange {
                        stem: range(stem),
                        exclusions: exclusions.clone(),
                    })
                }
            }
        }
        v
    }

    fn matches(&self, n: &Node<'_>) -> bool {
        match n.id {
            Some(id) => {
                if self.ids.contains(&id) {
                    return true;
                }
            }
            None => {
                if n.term().is_some_and(|t| self.terms.contains(t)) {
                    return true;
                }
            }
        }
        self.items.iter().any(|i| item_matches(i, n))
    }
}

fn item_matches(item: &Item, n: &Node<'_>) -> bool {
    match item {
        Item::Language(l) => n.lang().is_some_and(|t| t.eq_ignore_ascii_case(l)),
        Item::IriStem(s) => s.matches(n),
        Item::LiteralStem(s) => n.lexical().is_some_and(|x| x.starts_with(s.as_str())),
        Item::LanguageStem(s) => n.lang().is_some_and(|t| lang_stem(t, s)),
        Item::IriRange { stem, exclusions } => {
            stem.as_ref().is_none_or(|s| s.matches(n)) && !exclusions.iter().any(|e| e.matches(n))
        }
        Item::LiteralRange { stem, exclusions } => {
            stem.as_ref()
                .is_none_or(|s| n.lexical().is_some_and(|x| x.starts_with(s.as_str())))
                && !exclusions.iter().any(|e| match (e, n.lexical()) {
                    (Exclusion::Value(v), Some(x)) => x == v,
                    (Exclusion::Stem(s), Some(x)) => x.starts_with(s.as_str()),
                    (_, None) => false,
                })
        }
        Item::LanguageRange { stem, exclusions } => {
            stem.as_ref()
                .is_none_or(|s| n.lang().is_some_and(|t| lang_stem(t, s)))
                && !exclusions.iter().any(|e| match (e, n.lang()) {
                    (Exclusion::Value(v), Some(t)) => t.eq_ignore_ascii_case(v),
                    (Exclusion::Stem(s), Some(t)) => lang_stem(t, s),
                    (_, None) => false,
                })
        }
    }
}

/// RFC 4647 basic filtering of a language tag by a stem; the empty stem matches every
/// tag.
fn lang_stem(tag: &str, stem: &str) -> bool {
    lang_matches(tag, if stem.is_empty() { "*" } else { stem })
}

/// The RDF term of a value-set IRI or literal.
pub fn object_term(o: &ObjectValue) -> Term {
    match o {
        ObjectValue::Iri(i) => NamedNode::new_unchecked(i.as_str()).into(),
        ObjectValue::Literal(l) => literal_term(l).into(),
    }
}

fn literal_term(l: &ObjectLiteral) -> Literal {
    match (&l.language, &l.datatype) {
        (Some(lang), _) => {
            Literal::new_language_tagged_literal(&l.value, lang).unwrap_or_else(|_| {
                Literal::new_language_tagged_literal_unchecked(&l.value, lang.to_ascii_lowercase())
            })
        }
        (None, Some(dt)) => Literal::new_typed_literal(&l.value, NamedNode::new_unchecked(dt)),
        (None, None) => Literal::new_simple_literal(&l.value),
    }
}

/// A node being checked: its store id (if it has one) and its term, decoded once when a
/// part of the constraint needs it.
struct Node<'a> {
    snap: &'a Snapshot,
    id: Option<Id>,
    term: OnceCell<Option<Term>>,
    borrowed: Option<&'a Term>,
}

impl<'a> Node<'a> {
    fn stored(snap: &'a Snapshot, id: Id) -> Node<'a> {
        Node {
            snap,
            id: Some(id),
            term: OnceCell::new(),
            borrowed: None,
        }
    }

    fn unstored(snap: &'a Snapshot, term: &'a Term) -> Node<'a> {
        Node {
            snap,
            id: None,
            term: OnceCell::new(),
            borrowed: Some(term),
        }
    }

    fn term(&self) -> Option<&Term> {
        self.borrowed.or_else(|| {
            self.term
                .get_or_init(|| self.id.and_then(|id| self.snap.term(id)))
                .as_ref()
        })
    }

    fn kind(&self) -> TermKind {
        match self.id {
            Some(id) => self.snap.term_kind(id),
            None => match self.term() {
                Some(Term::NamedNode(_)) => TermKind::Iri,
                Some(Term::BlankNode(_)) => TermKind::BNode,
                Some(Term::Literal(_)) => TermKind::Literal,
                Some(Term::Triple(_)) => TermKind::Triple,
                None => TermKind::Other,
            },
        }
    }

    fn literal(&self) -> Option<&Literal> {
        match self.term() {
            Some(Term::Literal(l)) => Some(l),
            _ => None,
        }
    }

    fn lexical(&self) -> Option<&str> {
        self.literal().map(|l| l.value())
    }

    fn lang(&self) -> Option<&str> {
        self.literal().and_then(|l| l.language())
    }

    /// The string the string facets read: an IRI, a literal's lexical form, a blank
    /// node's label.
    fn string(&self) -> Option<&str> {
        match self.term()? {
            Term::NamedNode(n) => Some(n.as_str()),
            Term::BlankNode(b) => Some(b.as_str()),
            Term::Literal(l) => Some(l.value()),
            Term::Triple(_) => None,
        }
    }

    /// The numeric value of a numeric literal with a valid lexical form.
    fn number(&self) -> Option<Value> {
        if let Some(id) = self.id {
            match id.tag() {
                Tag::Int => return Some(Value::Integer(id.as_i64().into())),
                Tag::Double => return Some(Value::Double(id.as_f64().into())),
                Tag::Decimal => return Some(Value::Decimal(unpack_decimal(id.payload()))),
                Tag::Bool | Tag::DateTime | Tag::Date | Tag::BNode => return None,
                _ => {}
            }
        }
        let l = self.literal()?;
        let v = Value::from_literal(l);
        (v.is_numeric() && sparkles_core::xsd::is_valid(l)).then_some(v)
    }
}

/// The inline tag of a datatype's canonical literals.
fn inline_tag(dt: &str) -> Option<Tag> {
    Some(match dt {
        d if d == xsd::INTEGER.as_str() => Tag::Int,
        d if d == xsd::DOUBLE.as_str() => Tag::Double,
        d if d == xsd::DECIMAL.as_str() => Tag::Decimal,
        d if d == xsd::BOOLEAN.as_str() => Tag::Bool,
        d if d == xsd::DATE_TIME.as_str() => Tag::DateTime,
        d if d == xsd::DATE.as_str() => Tag::Date,
        _ => return None,
    })
}

fn is_inline(tag: Tag) -> bool {
    matches!(
        tag,
        Tag::Int | Tag::Double | Tag::Decimal | Tag::Bool | Tag::DateTime | Tag::Date
    )
}

/// The digits of a decimal: (total digits, fraction digits) of its canonical form,
/// without leading zeros of the integer part and trailing zeros of the fraction.
fn digits(v: &Value) -> Option<(u64, u64)> {
    let s = match v {
        Value::Integer(i) => i.to_string(),
        Value::BigInteger(i) => i.to_string(),
        Value::Decimal(d) => d.to_string(),
        Value::BigDecimal(d) => d.to_string(),
        _ => return None,
    };
    let s = s.trim_start_matches(['+', '-']);
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    let int = int.trim_start_matches('0');
    let frac = frac.trim_end_matches('0');
    Some(((int.len() + frac.len()) as u64, frac.len() as u64))
}

fn numeric_value(n: &NumericLiteral) -> Value {
    match n {
        NumericLiteral::Integer(s) => Value::from_typed(s, xsd::INTEGER.as_str()),
        NumericLiteral::Decimal(s) => Value::from_typed(s, xsd::DECIMAL.as_str()),
        NumericLiteral::Double(s) => Value::from_typed(s, xsd::DOUBLE.as_str()),
    }
}

fn numeric_lexical(n: &NumericLiteral) -> &str {
    match n {
        NumericLiteral::Integer(s) | NumericLiteral::Decimal(s) | NumericLiteral::Double(s) => s,
    }
}

/// The part of a node constraint a node fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Kind,
    Datatype,
    Length(usize),
    Pattern,
    Numeric(usize),
    TotalDigits,
    FractionDigits,
    Values,
}

/// One node constraint resolved against a snapshot.
struct Plan {
    kind: Option<NodeKind>,
    datatype: Option<Datatype>,
    /// `LENGTH`, `MINLENGTH`, `MAXLENGTH` (in this order)
    lengths: [Option<u64>; 3],
    /// the pattern, or `Err` if it does not compile (it then never matches)
    pattern: Option<Result<regex::Regex, ()>>,
    numeric: Vec<(Bound, Value)>,
    total_digits: Option<u64>,
    fraction_digits: Option<u64>,
    values: Option<Values>,
    /// some part needs the term of a vocabulary id: cache the results
    cached: bool,
}

impl Plan {
    fn new(snap: &Snapshot, ir: &NcIr) -> Plan {
        let nc = &ir.nc;
        let pattern = nc.pattern.as_ref().map(|p| match &ir.regex {
            Some(re) => Ok(re.clone()),
            None => compile_pattern(p, nc.flags.as_deref()).map_err(|_| ()),
        });
        let numeric = [
            (Bound::MinInclusive, &nc.min_inclusive),
            (Bound::MinExclusive, &nc.min_exclusive),
            (Bound::MaxInclusive, &nc.max_inclusive),
            (Bound::MaxExclusive, &nc.max_exclusive),
        ]
        .into_iter()
        .filter_map(|(b, v)| v.as_ref().map(|v| (b, numeric_value(v))))
        .collect::<Vec<_>>();
        let values = nc.values.as_ref().map(|v| Values::new(snap, v));
        let cached = nc.datatype.is_some()
            || nc.length.is_some()
            || nc.min_length.is_some()
            || nc.max_length.is_some()
            || pattern.is_some()
            || !numeric.is_empty()
            || nc.total_digits.is_some()
            || nc.fraction_digits.is_some()
            || values
                .as_ref()
                .is_some_and(|v| v.items.iter().any(|i| !matches!(i, Item::IriStem(_))));
        Plan {
            kind: nc.node_kind,
            datatype: nc.datatype.as_ref().map(|d| Datatype {
                iri: d.clone(),
                inline: inline_tag(d),
            }),
            lengths: [nc.length, nc.min_length, nc.max_length],
            pattern,
            numeric,
            total_digits: nc.total_digits,
            fraction_digits: nc.fraction_digits,
            values,
            cached,
        }
    }

    /// The first part `n` fails, in the order cheapest first.
    fn first_failure(&self, n: &Node<'_>) -> Option<Part> {
        if let Some(k) = self.kind {
            let ok = matches!(
                (k, n.kind()),
                (NodeKind::Iri, TermKind::Iri)
                    | (NodeKind::BNode, TermKind::BNode)
                    | (NodeKind::NonLiteral, TermKind::Iri | TermKind::BNode)
                    | (NodeKind::Literal, TermKind::Literal)
            );
            if !ok {
                return Some(Part::Kind);
            }
        }
        if let Some(v) = &self.values
            && !v.matches(n)
        {
            return Some(Part::Values);
        }
        if let Some(dt) = &self.datatype
            && !datatype_ok(dt, n)
        {
            return Some(Part::Datatype);
        }
        if self.lengths.iter().any(Option::is_some) {
            let Some(s) = n.string() else {
                let i = self.lengths.iter().position(Option::is_some).unwrap_or(0);
                return Some(Part::Length(i));
            };
            let len = s.chars().count() as u64;
            let [eq, min, max] = self.lengths;
            if eq.is_some_and(|l| len != l) {
                return Some(Part::Length(0));
            }
            if min.is_some_and(|l| len < l) {
                return Some(Part::Length(1));
            }
            if max.is_some_and(|l| len > l) {
                return Some(Part::Length(2));
            }
        }
        if let Some(p) = &self.pattern {
            let ok = match (p, n.string()) {
                (Ok(re), Some(s)) => re.is_match(s),
                _ => false,
            };
            if !ok {
                return Some(Part::Pattern);
            }
        }
        if !self.numeric.is_empty() || self.total_digits.is_some() || self.fraction_digits.is_some()
        {
            let v = n.number();
            for (i, (b, bound)) in self.numeric.iter().enumerate() {
                let ok = v
                    .as_ref()
                    .and_then(|v| compare(v, bound).ok().flatten())
                    .is_some_and(|o| b.holds(o));
                if !ok {
                    return Some(Part::Numeric(i));
                }
            }
            if self.total_digits.is_some() || self.fraction_digits.is_some() {
                let d = v.as_ref().and_then(digits);
                if let Some(t) = self.total_digits
                    && !d.is_some_and(|(total, _)| total <= t)
                {
                    return Some(Part::TotalDigits);
                }
                if let Some(f) = self.fraction_digits
                    && !d.is_some_and(|(_, frac)| frac <= f)
                {
                    return Some(Part::FractionDigits);
                }
            }
        }
        None
    }
}

fn datatype_ok(dt: &Datatype, n: &Node<'_>) -> bool {
    if let Some(id) = n.id
        && is_inline(id.tag())
    {
        return dt.inline == Some(id.tag());
    }
    match n.literal() {
        Some(l) if l.datatype().as_str() == dt.iri => {
            dt.iri == rdf::LANG_STRING.as_str() || sparkles_core::xsd::is_valid(l)
        }
        _ => false,
    }
}

const SHARDS: usize = 16;
/// Entries per shard before the shard is cleared.
const SHARD_CAP: usize = 1 << 14;

/// Results of one constraint on vocabulary ids, sharded by id.
struct Cache {
    shards: [Mutex<FxHashMap<Id, bool>>; SHARDS],
}

impl Cache {
    fn new() -> Cache {
        Cache {
            shards: std::array::from_fn(|_| Mutex::new(FxHashMap::default())),
        }
    }

    fn shard(&self, id: Id) -> &Mutex<FxHashMap<Id, bool>> {
        let h = id.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 60;
        &self.shards[h as usize % SHARDS]
    }

    fn get(&self, id: Id) -> Option<bool> {
        self.shard(id).lock().ok()?.get(&id).copied()
    }

    fn put(&self, id: Id, v: bool) {
        if let Ok(mut m) = self.shard(id).lock() {
            if m.len() >= SHARD_CAP {
                m.clear();
            }
            m.insert(id, v);
        }
    }
}

/// The node constraints of a compiled schema, resolved against one snapshot.
pub struct NcPlan {
    pub snap: Arc<Snapshot>,
    ncs: Vec<NodeConstraint>,
    plans: Vec<Plan>,
    caches: Vec<Option<Cache>>,
    prefixes: PrefixMap,
}

impl NcPlan {
    pub fn new(snap: &Arc<Snapshot>, ncs: &[NcIr]) -> NcPlan {
        let plans: Vec<Plan> = ncs.iter().map(|nc| Plan::new(snap, nc)).collect();
        NcPlan {
            snap: snap.clone(),
            ncs: ncs.iter().map(|nc| nc.nc.clone()).collect(),
            caches: plans.iter().map(|p| p.cached.then(Cache::new)).collect(),
            plans,
            prefixes: PrefixMap::new(),
        }
    }

    /// Write IRIs in [`explain`](Self::explain)'s constraints with these prefixes.
    pub fn with_prefixes(mut self, prefixes: &PrefixMap) -> NcPlan {
        self.prefixes = prefixes.clone();
        self
    }

    /// Does the stored node `node` satisfy constraint `nc`?
    pub fn check(&self, nc: NcId, node: Id) -> anyhow::Result<bool> {
        let plan = &self.plans[nc.index()];
        let cache = match &self.caches[nc.index()] {
            Some(c) if matches!(node.tag(), Tag::Vocab | Tag::Delta) => Some(c),
            _ => None,
        };
        if let Some(v) = cache.and_then(|c| c.get(node)) {
            return Ok(v);
        }
        let stored = Node::stored(&self.snap, node);
        let ok = plan.first_failure(&stored).is_none();
        // A failed lazy decode must never become a cached negative verdict.
        // Tag and id-only tests can also reject a missing vocabulary slot.
        if stored.term.get().is_some_and(Option::is_none) || stored.kind() == TermKind::Other {
            return Err(sparkles_core::Error::invalid("missing ShEx node constraint term").into());
        }
        if let Some(c) = cache {
            c.put(node, ok);
        }
        Ok(ok)
    }

    /// Does `term`, which is not in the store, satisfy constraint `nc`?
    pub fn check_term(&self, nc: NcId, term: &Term) -> anyhow::Result<bool> {
        if let Some(id) = self.snap.lookup_term(term) {
            return self.check(nc, id);
        }
        Ok(self.plans[nc.index()]
            .first_failure(&Node::unstored(&self.snap, term))
            .is_none())
    }

    /// Why `node` fails `nc` (`None` if it does not).
    pub fn explain(&self, nc: NcId, node: Id) -> anyhow::Result<Option<ShexFailure>> {
        let root = crate::shapemap::output_root(&self.snap, &Default::default(), None)?;
        let value = root
            .term(node)?
            .ok_or_else(|| sparkles_core::Error::invalid("missing ShEx node constraint term"))?;
        Ok(self.failure(nc, &Node::stored(&self.snap, node), value))
    }

    /// Standalone application explanation. Canonical validation passes its already
    /// owned term to explain_owned_term, preserving the original operation's root.
    pub fn explain_term(&self, nc: NcId, term: &Term) -> anyhow::Result<Option<ShexFailure>> {
        let root = crate::shapemap::output_root(&self.snap, &Default::default(), None)?;
        self.explain_owned_term(nc, root.budget().copy_term(term.as_ref())?)
    }

    pub(crate) fn explain_owned_term(
        &self,
        nc: NcId,
        value: sparkles_core::sparql::output::OwnedTerm,
    ) -> anyhow::Result<Option<ShexFailure>> {
        let part =
            self.plans[nc.index()].first_failure(&Node::unstored(&self.snap, value.as_term()));
        Ok(part.map(|part| self.failure_part(nc, part, value)))
    }

    fn failure(
        &self,
        nc: NcId,
        n: &Node<'_>,
        value: sparkles_core::sparql::output::OwnedTerm,
    ) -> Option<ShexFailure> {
        let part = self.plans[nc.index()].first_failure(n)?;
        Some(self.failure_part(nc, part, value))
    }

    fn failure_part(
        &self,
        nc: NcId,
        part: Part,
        value: sparkles_core::sparql::output::OwnedTerm,
    ) -> ShexFailure {
        let c = &self.ncs[nc.index()];
        let iri = |i: &str| compact_iri(i, &self.prefixes);
        let unbounded = || NumericLiteral::Integer(String::new());
        match part {
            Part::Kind => ShexFailure::NodeKind {
                value,
                constraint: c.node_kind.map_or("", |k| k.as_str()).to_ascii_uppercase(),
            },
            Part::Datatype => ShexFailure::Datatype {
                value,
                constraint: iri(c.datatype.as_deref().unwrap_or_default()),
            },
            Part::Values => ShexFailure::ValueSet {
                value,
                constraint: write_values(c.values.as_deref().unwrap_or_default(), &self.prefixes),
            },
            Part::Length(i) => {
                let (kw, v) = [
                    ("LENGTH", c.length),
                    ("MINLENGTH", c.min_length),
                    ("MAXLENGTH", c.max_length),
                ][i];
                ShexFailure::Facet {
                    value,
                    constraint: format!("{kw} {}", v.unwrap_or_default()),
                }
            }
            Part::Pattern => ShexFailure::Facet {
                value,
                constraint: format!(
                    "PATTERN /{}/{}",
                    c.pattern.as_deref().unwrap_or_default().replace('/', "\\/"),
                    c.flags.as_deref().unwrap_or_default()
                ),
            },
            Part::Numeric(i) => {
                let b = self.plans[nc.index()].numeric[i].0;
                let lit = match b {
                    Bound::MinInclusive => &c.min_inclusive,
                    Bound::MinExclusive => &c.min_exclusive,
                    Bound::MaxInclusive => &c.max_inclusive,
                    Bound::MaxExclusive => &c.max_exclusive,
                };
                let lit = lit.clone().unwrap_or_else(unbounded);
                ShexFailure::Facet {
                    value,
                    constraint: format!("{} {}", b.keyword(), numeric_lexical(&lit)),
                }
            }
            Part::TotalDigits => ShexFailure::Facet {
                value,
                constraint: format!("TOTALDIGITS {}", c.total_digits.unwrap_or_default()),
            },
            Part::FractionDigits => ShexFailure::Facet {
                value,
                constraint: format!("FRACTIONDIGITS {}", c.fraction_digits.unwrap_or_default()),
            },
        }
    }
}

/// A value set in ShExC, the first few values only.
fn write_values(vs: &[ValueSetValue], prefixes: &PrefixMap) -> String {
    const SHOWN: usize = 5;
    let iri = |i: &str| compact_iri(i, prefixes);
    let lit = |s: &str| format!("{s:?}");
    let stem = |s: &Stem, f: &dyn Fn(&str) -> String| match s {
        Stem::Value(v) => format!("{}~", f(v)),
        Stem::Wildcard => ".".to_string(),
    };
    let excls = |ex: &[Exclusion], f: &dyn Fn(&str) -> String| {
        ex.iter()
            .map(|e| match e {
                Exclusion::Value(v) => format!(" - {}", f(v)),
                Exclusion::Stem(v) => format!(" - {}~", f(v)),
            })
            .collect::<String>()
    };
    let at = |l: &str| format!("@{l}");
    let mut parts: Vec<String> = vs
        .iter()
        .take(SHOWN)
        .map(|v| match v {
            ValueSetValue::Object(ObjectValue::Iri(i)) => iri(i),
            ValueSetValue::Object(ObjectValue::Literal(l)) => match (&l.language, &l.datatype) {
                (Some(lang), _) => format!("{}@{lang}", lit(&l.value)),
                (None, Some(dt)) => format!("{}^^{}", lit(&l.value), iri(dt)),
                (None, None) => lit(&l.value),
            },
            ValueSetValue::IriStem(s) => format!("{}~", iri(s)),
            ValueSetValue::LiteralStem(s) => format!("{}~", lit(s)),
            ValueSetValue::Language(l) => at(l),
            ValueSetValue::LanguageStem(l) => format!("@{l}~"),
            ValueSetValue::IriStemRange {
                stem: s,
                exclusions,
            } => {
                format!("{}{}", stem(s, &iri), excls(exclusions, &iri))
            }
            ValueSetValue::LiteralStemRange {
                stem: s,
                exclusions,
            } => {
                format!("{}{}", stem(s, &lit), excls(exclusions, &lit))
            }
            ValueSetValue::LanguageStemRange {
                stem: s,
                exclusions,
            } => {
                format!("{}{}", stem(s, &at), excls(exclusions, &at))
            }
        })
        .collect();
    if vs.len() > SHOWN {
        parts.push("…".to_string());
    }
    format!("[{}]", parts.join(" "))
}

#[cfg(test)]
#[path = "nc_tests.rs"]
mod tests;

//! Values known before the query runs: literals, parameters, and the lists and maps that
//! are built from them (spec F01 §4.6 and §4.7).

use crate::error::{Code, CypherError, Diagnostic, Result};
use crate::meter::Meter;
use oxrdf::vocab::{rdf, xsd};
use oxrdf::{Literal, Term};
use serde_json::Value as J;
use sparkles_core::sparql::cypher::{LIST, list_literal};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// A constant. A copy shares its text and its elements.
#[derive(Clone, Debug, PartialEq)]
pub enum Const {
    Null,
    Bool(bool),
    /// decimal digits with an optional sign
    Int(Arc<str>),
    Float(f64),
    Str(Arc<str>),
    List(Arc<[Const]>),
    Map(Arc<[(Arc<str>, Const)]>),
    /// a literal of a type that neither the text of a query nor JSON has, such as a date
    Typed(Arc<Literal>),
}

/// The bytes of a shared text besides its characters.
pub const TEXT: usize = 32;

/// The most memory that one constant or one returned value may take as text.
pub(crate) const MAX_CONSTANT: u64 = 4 << 30;

/// The most levels that lists and maps nest, which bounds every walk of them.
pub(crate) const MAX_LEVELS: u32 = 512;

/// A shorter text is measured again wherever it occurs.
const LONG: usize = 1024;

/// Refuse a value of more than [`MAX_CONSTANT`] bytes, without a memory limit too.
pub(crate) fn bounded(requested: u64) -> Result<u64> {
    if requested > MAX_CONSTANT {
        return Err(sparkles_core::Error::BudgetExceeded(sparkles_core::Budget {
            kind: sparkles_core::BudgetKind::Memory,
            limit: MAX_CONSTANT,
            requested,
        })
        .into());
    }
    Ok(requested)
}

pub(crate) fn too_deep() -> CypherError {
    Diagnostic::new(
        Code::Semantic,
        "NestingTooDeep",
        format!("a list or map nests deeper than {MAX_LEVELS} levels"),
    )
    .into()
}

/// The bytes of a text by what they become inside a quoted RDF term. A list is a literal
/// whose text quotes its elements, so each level of nesting escapes the levels below it
/// once more, and a quote or a backslash takes twice the space or more at every level.
#[derive(Clone, Copy, Default)]
struct Tally {
    /// bytes that stay as they are
    plain: u64,
    quotes: u64,
    slashes: u64,
    /// controls that become a backslash and a letter
    short: u64,
    /// characters that become a backslash, a `u` and four digits
    long: u64,
}

impl Tally {
    fn of(text: &str) -> Tally {
        let mut out = Tally::default();
        for c in text.chars() {
            match c {
                '"' => out.quotes += 1,
                '\\' => out.slashes += 1,
                '\u{8}' | '\t' | '\n' | '\u{C}' | '\r' => out.short += 1,
                '\0'..='\u{1F}' | '\u{7F}' | '\u{FFFE}' | '\u{FFFF}' => out.long += 1,
                c => out.plain += c.len_utf8() as u64,
            }
        }
        out
    }

    fn plain(bytes: usize) -> Tally {
        Tally {
            plain: bytes as u64,
            ..Tally::default()
        }
    }

    /// The text as a quoted term with a datatype or a language of `suffix` bytes.
    fn quoted(self, suffix: usize) -> Tally {
        Tally {
            plain: self
                .plain
                .saturating_add(self.short)
                .saturating_add(self.long.saturating_mul(5))
                .saturating_add(suffix as u64),
            quotes: self.quotes.saturating_add(2),
            slashes: self
                .slashes
                .saturating_mul(2)
                .saturating_add(self.quotes)
                .saturating_add(self.short)
                .saturating_add(self.long),
            short: 0,
            long: 0,
        }
    }

    fn and(self, other: Tally) -> Tally {
        Tally {
            plain: self.plain.saturating_add(other.plain),
            quotes: self.quotes.saturating_add(other.quotes),
            slashes: self.slashes.saturating_add(other.slashes),
            short: self.short.saturating_add(other.short),
            long: self.long.saturating_add(other.long),
        }
    }

    /// The length of the text. A character of `long` has at most three bytes.
    fn total(self) -> u64 {
        self.plain
            .saturating_add(self.quotes)
            .saturating_add(self.slashes)
            .saturating_add(self.short)
            .saturating_add(self.long.saturating_mul(3))
    }
}

fn quoted_literal(l: &Literal) -> Tally {
    Tally::of(l.value()).quoted(l.datatype().as_str().len() + l.language().map_or(0, str::len) + 16)
}

fn quoted_term(t: &Term) -> Tally {
    match t {
        Term::Literal(l) => quoted_literal(l),
        Term::Triple(t) => {
            let subject = match &t.subject {
                oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
            };
            quoted_term(&t.object).and(Tally::plain(subject + t.predicate.as_str().len() + 32))
        }
        Term::NamedNode(n) => Tally::plain(n.as_str().len() + 2),
        Term::BlankNode(b) => Tally::plain(b.as_str().len() + 2),
    }
}

/// The bytes of a term as an element of a list, at most.
pub(crate) fn written(t: &Term) -> u64 {
    quoted_term(t).total()
}

/// What a value takes as text. The size of a list follows from the sizes of its elements.
/// The default is that of a value of which nothing is known.
#[derive(Clone, Copy, Default)]
pub(crate) struct Size {
    /// the text of the literal
    text: Tally,
    /// the literal as an element of a list
    term: Tally,
    /// the value in JSON, which is the text of a map
    json: Tally,
    /// the elements and entries at every depth
    elements: u64,
    levels: u32,
    /// whether the value is or holds a map, which has no term in the algebra
    pub map: bool,
}

impl Size {
    pub fn null() -> Size {
        Size::scalar(&Const::Null)
    }

    /// The size of a literal whose JSON has the size `json`, or is its text.
    pub fn literal(l: &Literal, json: Option<Size>) -> Size {
        let text = Size::text(l.value());
        Size {
            term: quoted_literal(l),
            json: json.map_or(text.json, |s| s.json),
            ..text
        }
    }

    /// The size of a JSON number, `true` or `false` of `bytes` bytes.
    pub fn plain(bytes: usize) -> Size {
        let text = Tally::plain(bytes);
        Size {
            text,
            term: text,
            json: text,
            ..Size::null()
        }
    }

    pub fn text(s: &str) -> Size {
        let text = Tally::of(s);
        Size {
            text,
            term: text.quoted(0),
            json: text.quoted(0),
            ..Size::null()
        }
    }

    /// The size of a node or another term whose JSON has the size `json`.
    pub fn term(t: &Term, json: Option<Size>) -> Size {
        let term = quoted_term(t);
        Size {
            text: term,
            term,
            json: json.map_or(term.quoted(0), |s| s.json),
            ..Size::null()
        }
    }

    fn scalar(c: &Const) -> Size {
        let text = match c {
            Const::Null => Tally::plain(4),
            Const::Bool(_) => Tally::plain(5),
            Const::Int(s) => Tally::plain(s.len()),
            // a double is written without an exponent
            Const::Float(x) if *x == 0.0 || (1e-5..1e16).contains(&x.abs()) => Tally::plain(32),
            Const::Float(_) => Tally::plain(352),
            Const::Str(s) => Tally::of(s),
            Const::Typed(l) => return Size::literal(l, None),
            Const::List(_) | Const::Map(_) => Tally::default(),
        };
        let (term, json) = match c {
            Const::Null => (text, text),
            // JSON escapes what an RDF term escapes, or less
            Const::Str(_) => (text.quoted(0), text.quoted(0)),
            // the longest datatype is `xsd:integer`
            _ => (text.quoted(48), text),
        };
        Size {
            text,
            term,
            json,
            elements: 0,
            levels: 0,
            map: false,
        }
    }

    /// The size of an empty list, to which [`push`](Size::push) adds the elements.
    pub fn list() -> Size {
        let text = Tally::plain(2);
        Size {
            text,
            term: text.quoted(LIST.len() + 4),
            json: text,
            elements: 0,
            levels: 1,
            map: false,
        }
    }

    pub fn push(&mut self, item: Size) {
        self.text = self.text.and(item.term).and(Tally::plain(1));
        self.term = self.text.quoted(LIST.len() + 4);
        self.json = self.json.and(item.json).and(Tally::plain(1));
        self.nest(item);
        self.map |= item.map;
    }

    /// The size of an empty map, to which [`entry`](Size::entry) adds the entries.
    pub fn object() -> Size {
        let text = Tally::plain(2);
        Size {
            text,
            term: text.quoted(rdf::JSON.as_str().len() + 4),
            json: text,
            elements: 0,
            levels: 1,
            map: true,
        }
    }

    pub fn entry(&mut self, key: &str, item: Size) {
        self.json = self.json.and(Tally::of(key).quoted(2)).and(item.json);
        self.text = self.json;
        self.term = self.text.quoted(rdf::JSON.as_str().len() + 4);
        self.nest(item);
    }

    fn nest(&mut self, item: Size) {
        self.elements = self
            .elements
            .saturating_add(1)
            .saturating_add(item.elements);
        self.levels = self.levels.max(item.levels.saturating_add(1));
    }

    /// The size, unless lists and maps nest too deep in it.
    pub fn nested(self) -> Result<Size> {
        if self.levels > MAX_LEVELS {
            return Err(too_deep());
        }
        Ok(self)
    }

    /// The bytes of the value in JSON, where nested lists have no escapes.
    pub fn json(&self) -> u64 {
        self.json.total()
    }

    /// The bytes that the literal of a list or map allocates, at most. The text doubles
    /// as it grows, beside the texts of the elements and the vectors that hold their
    /// terms. Saturates for a value too deep to write.
    pub fn weight(&self) -> u64 {
        self.text
            .total()
            .saturating_mul(4)
            .saturating_add(
                self.elements
                    .saturating_mul(3 * size_of::<Option<Term>>() as u64),
            )
            .saturating_add(96)
    }
}

/// The sizes of the lists, maps and long texts that a value holds in several places, by
/// address. The value outlives them, so that no address is used again.
#[derive(Default)]
pub(crate) struct Seen(HashMap<usize, Size>);

impl Seen {
    pub fn get(&self, address: Option<usize>) -> Option<Size> {
        self.0.get(&address?).copied()
    }

    pub fn put(&mut self, address: Option<usize>, size: Size, meter: &mut Meter) -> Result<()> {
        if let Some(address) = address {
            meter.many(1, 2 * size_of::<(usize, Size)>())?;
            self.0.insert(address, size);
        }
        Ok(())
    }
}

/// The address of a slice that has more than one owner. An empty one can share its
/// address with another.
pub(crate) fn shared<T>(items: &Arc<[T]>) -> Option<usize> {
    (!items.is_empty() && Arc::strong_count(items) > 1).then(|| items.as_ptr().addr())
}

/// Whether a text of several owners is worth an entry of [`Seen`].
pub(crate) fn long(text: &str) -> bool {
    text.len() >= LONG
}

/// A parameter with its Cypher type, for a protocol whose values say more than JSON does.
/// The caller has admitted the memory of the value itself.
#[derive(Clone, Debug, PartialEq)]
pub enum Parameter {
    Null,
    Boolean(bool),
    Integer(i64),
    Float(f64),
    String(Arc<str>),
    /// a literal of another type, such as `xsd:date`
    Literal(Arc<Literal>),
    List(Vec<Parameter>),
    Map(Vec<(Arc<str>, Parameter)>),
}

/// The parameters of a request.
#[derive(Clone, Copy, Debug)]
pub enum Parameters<'a> {
    Json(&'a serde_json::Map<String, J>),
    Typed(&'a [(Arc<str>, Parameter)]),
}

impl<'a> From<&'a serde_json::Map<String, J>> for Parameters<'a> {
    fn from(map: &'a serde_json::Map<String, J>) -> Self {
        Parameters::Json(map)
    }
}

impl<'a> From<&'a [(Arc<str>, Parameter)]> for Parameters<'a> {
    fn from(list: &'a [(Arc<str>, Parameter)]) -> Self {
        Parameters::Typed(list)
    }
}

impl Parameters<'_> {
    /// The constant of the parameter `name`, or `None` when the request has none.
    pub(crate) fn constant(&self, name: &str, meter: &mut Meter) -> Result<Option<Const>> {
        match self {
            Parameters::Json(map) => map
                .get(name)
                .map(|v| Const::from_json(v, meter))
                .transpose(),
            Parameters::Typed(list) => list
                .iter()
                .find(|(n, _)| **n == *name)
                .map(|(_, v)| Const::from_parameter(v, meter))
                .transpose(),
        }
    }
}

impl Const {
    /// The constant of a typed parameter, admitted before it is built. A text is shared
    /// with the parameter.
    fn from_parameter(v: &Parameter, meter: &mut Meter) -> Result<Const> {
        Ok(match v {
            Parameter::Null => Const::Null,
            Parameter::Boolean(b) => Const::Bool(*b),
            Parameter::Integer(n) => {
                meter.many(1, 20 + TEXT)?;
                Const::Int(n.to_string().into())
            }
            Parameter::Float(x) => Const::Float(*x),
            Parameter::String(s) => {
                // the plan keeps the text after the request's message is gone
                meter.many(1, s.len() + TEXT)?;
                Const::Str(s.clone())
            }
            Parameter::Literal(l) => {
                meter.many(1, l.value().len() + 2 * TEXT)?;
                Const::Typed(l.clone())
            }
            Parameter::List(items) => {
                meter.many(items.len(), 2 * size_of::<Const>())?;
                let mut out = Vec::with_capacity(items.len());
                for v in items {
                    meter.tick()?;
                    out.push(Const::from_parameter(v, meter)?);
                }
                Const::List(out.into())
            }
            Parameter::Map(entries) => {
                meter.many(entries.len(), 2 * size_of::<(Arc<str>, Const)>())?;
                let mut out = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    meter.tick()?;
                    meter.many(1, k.len() + TEXT)?;
                    out.push((k.clone(), Const::from_parameter(v, meter)?));
                }
                Const::Map(out.into())
            }
        })
    }

    /// The constant of a JSON value, admitted before it is built.
    pub fn from_json(v: &J, meter: &mut Meter) -> Result<Const> {
        Ok(match v {
            J::Null => Const::Null,
            J::Bool(b) => Const::Bool(*b),
            J::Number(n) if n.is_f64() => Const::Float(n.as_f64().unwrap_or(f64::NAN)),
            J::Number(n) => {
                let text = n.to_string();
                meter.many(1, text.len() + TEXT)?;
                Const::Int(text.into())
            }
            J::String(s) => {
                meter.many(1, s.len() + TEXT)?;
                Const::Str(s.as_str().into())
            }
            J::Array(a) => {
                // the list is built in a vector and then copied into its shared slice
                meter.many(a.len(), 2 * size_of::<Const>())?;
                let mut out = Vec::with_capacity(a.len());
                for v in a {
                    meter.tick()?;
                    out.push(Const::from_json(v, meter)?);
                }
                Const::List(out.into())
            }
            J::Object(o) => {
                meter.many(o.len(), 2 * size_of::<(Arc<str>, Const)>())?;
                let mut out = Vec::with_capacity(o.len());
                for (k, v) in o {
                    meter.many(1, k.len() + TEXT)?;
                    out.push((Arc::from(k.as_str()), Const::from_json(v, meter)?));
                }
                Const::Map(out.into())
            }
        })
    }

    /// The bytes that [`literal`](Const::literal) allocates for a scalar, at most.
    pub fn scalar_weight(&self) -> u64 {
        // the term and its allocations
        96 + match self {
            Const::Str(s) => s.len() as u64,
            Const::Typed(l) => (l.value().len() + l.datatype().as_str().len()) as u64,
            c => Size::scalar(c).text.total(),
        }
    }

    /// The bytes that [`literal`](Const::literal) allocates for the constant, at most, or
    /// those of the JSON text for a map. A list or map that the constant holds in several
    /// places is measured once, and the walk stops with the request.
    pub fn weight(&self, meter: &mut Meter) -> Result<u64> {
        match self {
            Const::List(_) | Const::Map(_) => Ok(self.size(meter)?.weight()),
            c => Ok(c.scalar_weight()),
        }
    }

    pub fn size(&self, meter: &mut Meter) -> Result<Size> {
        self.measure(meter, &mut Seen::default(), 0)
    }

    /// The size, with what `seen` has of the constants measured before.
    pub fn measure(&self, meter: &mut Meter, seen: &mut Seen, level: u32) -> Result<Size> {
        meter.tick()?;
        let address = match self {
            Const::List(l) => shared(l),
            Const::Map(m) => shared(m),
            Const::Str(s) if long(s) && Arc::strong_count(s) > 1 => Some(s.as_ptr().addr()),
            _ => None,
        };
        if level >= MAX_LEVELS && matches!(self, Const::List(_) | Const::Map(_)) {
            return Err(too_deep());
        }
        if let Some(size) = seen.get(address) {
            return Ok(size);
        }
        let size = match self {
            Const::Map(m) => {
                let mut size = Size::object();
                for (k, c) in &**m {
                    size.entry(k, c.measure(meter, seen, level + 1)?);
                }
                size
            }
            Const::List(l) => {
                let mut size = Size::list();
                for c in &**l {
                    size.push(c.measure(meter, seen, level + 1)?);
                }
                size
            }
            c => Size::scalar(c),
        }
        .nested()?;
        seen.put(address, size, meter)?;
        Ok(size)
    }

    /// The literal of a scalar or a list, or `None` for null, a map, and a list that
    /// holds a map.
    pub fn literal(&self) -> Option<Literal> {
        Some(match self {
            Const::Null | Const::Map(_) => return None,
            Const::Bool(b) => Literal::from(*b),
            Const::Int(n) => Literal::new_typed_literal(&**n, xsd::INTEGER),
            Const::Float(x) => Literal::from(*x),
            Const::Str(s) => Literal::new_simple_literal(&**s),
            Const::Typed(l) => (**l).clone(),
            Const::List(items) => {
                let terms = items
                    .iter()
                    .map(|c| match c {
                        Const::Null => Some(None),
                        c => c.literal().map(|l| Some(Term::from(l))),
                    })
                    .collect::<Option<Vec<_>>>()?;
                list_literal(terms.iter().map(Option::as_ref))
            }
        })
    }

    /// The entry of a map, null when the key is absent.
    pub fn get(&self, key: &str) -> Option<Const> {
        match self {
            Const::Null => Some(Const::Null),
            Const::Map(m) => Some(
                m.iter()
                    .find(|(k, _)| &**k == key)
                    .map_or(Const::Null, |(_, v)| v.clone()),
            ),
            _ => None,
        }
    }
}

/// A constant as a key of a hash table, compared by its written value.
pub struct Same<'a>(pub &'a Const);

impl PartialEq for Same<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self.0, other.0) {
            (Const::Float(a), Const::Float(b)) => a.to_bits() == b.to_bits(),
            (Const::List(a), Const::List(b)) => {
                a.len() == b.len() && a.iter().zip(&**b).all(|(a, b)| Same(a) == Same(b))
            }
            (Const::Map(a), Const::Map(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(&**b)
                        .all(|((k, a), (l, b))| k == l && Same(a) == Same(b))
            }
            (a, b) => a == b,
        }
    }
}

impl Eq for Same<'_> {}

impl Hash for Same<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self.0).hash(state);
        match self.0 {
            Const::Null => {}
            Const::Bool(b) => b.hash(state),
            Const::Int(s) | Const::Str(s) => s.hash(state),
            Const::Float(x) => x.to_bits().hash(state),
            Const::Typed(l) => l.hash(state),
            Const::List(l) => l.iter().for_each(|c| Same(c).hash(state)),
            Const::Map(m) => m.iter().for_each(|(k, c)| {
                k.hash(state);
                Same(c).hash(state);
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meter::unlimited;
    use serde_json::json;
    use sparkles_core::Error;
    use sparkles_core::sparql::QueryOptions;
    use sparkles_core::sparql::output::OutputBudget;
    use std::collections::HashSet;

    fn of(v: J) -> Const {
        Const::from_json(&v, &mut unlimited()).unwrap()
    }

    #[test]
    fn json_values_become_the_terms_of_their_types() {
        let text = |v: J| of(v).literal().map(|l| Term::from(l).to_string());
        let int = "http://www.w3.org/2001/XMLSchema#integer";
        assert_eq!(text(json!("a")), Some("\"a\"".into()));
        assert_eq!(text(json!(3)), Some(format!("\"3\"^^<{int}>")));
        assert!(text(json!(3.5)).is_some_and(|t| t.ends_with("XMLSchema#double>")));
        assert_eq!(text(json!(null)), None);
        assert_eq!(text(json!([1, {"a": 1}])), None);
        assert!(text(json!([1, null])).is_some_and(|t| t.contains(" null]")));
        assert_eq!(of(json!({"a": 1})).get("b"), Some(Const::Null));
    }

    /// The estimate covers the text that is built, however deep the escapes nest.
    #[test]
    fn a_nested_list_is_weighed_with_its_escapes() {
        let mut nested = json!(["a\"b\\c\n\u{1}é", 1, 2.5, 1e300, true, null]);
        for depth in 0..8 {
            let c = of(nested.clone());
            let text = c.literal().unwrap();
            let length = text.value().len() as u64;
            let size = c.size(&mut unlimited()).unwrap();
            let total = size.text.total();
            assert!(total >= length, "{depth}");
            assert!(total <= 2 * length + 1024, "{depth}: {total} for {length}");
            assert!(size.weight() >= 3 * length, "{depth}");
            assert!(
                size.json.total() >= nested.to_string().len() as u64,
                "{depth}"
            );
            let term = Term::from(text);
            assert!(written(&term) >= term.to_string().len() as u64, "{depth}");
            nested = json!([nested]);
        }
        // each level doubles the text, so a hundred of them have no literal
        for _ in 0..100 {
            nested = json!([nested]);
        }
        assert_eq!(of(nested).weight(&mut unlimited()).unwrap(), u64::MAX);
    }

    /// A list that holds one list twice at every level has few parts and many elements.
    #[test]
    fn a_shared_list_is_measured_once() {
        let mut c = of(json!(["a"]));
        for _ in 0..200 {
            c = Const::List([c.clone(), c].into());
        }
        assert_eq!(c.weight(&mut unlimited()).unwrap(), u64::MAX);
        let mut m = of(json!({"a": 1}));
        for _ in 0..200 {
            m = Const::Map([("x".into(), m.clone()), ("y".into(), m)].into());
        }
        let size = m.size(&mut unlimited()).unwrap();
        assert!(size.map && size.weight() == u64::MAX);
        let mut deep = of(json!([1]));
        for _ in 0..MAX_LEVELS {
            deep = Const::List([deep].into());
        }
        assert!(matches!(
            deep.weight(&mut unlimited()),
            Err(CypherError::Query(d)) if d.detail == "NestingTooDeep"
        ));
    }

    #[test]
    fn measuring_stops_at_a_cancellation() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = QueryOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let store = sparkles_core::store::Store::in_memory(Default::default());
        let budget = OutputBudget::for_request(store.snapshot(), &opts).unwrap();
        let mut meter = Meter::new(&budget).unwrap();
        let c = of(json!(vec![1; 5000]));
        c.weight(&mut meter).unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            c.weight(&mut meter),
            Err(CypherError::Engine(Error::Cancelled))
        ));
    }

    #[test]
    fn a_parameter_is_admitted_before_it_is_copied() {
        let store = sparkles_core::store::Store::in_memory(Default::default());
        let options = QueryOptions {
            max_memory_bytes: Some(64 << 10),
            ..Default::default()
        };
        let budget = OutputBudget::for_request(store.snapshot(), &options).unwrap();
        let mut meter = Meter::new(&budget).unwrap();
        let refused = Const::from_json(&json!(vec![0; 10_000]), &mut meter);
        assert!(matches!(
            refused,
            Err(CypherError::Engine(Error::BudgetExceeded(_)))
        ));
        drop(meter);
        assert_eq!(budget.live_bytes(), 0);
    }

    #[test]
    fn equal_rows_share_a_key() {
        let rows = [
            of(json!({"a": [1, 2.5]})),
            of(json!({"a": [1, 2.5]})),
            of(json!({"a": [1, 2]})),
            of(json!({"a": ["1", 2.5]})),
        ];
        let distinct: HashSet<Same<'_>> = rows.iter().map(Same).collect();
        assert_eq!(distinct.len(), 3);
    }
}

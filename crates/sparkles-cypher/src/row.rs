//! The typed rows of a cursor (spec F01 §6.3 and §7.2). A value is complete before any
//! format sees it: a node has its labels and properties, and a relationship its type,
//! its ends and its properties. A protocol other than HTTP maps [`Value`] to its own
//! types, and the formats of [`output`](crate::output) are two such mappings.

use crate::error::{CypherError, Result};
use crate::meter::Meter;
use crate::names::RDF_REIFIES;
use crate::value::{MAX_LEVELS, Seen, Size, bounded, long, shared, too_deep};
use oxrdf::vocab::rdf;
use oxrdf::{Literal, NamedNode, Term, TermRef};
use serde::ser::{Error as _, SerializeMap};
use serde::{Serialize, Serializer};
use serde_json::value::RawValue;
use sparkles_core::sparql::cypher::list_literal;
use sparkles_core::sparql::depth::with_headroom;
use std::borrow::Cow;
use std::io;
use std::sync::Arc;

/// The entries of a map in the order they are written.
pub type Entries = Arc<[(Arc<str>, Value)]>;

/// One value of a row. A copy shares its contents.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Value {
    Null,
    /// a scalar with its RDF datatype and language. [`Scalar::of`] reads it as a boolean,
    /// a number or a string.
    Literal(Arc<Literal>),
    Node(Arc<Node>),
    Relationship(Arc<Relationship>),
    Path(Arc<Path>),
    List(Arc<[Value]>),
    Map(Entries),
    /// a triple term that is no relationship
    Triple(Arc<Term>),
}

/// The labels and properties of a node or a relationship.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Entity {
    pub labels: Arc<[Value]>,
    pub keys: Arc<[Value]>,
    pub properties: Entries,
}

/// A node: an IRI or a blank node with its labels and properties.
#[derive(Debug, PartialEq)]
pub struct Node {
    pub(crate) term: Term,
    pub(crate) entity: Arc<Entity>,
}

impl Node {
    /// The IRI or blank node.
    pub fn term(&self) -> &Term {
        &self.term
    }

    /// The identifier that `elementId()` returns (spec F01 §5.4).
    pub fn element_id(&self) -> String {
        element_id(&self.term)
    }

    /// The labels in the order of their names. A cursor of [`open_terms`] reads none.
    ///
    /// [`open_terms`]: crate::Prepared::open_terms
    pub fn labels(&self) -> impl ExactSizeIterator<Item = &str> {
        self.entity.labels.iter().map(text_of)
    }

    /// The properties in the order of their names. One with several values is a list.
    pub fn properties(&self) -> &[(Arc<str>, Value)] {
        &self.entity.properties
    }
}

/// A relationship with its type, its two nodes and its properties.
#[derive(Debug, PartialEq)]
pub struct Relationship {
    pub(crate) term: Term,
    pub(crate) start: Term,
    pub(crate) end: Term,
    pub(crate) kind: Arc<str>,
    pub(crate) entity: Arc<Entity>,
}

impl Relationship {
    /// The triple term that identifies the relationship (spec F01 §2.4).
    pub fn term(&self) -> &Term {
        &self.term
    }

    pub fn element_id(&self) -> String {
        element_id(&self.term)
    }

    /// The name of its type.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    pub fn start(&self) -> &Term {
        &self.start
    }

    pub fn end(&self) -> &Term {
        &self.end
    }

    pub fn start_element_id(&self) -> String {
        element_id(&self.start)
    }

    pub fn end_element_id(&self) -> String {
        element_id(&self.end)
    }

    pub fn properties(&self) -> &[(Arc<str>, Value)] {
        &self.entity.properties
    }
}

/// A path: its nodes and relationships in turn, a node first and last.
#[derive(Debug, PartialEq)]
pub struct Path {
    pub(crate) elements: Arc<[Value]>,
}

impl Path {
    pub fn elements(&self) -> &[Value] {
        &self.elements
    }

    /// The nodes in the order of the walk.
    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.elements.iter().filter_map(|v| match v {
            Value::Node(n) => Some(&**n),
            _ => None,
        })
    }

    /// The relationships in the order of the walk, each in its stored direction.
    pub fn relationships(&self) -> impl Iterator<Item = &Relationship> {
        self.elements.iter().filter_map(|v| match v {
            Value::Relationship(r) => Some(&**r),
            _ => None,
        })
    }
}

/// Consecutive rows of the answer. Their memory counts against the request until the
/// batch drops, so a value copied out of it must not outlive it uncounted.
pub struct Batch {
    // before the account that pays for them
    pub(crate) rows: Vec<Vec<Value>>,
    pub(crate) _held: Meter,
}

impl Batch {
    /// The rows, each with one value for each field.
    pub fn rows(&self) -> &[Vec<Value>] {
        &self.rows
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

fn text_of(v: &Value) -> &str {
    match v {
        Value::Literal(l) => l.value(),
        _ => "",
    }
}

/// The identifier of a node or relationship (spec F01 §5.4).
pub(crate) fn element_id(t: &Term) -> String {
    match t {
        Term::NamedNode(n) => n.as_str().to_string(),
        t => t.to_string(),
    }
}

/// The parts of a relationship's identity term: its reifier, start, type and end.
pub(crate) fn relationship(t: &Term) -> Option<(Option<Term>, Term, &NamedNode, &Term)> {
    let Term::Triple(t) = t else { return None };
    if t.predicate.as_str() != RDF_REIFIES {
        return Some((None, t.subject.clone().into(), &t.predicate, &t.object));
    }
    let Term::Triple(inner) = &t.object else {
        return None;
    };
    Some((
        Some(t.subject.clone().into()),
        inner.subject.clone().into(),
        &inner.predicate,
        &inner.object,
    ))
}

// ----------------------------------------------------------------- RDF terms ------

/// The RDF term of a value in a SPARQL format, borrowed where the value has it.
pub(crate) enum Cell<'a> {
    Ref(TermRef<'a>),
    Own(Term),
}

impl Cell<'_> {
    pub fn as_ref(&self) -> TermRef<'_> {
        match self {
            Cell::Ref(t) => *t,
            Cell::Own(t) => t.as_ref(),
        }
    }
}

/// The exact term of a value: a list or a path is a `spk:list` literal and a map an
/// `rdf:JSON` literal. What it builds is admitted to `scratch`.
///
/// Each level of a nested list escapes the levels below it, so its text can double. The
/// whole value is measured before any of it is written, and one that is too large is
/// refused without a memory limit too.
pub(crate) fn cell<'v>(v: &'v Value, scratch: &mut Meter) -> Result<Option<Cell<'v>>> {
    admit(v, Form::Term, &mut Seen::default(), scratch)?;
    write(v, scratch)
}

/// How a value is written, which decides what its text takes.
#[derive(Clone, Copy)]
pub(crate) enum Form {
    /// Cypher JSON, which writes a nested list without escapes
    Json,
    /// an RDF term
    Term,
}

impl Form {
    fn bounded(self, size: &Size) -> Result<()> {
        bounded(match self {
            Form::Json => size.json(),
            Form::Term => size.weight(),
        })?;
        Ok(())
    }
}

/// Refuse a list, path or map that is too large or too deep to write. A part that the
/// value holds in several places is measured once and counted in each, and the walk ends
/// where the bound is passed or the request stops. The values that `seen` knows must
/// outlive it.
pub(crate) fn admit(v: &Value, form: Form, seen: &mut Seen, meter: &mut Meter) -> Result<()> {
    if matches!(v, Value::List(_) | Value::Path(_) | Value::Map(_)) {
        measure(v, form, 0, seen, meter)?;
    }
    Ok(())
}

fn measure(v: &Value, form: Form, level: u32, seen: &mut Seen, meter: &mut Meter) -> Result<Size> {
    meter.tick()?;
    let address = match v {
        Value::List(l) => shared(l),
        Value::Map(m) => shared(m),
        Value::Path(p) if Arc::strong_count(p) > 1 => Some(Arc::as_ptr(p).addr()),
        Value::Path(p) => shared(&p.elements),
        Value::Literal(l) if long(l.value()) && Arc::strong_count(l) > 1 => {
            Some(Arc::as_ptr(l).addr())
        }
        _ => None,
    };
    if let Some(size) = seen.get(address) {
        // a part of a map was measured as JSON, and can stand elsewhere as a term
        form.bounded(&size)?;
        return Ok(size);
    }
    let size = match v {
        Value::Null => Size::null(),
        Value::Literal(l) => literal_size(l),
        Value::Node(n) => {
            let mut labels = Size::list();
            for label in &*n.entity.labels {
                labels.push(measure(label, Form::Json, level, seen, meter)?);
            }
            let mut json = Size::object();
            json.entry("elementId", Size::term(&n.term, None));
            json.entry("labels", labels);
            json.entry("properties", properties(&n.entity, level, seen, meter)?);
            Size::term(&n.term, Some(json))
        }
        Value::Relationship(r) => {
            let mut json = Size::object();
            json.entry("elementId", Size::term(&r.term, None));
            json.entry("type", Size::text(&r.kind));
            json.entry("startNodeElementId", Size::term(&r.start, None));
            json.entry("endNodeElementId", Size::term(&r.end, None));
            json.entry("properties", properties(&r.entity, level, seen, meter)?);
            Size::term(&r.term, Some(json))
        }
        Value::Triple(t) => Size::term(t, None),
        // a nested value can take more stack than the thread that reads the answer has
        Value::List(l) => with_headroom(|| elements(l, form, level, seen, meter))?,
        Value::Path(p) => with_headroom(|| elements(&p.elements, form, level, seen, meter))?,
        Value::Map(m) => {
            let size = with_headroom(|| entries(m, level, seen, meter))?;
            form.bounded(&size)?;
            size
        }
    };
    seen.put(address, size, meter)?;
    Ok(size)
}

/// The size of a literal. Its JSON can be longer than its lexical form, as the double
/// nearest to a value of single precision is, so a number is measured as it is written.
/// The digits of a long number are counted where they are, without a copy.
fn literal_size(l: &Literal) -> Size {
    let json = match Reading::of(l) {
        Reading::Digits(d) => Size::plain(d.len()),
        Reading::Scalar(Scalar::String(_)) => return Size::literal(l, None),
        // `NaN` and the infinities are strings
        Reading::Scalar(Scalar::Float(x)) if !x.is_finite() => Size::text("-Infinity"),
        Reading::Scalar(s) => {
            let mut out = Length(0);
            match serde_json::to_writer(&mut out, &s) {
                Ok(()) => Size::plain(out.0),
                // counting does not fail, and no number is longer
                Err(_) => Size::plain(352),
            }
        }
    };
    Size::literal(l, Some(json))
}

/// Counts the bytes of a text.
struct Length(usize);

impl io::Write for Length {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0 += b.len();
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn elements(
    items: &[Value],
    form: Form,
    level: u32,
    seen: &mut Seen,
    meter: &mut Meter,
) -> Result<Size> {
    if level >= MAX_LEVELS {
        return Err(too_deep());
    }
    let mut size = Size::list();
    for v in items {
        size.push(measure(v, form, level + 1, seen, meter)?);
        form.bounded(&size)?;
    }
    size.nested()
}

/// The size of a map, which is JSON in every format.
fn entries(
    items: &[(Arc<str>, Value)],
    level: u32,
    seen: &mut Seen,
    meter: &mut Meter,
) -> Result<Size> {
    if level >= MAX_LEVELS {
        return Err(too_deep());
    }
    let mut size = Size::object();
    for (k, v) in items {
        size.entry(k, measure(v, Form::Json, level + 1, seen, meter)?);
        Form::Json.bounded(&size)?;
    }
    size.nested()
}

/// The size of the property map of a node or relationship. Every value that shows the
/// subject shares it.
fn properties(
    entity: &Arc<Entity>,
    level: u32,
    seen: &mut Seen,
    meter: &mut Meter,
) -> Result<Size> {
    let map = &entity.properties;
    let address = (Arc::strong_count(entity) > 1 && !map.is_empty())
        .then(|| map.as_ptr().addr())
        .or_else(|| shared(map));
    if let Some(size) = seen.get(address) {
        return Ok(size);
    }
    // a node is no level of its own, and its properties hold no other value
    let size = entries(map, level.min(MAX_LEVELS - 2), seen, meter)?;
    seen.put(address, size, meter)?;
    Ok(size)
}

fn write<'v>(v: &'v Value, scratch: &mut Meter) -> Result<Option<Cell<'v>>> {
    Ok(Some(match v {
        Value::Null => return Ok(None),
        Value::Literal(l) => Cell::Ref((**l).as_ref().into()),
        Value::Node(n) => Cell::Ref(n.term.as_ref()),
        Value::Relationship(r) => Cell::Ref(r.term.as_ref()),
        Value::Triple(t) => Cell::Ref((**t).as_ref()),
        Value::List(l) => Cell::Own(with_headroom(|| list(l, scratch))?),
        Value::Path(p) => Cell::Own(with_headroom(|| list(&p.elements, scratch))?),
        Value::Map(_) => {
            let mut out = Text {
                bytes: Vec::new(),
                scratch,
                failure: None,
            };
            if let Err(e) = serde_json::to_writer(&mut out, v) {
                return Err(out
                    .failure
                    .take()
                    .unwrap_or_else(|| CypherError::Engine(io::Error::from(e).into())));
            }
            let text = String::from_utf8(out.bytes)
                .map_err(|e| CypherError::Engine(sparkles_core::Error::Invalid(e.to_string())))?;
            Cell::Own(Literal::new_typed_literal(text, rdf::JSON).into())
        }
    }))
}

fn list(items: &[Value], scratch: &mut Meter) -> Result<Term> {
    scratch.many(items.len(), size_of::<Option<Term>>())?;
    let mut terms = Vec::with_capacity(items.len());
    for v in items {
        let t = match write(v, scratch)? {
            None => None,
            Some(Cell::Own(t)) => Some(t),
            Some(Cell::Ref(t)) => {
                // the copy of a term is as long as the term
                scratch.add(match v {
                    Value::Literal(l) => text_bytes(l),
                    Value::Node(n) => bytes(&n.term),
                    Value::Relationship(r) => bytes(&r.term),
                    Value::Triple(t) => bytes(t),
                    _ => 0,
                })?;
                Some(t.into_owned())
            }
        };
        // the element's text with its escapes, in a buffer that grows by doubling
        let text = t.as_ref().map_or(4, crate::value::written);
        scratch.add(text.saturating_add(1).saturating_mul(3))?;
        terms.push(t);
    }
    Ok(list_literal(terms.iter().map(Option::as_ref)).into())
}

/// The bytes of a term outside of its slot. A term too large to count is refused.
pub(crate) fn bytes(t: &Term) -> u64 {
    sparkles_core::sparql::output::term_bytes(t).unwrap_or(u64::MAX)
}

/// The bytes of a literal with its allocation.
pub(crate) fn text_bytes(l: &Literal) -> u64 {
    (l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len) + 128) as u64
}

/// A text that is admitted as it grows.
struct Text<'m> {
    bytes: Vec<u8>,
    scratch: &'m mut Meter,
    failure: Option<CypherError>,
}

impl io::Write for Text<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let end = self.bytes.len() + b.len();
        if end > self.bytes.capacity() {
            let to = end.max(self.bytes.capacity().saturating_mul(2)).max(256);
            if let Err(e) = self.scratch.add(to as u64) {
                self.failure = Some(e);
                return Err(io::Error::other("the memory limit is reached"));
            }
            self.bytes.reserve_exact(to - self.bytes.len());
        }
        self.bytes.extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// --------------------------------------------------------------- Cypher JSON ------

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// The XSD datatypes whose literals are booleans or numbers.
const SCALARS: [&str; 17] = [
    "boolean",
    "double",
    "float",
    "decimal",
    "integer",
    "long",
    "int",
    "short",
    "byte",
    "nonNegativeInteger",
    "positiveInteger",
    "nonPositiveInteger",
    "negativeInteger",
    "unsignedLong",
    "unsignedInt",
    "unsignedShort",
    "unsignedByte",
];

/// What a literal is in a language without datatypes.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Scalar<'a> {
    Boolean(bool),
    Integer(i64),
    /// the digits of a decimal, or of an integer beyond 64 bits, as a JSON number
    Number(Cow<'a, str>),
    Float(f64),
    /// a string, and the lexical form of every other datatype and of an ill-typed literal
    String(&'a str),
}

impl<'a> Scalar<'a> {
    pub fn of(l: &'a Literal) -> Scalar<'a> {
        match Reading::of(l) {
            Reading::Scalar(s) => s,
            Reading::Digits(d) => Scalar::Number(d.text()),
        }
    }
}

/// A literal as it is read, before the digits of a long number are copied.
enum Reading<'a> {
    Scalar(Scalar<'a>),
    Digits(Digits<'a>),
}

impl<'a> Reading<'a> {
    fn of(l: &'a Literal) -> Reading<'a> {
        let text = l.value();
        let string = Reading::Scalar(Scalar::String(text));
        let dt = l.datatype();
        let Some(name) = dt.as_str().strip_prefix(XSD) else {
            return string;
        };
        // the other datatypes have no scalar, and an ill-typed literal has no value
        if !SCALARS.contains(&name) || !sparkles_core::xsd::is_valid(l) {
            return string;
        }
        let t = text.trim_matches([' ', '\t', '\n', '\r']);
        let float = |x: Option<f64>| x.map_or(Scalar::String(text), Scalar::Float);
        Reading::Scalar(match name {
            "boolean" => Scalar::Boolean(matches!(t, "true" | "1")),
            "double" => float(t.parse().ok()),
            // the value is the nearest of single precision, as SPARQL computes with it
            "float" => float(t.parse::<f32>().ok().map(f64::from)),
            _ => match t.parse::<i64>() {
                Ok(n) => Scalar::Integer(n),
                Err(_) => return Reading::Digits(Digits::of(t)),
            },
        })
    }
}

/// The digits of a valid decimal or integer as JSON writes them: without a plus sign or
/// leading zeros, and with a digit on each side of the point.
struct Digits<'a> {
    /// the text without a plus sign
    text: &'a str,
    /// the sign, the digits before the point, the point and the digits after it
    parts: [&'a str; 4],
}

impl<'a> Digits<'a> {
    fn of(t: &'a str) -> Digits<'a> {
        let text = t.strip_prefix('+').unwrap_or(t);
        let (sign, digits) = match text.strip_prefix('-') {
            Some(digits) => ("-", digits),
            None => ("", text),
        };
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        let whole = match whole.trim_start_matches('0') {
            "" => "0",
            whole => whole,
        };
        let point = if fraction.is_empty() { "" } else { "." };
        Digits {
            text,
            parts: [sign, whole, point, fraction],
        }
    }

    fn len(&self) -> usize {
        self.parts.iter().map(|p| p.len()).sum()
    }

    fn text(&self) -> Cow<'a, str> {
        if is_json_number(self.text) {
            Cow::Borrowed(self.text)
        } else {
            Cow::Owned(self.parts.concat())
        }
    }
}

/// Whether a text is a number of the JSON grammar.
fn is_json_number(s: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let s = s.strip_prefix('-').unwrap_or(s);
    let (whole, fraction) = match s.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (s, None),
    };
    digits(whole) && (whole.len() == 1 || !whole.starts_with('0')) && fraction.is_none_or(digits)
}

impl Serialize for Scalar<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Scalar::Boolean(b) => s.serialize_bool(*b),
            Scalar::Integer(n) => s.serialize_i64(*n),
            Scalar::Number(t) => RawValue::from_string(t.to_string())
                .map_err(S::Error::custom)?
                .serialize(s),
            Scalar::Float(x) if x.is_finite() => s.serialize_f64(*x),
            // JSON has no infinities and no NaN, so those are strings
            Scalar::Float(x) if x.is_nan() => s.serialize_str("NaN"),
            Scalar::Float(x) => s.serialize_str(if *x > 0.0 { "Infinity" } else { "-Infinity" }),
            Scalar::String(t) => s.serialize_str(t),
        }
    }
}

/// The value in the Cypher JSON format (spec F01 §7.2).
impl Serialize for Value {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Value::Null => s.serialize_unit(),
            Value::Literal(l) => Scalar::of(l).serialize(s),
            Value::Node(n) => n.serialize(s),
            Value::Relationship(r) => r.serialize(s),
            Value::Path(p) => with_headroom(|| s.collect_seq(p.elements())),
            Value::List(l) => with_headroom(|| s.collect_seq(&**l)),
            Value::Map(m) => with_headroom(|| Properties(m).serialize(s)),
            Value::Triple(t) => s.serialize_str(&t.to_string()),
        }
    }
}

struct Properties<'a>(&'a [(Arc<str>, Value)]);

impl Serialize for Properties<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_map(self.0.iter().map(|(k, v)| (&**k, v)))
    }
}

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(3))?;
        m.serialize_entry("elementId", &self.element_id())?;
        m.serialize_entry("labels", &*self.entity.labels)?;
        m.serialize_entry("properties", &Properties(self.properties()))?;
        m.end()
    }
}

impl Serialize for Relationship {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(5))?;
        m.serialize_entry("elementId", &self.element_id())?;
        m.serialize_entry("type", self.kind())?;
        m.serialize_entry("startNodeElementId", &self.start_element_id())?;
        m.serialize_entry("endNodeElementId", &self.end_element_id())?;
        m.serialize_entry("properties", &Properties(self.properties()))?;
        m.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meter::unlimited;
    use oxrdf::vocab::xsd;

    fn literal(l: Literal) -> Value {
        Value::Literal(Arc::new(l))
    }

    fn json(v: &Value) -> String {
        serde_json::to_string(v).unwrap()
    }

    #[test]
    fn literals_become_the_json_values_of_their_types() {
        let typed = |v: &str, t| json(&literal(Literal::new_typed_literal(v, t)));
        assert_eq!(typed("+07", xsd::INTEGER), "7");
        assert_eq!(
            typed("123456789012345678901234567890", xsd::INTEGER),
            "123456789012345678901234567890"
        );
        assert_eq!(typed("3.50", xsd::DECIMAL), "3.50");
        assert_eq!(typed(".5", xsd::DECIMAL), "0.5");
        assert_eq!(typed("INF", xsd::DOUBLE), "\"Infinity\"");
        assert_eq!(typed("-INF", xsd::FLOAT), "\"-Infinity\"");
        assert_eq!(typed("NaN", xsd::FLOAT), "\"NaN\"");
        // a float has single precision
        assert_eq!(typed("16777217", xsd::FLOAT), "16777216.0");
        assert_eq!(typed("16777217", xsd::DOUBLE), "16777217.0");
        assert_eq!(typed("0.1", xsd::FLOAT), f64::from(0.1f32).to_string());
        assert_eq!(typed(" 5 ", xsd::INTEGER), "5");
        assert_eq!(
            typed("0099999999999999999999", xsd::INTEGER),
            "99999999999999999999"
        );
        for (text, digits) in [
            ("-009223372036854775809", "-9223372036854775809"),
            ("+009223372036854775808", "9223372036854775808"),
            ("-9223372036854775809", "-9223372036854775809"),
            ("-007", "-7"),
            ("-000", "0"),
        ] {
            assert_eq!(typed(text, xsd::INTEGER), digits, "{text}");
        }
        for (text, digits) in [
            ("-007.50", "-7.50"),
            ("-.5", "-0.5"),
            ("5.", "5"),
            ("0099999999999999999999.25", "99999999999999999999.25"),
        ] {
            assert_eq!(typed(text, xsd::DECIMAL), digits, "{text}");
        }
        // an ill-typed literal is its text
        for (text, t) in [
            ("1.5", xsd::INTEGER),
            ("1e3", xsd::INTEGER),
            ("", xsd::INTEGER),
            ("123456789012345678901.5", xsd::INTEGER),
            ("1.5", xsd::LONG),
            ("300", xsd::BYTE),
            ("-1", xsd::NON_NEGATIVE_INTEGER),
            ("1e3", xsd::DECIMAL),
            ("inf", xsd::DOUBLE),
            ("nan", xsd::FLOAT),
        ] {
            assert_eq!(typed(text, t), format!("\"{text}\""), "{t}");
        }
        assert_eq!(typed("maybe", xsd::BOOLEAN), "\"maybe\"");
        assert_eq!(typed("2020-01-02", xsd::DATE), "\"2020-01-02\"");
        let tagged = Literal::new_language_tagged_literal("ACME", "en").unwrap();
        assert_eq!(json(&literal(tagged)), "\"ACME\"");
    }

    #[test]
    fn lists_and_maps_have_terms() {
        let mut scratch = unlimited();
        let one = literal(Literal::from(1));
        let node = Value::Node(Arc::new(Node {
            term: NamedNode::new_unchecked("urn:a").into(),
            entity: Arc::default(),
        }));
        let l = Value::List([node.clone(), Value::Null, one.clone()].into());
        let t = cell(&l, &mut scratch).unwrap().unwrap();
        let TermRef::Literal(t) = t.as_ref() else {
            panic!("a list is a literal");
        };
        assert_eq!(
            t.value(),
            "[<urn:a> null \"1\"^^<http://www.w3.org/2001/XMLSchema#integer>]"
        );
        let m = Value::Map([("a".into(), one), ("b".into(), node)].into());
        let t = cell(&m, &mut scratch).unwrap().unwrap();
        let TermRef::Literal(t) = t.as_ref() else {
            panic!("a map is a literal");
        };
        assert_eq!(t.datatype(), rdf::JSON);
        assert_eq!(
            t.value(),
            r#"{"a":1,"b":{"elementId":"urn:a","labels":[],"properties":{}}}"#
        );
        assert!(cell(&Value::Null, &mut scratch).unwrap().is_none());
    }

    fn admitted(v: &Value, form: Form) -> Result<()> {
        admit(v, form, &mut Seen::default(), &mut unlimited())
    }

    fn too_large(r: Result<()>) -> bool {
        matches!(
            r,
            Err(CypherError::Engine(sparkles_core::Error::BudgetExceeded(_)))
        )
    }

    /// A value that holds one part twice at every level has few parts, however often it
    /// shows them. A walk of every place would not end.
    #[test]
    fn a_shared_value_is_measured_once() {
        let doubled = |start: Value, times: u32| {
            (0..times).fold(start, |v, _| Value::List([v.clone(), v].into()))
        };
        let one = || Value::List([literal(Literal::from("x"))].into());
        for v in [
            doubled(one(), 200),
            (0..200).fold(one(), |v, _| {
                Value::Map([("a".into(), v.clone()), ("b".into(), v)].into())
            }),
            (0..200).fold(one(), |v, _| {
                Value::Path(Arc::new(Path {
                    elements: [v.clone(), v].into(),
                }))
            }),
        ] {
            assert!(too_large(admitted(&v, Form::Json)));
            assert!(too_large(admitted(&v, Form::Term)));
            assert!(too_large(cell(&v, &mut unlimited()).map(|_| ())));
        }
        // each part is within the bound in JSON, and the escapes of the term are not
        let part = doubled(one(), 28);
        admitted(&part, Form::Json).unwrap();
        assert!(too_large(admitted(&part, Form::Term)));
        let mixed = Value::List([part.clone(), Value::Null, part.clone(), part].into());
        assert!(too_large(admitted(&mixed, Form::Json)));
    }

    /// A number is counted as JSON writes it, which its lexical form can be shorter than.
    #[test]
    fn a_typed_literal_is_measured_as_it_is_written() {
        let size = |v: &Value| measure(v, Form::Json, 0, &mut Seen::default(), &mut unlimited());
        for (text, t) in [
            ("0.1", xsd::FLOAT),
            ("1e38", xsd::FLOAT),
            ("-1.1e-38", xsd::FLOAT),
            ("1", xsd::DOUBLE),
            ("1e300", xsd::DOUBLE),
            ("-2.2250738585072014e-308", xsd::DOUBLE),
            ("+007", xsd::INTEGER),
            ("-9223372036854775809", xsd::INTEGER),
            (".5", xsd::DECIMAL),
            ("1", xsd::BOOLEAN),
            ("0", xsd::BOOLEAN),
        ] {
            let v = literal(Literal::new_typed_literal(text, t));
            assert_eq!(size(&v).unwrap().json(), json(&v).len() as u64, "{text}");
        }
        for (text, t) in [
            ("INF", xsd::DOUBLE),
            ("-INF", xsd::FLOAT),
            ("NaN", xsd::FLOAT),
            ("maybe", xsd::BOOLEAN),
            ("a\"b\\c\n\u{1}", xsd::STRING),
        ] {
            let v = literal(Literal::new_typed_literal(text, t));
            assert!(size(&v).unwrap().json() >= json(&v).len() as u64, "{text}");
        }
        // a long number is counted from its slices, whether or not its text is normal
        let long = "7".repeat(1 << 20);
        for text in [
            format!(".{long}"),
            format!("-.{long}"),
            format!("+000{long}."),
            format!("-00{long}.{long}"),
            format!("0.{long}"),
            long,
        ] {
            let l = Literal::new_typed_literal(text, xsd::DECIMAL);
            let Reading::Digits(d) = Reading::of(&l) else {
                panic!("the number has no 64-bit value");
            };
            assert_eq!(d.len(), d.text().len());
            let v = literal(l.clone());
            assert_eq!(size(&v).unwrap().json(), json(&v).len() as u64);
        }
        // the lexical form alone would pass
        let tenth = literal(Literal::new_typed_literal("0.1", xsd::FLOAT));
        let list = (0..28).fold(Value::List([tenth].into()), |v, _| {
            Value::List([v.clone(), v].into())
        });
        assert!(too_large(admitted(&list, Form::Json)));
    }

    /// Nodes that show one subject share its properties.
    #[test]
    fn the_properties_of_a_repeated_node_count_in_each_place() {
        let entity = Arc::new(Entity {
            properties: [("text".into(), literal(Literal::from("x".repeat(1 << 20))))].into(),
            ..Entity::default()
        });
        let node = || {
            Value::Node(Arc::new(Node {
                term: NamedNode::new_unchecked("urn:a").into(),
                entity: entity.clone(),
            }))
        };
        let list = |n: usize| Value::List((0..n).map(|_| node()).collect());
        admitted(&list(100), Form::Json).unwrap();
        assert!(too_large(admitted(&list(5000), Form::Json)));
        // a term has no properties
        admitted(&list(5000), Form::Term).unwrap();
    }

    #[test]
    fn a_value_nests_to_the_limit() {
        let nested = |levels: u32| {
            (0..levels).fold(literal(Literal::from(1)), |v, _| Value::List([v].into()))
        };
        let deepest = nested(MAX_LEVELS);
        admitted(&deepest, Form::Json).unwrap();
        let levels = MAX_LEVELS as usize;
        let text = format!("{}1{}", "[".repeat(levels), "]".repeat(levels));
        assert_eq!(json(&deepest), text);
        // each level of the term escapes the levels below it, so it is refused unwritten
        assert!(too_large(cell(&deepest, &mut unlimited()).map(|_| ())));
        assert!(matches!(
            admitted(&nested(MAX_LEVELS + 1), Form::Json),
            Err(CypherError::Query(d)) if d.detail == "NestingTooDeep"
        ));
    }
}

//! The result formats (spec F01 §7.2): Cypher JSON, and the SPARQL formats with exact
//! terms. Both shape one row at a time as they write.

use crate::compile::{Entry, Shape};
use crate::error::{CypherError, Result};
use crate::names::Role;
use crate::run::{Answer, Explained, PAGE, element_id, list_terms, relationship, row_value};
use crate::value::Const;
use oxrdf::vocab::{rdf, xsd};
use oxrdf::{Literal, Term, Variable};
use parking_lot::Mutex;
use serde::ser::{Error as _, SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::Value as J;
use serde_json::value::RawValue;
use sparesults::{QueryResultsFormat, QueryResultsSerializer};
use sparkles_core::sparql::cypher::{LIST, list_literal};
use sparkles_core::sparql::depth;
use std::io::Write;

/// How an answer is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// the plain JSON of nodes, relationships, paths and values
    Json,
    /// SPARQL JSON results with the plan, the generated query and the notifications
    Sparkles,
    /// a SPARQL result format, whose cells are RDF terms
    Sparql(QueryResultsFormat),
}

impl Format {
    /// The formats of an `Accept` header, in order of preference. The first is the
    /// default.
    pub const OFFERS: [(&'static str, Format); 7] = [
        ("application/json", Format::Json),
        (
            "application/sparql-results+json",
            Format::Sparql(QueryResultsFormat::Json),
        ),
        ("application/x-sparkles+json", Format::Sparkles),
        (
            "application/sparql-results+xml",
            Format::Sparql(QueryResultsFormat::Xml),
        ),
        ("text/csv", Format::Sparql(QueryResultsFormat::Csv)),
        (
            "text/tab-separated-values",
            Format::Sparql(QueryResultsFormat::Tsv),
        ),
        ("application/xml", Format::Sparql(QueryResultsFormat::Xml)),
    ];

    /// The format of a media type or a short name: `json`, `srj`, `xml`, `csv`, `tsv` or
    /// `sparkles`.
    pub fn from_name(name: &str) -> Option<Format> {
        let base = name.split(';').next()?.trim().to_ascii_lowercase();
        if let Some((_, f)) = Format::OFFERS.iter().find(|(m, _)| *m == base) {
            return Some(*f);
        }
        Some(match base.as_str() {
            "json" => Format::Json,
            "sparkles" => Format::Sparkles,
            "srj" => Format::Sparql(QueryResultsFormat::Json),
            "srx" | "xml" => Format::Sparql(QueryResultsFormat::Xml),
            "csv" => Format::Sparql(QueryResultsFormat::Csv),
            "tsv" => Format::Sparql(QueryResultsFormat::Tsv),
            _ => return None,
        })
    }

    pub fn media_type(self) -> &'static str {
        match self {
            Format::Json => "application/json",
            Format::Sparkles => "application/x-sparkles+json",
            Format::Sparql(f) => f.media_type(),
        }
    }
}

fn io(e: std::io::Error) -> CypherError {
    CypherError::Engine(sparkles_core::Error::Io(e))
}

/// One value of a result row.
enum Value<'a> {
    Null,
    Term(Term),
    Text(String),
    Const(&'a Const),
    List(Vec<Value<'a>>),
    Map(Vec<(String, Value<'a>)>),
}

impl Answer {
    fn value<'a>(&'a self, s: &'a Shape, row: &[Option<Term>]) -> Result<Value<'a>> {
        let term = |t: Option<&Term>| t.map_or(Value::Null, |t| Value::Term(t.clone()));
        Ok(match s {
            Shape::Const(c) => Value::Const(c),
            Shape::Cell(v) => term(self.cell(row, v)),
            Shape::Late { subject, key, .. } => term(
                self.cell(row, subject)
                    .and_then(|t| self.late_value(key, t)),
            ),
            Shape::Row(v, rows) => {
                row_value(&rows.values, self.cell(row, v)).map_or(Value::Null, Value::Const)
            }
            Shape::Labels(v) => match self.cell(row, v) {
                None => Value::Null,
                Some(t) => Value::List(
                    self.entities
                        .get(t)
                        .into_iter()
                        .flat_map(|e| &e.labels)
                        .map(|l| Value::Text(l.clone()))
                        .collect(),
                ),
            },
            Shape::Keys { subject, owner } => match self.cell(row, owner) {
                None => Value::Null,
                Some(_) => Value::List(
                    self.cell(row, subject)
                        .and_then(|t| self.entities.get(t))
                        .into_iter()
                        .flat_map(|e| &e.props)
                        .map(|(k, _)| Value::Text(k.clone()))
                        .collect(),
                ),
            },
            Shape::Properties { subject, owner } => match self.cell(row, owner) {
                None => Value::Null,
                Some(_) => Value::Map(self.properties(self.cell(row, subject))),
            },
            Shape::Split(a, b) => match (self.cell_text(a, row), self.cell_text(b, row)) {
                (Some(text), Some(by)) => Value::List(if by.is_empty() {
                    text.chars().map(|c| Value::Text(c.to_string())).collect()
                } else {
                    text.split(by).map(|p| Value::Text(p.to_string())).collect()
                }),
                _ => Value::Null,
            },
            Shape::List(l) => Value::List(
                l.iter()
                    .map(|s| self.value(s, row))
                    .collect::<Result<Vec<_>>>()?,
            ),
            Shape::Map(guard, entries) => {
                if guard.as_ref().is_some_and(|g| self.cell(row, g).is_none()) {
                    return Ok(Value::Null);
                }
                let mut out: Vec<(String, Value<'a>)> = Vec::new();
                let mut put = |k: String, v: Value<'a>| match out.iter_mut().find(|(l, _)| *l == k)
                {
                    // a later entry replaces an earlier one of its name
                    Some((_, old)) => *old = v,
                    None => out.push((k, v)),
                };
                for e in entries {
                    match e {
                        Entry::Key(k, s) => put(k.clone(), self.value(s, row)?),
                        Entry::All(v) => {
                            for (k, v) in self.properties(self.cell(row, v)) {
                                put(k, v);
                            }
                        }
                    }
                }
                Value::Map(out)
            }
        })
    }

    fn cell_text<'r>(&self, s: &Shape, row: &'r [Option<Term>]) -> Option<&'r str> {
        match s {
            Shape::Cell(v) => match self.cell(row, v) {
                Some(Term::Literal(l)) => Some(l.value()),
                _ => None,
            },
            _ => None,
        }
    }

    /// The property map of a subject. A property with several values is a list of them.
    fn properties(&self, subject: Option<&Term>) -> Vec<(String, Value<'_>)> {
        subject
            .and_then(|t| self.entities.get(t))
            .into_iter()
            .flat_map(|e| &e.props)
            .map(|(k, values)| {
                let v = match values.as_slice() {
                    [one] => Value::Term(one.as_term().clone()),
                    many => Value::List(
                        many.iter()
                            .map(|t| Value::Term(t.as_term().clone()))
                            .collect(),
                    ),
                };
                (k.clone(), v)
            })
            .collect()
    }

    /// Call `f` with each row's values.
    fn each_row<'a>(&'a self, mut f: impl FnMut(Vec<Value<'a>>) -> Result<()>) -> Result<()> {
        let mut start = 0;
        while start < self.len() {
            let end = (start + PAGE).min(self.len());
            let rows = self.result.rows_range(start..end)?;
            for row in rows.iter() {
                let row = row.values();
                f(self
                    .shapes(row)
                    .iter()
                    .map(|s| self.value(s, row))
                    .collect::<Result<Vec<_>>>()?)?;
            }
            start = end;
        }
        Ok(())
    }

    /// The exact term of a value, for the SPARQL formats: a list is a `spk:list`
    /// literal and a map an `rdf:JSON` literal.
    fn term(&self, v: &Value<'_>) -> Result<Option<Term>> {
        let json = |v: &Value<'_>| -> Result<Term> {
            let text = serde_json::to_string(&Json { answer: self, v })
                .map_err(|e| CypherError::Engine(sparkles_core::Error::Invalid(e.to_string())))?;
            Ok(Literal::new_typed_literal(text, rdf::JSON).into())
        };
        Ok(match v {
            Value::Null | Value::Const(Const::Null) => None,
            Value::Term(t) => Some(t.clone()),
            Value::Text(s) => Some(Literal::new_simple_literal(s.as_str()).into()),
            Value::Const(c) => Some(match c.literal() {
                Some(l) => l.into(),
                None => json(v)?,
            }),
            Value::List(items) => {
                let terms = items
                    .iter()
                    .map(|v| self.term(v))
                    .collect::<Result<Vec<_>>>()?;
                Some(list_literal(terms.iter().map(Option::as_ref)).into())
            }
            Value::Map(_) => Some(json(v)?),
        })
    }

    /// Write the rows in a SPARQL result format.
    pub fn write_sparql<W: Write>(&self, out: W, format: QueryResultsFormat) -> Result<W> {
        let vars: Vec<Variable> = self
            .fields()
            .iter()
            .map(|f| Variable::new_unchecked(f.as_str()))
            .collect();
        let mut w = QueryResultsSerializer::from_format(format)
            .serialize_solutions_to_writer(out, vars.clone())
            .map_err(io)?;
        self.each_row(|row| {
            let terms = row
                .iter()
                .map(|v| self.term(v))
                .collect::<Result<Vec<_>>>()?;
            w.serialize(
                vars.iter()
                    .zip(&terms)
                    .filter_map(|(v, t)| t.as_ref().map(|t| (v, t))),
            )
            .map_err(io)
        })?;
        w.finish().map_err(io)
    }

    /// Write the answer in `format`. The JSON formats end with `meta`, and with `profile`
    /// the Cypher JSON has the plan too.
    pub fn write<W: Write>(&self, mut out: W, format: Format, meta: J, profile: bool) -> Result<W> {
        let doc = match format {
            Format::Sparql(f) => return self.write_sparql(out, f),
            Format::Json => self.json(meta, profile),
            Format::Sparkles => self.sparkles(meta),
        };
        // the plan is written by recursion
        let levels = self.result().plan().depth();
        depth::with_stack(levels, || serde_json::to_writer(&mut out, &doc))
            .map_err(|e| doc.failure().unwrap_or_else(|| io(e.into())))?;
        Ok(out)
    }

    /// The document of the Cypher JSON format. `profile` adds the plan with its counts.
    pub fn json(&self, meta: J, profile: bool) -> Document<'_> {
        Document {
            answer: self,
            meta,
            profile,
            sparql: false,
            failure: Mutex::new(None),
        }
    }

    /// The document of `application/x-sparkles+json`: SPARQL JSON results with the plan,
    /// the generated query and the notifications.
    pub fn sparkles(&self, meta: J) -> Document<'_> {
        Document {
            answer: self,
            meta,
            profile: true,
            sparql: true,
            failure: Mutex::new(None),
        }
    }
}

/// A response body that writes its rows as it is serialized.
pub struct Document<'a> {
    answer: &'a Answer,
    meta: J,
    profile: bool,
    sparql: bool,
    failure: Mutex<Option<CypherError>>,
}

impl Document<'_> {
    /// The engine's error behind a failed serialization, such as a cancellation.
    pub fn failure(&self) -> Option<CypherError> {
        self.failure.lock().take()
    }
}

impl Serialize for Document<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let a = self.answer;
        let mut m = s.serialize_map(None)?;
        if self.sparql {
            m.serialize_entry("head", &serde_json::json!({"vars": a.fields()}))?;
            m.serialize_entry("results", &Bindings(self))?;
        } else {
            m.serialize_entry("data", &Data(self))?;
        }
        m.serialize_entry("notifications", a.notifications())?;
        if self.profile {
            m.serialize_entry("sparql", &a.prepared().sparql())?;
            m.serialize_entry("algebra", &a.prepared().algebra())?;
            m.serialize_entry("plan", a.result().plan())?;
        }
        m.serialize_entry("meta", &self.meta)?;
        m.end()
    }
}

struct Data<'a>(&'a Document<'a>);

impl Serialize for Data<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(2))?;
        m.serialize_entry("fields", self.0.answer.fields())?;
        m.serialize_entry("values", &Rows(self.0))?;
        m.end()
    }
}

struct Rows<'a>(&'a Document<'a>);

impl Serialize for Rows<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let a = self.0.answer;
        let mut seq = s.serialize_seq(Some(a.len()))?;
        rows(self.0, |row| {
            let row: Vec<Json<'_>> = row.iter().map(|v| Json { answer: a, v }).collect();
            seq.serialize_element(&row)
        })?;
        seq.end()
    }
}

struct Bindings<'a>(&'a Document<'a>);

impl Serialize for Bindings<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        struct List<'a>(&'a Document<'a>);
        impl Serialize for List<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
                let a = self.0.answer;
                let mut seq = s.serialize_seq(Some(a.len()))?;
                rows(self.0, |row| {
                    let mut o = serde_json::Map::new();
                    for (f, v) in a.fields().iter().zip(row) {
                        if let Some(t) = a.term(v).map_err(S::Error::custom)? {
                            o.insert(f.clone(), sparkles_core::sparql::results::term_json(&t));
                        }
                    }
                    seq.serialize_element(&o)
                })?;
                seq.end()
            }
        }
        let mut m = s.serialize_map(Some(1))?;
        m.serialize_entry("bindings", &List(self.0))?;
        m.end()
    }
}

/// Write each row, and keep an engine error for the caller of the serializer.
fn rows<E: serde::ser::Error>(
    d: &Document<'_>,
    mut f: impl FnMut(&[Value<'_>]) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    let mut refused = None;
    let done = d.answer.each_row(|row| {
        f(&row).map_err(|e| {
            refused = Some(e);
            CypherError::Engine(sparkles_core::Error::Cancelled)
        })
    });
    match (done, refused) {
        (Ok(()), _) => Ok(()),
        // the serializer's own error, such as a full buffer
        (Err(_), Some(e)) => Err(e),
        (Err(e), None) => {
            let message = e.to_string();
            *d.failure.lock() = Some(e);
            Err(E::custom(message))
        }
    }
}

/// A value in the Cypher JSON format.
struct Json<'a> {
    answer: &'a Answer,
    v: &'a Value<'a>,
}

impl Serialize for Json<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self.v {
            Value::Null => s.serialize_unit(),
            Value::Text(t) => s.serialize_str(t),
            Value::Const(c) => constant(c, s),
            Value::Term(t) => JsonTerm {
                answer: self.answer,
                t,
            }
            .serialize(s),
            Value::List(l) => s.collect_seq(l.iter().map(|v| Json {
                answer: self.answer,
                v,
            })),
            Value::Map(m) => s.collect_map(m.iter().map(|(k, v)| {
                (
                    k,
                    Json {
                        answer: self.answer,
                        v,
                    },
                )
            })),
        }
    }
}

fn constant<S: Serializer>(c: &Const, s: S) -> std::result::Result<S::Ok, S::Error> {
    struct C<'a>(&'a Const);
    impl Serialize for C<'_> {
        fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
            constant(self.0, s)
        }
    }
    match c {
        Const::Null => s.serialize_unit(),
        Const::Bool(b) => s.serialize_bool(*b),
        Const::Int(n) => number(n, s),
        Const::Float(x) => float(*x, s),
        Const::Str(t) => s.serialize_str(t),
        Const::List(l) => s.collect_seq(l.iter().map(C)),
        Const::Map(m) => s.collect_map(m.iter().map(|(k, v)| (k, C(v)))),
    }
}

/// A term in the Cypher JSON format: a node, a relationship or a scalar.
struct JsonTerm<'a> {
    answer: &'a Answer,
    t: &'a Term,
}

impl Serialize for JsonTerm<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let a = self.answer;
        match self.t {
            Term::Literal(l) if l.datatype().as_str() == LIST => {
                let items = list_terms(l.value()).map_err(S::Error::custom)?;
                let mut seq = s.serialize_seq(Some(items.len()))?;
                for t in &items {
                    match t {
                        Some(t) => seq.serialize_element(&JsonTerm { answer: a, t })?,
                        None => seq.serialize_element(&())?,
                    }
                }
                seq.end()
            }
            Term::Literal(l) => scalar(l, s),
            Term::NamedNode(_) | Term::BlankNode(_) => {
                let mut m = s.serialize_map(Some(3))?;
                m.serialize_entry("elementId", &element_id(self.t))?;
                let labels: &[String] = a.entities.get(self.t).map_or(&[], |e| e.labels.as_slice());
                m.serialize_entry("labels", labels)?;
                m.serialize_entry("properties", &Properties(a, Some(self.t)))?;
                m.end()
            }
            Term::Triple(_) => {
                let Some((reifier, start, ty, end)) = relationship(self.t) else {
                    return s.serialize_str(&self.t.to_string());
                };
                let mut m = s.serialize_map(Some(5))?;
                m.serialize_entry("elementId", &element_id(self.t))?;
                m.serialize_entry("type", &a.names().show(Role::Type, ty))?;
                m.serialize_entry("startNodeElementId", &element_id(&start))?;
                m.serialize_entry("endNodeElementId", &element_id(end))?;
                m.serialize_entry("properties", &Properties(a, reifier.as_ref()))?;
                m.end()
            }
        }
    }
}

struct Properties<'a>(&'a Answer, Option<&'a Term>);

impl Serialize for Properties<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let props = self.0.properties(self.1);
        s.collect_map(props.iter().map(|(k, v)| (k, Json { answer: self.0, v })))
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

/// Digits of any length as a JSON number.
fn number<S: Serializer>(text: &str, s: S) -> std::result::Result<S::Ok, S::Error> {
    if let Ok(n) = text.parse::<i64>() {
        return s.serialize_i64(n);
    }
    let t = text.trim().trim_start_matches('+');
    if is_json_number(t) {
        return RawValue::from_string(t.to_string())
            .map_err(S::Error::custom)?
            .serialize(s);
    }
    s.serialize_str(text)
}

/// JSON has no infinities and no NaN, so those are strings.
fn float<S: Serializer>(x: f64, s: S) -> std::result::Result<S::Ok, S::Error> {
    if x.is_finite() {
        s.serialize_f64(x)
    } else if x.is_nan() {
        s.serialize_str("NaN")
    } else {
        s.serialize_str(if x > 0.0 { "Infinity" } else { "-Infinity" })
    }
}

fn scalar<S: Serializer>(l: &Literal, s: S) -> std::result::Result<S::Ok, S::Error> {
    let text = l.value();
    let dt = l.datatype();
    if dt == xsd::BOOLEAN {
        return match text {
            "true" | "1" => s.serialize_bool(true),
            "false" | "0" => s.serialize_bool(false),
            // an ill-typed literal is its lexical form
            _ => s.serialize_str(text),
        };
    }
    if dt == xsd::DOUBLE || dt == xsd::FLOAT {
        return match text.trim() {
            "INF" | "+INF" => float(f64::INFINITY, s),
            "-INF" => float(f64::NEG_INFINITY, s),
            t => match t.parse::<f64>() {
                Ok(x) => float(x, s),
                Err(_) => s.serialize_str(text),
            },
        };
    }
    let name = dt
        .as_str()
        .strip_prefix("http://www.w3.org/2001/XMLSchema#");
    match name {
        Some("decimal") if is_json_number(text) => number(text, s),
        Some("decimal") => match text.trim().parse::<f64>() {
            Ok(x) if x.is_finite() => float(x, s),
            _ => s.serialize_str(text),
        },
        Some(
            "integer" | "long" | "int" | "short" | "byte" | "nonNegativeInteger"
            | "positiveInteger" | "nonPositiveInteger" | "negativeInteger" | "unsignedLong"
            | "unsignedInt" | "unsignedShort" | "unsignedByte",
        ) => number(text, s),
        _ => s.serialize_str(text),
    }
}

impl Explained {
    /// Write the body of an `EXPLAIN` response.
    pub fn write<W: Write>(self, mut out: W) -> Result<W> {
        // writing and dropping a plan recurse
        depth::with_stack(self.plan.depth(), move || {
            serde_json::to_writer(&mut out, &self).map_err(|e| io(e.into()))?;
            drop(self);
            Ok(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(l: Literal) -> String {
        struct W(Literal);
        impl Serialize for W {
            fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
                scalar(&self.0, s)
            }
        }
        serde_json::to_string(&W(l)).unwrap()
    }

    #[test]
    fn literals_become_the_json_values_of_their_types() {
        let typed = |v: &str, t| text(Literal::new_typed_literal(v, t));
        assert_eq!(typed("+07", xsd::INTEGER), "7");
        assert_eq!(
            typed("123456789012345678901234567890", xsd::INTEGER),
            "123456789012345678901234567890"
        );
        assert_eq!(typed("3.50", xsd::DECIMAL), "3.50");
        assert_eq!(typed(".5", xsd::DECIMAL), "0.5");
        assert_eq!(typed("INF", xsd::DOUBLE), "\"Infinity\"");
        assert_eq!(typed("maybe", xsd::BOOLEAN), "\"maybe\"");
        assert_eq!(typed("2020-01-02", xsd::DATE), "\"2020-01-02\"");
        let tagged = Literal::new_language_tagged_literal("ACME", "en").unwrap();
        assert_eq!(text(tagged), "\"ACME\"");
    }
}

//! Values known before the query runs: literals, parameters, and the lists and maps that
//! are built from them (spec F01 §4.6 and §4.7).

use crate::error::Result;
use crate::meter::Meter;
use oxrdf::vocab::xsd;
use oxrdf::{Literal, Term};
use serde_json::Value as J;
use sparkles_core::sparql::cypher::{LIST, list_literal};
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
}

/// The bytes of a shared text besides its characters.
pub const TEXT: usize = 32;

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

/// The bytes of a term as an element of a list, at most.
pub(crate) fn written(t: &Term) -> u64 {
    match t {
        Term::Literal(l) => Tally::of(l.value())
            .quoted(l.datatype().as_str().len() + l.language().map_or(0, str::len) + 16)
            .total(),
        Term::Triple(t) => written(&t.object)
            .saturating_add(t.predicate.as_str().len() as u64)
            .saturating_add(match &t.subject {
                oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
            } as u64)
            .saturating_add(32),
        Term::NamedNode(n) => n.as_str().len() as u64 + 2,
        Term::BlankNode(b) => b.as_str().len() as u64 + 2,
    }
}

impl Const {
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

    /// The bytes that [`literal`](Const::literal) allocates for the constant, at most, or
    /// those of its parts for a map. Saturates for a list too deep to write.
    pub fn weight(&self) -> u64 {
        let own = match self {
            Const::Null | Const::Bool(_) | Const::Int(_) | Const::Float(_) => self.text().total(),
            Const::Str(s) => s.len() as u64,
            // the text doubles as it grows, beside the texts of its elements and the
            // vectors that hold their terms
            Const::List(_) => self.text().total().saturating_mul(4).saturating_add(
                self.elements()
                    .saturating_mul(3 * size_of::<Option<Term>>() as u64),
            ),
            Const::Map(m) => m
                .iter()
                .map(|(k, v)| v.weight().saturating_add(k.len() as u64))
                .fold(0, u64::saturating_add),
        };
        // the term and its allocations
        own.saturating_add(96)
    }

    /// The text of the constant's literal, whose length is exact except for numbers.
    fn text(&self) -> Tally {
        match self {
            Const::Null => Tally::plain(4),
            Const::Bool(_) => Tally::plain(5),
            Const::Int(s) => Tally::plain(s.len()),
            // a double is written without an exponent
            Const::Float(x) if *x == 0.0 || (1e-5..1e16).contains(&x.abs()) => Tally::plain(32),
            Const::Float(_) => Tally::plain(352),
            Const::Str(s) => Tally::of(s),
            Const::List(l) => l.iter().fold(Tally::plain(2), |sum, c| {
                let term = match c {
                    Const::Null => c.text(),
                    Const::Str(_) => c.text().quoted(0),
                    Const::List(_) => c.text().quoted(LIST.len() + 4),
                    // the longest datatype is `xsd:integer`
                    _ => c.text().quoted(48),
                };
                sum.and(term).and(Tally::plain(1))
            }),
            // a map has no literal
            Const::Map(_) => Tally::default(),
        }
    }

    /// The elements of a list at every depth.
    fn elements(&self) -> u64 {
        match self {
            Const::List(l) => l
                .iter()
                .map(Const::elements)
                .fold(l.len() as u64, u64::saturating_add),
            _ => 0,
        }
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

    /// Whether the value is or holds a map, which has no term.
    pub fn has_map(&self) -> bool {
        match self {
            Const::Map(_) => true,
            Const::List(l) => l.iter().any(Const::has_map),
            _ => false,
        }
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
    use crate::error::CypherError;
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
            assert!(c.text().total() >= length, "{depth}");
            assert!(
                c.text().total() <= 2 * length + 1024,
                "{depth}: {} for {length}",
                c.text().total()
            );
            assert!(c.weight() >= 3 * length, "{depth}");
            let term = Term::from(text);
            assert!(written(&term) >= term.to_string().len() as u64, "{depth}");
            nested = json!([nested]);
        }
        // each level doubles the text, so a hundred of them have no literal
        for _ in 0..100 {
            nested = json!([nested]);
        }
        assert_eq!(of(nested).weight(), u64::MAX);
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

//! Values known before the query runs: literals, parameters, and the lists and maps that
//! are built from them (spec F01 §4.6 and §4.7).

use oxrdf::vocab::xsd;
use oxrdf::{Literal, Term};
use serde_json::Value as J;
use sparkles_core::sparql::cypher::list_literal;

#[derive(Clone, Debug, PartialEq)]
pub enum Const {
    Null,
    Bool(bool),
    /// decimal digits with an optional sign
    Int(String),
    Float(f64),
    Str(String),
    List(Vec<Const>),
    Map(Vec<(String, Const)>),
}

impl Const {
    pub fn from_json(v: &J) -> Const {
        match v {
            J::Null => Const::Null,
            J::Bool(b) => Const::Bool(*b),
            J::Number(n) if n.is_f64() => Const::Float(n.as_f64().unwrap_or(f64::NAN)),
            J::Number(n) => Const::Int(n.to_string()),
            J::String(s) => Const::Str(s.clone()),
            J::Array(a) => Const::List(a.iter().map(Const::from_json).collect()),
            J::Object(o) => Const::Map(
                o.iter()
                    .map(|(k, v)| (k.clone(), Const::from_json(v)))
                    .collect(),
            ),
        }
    }

    /// The literal of a scalar or a list, or `None` for null, a map, and a list that
    /// holds a map.
    pub fn literal(&self) -> Option<Literal> {
        Some(match self {
            Const::Null | Const::Map(_) => return None,
            Const::Bool(b) => Literal::from(*b),
            Const::Int(n) => Literal::new_typed_literal(n.as_str(), xsd::INTEGER),
            Const::Float(x) => Literal::from(*x),
            Const::Str(s) => Literal::new_simple_literal(s.as_str()),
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
                    .find(|(k, _)| k == key)
                    .map_or(Const::Null, |(_, v)| v.clone()),
            ),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_values_become_the_terms_of_their_types() {
        let text = |v: J| {
            Const::from_json(&v)
                .literal()
                .map(|l| Term::from(l).to_string())
        };
        let int = "http://www.w3.org/2001/XMLSchema#integer";
        assert_eq!(text(json!("a")), Some("\"a\"".into()));
        assert_eq!(text(json!(3)), Some(format!("\"3\"^^<{int}>")));
        assert!(text(json!(3.5)).is_some_and(|t| t.ends_with("XMLSchema#double>")));
        assert_eq!(text(json!(null)), None);
        assert_eq!(text(json!([1, {"a": 1}])), None);
        assert!(text(json!([1, null])).is_some_and(|t| t.contains(" null]")));
        assert_eq!(
            Const::from_json(&json!({"a": 1})).get("b"),
            Some(Const::Null)
        );
    }
}

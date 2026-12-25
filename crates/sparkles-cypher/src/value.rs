//! Values known before the query runs: literals, parameters, and the lists and maps that
//! are built from them (spec F01 §4.6 and §4.7).

use crate::error::Result;
use crate::meter::Meter;
use oxrdf::vocab::xsd;
use oxrdf::{Literal, Term};
use serde_json::Value as J;
use sparkles_core::sparql::cypher::list_literal;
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

    /// The bytes of the constant as a term of the algebra or a value of a row, at least.
    pub fn weight(&self) -> u64 {
        let own = match self {
            Const::Null | Const::Bool(_) | Const::Float(_) => 0,
            Const::Int(s) | Const::Str(s) => s.len() as u64,
            Const::List(l) => l.iter().map(Const::weight).sum(),
            Const::Map(m) => m.iter().map(|(k, v)| k.len() as u64 + v.weight()).sum(),
        };
        // a term with its datatype, and the syntax around it in a list
        own + 96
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

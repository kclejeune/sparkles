//! Cypher values as PackStream (spec F29 §3.2 to §3.4).

use oxrdf::vocab::xsd;
use oxrdf::{Literal, NamedNode, Term};
use sha2::{Digest, Sha256};
use sparkles_bolt::Value;
use sparkles_bolt::packstream::{self as pack, MAX_LENGTH, Sink};
use sparkles_bolt::temporal::{self, Sent};
use sparkles_cypher::{Node, Parameter, Path, Relationship, Scalar, Value as Cypher};
use std::collections::HashMap;
use std::sync::Arc;

const NODE: u8 = 0x4E;
const RELATIONSHIP: u8 = 0x52;
const UNBOUND_RELATIONSHIP: u8 = 0x72;
const PATH: u8 = 0x50;

/// The legacy integer id of an entity: the first 53 bits of the digest of its element
/// id, which JavaScript numbers hold exactly.
fn legacy_id(element_id: &str) -> i64 {
    let digest = Sha256::digest(element_id.as_bytes());
    let mut first = [0; 8];
    first.copy_from_slice(&digest[..8]);
    (u64::from_be_bytes(first) >> 11) as i64
}

/// Write a value. `inexact` is set when a part of it has no exact Bolt form and goes as
/// its lexical form.
pub(super) fn write(out: &mut dyn Sink, v: &Cypher, inexact: &mut bool) {
    match v {
        Cypher::Null => pack::null(out),
        Cypher::Literal(l) => literal(out, l, inexact),
        Cypher::Node(n) => node(out, n, inexact),
        Cypher::Relationship(r) => relationship(out, r, inexact),
        Cypher::Path(p) => path(out, p, inexact),
        Cypher::List(items) => {
            pack::list(out, items.len());
            for v in &**items {
                write(out, v, inexact);
            }
        }
        Cypher::Map(entries) => properties(out, entries, inexact),
        Cypher::Triple(t) => pack::string(out, &t.to_string()),
        // the type can grow, and nothing it has now comes here
        _ => pack::null(out),
    }
}

fn literal(out: &mut dyn Sink, l: &Literal, inexact: &mut bool) {
    let text = l.value();
    if let Some(sent) = temporal::literal(l.datatype().as_str(), text) {
        match sent {
            Sent::Value(s) => Value::Structure(s).encode(out),
            Sent::Inexact => {
                *inexact = true;
                pack::string(out, text);
            }
            Sent::IllTyped => pack::string(out, text),
        }
        return;
    }
    let decimal = l.datatype() == xsd::DECIMAL;
    match Scalar::of(l) {
        Scalar::Boolean(b) => pack::boolean(out, b),
        Scalar::Integer(n) if decimal => pack::float(out, n as f64),
        Scalar::Integer(n) => pack::integer(out, n),
        Scalar::Number(digits) if decimal => match digits.parse() {
            Ok(x) => pack::float(out, x),
            Err(_) => pack::string(out, text),
        },
        Scalar::Float(x) => pack::float(out, x),
        Scalar::String(s) => pack::string(out, s),
        // an integer beyond 64 bits
        _ => {
            *inexact = true;
            pack::string(out, text);
        }
    }
}

fn properties(out: &mut dyn Sink, entries: &[(Arc<str>, Cypher)], inexact: &mut bool) {
    pack::dictionary(out, entries.len());
    for (k, v) in entries {
        pack::string(out, k);
        write(out, v, inexact);
    }
}

fn node(out: &mut dyn Sink, n: &Node, inexact: &mut bool) {
    let id = n.element_id();
    pack::structure(out, NODE, 4);
    pack::integer(out, legacy_id(&id));
    let labels = n.labels();
    pack::list(out, labels.len());
    for label in labels {
        pack::string(out, label);
    }
    properties(out, n.properties(), inexact);
    pack::string(out, &id);
}

fn relationship(out: &mut dyn Sink, r: &Relationship, inexact: &mut bool) {
    let ids = [r.element_id(), r.start_element_id(), r.end_element_id()];
    pack::structure(out, RELATIONSHIP, 8);
    for id in &ids {
        pack::integer(out, legacy_id(id));
    }
    pack::string(out, r.kind());
    properties(out, r.properties(), inexact);
    for id in &ids {
        pack::string(out, id);
    }
}

/// A path as its distinct nodes, its distinct relationships and the walk through them:
/// for each step the place of its relationship from 1, negative against its direction,
/// and the place of the node it reaches.
fn path(out: &mut dyn Sink, p: &Path, inexact: &mut bool) {
    fn place<'v, T>(
        list: &mut Vec<&'v T>,
        known: &mut HashMap<&'v Term, i64>,
        term: &'v Term,
        item: &'v T,
    ) -> i64 {
        *known.entry(term).or_insert_with(|| {
            list.push(item);
            list.len() as i64 - 1
        })
    }
    let (mut nodes, mut rels) = (Vec::new(), Vec::new());
    let (mut node_places, mut rel_places) = (HashMap::new(), HashMap::new());
    let mut steps = Vec::new();
    let mut at: Option<&Term> = None;
    for v in p.elements() {
        match v {
            Cypher::Node(n) => {
                let i = place(&mut nodes, &mut node_places, n.term(), &**n);
                if at.replace(n.term()).is_some() {
                    steps.push(i);
                }
            }
            Cypher::Relationship(r) => {
                let i = place(&mut rels, &mut rel_places, r.term(), &**r) + 1;
                steps.push(if at == Some(r.start()) { i } else { -i });
            }
            _ => {}
        }
    }
    pack::structure(out, PATH, 3);
    pack::list(out, nodes.len());
    for n in nodes {
        node(out, n, inexact);
    }
    pack::list(out, rels.len());
    for r in rels {
        let id = r.element_id();
        pack::structure(out, UNBOUND_RELATIONSHIP, 4);
        pack::integer(out, legacy_id(&id));
        pack::string(out, r.kind());
        properties(out, r.properties(), inexact);
        pack::string(out, &id);
    }
    pack::list(out, steps.len());
    for i in steps {
        pack::integer(out, i);
    }
}

/// Whether the texts of a row take at most `room` bytes, counted by the lexical forms.
/// A nested value can hold one part in many places, so its text can be far longer than
/// what it takes in memory, and a `RECORD` that has begun must end.
pub(super) fn fits(row: &[Cypher], mut room: u64) -> bool {
    row.iter().all(|v| measure(v, &mut room))
}

fn take(bytes: usize, room: &mut u64) -> bool {
    if bytes > MAX_LENGTH {
        return false;
    }
    match room.checked_sub(bytes as u64) {
        Some(left) => {
            *room = left;
            true
        }
        None => false,
    }
}

fn measure(v: &Cypher, room: &mut u64) -> bool {
    let entries = |list: &[(Arc<str>, Cypher)], room: &mut u64| {
        list.iter()
            .all(|(k, v)| take(k.len() + 1, room) && measure(v, room))
    };
    match v {
        Cypher::Literal(l) => take(l.value().len(), room),
        Cypher::Node(n) => take(1, room) && entries(n.properties(), room),
        Cypher::Relationship(r) => take(1, room) && entries(r.properties(), room),
        Cypher::Path(p) => p.elements().iter().all(|v| measure(v, room)),
        Cypher::List(items) => take(1, room) && items.iter().all(|v| measure(v, room)),
        Cypher::Map(m) => take(1, room) && entries(m, room),
        _ => take(1, room),
    }
}

/// A parameter from the client, or why its value is refused.
pub(super) fn parameter(v: Value) -> Result<Parameter, String> {
    Ok(match v {
        Value::Null => Parameter::Null,
        Value::Boolean(b) => Parameter::Boolean(b),
        Value::Integer(n) => Parameter::Integer(n),
        Value::Float(x) => Parameter::Float(x),
        Value::String(s) => Parameter::String(s),
        Value::List(items) => {
            Parameter::List(items.into_iter().map(parameter).collect::<Result<_, _>>()?)
        }
        Value::Dictionary(entries) => Parameter::Map(
            entries
                .into_iter()
                .map(|(k, v)| Ok((k, parameter(v)?)))
                .collect::<Result<_, String>>()?,
        ),
        Value::Structure(s) => match temporal::from_bolt(&s) {
            Some(Ok((kind, text))) => {
                let datatype = NamedNode::new_unchecked(kind.datatype());
                Parameter::Literal(Arc::new(Literal::new_typed_literal(text, datatype)))
            }
            Some(Err(why)) => return Err(why.into()),
            None => {
                return Err(match s.tag {
                    NODE | RELATIONSHIP | UNBOUND_RELATIONSHIP | PATH => {
                        "nodes, relationships and paths cannot be parameters. Pass an elementId() instead"
                            .into()
                    }
                    0x58 | 0x59 => "points cannot be parameters".into(),
                    tag => format!("structures of type {tag:02X} cannot be parameters"),
                });
            }
        },
        Value::Bytes(_) => return Err("byte arrays cannot be parameters".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles_bolt::packstream::{Structure, decode_message};

    fn sent(v: &Cypher) -> (Value, bool) {
        let mut out = vec![0xB1, 0x01];
        let mut inexact = false;
        write(&mut out, v, &mut inexact);
        let mut s = decode_message(&out, &mut |_| true).unwrap();
        (s.fields.remove(0), inexact)
    }

    fn typed(text: &str, datatype: &str) -> Cypher {
        let datatype =
            NamedNode::new_unchecked(format!("http://www.w3.org/2001/XMLSchema#{datatype}"));
        Cypher::Literal(Arc::new(Literal::new_typed_literal(text, datatype)))
    }

    /// The rows of the tables of §3.2 and §3.3 that hold literals.
    #[test]
    fn literals_have_their_bolt_types() {
        let ints = |tag, fields: &[i64]| {
            Value::Structure(Structure {
                tag,
                fields: fields.iter().copied().map(Value::Integer).collect(),
            })
        };
        for (text, datatype, want) in [
            ("true", "boolean", Value::Boolean(true)),
            ("7", "integer", Value::Integer(7)),
            ("7", "unsignedByte", Value::Integer(7)),
            ("2.5", "double", Value::Float(2.5)),
            ("INF", "double", Value::Float(f64::INFINITY)),
            ("0.1", "decimal", Value::Float(0.1)),
            ("3", "decimal", Value::Float(3.0)),
            ("x", "string", Value::string("x")),
            ("x", "integer", Value::string("x")),
            ("ff", "hexBinary", Value::string("ff")),
            ("1970-01-03", "date", ints(0x44, &[2])),
            ("01:00:00", "time", ints(0x74, &[3_600_000_000_000])),
            (
                "1970-01-01T01:00:00+01:00",
                "dateTime",
                ints(0x49, &[0, 0, 3600]),
            ),
            ("PT90000S", "duration", ints(0x45, &[0, 1, 3600, 0])),
        ] {
            assert_eq!(
                sent(&typed(text, datatype)),
                (want, false),
                "{text} {datatype}"
            );
        }
        for (text, datatype) in [
            ("9223372036854775808", "integer"),
            ("2024-01-01Z", "date"),
            ("00:00:00.0000000001", "time"),
        ] {
            assert_eq!(sent(&typed(text, datatype)), (Value::string(text), true));
        }
        let (nan, _) = sent(&typed("NaN", "double"));
        assert!(matches!(nan, Value::Float(x) if x.is_nan()));
    }

    #[test]
    fn a_shared_value_is_measured_in_each_place() {
        let mut v = typed(&"x".repeat(1000), "string");
        for _ in 0..40 {
            v = Cypher::List([v.clone(), v].into());
        }
        assert!(!fits(&[v], 1 << 20));
        let small = Cypher::List([typed("abc", "string"), Cypher::Null].into());
        assert!(fits(std::slice::from_ref(&small), 100) && !fits(&[small], 3));
    }

    #[test]
    fn a_legacy_id_is_exact_in_a_double() {
        for id in ["http://example.org/bob", "_:b0", ""] {
            let n = legacy_id(id);
            assert!((0..1 << 53).contains(&n) && n as f64 as i64 == n);
        }
        assert_eq!(legacy_id(""), (0xE3B0_C442_98FC_1C14_u64 >> 11) as i64);
    }

    #[test]
    fn values_without_an_rdf_form_are_no_parameters() {
        let structure = |tag, fields: &[i64]| {
            Value::Structure(Structure {
                tag,
                fields: fields.iter().copied().map(Value::Integer).collect(),
            })
        };
        for v in [
            Value::Bytes(vec![1]),
            structure(0x58, &[1, 2, 3]),
            structure(NODE, &[]),
            structure(0x01, &[]),
            structure(0x45, &[1, -1, 0, 0]),
            Value::List(vec![Value::Bytes(vec![])]),
        ] {
            assert!(parameter(v.clone()).is_err(), "{v:?}");
        }
        let Ok(Parameter::Literal(l)) = parameter(structure(0x45, &[1, 1, -3600, 0])) else {
            panic!("a duration is a parameter");
        };
        assert_eq!(l.value(), "P1MT23H");
    }
}

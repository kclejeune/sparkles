//! Keywords, and helpers over the JSON values that the algorithms share.

use super::options::on_stack;
use serde_json::{Map as JsonMap, Value};
use std::hash::{Hash, Hasher};

pub(super) type Map = JsonMap<String, Value>;

/// The keywords of JSON-LD 1.1 and of framing.
pub(super) fn is_keyword(s: &str) -> bool {
    matches!(
        s,
        "@base"
            | "@container"
            | "@context"
            | "@default"
            | "@direction"
            | "@embed"
            | "@explicit"
            | "@graph"
            | "@id"
            | "@import"
            | "@included"
            | "@index"
            | "@json"
            | "@language"
            | "@list"
            | "@nest"
            | "@none"
            | "@null"
            | "@omitDefault"
            | "@prefix"
            | "@preserve"
            | "@propagate"
            | "@protected"
            | "@requireAll"
            | "@reverse"
            | "@set"
            | "@type"
            | "@value"
            | "@version"
            | "@vocab"
    )
}

/// Whether `s` is `@` and then only ASCII letters, a form reserved for keywords.
pub(super) fn has_keyword_form(s: &str) -> bool {
    s.strip_prefix('@')
        .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphabetic()))
}

pub(super) fn is_blank(s: &str) -> bool {
    s.starts_with("_:")
}

/// Whether `s` starts with a scheme and holds no white space. The check is this loose
/// because processors keep malformed IRIs, and only the conversion to RDF drops them.
pub(super) fn has_scheme(s: &str) -> bool {
    let Some((scheme, rest)) = s.split_once(':') else {
        return false;
    };
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        && !rest.contains(char::is_whitespace)
}

/// Whether `s` is an IRI or a blank node identifier.
pub(super) fn is_iri_or_blank(s: &str) -> bool {
    is_blank(s) || has_scheme(s)
}

/// The entries of a map in code point order, whether or not the build of serde_json keeps
/// the insertion order.
pub(super) fn entries(map: &Map) -> Vec<(&String, &Value)> {
    let mut all: Vec<_> = map.iter().collect();
    if !all.is_sorted_by(|a, b| a.0 <= b.0) {
        all.sort_unstable_by(|a, b| a.0.cmp(b.0));
    }
    all
}

/// The items of an array, or the value itself as the only item.
pub(super) fn items(value: &Value) -> &[Value] {
    match value {
        Value::Array(a) => a,
        v => std::slice::from_ref(v),
    }
}

/// The items of an entry, none when it is missing.
pub(super) fn entry_items<'a>(map: &'a Map, key: &str) -> &'a [Value] {
    map.get(key).map_or(&[], items)
}

pub(super) fn into_items(value: Value) -> Vec<Value> {
    match value {
        Value::Array(a) => a,
        v => vec![v],
    }
}

pub(super) fn is_scalar(value: &Value) -> bool {
    matches!(value, Value::Bool(_) | Value::Number(_) | Value::String(_))
}

pub(super) fn has(value: &Value, key: &str) -> bool {
    value.as_object().is_some_and(|m| m.contains_key(key))
}

pub(super) fn is_empty_map(value: &Value) -> bool {
    value.as_object().is_some_and(Map::is_empty)
}

/// A map of one entry.
pub(super) fn single(key: impl Into<String>, value: Value) -> Map {
    let mut m = Map::new();
    m.insert(key.into(), value);
    m
}

/// A map with an `@graph` entry and besides it at most `@id` and `@index`.
pub(super) fn is_graph_object(value: &Value) -> bool {
    value.as_object().is_some_and(|m| {
        m.contains_key("@graph")
            && m.keys()
                .all(|k| matches!(k.as_str(), "@graph" | "@id" | "@index"))
    })
}

/// The specifications' "add value": append `value` to an entry, item by item for an
/// array. The entry becomes an array when it holds more than one value or `as_array`.
pub(super) fn add_value(map: &mut Map, key: &str, value: Value, as_array: bool) {
    match map.get_mut(key) {
        None => {
            let value = match value {
                Value::Array(a) if !as_array && a.len() == 1 => {
                    a.into_iter().next().unwrap_or(Value::Null)
                }
                v @ Value::Array(_) => v,
                v if as_array => Value::Array(vec![v]),
                v => v,
            };
            map.insert(key.to_string(), value);
        }
        Some(Value::Array(existing)) => existing.extend(into_items(value)),
        Some(existing) => {
            let new = into_items(value);
            if new.is_empty() && !as_array {
                return;
            }
            let mut all = vec![existing.take()];
            all.extend(new);
            *existing = Value::Array(all);
        }
    }
}

/// The map at `key`, which replaces an entry that is not a map.
pub(super) fn map_entry<'a>(map: &'a mut Map, key: &str) -> &'a mut Map {
    let entry = map
        .entry(key)
        .and_modify(|v| {
            if !v.is_object() {
                *v = Value::Object(Map::new());
            }
        })
        .or_insert_with(|| Value::Object(Map::new()));
    match entry {
        Value::Object(m) => m,
        _ => unreachable!("the entry was just made a map"),
    }
}

/// The entries that a node of a map has room for, and the memory of that node. Even a map
/// of one entry takes a whole node.
const MAP_NODE_ENTRIES: usize = 11;
const MAP_NODE: usize = MAP_NODE_ENTRIES * (size_of::<String>() + size_of::<Value>()) + 16;

/// What one more entry takes in a map whose nodes are half full.
pub(super) const MAP_ENTRY: usize = 2 * (size_of::<String>() + size_of::<Value>());

/// The memory of the nodes of a map, without what its names and values hold.
pub(super) fn map_size(entries: usize) -> usize {
    let nodes = match entries {
        0 => 0,
        1..=MAP_NODE_ENTRIES => 1,
        // the nodes of a larger map are half full at the least
        n => n.div_ceil(MAP_NODE_ENTRIES / 2),
    };
    nodes * MAP_NODE
}

/// The bytes of the names of a map.
pub(super) fn names_size(map: &Map) -> usize {
    map.keys().map(String::len).sum()
}

/// How many arrays and maps a value nests, with itself.
pub(super) fn containers(value: &Value) -> usize {
    match value {
        Value::Array(a) => 1 + on_stack(|| a.iter().map(containers).max().unwrap_or(0)),
        Value::Object(m) => 1 + on_stack(|| m.values().map(containers).max().unwrap_or(0)),
        _ => 0,
    }
}

/// An estimate of the memory of a value without the values in it.
pub(super) fn shallow_size(value: &Value) -> u64 {
    let own = match value {
        Value::String(s) => s.len(),
        Value::Object(m) => map_size(m.len()) + names_size(m),
        _ => 0,
    };
    (own + size_of::<Value>()) as u64
}

/// An estimate of the memory of a value and of all that it contains.
pub fn estimated_size(value: &Value) -> u64 {
    let inner: u64 = on_stack(|| match value {
        Value::Array(a) => a.iter().map(estimated_size).sum(),
        Value::Object(m) => m.values().map(estimated_size).sum(),
        _ => 0,
    });
    shallow_size(value).saturating_add(inner)
}

/// An estimate of the memory that parsing a JSON text takes, from the text alone.
pub(super) fn parsed_size(text: &str) -> u64 {
    let structure = text.bytes().map(|b| match b {
        // an array that grows can hold twice what it contains
        b'[' | b',' => 2 * size_of::<Value>() as u64,
        b'{' => (MAP_NODE + size_of::<Value>()) as u64,
        _ => 0,
    });
    (text.len() + size_of::<Value>()) as u64 + structure.sum::<u64>()
}

/// Hash a value so that equal values hash equally, whatever the order of map entries.
pub(super) fn hash_value(value: &Value, state: &mut impl Hasher) {
    match value {
        Value::Null => state.write_u8(0),
        Value::Bool(b) => {
            state.write_u8(1);
            b.hash(state);
        }
        Value::Number(n) => {
            state.write_u8(2);
            n.hash(state);
        }
        Value::String(s) => {
            state.write_u8(3);
            s.hash(state);
        }
        Value::Array(a) => {
            state.write_u8(4);
            state.write_usize(a.len());
            for v in a {
                hash_value(v, state);
            }
        }
        Value::Object(m) => {
            state.write_u8(5);
            state.write_usize(m.len());
            for (k, v) in entries(m) {
                k.hash(state);
                hash_value(v, state);
            }
        }
    }
}

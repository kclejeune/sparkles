//! The TCK's notation of results: scalars, lists, maps, nodes, relationships and paths.

use super::lex::{Cursor, Tok};
use serde_json::{Map, Value as J};
use std::collections::{BTreeMap, BTreeSet};

pub type Props = BTreeMap<String, V>;

#[derive(Clone, Debug, PartialEq)]
pub enum V {
    Null,
    Bool(bool),
    Int(i128),
    Float(f64),
    Str(String),
    List(Vec<V>),
    Map(Props),
    Node(BTreeSet<String>, Props),
    Rel(String, Props),
    /// the first node, then each relationship, whether it points on, and its other node
    Path(Box<V>, Vec<(V, bool, V)>),
}

impl V {
    pub fn to_json(&self) -> Result<J, String> {
        Ok(match self {
            V::Null => J::Null,
            V::Bool(b) => (*b).into(),
            V::Int(n) => i64::try_from(*n).map_err(|e| e.to_string())?.into(),
            V::Float(x) => (*x).into(),
            V::Str(s) => s.as_str().into(),
            V::List(l) => J::Array(l.iter().map(V::to_json).collect::<Result<_, _>>()?),
            V::Map(m) => J::Object(
                m.iter()
                    .map(|(k, v)| Ok((k.clone(), v.to_json()?)))
                    .collect::<Result<Map<_, _>, String>>()?,
            ),
            v => return Err(format!("{v:?} is not a parameter")),
        })
    }
}

pub fn parse(text: &str) -> Result<V, String> {
    let mut c = Cursor::new(text)?;
    let v = value(&mut c).map_err(|e| format!("{text}: {e}"))?;
    if c.done() {
        Ok(v)
    } else {
        Err(format!("{text}: more follows the value"))
    }
}

fn value(c: &mut Cursor) -> Result<V, String> {
    Ok(match c.peek() {
        Some(Tok::Punct('(')) => node(c)?,
        Some(Tok::Punct('<')) => path(c)?,
        Some(Tok::Punct('{')) => V::Map(map(c)?),
        Some(Tok::Punct('[')) => {
            c.need('[')?;
            if c.punct(':') {
                let ty = c.name()?;
                let props = props(c)?;
                c.need(']')?;
                return Ok(V::Rel(ty, props));
            }
            let mut out = Vec::new();
            while !c.punct(']') {
                if !out.is_empty() {
                    c.need(',')?;
                }
                out.push(value(c)?);
            }
            V::List(out)
        }
        Some(Tok::Punct('-')) => {
            c.need('-')?;
            match value(c)? {
                V::Int(n) => V::Int(-n),
                V::Float(x) => V::Float(-x),
                v => return Err(format!("- before {v:?}")),
            }
        }
        _ => match c.take() {
            Some(Tok::Int(n)) => V::Int(n),
            Some(Tok::Float(x)) => V::Float(x),
            Some(Tok::Str(s)) => V::Str(s),
            Some(Tok::Name(n)) => match n.as_str() {
                "null" => V::Null,
                "true" => V::Bool(true),
                "false" => V::Bool(false),
                "NaN" => V::Float(f64::NAN),
                "Inf" | "Infinity" => V::Float(f64::INFINITY),
                _ => return Err(format!("unknown value '{n}'")),
            },
            t => return Err(format!("a value expected, not {t:?}")),
        },
    })
}

fn map(c: &mut Cursor) -> Result<Props, String> {
    let mut out = Props::new();
    c.need('{')?;
    while !c.punct('}') {
        if !out.is_empty() {
            c.need(',')?;
        }
        let k = c.name()?;
        c.need(':')?;
        out.insert(k, value(c)?);
    }
    Ok(out)
}

fn props(c: &mut Cursor) -> Result<Props, String> {
    if c.at_punct('{') {
        map(c)
    } else {
        Ok(Props::new())
    }
}

fn node(c: &mut Cursor) -> Result<V, String> {
    c.need('(')?;
    let mut labels = BTreeSet::new();
    while c.punct(':') {
        labels.insert(c.name()?);
    }
    let props = props(c)?;
    c.need(')')?;
    Ok(V::Node(labels, props))
}

fn path(c: &mut Cursor) -> Result<V, String> {
    c.need('<')?;
    let first = node(c)?;
    let mut steps = Vec::new();
    while !c.punct('>') {
        let back = c.punct('<');
        c.need('-')?;
        let rel = value(c)?;
        c.need('-')?;
        if !back {
            c.need('>')?;
        }
        steps.push((rel, !back, node(c)?));
    }
    Ok(V::Path(Box::new(first), steps))
}

fn number(x: &J) -> Option<V> {
    let n = x.as_number()?;
    // digits past 64 bits keep their value in the text
    n.to_string()
        .parse::<i128>()
        .map(V::Int)
        .ok()
        .or_else(|| n.as_f64().map(V::Float))
}

fn same_number(a: &V, b: &V) -> bool {
    let float = |v: &V| match v {
        V::Int(n) => *n as f64,
        V::Float(x) => *x,
        _ => f64::NAN,
    };
    match (a, b) {
        (V::Int(a), V::Int(b)) => a == b,
        _ => {
            let (a, b) = (float(a), float(b));
            (a - b).abs() <= 1e-12 * a.abs().max(b.abs())
        }
    }
}

/// Whether two lists have the same elements in any order.
fn same_bag(want: &[V], got: &[&J], any_list_order: bool) -> bool {
    let mut left = got.to_vec();
    want.len() == got.len()
        && want.iter().all(|w| {
            left.iter()
                .position(|g| matches(w, g, any_list_order))
                .map(|i| left.swap_remove(i))
                .is_some()
        })
}

/// The properties of a node or relationship. A list is a set of values, since each is a
/// triple of its own, and one without elements leaves no triple.
fn same_props(want: &Props, got: &J) -> bool {
    let Some(got) = got.as_object() else {
        return false;
    };
    let mut seen = 0;
    want.iter().all(|(k, v)| match (v, got.get(k)) {
        (V::List(l), None) => l.is_empty(),
        (_, None) => false,
        (V::List(l), Some(g)) => {
            seen += 1;
            let mut set: Vec<V> = Vec::new();
            for v in l {
                if !set.contains(v) {
                    set.push(v.clone());
                }
            }
            let got: Vec<&J> = match g {
                J::Array(a) => a.iter().collect(),
                one => vec![one],
            };
            same_bag(&set, &got, true)
        }
        (v, Some(g)) => {
            seen += 1;
            matches(v, g, false)
        }
    }) && seen == got.len()
}

/// Whether the Cypher JSON value `got` is the expected value.
pub fn matches(want: &V, got: &J, any_list_order: bool) -> bool {
    match want {
        V::Null => got.is_null(),
        V::Bool(b) => got.as_bool() == Some(*b),
        V::Float(x) if x.is_nan() => got == "NaN",
        V::Float(x) if x.is_infinite() => got == if *x > 0.0 { "Infinity" } else { "-Infinity" },
        V::Int(_) | V::Float(_) => number(got).is_some_and(|g| same_number(want, &g)),
        V::Str(s) => got.as_str() == Some(s.as_str()),
        V::List(l) => got.as_array().is_some_and(|g| {
            if any_list_order {
                return same_bag(l, &g.iter().collect::<Vec<_>>(), true);
            }
            l.len() == g.len() && l.iter().zip(g).all(|(w, g)| matches(w, g, false))
        }),
        V::Map(m) => got.as_object().is_some_and(|g| {
            m.len() == g.len()
                && m.iter()
                    .all(|(k, v)| g.get(k).is_some_and(|g| matches(v, g, any_list_order)))
        }),
        V::Node(labels, props) => {
            let found: Option<BTreeSet<String>> = got["labels"].as_array().map(|l| {
                l.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            });
            found.as_ref() == Some(labels) && same_props(props, &got["properties"])
        }
        V::Rel(ty, props) => {
            got["type"].as_str() == Some(ty.as_str()) && same_props(props, &got["properties"])
        }
        V::Path(first, steps) => {
            let Some([start, rest @ ..]) = got.as_array().map(Vec::as_slice) else {
                return false;
            };
            if rest.len() != 2 * steps.len() || !matches(first, start, false) {
                return false;
            }
            let mut from = start;
            for ((rel, on, node), pair) in steps.iter().zip(rest.chunks(2)) {
                let (r, to) = (&pair[0], &pair[1]);
                let (s, e) = if *on { (from, to) } else { (to, from) };
                if !matches(rel, r, false)
                    || !matches(node, to, false)
                    || r["startNodeElementId"] != s["elementId"]
                    || r["endNodeElementId"] != e["elementId"]
                {
                    return false;
                }
                from = to;
            }
            true
        }
    }
}

//! The translator from the TCK's `CREATE` statements to RDF (spec F01 §12). It runs the
//! small part of Cypher that the setups use, and it exists for the tests alone.

use super::lex::{Cursor, Tok};
use super::value::{Props, V};
use std::collections::BTreeMap;
use std::fmt::Write;

pub const NAMESPACE: &str = "urn:tck:";

struct Node {
    labels: Vec<String>,
    props: Props,
}

struct Rel {
    ty: String,
    from: usize,
    to: usize,
    props: Props,
}

#[derive(Default)]
pub struct Graph {
    nodes: Vec<Node>,
    /// a deleted relationship is `None`
    rels: Vec<Option<Rel>>,
}

#[derive(Clone)]
enum Bound {
    Node(usize),
    Rel(usize),
    Value(V),
}

type Row = BTreeMap<String, Bound>;

enum Expr {
    Value(V),
    Var(String),
    Prop(String, String),
    List(Vec<Expr>),
    Map(Vec<(String, Expr)>),
    Range(Vec<Expr>),
    Add(Box<Expr>, Box<Expr>),
}

struct NodePattern {
    var: Option<String>,
    labels: Vec<String>,
    props: Vec<(String, Expr)>,
}

struct RelPattern {
    var: Option<String>,
    ty: Option<String>,
    props: Vec<(String, Expr)>,
    back: bool,
}

struct Pattern {
    start: NodePattern,
    chain: Vec<(RelPattern, NodePattern)>,
}

impl Graph {
    /// Run a setup statement.
    pub fn execute(&mut self, text: &str) -> Result<(), String> {
        let mut c = Cursor::new(text)?;
        let mut rows = vec![Row::new()];
        while !c.done() {
            if c.word("CREATE") {
                let patterns = patterns(&mut c)?;
                for row in &mut rows {
                    for p in &patterns {
                        self.create(row, p)?;
                    }
                }
            } else if c.word("MATCH") {
                for p in patterns(&mut c)? {
                    rows = rows
                        .iter()
                        .map(|r| self.find(r, &p))
                        .collect::<Result<Vec<_>, _>>()?
                        .concat();
                }
                if c.word("WHERE") {
                    if !c.word("NOT") {
                        return Err("a setup's WHERE is not supported".into());
                    }
                    let var = c.name()?;
                    c.need(':')?;
                    let label = c.name()?;
                    rows.retain(|r| {
                        !matches!(r.get(&var), Some(Bound::Node(n))
                            if self.nodes[*n].labels.contains(&label))
                    });
                }
            } else if c.word("UNWIND") {
                let list = expr(&mut c)?;
                if !c.word("AS") {
                    return Err("UNWIND without AS".into());
                }
                let name = c.name()?;
                let mut next = Vec::new();
                for row in rows {
                    let V::List(items) = self.eval(&row, &list)? else {
                        return Err("UNWIND of another value than a list".into());
                    };
                    for v in items {
                        let mut row = row.clone();
                        row.insert(name.clone(), Bound::Value(v));
                        next.push(row);
                    }
                }
                rows = next;
            } else if c.word("WITH") {
                if c.punct('*') {
                    continue;
                }
                let mut names = vec![c.name()?];
                while c.punct(',') {
                    names.push(c.name()?);
                }
                for row in &mut rows {
                    row.retain(|k, _| names.contains(k));
                }
            } else if c.word("DELETE") {
                let name = c.name()?;
                for row in &rows {
                    match row.get(&name) {
                        Some(Bound::Rel(r)) => self.rels[*r] = None,
                        _ => return Err("DELETE takes a relationship".into()),
                    }
                }
            } else {
                return Err(format!("no support for {:?}", c.peek()));
            }
        }
        Ok(())
    }

    fn props(&self, row: &Row, list: &[(String, Expr)]) -> Result<Props, String> {
        let mut out = Props::new();
        for (k, e) in list {
            let v = self.eval(row, e)?;
            if v != V::Null {
                out.insert(k.clone(), v);
            }
        }
        Ok(out)
    }

    fn eval(&self, row: &Row, e: &Expr) -> Result<V, String> {
        Ok(match e {
            Expr::Value(v) => v.clone(),
            Expr::Var(n) => match row.get(n) {
                Some(Bound::Value(v)) => v.clone(),
                _ => return Err(format!("'{n}' has no value")),
            },
            Expr::Prop(n, k) => match row.get(n) {
                Some(Bound::Node(i)) => self.nodes[*i].props.get(k).cloned().unwrap_or(V::Null),
                _ => return Err(format!("'{n}' is not a node")),
            },
            Expr::List(l) => V::List(
                l.iter()
                    .map(|e| self.eval(row, e))
                    .collect::<Result<_, _>>()?,
            ),
            Expr::Map(m) => V::Map(self.props(row, m)?),
            Expr::Range(l) => {
                let mut n = Vec::new();
                for e in l {
                    let V::Int(i) = self.eval(row, e)? else {
                        return Err("range() takes integers".into());
                    };
                    n.push(i);
                }
                let (from, to) = match n.as_slice() {
                    [a, b] | [a, b, 1] => (*a, *b),
                    _ => return Err("range() takes two bounds".into()),
                };
                V::List((from..=to).map(V::Int).collect())
            }
            Expr::Add(a, b) => match (self.eval(row, a)?, self.eval(row, b)?) {
                (V::Str(a), V::Str(b)) => V::Str(a + &b),
                (V::Int(a), V::Int(b)) => V::Int(a + b),
                (a, b) => return Err(format!("no support for {a:?} + {b:?}")),
            },
        })
    }

    fn create_node(&mut self, row: &mut Row, p: &NodePattern) -> Result<usize, String> {
        if let Some(v) = &p.var
            && let Some(b) = row.get(v)
        {
            return match b {
                Bound::Node(n) if p.labels.is_empty() && p.props.is_empty() => Ok(*n),
                _ => Err(format!("'{v}' is bound")),
            };
        }
        let props = self.props(row, &p.props)?;
        let n = self.nodes.len();
        self.nodes.push(Node {
            labels: p.labels.clone(),
            props,
        });
        if let Some(v) = &p.var {
            row.insert(v.clone(), Bound::Node(n));
        }
        Ok(n)
    }

    fn create(&mut self, row: &mut Row, p: &Pattern) -> Result<(), String> {
        let mut at = self.create_node(row, &p.start)?;
        for (r, n) in &p.chain {
            let next = self.create_node(row, n)?;
            let props = self.props(row, &r.props)?;
            let (from, to) = if r.back { (next, at) } else { (at, next) };
            if let Some(v) = &r.var {
                row.insert(v.clone(), Bound::Rel(self.rels.len()));
            }
            self.rels.push(Some(Rel {
                ty: r.ty.clone().ok_or("a relationship without a type")?,
                from,
                to,
                props,
            }));
            at = next;
        }
        Ok(())
    }

    /// The rows that extend `row` by a pattern of a node or of one directed relationship.
    fn find(&self, row: &Row, p: &Pattern) -> Result<Vec<Row>, String> {
        let plain = |n: &NodePattern| n.props.is_empty();
        if !plain(&p.start)
            || p.chain
                .iter()
                .any(|(r, n)| !plain(n) || !r.props.is_empty())
        {
            return Err("no support for a property in a setup's MATCH".into());
        }
        let bind = |row: &Row, n: &NodePattern, i: usize| {
            let labels = &self.nodes[i].labels;
            let bound = n.var.as_ref().and_then(|v| row.get(v));
            let fits = n.labels.iter().all(|l| labels.contains(l))
                && match bound {
                    None => true,
                    Some(Bound::Node(b)) => *b == i,
                    Some(_) => false,
                };
            fits.then(|| {
                let mut row = row.clone();
                if let Some(v) = &n.var {
                    row.insert(v.clone(), Bound::Node(i));
                }
                row
            })
        };
        match p.chain.as_slice() {
            [] => Ok((0..self.nodes.len())
                .filter_map(|i| bind(row, &p.start, i))
                .collect()),
            [(r, end)] => Ok(self
                .rels
                .iter()
                .enumerate()
                .filter_map(|(i, x)| Some((i, x.as_ref()?)))
                .filter(|(_, x)| r.ty.as_ref().is_none_or(|t| *t == x.ty))
                .filter_map(|(i, x)| {
                    let (a, b) = if r.back {
                        (x.to, x.from)
                    } else {
                        (x.from, x.to)
                    };
                    let row = bind(row, &p.start, a)?;
                    let mut row = bind(&row, end, b)?;
                    if let Some(v) = &r.var {
                        row.insert(v.clone(), Bound::Rel(i));
                    }
                    Some(row)
                })
                .collect()),
            _ => Err("no support for a longer path in a setup's MATCH".into()),
        }
    }

    /// The graph as Turtle. A relationship has a reifier when it has properties or runs
    /// beside another of its type, and is its bare triple otherwise, which the view reads
    /// as the same one relationship.
    pub fn turtle(&self) -> String {
        let mut out = String::from("PREFIX : <urn:tck:>\n");
        for (i, n) in self.nodes.iter().enumerate() {
            let _ = writeln!(
                out,
                "<urn:tck:n{i}> a <http://www.w3.org/2000/01/rdf-schema#Resource> ."
            );
            for l in &n.labels {
                let _ = writeln!(out, "<urn:tck:n{i}> a <{NAMESPACE}{l}> .");
            }
            properties(&mut out, &format!("n{i}"), &n.props);
        }
        let live: Vec<(usize, &Rel)> = self
            .rels
            .iter()
            .enumerate()
            .filter_map(|(i, r)| Some((i, r.as_ref()?)))
            .collect();
        let mut parallel: BTreeMap<(usize, &str, usize), usize> = BTreeMap::new();
        for (_, r) in &live {
            *parallel.entry((r.from, r.ty.as_str(), r.to)).or_default() += 1;
        }
        for (i, r) in live {
            let _ = write!(
                out,
                "<urn:tck:n{}> <{NAMESPACE}{}> <urn:tck:n{}>",
                r.from, r.ty, r.to
            );
            if r.props.is_empty() && parallel[&(r.from, r.ty.as_str(), r.to)] == 1 {
                out.push_str(" .\n");
            } else {
                let _ = writeln!(out, " ~ <urn:tck:r{i}> .");
                properties(&mut out, &format!("r{i}"), &r.props);
            }
        }
        out
    }
}

fn properties(out: &mut String, subject: &str, props: &Props) {
    for (k, v) in props {
        let values = match v {
            V::List(l) => l.as_slice(),
            one => std::slice::from_ref(one),
        };
        for v in values {
            let o = match v {
                V::Bool(b) => b.to_string(),
                V::Int(n) => n.to_string(),
                V::Float(x) => format!("{x:e}"),
                V::Str(s) => format!("{s:?}"),
                v => panic!("{v:?} is not a property value"),
            };
            let _ = writeln!(out, "<urn:tck:{subject}> <{NAMESPACE}{k}> {o} .");
        }
    }
}

fn patterns(c: &mut Cursor) -> Result<Vec<Pattern>, String> {
    let mut out = vec![pattern(c)?];
    while c.punct(',') {
        out.push(pattern(c)?);
    }
    Ok(out)
}

fn pattern(c: &mut Cursor) -> Result<Pattern, String> {
    let start = node(c)?;
    let mut chain = Vec::new();
    while c.at_punct('-') || c.at_punct('<') {
        let back = c.punct('<');
        c.need('-')?;
        let mut rel = RelPattern {
            var: None,
            ty: None,
            props: Vec::new(),
            back,
        };
        if c.punct('[') {
            rel.var = variable(c)?;
            if c.punct(':') {
                rel.ty = Some(c.name()?);
            }
            rel.props = map(c)?;
            c.need(']')?;
        }
        c.need('-')?;
        if !back {
            c.need('>')?;
        }
        chain.push((rel, node(c)?));
    }
    Ok(Pattern { start, chain })
}

fn variable(c: &mut Cursor) -> Result<Option<String>, String> {
    match c.peek() {
        Some(Tok::Name(_)) => c.name().map(Some),
        _ => Ok(None),
    }
}

fn node(c: &mut Cursor) -> Result<NodePattern, String> {
    c.need('(')?;
    let var = variable(c)?;
    let mut labels = Vec::new();
    while c.punct(':') {
        labels.push(c.name()?);
    }
    let props = map(c)?;
    c.need(')')?;
    Ok(NodePattern { var, labels, props })
}

/// The entries of a map, or none when no map is next.
fn map(c: &mut Cursor) -> Result<Vec<(String, Expr)>, String> {
    let mut out = Vec::new();
    if c.punct('{') {
        while !c.punct('}') {
            if !out.is_empty() {
                c.need(',')?;
            }
            let k = c.name()?;
            c.need(':')?;
            out.push((k, expr(c)?));
        }
    }
    Ok(out)
}

fn expr(c: &mut Cursor) -> Result<Expr, String> {
    let mut e = operand(c)?;
    while c.punct('+') {
        e = Expr::Add(Box::new(e), Box::new(operand(c)?));
    }
    Ok(e)
}

fn list(c: &mut Cursor, close: char) -> Result<Vec<Expr>, String> {
    let mut out = Vec::new();
    while !c.punct(close) {
        if !out.is_empty() {
            c.need(',')?;
        }
        out.push(expr(c)?);
    }
    Ok(out)
}

fn operand(c: &mut Cursor) -> Result<Expr, String> {
    if c.at_punct('{') {
        return Ok(Expr::Map(map(c)?));
    }
    Ok(match c.take() {
        Some(Tok::Int(n)) => Expr::Value(V::Int(n)),
        Some(Tok::Float(x)) => Expr::Value(V::Float(x)),
        Some(Tok::Str(s)) => Expr::Value(V::Str(s)),
        Some(Tok::Punct('-')) => match operand(c)? {
            Expr::Value(V::Int(n)) => Expr::Value(V::Int(-n)),
            Expr::Value(V::Float(x)) => Expr::Value(V::Float(-x)),
            _ => return Err("- before another value than a number".into()),
        },
        Some(Tok::Punct('[')) => Expr::List(list(c, ']')?),
        Some(Tok::Name(n)) => match n.as_str() {
            "null" => Expr::Value(V::Null),
            "true" => Expr::Value(V::Bool(true)),
            "false" => Expr::Value(V::Bool(false)),
            _ if c.punct('(') => {
                if n != "range" {
                    return Err(format!("no support for {n}()"));
                }
                Expr::Range(list(c, ')')?)
            }
            _ if c.punct('.') => Expr::Prop(n, c.name()?),
            _ => Expr::Var(n),
        },
        t => return Err(format!("a value expected, not {t:?}")),
    })
}

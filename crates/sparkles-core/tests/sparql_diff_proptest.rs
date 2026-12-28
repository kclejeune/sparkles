//! A property-based differential of SPARQL SELECT queries over random datasets.
//!
//! Each case draws a small dataset and a query, evaluates the query with the literal
//! reference evaluator of `support/reference`, and compares the answers of the eager
//! executor, of the streaming cursor at several batch sizes and of the cursor under a
//! memory budget that only just admits the query, with spill enabled. The seeded
//! differential of `query_cursor.rs` compares many queries over a few fixed datasets of
//! integers and IRIs in the default graph. This one also varies the data, which has
//! named graphs, blank nodes, language tags, ill-typed literals and values that are
//! equal under several datatypes, and proptest shrinks a failing case to a small one.
//!
//! The generator draws a syntax tree and not a text. The renderer tracks the variables
//! in scope, so every tree, including every shrunk one, renders to a valid query.
//!
//! A run draws the same cases each time, so that a change fails on its own defects only.
//! `PROPTEST_CASES` sets the number of cases and draws new ones. A failure prints the
//! dataset and the query, and a found defect gets a regression test beside the code at
//! fault.

use oxrdf::Term;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestError, TestRng, TestRunner};
use reference::check::{Expected, Outcome, check_select, under_engine_readings};
use sparkles_core::Error;
use sparkles_core::sparql::{
    CursorOptions, CursorStatus, QueryOptions, query, select_cursor, update,
};
use sparkles_core::spill::{Spill, SpillOptions};
use sparkles_core::store::{CompactOptions, Snapshot, Store, StoreOptions};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::Arc;

#[path = "support/reference/mod.rs"]
mod reference;

/// How many cases a run without `PROPTEST_CASES` draws.
const CASES: u32 = 1000;

/// The threads that share the cases.
const WORKERS: u32 = 4;

/// The most intermediate solutions that the reference may form for one query.
const REFERENCE_WORK: u64 = 200_000;

/// The smallest budget of the cursor that may spill. It doubles until the query fits.
const SMALLEST_BUDGET: u64 = 4 << 10;

const VARS: [&str; 5] = ["?a", "?b", "?c", "?d", "?e"];
const PREDICATES: [&str; 3] = ["<urn:p>", "<urn:q>", "<urn:r>"];
const GRAPHS: [&str; 3] = ["<urn:g:0>", "<urn:g:1>", "<urn:g:absent>"];
const XSD: &str = "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ";

/// The IRIs of subjects and objects. A graph name among them lets a pattern join a graph
/// name with a term of a triple.
const IRIS: [&str; 4] = ["<urn:n:0>", "<urn:n:1>", "<urn:n:2>", "<urn:g:0>"];

/// Literals in the syntax that N-Quads and SPARQL share: numbers that are equal under
/// several datatypes and lexical forms, language tags that differ in case, booleans,
/// dates, ill-typed literals and a datatype that the engine does not know.
const LITERALS: [&str; 24] = [
    "\"0\"^^<http://www.w3.org/2001/XMLSchema#integer>",
    "\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>",
    "\"2\"^^<http://www.w3.org/2001/XMLSchema#integer>",
    "\"-3\"^^<http://www.w3.org/2001/XMLSchema#integer>",
    "\"01\"^^<http://www.w3.org/2001/XMLSchema#integer>",
    "\"1.0\"^^<http://www.w3.org/2001/XMLSchema#decimal>",
    "\"2.5\"^^<http://www.w3.org/2001/XMLSchema#decimal>",
    "\"1.0E0\"^^<http://www.w3.org/2001/XMLSchema#double>",
    "\"NaN\"^^<http://www.w3.org/2001/XMLSchema#double>",
    "\"2.5\"^^<http://www.w3.org/2001/XMLSchema#float>",
    "\"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>",
    "\"false\"^^<http://www.w3.org/2001/XMLSchema#boolean>",
    "\"\"",
    "\"a\"",
    "\"ab\"",
    "\"1\"",
    "\"a\"@en",
    "\"a\"@fr",
    "\"ab\"@en-GB",
    "\"x\"^^<http://www.w3.org/2001/XMLSchema#integer>",
    "\"maybe\"^^<http://www.w3.org/2001/XMLSchema#boolean>",
    "\"2024-01-02\"^^<http://www.w3.org/2001/XMLSchema#date>",
    "\"2024-01-02T03:04:05Z\"^^<http://www.w3.org/2001/XMLSchema#dateTime>",
    "\"a\"^^<urn:datatype>",
];

const PATTERNS: [&str; 7] = ["a", "^a", "b$", "^$", "[a-b]+", "A", "1|x"];

/// A quad in the syntax that N-Quads and SPARQL share.
#[derive(Clone, Debug)]
struct Quad {
    triple: String,
    graph: Option<&'static str>,
}

impl fmt::Display for Quad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {}.",
            self.triple,
            self.graph.map(|g| format!("{g} ")).unwrap_or_default()
        )
    }
}

/// The dataset of a case.
#[derive(Clone, Debug)]
struct Data {
    quads: Vec<Quad>,
    /// How many of the quads are loaded and compacted, before the others are inserted.
    base: usize,
    /// Every which quad of the base an update deletes, or none.
    deleted: Option<usize>,
    /// Whether the default graph is the union of the named graphs.
    union_default: bool,
}

/// A node position of a triple pattern: a variable, a blank node or a constant.
type Node = String;

#[derive(Clone, Debug)]
enum Pattern {
    Triples(Vec<(Node, String, Node)>),
    Values(Vec<usize>, Vec<Vec<Option<String>>>),
    Join(Box<Pattern>, Box<Pattern>),
    Optional(Box<Pattern>, Box<Pattern>, Option<Box<Expr>>),
    Union(Box<Pattern>, Box<Pattern>),
    Minus(Box<Pattern>, Box<Pattern>),
    Filter(Box<Pattern>, Box<Expr>),
    Bind(Box<Pattern>, Box<Expr>, usize),
    Graph(String, Box<Pattern>),
    Select(Box<Select>),
}

#[derive(Clone, Debug)]
enum Expr {
    Var(usize),
    Constant(String),
    Bound(usize),
    /// A function or a prefix operator of one argument.
    Call(&'static str, Box<Expr>),
    Infix(&'static str, Box<Expr>, Box<Expr>),
    /// A function of two arguments.
    Call2(&'static str, Box<Expr>, Box<Expr>),
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    In(bool, Box<Expr>, Vec<Expr>),
    Regex(Box<Expr>, &'static str, bool),
    Exists(bool, Box<Pattern>),
}

#[derive(Clone, Debug)]
enum Aggregate {
    CountAll,
    Of(&'static str, bool, Box<Expr>),
}

#[derive(Clone, Debug)]
struct Group {
    keys: BTreeSet<usize>,
    aggregates: Vec<(Aggregate, usize)>,
    having: Option<(Aggregate, &'static str, u8)>,
}

/// A SELECT, at the top of a query or as a subquery.
#[derive(Clone, Debug)]
struct Select {
    pattern: Pattern,
    distinct: &'static str,
    /// The projection where the query does not group, or `*` when it is empty.
    projected: BTreeSet<usize>,
    /// An expression that the projection also computes.
    computed: Option<(Expr, usize)>,
    group: Option<Group>,
    order: Vec<(bool, Expr)>,
    limit: Option<u8>,
    offset: Option<u8>,
}

#[derive(Clone)]
struct Case {
    data: Data,
    select: Select,
    /// `FROM` and `FROM NAMED` clauses.
    dataset: Vec<(bool, &'static str)>,
}

impl Case {
    fn query(&self) -> String {
        self.render(|_| true)
    }

    /// The query with the `FROM NAMED` clauses of graphs that are not `named` as `FROM`
    /// clauses.
    fn render(&self, named: impl Fn(&str) -> bool) -> String {
        let clauses: String = self
            .dataset
            .iter()
            .map(|&(n, g)| match n && named(g) {
                true => format!("FROM NAMED {g} "),
                false => format!("FROM {g} "),
            })
            .collect();
        format!(
            "{XSD}{}",
            Renderer::default().select(&self.select, &clauses).0
        )
    }
}

impl fmt::Debug for Case {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let d = &self.data;
        writeln!(
            f,
            "query: {}\ncompacted quads: {}, deleted every: {:?}, union default graph: {}",
            self.query(),
            d.base,
            d.deleted,
            d.union_default
        )?;
        d.quads.iter().try_for_each(|q| writeln!(f, "  {q}"))
    }
}

type Scope = BTreeSet<String>;

/// Writes a tree as a query. Each pattern reports the variables it puts in scope, so
/// that a BIND, a computed projection or an aggregate can take one that is free.
#[derive(Default)]
struct Renderer {
    fresh: usize,
}

impl Renderer {
    /// The variable a new binding takes: the drawn one if it is free, else a fresh one.
    fn target(&mut self, drawn: usize, taken: &Scope) -> String {
        if !taken.contains(VARS[drawn]) {
            return VARS[drawn].into();
        }
        self.fresh += 1;
        format!("?f{}", self.fresh)
    }

    fn pattern(&mut self, p: &Pattern) -> (String, Scope) {
        match p {
            Pattern::Triples(triples) => {
                let mut scope = Scope::new();
                let mut text = String::new();
                for (s, p, o) in triples {
                    text += &format!("{s} {p} {o} . ");
                    scope.extend(
                        [s, p, o]
                            .into_iter()
                            .filter(|t| t.starts_with('?'))
                            .cloned(),
                    );
                }
                (text, scope)
            }
            Pattern::Values(vars, rows) => {
                let scope: Scope = vars.iter().map(|v| VARS[*v].to_string()).collect();
                let rows: String = rows
                    .iter()
                    .map(|row| {
                        let cells: Vec<&str> = row
                            .iter()
                            .take(vars.len())
                            .map(|t| t.as_deref().unwrap_or("UNDEF"))
                            .collect();
                        format!("({}) ", cells.join(" "))
                    })
                    .collect();
                let names: Vec<&str> = vars.iter().map(|v| VARS[*v]).collect();
                (format!("VALUES ({}) {{ {rows}}} ", names.join(" ")), scope)
            }
            Pattern::Join(l, r) => self.pair(l, r, |l, r| format!("{{ {l}}} {{ {r}}} ")),
            Pattern::Union(l, r) => self.pair(l, r, |l, r| format!("{{ {l}}} UNION {{ {r}}} ")),
            Pattern::Optional(l, r, condition) => {
                let filter = match condition {
                    Some(c) => format!("FILTER({}) ", self.expr(c)),
                    None => String::new(),
                };
                self.pair(l, r, |l, r| format!("{{ {l}}} OPTIONAL {{ {r}{filter}}} "))
            }
            Pattern::Minus(l, r) => {
                let (l, scope) = self.pattern(l);
                let (r, _) = self.pattern(r);
                (format!("{{ {l}}} MINUS {{ {r}}} "), scope)
            }
            Pattern::Filter(p, e) => {
                let (p, scope) = self.pattern(p);
                (format!("{p}FILTER({}) ", self.expr(e)), scope)
            }
            Pattern::Bind(p, e, v) => {
                let (p, mut scope) = self.pattern(p);
                let e = self.expr(e);
                let v = self.target(*v, &scope);
                let text = format!("{{ {p}}} BIND({e} AS {v}) ");
                scope.insert(v);
                (text, scope)
            }
            Pattern::Graph(g, p) => {
                let (p, mut scope) = self.pattern(p);
                if g.starts_with('?') {
                    scope.insert(g.clone());
                }
                (format!("GRAPH {g} {{ {p}}} "), scope)
            }
            Pattern::Select(s) => {
                let (text, scope) = self.select(s, "");
                (format!("{{ {text} }} "), scope)
            }
        }
    }

    fn pair(
        &mut self,
        l: &Pattern,
        r: &Pattern,
        text: impl Fn(&str, &str) -> String,
    ) -> (String, Scope) {
        let (l, mut scope) = self.pattern(l);
        let (r, right) = self.pattern(r);
        scope.extend(right);
        (text(&l, &r), scope)
    }

    fn expr(&mut self, e: &Expr) -> String {
        match e {
            Expr::Var(v) => VARS[*v].into(),
            Expr::Constant(t) => t.clone(),
            Expr::Bound(v) => format!("BOUND({})", VARS[*v]),
            Expr::Call(f, a) => format!("{f}({})", self.expr(a)),
            Expr::Infix(op, a, b) => format!("({} {op} {})", self.expr(a), self.expr(b)),
            Expr::Call2(f, a, b) => format!("{f}({}, {})", self.expr(a), self.expr(b)),
            Expr::If(c, a, b) => {
                format!("IF({}, {}, {})", self.expr(c), self.expr(a), self.expr(b))
            }
            Expr::In(not, a, list) => {
                let list: Vec<String> = list.iter().map(|e| self.expr(e)).collect();
                let not = if *not { "NOT " } else { "" };
                format!("({} {not}IN ({}))", self.expr(a), list.join(", "))
            }
            Expr::Regex(a, pattern, fold) => {
                let flags = if *fold { ", \"i\"" } else { "" };
                format!("REGEX({}, \"{pattern}\"{flags})", self.expr(a))
            }
            Expr::Exists(not, p) => {
                let not = if *not { "NOT " } else { "" };
                format!("({not}EXISTS {{ {}}})", self.pattern(p).0)
            }
        }
    }

    fn aggregate(&mut self, a: &Aggregate) -> String {
        match a {
            Aggregate::CountAll => "COUNT(*)".into(),
            Aggregate::Of(f, distinct, e) => {
                let distinct = if *distinct { "DISTINCT " } else { "" };
                format!("{f}({distinct}{})", self.expr(e))
            }
        }
    }

    /// The text of a SELECT and the variables it projects.
    fn select(&mut self, s: &Select, clauses: &str) -> (String, Scope) {
        let (pattern, inner) = self.pattern(&s.pattern);
        let mut projection = Vec::new();
        let mut scope = Scope::new();
        let mut tail = String::new();
        if let Some(group) = &s.group {
            let keys: Vec<&str> = group.keys.iter().map(|v| VARS[*v]).collect();
            projection.extend(keys.iter().map(|k| k.to_string()));
            scope.extend(keys.iter().map(|k| k.to_string()));
            let mut taken: Scope = inner.union(&scope).cloned().collect();
            for (aggregate, v) in &group.aggregates {
                let text = self.aggregate(aggregate);
                let v = self.target(*v, &taken);
                projection.push(format!("({text} AS {v})"));
                taken.insert(v.clone());
                scope.insert(v);
            }
            if !keys.is_empty() {
                tail += &format!(" GROUP BY {}", keys.join(" "));
            }
            if let Some((aggregate, op, n)) = &group.having {
                tail += &format!(" HAVING ({} {op} {n})", self.aggregate(aggregate));
            }
        } else {
            scope.extend(s.projected.iter().map(|v| VARS[*v].to_string()));
            if scope.is_empty() && s.computed.is_none() && !inner.is_empty() {
                projection.push("*".into());
                scope = inner.clone();
            } else {
                if scope.is_empty() && s.computed.is_none() {
                    scope.insert(VARS[0].into());
                }
                projection.extend(scope.iter().cloned());
                if let Some((e, v)) = &s.computed {
                    let e = self.expr(e);
                    let taken = inner.union(&scope).cloned().collect();
                    let v = self.target(*v, &taken);
                    projection.push(format!("({e} AS {v})"));
                    scope.insert(v);
                }
            }
        }
        if !s.order.is_empty() {
            tail += " ORDER BY";
            for (descending, key) in &s.order {
                // a grouped query orders by what it projects, since its other variables
                // have no value of a group
                let key = match &s.group {
                    Some(_) => {
                        let i = match key {
                            Expr::Var(v) => *v,
                            _ => 0,
                        };
                        scope.iter().nth(i % scope.len().max(1)).cloned()
                    }
                    None => Some(format!("({})", self.expr(key))),
                };
                let key = key.unwrap_or_else(|| "(1)".into());
                tail += &format!(" {}({key})", if *descending { "DESC" } else { "ASC" });
            }
        }
        if let Some(n) = s.limit {
            tail += &format!(" LIMIT {n}");
        }
        if let Some(n) = s.offset {
            tail += &format!(" OFFSET {n}");
        }
        let text = format!(
            "SELECT {}{} {clauses}WHERE {{ {pattern}}}{tail}",
            s.distinct,
            projection.join(" ")
        );
        (text, scope)
    }
}

fn iri() -> impl Strategy<Value = String> {
    select(&IRIS[..]).prop_map(String::from)
}

fn literal() -> impl Strategy<Value = String> {
    select(&LITERALS[..]).prop_map(String::from)
}

fn constant() -> impl Strategy<Value = String> {
    prop_oneof![1 => iri(), 2 => literal()]
}

fn variable() -> impl Strategy<Value = usize> {
    0..VARS.len()
}

fn data() -> impl Strategy<Value = Data> {
    let blank = || select(&["_:b0", "_:b1"][..]).prop_map(String::from);
    let subject = prop_oneof![5 => iri(), 1 => blank()];
    let object = prop_oneof![4 => iri(), 1 => blank(), 5 => literal()];
    let graph = prop_oneof![
        3 => Just(None),
        2 => Just(Some(GRAPHS[0])),
        1 => Just(Some(GRAPHS[1])),
    ];
    let quad =
        (subject, select(&PREDICATES[..]), object, graph).prop_map(|(s, p, o, graph)| Quad {
            triple: format!("{s} {p} {o}"),
            graph,
        });
    (
        prop_oneof![1 => prop::collection::vec(quad.clone(), 0..8), 5 => prop::collection::vec(quad, 8..40)],
        0..40usize,
        prop::option::weighted(0.4, 2..5usize),
        prop::bool::weighted(0.15),
    )
        .prop_map(|(quads, base, deleted, union_default)| Data {
            base: base.min(quads.len()),
            quads,
            deleted,
            union_default,
        })
}

fn triples() -> impl Strategy<Value = Pattern> {
    let var = || variable().prop_map(|v| VARS[v].to_string());
    let subject = prop_oneof![10 => var(), 2 => iri(), 1 => Just("[]".to_string())];
    let object = prop_oneof![12 => var(), 2 => iri(), 1 => literal(), 1 => Just("[]".to_string())];
    let path = select(
        &[
            "<urn:p>+",
            "<urn:q>*",
            "<urn:q>+",
            "<urn:r>?",
            "<urn:p>/<urn:q>",
            "^<urn:p>",
            "^<urn:q>/<urn:q>",
            "(<urn:p>|<urn:q>)",
            "(<urn:p>|^<urn:q>)+",
            "(<urn:p>/<urn:q>)*",
            "!<urn:p>",
            "!(<urn:p>|^<urn:q>)",
        ][..],
    )
    .prop_map(String::from);
    let predicate = prop_oneof![
        8 => select(&PREDICATES[..]).prop_map(String::from),
        2 => var(),
        3 => path,
    ];
    let several = prop_oneof![4 => Just(1), 3 => Just(2), 1 => Just(3)];
    let triple = (subject, predicate, object);
    several
        .prop_flat_map(move |n| prop::collection::vec(triple.clone(), n))
        .prop_map(Pattern::Triples)
}

fn values() -> impl Strategy<Value = Pattern> {
    let cell = prop_oneof![1 => Just(None), 8 => constant().prop_map(Some)];
    (
        prop::sample::subsequence((0..VARS.len()).collect::<Vec<_>>(), 1..3),
        prop::collection::vec(prop::collection::vec(cell, 2), 0..5),
    )
        .prop_map(|(vars, rows)| Pattern::Values(vars, rows))
}

/// An expression over the variables of the query, which need not be in scope. `nesting`
/// bounds the pattern of an EXISTS, and an expression without any has no EXISTS.
fn expr(depth: u32, nesting: u32) -> BoxedStrategy<Expr> {
    let leaf = prop_oneof![
        5 => variable().prop_map(Expr::Var),
        3 => constant().prop_map(Expr::Constant),
        1 => variable().prop_map(Expr::Bound),
    ]
    .boxed();
    if depth == 0 {
        return leaf;
    }
    let operand = expr(depth - 1, nesting).prop_map(Box::new).boxed();
    let sub = || operand.clone();
    let call = select(
        &[
            "isIRI",
            "isBLANK",
            "isLITERAL",
            "isNUMERIC",
            "STR",
            "LANG",
            "DATATYPE",
            "STRLEN",
            "UCASE",
            "ABS",
            "CEIL",
            "ROUND",
            "!",
            "-",
            "xsd:integer",
            "xsd:string",
            "xsd:boolean",
        ][..],
    );
    let infix = select(
        &[
            "=", "=", "!=", "<", "<=", ">", ">=", "+", "-", "*", "/", "&&", "||",
        ][..],
    );
    let call2 = select(
        &[
            "sameTerm",
            "COALESCE",
            "CONCAT",
            "CONTAINS",
            "STRSTARTS",
            "LANGMATCHES",
            "STRAFTER",
        ][..],
    );
    let scalar = prop_oneof![
        3 => leaf.clone(),
        4 => (call, sub()).prop_map(|(f, a)| Expr::Call(f, a)),
        7 => (infix, sub(), sub()).prop_map(|(op, a, b)| Expr::Infix(op, a, b)),
        2 => (call2, sub(), sub()).prop_map(|(f, a, b)| Expr::Call2(f, a, b)),
        1 => (sub(), sub(), sub()).prop_map(|(c, a, b)| Expr::If(c, a, b)),
        1 => (any::<bool>(), sub(), prop::collection::vec(leaf, 0..3))
            .prop_map(|(not, a, list)| Expr::In(not, a, list)),
        1 => (sub(), select(&PATTERNS[..]), any::<bool>())
            .prop_map(|(a, p, fold)| Expr::Regex(a, p, fold)),
    ];
    if nesting == 0 {
        return scalar.boxed();
    }
    let exists =
        (any::<bool>(), pattern(nesting - 1)).prop_map(|(not, p)| Expr::Exists(not, Box::new(p)));
    prop_oneof![9 => scalar, 1 => exists].boxed()
}

fn aggregate(nesting: u32) -> impl Strategy<Value = Aggregate> {
    let function = select(&["COUNT", "SUM", "AVG", "MIN", "MAX"][..]);
    let argument = prop_oneof![3 => expr(0, 0), 1 => expr(1, nesting)];
    prop_oneof![
        1 => Just(Aggregate::CountAll),
        6 => (function, prop::bool::weighted(0.25), argument)
            .prop_map(|(f, distinct, e)| Aggregate::Of(f, distinct, Box::new(e))),
    ]
}

fn select_query(depth: u32) -> BoxedStrategy<Select> {
    let comparison = select(&["=", ">", "<="][..]);
    let group = (
        prop::collection::btree_set(variable(), 0..3),
        prop::collection::vec((aggregate(depth), variable()), 1..3),
        prop::option::weighted(0.25, (aggregate(0), comparison, 0..3u8)),
    )
        .prop_map(|(keys, aggregates, having)| Group {
            keys,
            aggregates,
            having,
        });
    let key = prop_oneof![4 => variable().prop_map(Expr::Var), 1 => expr(1, depth)];
    (
        pattern(depth),
        select(&["", "", "", "DISTINCT ", "REDUCED "][..]),
        prop::collection::btree_set(variable(), 0..4),
        prop::option::weighted(0.25, (expr(2, depth), variable())),
        prop::option::weighted(0.3, group),
        prop::collection::vec((any::<bool>(), key), 0..3),
        prop::option::weighted(0.25, 0..8u8),
        prop::option::weighted(0.15, 0..4u8),
    )
        .prop_map(
            |(pattern, distinct, projected, computed, group, order, limit, offset)| Select {
                pattern,
                distinct,
                projected,
                computed,
                group,
                order,
                limit,
                offset,
            },
        )
        .boxed()
}

fn pattern(depth: u32) -> BoxedStrategy<Pattern> {
    let leaf = prop_oneof![5 => triples(), 1 => values()];
    if depth == 0 {
        return leaf.boxed();
    }
    let part = pattern(depth - 1).prop_map(Box::new).boxed();
    let sub = || part.clone();
    let condition = expr(2, depth).prop_map(Box::new).boxed();
    let graph = prop_oneof![
        2 => variable().prop_map(|v| VARS[v].to_string()),
        1 => select(&GRAPHS[..]).prop_map(String::from),
    ];
    prop_oneof![
        3 => leaf,
        3 => (sub(), sub()).prop_map(|(l, r)| Pattern::Join(l, r)),
        3 => (sub(), sub(), prop::option::weighted(0.4, condition.clone())).prop_map(|(l, r, c)| Pattern::Optional(l, r, c)),
        2 => (sub(), sub()).prop_map(|(l, r)| Pattern::Union(l, r)),
        2 => (sub(), sub()).prop_map(|(l, r)| Pattern::Minus(l, r)),
        4 => (sub(), condition.clone()).prop_map(|(p, e)| Pattern::Filter(p, e)),
        2 => (sub(), condition, variable()).prop_map(|(p, e, v)| Pattern::Bind(p, e, v)),
        3 => (graph, sub()).prop_map(|(g, p)| Pattern::Graph(g, p)),
        1 => select_query(depth - 1).prop_map(|s| Pattern::Select(Box::new(s))),
    ]
    .boxed()
}

fn case() -> impl Strategy<Value = Case> {
    let clause = (any::<bool>(), select(&GRAPHS[..]));
    let dataset = prop_oneof![
        6 => Just(Vec::new()),
        1 => prop::collection::vec(clause, 1..4),
    ];
    (data(), select_query(3), dataset).prop_map(|(data, select, dataset)| Case {
        data,
        select,
        dataset,
    })
}

/// Trees one step smaller than a tree. Proptest shrinks the values of a node and does not
/// replace a node by one of its children, so a failure keeps every operator around the
/// one at fault without this.
trait Smaller: Sized {
    fn smaller(&self) -> Vec<Self>;
}

fn without<T: Clone>(items: &[T]) -> impl Iterator<Item = Vec<T>> + '_ {
    (0..items.len()).map(|i| {
        let mut rest = items.to_vec();
        rest.remove(i);
        rest
    })
}

fn boxed<T: Smaller>(t: &T) -> impl Iterator<Item = Box<T>> {
    t.smaller().into_iter().map(Box::new)
}

impl Smaller for Pattern {
    fn smaller(&self) -> Vec<Self> {
        type Two = fn(Box<Pattern>, Box<Pattern>) -> Pattern;
        let pair = |l: &Pattern, r: &Pattern, make: Two| {
            let mut out = vec![l.clone(), r.clone()];
            out.extend(boxed(l).map(|l| make(l, Box::new(r.clone()))));
            out.extend(boxed(r).map(|r| make(Box::new(l.clone()), r)));
            out
        };
        match self {
            Pattern::Triples(t) => without(t).map(Pattern::Triples).collect(),
            Pattern::Values(vars, rows) => {
                let fewer = without(rows).map(|r| Pattern::Values(vars.clone(), r));
                fewer.collect()
            }
            Pattern::Join(l, r) => pair(l, r, Pattern::Join),
            Pattern::Union(l, r) => pair(l, r, Pattern::Union),
            Pattern::Minus(l, r) => pair(l, r, Pattern::Minus),
            Pattern::Optional(l, r, None) => pair(l, r, |l, r| Pattern::Optional(l, r, None)),
            Pattern::Optional(l, r, Some(c)) => {
                let make = |l: &Pattern, r: &Pattern, c| {
                    Pattern::Optional(Box::new(l.clone()), Box::new(r.clone()), c)
                };
                let mut out = vec![(**l).clone(), (**r).clone(), make(l, r, None)];
                out.extend(l.smaller().iter().map(|l| make(l, r, Some(c.clone()))));
                out.extend(r.smaller().iter().map(|r| make(l, r, Some(c.clone()))));
                out.extend(boxed(&**c).map(|c| make(l, r, Some(c))));
                out
            }
            Pattern::Filter(p, e) => {
                let mut out = vec![(**p).clone()];
                out.extend(boxed(&**p).map(|p| Pattern::Filter(p, e.clone())));
                out.extend(boxed(&**e).map(|e| Pattern::Filter(p.clone(), e)));
                out
            }
            Pattern::Bind(p, e, v) => {
                let mut out = vec![(**p).clone()];
                out.extend(boxed(&**p).map(|p| Pattern::Bind(p, e.clone(), *v)));
                out.extend(boxed(&**e).map(|e| Pattern::Bind(p.clone(), e, *v)));
                out
            }
            Pattern::Graph(g, p) => {
                let mut out = vec![(**p).clone()];
                out.extend(boxed(&**p).map(|p| Pattern::Graph(g.clone(), p)));
                out
            }
            Pattern::Select(s) => {
                let mut out = vec![s.pattern.clone()];
                out.extend(boxed(&**s).map(Pattern::Select));
                out
            }
        }
    }
}

impl Smaller for Expr {
    fn smaller(&self) -> Vec<Self> {
        match self {
            Expr::Var(_) | Expr::Constant(_) | Expr::Bound(_) => Vec::new(),
            Expr::Call(f, a) => {
                let mut out = vec![(**a).clone()];
                out.extend(boxed(&**a).map(|a| Expr::Call(f, a)));
                out
            }
            Expr::Regex(a, p, fold) => {
                let mut out = vec![(**a).clone()];
                out.extend(boxed(&**a).map(|a| Expr::Regex(a, p, *fold)));
                out
            }
            Expr::Infix(f, a, b) => {
                let mut out = vec![(**a).clone(), (**b).clone()];
                out.extend(boxed(&**a).map(|a| Expr::Infix(f, a, b.clone())));
                out.extend(boxed(&**b).map(|b| Expr::Infix(f, a.clone(), b)));
                out
            }
            Expr::Call2(f, a, b) => {
                let mut out = vec![(**a).clone(), (**b).clone()];
                out.extend(boxed(&**a).map(|a| Expr::Call2(f, a, b.clone())));
                out.extend(boxed(&**b).map(|b| Expr::Call2(f, a.clone(), b)));
                out
            }
            Expr::If(c, a, b) => {
                let mut out = vec![(**c).clone(), (**a).clone(), (**b).clone()];
                out.extend(boxed(&**c).map(|c| Expr::If(c, a.clone(), b.clone())));
                out.extend(boxed(&**a).map(|a| Expr::If(c.clone(), a, b.clone())));
                out.extend(boxed(&**b).map(|b| Expr::If(c.clone(), a.clone(), b)));
                out
            }
            Expr::In(not, a, list) => {
                let mut out = vec![(**a).clone()];
                out.extend(boxed(&**a).map(|a| Expr::In(*not, a, list.clone())));
                out.extend(without(list).map(|list| Expr::In(*not, a.clone(), list)));
                out
            }
            Expr::Exists(not, p) => boxed(&**p).map(|p| Expr::Exists(*not, p)).collect(),
        }
    }
}

impl Smaller for Select {
    fn smaller(&self) -> Vec<Self> {
        let mut out = Vec::new();
        let mut change = |f: &mut dyn FnMut(&mut Select)| {
            let mut s = self.clone();
            f(&mut s);
            out.push(s);
        };
        if let Some(group) = &self.group {
            change(&mut |s| s.group = None);
            if group.having.is_some() {
                change(&mut |s| s.group.as_mut().unwrap().having = None);
            }
            for k in &group.keys {
                change(&mut |s| {
                    s.group.as_mut().unwrap().keys.remove(k);
                });
            }
            if group.aggregates.len() > 1 {
                for rest in without(&group.aggregates) {
                    change(&mut |s| s.group.as_mut().unwrap().aggregates = rest.clone());
                }
            }
        }
        if !self.distinct.is_empty() {
            change(&mut |s| s.distinct = "");
        }
        if let Some((e, v)) = &self.computed {
            change(&mut |s| s.computed = None);
            for e in e.smaller() {
                change(&mut |s| s.computed = Some((e.clone(), *v)));
            }
        }
        for v in &self.projected {
            change(&mut |s| {
                s.projected.remove(v);
            });
        }
        for rest in without(&self.order) {
            change(&mut |s| s.order = rest.clone());
        }
        if self.limit.is_some() {
            change(&mut |s| s.limit = None);
        }
        if self.offset.is_some() {
            change(&mut |s| s.offset = None);
        }
        for p in self.pattern.smaller() {
            change(&mut |s| s.pattern = p.clone());
        }
        out
    }
}

impl Smaller for Case {
    fn smaller(&self) -> Vec<Self> {
        let mut out: Vec<Case> = Vec::new();
        let mut change = |f: &mut dyn FnMut(&mut Case)| {
            let mut c = self.clone();
            f(&mut c);
            out.push(c);
        };
        for (i, quads) in without(&self.data.quads).enumerate() {
            change(&mut |c| {
                c.data.quads = quads.clone();
                c.data.base -= usize::from(i < self.data.base);
            });
        }
        if self.data.deleted.is_some() {
            change(&mut |c| c.data.deleted = None);
        }
        if self.data.union_default {
            change(&mut |c| c.data.union_default = false);
        }
        if self.data.base < self.data.quads.len() {
            change(&mut |c| c.data.base = c.data.quads.len());
        }
        for dataset in without(&self.dataset) {
            change(&mut |c| c.dataset = dataset.clone());
        }
        for select in self.select.smaller() {
            change(&mut |c| c.select = select.clone());
        }
        out
    }
}

/// The smallest case that removing one part at a time reaches while `fails` still holds.
fn reduce(mut case: Case, fails: impl Fn(&Case) -> Option<String>) -> (Case, Option<String>) {
    let mut why = None;
    while let Some((smaller, w)) = case
        .smaller()
        .into_iter()
        .find_map(|c| fails(&c).map(|w| (c, w)))
    {
        case = smaller;
        why = Some(w);
    }
    (case, why)
}

type Rows = Vec<Vec<Option<Term>>>;

/// A store with the case's quads: a compacted base, and the rest and the deletions as a
/// pending delta. It has no result cache, so that every run exercises its operators.
fn store(data: &Data) -> Store {
    let s = Store::in_memory(StoreOptions {
        result_cache_bytes: 0,
        union_default_graph: data.union_default,
        ..Default::default()
    });
    let (base, delta) = data.quads.split_at(data.base);
    // one update for each part, since each names its own blank nodes
    let change = |what: &str, quads: &mut dyn Iterator<Item = &Quad>| {
        let quads: String = quads
            .map(|q| match q.graph {
                Some(g) => format!("GRAPH {g} {{ {} }}\n", q.triple),
                None => format!("{} .\n", q.triple),
            })
            .collect();
        update::update(
            &s,
            &format!("{what} DATA {{ {quads} }}"),
            &Default::default(),
        )
        .unwrap();
    };
    if !base.is_empty() {
        change("INSERT", &mut base.iter());
        // one thread is enough for so small an index
        s.compact_with(&CompactOptions::default().with_threads(1))
            .unwrap();
    }
    if let Some(n) = data.deleted {
        // DELETE DATA takes no blank node
        let deleted = base.iter().step_by(n);
        change("DELETE", &mut deleted.filter(|q| !q.triple.contains("_:")));
    }
    if !delta.is_empty() {
        change("INSERT", &mut delta.iter());
    }
    s
}

fn quads(snapshot: &Snapshot) -> Vec<oxrdf::Quad> {
    let mut out = Vec::new();
    snapshot
        .for_each_quad(|q| {
            out.push(snapshot.quad_to_terms(q).expect("a stored quad decodes"));
            Ok(())
        })
        .unwrap();
    out
}

fn eager(snapshot: &Arc<Snapshot>, q: &str) -> Result<(Vec<String>, Rows), Error> {
    let r = query(snapshot.clone(), q, &Default::default())?;
    let rows = r.rows()?.iter().map(|r| r.values().to_vec()).collect();
    Ok((r.variables().to_vec(), rows))
}

fn streamed(
    snapshot: &Arc<Snapshot>,
    q: &str,
    opts: &QueryOptions,
    batch_rows: usize,
) -> Result<(Vec<String>, Rows), Error> {
    let options = CursorOptions::new().with_batch_rows(batch_rows);
    let mut c = select_cursor(snapshot.clone(), q, opts, &options)?;
    let mut rows = Vec::new();
    while let Some(batch) = c.next_batch()? {
        assert!(batch.len() <= batch_rows, "a batch of {} rows", batch.len());
        for i in 0..batch.len() {
            rows.push(batch.row(i)?.values().to_vec());
        }
    }
    assert_eq!(c.status(), CursorStatus::Complete);
    Ok((c.variables().to_vec(), rows))
}

fn spill(dir: &std::path::Path) -> Arc<Spill> {
    Spill::open(&SpillOptions {
        dir: dir.to_path_buf(),
        max_bytes: 1 << 30,
        query_bytes: 1 << 30,
        min_free_bytes: 0,
        encrypted: false,
    })
    .unwrap()
}

/// The answer of the cursor under a tight budget.
struct Tight {
    budget: u64,
    vars: Vec<String>,
    rows: Rows,
    /// Whether the run that gave the answer wrote to disk. The refused runs before it do
    /// not count.
    spilled: bool,
}

/// The answer under the smallest budget of a doubling series that admits the query. No
/// other query may use `spill` meanwhile.
fn tight(snapshot: &Arc<Snapshot>, q: &str, spill: &Arc<Spill>) -> Result<Tight, Error> {
    let mut budget = SMALLEST_BUDGET;
    loop {
        let opts = QueryOptions {
            max_memory_bytes: Some(budget),
            spill: Some(spill.clone()),
            ..Default::default()
        };
        let before = spill.spilled_queries();
        match streamed(snapshot, q, &opts, 3) {
            Err(Error::BudgetExceeded { .. }) if budget < 1 << 30 => budget *= 2,
            answer => {
                return answer.map(|(vars, rows)| Tight {
                    budget,
                    vars,
                    rows,
                    spilled: spill.spilled_queries() > before,
                });
            }
        }
    }
}

/// The answers of runs that spilled and finished, and that the reference confirmed.
const SPILLED: &str = "compared after a spill";

/// What the comparisons of a run established.
#[derive(Default)]
struct Tally(BTreeMap<String, usize>);

impl Tally {
    fn add(&mut self, what: impl Into<String>) {
        *self.0.entry(what.into()).or_default() += 1;
    }

    fn merge(&mut self, other: Tally) {
        for (what, n) in other.0 {
            *self.0.entry(what).or_default() += n;
        }
    }

    fn of(&self, what: &str) -> usize {
        self.0.get(what).copied().unwrap_or(0)
    }
}

/// Compare every way of running the query with the reference.
fn check(case: &Case, spill: &Arc<Spill>, tally: &mut Tally) -> Result<(), String> {
    // The store keeps no empty graph, as in TDB2, so a graph without quads does not exist
    // and `GRAPH` never binds it, even when a FROM NAMED clause names it. The reference
    // reads the clause literally, as an empty named graph. It gets the engine's reading
    // from a FROM clause in its place, which adds no triples and still sets the dataset.
    let snapshot = store(&case.data).snapshot();
    let quads = quads(&snapshot);
    let exists = |g: &str| quads.iter().any(|q| q.graph_name.to_string() == g);
    let (q, reference_query) = (&case.query(), &case.render(exists));
    let oracle = reference::Reference::new(quads)
        .with_union_default(snapshot.union_default_graph)
        .with_work_limit(REFERENCE_WORK);
    let expected = match under_engine_readings(&oracle, reference_query) {
        Ok((Expected::Select(s), _)) => s,
        Ok(_) => return Err("the reference did not read a SELECT".into()),
        Err(reference::Error::Unsupported(why)) => {
            tally.add(format!("unsupported: {why}"));
            return Ok(());
        }
        Err(e) => return Err(format!("the reference: {e}")),
    };
    let mut agree = |what: &str, answer: Result<(Vec<String>, Rows), Error>| {
        let (vars, rows) = answer.map_err(|e| format!("{what}: {e}"))?;
        let outcome = check_select(&expected, &vars, &rows).map_err(|e| {
            format!(
                "{what} against the reference: {e}\nengine: {rows:?}\nreference: {:?}",
                expected.rows
            )
        })?;
        if !rows.is_empty() {
            tally.add("answers with rows");
        }
        let compared = matches!(outcome, Outcome::Compared | Outcome::OrderUnchecked(_));
        tally.add(match outcome {
            Outcome::Compared => "compared",
            Outcome::OrderUnchecked(_) => "compared without the order",
            Outcome::Partial(_) => "compared in part",
            Outcome::Skipped(_) => "left open",
        });
        Ok::<_, String>(compared)
    };
    agree("eager", eager(&snapshot, q))?;
    for batch in [1, 3, 4096] {
        let answer = streamed(&snapshot, q, &Default::default(), batch);
        agree(&format!("cursor of {batch} rows"), answer)?;
    }
    let t = tight(&snapshot, q, spill).map_err(|e| format!("cursor with spill: {e}"))?;
    let what = format!("cursor under {} bytes", t.budget);
    let compared = agree(&what, Ok((t.vars, t.rows)))?;
    if t.spilled && compared {
        tally.add(SPILLED);
    }
    Ok(())
}

/// Draw cases until one fails, and return the reduced failure.
fn run(runner: &mut TestRunner, spill: &Arc<Spill>) -> Result<Tally, String> {
    let tally = RefCell::new(Tally::default());
    let result = runner.run(&case(), |case| {
        check(&case, spill, &mut tally.borrow_mut()).map_err(TestCaseError::fail)
    });
    match result {
        Ok(()) => Ok(tally.into_inner()),
        Err(TestError::Fail(first, case)) => {
            let (case, why) = reduce(case, |c| {
                let run = AssertUnwindSafe(|| check(c, spill, &mut Tally::default()));
                match std::panic::catch_unwind(run) {
                    Ok(answer) => answer.err(),
                    Err(_) => Some("a panic".into()),
                }
            });
            Err(format!(
                "{}\n{case:?}",
                why.unwrap_or_else(|| first.to_string())
            ))
        }
        Err(e) => Err(e.to_string()),
    }
}

#[test]
fn random_queries_agree_with_the_reference() {
    let asked = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse::<u32>().ok());
    let cases = asked.unwrap_or(CASES).div_ceil(WORKERS);
    // A compaction syncs the files of its new index, which takes most of the time of a case
    // on a disk and none in memory. An override that is already set can stay.
    let memory = Path::new("/dev/shm");
    if memory.is_dir() {
        let _ = tempfile::env::override_temp_dir(memory);
    }
    let mut tally = Tally::default();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let config = Config {
                    cases,
                    failure_persistence: None,
                    // `reduce` does the rest
                    max_shrink_iters: 200,
                    ..Config::default()
                };
                let mut runner = match asked {
                    Some(_) => TestRunner::new(config),
                    None => {
                        let seed = [worker as u8; 32];
                        let rng = TestRng::from_seed(RngAlgorithm::ChaCha, &seed);
                        TestRunner::new_with_rng(config, rng)
                    }
                };
                // each worker has its own spill, whose count then tells which run spilled
                scope.spawn(move || {
                    let dir = tempfile::tempdir().unwrap();
                    run(&mut runner, &spill(dir.path()))
                })
            })
            .collect();
        for worker in workers {
            match worker.join().unwrap() {
                Ok(t) => tally.merge(t),
                Err(why) => panic!("{why}"),
            }
        }
    });
    let cases = (cases * WORKERS) as usize;
    let spilled = tally.of(SPILLED);
    eprintln!("{cases} cases: {:#?}", tally.0);
    // The test would pass without comparing much if the generator drifted outside what the
    // reference evaluates or towards queries without solutions.
    assert!(spilled > 0, "no answer of a spilled run was compared");
    let answers = 5 * cases;
    let compared = tally.of("compared") + tally.of("compared without the order");
    assert!(
        compared * 10 >= answers * 8,
        "only {compared} of {answers} answers were compared"
    );
    let rows = tally.of("answers with rows");
    assert!(
        rows * 5 >= answers,
        "only {rows} of {answers} answers have rows"
    );
}

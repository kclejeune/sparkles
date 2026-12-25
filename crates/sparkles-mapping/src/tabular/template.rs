//! CONSTRUCT templates in the style of Tarql: the table's rows are a `VALUES` block at
//! the start of the WHERE clause, and the template's triples are written for each
//! solution. Rows are evaluated in batches with the engine's SPARQL evaluator against an
//! empty dataset (spec C05 §5), or, with a lookup, against a snapshot of the target
//! dataset (spec F19 §7.2). Tarql's `tarql:expandPrefix` and `tarql:expandPrefixedName`
//! are available, and a file may hold several CONSTRUCT queries, which run over the
//! same batches (spec F19 §7.1).

use oxrdf::{Term, Triple, Variable};
use spargebra::Query;
use spargebra::algebra::GraphPattern;
use spargebra::term::GroundTerm;
use sparkles_core::error::{Error, Result};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::store::{Snapshot, Store};
use std::sync::Arc;

/// Tarql's namespace.
pub const TARQL: &str = "http://tarql.github.io/tarql#";

/// The variable of the `VALUES` block that each query is parsed with, which marks where
/// the rows go. The parser puts the block first in the WHERE clause's own group. The
/// algebra alone does not show that place, since a nested group becomes the same
/// operators as the group around it.
const ROWS: &str = "__sparkles_rows";

/// A parsed and checked CONSTRUCT template: one or more queries, each with the [`ROWS`]
/// block at the start of its WHERE clause.
pub struct Template {
    queries: Vec<Query>,
    prefixes: Vec<(String, String)>,
}

/// The target dataset a template reads (spec F19 §7.2): a snapshot of its head when the
/// conversion starts, read under the caller's view, its declared prefixes, and the
/// commit of the snapshot.
#[derive(Clone)]
pub struct Lookup {
    pub snapshot: Arc<Snapshot>,
    pub prefixes: Vec<(String, String)>,
    pub commit: u64,
    /// The graphs the caller may read, when its grants cover some graphs only. The
    /// template's WHERE clause reads no other graph.
    pub graphs: Option<Arc<sparkles_core::access::GraphAccess>>,
}

/// The texts of the queries of a file: one, or several CONSTRUCT queries one after
/// another, each with the file's prologue.
fn split_queries(text: &str) -> Vec<String> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"(?i)\bCONSTRUCT\b").expect("a regex"));
    let starts: Vec<usize> = re
        .find_iter(text)
        .map(|m| m.start())
        .filter(|&i| {
            // a later query starts after the closing brace of the one before
            text[..i].trim_end().ends_with('}')
        })
        .collect();
    if starts.is_empty() {
        return vec![text.to_string()];
    }
    let first = re.find(text).map_or(0, |m| m.start());
    let prologue = &text[..first];
    let mut out = Vec::new();
    let mut from = 0;
    for &s in &starts {
        // the first segment holds the prologue already
        if from == 0 {
            out.push(text[..s].to_string());
        } else {
            out.push(format!("{prologue}\n{}", &text[from..s]));
        }
        from = s;
    }
    out.push(format!("{prologue}\n{}", &text[from..]));
    out
}

impl Template {
    /// Parse a template. Refuses anything that is not a CONSTRUCT, dataset clauses,
    /// top-level modifiers and aggregates, and SERVICE.
    pub fn parse(text: &str, base: Option<&str>) -> Result<Template> {
        let parts = split_queries(text);
        let mut queries = Vec::with_capacity(parts.len());
        for part in &parts {
            queries.push(Self::parse_one(part, base)?);
        }
        Ok(Template {
            queries,
            prefixes: declared_prefixes(text),
        })
    }

    fn parse_one(text: &str, base: Option<&str>) -> Result<Query> {
        let mut query = sparkles_core::sparql::parse_query_listed(
            text,
            base,
            &[],
            &[(ROWS.to_string(), Vec::new())],
        )?;
        let refuse = |what: &str| {
            Err(Error::invalid(format!(
                "a CSV template cannot use {what}: rows are mapped in batches, one solution per row"
            )))
        };
        let Query::Construct {
            dataset,
            pattern,
            graph_templates,
            ..
        } = &mut query
        else {
            return Err(Error::invalid("a CSV template must be a CONSTRUCT query"));
        };
        if !graph_templates.is_empty() {
            return Err(Error::invalid(
                "a CSV template cannot use GRAPH in its template: the rows are loaded into the \
                 graph the load names",
            ));
        }
        if dataset.is_some() {
            return Err(Error::invalid(
                "a CSV template cannot use FROM or FROM NAMED: it reads the table only",
            ));
        }
        if uses_service(pattern) {
            return Err(Error::invalid(
                "a CSV template cannot use SERVICE: an import does not reach other endpoints",
            ));
        }
        // a modifier between the query and its rows would see one batch at a time; one of
        // a subquery does not stand there
        let mut at = &mut *pattern;
        loop {
            match at {
                GraphPattern::OrderBy { .. } => return refuse("ORDER BY"),
                GraphPattern::Slice { .. } => return refuse("LIMIT or OFFSET"),
                GraphPattern::Group { .. } => return refuse("GROUP BY or an aggregate"),
                _ => {}
            }
            match toward_rows(at) {
                Some(next) => at = next,
                None => break,
            }
        }
        join_triples(pattern);
        Ok(query)
    }

    /// The number of CONSTRUCT queries of the template.
    pub fn len(&self) -> usize {
        self.queries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queries.is_empty()
    }

    /// The `PREFIX` declarations of the query text, for Turtle output.
    pub fn prefixes(&self) -> &[(String, String)] {
        &self.prefixes
    }

    /// Query `i` with `values` at the start of its WHERE clause.
    fn with_values(&self, i: usize, values: GraphPattern) -> Query {
        let mut query = self.queries[i].clone();
        let Query::Construct { pattern, .. } = &mut query else {
            unreachable!("checked by parse")
        };
        // the parser projects a CONSTRUCT's pattern onto the WHERE clause's variables: the
        // rows' variables, which the template may use without the WHERE clause naming them,
        // are projected too
        if let GraphPattern::Project { variables, .. } = pattern {
            variables.retain(|v| v.as_str() != ROWS);
            if let GraphPattern::Values { variables: vs, .. } = &values {
                for v in vs {
                    if !variables.contains(v) {
                        variables.push(v.clone());
                    }
                }
            }
        }
        put_rows(pattern, values);
        query
    }
}

/// Runs a template over batches of rows.
pub(crate) struct Runner<'a> {
    template: &'a Template,
    snap: Arc<Snapshot>,
    opts: QueryOptions,
    batch: u64,
    part: usize,
}

/// The namespace of `prefix` among the template's prefixes, then the dataset's.
fn namespace<'p>(prefixes: &'p [(String, String)], prefix: &str) -> Option<&'p str> {
    prefixes
        .iter()
        .find(|(p, _)| p == prefix)
        .map(|(_, ns)| ns.as_str())
}

/// `tarql:expandPrefix` and `tarql:expandPrefixedName` over `prefixes`.
fn tarql_functions(
    prefixes: Vec<(String, String)>,
) -> Arc<sparkles_core::sparql::extensions::ExtensionRegistry> {
    use oxrdf::{Literal, NamedNode};
    use sparkles_core::sparql::extensions::{
        ExtensionRegistry, ScalarDescriptor, ScalarError, Volatility,
    };
    let prefixes = Arc::new(prefixes);
    let mut b = ExtensionRegistry::builder();
    let p1 = prefixes.clone();
    let mut expand = ScalarDescriptor::new(
        format!("{TARQL}expandPrefix"),
        1..=1,
        move |_: &sparkles_core::sparql::extensions::ScalarContext<'_>, args: &[Term]| match &args
            [0]
        {
            Term::Literal(l) => namespace(&p1, l.value())
                .map(|ns| Term::Literal(Literal::new_simple_literal(ns)))
                .ok_or(ScalarError::Expression),
            _ => Err(ScalarError::Expression),
        },
    )
    .expect("a valid descriptor");
    expand.volatility = Volatility::Immutable;
    expand.description = Some("the namespace of a prefix, as a string".into());
    let p2 = prefixes;
    let mut name = ScalarDescriptor::new(
        format!("{TARQL}expandPrefixedName"),
        1..=1,
        move |_: &sparkles_core::sparql::extensions::ScalarContext<'_>, args: &[Term]| match &args
            [0]
        {
            Term::Literal(l) => {
                let (p, local) = l.value().split_once(':').ok_or(ScalarError::Expression)?;
                let ns = namespace(&p2, p).ok_or(ScalarError::Expression)?;
                NamedNode::new(format!("{ns}{local}"))
                    .map(Term::NamedNode)
                    .map_err(|_| ScalarError::Expression)
            }
            _ => Err(ScalarError::Expression),
        },
    )
    .expect("a valid descriptor");
    name.volatility = Volatility::Immutable;
    name.description = Some("the IRI of a prefixed name".into());
    b.register_scalar(expand).expect("a new IRI");
    b.register_scalar(name).expect("a new IRI");
    b.build()
}

impl<'a> Runner<'a> {
    pub fn new(
        template: &'a Template,
        opts: &QueryOptions,
        part: usize,
        lookup: Option<&Lookup>,
    ) -> Runner<'a> {
        let mut opts = opts.clone();
        opts.allow_service = false;
        opts.forbid_service = true;
        opts.no_cache = true;
        opts.initial_bindings.clear();
        // the template's prefixes first, then the dataset's (C20)
        let mut prefixes = template.prefixes.clone();
        if let Some(l) = lookup {
            opts.graphs = l.graphs.clone();
            for (p, ns) in &l.prefixes {
                if !prefixes.iter().any(|(q, _)| q == p) {
                    prefixes.push((p.clone(), ns.clone()));
                }
            }
        }
        opts.extensions = Some(tarql_functions(prefixes));
        Runner {
            template,
            snap: match lookup {
                Some(l) => l.snapshot.clone(),
                None => Store::in_memory(Default::default()).snapshot(),
            },
            opts,
            batch: 0,
            part,
        }
    }

    /// Evaluate one batch: `rows` bound to `vars`. Blank nodes are relabelled so that
    /// no two batches share one.
    pub fn run(
        &mut self,
        vars: &[Variable],
        rows: Vec<Vec<Option<GroundTerm>>>,
        sink: &mut dyn FnMut(&Triple) -> Result<()>,
    ) -> Result<u64> {
        self.batch += 1;
        let values = GraphPattern::Values {
            variables: vars.to_vec(),
            bindings: rows,
        };
        let mut n = 0;
        for i in 0..self.template.queries.len() {
            let q = self.template.with_values(i, values.clone());
            let r = sparkles_core::sparql::execute_query(self.snap.clone(), &q, &self.opts, 0.0)?;
            let (p, b) = (self.part, self.batch);
            // Each separately admitted relabelled payload remains live through
            // the complete borrowed callback; no query-owned Triple is detached.
            for triple in r.triples() {
                let value = r.output_budget().relabel_graph_triple(triple, p, b, i)?;
                let Term::Triple(triple) = value.as_term() else {
                    unreachable!("credited triple")
                };
                sink(triple)?;
                n += 1;
            }
        }
        Ok(n)
    }
}

/// Recover a stored blank node from the engine's own template output.
/// The output budget prefixes labels with the part, batch and query so
/// generated nodes stay fresh. Only an exact stored label after that prefix
/// denotes a lookup. This is never a parser for user-supplied RDF labels.
pub fn lookup_id(node: &oxrdf::BlankNode) -> Option<sparkles_core::id::Id> {
    let mut rest = node.as_str().strip_prefix('t')?;
    for separator in ['b', 'q', 'x'] {
        let (index, suffix) = rest.split_once(separator)?;
        if index.is_empty() || !index.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        rest = suffix;
    }
    sparkles_core::store::parse_bnode_label(rest)
}

/// Put `values` in the place of the [`ROWS`] block of `p`.
fn put_rows(p: &mut GraphPattern, values: GraphPattern) {
    if is_rows(p) {
        *p = values;
    } else if let Some(next) = toward_rows(p) {
        put_rows(next, values);
    }
}

/// Make the triples of the WHERE clause's group that only FILTERs separate one basic graph
/// pattern, as the parser does without a leading block. It joins the block with the group's
/// first triples, and the later ones then stand in joins of their own, where a blank node
/// that both name would no longer join them.
fn join_triples(p: &mut GraphPattern) {
    if let Some(next) = toward_rows(p) {
        join_triples(next);
    }
    if let GraphPattern::Join { left, right } = p
        && let GraphPattern::Bgp { patterns: later } = &mut **right
        && let GraphPattern::Join {
            left: block,
            right: first,
        } = &mut **left
        && is_rows(block)
        && let GraphPattern::Bgp { patterns } = &mut **first
    {
        patterns.append(later);
        let joined = std::mem::take(&mut **left);
        *p = joined;
    }
}

fn is_rows(p: &GraphPattern) -> bool {
    matches!(p, GraphPattern::Values { variables, .. }
        if matches!(variables.as_slice(), [v] if v.as_str() == ROWS))
}

/// The operand of `p` that starts with the [`ROWS`] block when `p` does: the left or the
/// inner one of each operator that the parser builds from left to right over the elements
/// of a group, and the operand of a solution modifier. The other operators are elements of
/// a group, which stand after the block. The match has no wildcard arm, so that a new
/// operator is placed before this compiles.
fn toward_rows(p: &mut GraphPattern) -> Option<&mut GraphPattern> {
    match p {
        GraphPattern::Join { left, .. }
        | GraphPattern::LeftJoin { left, .. }
        | GraphPattern::Lateral { left, .. }
        | GraphPattern::Minus { left, .. }
        | GraphPattern::SemiJoin { left, .. }
        | GraphPattern::AntiJoin { left, .. } => Some(left),
        GraphPattern::Filter { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::Assign { inner, .. }
        | GraphPattern::Unfold { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Group { inner, .. } => Some(inner),
        GraphPattern::Bgp { .. }
        | GraphPattern::Path { .. }
        | GraphPattern::Union { .. }
        | GraphPattern::Graph { .. }
        | GraphPattern::Service { .. }
        | GraphPattern::Values { .. } => None,
    }
}

/// Whether `p` uses SERVICE anywhere, the patterns inside its expressions included.
fn uses_service(p: &GraphPattern) -> bool {
    sparkles_core::sparql::visit_graph_patterns(p, |p| match p {
        GraphPattern::Service { .. } => Err(()),
        _ => Ok(()),
    })
    .is_err()
}

fn declared_prefixes(text: &str) -> Vec<(String, String)> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"(?i)\bPREFIX\s+([A-Za-z][\w.-]*)?:\s*<([^>\s]*)>").expect("a regex")
    });
    re.captures_iter(text)
        .map(|c| {
            (
                c.get(1).map_or("", |m| m.as_str()).to_string(),
                c[2].to_string(),
            )
        })
        .collect()
}

/// The SPARQL variable for a column: its name with every character a variable name
/// cannot hold replaced by `_`.
pub fn var_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || (!c.is_ascii() && c.is_alphanumeric()) {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() || Variable::new(s.as_str()).is_err() {
        "_".into()
    } else {
        s
    }
}

/// Tarql's names for the columns of a table without a header: `a` … `z`, `aa`, `ab` ….
pub fn letter_name(i: usize) -> String {
    let mut n = i + 1;
    let mut s = Vec::new();
    while n > 0 {
        n -= 1;
        s.push(b'a' + (n % 26) as u8);
        n /= 26;
    }
    s.reverse();
    String::from_utf8(s).expect("ASCII")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(var_name("Person ID"), "Person_ID");
        assert_eq!(var_name("née"), "née");
        assert_eq!(var_name("a-b.c"), "a_b_c");
        assert_eq!(letter_name(0), "a");
        assert_eq!(letter_name(25), "z");
        assert_eq!(letter_name(26), "aa");
        assert_eq!(letter_name(27), "ab");
    }

    #[test]
    fn refusals() {
        for q in [
            "SELECT * WHERE {}",
            "CONSTRUCT { ?s ?p ?o } FROM <http://e/g> WHERE { BIND(1 AS ?o) }",
            "CONSTRUCT { ?s ?p ?o } WHERE { BIND(1 AS ?o) } LIMIT 10",
            "CONSTRUCT { ?s ?p ?o } WHERE { BIND(1 AS ?o) } ORDER BY ?o",
            "CONSTRUCT { ?s ?p ?o } WHERE { SERVICE <http://e/sparql> { ?s ?p ?o } }",
            "CONSTRUCT { ?s ?p ?o } WHERE { BIND(1 AS ?o) } GROUP BY ?o",
            "CONSTRUCT { ?s ?p ?o } WHERE { BIND(1 AS ?o) } GROUP BY ?o HAVING(COUNT(*) > 1)",
            "CONSTRUCT { ?s ?p ?o } WHERE { BIND(1 AS ?o) } GROUP BY ?o VALUES ?o { 1 }",
        ] {
            assert!(Template::parse(q, None).is_err(), "{q}");
        }
        let t = Template::parse(
            "PREFIX ex: <http://e/>\nprefix : <http://d/> CONSTRUCT { ?s ex:p ?o } WHERE { BIND(1 AS ?o) }",
            None,
        )
        .unwrap();
        assert_eq!(
            t.prefixes(),
            [
                ("ex".to_string(), "http://e/".to_string()),
                (String::new(), "http://d/".to_string())
            ]
        );
    }
}

#[cfg(test)]
mod walker_tests {
    use super::*;

    /// SERVICE is refused in every operator and every expression position.
    #[test]
    fn service_is_refused_wherever_it_stands() {
        let s = "{ SERVICE SILENT <http://e/sparql> { ?a ?b ?c } }";
        for w in [
            s.to_string(),
            format!("OPTIONAL {s}"),
            format!("OPTIONAL {{ ?x ?y ?z FILTER EXISTS {s} }}"),
            format!("{{}} UNION {s}"),
            format!("MINUS {s}"),
            format!("LATERAL {s}"),
            format!("SEMIJOIN {s}"),
            format!("ANTIJOIN {s}"),
            format!("GRAPH ?g {s}"),
            format!("FILTER EXISTS {s}"),
            format!("FILTER(1 IN (2, IF(NOT EXISTS {s}, 1, 2)))"),
            format!("FILTER EXISTS {{ FILTER EXISTS {s} }}"),
            format!("BIND(EXISTS {s} AS ?x)"),
            format!("LET(?x := EXISTS {s})"),
            format!("UNFOLD(COALESCE(EXISTS {s}) AS ?x)"),
            format!("{{ SELECT ?a {s} LIMIT 1 }}"),
            format!("{{ SELECT ?a {{ ?a ?b ?c }} ORDER BY (EXISTS {s}) }}"),
            format!("{{ SELECT (SUM(IF(EXISTS {s}, 1, 0)) AS ?n) {{ ?a ?b ?c }} }}"),
            format!("{{ SELECT (FOLD(?a, EXISTS {s}) AS ?n) {{ ?a ?b ?c }} }}"),
            format!("{{ SELECT (FOLD(?a ORDER BY EXISTS {s}) AS ?n) {{ ?a ?b ?c }} }}"),
            format!("{{ SELECT ?a {{ ?a ?b ?c }} GROUP BY ?a HAVING(EXISTS {s}) }}"),
        ] {
            let q = format!("CONSTRUCT {{ <urn:s> <urn:p> ?o }} WHERE {{ BIND(1 AS ?o) {w} }}");
            let e = Template::parse(&q, None).err().expect(&q).to_string();
            assert!(e.contains("SERVICE"), "{q}: {e}");
        }
    }

    /// The rows stand where a VALUES block written first in the WHERE clause stands: the
    /// two queries are the same, but for the basic graph patterns that such a block splits.
    #[test]
    fn rows_stand_where_a_leading_values_block_does() {
        let block = "VALUES ?id { \"1\" \"2\" }";
        // the parser names an aggregate's variable at random
        let random = regex::Regex::new("name: \"[0-9a-f]{20,32}\"").unwrap();
        for w in [
            "",
            "?s ?p ?id",
            "?s ?p ?id . FILTER(?id > 1) BIND(1 AS ?x)",
            "?s <urn:p>+ ?id",
            "BIND(?id AS ?x)",
            "LET(?x := ?id)",
            "UNFOLD(?id AS ?x)",
            "UNFOLD(?id AS ?x, ?y) LET(?z := ?y) BIND(?z AS ?w)",
            "LATERAL { BIND(?id AS ?x) }",
            "SEMIJOIN { ?id ?p ?o }",
            "ANTIJOIN { ?id ?p ?o } BIND(?id AS ?x)",
            "MINUS { ?id ?p ?o } LET(?x := ?id)",
            "OPTIONAL { ?id ?p ?o FILTER(?o > ?id) } LATERAL { ?o ?q ?r }",
            "{ BIND(?id AS ?x) }",
            "{ LET(?x := ?id) } LATERAL { BIND(?id AS ?y) }",
            "{ BIND(?id AS ?x) } UNION { BIND(?id AS ?x) }",
            "GRAPH ?g { ?id ?p ?o }",
            "{ SELECT ?id (COUNT(*) AS ?n) { ?id ?p ?o } GROUP BY ?id ORDER BY ?n LIMIT 3 }",
            "VALUES ?x { 1 } FILTER(?x < ?id) FILTER EXISTS { ?id ?p ?x }",
        ] {
            let t = Template::parse(&format!("CONSTRUCT {{ ?x ?y ?id }} WHERE {{ {w} }}"), None)
                .unwrap_or_else(|e| panic!("{w}: {e}"));
            let written = format!("CONSTRUCT {{ ?x ?y ?id }} WHERE {{ {block} {w} }}");
            let written = sparkles_core::sparql::parse_query(&written, None, &[]).unwrap();
            let mut values = None;
            let Query::Construct { pattern, .. } = &written else {
                panic!("a CONSTRUCT")
            };
            sparkles_core::sparql::visit_graph_patterns(pattern, |p| {
                if let GraphPattern::Values { variables, .. } = p
                    && variables[0].as_str() == "id"
                {
                    values = Some(p.clone());
                }
                Ok::<(), ()>(())
            })
            .unwrap();
            let sorted = |mut q: Query| {
                if let Query::Construct {
                    pattern: GraphPattern::Project { variables, .. },
                    ..
                } = &mut q
                {
                    variables.sort();
                }
                q
            };
            let shown = |q: Query| {
                let q = format!("{:?}", sorted(q));
                random.replace_all(&q, "name: random").into_owned()
            };
            assert_eq!(
                shown(t.with_values(0, values.unwrap())),
                shown(written),
                "{w}"
            );
        }
    }

    /// Triples on both sides of a FILTER stay one basic graph pattern, which their blank
    /// nodes are scoped to.
    #[test]
    fn the_rows_do_not_split_a_basic_graph_pattern() {
        let t = Template::parse(
            "CONSTRUCT { ?s ?p ?id } WHERE { ?s ?p _:b FILTER(?s != ?p) _:b ?q ?id FILTER(?p != ?q) ?id ?r _:b }",
            None,
        )
        .unwrap();
        let q = t.with_values(
            0,
            GraphPattern::Values {
                variables: vec![Variable::new_unchecked("id")],
                bindings: vec![],
            },
        );
        let Query::Construct { pattern, .. } = &q else {
            panic!("a CONSTRUCT")
        };
        let mut sizes = Vec::new();
        sparkles_core::sparql::visit_graph_patterns(pattern, |p| {
            if let GraphPattern::Bgp { patterns } = p {
                sizes.push(patterns.len());
            }
            Ok::<(), ()>(())
        })
        .unwrap();
        assert_eq!(sizes, [3]);
        assert!(!format!("{q:?}").contains(ROWS));
    }
}

#[cfg(test)]
mod graph_template_tests {
    #[test]
    fn graph_blocks_in_the_template_are_refused() {
        let e = super::Template::parse(
            "CONSTRUCT { GRAPH <http://ex.org/g> { ?s <http://ex.org/p> ?o } } WHERE {}",
            None,
        )
        .err()
        .expect("refused")
        .to_string();
        assert!(e.contains("GRAPH"), "{e}");
    }
}

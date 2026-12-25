//! W3C SPARQL 1.0 / 1.1 conformance suites (from the Apache Jena checkout, which vendors
//! github.com/w3c/rdf-tests).
//!
//! Set `SPARKLES_W3C_DIR` to the `rdf-tests-cg/sparql` directory, otherwise
//! `../../../apache/jena/jena-arq/testing/rdf-tests-cg/sparql` relative to the workspace
//! is used; the tests are skipped when neither exists. `SPARKLES_W3C_VERBOSE=1` prints
//! every failure; `SPARKLES_W3C_FILTER=substr` restricts to matching test IRIs.
//! Failures listed in `tests/w3c-known-failures.txt` do not fail the run.
//!
//! With the feature `geo` the same harness runs Oxigraph's GeoSPARQL tests, vendored in
//! `testsuite/geosparql/oxigraph` (so never skipped).
//!
//! The query evaluation tests also run through streaming cursors at several batch
//! sizes, compared with the expected results in the same way, and eagerly with an
//! empty extension registry installed. The `streaming_` tests run every query
//! evaluation suite as `execution=streaming` runs a query, through cursors of the
//! server's default 4,096 rows (`mise run test:w3c:streaming`, ROADMAP item 470). A cursor pass first opens each query with the
//! policy that refuses eager fallback. A query that needs fallback is counted in the
//! pass's summary and then runs with fallback allowed, so it is still checked.
//! `SPARKLES_W3C_SPILL=plain` or `encrypted` gives cursor query passes a 1 MiB
//! memory budget and a private spill directory per query. Eager passes keep their
//! ordinary options as an unlimited reference.
//! `SPARKLES_W3C_AGGREGATE_ERRORS=jena|sparkles|spec` runs every query and update under
//! that reading of errors in aggregates (`mise run test:w3c:aggregate-errors` runs the
//! two that are not the default); without it they run under the default, `jena`.

use oxrdf::dataset::CanonicalizationAlgorithm;
use oxrdf::vocab::rdf;
use oxrdf::{Dataset, Graph, NamedNode, NamedOrBlankNode, Quad, Term, TermRef};
use sparesults::{QueryResultsFormat, QueryResultsParser, SliceQueryResultsParserOutput};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{
    CursorOptions, FallbackPolicy, QueryExecution, QueryKind, QueryOptions, query_cursor,
};
use sparkles_core::store::{Store, StoreOptions};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

// The test-only reference evaluator (roadmap item 512). Its mode runs the query
// evaluation tests through it instead of through the engine.
#[path = "support/reference/mod.rs"]
mod reference;

const MF: &str = "http://www.w3.org/2001/sw/DataAccess/tests/test-manifest#";
const QT: &str = "http://www.w3.org/2001/sw/DataAccess/tests/test-query#";
const UT: &str = "http://www.w3.org/2009/sparql/tests/test-update#";
const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";

fn nn(s: &str) -> NamedNode {
    NamedNode::new_unchecked(s)
}

fn suite_dir() -> Option<PathBuf> {
    let p = std::env::var("SPARKLES_W3C_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../../apache/jena/jena-arq/testing/rdf-tests-cg/sparql")
        });
    p.exists().then_some(p)
}

fn url_to_path(u: &str) -> PathBuf {
    PathBuf::from(u.strip_prefix("file://").unwrap_or(u))
}

fn path_to_url(p: &Path) -> String {
    format!(
        "file://{}",
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .display()
    )
}

fn load_graph(url: &str) -> Graph {
    let path = url_to_path(url);
    let (fmt, _) = sparkles_core::io::format_for_path(&path).unwrap_or((RdfFormat::Turtle, None));
    let parser = oxrdfio::RdfParser::from_format(fmt)
        .with_base_iri(url)
        .unwrap();
    let data = std::fs::read(&path).unwrap_or_default();
    parser
        .for_slice(&data)
        .filter_map(Result::ok)
        .map(|q| oxrdf::Triple::new(q.subject, q.predicate, q.object))
        .collect()
}

struct Manifest {
    g: Graph,
}

impl Manifest {
    fn obj(&self, s: &NamedOrBlankNode, p: &str) -> Option<Term> {
        self.g
            .object_for_subject_predicate(s, &nn(p))
            .map(|t| t.into_owned())
    }
    fn objs(&self, s: &NamedOrBlankNode, p: &str) -> Vec<Term> {
        self.g
            .objects_for_subject_predicate(s, &nn(p))
            .map(|t| t.into_owned())
            .collect()
    }
    fn list(&self, head: Term) -> Vec<Term> {
        let mut out = Vec::new();
        let mut cur = head;
        while let Some(node) = as_subject(&cur) {
            let Some(first) = self.obj(&node, rdf::FIRST.as_str()) else {
                break;
            };
            out.push(first);
            match self.obj(&node, rdf::REST.as_str()) {
                Some(n) => cur = n,
                None => break,
            }
        }
        out
    }
}

fn as_subject(t: &Term) -> Option<NamedOrBlankNode> {
    match t {
        Term::NamedNode(n) => Some(n.clone().into()),
        Term::BlankNode(b) => Some(b.clone().into()),
        _ => None,
    }
}

fn iri(t: &Term) -> String {
    match t {
        Term::NamedNode(n) => n.as_str().to_string(),
        t => t.to_string(),
    }
}

#[derive(Debug)]
struct TestCase {
    id: String,
    kind: String,
    entry: NamedOrBlankNode,
}

fn collect_tests(manifest_url: &str, out: &mut Vec<(TestCase, std::rc::Rc<Manifest>)>) {
    let m = std::rc::Rc::new(Manifest {
        g: load_graph(manifest_url),
    });
    // the manifest node is usually the document itself, but may be any mf:Manifest
    let mut roots: Vec<NamedOrBlankNode> =
        m.g.subjects_for_predicate_object(rdf::TYPE, &nn(&format!("{MF}Manifest")))
            .map(|s| s.into_owned())
            .collect();
    if roots.is_empty() {
        roots.push(nn(manifest_url).into());
    }
    for root in &roots {
        collect_manifest(&m, root, out);
    }
}

fn collect_manifest(
    m: &std::rc::Rc<Manifest>,
    root: &NamedOrBlankNode,
    out: &mut Vec<(TestCase, std::rc::Rc<Manifest>)>,
) {
    for inc in m.objs(root, &format!("{MF}include")) {
        for i in m.list(inc) {
            collect_tests(&iri(&i), out);
        }
    }
    for entries in m.objs(root, &format!("{MF}entries")) {
        for e in m.list(entries) {
            let Some(s) = as_subject(&e) else { continue };
            let kind = m
                .obj(&s, rdf::TYPE.as_str())
                .map(|t| iri(&t))
                .unwrap_or_default();
            out.push((
                TestCase {
                    id: iri(&e),
                    kind: kind.rsplit('#').next().unwrap_or_default().to_string(),
                    entry: s,
                },
                m.clone(),
            ));
        }
    }
}

// -------------------------------------------------------------- comparison ------

thread_local! {
    /// Compare literals by their exact lexical form, as the reference mode does, except
    /// for numbers and composite literals. Jena writes a composite literal's map entries
    /// in hash order.
    static EXACT_LITERALS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Equality of two numeric literals of datatype `dt` by value, without the engine; `None`
/// for another datatype. SPARQL leaves the lexical form of a computed number to the
/// implementation, so the exact comparison of the reference mode compares numbers by
/// value.
fn numeric_eq(dt: &str, x: &str, y: &str) -> Option<bool> {
    use std::str::FromStr;
    let local = dt.strip_prefix("http://www.w3.org/2001/XMLSchema#")?;
    Some(match local {
        "double" => {
            let (p, q) = (
                oxsdatatypes::Double::from_str(x),
                oxsdatatypes::Double::from_str(y),
            );
            matches!((p, q), (Ok(p), Ok(q)) if p.is_identical_with(q))
        }
        "float" => {
            let (p, q) = (
                oxsdatatypes::Float::from_str(x),
                oxsdatatypes::Float::from_str(y),
            );
            matches!((p, q), (Ok(p), Ok(q)) if p.is_identical_with(q))
        }
        "decimal" | "integer" | "long" | "int" | "short" | "byte" | "nonNegativeInteger"
        | "positiveInteger" | "nonPositiveInteger" | "negativeInteger" | "unsignedLong"
        | "unsignedInt" | "unsignedShort" | "unsignedByte" => {
            let (p, q) = (
                oxsdatatypes::Decimal::from_str(x),
                oxsdatatypes::Decimal::from_str(y),
            );
            matches!((p, q), (Ok(p), Ok(q)) if p == q)
        }
        _ => return None,
    })
}

/// Literal equality modulo canonical lexical forms (Jena's harness compares by value).
/// The reference mode compares exactly, except for numbers and composite literals.
fn term_eq(a: &Term, b: &Term) -> bool {
    if a == b {
        return true;
    }
    let exact = EXACT_LITERALS.with(|c| c.get());
    if exact
        && let (Term::Literal(x), Term::Literal(y)) = (a, b)
        && x.datatype() == y.datatype()
        && let Some(eq) = numeric_eq(x.datatype().as_str(), x.value(), y.value())
    {
        return eq;
    }
    match (a, b) {
        (Term::Literal(x), Term::Literal(y))
            if x.datatype() == y.datatype()
                && x.language() == y.language()
                && (!exact || sparkles_core::sparql::cdt::is_cdt(x.datatype().as_str())) =>
        {
            let (vx, vy) = (
                sparkles_core::sparql::value::Value::from_literal(x),
                sparkles_core::sparql::value::Value::from_literal(y),
            );
            // composite literals (cdt:List, cdt:Map) compare by value too: Jena writes a
            // map's entries in hash order
            let known = match &vx {
                sparkles_core::sparql::value::Value::Other { dt, .. } => {
                    sparkles_core::sparql::cdt::is_cdt(dt)
                }
                _ => true,
            };
            known && sparkles_core::sparql::value::equals(&vx, &vy).unwrap_or(false)
        }
        _ => false,
    }
}

type Row = Vec<Option<Term>>;

/// Multiset equality of solution sequences with blank-node isomorphism (backtracking).
fn solutions_match(expected: &[Row], actual: &[Row], ordered: bool) -> bool {
    if expected.len() != actual.len() {
        return false;
    }
    fn cell_match(
        e: &Option<Term>,
        a: &Option<Term>,
        map: &mut BTreeMap<String, String>,
        rev: &mut BTreeMap<String, String>,
    ) -> Option<Vec<String>> {
        match (e, a) {
            (None, None) => Some(Vec::new()),
            (Some(x), Some(y)) => term_match(x, y, map, rev),
            _ => None,
        }
    }
    /// Term equality with blank-node mapping, recursing into RDF 1.2 triple terms.
    fn term_match(
        e: &Term,
        a: &Term,
        map: &mut BTreeMap<String, String>,
        rev: &mut BTreeMap<String, String>,
    ) -> Option<Vec<String>> {
        match (e, a) {
            (Term::BlankNode(x), Term::BlankNode(y)) => {
                let (x, y) = (x.as_str().to_string(), y.as_str().to_string());
                match (map.get(&x), rev.get(&y)) {
                    (Some(m), _) if *m == y => Some(Vec::new()),
                    (None, None) => {
                        map.insert(x.clone(), y.clone());
                        rev.insert(y, x.clone());
                        Some(vec![x])
                    }
                    _ => None,
                }
            }
            (Term::Triple(x), Term::Triple(y)) => {
                let mut added = Vec::new();
                let parts = [
                    (Term::from(x.subject.clone()), Term::from(y.subject.clone())),
                    (
                        Term::NamedNode(x.predicate.clone()),
                        Term::NamedNode(y.predicate.clone()),
                    ),
                    (x.object.clone(), y.object.clone()),
                ];
                for (p, q) in &parts {
                    match term_match(p, q, map, rev) {
                        Some(n) => added.extend(n),
                        None => {
                            undo(&added, map, rev);
                            return None;
                        }
                    }
                }
                Some(added)
            }
            (x, y) if term_eq(x, y) => Some(Vec::new()),
            _ => None,
        }
    }
    fn row_match(
        e: &Row,
        a: &Row,
        map: &mut BTreeMap<String, String>,
        rev: &mut BTreeMap<String, String>,
    ) -> Option<Vec<String>> {
        let mut added = Vec::new();
        for (x, y) in e.iter().zip(a) {
            match cell_match(x, y, map, rev) {
                Some(n) => added.extend(n),
                None => {
                    undo(&added, map, rev);
                    return None;
                }
            }
        }
        Some(added)
    }
    fn undo(
        added: &[String],
        map: &mut BTreeMap<String, String>,
        rev: &mut BTreeMap<String, String>,
    ) {
        for x in added {
            if let Some(y) = map.remove(x) {
                rev.remove(&y);
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn search(
        i: usize,
        e: &[Row],
        a: &[Row],
        used: &mut [bool],
        map: &mut BTreeMap<String, String>,
        rev: &mut BTreeMap<String, String>,
        ordered: bool,
        budget: &mut usize,
    ) -> bool {
        if i == e.len() {
            return true;
        }
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        let range: Vec<usize> = if ordered {
            vec![i]
        } else {
            (0..a.len()).collect()
        };
        for j in range {
            if used[j] {
                continue;
            }
            if let Some(added) = row_match(&e[i], &a[j], map, rev) {
                used[j] = true;
                if search(i + 1, e, a, used, map, rev, ordered, budget) {
                    return true;
                }
                used[j] = false;
                undo(&added, map, rev);
            }
        }
        false
    }
    let mut used = vec![false; actual.len()];
    let mut budget = 2_000_000;
    search(
        0,
        expected,
        actual,
        &mut used,
        &mut BTreeMap::new(),
        &mut BTreeMap::new(),
        ordered,
        &mut budget,
    )
}

#[allow(clippy::large_enum_variant)]
enum Expected {
    Boolean(bool),
    Solutions(Vec<String>, Vec<Row>),
    Graph(Dataset),
}

fn parse_expected(url: &str) -> Result<Expected, String> {
    let path = url_to_path(url);
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let fmt = match ext {
        "srx" => Some(QueryResultsFormat::Xml),
        "srj" => Some(QueryResultsFormat::Json),
        "tsv" => Some(QueryResultsFormat::Tsv),
        "csv" => return Err("csv results not compared".into()),
        _ => None,
    };
    let data = std::fs::read(&path).map_err(|e| e.to_string())?;
    match fmt {
        Some(f) => match QueryResultsParser::from_format(f)
            .for_slice(&data)
            .map_err(|e| e.to_string())?
        {
            SliceQueryResultsParserOutput::Boolean(b) => Ok(Expected::Boolean(b)),
            SliceQueryResultsParserOutput::Solutions(s) => {
                let vars: Vec<String> = s
                    .variables()
                    .iter()
                    .map(|v| v.as_str().to_string())
                    .collect();
                let mut rows = Vec::new();
                for sol in s {
                    let sol = sol.map_err(|e| e.to_string())?;
                    rows.push(vars.iter().map(|v| sol.get(v.as_str()).cloned()).collect());
                }
                Ok(Expected::Solutions(vars, rows))
            }
        },
        None => {
            let g = load_graph(url);
            if let Some(rs) = parse_rdf_result_set(&g) {
                return Ok(rs);
            }
            let mut d = Dataset::new();
            for t in g.iter() {
                d.insert(t.in_graph(oxrdf::GraphNameRef::DefaultGraph));
            }
            Ok(Expected::Graph(d))
        }
    }
}

/// DAWG result sets expressed in RDF (`rs:ResultSet`).
fn parse_rdf_result_set(g: &Graph) -> Option<Expected> {
    const RS: &str = "http://www.w3.org/2001/sw/DataAccess/tests/result-set#";
    let rs_type = nn(&format!("{RS}ResultSet"));
    let root = g
        .subjects_for_predicate_object(rdf::TYPE, &rs_type)
        .next()?
        .into_owned();
    let m = Manifest { g: g.clone() };
    if let Some(Term::Literal(b)) = m.obj(&root, &format!("{RS}boolean")) {
        return Some(Expected::Boolean(b.value() == "true"));
    }
    let lit = |t: Term| match t {
        Term::Literal(l) => l.value().to_string(),
        t => iri(&t),
    };
    let vars: Vec<String> = m
        .objs(&root, &format!("{RS}resultVariable"))
        .into_iter()
        .map(lit)
        .collect();
    let mut rows = Vec::new();
    for sol in m.objs(&root, &format!("{RS}solution")) {
        let sol = as_subject(&sol)?;
        // an ordered result set numbers its solutions with `rs:index`
        let index = match m.obj(&sol, &format!("{RS}index")) {
            Some(Term::Literal(l)) => l.value().parse::<u64>().ok(),
            _ => None,
        };
        let mut row: Row = vec![None; vars.len()];
        for b in m.objs(&sol, &format!("{RS}binding")) {
            let b = as_subject(&b)?;
            let var = m.obj(&b, &format!("{RS}variable")).map(lit)?;
            let val = m.obj(&b, &format!("{RS}value"))?;
            if let Some(i) = vars.iter().position(|v| *v == var) {
                row[i] = Some(val);
            }
        }
        rows.push((index, row));
    }
    rows.sort_by_key(|(index, _)| *index);
    let rows = rows.into_iter().map(|(_, row)| row).collect();
    Some(Expected::Solutions(vars, rows))
}

fn canon(mut d: Dataset) -> Dataset {
    d.canonicalize(CanonicalizationAlgorithm::Unstable);
    d
}

/// Graph equality with value-based literal comparison (after bnode canonicalization).
fn datasets_match(expected: Dataset, actual: Dataset) -> bool {
    let (e, a) = (canon(expected), canon(actual));
    if e == a {
        return true;
    }
    if e.len() != a.len() {
        return false;
    }
    // literal canonical-form differences (e.g. "1.0"^^xsd:decimal vs "1")
    let norm = |d: &Dataset| -> BTreeSet<String> {
        d.iter()
            .map(|q| {
                let o = match q.object {
                    TermRef::Literal(l) => {
                        let v = sparkles_core::sparql::value::Value::from_literal(&l.into_owned());
                        v.to_term().to_string()
                    }
                    t => t.to_string(),
                };
                format!("{} {} {} {}", q.subject, q.predicate, o, q.graph_name)
            })
            .collect()
    };
    norm(&e) == norm(&a)
}

// ------------------------------------------------------------------ running ------

fn load_store(
    m: &Manifest,
    action: &NamedOrBlankNode,
    data_p: &str,
    graph_p: &str,
    update: bool,
) -> Result<Store, String> {
    let store = Store::in_memory(StoreOptions::default());
    let mut sources = Vec::new();
    for d in m.objs(action, data_p) {
        let url = iri(&d);
        let mut s = Source::from_path(&url_to_path(&url), None).map_err(|e| e.to_string())?;
        s.base = Some(url);
        sources.push(s);
    }
    for g in m.objs(action, graph_p) {
        // query tests: graph IRI = file IRI; update tests: [ ut:graph <file> ; rdfs:label "name" ]
        let (file, name) = match (update, as_subject(&g)) {
            (true, Some(node)) => {
                let file = m
                    .obj(&node, &format!("{UT}graph"))
                    .map(|t| iri(&t))
                    .unwrap_or_default();
                let name = m
                    .obj(&node, RDFS_LABEL)
                    .map(|t| match t {
                        Term::Literal(l) => l.value().to_string(),
                        t => iri(&t),
                    })
                    .unwrap_or_else(|| file.clone());
                (file, name)
            }
            _ => (iri(&g), iri(&g)),
        };
        let mut s =
            Source::from_path(&url_to_path(&file), Some(nn(&name))).map_err(|e| e.to_string())?;
        s.base = Some(file);
        sources.push(s);
    }
    for s in sources {
        store.load(&[s]).map_err(|e| format!("loading data: {e}"))?;
    }
    Ok(store)
}

fn store_dataset(store: &Store) -> Dataset {
    let snap = store.snapshot();
    let mut d = Dataset::new();
    snap.for_each_quad(|q| {
        if let Some(q) = snap.quad_to_terms(q) {
            d.insert(&q);
        }
        Ok(())
    })
    .unwrap();
    d
}

/// How a suite runs its query evaluation tests.
#[derive(Clone, Copy, Default)]
struct Mode {
    /// Pull answers through a streaming cursor with this batch row cap.
    cursor: Option<usize>,
    /// Install an empty extension registry, which must not change any answer.
    registry: bool,
    /// Answer with the reference evaluator, which reads the test's data files itself.
    reference: bool,
}

impl Mode {
    fn eager() -> Mode {
        Mode::default()
    }

    /// `execution=streaming`: cursors with the default options of
    /// [`CursorOptions`], which the server uses for a streamed query.
    fn streaming() -> Mode {
        Mode {
            cursor: Some(CursorOptions::default().batch_rows),
            ..Mode::default()
        }
    }
}

thread_local! {
    /// Queries in the current cursor pass that needed eager fallback.
    static FALLBACKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A query's answer, from either execution mode.
struct Answer {
    kind: QueryKind,
    boolean: bool,
    vars: Vec<String>,
    rows: Vec<Row>,
    triples: Vec<oxrdf::Triple>,
}

fn eager_answer(store: &Store, qtext: &str, opts: &QueryOptions) -> Result<Answer, String> {
    let r = sparkles_core::sparql::query(store.snapshot(), qtext, opts)
        .map_err(|e| format!("error: {e}"))?;
    // Independent conformance answer, matching the cursor fixture's owned cells.
    let rows = r
        .rows()
        .map_err(|e| format!("error: {e}"))?
        .iter()
        .map(|row| row.values().to_vec())
        .collect();
    Ok(Answer {
        kind: r.kind,
        boolean: r.boolean,
        vars: r.variables().to_vec(),
        rows,
        triples: r.triples().to_vec(),
    })
}

fn cursor_answer(
    store: &Store,
    qtext: &str,
    opts: &QueryOptions,
    batch_rows: usize,
) -> Result<Answer, String> {
    let strict = CursorOptions {
        batch_rows,
        fallback: FallbackPolicy::RejectMaterialization,
        ..Default::default()
    };
    let execution = match query_cursor(store.snapshot(), qtext, opts, &strict) {
        Err(sparkles_core::Error::Unsupported(reason)) => {
            FALLBACKS.with(|n| n.set(n.get() + 1));
            // SPARKLES_W3C_FALLBACKS=1 lists the operator each fallback stops at.
            if std::env::var_os("SPARKLES_W3C_FALLBACKS").is_some() {
                eprintln!("fallback ({batch_rows} rows): {reason}");
            }
            let allowed = CursorOptions {
                fallback: FallbackPolicy::AllowMaterialization,
                ..strict
            };
            query_cursor(store.snapshot(), qtext, opts, &allowed)
        }
        other => other,
    }
    .map_err(|e| format!("error: {e}"))?;
    let mut answer = Answer {
        kind: execution.kind(),
        boolean: false,
        vars: Vec::new(),
        rows: Vec::new(),
        triples: Vec::new(),
    };
    match execution {
        QueryExecution::Select(mut cursor) => {
            answer.vars = cursor.variables().to_vec();
            while let Some(batch) = cursor.next_batch().map_err(|e| format!("error: {e}"))? {
                for i in 0..batch.len() {
                    answer.rows.push(
                        batch
                            .row(i)
                            .map_err(|e| format!("error: {e}"))?
                            .values()
                            .to_vec(),
                    );
                }
            }
        }
        QueryExecution::Graph(mut cursor) => {
            while let Some(batch) = cursor.next_batch().map_err(|e| format!("error: {e}"))? {
                answer.triples.extend(batch.quads().iter().map(|q| {
                    oxrdf::Triple::new(q.subject.clone(), q.predicate.clone(), q.object.clone())
                }));
            }
        }
        QueryExecution::Ask(result) => answer.boolean = result.value(),
        QueryExecution::Eager(_) => return Err("streaming execution returned eagerly".into()),
    }
    Ok(answer)
}

/// `t` with `f` applied to each blank node, also inside triple terms.
fn rename_term(t: Term, f: &dyn Fn(&oxrdf::BlankNode) -> oxrdf::BlankNode) -> Term {
    match t {
        Term::BlankNode(b) => Term::BlankNode(f(&b)),
        Term::Triple(t) => Term::Triple(Box::new(oxrdf::Triple {
            subject: match t.subject {
                NamedOrBlankNode::BlankNode(b) => NamedOrBlankNode::BlankNode(f(&b)),
                s => s,
            },
            predicate: t.predicate,
            object: rename_term(t.object, f),
        })),
        t => t,
    }
}

fn rename_quad(q: Quad, f: &dyn Fn(&oxrdf::BlankNode) -> oxrdf::BlankNode) -> Quad {
    Quad {
        subject: match q.subject {
            NamedOrBlankNode::BlankNode(b) => NamedOrBlankNode::BlankNode(f(&b)),
            s => s,
        },
        predicate: q.predicate,
        object: rename_term(q.object, f),
        graph_name: match q.graph_name {
            oxrdf::GraphName::BlankNode(b) => oxrdf::GraphName::BlankNode(f(&b)),
            g => g,
        },
    }
}

/// The answer of the reference evaluator, which parses the test's data files itself.
/// A query that it does not evaluate is an error that starts with `reference
/// unsupported`.
fn reference_answer(
    m: &Manifest,
    action: &NamedOrBlankNode,
    qurl: &str,
    qtext: &str,
) -> Result<Answer, String> {
    let mut quads = Vec::new();
    let mut read = |url: &str, forced: Option<oxrdf::GraphName>| -> Result<(), String> {
        let path = url_to_path(url);
        let (fmt, _) =
            sparkles_core::io::format_for_path(&path).unwrap_or((RdfFormat::Turtle, None));
        let data = std::fs::read(&path).map_err(|e| e.to_string())?;
        let parser = oxrdfio::RdfParser::from_format(fmt)
            .with_base_iri(url)
            .map_err(|e| e.to_string())?;
        // blank node labels belong to their document
        let file = quads.len();
        let rename = |b: &oxrdf::BlankNode| {
            oxrdf::BlankNode::new_unchecked(format!("f{file}{}", b.as_str()))
        };
        for q in parser.for_slice(&data) {
            let mut q = q.map_err(|e| e.to_string())?;
            q = rename_quad(q, &rename);
            if let Some(g) = &forced {
                q.graph_name = g.clone();
            }
            quads.push(q);
        }
        Ok(())
    };
    for d in m.objs(action, &format!("{QT}data")) {
        read(&iri(&d), None)?;
    }
    for g in m.objs(action, &format!("{QT}graphData")) {
        let url = iri(&g);
        read(&url, Some(oxrdf::GraphName::NamedNode(nn(&url))))?;
    }
    // the W3C suites test the specification's text, where Jena's reading differs
    let reference = reference::Reference::new(quads).with_spec_readings(true);
    match reference.run(qtext, Some(qurl)) {
        Err(reference::Error::Unsupported(why)) => Err(format!("reference unsupported: {why}")),
        Err(e) => Err(format!("error: {e}")),
        Ok(reference::Answer::Ask(b)) => Ok(Answer {
            kind: QueryKind::Ask,
            boolean: b,
            vars: Vec::new(),
            rows: Vec::new(),
            triples: Vec::new(),
        }),
        Ok(reference::Answer::Select { variables, rows }) => Ok(Answer {
            kind: QueryKind::Select,
            boolean: false,
            vars: variables,
            rows,
            triples: Vec::new(),
        }),
        Ok(reference::Answer::Graph(triples)) => Ok(Answer {
            kind: QueryKind::Construct,
            boolean: false,
            vars: Vec::new(),
            rows: Vec::new(),
            triples,
        }),
    }
}

fn engine_answer(
    m: &Manifest,
    action: &NamedOrBlankNode,
    qurl: &str,
    qtext: &str,
    mode: Mode,
) -> Result<Answer, String> {
    let qurl = qurl.to_string();
    let store = load_store(
        m,
        action,
        &format!("{QT}data"),
        &format!("{QT}graphData"),
        false,
    )?;
    let spill_mode = std::env::var("SPARKLES_W3C_SPILL").ok();
    let spill_dir = if mode.cursor.is_some() && spill_mode.is_some() {
        Some(tempfile::tempdir().map_err(|e| e.to_string())?)
    } else {
        None
    };
    let mut opts = QueryOptions {
        base_iri: Some(qurl.clone()),
        timeout: Some(std::time::Duration::from_secs(20)),
        aggregate_errors: aggregate_errors()?,
        extensions: mode
            .registry
            .then(|| sparkles_core::sparql::extensions::ExtensionRegistry::builder().build()),
        ..Default::default()
    };
    if let Some(dir) = &spill_dir {
        let encrypted = match spill_mode.as_deref() {
            Some("plain") => false,
            Some("encrypted") => true,
            _ => return Err("SPARKLES_W3C_SPILL must be plain or encrypted".into()),
        };
        opts.max_memory_bytes = Some(1 << 20);
        opts.spill = Some(
            sparkles_core::spill::Spill::open(&sparkles_core::spill::SpillOptions {
                dir: dir.path().to_owned(),
                max_bytes: 128 << 20,
                query_bytes: 128 << 20,
                min_free_bytes: 0,
                encrypted,
            })
            .map_err(|e| e.to_string())?,
        );
    }
    match mode.cursor {
        Some(batch_rows) => cursor_answer(&store, qtext, &opts, batch_rows),
        None => eager_answer(&store, qtext, &opts),
    }
}

fn run_query_test(t: &TestCase, m: &Manifest, mode: Mode) -> Result<(), String> {
    let action = as_subject(&m.obj(&t.entry, &format!("{MF}action")).ok_or("no action")?)
        .ok_or("bad action")?;
    let qurl = iri(&m.obj(&action, &format!("{QT}query")).ok_or("no query")?);
    let qtext = std::fs::read_to_string(url_to_path(&qurl)).map_err(|e| e.to_string())?;
    let result_url = iri(&m.obj(&t.entry, &format!("{MF}result")).ok_or("no result")?);
    let expected = parse_expected(&result_url)?;
    let r = if mode.reference {
        reference_answer(m, &action, &qurl, &qtext)?
    } else {
        engine_answer(m, &action, &qurl, &qtext, mode)?
    };
    match (expected, r.kind) {
        (Expected::Boolean(b), QueryKind::Ask) => {
            if b == r.boolean {
                Ok(())
            } else {
                Err(format!("expected {b}, got {}", r.boolean))
            }
        }
        (Expected::Solutions(vars, rows), QueryKind::Select) => {
            let actual: Vec<Row> = r
                .rows
                .iter()
                .map(|row| {
                    vars.iter()
                        .map(|v| {
                            r.vars
                                .iter()
                                .position(|x| x == v)
                                .and_then(|c| row[c].clone())
                        })
                        .collect()
                })
                .collect();
            let ordered = mode.reference && qtext.to_ascii_uppercase().contains("ORDER BY");
            EXACT_LITERALS.with(|c| c.set(mode.reference));
            if solutions_match(&rows, &actual, ordered) {
                Ok(())
            } else {
                let show = |rows: &[Row]| {
                    rows.iter()
                        .take(12)
                        .map(|r| {
                            r.iter()
                                .map(|c| c.as_ref().map_or("-".into(), |t| t.to_string()))
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .collect::<Vec<_>>()
                        .join("\n      ")
                };
                Err(format!(
                    "solutions differ ({} expected, {} actual)\n    expected:\n      {}\n    actual:\n      {}",
                    rows.len(),
                    actual.len(),
                    show(&rows),
                    show(&actual)
                ))
            }
        }
        (Expected::Graph(g), QueryKind::Construct | QueryKind::Describe) => {
            let mut d = Dataset::new();
            for t in &r.triples {
                d.insert(t.as_ref().in_graph(oxrdf::GraphNameRef::DefaultGraph));
            }
            if datasets_match(g, d) {
                Ok(())
            } else {
                Err(format!("graph differs ({} triples)", r.triples.len()))
            }
        }
        (_, k) => Err(format!("result kind mismatch ({k:?})")),
    }
}

fn run_update_test(t: &TestCase, m: &Manifest) -> Result<(), String> {
    let action = as_subject(&m.obj(&t.entry, &format!("{MF}action")).ok_or("no action")?)
        .ok_or("bad action")?;
    let uurl = iri(&m
        .obj(&action, &format!("{UT}request"))
        .ok_or("no request")?);
    let utext = std::fs::read_to_string(url_to_path(&uurl)).map_err(|e| e.to_string())?;
    let store = load_store(
        m,
        &action,
        &format!("{UT}data"),
        &format!("{UT}graphData"),
        true,
    )?;
    let opts = QueryOptions {
        base_iri: Some(uurl.clone()),
        aggregate_errors: aggregate_errors()?,
        ..Default::default()
    };
    let res = sparkles_core::sparql::update::update(&store, &utext, &opts);
    let result = as_subject(&m.obj(&t.entry, &format!("{MF}result")).ok_or("no result")?)
        .ok_or("bad result")?;
    let expected_store = load_store(
        m,
        &result,
        &format!("{UT}data"),
        &format!("{UT}graphData"),
        true,
    )?;
    if let Err(e) = res {
        return Err(format!("update error: {e}"));
    }
    let (e, a) = (store_dataset(&expected_store), store_dataset(&store));
    if datasets_match(e.clone(), a.clone()) {
        Ok(())
    } else {
        Err(format!(
            "store differs: expected {} quads, got {}\n    got: {}",
            e.len(),
            a.len(),
            a.iter()
                .take(8)
                .map(|q| q.to_string())
                .collect::<Vec<_>>()
                .join("\n         ")
        ))
    }
}

/// A syntax test. A positive one must parse with Jena ARQ's extensions accepted (the
/// default) and without them; a negative one must fail to parse as strict SPARQL. Jena's
/// runner likewise reads the suite's `.rq` and `.ru` files as SPARQL. ARQ's syntax
/// accepts some of them, such as `constructwhere06` (`CONSTRUCT WHERE { GRAPH … }`).
fn run_syntax_test(t: &TestCase, m: &Manifest, positive: bool, update: bool) -> Result<(), String> {
    let a = m.obj(&t.entry, &format!("{MF}action")).ok_or("no action")?;
    let url = iri(&a);
    let text = std::fs::read_to_string(url_to_path(&url)).map_err(|e| e.to_string())?;
    let parse = |arq: bool| {
        let p = spargebra::SparqlParser::new()
            .with_base_iri(&url)
            .unwrap()
            .with_arq_syntax(arq);
        if update {
            p.parse_update(&text).map(|_| ())
        } else {
            p.parse_query(&text).map(|_| ())
        }
    };
    let parsed = parse(false);
    if positive && let Err(e) = parse(true) {
        return Err(format!("parse error with ARQ syntax: {e}"));
    }
    match (parsed, positive) {
        (Ok(()), true) | (Err(_), false) => Ok(()),
        (Err(e), true) => Err(format!("parse error: {e}")),
        (Ok(()), false) => Err("accepted invalid syntax".into()),
    }
}

/// The reading of errors in aggregates that `SPARKLES_W3C_AGGREGATE_ERRORS` names.
fn aggregate_errors() -> Result<Option<sparkles_core::sparql::AggregateErrors>, String> {
    match std::env::var("SPARKLES_W3C_AGGREGATE_ERRORS") {
        Ok(m) => m
            .parse()
            .map(Some)
            .map_err(|e: sparkles_core::Error| e.to_string()),
        Err(_) => Ok(None),
    }
}

/// Run the W3C suite's `manifests` (relative to `SPARKLES_W3C_DIR`); skipped when the
/// suite is not checked out.
fn run_suite(name: &str, manifests: &[&str]) {
    run_suite_mode(name, manifests, Mode::eager());
}

/// [`run_suite`] in `mode`.
fn run_suite_mode(name: &str, manifests: &[&str], mode: Mode) {
    let Some(dir) = suite_dir() else {
        eprintln!("W3C test suite not found; skipping {name}");
        return;
    };
    let known = Path::new(env!("CARGO_MANIFEST_DIR")).join(if mode.reference {
        "tests/w3c-reference-known.txt"
    } else {
        "tests/w3c-known-failures.txt"
    });
    run_suite_in(name, &dir, manifests, &known, mode);
}

/// Run the manifests under `dir`; the tests named in `known_failures` (one short name
/// per line, `#` comments, a reason after the name) may fail.
/// Outside eager mode only the query evaluation tests run.
fn run_suite_in(name: &str, dir: &Path, manifests: &[&str], known_failures: &Path, mode: Mode) {
    FALLBACKS.with(|n| n.set(0));
    let mut tests = Vec::new();
    for m in manifests {
        collect_tests(&path_to_url(&dir.join(m)), &mut tests);
    }
    let known: BTreeSet<String> = std::fs::read_to_string(known_failures)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|l| !l.starts_with('#'))
        .map(str::to_string)
        .collect();
    let filter = std::env::var("SPARKLES_W3C_FILTER").ok();
    let verbose = std::env::var("SPARKLES_W3C_VERBOSE").is_ok();
    let (mut pass, mut fail, mut skip) = (0, 0, 0);
    let mut unsupported = 0;
    let mut new_failures = Vec::new();
    let mut fixed = Vec::new();
    for (t, m) in &tests {
        if filter.as_ref().is_some_and(|f| !t.id.contains(f.as_str())) {
            continue;
        }
        let short =
            t.id.split_once("/oxigraph/tests/")
                .and_then(|x| x.1.rsplit_once('#'))
                .map(|x| x.1)
                .or_else(|| t.id.rsplit_once("/sparql/").map(|x| x.1))
                .or_else(|| t.id.rsplit_once("/data-r2/").map(|x| x.1))
                .or_else(|| t.id.rsplit_once("/sparql12#").map(|x| x.1))
                .or_else(|| t.id.rsplit_once("/jena-arq/").map(|x| x.1))
                .unwrap_or(&t.id)
                .to_string();
        // an entry without an IRI (ARQ's own manifests) by its name, spaces as `_`
        let short = match (
            t.id.starts_with("_:"),
            m.obj(&t.entry, &format!("{MF}name")),
        ) {
            (true, Some(Term::Literal(name))) => name.value().replace(char::is_whitespace, "_"),
            _ => short,
        };
        let r = match t.kind.as_str() {
            "QueryEvaluationTest" => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_query_test(t, m, mode)
            }))
            .unwrap_or_else(|_| Err("panic".into())),
            _ if mode.cursor.is_some() || mode.registry || mode.reference => {
                skip += 1;
                continue;
            }
            "UpdateEvaluationTest" => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_update_test(t, m)))
                    .unwrap_or_else(|_| Err("panic".into()))
            }
            "PositiveSyntaxTest" | "PositiveSyntaxTest11" => run_syntax_test(t, m, true, false),
            "NegativeSyntaxTest" | "NegativeSyntaxTest11" => run_syntax_test(t, m, false, false),
            "PositiveUpdateSyntaxTest11" | "PositiveUpdateSyntaxTest" => {
                run_syntax_test(t, m, true, true)
            }
            "NegativeUpdateSyntaxTest11" | "NegativeUpdateSyntaxTest" => {
                run_syntax_test(t, m, false, true)
            }
            _ => {
                skip += 1;
                continue;
            }
        };
        match r {
            Ok(()) => {
                pass += 1;
                if known.contains(&short) {
                    fixed.push(short);
                }
            }
            Err(e) if e.contains("not compared") => skip += 1,
            Err(e) => {
                fail += 1;
                unsupported += e.starts_with("reference unsupported") as usize;
                if verbose || !known.contains(&short) {
                    eprintln!("FAIL {short} [{}]\n    {e}", t.kind);
                }
                if !known.contains(&short) {
                    new_failures.push(short);
                }
            }
        }
    }
    eprintln!(
        "\n{name}: {pass} passed, {fail} failed, {skip} skipped ({} tests)",
        tests.len()
    );
    if mode.reference {
        eprintln!(
            "{name}: {unsupported} of the failures are queries that the reference does not evaluate"
        );
    }
    if mode.cursor.is_some() {
        eprintln!(
            "{name}: {} queries needed eager fallback",
            FALLBACKS.with(|n| n.get())
        );
        // for the gate record, which fails on unexpected failures only
        eprintln!(
            "{name}: {} known failures, {} unexpected failures",
            fail - new_failures.len(),
            new_failures.len()
        );
    }
    if !fixed.is_empty() {
        eprintln!("now passing (remove from known failures): {fixed:?}");
    }
    assert!(
        new_failures.is_empty(),
        "{} unexpected failures: {new_failures:#?}",
        new_failures.len()
    );
}

#[test]
fn sparql11_query() {
    run_suite(
        "SPARQL 1.1 query",
        &["sparql11/manifest-sparql11-query.ttl"],
    );
}

#[test]
fn sparql11_update() {
    run_suite(
        "SPARQL 1.1 update",
        &["sparql11/manifest-sparql11-update.ttl"],
    );
}

#[test]
fn sparql10() {
    run_suite(
        "SPARQL 1.0",
        &[
            "sparql10/manifest-evaluation.ttl",
            "sparql10/manifest-syntax.ttl",
        ],
    );
}

/// The query evaluation tests through streaming cursors, at batch sizes that put
/// boundaries everywhere. [`streaming_sparql10_and_11`] runs the default size. Each
/// batch size is its own test, so that the three run in parallel.
fn query_cursors(batch_rows: usize) {
    run_suite_mode(
        &format!("SPARQL 1.0 and 1.1 query (cursor, {batch_rows} rows)"),
        &[
            "sparql10/manifest-evaluation.ttl",
            "sparql11/manifest-sparql11-query.ttl",
        ],
        Mode {
            cursor: Some(batch_rows),
            ..Mode::default()
        },
    );
}

#[test]
fn sparql_query_cursors_1_row() {
    query_cursors(1);
}

#[test]
fn sparql_query_cursors_2_rows() {
    query_cursors(2);
}

#[test]
fn sparql_query_cursors_3_rows() {
    query_cursors(3);
}

/// SPARQL 1.0 and 1.1 query evaluation with `execution=streaming` (item 470).
#[test]
fn streaming_sparql10_and_11() {
    run_suite_mode(
        "SPARQL 1.0 and 1.1 query (streaming)",
        &[
            "sparql10/manifest-evaluation.ttl",
            "sparql11/manifest-sparql11-query.ttl",
        ],
        Mode::streaming(),
    );
}

/// SPARQL 1.2 query evaluation with `execution=streaming` (item 470).
#[test]
fn streaming_sparql12() {
    run_suite_mode(
        "SPARQL 1.2 (streaming)",
        &["sparql12/manifest.ttl"],
        Mode::streaming(),
    );
}

/// Jena's CDT, FOLD and UNFOLD tests with `execution=streaming` (item 470).
#[test]
fn streaming_sparql_cdts() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testsuite/jena-arq");
    run_suite_in(
        "SPARQL CDTs (Jena, streaming)",
        &dir,
        &["SPARQL-CDTs/manifest-all.ttl"],
        &dir.join("expected-failures.txt"),
        Mode::streaming(),
    );
}

/// Jena's ARQ property function tests with `execution=streaming` (item 470).
#[test]
fn streaming_arq_property_functions() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testsuite/jena-arq");
    run_suite_in(
        "ARQ property functions (Jena, streaming)",
        &dir,
        &["ARQ/PropertyFunctions/manifest.ttl"],
        &dir.join("expected-failures.txt"),
        Mode::streaming(),
    );
}

/// Oxigraph's GeoSPARQL function tests with `execution=streaming` (item 470).
#[cfg(feature = "geo")]
#[test]
fn streaming_geosparql_oxigraph() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testsuite/geosparql/oxigraph");
    run_suite_in(
        "GeoSPARQL (Oxigraph, streaming)",
        &dir,
        &["manifest.ttl"],
        &dir.join("expected-failures.txt"),
        Mode::streaming(),
    );
}

/// P03 A9: an installed registry that no query references changes no answer, in eager
/// execution and through cursors. The two modes are separate tests so that they run in
/// parallel.
fn unused_registry(mode: Mode) {
    let label = if mode.cursor.is_some() {
        "SPARQL 1.0 and 1.1 query (unused registry, cursor)"
    } else {
        "SPARQL 1.0 and 1.1 query (unused registry)"
    };
    run_suite_mode(
        label,
        &[
            "sparql10/manifest-evaluation.ttl",
            "sparql11/manifest-sparql11-query.ttl",
        ],
        mode,
    );
}

#[test]
fn sparql_query_with_an_unused_registry_eager() {
    unused_registry(Mode {
        registry: true,
        ..Mode::default()
    });
}

#[test]
fn sparql_query_with_an_unused_registry_cursor() {
    unused_registry(Mode {
        registry: true,
        cursor: Some(3),
        ..Mode::default()
    });
}

#[test]
fn sparql12() {
    run_suite("SPARQL 1.2", &["sparql12/manifest.ttl"]);
}

/// The query evaluation tests answered by the reference evaluator (roadmap item 512),
/// which reads the data files itself and shares nothing with the engine but the parser.
/// `tests/w3c-reference-known.txt` lists the tests that it does not evaluate or answers
/// differently, with the reason.
#[test]
fn reference_sparql10_and_11() {
    run_suite_mode(
        "SPARQL 1.0 and 1.1 query (reference evaluator)",
        &[
            "sparql10/manifest-evaluation.ttl",
            "sparql11/manifest-sparql11-query.ttl",
        ],
        Mode {
            reference: true,
            ..Mode::default()
        },
    );
}

#[test]
fn reference_sparql12() {
    run_suite_mode(
        "SPARQL 1.2 (reference evaluator)",
        &["sparql12/manifest.ttl"],
        Mode {
            reference: true,
            ..Mode::default()
        },
    );
}

/// Oxigraph's GeoSPARQL function tests, vendored in `testsuite/geosparql/oxigraph` with
/// their license; the cases where Sparkles deliberately answers otherwise are listed,
/// with the reason, in its `expected-failures.txt`.
#[cfg(feature = "geo")]
#[test]
fn geosparql_oxigraph() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testsuite/geosparql/oxigraph");
    run_suite_in(
        "GeoSPARQL (Oxigraph)",
        &dir,
        &["manifest.ttl"],
        &dir.join("expected-failures.txt"),
        Mode::eager(),
    );
}

/// Apache Jena's tests of the composite datatypes `cdt:List` and `cdt:Map`, of FOLD and
/// of UNFOLD (`jena-arq/testing/SPARQL-CDTs`), vendored in `testsuite/jena-arq` with
/// Jena's license; the cases where Sparkles answers otherwise, with the reason, are in
/// its `expected-failures.txt`.
#[test]
fn sparql_cdts() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testsuite/jena-arq");
    run_suite_in(
        "SPARQL CDTs (Jena)",
        &dir,
        &["SPARQL-CDTs/manifest-all.ttl"],
        &dir.join("expected-failures.txt"),
        Mode::eager(),
    );
}

/// Apache Jena's tests of ARQ's property functions (`jena-arq/testing/ARQ/
/// PropertyFunctions`), vendored in `testsuite/jena-arq` like the CDT tests.
#[test]
fn arq_property_functions() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testsuite/jena-arq");
    run_suite_in(
        "ARQ property functions (Jena)",
        &dir,
        &["ARQ/PropertyFunctions/manifest.ttl"],
        &dir.join("expected-failures.txt"),
        Mode::eager(),
    );
}

#[allow(dead_code)]
fn unused(_: Quad) {}

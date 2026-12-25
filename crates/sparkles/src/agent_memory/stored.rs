//! Reads and writes that name terms already in the store.
//!
//! A blank node label in SPARQL text does not name the stored node: a query reads it as a
//! variable, `INSERT DATA` makes a new node of it, and `DELETE DATA` and `VALUES` refuse
//! it. [`StoredTerms`] writes a variable in its place and binds that variable to the
//! stored node, and [`asserting_graphs`] looks triples up the same way.

use super::assert::graph_block;
use super::reader::{Kept, Reader, iri, values_term};
use crate::error::Error;
use oxrdf::{NamedNode, NamedOrBlankNode, Term, Triple};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Triples one lookup query asks for in its `VALUES` block.
const VALUES_TRIPLES: usize = 200;
/// Triples one lookup query asks for through bindings, each a branch of its own.
const BOUND_TRIPLES: usize = 32;

/// Terms written into SPARQL text, with the bindings that make the text name the stored
/// blank nodes. The bindings go into
/// [`QueryOptions::initial_bindings`](crate::sparql::QueryOptions::initial_bindings) of
/// the query or update that runs the text.
#[derive(Default)]
pub struct StoredTerms {
    bindings: Vec<(String, Term)>,
    names: HashMap<String, String>,
}

impl StoredTerms {
    /// The text of `t`: its N-Triples form, with a variable for each blank node.
    pub fn term(&mut self, t: &Term) -> String {
        match t {
            Term::BlankNode(b) => {
                if let Some(name) = self.names.get(b.as_str()) {
                    return format!("?{name}");
                }
                let name = format!("stored{}", self.bindings.len());
                self.bindings.push((name.clone(), t.clone()));
                let text = format!("?{name}");
                self.names.insert(b.as_str().to_string(), name);
                text
            }
            Term::Triple(t) => format!("<<( {} )>>", self.triple(t)),
            t => t.to_string(),
        }
    }

    /// The text of `s p o`.
    pub fn statement(&mut self, s: &Term, p: &NamedNode, o: &Term) -> String {
        let s = self.term(s);
        let o = self.term(o);
        format!("{s} {p} {o}")
    }

    /// [`statement`](Self::statement) of a triple.
    pub fn triple(&mut self, t: &Triple) -> String {
        self.statement(&t.subject.clone().into(), &t.predicate, &t.object)
    }

    /// The operation that deletes the statements of `body`, by graph. It is a `DELETE
    /// DATA` unless a term needs a binding, which only a template can carry.
    pub fn delete(&self, body: &BTreeMap<String, String>) -> String {
        self.operation("DELETE", body)
    }

    /// The operation that inserts the statements of `body`, by graph, as
    /// [`delete`](Self::delete) writes it.
    pub fn insert(&self, body: &BTreeMap<String, String>) -> String {
        self.operation("INSERT", body)
    }

    fn operation(&self, verb: &str, body: &BTreeMap<String, String>) -> String {
        let (data, tail) = if self.bindings.is_empty() {
            (" DATA", "")
        } else {
            ("", " WHERE {}")
        };
        let mut text = format!("{verb}{data} {{\n");
        for (g, lines) in body {
            text.push_str(&graph_block(&iri(g), lines));
        }
        text.push('}');
        text.push_str(tail);
        text
    }

    /// The bindings of the text written so far.
    pub fn bindings(&self) -> Vec<(String, Term)> {
        self.bindings.clone()
    }
}

/// Add statement `line` to the lines of graph `g` in `body`, which
/// [`StoredTerms::delete`] or [`StoredTerms::insert`] turns into an operation, and
/// account for it in `kept` first. The line counts three times, for `body`, the operation
/// and the final text, and so does the name of a graph that `body` does not have yet.
pub fn keep_line(
    kept: &mut Kept,
    body: &mut BTreeMap<String, String>,
    g: &NamedNode,
    line: &str,
) -> Result<(), Error> {
    if !body.contains_key(g.as_str()) {
        let wrapper = graph_block(g, "").len();
        kept.keep_text(wrapper.saturating_mul(3))?;
    }
    kept.keep_text(line.len().saturating_add(1).saturating_mul(3))?;
    let lines = body.entry(g.as_str().to_string()).or_default();
    lines.push_str(line);
    lines.push('\n');
    Ok(())
}

/// Whether every blank node in `t` is a stored node, so that a binding can name it. A
/// node a query minted names nothing in the store.
fn stored(t: &Term) -> bool {
    match t {
        Term::BlankNode(b) => crate::store::parse_bnode_label(b.as_str()).is_some(),
        Term::Triple(t) => {
            (match &t.subject {
                NamedOrBlankNode::BlankNode(b) => {
                    crate::store::parse_bnode_label(b.as_str()).is_some()
                }
                NamedOrBlankNode::NamedNode(_) => true,
            }) && stored(&t.object)
        }
        _ => true,
    }
}

/// The key [`Asserted`] files a triple under: `s p o` in N-Triples.
pub fn triple_key(s: &Term, p: &NamedNode, o: &Term) -> String {
    format!("{s} {p} {o}")
}

/// Where a view asserts the triples a caller asked about. A triple that could not be
/// looked up is unchecked, which is not the same as asserted nowhere.
pub struct Asserted {
    checked: HashMap<String, BTreeSet<String>>,
    /// what `checked` holds of the caller's memory limit
    _kept: Kept,
}

impl Asserted {
    /// The graphs that assert the triple, empty when none does, or `None` when the
    /// triple is unchecked.
    pub fn graphs(&self, key: &str) -> Option<&BTreeSet<String>> {
        self.checked.get(key)
    }

    /// Whether `graph` asserts the triple, or `None` when the triple is unchecked.
    pub fn in_graph(&self, key: &str, graph: &str) -> Option<bool> {
        self.checked.get(key).map(|gs| gs.contains(graph))
    }
}

/// The graphs of `r` that assert each of `triples`. IRIs and literals go through
/// `VALUES`, and blank nodes and triple terms through bindings to the stored terms. The
/// graphs count against the memory limit of the reader's queries, and a call that needs
/// more fails, since a caller would read a missing graph as one that does not assert the
/// triple.
pub fn asserting_graphs<'a>(
    r: &Reader,
    triples: impl IntoIterator<Item = (&'a Term, &'a NamedNode, &'a Term)>,
) -> Result<Asserted, Error> {
    let mut kept = r.kept();
    let mut checked: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut rows: Vec<String> = Vec::new();
    let mut bound: Vec<(String, &Term, &NamedNode, &Term)> = Vec::new();
    for (s, p, o) in triples {
        let key = triple_key(s, p, o);
        if checked.contains_key(&key) || !stored(s) || !stored(o) {
            continue;
        }
        // the key here and the text or key of the lookup below
        kept.keep_text(key.len().saturating_mul(2))?;
        checked.insert(key.clone(), BTreeSet::new());
        match (values_term(s), values_term(o)) {
            (Some(s), Some(o)) => rows.push(format!("({s} {p} {o})")),
            _ => bound.push((key, s, p, o)),
        }
    }
    for chunk in rows.chunks(VALUES_TRIPLES) {
        let q = format!(
            "SELECT DISTINCT ?s ?p ?o ?g WHERE {{ VALUES (?s ?p ?o) {{ {} }} {} }}",
            chunk.join(" "),
            r.quads("?s ?p ?o", &[])
        );
        r.each_row(&q, Vec::new(), &mut kept, |kept, row| {
            if let [
                Some(s),
                Some(Term::NamedNode(p)),
                Some(o),
                Some(Term::NamedNode(g)),
            ] = row
            {
                add_graph(&mut checked, kept, &triple_key(s, p, o), g)?;
            }
            Ok(())
        })?;
    }
    for chunk in bound.chunks(BOUND_TRIPLES) {
        let mut terms = StoredTerms::default();
        let branches: Vec<String> = chunk
            .iter()
            .enumerate()
            .map(|(i, (_, s, p, o))| {
                let pattern = terms.statement(s, p, o);
                format!("{{ {} BIND({i} AS ?i) }}", r.quads(&pattern, &[]))
            })
            .collect();
        let q = format!(
            "SELECT DISTINCT ?i ?g WHERE {{ {} }}",
            branches.join(" UNION ")
        );
        r.each_row(&q, terms.bindings(), &mut kept, |kept, row| {
            if let [Some(Term::Literal(i)), Some(Term::NamedNode(g))] = row
                && let Some((key, ..)) = i.value().parse().ok().and_then(|i: usize| chunk.get(i))
            {
                add_graph(&mut checked, kept, key, g)?;
            }
            Ok(())
        })?;
    }
    Ok(Asserted {
        checked,
        _kept: kept,
    })
}

/// File graph `g` under the triple `key`, which the caller asked about.
fn add_graph(
    checked: &mut HashMap<String, BTreeSet<String>>,
    kept: &mut Kept,
    key: &str,
    g: &NamedNode,
) -> Result<(), Error> {
    if let Some(graphs) = checked.get_mut(key)
        && !graphs.contains(g.as_str())
    {
        kept.keep_text(g.as_str().len())?;
        graphs.insert(g.as_str().to_string());
    }
    Ok(())
}

//! SPIN rules as SHACL-AF SPARQL rules.
//!
//! A SPIN rule is a SPARQL CONSTRUCT attached to a class with `spin:rule`, or with a
//! subproperty of it, and SPIN runs it with `?this` bound to each instance of the class.
//! [`translate`] writes each one as a `sh:SPARQLRule` of a new node shape whose target is
//! that class, which is the same evaluation. A rule that does not mention `?this` runs
//! once in SPIN, so its shape targets the class node alone and the query runs once.
//!
//! Queries are read from SPIN RDF syntax (`sp:Construct`, `sp:where`, `sp:templates`, and
//! all SPARQL 1.1 graph pattern, property path, expression, built-in and aggregate nodes),
//! from SPIN template calls (`spin:Template`, `spin:ConstructTemplate`, `spin:body`,
//! `spl:Argument` with defaults, optional arguments, value types and `rdfs:subClassOf`
//! inheritance), or from `sp:text`. Malformed, cyclic or over-budget SPIN graphs are
//! refused cleanly. SPIN's rule properties all run in one group, which iterates to a fixed
//! point as TopBraid's SPIN inferencing does.

mod rdf;
mod template;
mod vocab;

use crate::shapes::G;
use crate::vocab::{rdf as rdf_vocab, rdfs as rdfs_vocab, sh};
use anyhow::{Context as _, Result, bail};
use oxrdf::{BlankNode, Graph, Literal, NamedNode, Term, Triple};
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::Query;
use sparkles_core::id::Id;
use sparkles_core::index::{Key, Perm};
use sparkles_core::store::{Chunk, Snapshot, TermKind};

pub use vocab::{SP_NS, SPIN_NS, SPL_NS};

/// Optional read-only store lookup for `rdf:type` and `rdfs:subClassOf` when shapes and
/// data live in separate graphs (e.g. `shacl-af?shapes=...`).
pub(crate) struct ExtraTypes<'a> {
    snap: &'a Snapshot,
    graph_ids: Vec<Id>,
    rdf_type: Option<Id>,
    sub_class_of: Option<Id>,
}

impl<'a> ExtraTypes<'a> {
    pub(crate) fn new(snap: &'a Snapshot, graphs: &[String]) -> Self {
        let mut graph_ids = Vec::new();
        let mut seen = FxHashSet::default();
        for iri in graphs {
            if let Some(id) = sparkles_core::validation::graph_id(snap, iri)
                && seen.insert(id)
            {
                graph_ids.push(id);
            }
        }
        let rdf_type = snap.lookup_iri(rdf_vocab::TYPE.as_str());
        let sub_class_of = snap.lookup_iri(rdfs_vocab::SUB_CLASS_OF.as_str());
        Self {
            snap,
            graph_ids,
            rdf_type,
            sub_class_of,
        }
    }

    pub(crate) fn rdf_types(
        &self,
        subject: &Term,
        budget: &mut rdf::WorkBudget,
    ) -> Result<Vec<Term>> {
        self.objects_for(subject, self.rdf_type, budget)
    }

    pub(crate) fn superclasses(
        &self,
        class: &Term,
        budget: &mut rdf::WorkBudget,
    ) -> Result<Vec<Term>> {
        self.objects_for(class, self.sub_class_of, budget)
    }

    fn objects_for(
        &self,
        subject: &Term,
        pred: Option<Id>,
        budget: &mut rdf::WorkBudget,
    ) -> Result<Vec<Term>> {
        budget.step()?;
        let Some(pred_id) = pred else {
            return Ok(Vec::new());
        };
        let Some(sub_id) = self.snap.lookup_term(subject) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut budget_err: Option<anyhow::Error> = None;
        for &gid in &self.graph_ids {
            budget.step()?;
            let res = self.snap.scan_checked(
                Perm::Gspo,
                &[gid.0, sub_id.0, pred_id.0],
                || Ok(()),
                |chunk| {
                    let mut visit = |k: Key| -> sparkles_core::Result<()> {
                        if let Err(e) = budget.step() {
                            budget_err = Some(e);
                            return Err(sparkles_core::Error::Cancelled);
                        }
                        let q = Perm::Gspo.to_quad(&k);
                        if matches!(self.snap.term_kind(q[2]), TermKind::Iri | TermKind::BNode) {
                            let remaining = budget.remaining_bytes();
                            let max_term_bytes = rdf::MAX_OUTPUT_BYTES.min(remaining);
                            let mut reserve = |key_bytes: usize| -> sparkles_core::Result<()> {
                                let term_bytes = key_bytes.saturating_sub(1);
                                if term_bytes > rdf::MAX_OUTPUT_BYTES {
                                    budget_err = Some(rdf::limit_err(format!(
                                        "SPIN term exceeds maximum output size ({} bytes)",
                                        rdf::MAX_OUTPUT_BYTES
                                    )));
                                    return Err(sparkles_core::Error::Cancelled);
                                }
                                if term_bytes > max_term_bytes {
                                    budget_err = Some(rdf::limit_err(format!(
                                        "SPIN query exceeds maximum retained term size ({} bytes)",
                                        rdf::MAX_RETAINED_BYTES
                                    )));
                                    return Err(sparkles_core::Error::Cancelled);
                                }
                                Ok(())
                            };
                            let mut check = || -> sparkles_core::Result<()> { Ok(()) };
                            let term =
                                match self.snap.term_controlled(q[2], &mut reserve, &mut check) {
                                    Ok(term) => term,
                                    Err(e) => {
                                        if budget_err.is_none() {
                                            budget_err = Some(anyhow::anyhow!("{e}"));
                                        }
                                        return Err(sparkles_core::Error::Cancelled);
                                    }
                                };
                            if let Some(term) = term
                                && matches!(term, Term::NamedNode(_) | Term::BlankNode(_))
                            {
                                match rdf::term_ref_size_and_depth(term.as_ref(), 0, budget)
                                    .and_then(|bytes| budget.charge_bytes(bytes))
                                {
                                    Ok(()) => out.push(term),
                                    Err(e) => {
                                        budget_err = Some(e);
                                        return Err(sparkles_core::Error::Cancelled);
                                    }
                                }
                            }
                        }
                        Ok(())
                    };
                    match chunk {
                        Chunk::Block(b, s, e) => {
                            for idx in s..e {
                                visit(b.key(idx))?;
                            }
                        }
                        Chunk::Row(k) => visit(k)?,
                    }
                    Ok(true)
                },
            );
            if let Some(err) = budget_err {
                return Err(err);
            }
            res.map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        Ok(out)
    }
}

/// Optional validation gate applied to a dual-form RDF candidate before accepting it over
/// `sp:text` fallback (used by rule translation to verify parseability and `CONSTRUCT` form),
/// along with the active prefix environment for validating textual subqueries.
pub(crate) struct CandidateCheck<'a> {
    pub(crate) prefix_head: &'a str,
    pub(crate) prefixes: template::KnownPrefixes<'a>,
    pub(crate) require_construct: bool,
}

impl CandidateCheck<'_> {
    pub(crate) fn validate(&self, sparql: &str, budget: &mut rdf::WorkBudget) -> Result<Query> {
        let full_len = self.prefix_head.len().saturating_add(sparql.len());
        if full_len > rdf::MAX_RETAINED_BYTES {
            return Err(rdf::limit_err(format!(
                "SPIN candidate query exceeds maximum parse size ({} bytes)",
                rdf::MAX_RETAINED_BYTES
            )));
        }
        let full = if self.prefix_head.is_empty() {
            std::borrow::Cow::Borrowed(sparql)
        } else {
            std::borrow::Cow::Owned(format!("{}{sparql}", self.prefix_head))
        };
        let parsed = sparkles_core::sparql::parse_query_with_max_resolved_iri_bytes(
            &full,
            None,
            &[],
            budget.remaining_bytes(),
        )
        .map_err(|e| rdf::map_core_parse_error(e, "invalid SPIN candidate query"))?;
        if self.require_construct && !matches!(parsed, Query::Construct { .. }) {
            bail!("SPIN rule query must be a CONSTRUCT query");
        }
        Ok(parsed)
    }
}

/// The prefixes a SPIN query may use without declaring them: those of RDF, RDFS, OWL,
/// XSD, SHACL and SPIN's own vocabularies.
pub const STANDARD_PREFIXES: &[(&str, &str)] = &[
    ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
    ("rdfs", "http://www.w3.org/2000/01/rdf-schema#"),
    ("owl", "http://www.w3.org/2002/07/owl#"),
    ("xsd", "http://www.w3.org/2001/XMLSchema#"),
    ("sh", "http://www.w3.org/ns/shacl#"),
    ("sp", SP_NS),
    ("spin", SPIN_NS),
    ("spl", SPL_NS),
];

/// Whether a graph holds SPIN rules.
pub fn has_rules(graph: &Graph) -> bool {
    let mut budget = rdf::WorkBudget::new(rdf::MAX_NODES);
    // On budget exhaustion return true so `translate` surfaces the limit error cleanly.
    rule_properties(graph, &mut budget).map_or(true, |props| !props.is_empty())
}

/// `spin:rule` and every property declared its subproperty (`rdfs:subPropertyOf*`), used
/// or not. A triple with one of these predicates attaches a SPIN rule to a class. Reading
/// the graph past its work limit yields `spin:rule` alone, and the run that translates the
/// graph then fails on the same limit.
pub fn rule_property_aliases(graph: &Graph) -> Vec<NamedNode> {
    let mut budget = rdf::WorkBudget::new(rdf::MAX_NODES);
    rule_property_closure(graph, &mut budget)
        .unwrap_or_else(|_| vec![vocab::spin::RULE.into_owned()])
}

/// `spin:rule` and its subproperties (`rdfs:subPropertyOf*`).
fn rule_properties(graph: &Graph, budget: &mut rdf::WorkBudget) -> Result<Vec<NamedNode>> {
    let mut out = rule_property_closure(graph, budget)?;
    out.retain(|p| graph.triples_for_predicate(p).next().is_some());
    Ok(out)
}

/// `spin:rule` and the properties declared its subproperties, used or not.
fn rule_property_closure(graph: &Graph, budget: &mut rdf::WorkBudget) -> Result<Vec<NamedNode>> {
    let mut out = vec![vocab::spin::RULE.into_owned()];
    let mut seen: FxHashSet<NamedNode> = FxHashSet::default();
    seen.insert(vocab::spin::RULE.into_owned());
    let mut i = 0;
    while i < out.len() {
        budget.step()?;
        let p = Term::NamedNode(out[i].clone());
        for t in graph.subjects_for_predicate_object(oxrdf::vocab::rdfs::SUB_PROPERTY_OF, &p) {
            budget.step()?;
            if let oxrdf::NamedOrBlankNodeRef::NamedNode(n) = t {
                let n = rdf::check_and_own_iri(n, budget)?;
                if seen.insert(n.clone()) {
                    out.push(n);
                }
            }
        }
        i += 1;
    }
    Ok(out)
}

/// Serialize a SPIN query node (in SPIN RDF syntax, as a SPIN template call, or via
/// `sp:text`) into SPARQL 1.1 query text.
pub fn serialize_query(graph: &Graph, query: &Term) -> Result<String> {
    let g = G { g: graph };
    let mut budget = rdf::WorkBudget::new(rdf::MAX_NODES);
    rdf::term_ref_size_and_depth(query.as_ref(), 0, &mut budget)?;
    let mut cache = template::HierarchyCache::default();
    query_to_sparql(&g, None, query, None, &mut budget, &mut cache)
}

fn read_direct_sp_text(
    g: &G<'_>,
    node: &Term,
    budget: &mut rdf::WorkBudget,
) -> Result<Option<String>> {
    match rdf::single_object_ref(g, node, vocab::sp::TEXT, budget)? {
        None => Ok(None),
        Some(oxrdf::TermRef::Literal(l)) => {
            let val = l.value();
            if val.len() > rdf::MAX_OUTPUT_BYTES {
                return Err(rdf::limit_err(format!(
                    "SPIN sp:text exceeds maximum output size ({} bytes)",
                    rdf::MAX_OUTPUT_BYTES
                )));
            }
            budget.charge_bytes(val.len())?;
            Ok(Some(val.to_string()))
        }
        Some(other) => bail!("the sp:text of the SPIN rule {node} is {other}, not a string"),
    }
}

fn query_to_sparql(
    g: &G<'_>,
    extra: Option<&ExtraTypes<'_>>,
    node: &Term,
    check: Option<&CandidateCheck<'_>>,
    budget: &mut rdf::WorkBudget,
    cache: &mut template::HierarchyCache,
) -> Result<String> {
    // 1. Template call (an instance of a spin:Template / spin:ConstructTemplate or subclass)
    if let Some(template) = template::template_of_call(g, node, budget, cache)? {
        return template::expand_template_call(g, extra, node, &template, check, budget, cache);
    }
    // 2. SPIN RDF syntax (prefer structural RDF over sp:text so TopBraid files with full
    //    IRIs run even when Turtle prefix declarations are absent; fall back to sp:text on
    //    unsupported or non-runnable structural constructs to preserve compatibility for
    //    dual-form files)
    if rdf::has_rdf_query_structure(g, node) {
        let empty = FxHashMap::default();
        let known_prefixes = check.map(|c| &c.prefixes);
        let rdf_res = rdf::serialize_query_with_bindings(g, node, &empty, known_prefixes, budget)
            .and_then(|q| {
                if let Some(c) = check {
                    c.validate(&q, budget)?;
                }
                Ok(q)
            });
        match rdf_res {
            Ok(sparql) => return Ok(sparql),
            Err(rdf_err) => {
                if !rdf::is_limit_or_cycle_error(&rdf_err)
                    && let Some(text) = read_direct_sp_text(g, node, budget)?
                {
                    return Ok(text);
                }
                return Err(rdf_err);
            }
        }
    }
    // 3. Direct sp:text query
    if let Some(text) = read_direct_sp_text(g, node, budget)? {
        return Ok(text);
    }
    let kind = crate::shapes::as_subject(node)
        .and_then(|sub| g.g.object_for_subject_predicate(sub, rdf_vocab::TYPE))
        .map_or_else(
            || "no type".to_string(),
            |t| match t {
                oxrdf::TermRef::NamedNode(n) if n.as_str().len() <= 256 => n.to_string(),
                oxrdf::TermRef::BlankNode(b) if b.as_str().len() <= 256 => b.to_string(),
                _ => "<non-IRI or oversized type>".to_string(),
            },
        );
    bail!(
        "the SPIN rule {node} ({kind}) has neither SPIN RDF syntax, a SPIN template \
         definition, nor sp:text"
    );
}

/// The SHACL-AF triples of the SPIN rules of `graph`: for each class with rules, a node
/// shape with the class as its target and one `sh:SPARQLRule` per rule. The queries get
/// the declarations of `prefixes` and of [`STANDARD_PREFIXES`] before their own text.
pub fn translate(graph: &Graph, prefixes: &[(String, String)]) -> Result<Graph> {
    translate_with_extra_types(graph, None, prefixes)
}

pub(crate) fn translate_with_extra_types(
    graph: &Graph,
    extra: Option<&ExtraTypes<'_>>,
    prefixes: &[(String, String)],
) -> Result<Graph> {
    let g = G { g: graph };
    let mut discovery_budget = rdf::WorkBudget::new(rdf::MAX_NODES);
    let mut pairs: Vec<(Term, Term)> = Vec::new();
    for p in rule_properties(graph, &mut discovery_budget)? {
        for t in graph.triples_for_predicate(&p) {
            discovery_budget.step()?;
            let s = rdf::check_and_own_subject(t.subject, &mut discovery_budget)?;
            let o = rdf::check_and_own_term(t.object, &mut discovery_budget)?;
            pairs.push((Term::from(s), o));
        }
    }
    if pairs.is_empty() {
        return Ok(Graph::new());
    }
    pairs.sort_by_cached_key(|(c, r)| (c.to_string(), r.to_string()));
    pairs.dedup();
    let mut head = String::new();
    let mut prefix_map: FxHashMap<&str, &str> = FxHashMap::default();
    for (p, ns) in prefixes
        .iter()
        .map(|(p, n)| (p.as_str(), n.as_str()))
        .chain(STANDARD_PREFIXES.iter().copied())
    {
        if let std::collections::hash_map::Entry::Vacant(e) = prefix_map.entry(p) {
            let next_len = head
                .len()
                .saturating_add(p.len())
                .saturating_add(ns.len())
                .saturating_add(12);
            if next_len > rdf::MAX_RETAINED_BYTES {
                return Err(rdf::limit_err(format!(
                    "SPIN prefix declarations exceed maximum size ({} bytes)",
                    rdf::MAX_RETAINED_BYTES
                )));
            }
            e.insert(ns);
            head.push_str(&format!("PREFIX {p}: <{ns}>\n"));
        }
    }
    let mut cache = template::HierarchyCache::default();
    let mut out = Graph::new();
    let mut n = 0usize;
    let mut fresh = || {
        n += 1;
        BlankNode::new_unchecked(format!("spinr{n}"))
    };
    let check = CandidateCheck {
        prefix_head: &head,
        prefixes: template::KnownPrefixes::new(prefix_map),
        require_construct: true,
    };
    for (class, rule) in pairs {
        let Term::NamedNode(class) = class else {
            bail!("the SPIN rule {rule} belongs to {class}, which is not an IRI");
        };
        let mut rule_budget = rdf::WorkBudget::new(rdf::MAX_NODES);
        let text = query_to_sparql(&g, extra, &rule, Some(&check), &mut rule_budget, &mut cache)
            .with_context(|| format!("translating SPIN rule {rule} of {class}"))?;
        let shape = fresh();
        let r = fresh();
        // a variable named this in the parsed query, not a word in a comment or a
        // longer variable name
        let full_len = head.len().saturating_add(text.len());
        if full_len > rdf::MAX_RETAINED_BYTES {
            return Err(rdf::limit_err(format!(
                "SPIN rule query exceeds maximum parse size ({} bytes)",
                rdf::MAX_RETAINED_BYTES
            )))
            .with_context(|| format!("the SPARQL query of the SPIN rule {rule}"));
        }
        let full = format!("{head}{text}");
        let parsed = sparkles_core::sparql::parse_query_with_max_resolved_iri_bytes(
            &full,
            None,
            &[],
            rule_budget.remaining_bytes(),
        )
        .map_err(|e| {
            rdf::map_core_parse_error(e, &format!("the SPARQL query of the SPIN rule {rule}"))
        })?;
        if !matches!(parsed, Query::Construct { .. }) {
            bail!("the SPIN rule {rule} of {class} must be a CONSTRUCT query");
        }
        let mentions_this = mentions_this(&parsed.to_string());
        let target = if mentions_this {
            sh::TARGET_CLASS
        } else {
            sh::TARGET_NODE
        };
        out.insert(&Triple::new(shape.clone(), rdf_vocab::TYPE, sh::NODE_SHAPE));
        out.insert(&Triple::new(shape.clone(), target, class.clone()));
        out.insert(&Triple::new(shape.clone(), sh::RULE, r.clone()));
        out.insert(&Triple::new(r.clone(), rdf_vocab::TYPE, sh::SPARQL_RULE));
        out.insert(&Triple::new(
            r,
            sh::CONSTRUCT,
            Literal::new_simple_literal(full),
        ));
    }
    Ok(out)
}

/// Whether the text of a parsed query, in which every variable is written `?name`, uses
/// the variable `this` outside its string literals and IRIs.
fn mentions_this(q: &str) -> bool {
    let b: Vec<char> = q.chars().collect();
    let word = |c: Option<&char>| c.is_some_and(|c| crate::sparql::varname_char(*c));
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < b.len() {
        match (quote, b[i]) {
            (Some(_), '\\') => i += 1,
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, c @ ('"' | '\'')) => quote = Some(c),
            // an IRI, which a comparison's `<` never starts, since it is followed by a
            // space or `=`
            (None, '<')
                if b.get(i + 1)
                    .is_some_and(|n| !n.is_whitespace() && *n != '=') =>
            {
                quote = Some('>');
            }
            (None, '?') if b[i + 1..].starts_with(&['t', 'h', 'i', 's']) && !word(b.get(i + 5)) => {
                return true;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

#[cfg(test)]
#[path = "spin_tests.rs"]
mod tests;

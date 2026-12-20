//! Graph placement for Ask. Only the caller's scoped queries can establish
//! visibility. Keep the inventory independent of the question and linker.
use super::{Asking, UsageScope, grounding, prompts};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fmt::Write;

/// A bare GRAPH pattern lets the planner read graph sizes for the caller's
/// view. Allow one row for the inferred graph and one to detect overflow.
pub(super) fn graph_counts(limit: usize) -> String {
    format!(
        "SELECT ?g (COUNT(*) AS ?n) WHERE {{ GRAPH ?g {{ ?s ?p ?o }} }}
         GROUP BY ?g ORDER BY DESC(?n) ?g LIMIT {}",
        limit + 2
    )
}

pub(super) fn graph_term_query(graph: Option<&str>, classes: bool, limit: usize) -> String {
    const SAMPLE: usize = 512;
    // Sample a graph prefix before selecting rdf:type. Binding the predicate
    // inside GRAPH instead reads the type index across every graph.
    let (sample, filter) = match (graph, classes) {
        (Some(g), true) => (
            format!("SELECT ?p ?t WHERE {{ GRAPH <{g}> {{ ?s ?p ?t }} }}"),
            "FILTER(?p = <http://www.w3.org/1999/02/22-rdf-syntax-ns#type>)",
        ),
        (Some(g), false) => (
            format!("SELECT ?t WHERE {{ GRAPH <{g}> {{ ?s ?t ?o }} }}"),
            "",
        ),
        (None, true) => ("SELECT ?t WHERE { ?s a ?t }".to_owned(), ""),
        (None, false) => ("SELECT ?t WHERE { ?s ?t ?o }".to_owned(), ""),
    };
    format!(
        "SELECT ?t (COUNT(*) AS ?n) WHERE {{
            {{ {sample} LIMIT {SAMPLE} }} {filter}
        }} GROUP BY ?t ORDER BY DESC(?n) ?t LIMIT {limit}"
    )
}

impl UsageScope {
    fn from_probe(inferred: String, result: Option<Value>) -> Self {
        let rows = result
            .as_ref()
            .filter(|v| v["truncated"].is_null())
            .and_then(|v| v["rows"].as_array());
        Self {
            named: rows.is_some_and(|r| !r.is_empty()),
            discovery_failed: rows.is_none(),
            inferred,
        }
    }

    pub(super) fn schema_args(&self, limit: usize, question: Option<&str>) -> Value {
        let mut args = json!({"section":"summary","limit":limit});
        if self.named {
            args["graph"] = "union".into();
        }
        if let Some(q) = question {
            args["query"] = q.into();
        }
        args
    }

    pub(super) fn column(&self) -> &'static str {
        if self.named { " ?g" } else { "" }
    }
}

impl Asking<'_, '_> {
    pub(super) fn usage_scope(&self) -> UsageScope {
        // Skip the probe when the current store has only default quads.
        // A branch or historical request can have a different set of graphs.
        if self.o.branch.is_none()
            && self.o.at.is_none()
            && let Ok(ds) = self.server.dataset(self.principal, Some(&self.o.dataset))
        {
            let snap = self
                .server
                .ask_snapshot()
                .cloned()
                .unwrap_or_else(|| ds.store.snapshot());
            let default = sparkles::id::Id::DEFAULT_GRAPH.0;
            let inserts = &snap.delta.ins[sparkles::index::Perm::Gspo.index()];
            if (snap.generation.meta.quads == 0
                || snap.generation.stats.graphs.as_slice()
                    == [(default, snap.generation.meta.quads)])
                && inserts.count_between(
                    &[default, 0, 0, 0],
                    &[default, u64::MAX, u64::MAX, u64::MAX],
                ) == inserts.len()
            {
                return UsageScope::default();
            }
        }
        let inferred = if self.o.reasoning == Some(true) {
            String::new()
        } else {
            format!(" FILTER(?{{g}} != <{}>)", crate::http::INFERRED_GRAPH)
        };
        let result = self
            .bounded_query(format!(
                "SELECT ?g WHERE {{ GRAPH ?g {{ ?s ?p ?o }}{} }} LIMIT 1",
                inferred.replace("{g}", "g")
            ))
            .ok();
        UsageScope::from_probe(inferred, result)
    }

    pub(super) fn graph_inventory(
        &self,
        scope: &UsageScope,
        context_tokens: u64,
        prefixes: &mut Map<String, Value>,
    ) -> String {
        let small = context_tokens < super::SMALL_CONTEXT;
        let (limit, bytes) = if context_tokens < super::TINY_CONTEXT {
            (10, 2200)
        } else if small {
            (24, 4400)
        } else {
            (24, 10000)
        };
        let mut out = String::from("\nGraph inventory (sampled classes and predicates):\n");
        let default = self
            .usage_query("SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }".into())
            .and_then(|v| grounding::result_count(&v["rows"][0][0]));
        match default {
            Some(0) => out.push_str("Default graph: empty\n"),
            Some(n) => {
                let _ = writeln!(out, "Default graph: populated ({n} triples)");
            }
            None => out.push_str("Default graph: unknown\n"),
        }
        let counts = self.usage_query(graph_counts(limit)).unwrap_or_default();
        let mut graphs = vec![];
        let mut omitted = !counts["truncated"].is_null();
        for row in counts["rows"].as_array().into_iter().flatten() {
            let Some(g) = grounding::result_iri(&row[0], &counts["prefixes"]) else {
                omitted = true;
                continue;
            };
            if !scope.inferred.is_empty() && g == crate::http::INFERRED_GRAPH {
                continue;
            }
            if !grounding::safe_iri(&g) || g.len() > 512 || graphs.len() >= limit {
                omitted = true;
                continue;
            }
            let Some(n) = grounding::result_count(&row[1]) else {
                continue;
            };
            if let Some((name, _)) = row[0].as_str().and_then(|s| s.split_once(':'))
                && let Some(ns) = counts["prefixes"].get(name)
            {
                prefixes.insert(name.to_owned(), ns.clone());
            }
            graphs.push((g, n));
        }
        if graphs.is_empty() {
            out.push_str("Named graphs present, inventory unavailable.\n");
            return out;
        }
        if default != Some(0) {
            self.graph_terms(None, if small { 4 } else { 24 }, prefixes, &mut out);
        }
        let metadata = if self.o.report_context {
            self.graph_metadata(scope, &graphs, small)
        } else {
            BTreeMap::new()
        };
        out.push_str("Named graphs:\n");
        for (g, n) in graphs {
            let mut line = format!("{} ({n} quads)", grounding::compact(&g, prefixes));
            if let Some(text) = metadata.get(&g) {
                line.push_str(text);
            }
            self.graph_terms(Some(&g), if small { 4 } else { 14 }, prefixes, &mut line);
            if out.len() + line.len() > bytes {
                omitted = true;
                break;
            }
            out.push_str(&line);
        }
        if omitted {
            out.push_str("Additional named graphs omitted.\n");
        }
        out
    }

    /// Labels and comments are data. Only probe them when rows may leave.
    fn graph_metadata(
        &self,
        scope: &UsageScope,
        graphs: &[(String, u64)],
        small: bool,
    ) -> BTreeMap<String, String> {
        let mut labels = BTreeMap::<String, String>::new();
        let mut values = String::new();
        for (g, _) in graphs {
            let _ = write!(values, "<{g}> ");
        }
        let metadata = scope.view("?g ?p ?text", "source");
        let query = format!(
            "SELECT ?g ?p (MIN(STR(?text)) AS ?value) WHERE {{
                VALUES ?g {{ {values} }}
                VALUES ?p {{ <http://www.w3.org/2000/01/rdf-schema#label> <http://www.w3.org/2000/01/rdf-schema#comment> }}
                {metadata} FILTER(isLiteral(?text))
            }} GROUP BY ?g ?p ORDER BY ?g ?p LIMIT 48"
        );
        if let Some(v) = self.usage_query(query) {
            for row in v["rows"].as_array().into_iter().flatten() {
                let (Some(g), Some(p), Some(text)) = (
                    grounding::result_iri(&row[0], &v["prefixes"]),
                    grounding::result_iri(&row[1], &v["prefixes"]),
                    row[2].as_str(),
                ) else {
                    continue;
                };
                let kind = if p.ends_with("#label") {
                    "label"
                } else {
                    "comment"
                };
                let text = serde_json::from_str::<String>(text).unwrap_or_else(|_| text.to_owned());
                let literal = Value::from(prompts::cut(&text, if small { 60 } else { 160 }));
                let _ = write!(labels.entry(g).or_default(), " {kind} {literal}");
            }
        }
        labels
    }

    /// Bound the input to each aggregation independently so a large graph
    /// cannot crowd another graph's vocabulary out of the inventory.
    fn graph_terms(
        &self,
        graph: Option<&str>,
        limit: usize,
        prefixes: &mut Map<String, Value>,
        out: &mut String,
    ) {
        for (kind, classes) in [("classes", true), ("predicates", false)] {
            let query = graph_term_query(graph, classes, limit);
            let Some(v) = self.usage_query(query) else {
                continue;
            };
            let mut first = true;
            for row in v["rows"].as_array().into_iter().flatten() {
                let Some(iri) = grounding::result_iri(&row[0], &v["prefixes"])
                    .filter(|i| grounding::safe_iri(i))
                else {
                    continue;
                };
                if let Some((name, _)) = row[0].as_str().and_then(|s| s.split_once(':'))
                    && let Some(ns) = v["prefixes"].get(name)
                    && prefixes.len() < 48
                    && iri.len() <= 256
                {
                    prefixes.insert(name.to_owned(), ns.clone());
                }
                let term = grounding::compact(&iri, prefixes);
                if term.len() <= 160 {
                    if first {
                        let _ = write!(out, " {kind}:");
                        first = false;
                    }
                    let _ = write!(out, " {term}");
                }
            }
        }
        out.push('\n');
    }

    /// The linker already searches every visible graph, but displays triples
    /// without their sources. Fetch subject memberships for its bounded display.
    pub(super) fn entity_graphs(
        &self,
        scope: &UsageScope,
        entities: &mut [Value],
        link_prefixes: &Value,
        prefixes: &Map<String, Value>,
    ) -> String {
        let mut values = String::new();
        for m in entities.iter() {
            for c in m["candidates"].as_array().into_iter().flatten() {
                if let Some(iri) = grounding::result_iri(&c["iri"], link_prefixes)
                    .filter(|iri| grounding::safe_iri(iri) && iri.len() <= 512)
                {
                    let _ = write!(values, "<{iri}> ");
                }
            }
        }
        if values.is_empty() {
            return String::new();
        }
        let Some(rows) = self.usage_query(format!(
            "SELECT DISTINCT ?e ?g WHERE {{ VALUES ?e {{ {values} }} {} }} ORDER BY ?e ?g LIMIT 200", scope.view("?e ?p ?o", "g")
        )) else { return String::new() };
        let mut found = BTreeMap::<String, Vec<String>>::new();
        for row in rows["rows"].as_array().into_iter().flatten() {
            if let Some(e) = grounding::result_iri(&row[0], &rows["prefixes"]) {
                let names = found.entry(e).or_default();
                if names.len() < 6 {
                    names.push(graph_name(&row[1], &rows["prefixes"], prefixes));
                }
            }
        }
        let mut out = String::new();
        for m in entities {
            for c in m["candidates"].as_array_mut().into_iter().flatten() {
                if let Some(e) = grounding::result_iri(&c["iri"], link_prefixes)
                    && let Some(names) = found.get(&e)
                {
                    c["graphs"] = json!(names);
                    let line = format!(
                        "  {} as subject in: {}\n",
                        grounding::compact(&e, prefixes),
                        names.join(", ")
                    );
                    if out.len() + line.len() <= 4096 {
                        out.push_str(&line);
                    }
                }
            }
        }
        out
    }
}

pub(super) fn graph_name(cell: &Value, source: &Value, prefixes: &Map<String, Value>) -> String {
    if cell.is_null() {
        return "default".into();
    }
    grounding::result_iri(cell, source)
        .map(|g| grounding::compact(&g, prefixes))
        .unwrap_or_else(|| "named graph".into())
}

/// FROM can explicitly load a named graph as the default. FROM NAMED alone
/// still needs a GRAPH pattern. Look inside subqueries and EXISTS expressions.
pub(super) fn omits_graph(query: &spargebra::Query) -> bool {
    use spargebra::{Query, algebra::GraphPattern};
    let (pattern, dataset) = match query {
        Query::Select {
            pattern, dataset, ..
        }
        | Query::Ask {
            pattern, dataset, ..
        }
        | Query::Construct {
            pattern, dataset, ..
        }
        | Query::Describe {
            pattern, dataset, ..
        } => (pattern, dataset),
    };
    dataset.as_ref().is_none_or(|d| d.default.is_empty())
        && sparkles::sparql::visit_graph_patterns(pattern, |p| {
            if matches!(p, GraphPattern::Graph { .. }) {
                Err(())
            } else {
                Ok(())
            }
        })
        .is_ok()
}

#[test]
fn failed_named_graph_probe_prevents_default_only_redirect() {
    let lookup = |q: String| {
        let rows = if q.contains("<urn:alias>") {
            json!([["<urn:target>"]])
        } else {
            json!([])
        };
        Some(json!({"rows":rows}))
    };
    let known = UsageScope::from_probe(String::new(), Some(json!({"rows":[]})));
    assert_eq!(
        known.redirect("urn:alias", lookup).as_deref(),
        Some("urn:target")
    );
    for probe in [None, Some(json!({"rows":[], "truncated":"maxBytes"}))] {
        let unknown = UsageScope::from_probe(String::new(), probe);
        assert!(unknown.redirect("urn:alias", lookup).is_none());
    }
}

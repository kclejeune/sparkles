//! Graph placement for Ask. Only the caller's scoped queries can establish
//! visibility. Keep the inventory independent of the question and linker.
use super::{Asking, UsageScope, grounding, prompts};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fmt::Write;

impl UsageScope {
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
            let snap = ds.store.snapshot();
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
        let named = self
            .bounded_query(format!(
                "SELECT ?g WHERE {{ GRAPH ?g {{ ?s ?p ?o }}{} }} LIMIT 1",
                inferred.replace("{g}", "g")
            ))
            .is_ok_and(|v| v["rows"][0].is_array());
        UsageScope { named, inferred }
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
        let counts = self.usage_query(format!(
            "SELECT ?g (COUNT(*) AS ?n) WHERE {{ GRAPH ?g {{ ?s ?p ?o }}{} }} GROUP BY ?g ORDER BY DESC(?n) ?g LIMIT {}",
            scope.inferred.replace("{g}", "g"), limit + 1
        )).unwrap_or_default();
        let mut graphs = vec![];
        let mut values = String::new();
        let mut omitted = !counts["truncated"].is_null();
        for row in counts["rows"].as_array().into_iter().flatten() {
            let Some(g) = grounding::result_iri(&row[0], &counts["prefixes"])
                .filter(|g| grounding::safe_iri(g) && g.len() <= 512 && graphs.len() < limit)
            else {
                omitted = true;
                continue;
            };
            let Some(n) = grounding::result_count(&row[1]) else {
                continue;
            };
            let _ = write!(values, "<{g}> ");
            graphs.push((g, n));
        }
        if graphs.is_empty() {
            out.push_str("Named graphs present, inventory unavailable.\n");
            return out;
        }
        if let Some(p) = counts["prefixes"].as_object() {
            prefixes.extend(p.clone());
        }
        // Probe the default vocabulary separately so a large default graph
        // cannot crowd the named graphs out of the bounded results.
        let mut cues = BTreeMap::new();
        self.graph_terms(
            Some(&values),
            if small { 4 } else { 14 },
            prefixes,
            &mut cues,
        );
        if default != Some(0) {
            self.graph_terms(None, if small { 4 } else { 24 }, prefixes, &mut cues);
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
                let _ = write!(cues.entry(g).or_default().metadata, " {kind} {literal}");
            }
        }
        if let Some(cue) = cues.get("") {
            cue.write(&mut out);
        }
        out.push_str("Named graphs:\n");
        for (g, n) in graphs {
            let mut line = format!("{} ({n} quads)", grounding::compact(&g, prefixes));
            if let Some(cue) = cues.get(&g) {
                cue.write(&mut line);
            } else {
                line.push('\n');
            }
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

    /// Frequency-ordered cues per graph. Break ties by term and graph so a
    /// different question or execution order cannot move the cache boundary.
    fn graph_terms(
        &self,
        graphs: Option<&str>,
        limit: usize,
        prefixes: &mut Map<String, Value>,
        cues: &mut BTreeMap<String, Cues>,
    ) {
        for (classes, pattern) in [(true, "?s a ?t"), (false, "?s ?t ?o")] {
            let (col, body, max) = match graphs {
                Some(values) => (
                    " ?g",
                    format!("VALUES ?g {{ {values} }} GRAPH ?g {{ {pattern} }}"),
                    200,
                ),
                None => ("", pattern.to_owned(), limit),
            };
            let query = format!(
                "SELECT ?t{col} (COUNT(*) AS ?n) WHERE {{ {body} }}
                 GROUP BY ?t{col} ORDER BY DESC(?n) ?t{col} LIMIT {max}"
            );
            let Some(v) = self.usage_query(query) else {
                continue;
            };
            for row in v["rows"].as_array().into_iter().flatten() {
                let graph = if graphs.is_some() {
                    let Some(g) = grounding::result_iri(&row[1], &v["prefixes"]) else {
                        continue;
                    };
                    g
                } else {
                    String::new()
                };
                let cue = cues.entry(graph).or_default();
                let list = if classes {
                    &mut cue.classes
                } else {
                    &mut cue.predicates
                };
                if list.len() >= limit {
                    continue;
                }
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
                    list.push(term);
                }
            }
        }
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

#[derive(Default)]
struct Cues {
    metadata: String,
    classes: Vec<String>,
    predicates: Vec<String>,
}

impl Cues {
    fn write(&self, out: &mut String) {
        out.push_str(&self.metadata);
        for (kind, names) in [("classes", &self.classes), ("predicates", &self.predicates)] {
            if !names.is_empty() {
                let _ = write!(out, " {kind}: {}", names.join(" "));
            }
        }
        out.push('\n');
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

//! C33 templates are read-only drafts. Only assert_facts may publish the draft,
//! after normal C17 term, permission, provenance, guard and review checks.
use super::Outcome;
use super::errors::ToolError;
use super::memory::{
    DEFAULT_GRAPH, RDF_TYPE, assert::sparql_term, evidence_budget::EvidenceBudget, iri_arg,
};
use super::tools::{Tools, dataset_prefixes, parse};
use crate::auth::Endpoint;
use oxrdf::{Graph, NamedOrBlankNode, Term, Triple};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sparkles::schema::constraints::PropertyConstraint;
use sparkles_shacl::constraints::{Checked, graph_templates, template_constraints};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Args {
    dataset: Option<String>,
    shapes_graph: Option<String>,
    class: Option<String>,
    subject: Option<String>,
    graph: Option<String>,
    values: Option<BTreeMap<String, Vec<String>>>,
    timeout_seconds: Option<f64>,
}

fn unavailable() -> ToolError {
    ToolError::new(
        "template-unavailable",
        404,
        "no readable shape template for this selection",
    )
}

impl Tools<'_> {
    pub(super) fn shape_template(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        let a: Args = parse(args)?;
        let ds = self.dataset(a.dataset.as_deref())?;
        self.info_endpoint(&ds.name)?;
        let timeout = self.timeout(a.timeout_seconds)?;
        let deadline = self.deadline(timeout);
        let ctx = self.ctx(&[], timeout.as_secs_f64());
        let check = || {
            let mut ctl = sparkles::task::Control::with_cancel(self.call.cancel.clone());
            ctl.deadline = Some(deadline);
            ctl.check().map_err(|e| ctx.engine(e))
        };
        check()?;
        let mut budget = EvidenceBudget::new(self.cfg().max_bytes);
        let reader = self.reader(&ds, None, None, Some(false), deadline, &ctx)?;
        let prefixes = dataset_prefixes(&ds);
        let iri = |s: &str| iri_arg(s, &prefixes, "template terms");
        let info = self.call.principal.view(&ds.name, Endpoint::Info);
        let readable = |graph: &str| {
            [info.as_deref(), reader.opts.graphs.as_deref()]
                .into_iter()
                .flatten()
                .all(|v| {
                    !v.hides_triples()
                        && if graph == "default" || graph == DEFAULT_GRAPH {
                            v.read.default_graph()
                        } else {
                            v.read.allows_iri(graph)
                        }
                })
        };
        let class = a.class.as_deref().map(iri).transpose()?;
        let selected = class.as_ref().map(|n| n.as_str());
        let preparation = self
            .call
            .preparation
            .as_ref()
            .ok_or_else(|| ToolError::internal(&self.call.request_id))?
            .checked_for_query(&reader.opts)
            .map_err(|e| ctx.engine(e))?;
        let held = std::cell::RefCell::new(preparation.reserve(0).map_err(|e| ctx.engine(e))?);
        let charge = |bytes| {
            if bytes == 0 {
                preparation.check()
            } else {
                held.borrow_mut().grow_by(bytes)
            }
        };
        let classes = if let Some(g) = &a.shapes_graph {
            let pattern = if g == "default" {
                if !readable(g) {
                    return Err(unavailable());
                }
                "?s ?p ?o".to_owned()
            } else {
                let g = iri(g)?;
                if !readable(g.as_str()) {
                    return Err(unavailable());
                }
                format!("GRAPH {g} {{ ?s ?p ?o }}")
            };
            // Resolve through the normal query view, including evidence protections.
            // Never compile a prefix of a larger graph as a complete shape.
            let rows = reader
                .execute(
                    &format!("SELECT ?s ?p ?o WHERE {{ {pattern} }} LIMIT 4097"),
                    reader.timed().map_err(|e| ctx.engine(e))?,
                )
                .and_then(|r| r.rows())
                .map_err(|e| ctx.engine(e))?;
            if rows.is_empty() {
                return Err(unavailable());
            }
            if rows.len() > 4096 {
                return Err(ToolError::bad_argument("shapesGraph exceeds 4096 triples"));
            }
            let mut graph = Graph::new();
            for row in rows.iter() {
                let bytes = row
                    .values()
                    .iter()
                    .flatten()
                    .map(sparkles::access::preparation::term_heap_bytes)
                    .sum::<usize>();
                // Graph indexes, term copies and parser-owned RDF terms.
                charge(1024 + 4 * bytes as u64).map_err(|e| ctx.engine(e))?;
                let mut cells = row.values().iter().flatten().cloned();
                let s = match cells.next() {
                    Some(Term::NamedNode(n)) => NamedOrBlankNode::NamedNode(n),
                    Some(Term::BlankNode(n)) => NamedOrBlankNode::BlankNode(n),
                    _ => return Err(unavailable()),
                };
                let (Some(Term::NamedNode(p)), Some(o)) = (cells.next(), cells.next()) else {
                    return Err(unavailable());
                };
                graph.insert(Triple::new(s, p, o).as_ref());
            }
            drop(rows);
            graph_templates(&graph, selected, deadline, &charge).map_err(|e| match e
                .downcast::<sparkles::Error>()
            {
                Ok(error) => ctx.engine(error),
                Err(error) => ToolError::bad_argument(format!("invalid shapesGraph: {error}")),
            })?
        } else {
            let guard = ds.dataset.write_guard().ok_or_else(unavailable)?;
            let shacl = guard.shacl().ok_or_else(unavailable)?;
            let config = &shacl.config().shapes;
            if !config.graphs.iter().flatten().all(|g| readable(g))
                || [info.as_deref(), reader.opts.graphs.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|v| v.hides_triples())
            {
                return Err(unavailable());
            }
            let checked = Checked::OnWrite {
                mode: shacl.config().mode,
                threshold: shacl.config().threshold,
            };
            template_constraints(&shacl.shapes(), checked, selected, &charge)
                .map_err(|e| ctx.engine(e))?
        };
        check()?;
        let mut out = json!({"dataset":ds.name,"commit": reader.commit()});
        let Some(class) = class else {
            if a.subject.is_some() || a.graph.is_some() || a.values.is_some() {
                return Err(ToolError::bad_argument(
                    "class is required to fill a template",
                ));
            }
            out["classes"] = classes
                .into_iter()
                .map(|c| Value::String(c.class))
                .collect();
            return Ok(Outcome::Structured(out));
        };
        let c = classes
            .into_iter()
            .find(|c| c.class == class.as_str())
            .ok_or_else(unavailable)?;
        let mut fields: BTreeMap<&str, Vec<&PropertyConstraint>> = BTreeMap::new();
        for p in &c.properties {
            charge(128 + p.path.len() as u64).map_err(|e| ctx.engine(e))?;
            fields.entry(&p.path).or_default().push(p);
        }
        let mut supplied = BTreeMap::new();
        let applying = a.values.is_some();
        if applying && (a.subject.is_none() || a.graph.is_none()) {
            return Err(ToolError::bad_argument("values require subject and graph"));
        }
        for (path, terms) in a.values.unwrap_or_default() {
            let path = iri(&path)?.into_string();
            if !fields.contains_key(path.as_str()) || supplied.insert(path, terms).is_some() {
                return Err(ToolError::bad_argument(
                    "unknown or repeated template property",
                ));
            }
        }
        let subject = iri(a.subject.as_deref().unwrap_or("urn:example:subject"))?.to_string();
        let graph = iri(a.graph.as_deref().unwrap_or("urn:example:memory"))?;
        if graph.as_str() == DEFAULT_GRAPH || graph.as_str() == crate::http::INFERRED_GRAPH {
            return Err(ToolError::bad_argument(
                "graph must be a writable named graph",
            ));
        }
        let mut facts =
            vec![json!({"s":subject,"p":format!("<{RDF_TYPE}>"),"o":class.to_string()})];
        budget.charge(&facts[0]).map_err(|e| ctx.engine(e))?;
        let mut rules = vec![
            json!({"contains":{"properties":{"p":{"const":format!("<{RDF_TYPE}>")},"o":{"const":class.to_string()}}}}),
        ];
        let mut predicates = BTreeSet::from([format!("<{RDF_TYPE}>")]);
        let pv = prefixes.into_iter().collect::<Vec<_>>();
        for (path, constraints) in fields {
            check()?;
            let min = constraints
                .iter()
                .filter_map(|p| p.min_count)
                .max()
                .unwrap_or(0);
            let max = constraints
                .iter()
                .filter_map(|p| p.max_count)
                .min()
                .unwrap_or(500);
            if min > max || min > 500 {
                return Err(ToolError::bad_argument(format!(
                    "unsatisfiable cardinality for {path}"
                )));
            }
            let pred = format!("<{path}>");
            predicates.insert(pred.clone());
            let rule = json!({"contains":{"properties":{"p":{"const":pred}}},"minContains":min,"maxContains":max});
            budget.charge(&rule).map_err(|e| ctx.engine(e))?;
            rules.push(rule);
            let mut objects = BTreeSet::new();
            if path == RDF_TYPE {
                for p in &constraints {
                    validate_term(p, &Term::NamedNode(class.clone()))?;
                }
                objects.insert(class.to_string());
            }
            if applying {
                let terms = supplied.remove(path).unwrap_or_default();
                if terms.len() > 500 {
                    return Err(ToolError::bad_argument("at most 500 facts per template"));
                }
                for raw in terms {
                    check()?;
                    let term = sparql_term(&raw, &pv)
                        .or_else(|_| oxrdf::NamedNode::new(&raw).map(Term::NamedNode))
                        .map_err(|_| {
                            ToolError::bad_argument(format!("invalid RDF term for {path}"))
                        })?;
                    for p in &constraints {
                        validate_term(p, &term)?;
                    }
                    if !objects.insert(term.to_string()) {
                        return Err(ToolError::bad_argument(format!(
                            "duplicate value for {path}"
                        )));
                    }
                }
            } else {
                let required = min.max(u64::from(max > 0));
                for i in objects.len() as u64..required {
                    check()?;
                    let term = example_term(&constraints, i);
                    let validation = sparql_term(&term, &pv)
                        .map_err(|_| {
                            ToolError::bad_argument("cannot generate a ground term for this shape")
                        })
                        .and_then(|parsed| {
                            constraints
                                .iter()
                                .try_for_each(|p| validate_term(p, &parsed))
                        });
                    if min == 0 && validation.is_err() {
                        break;
                    }
                    validation?;
                    objects.insert(term);
                }
            }
            if !(min..=max).contains(&(objects.len() as u64))
                || facts.len() + objects.len() - usize::from(path == RDF_TYPE) > 500
            {
                return Err(ToolError::bad_argument(format!(
                    "invalid number of values for {path} or more than 500 facts"
                )));
            }
            for o in objects {
                if path != RDF_TYPE || o != class.to_string() {
                    let fact = json!({"s":subject,"p":pred,"o":o});
                    budget.charge(&fact).map_err(|e| ctx.engine(e))?;
                    facts.push(fact);
                }
            }
        }
        check()?;
        out["class"] = class.as_str().into();
        out["constraints"] = json!(c);
        let subject_schema = if a.subject.is_some() {
            json!({"const":subject})
        } else {
            json!({"type":"string","minLength":1})
        };
        let graph_schema = if a.graph.is_some() {
            json!({"const":graph.to_string()})
        } else {
            json!({"type":"string","minLength":1})
        };
        out["schema"] = json!({"type":"object","required":["graph","facts"],"properties":{
            "graph":graph_schema,
            "facts":{"type":"array","uniqueItems":true,"maxItems":500,"items":{"type":"object","required":["s","p","o"],
                "properties":{"s":subject_schema,"p":{"enum":predicates},"o":{"type":"string","minLength":1}}},
                "allOf":rules}
        }});
        let mut draft = json!({"graph":graph.to_string(),"facts":facts,"dryRun":true});
        if let Some(branch) = &self.call.principal.branch {
            draft["branch"] = branch.as_ref().into();
        }
        out[if applying { "assertion" } else { "example" }] = draft;
        Ok(Outcome::Structured(out))
    }
}

fn validate_term(p: &PropertyConstraint, term: &Term) -> Result<(), ToolError> {
    let kind = p
        .node_kind
        .as_deref()
        .and_then(|s| s.rsplit_once('#'))
        .map(|(_, k)| k);
    let ok = match term {
        Term::NamedNode(_) => {
            p.datatype.is_none()
                && matches!(kind, None | Some("IRI" | "BlankNodeOrIRI" | "IRIOrLiteral"))
        }
        Term::Literal(l) => {
            p.class.is_empty()
                && p.datatype
                    .as_ref()
                    .is_none_or(|d| d == l.datatype().as_str())
                && matches!(
                    kind,
                    None | Some("Literal" | "BlankNodeOrLiteral" | "IRIOrLiteral")
                )
        }
        _ => false,
    };
    if !ok {
        return Err(ToolError::bad_argument(format!(
            "wrong datatype or node kind for {}",
            p.path
        )));
    }
    Ok(())
}

fn example_term(properties: &[&PropertyConstraint], index: u64) -> String {
    if properties
        .iter()
        .any(|p| !p.class.is_empty() || p.node_kind.as_deref().is_some_and(|k| k.ends_with("IRI")))
    {
        return format!("<urn:example:object:{index}>");
    }
    let Some(datatype) = properties.iter().find_map(|p| p.datatype.as_deref()) else {
        return format!("\"value {index}\"");
    };
    let lexical = match datatype.rsplit('#').next().unwrap_or_default() {
        "date" => format!("{}-01-01", 2000 + index),
        "dateTime" => format!("{}-01-01T00:00:00Z", 2000 + index),
        "boolean" => (index == 0).to_string(),
        "string" => format!("value {index}"),
        _ => (index + 1).to_string(),
    };
    format!("\"{lexical}\"^^<{datatype}>")
}

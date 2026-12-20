//! C33 read-only compositions. Reuse the caller, preparation, pool grant and
//! absolute deadline. The request-local pin also detects dataset/branch replacement.
use super::errors::ToolError;
use super::memory::{evidence_budget::EvidenceBudget, iri_arg};
use super::schemas::*;
use super::tools::{Tools, bounded, dataset_prefixes, parse};
use super::{McpConfig, Outcome};
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub(super) const NAMES: [&str; 3] = ["impact_analysis", "recommend", "explain_path"];

pub(super) fn definitions(cfg: &McpConfig) -> Vec<ToolDef> {
    let common = |required| {
        input_obj(required)
            .with_read_snapshot(cfg)
            .strs("source")
            .p("predicates", str_list(20))
            .p("limit", int_range(1, 20).def(5))
    };
    let result = || {
        obj_req("dataset commit status")
            .with_ds_commit()
            .e("status", "complete partial")
    };
    let mut defs = vec![
        ToolDef::read(
            "impact_analysis",
            "Trace downstream impact",
            "Run breadth-first search from source and show supporting shortest paths in the default graph. Predicates select dependency edges. Results are bounded, not proof of causation.",
            common("source"),
            result().objs("reachability paths"),
        ),
        ToolDef::read(
            "recommend",
            "Recommend related entities",
            "Rank visible entities by cosine similarity to source under vectorPredicate and show a shortest connection in either direction for each hit. Uses stored vectors only.",
            common("source vectorPredicate").strs("vectorPredicate"),
            result().obj_arrs("recommendations").with_prefixes(),
        ),
        ToolDef::read(
            "explain_path",
            "Explain a connection",
            "Show shortest paths from source to target and back, with ordered RDF edges. A missing reverse path need not mean the relation is asymmetric.",
            common("source target").strs("target graph"),
            result().objs("forward reverse"),
        ),
    ];
    if cfg!(feature = "shacl") {
        defs.push(ToolDef::read("shape_template", "Prepare a shaped assertion",
            "List target classes of the SHACL guard or shapesGraph. Give class for a JSON Schema and example. Give subject, graph and values (predicate to RDF term strings in arrays) for an assert_facts draft. Preview before writing. The write guard checks full conformance.",
            input_obj("").with_dataset().with_timeout(cfg).strs("shapesGraph class subject graph")
                .p("values", any_obj().additional(str_list(500))),
            obj_req("dataset commit").with_ds_commit().str_arrs("classes").strs("class").objs("constraints schema example assertion")));
    }
    defs
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Request {
    dataset: Option<String>,
    source: String,
    target: Option<String>,
    graph: Option<String>,
    predicates: Option<Vec<String>>,
    vector_predicate: Option<String>,
    limit: Option<u64>,
    reasoning: Option<bool>,
    at: Option<Value>,
    at_commit: Option<u64>,
    timeout_seconds: Option<f64>,
}

fn arguments(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => unreachable!("internal tool arguments are objects"),
    }
}

impl Tools<'_> {
    pub(super) fn composite(
        &self,
        name: &str,
        args: Map<String, Value>,
    ) -> Result<Outcome, ToolError> {
        self.composite_with_limit(name, args, 100_000)
    }

    pub(super) fn composite_with_limit(
        &self,
        name: &str,
        args: Map<String, Value>,
        max_visited: u64,
    ) -> Result<Outcome, ToolError> {
        let a: Request = parse(args)?;
        if (name == "explain_path") != a.target.is_some()
            || (name != "explain_path" && a.graph.is_some())
            || (name == "recommend") != a.vector_predicate.is_some()
        {
            return Err(ToolError::bad_argument(
                "target and optional graph belong to explain_path, vectorPredicate is required only for recommend",
            ));
        }
        let limit = bounded("limit", a.limit, 5, 1, 20)?.min(self.cfg().max_rows as u64);
        if limit == 0 {
            return Err(ToolError::bad_argument("no result rows allowed"));
        }
        let ds = self.dataset(a.dataset.as_deref())?;
        self.read_endpoint(&ds.name, crate::auth::Endpoint::Query)?;
        let timeout = self.timeout(a.timeout_seconds)?;
        let deadline = self.deadline(timeout);
        let ctx = self.ctx(&[], timeout.as_secs_f64());
        let mut ctl = sparkles::task::Control::with_cancel(self.call.cancel.clone());
        ctl.deadline = Some(deadline);
        let check = || ctl.check().map_err(|e| ctx.engine(e));
        check()?;
        let mut read = self.read_pin(&ds, a.at_commit, a.at.as_ref(), deadline)?;
        read.snap = read.snap.pin_live_evidence();
        let commit = read.snap.commit;
        let mut server = self.server.clone();
        server.ask_read = Some(std::sync::Arc::new(super::AskRead {
            dataset: ds.clone(),
            read,
            mixed: Default::default(),
        }));
        let t = Tools {
            server: &server,
            call: self.call,
        };
        let prefixes = dataset_prefixes(&ds);
        let source = iri_arg(&a.source, &prefixes, "source")?;
        let mut result = json!({"dataset":ds.name,"commit":commit,"status":"complete"});
        let mut partial = false;
        let mut budget = EvidenceBudget::new(self.cfg().max_bytes);
        let paths = |budget: &mut EvidenceBudget,
                     from: &str,
                     to: Option<&str>,
                     both: bool|
         -> Result<Value, ToolError> {
            check()?;
            let value = t.search_paths(arguments(json!({
                "dataset":ds.name,"source":from,"target":to,"graph":a.graph,"predicates":a.predicates,
                "direction":if both {"both"} else {"forward"},
                "algorithm":if name == "explain_path" {"allShortest"} else {"shortest"},
                "limit":if both {1} else {limit},"reasoning":a.reasoning,"timeoutSeconds":a.timeout_seconds,
                "maxVisited":max_visited
            })), true)?.into_json_value();
            budget.charge(&value).map_err(|e| ctx.engine(e))?;
            Ok(value)
        };
        let cut = |v: &Value| v["limited"] == true || v["edgesTruncated"] == true;
        if let Some(target) = a.target {
            let forward = paths(&mut budget, &a.source, Some(&target), false)?;
            let reverse = paths(&mut budget, &target, Some(&a.source), false)?;
            partial = cut(&forward) || cut(&reverse);
            result["forward"] = forward;
            result["reverse"] = reverse;
        } else if let Some(predicate) = a.vector_predicate {
            let mut ranking = t
                .similar_entities_with_timeout(
                    arguments(json!({
                        "dataset":ds.name,"entity":a.source,"predicate":predicate,"k":limit,
                        "reasoning":a.reasoning
                    })),
                    timeout,
                    true,
                )?
                .into_json_value();
            result["prefixes"] = ranking["prefixes"].take();
            result["recommendations"] = ranking["hits"].take();
            budget
                .charge(&result["recommendations"])
                .map_err(|e| ctx.engine(e))?;
            if let Some(hits) = result["recommendations"].as_array_mut() {
                partial = hits.len() as u64 == limit;
                for hit in hits {
                    let target = hit["iri"]
                        .as_str()
                        .ok_or_else(|| ToolError::internal(&self.call.request_id))?;
                    if target.starts_with("_:") {
                        partial = true;
                        continue;
                    }
                    let path = paths(&mut budget, &a.source, Some(target), true)?;
                    partial |= path["edgesTruncated"] == true || path["visitLimitReached"] == true;
                    hit["connection"] = path;
                }
            }
        } else {
            let reach = t.graph_algorithm(arguments(json!({
                "dataset":ds.name,"algorithm":"bfs","direction":"forward","predicates":a.predicates,
                "params":{"source":source.as_str()},"limit":limit,"reasoning":a.reasoning,
                "timeoutSeconds":a.timeout_seconds
            })))?.into_json_value();
            budget.charge(&reach).map_err(|e| ctx.engine(e))?;
            let supporting = paths(&mut budget, &a.source, None, false)?;
            partial = reach["limited"] == true || cut(&supporting);
            result["reachability"] = reach;
            result["paths"] = supporting;
        }
        if partial {
            result["status"] = "partial".into();
        }
        check()?;
        Ok(Outcome::Structured(result))
    }
}

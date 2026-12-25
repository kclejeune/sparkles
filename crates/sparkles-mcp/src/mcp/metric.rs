//! Governed metrics over MCP and in Ask (item 1328). A stored definition with a metric is
//! offered as the tool of its newest approved version, and its result is the metric's
//! values with the version and the commit behind them. Ask answers a question that names
//! such a metric with the same run, without a model.

use super::errors::ToolError;
use super::stored::{StoredTool, control};
use super::tools::{Tools, bounded};
use super::{Call, McpServer, Outcome};
use crate::auth::Endpoint;
use serde_json::{Map, Value, json};
use sparkles::metric::{Answer, MAX_ROWS, Run};
use sparkles::stored::metric::{BY, Metric, match_question};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

/// The answer of a metric that a question names.
pub struct MetricAnswer {
    /// The values with their provenance, as the tool of the metric returns them.
    pub json: Value,
    /// The compiled query of the values, which `sparql_query` runs on its own.
    pub query: String,
}

/// The sentences of a metric's tool description after the definition's own.
pub(super) fn description(m: &Metric) -> String {
    let mut what = format!("the {}", m.aggregate.as_str());
    if let Some(v) = &m.measure {
        what.push_str(&format!(" of {v}"));
    }
    if let Some(u) = &m.unit {
        what.push_str(&format!(" in {u}"));
    }
    let by = if m.dimensions.is_empty() {
        "It has no dimensions.".to_string()
    } else {
        format!("Group it by {} with by.", m.dimensions.join(", "))
    };
    format!(
        "A governed metric, {what} with one fact per {}. {by} The result names the metric's version and the commit. Prefer it to a query of your own for this number.",
        m.grain.join(", ")
    )
}

/// The arguments of a metric's tool beside its parameters.
pub(super) fn arguments(
    m: &Metric,
    max_rows: usize,
    timeout: (Value, Value),
) -> Vec<(&'static str, Value)> {
    let max_rows = max_rows.min(MAX_ROWS);
    let mut out = Vec::new();
    if !m.dimensions.is_empty() {
        out.push((
            BY,
            json!({"type":"array","items":{"enum": m.dimensions},"uniqueItems":true,"description":"The dimensions to group by. Without it the result is one value."}),
        ));
    }
    out.extend([
        (
            "maxRows",
            json!({"type":"integer","minimum":1,"maximum":max_rows,"default":100.min(max_rows)}),
        ),
        (
            "atCommit",
            json!({"type":"integer","minimum":0,"description":"Read the snapshot of this commit (the `commit` of an earlier result)."}),
        ),
        ("at", super::schemas::at_sel()),
        (
            "timeoutSeconds",
            json!({"type":"number","exclusiveMinimum":0,"maximum":timeout.0,"default":timeout.1}),
        ),
    ]);
    out
}

impl Tools<'_> {
    /// Run the metric of `tool` with the arguments of its tool.
    pub(super) fn run_metric(
        &self,
        tool: &StoredTool,
        mut args: Map<String, Value>,
    ) -> Result<Answer, ToolError> {
        let params = &tool.stored.definition.parameters;
        // a parameter of the definition keeps its name
        let mut own = Map::new();
        for k in [BY, "maxRows", "atCommit", "at", "timeoutSeconds"] {
            if !params.contains_key(k)
                && let Some(v) = args.remove(k)
            {
                own.insert(k.to_string(), v);
            }
        }
        let by: Vec<String> = control(&mut own, BY)?.unwrap_or_default();
        let cfg_rows = self.cfg().max_rows.min(MAX_ROWS) as u64;
        let max_rows = bounded(
            "maxRows",
            control(&mut own, "maxRows")?,
            100.min(cfg_rows),
            1,
            cfg_rows,
        )?;
        let at_commit: Option<u64> = control(&mut own, "atCommit")?;
        let at: Option<Value> = control(&mut own, "at")?;
        let timeout = self.timeout(control(&mut own, "timeoutSeconds")?)?;
        let ds = self.dataset(Some(&tool.dataset.name))?;
        self.read_endpoint(&ds.name, Endpoint::Query)?;
        let prefix_map = super::tools::dataset_prefixes(&ds);
        let given: BTreeMap<String, Value> = args.into_iter().collect();
        let bindings = tool
            .stored
            .definition
            .bind(&given, &prefix_map)
            .map_err(|e| ToolError::bad_argument(e.to_string()))?;
        let prefixes = super::render::Prefixes::new(&prefix_map);
        let names = prefixes.names();
        let ctx = self.ctx(&names, timeout.as_secs_f64());
        let deadline = self.deadline(timeout);
        let read = self.read_pin(&ds, at_commit, at.as_ref(), deadline)?;
        let mode = Self::reasoning_mode(&ds, None)?;
        // The defaults come from `ds`, which is the branch that the call names. Its name
        // is the one of main, whose views and inferences are of other data. RDFS on read
        // needs no materialization, so the mode alone decides what a run reads, as over
        // HTTP.
        let mut defaults = ds.dataset.query_options();
        ds.dataset
            .stored_inference_view(mode.reads_inferences())
            .apply(&mut defaults);
        let mut opts = self
            .query_options_with_defaults(&ds.name, Endpoint::Query, defaults, deadline, &prefix_map)
            .map_err(|e| ctx.engine(e))?;
        self.apply_demand(&ds, mode, None, None, &mut opts)?;
        let mut answer = sparkles::metric::evaluate(
            &ds.dataset,
            &read.snap,
            &Run {
                name: &tool.query,
                stored: &tool.stored,
                by: &by,
                bindings: &bindings,
                limit: max_rows as usize,
            },
            &opts,
        )
        .map_err(|e| ctx.engine(e))?;
        answer.json["dataset"] = ds.name.clone().into();
        // named here and not by `name_branch`, so that the limit holds for the whole result
        if let Some(b) = self.call.principal.branch.as_deref()
            && b != sparkles::branch::MAIN
        {
            answer.json["branch"] = b.into();
        }
        super::tools::evidence_bytes(&answer.json, self.cfg().max_bytes, &ctx)?;
        Ok(answer)
    }
}

/// The answer of the approved metric of the dataset in `args` that `question` names, or
/// `None` when it names none. Only metrics that `call` may run as a tool and that take no
/// parameters take part. `args` holds `dataset`, and may hold `branch`, `at`, `maxRows` and
/// `timeoutSeconds`.
pub fn ask_metric(
    server: &McpServer,
    question: &str,
    mut args: Map<String, Value>,
    call: &mut Call,
) -> Result<Option<MetricAnswer>, ToolError> {
    server.prepare_call(call)?;
    let dataset = args
        .remove("dataset")
        .and_then(|d| d.as_str().map(str::to_string));
    let tools = server.stored_tools(&call.principal);
    let candidates: Vec<&StoredTool> = tools
        .iter()
        .filter(|t| {
            Some(t.dataset.name.as_str()) == dataset.as_deref()
                && t.stored.definition.metric.is_some()
                && t.stored.definition.parameters.is_empty()
        })
        .collect();
    let Some((name, by)) = match_question(
        question,
        candidates
            .iter()
            .map(|t| (t.query.as_str(), &t.stored.definition)),
    ) else {
        return Ok(None);
    };
    let Some(tool) = candidates.iter().find(|t| t.query == name) else {
        return Ok(None);
    };
    let on_branch = super::branches::branch_call(server, "sparql_query", &mut args, call)?;
    let call = on_branch.as_ref().unwrap_or(call);
    let t = Tools { server, call };
    if call.cancel.load(Ordering::Relaxed) {
        return Err(t.ctx(&[], 0.0).engine(sparkles::Error::Cancelled));
    }
    if let Some(n) = args.get("maxRows").and_then(Value::as_u64) {
        args.insert("maxRows".into(), n.min(MAX_ROWS as u64).into());
    }
    if !by.is_empty() {
        args.insert(BY.into(), json!(by));
    }
    let answer = t.run_metric(tool, args)?;
    Ok(Some(MetricAnswer {
        json: answer.json,
        query: answer.query,
    }))
}

/// A metric's answer as the outcome of its tool.
pub(super) fn outcome(answer: Answer) -> Outcome {
    Outcome::Structured(answer.json)
}

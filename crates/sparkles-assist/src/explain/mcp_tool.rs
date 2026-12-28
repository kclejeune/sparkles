//! `explain_query` notes/model prose (C18 §9.6) and `POST /api/v1/datasets/{ds}/ai/query-explanations` (C18 §6.6.6),
//! registered on `sparkles_mcp::AssistHooks::explain_notes`.

use crate::explain::{self, model};
use crate::models::Role;
use serde::Deserialize;
use serde_json::{Value, json};
use sparkles_mcp::mcp::errors::ToolError;
use sparkles_mcp::mcp::tools::{ExplainArgs, ExplainCore, ReasoningArg, Tools};
use sparkles_mcp::mcp::{Call, McpServer, Outcome};
use std::time::Instant;

/// Execute the `notes: true` (and optional `useServerModel: true`) tail of `explain_query`.
pub fn explain_notes(
    server: &McpServer,
    call: &Call,
    a: &ExplainArgs,
    core: ExplainCore,
    started: Instant,
) -> Result<Outcome, ToolError> {
    let t = Tools { server, call };
    let use_model = a.use_server_model.unwrap_or(false);
    // the JSON form of the plan nests twice as deep as the plan, and reading,
    // cloning and dropping it recurse
    sparkles::sparql::depth::with_stack(core.depth, move || {
        let mut out = core.out;
        let kind = out["queryType"].as_str().unwrap_or("SELECT").to_string();
        let built = explain::build(
            &core.plan_json,
            &a.query,
            &kind,
            &core.prefixes,
            core.stop.as_ref(),
            core.error.is_some(),
        )
        // the explanation reads plans of up to 256 levels and 10,000 nodes
        .map_err(ToolError::bad_argument)?;
        out["plan"] = explain::text_lines(&built.plan).trim_end().into();
        out["nodes"] = built.plan.facts_json();
        out["notes"] = serde_json::to_value(&built.notes).unwrap_or_default();
        out["asks"] = serde_json::to_value(&built.asks).unwrap_or_default();
        // who wrote `asks` and the notes' text: the templates, or the server's model
        out["source"] = "template".into();
        if use_model {
            let ds = t.dataset(a.dataset.as_deref())?;
            let w = explain_with_model(
                server,
                call,
                &ds,
                &a.query,
                &built,
                core.stop.as_ref(),
                started,
            );
            let e = model::explanation(&built.asks, &built.notes, w.as_ref());
            if e["source"] == "model" {
                out["asks"] = e["asks"].clone();
                out["notes"] = e["notes"].clone();
                out["source"] = "model".into();
                out["provider"] = e["provider"].clone();
                out["model"] = e["model"].clone();
            } else if !e["fallback"].is_null() {
                out["fallback"] = e["fallback"].clone();
            }
            if let Some(w) = &w {
                out["usage"] = w.usage();
            }
        }
        Ok(Outcome::Structured(out))
    })
}

/// Whether the dataset lets the `explain` role send its queries to a provider (C18 §3.5).
fn enabled(settings: &crate::assistant::AssistantSettings) -> bool {
    settings.enabled && settings.explain
}

/// The `explain` role's prose for `built`, charged to the calling principal, or
/// `None` when the server has no model providers. A dataset that has not enabled the
/// assistant and its `explain` role calls none, whatever the caller may do.
pub fn explain_with_model(
    server: &McpServer,
    call: &Call,
    ds: &crate::state::Dataset,
    query: &str,
    built: &explain::Built,
    stop: Option<&explain::Stop>,
    started: Instant,
) -> Option<model::Written> {
    let st = &server.state;
    let models = st.models()?;
    let models: &crate::models::Models = &models;
    let settings = crate::assistant::settings(st, ds);
    let refused = |code, message: &str| {
        Some(model::Written {
            checked: None,
            pair: None,
            steps: Vec::new(),
            failed: Some((code, message.into())),
        })
    };
    if !enabled(&settings) {
        return refused(
            "no-assistant",
            "this dataset has not enabled the assistant's explanations",
        );
    }
    let me = call.principal.id();
    // a daily cap that is used up refuses the call before it is made (§3.5)
    let over = |used: u64, cap: Option<u64>| cap.is_some_and(|c| used >= c);
    if over(
        st.asks.tokens_today(&ds.name, None),
        settings.budget.per_dataset_per_day,
    ) || over(
        st.asks.tokens_today(&ds.name, Some(&me)),
        settings.budget.per_principal_per_day,
    ) {
        return refused(
            "budget-exceeded",
            "this dataset's model budget for today is used up",
        );
    }
    let lists = crate::assistant::lists(models, &settings);
    let pairs = lists.get(&Role::Explain).cloned().unwrap_or_default();
    let user = model::prompt(query, &built.plan, &built.notes, &built.asks);
    let deadline = started
        + std::time::Duration::from_secs_f64(
            settings
                .deadline_secs
                .unwrap_or(crate::assistant::DEFAULT_DEADLINE_SECS),
        );
    let extra: Vec<f64> = stop.and_then(|s| s.limit).into_iter().collect();
    let w = model::write(
        models,
        &pairs,
        &user,
        &built.plan,
        &built.notes,
        &extra,
        deadline,
    );
    if !w.steps.is_empty() {
        st.asks.charge(&ds.name, &me, "explain", &w.usage());
    }
    Some(w)
}

/// The body of `POST /api/v1/datasets/{ds}/ai/query-explanations`, with the dataset its path names.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ExplainBody {
    #[serde(default)]
    pub dataset: Option<String>,
    pub query: String,
    pub profile: Option<String>,
    pub plan: Option<Value>,
    pub commit: Option<u64>,
    /// with `profile: "given"`, the error body of the run that stopped, which names
    /// the budget
    pub error: Option<Value>,
    pub describe: Option<bool>,
    pub at: Option<Value>,
    pub branch: Option<String>,
    pub reasoning: Option<bool>,
    pub timeout_seconds: Option<f64>,
}

/// `POST /api/v1/datasets/{ds}/ai/query-explanations` (C18 §6.6.6) on this thread: `on` receives the `plan`,
/// `notes` and `explanation` events, and `usage` when a model was called. An error
/// before the plan is returned. One after it is sent as an `error` event. Returns how
/// deeply the plan nests, the stack depth a caller that keeps an event needs to write
/// and drop it.
pub fn sparql_explain(
    server: &McpServer,
    call: &Call,
    b: ExplainBody,
    on: &mut dyn FnMut(&str, Value),
) -> Result<usize, ToolError> {
    let t = Tools { server, call };
    let started = Instant::now();
    let profile = b.profile.as_deref().unwrap_or("estimate");
    if !matches!(profile, "estimate" | "run" | "given") {
        return Err(ToolError::bad_argument(
            "profile must be estimate, run or given",
        ));
    }
    let given = match (profile, b.plan) {
        ("given", Some(p)) => Some(p),
        ("given", None) => return Err(ToolError::bad_argument("profile given needs a plan")),
        (_, Some(_)) => {
            return Err(ToolError::bad_argument(
                "plan is read only with profile given",
            ));
        }
        (_, None) => None,
    };
    // a given plan is checked before anything else reads it
    if let Some(p) = &given {
        explain::Plan::read(p).map_err(|e| {
            ToolError::bad_argument(format!("plan is not a PlanNode or CursorPlan: {e}"))
        })?;
    }
    let ea = ExplainArgs {
        dataset: b.dataset,
        query: b.query.clone(),
        reasoning: b.reasoning.map(ReasoningArg::Flag),
        at_commit: if profile == "given" { b.commit } else { None },
        at: if profile == "given" { None } else { b.at },
        profile: Some(profile.into()),
        timeout_seconds: b.timeout_seconds,
        ..Default::default()
    };
    let core = t.explain_core(&ea, given, true)?;
    let depth = core.depth;
    // the JSON form of the plan nests twice as deep as the plan, and reading, cloning,
    // writing and dropping it recurse
    sparkles::sparql::depth::with_stack(depth, move || {
        let ds = t.dataset(ea.dataset.as_deref())?;
        let kind = core.out["queryType"]
            .as_str()
            .unwrap_or("SELECT")
            .to_string();
        let (stop, error) = match (&core.stop, &b.error) {
            (Some(s), _) => (Some(s.clone()), core.error.clone()),
            (None, Some(e)) if profile == "given" => {
                (explain::Stop::of_error_body(e), Some(e.clone()))
            }
            _ => (None, core.error.clone()),
        };
        let built = explain::build(
            &core.plan_json,
            &b.query,
            &kind,
            &core.prefixes,
            stop.as_ref(),
            error.is_some(),
        )
        .map_err(ToolError::bad_argument)?;
        let mut plan = core.out;
        plan["profile"] = profile.into();
        plan["executed"] = built.plan.executed.into();
        plan["plan"] = core.plan_json;
        if let Some(s) = &stop {
            plan["stop"] = serde_json::to_value(s).unwrap_or_default();
        }
        if let Some(e) = &error {
            plan["error"] = e.clone();
        }
        if let Some(br) = call.principal.branch.as_deref() {
            plan["branch"] = br.into();
        }
        on("plan", plan);
        on(
            "notes",
            json!({
                "nodes": built.plan.facts_json(),
                "notes": built.notes,
                "shownNotes": explain::SHOWN_NOTES.min(built.notes.len()),
                "hiddenEstimates": built.plan.hidden,
            }),
        );
        let st = &server.state;
        let settings = crate::assistant::settings(st, &ds);
        // the dataset decides whether its queries reach a provider (§3.5), and the request
        // can only turn the role off
        let describe = enabled(&settings) && b.describe.unwrap_or(true) && st.models().is_some();
        let w = if describe {
            explain_with_model(server, call, &ds, &b.query, &built, stop.as_ref(), started)
        } else {
            None
        };
        on(
            "explanation",
            model::explanation(&built.asks, &built.notes, w.as_ref()),
        );
        if let Some(w) = &w {
            on("usage", w.usage());
        }
        Ok(())
    })?;
    Ok(depth)
}

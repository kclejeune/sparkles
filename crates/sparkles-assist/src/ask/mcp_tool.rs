//! `ask` MCP tool execution adapter (C18 / C33, item 488), registered on
//! `sparkles_mcp::AssistHooks::ask`.

use crate::ask::{AskMode, AskOptions, AskPreparation, MAX_CONTEXT, Turn, ask};
use crate::assistant::{self, AskAbout, AskRepairs, Send};
use crate::auth::{Endpoint, Level};
use crate::models::{Pair, Role};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sparkles_mcp::mcp::errors::ToolError;
use sparkles_mcp::mcp::tools::{Tools, bounded, parse, remaining, selector};
use sparkles_mcp::mcp::{Call, McpServer, Outcome};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnArg {
    question: String,
    query: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ClarificationArg {
    Answer {
        #[serde(default, rename = "id")]
        _id: Option<String>,
        value: String,
    },
    Text(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AskToolArgs {
    dataset: Option<String>,
    question: String,
    #[serde(default)]
    context: Vec<TurnArg>,
    clarification: Option<ClarificationArg>,
    at_commit: Option<u64>,
    at: Option<Value>,
    reasoning: Option<bool>,
    #[serde(default)]
    mode: AskMode,
    run: Option<bool>,
    summary: Option<bool>,
    max_rows: Option<u64>,
    #[serde(default)]
    reviewed_only: bool,
    query: Option<String>,
    try_harder: Option<String>,
    explore: Option<bool>,
    shape_check: Option<bool>,
    drafts: Option<usize>,
    type_hints: Option<bool>,
    about: Option<AskAbout>,
    review_policy: Option<String>,
    matching_policy: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    max_tokens: Option<u64>,
    timeout_seconds: Option<f64>,
}

/// Build the internal MCP server the Ask pipeline uses to invoke grounding, checking
/// and query sub-tools. It keeps the caller-visible dataset patterns, resource limits
/// and snapshot pin table while enabling all read-only internal tools regardless of the
/// outer tool profile, capped by the Ask's absolute `deadline`.
fn internal_server(outer: &McpServer, deadline: Instant) -> McpServer {
    let mut cfg = outer.cfg().clone();
    cfg.disabled.clear();
    cfg.profiles.clear();
    cfg.only = None;
    cfg.allow_update = false;
    cfg.allow_service = false;
    cfg.stored_queries = false;
    outer.with_config_shared_pins(cfg).with_deadline(deadline)
}

/// Execute the `ask` MCP tool.
pub fn run_ask_tool(
    server: &McpServer,
    call: &Call,
    args: Map<String, Value>,
) -> Result<Outcome, ToolError> {
    let tools = Tools { server, call };
    let a: AskToolArgs = parse(args)?;
    let question = a.question.trim().to_string();
    if question.is_empty() || question.chars().count() > 2000 {
        return Err(ToolError::bad_argument(
            "question must hold 1 to 2000 characters",
        ));
    }
    if let Some(about) = &a.about {
        about.check().map_err(ToolError::bad_argument)?;
    }
    let written = question.clone();
    let prompt_question = match &a.about {
        Some(about) => about.render(&question),
        None => question,
    };
    if a.context.len() > MAX_CONTEXT {
        return Err(ToolError::bad_argument(format!(
            "context holds at most {MAX_CONTEXT} earlier turns"
        )));
    }
    if a.context.iter().any(|t| {
        t.question.trim().is_empty()
            || t.question.chars().count() > 2000
            || t.query.trim().is_empty()
            || t.query.chars().count() > 65536
    }) {
        return Err(ToolError::bad_argument(
            "each earlier turn must hold a non-empty question (≤ 2000 chars) and query (≤ 65536 chars)",
        ));
    }
    if a.query
        .as_ref()
        .is_some_and(|q| q.trim().is_empty() || q.chars().count() > 65536)
    {
        return Err(ToolError::bad_argument(
            "query must hold 1 to 65536 characters",
        ));
    }
    if a.try_harder
        .as_deref()
        .is_some_and(|id| id.trim().is_empty() || id.chars().count() > 64)
    {
        return Err(ToolError::bad_argument(
            "tryHarder must hold 1 to 64 characters",
        ));
    }
    if a.query.is_some() && a.try_harder.is_some() {
        return Err(ToolError::bad_argument(
            "query and tryHarder cannot be combined",
        ));
    }
    let override_pair = match (&a.provider, &a.model) {
        (Some(p), Some(m)) => Some((p.trim().to_string(), m.trim().to_string())),
        (None, None) => None,
        _ => {
            return Err(ToolError::bad_argument(
                "provider and model must be given together",
            ));
        }
    };
    if override_pair.is_some() && a.try_harder.is_some() {
        return Err(ToolError::bad_argument(
            "provider/model override and tryHarder cannot be combined",
        ));
    }
    let asked_repairs = AskRepairs {
        explore: a.explore,
        shape_check: a.shape_check,
        drafts: a.drafts,
        type_hints: a.type_hints,
    };
    asked_repairs.check("").map_err(ToolError::bad_argument)?;
    // Validate `at` / `atCommit` up front before any model call.
    let _ = selector(a.at_commit, a.at.as_ref())?;
    let at_val = a.at.or_else(|| a.at_commit.map(Value::from));
    let cfg = tools.cfg();
    let max_rows = bounded(
        "maxRows",
        a.max_rows,
        1000.min(cfg.max_rows as u64),
        1,
        cfg.max_rows as u64,
    )? as usize;

    // Resolve the dataset on the requested branch, reading settings from `main`.
    let branch: Option<String> = call
        .principal
        .branch
        .as_deref()
        .filter(|b| *b != sparkles::branch::MAIN)
        .map(str::to_string);
    let main_ds = if branch.is_some() {
        server.main_dataset(&call.principal, a.dataset.as_deref())?
    } else {
        server.dataset(&call.principal, a.dataset.as_deref())?
    };
    // Verify the branch exists and the caller has read access on it.
    let target_ds = tools.dataset(Some(&main_ds.name))?;
    if !call
        .principal
        .can_at(&main_ds.name, Endpoint::Query, Level::Read)
    {
        return Err(ToolError::new(
            "forbidden",
            403,
            format!("the query endpoint of /{} is not allowed", main_ds.name),
        ));
    }

    let st = &server.state;
    let settings = assistant::settings(st, &main_ds);
    if let Err(why) = assistant::ask_status(st, &settings) {
        return Err(ToolError::new("no-assistant", 404, why));
    }
    let Some(models) = st.models() else {
        return Err(ToolError::new(
            "no-assistant",
            404,
            "this server has no model providers",
        ));
    };

    // Validate optional provider/model override against permissions, configured
    // providers, allowedModels and per-provider row egress rules.
    let mut override_active = false;
    let mut override_allows_rows = true;
    let forced_pairs = match override_pair {
        None => Vec::new(),
        Some((provider_name, model_name)) => {
            if !call.principal.server_models(&main_ds.name) {
                return Err(ToolError::new(
                    "server-model-not-allowed",
                    403,
                    "overriding provider and model needs the serverModels permission or admin access on this dataset",
                )
                .hint("call ask without provider and model to use the dataset's configured role lists"));
            }
            let Some(provider) = models.provider(&provider_name) else {
                return Err(ToolError::bad_argument(format!(
                    "the server defines no provider named {provider_name:?}"
                )));
            };
            if model_name.is_empty() || !provider.allows(&model_name) {
                return Err(ToolError::bad_argument(format!(
                    "provider {provider_name:?} does not allow the model {model_name:?}"
                )));
            }
            override_active = true;
            override_allows_rows = settings.send_to(&provider_name) >= Send::Rows;
            let pair = Pair::new(&provider_name, &model_name);
            let mut pairs = vec![(Role::Draft, pair.clone()), (Role::Repair, pair.clone())];
            if override_allows_rows {
                pairs.push((Role::Summarize, pair.clone()));
                pairs.push((Role::Community, pair));
            }
            pairs
        }
    };

    // Per-request token budget: caller may tighten, never raise above dataset cap.
    let dataset_per_request = settings
        .budget
        .per_request
        .unwrap_or(assistant::DEFAULT_TOKENS_PER_REQUEST);
    let max_tokens = match a.max_tokens {
        None => dataset_per_request,
        Some(0) => {
            return Err(ToolError::bad_argument("maxTokens must be at least 1"));
        }
        Some(n) if n > dataset_per_request => {
            return Err(ToolError::bad_argument(format!(
                "maxTokens must be ≤ {dataset_per_request} (this dataset's per-request token budget)"
            )));
        }
        Some(n) => n,
    };

    // Effective deadline: bounded by both the MCP call timeout (defaulting to the
    // advertised 30 s default) and the dataset deadline.
    let ds_deadline = Duration::from_secs_f64(
        settings
            .deadline_secs
            .unwrap_or(assistant::DEFAULT_DEADLINE_SECS),
    );
    let budget_duration = tools.timeout(a.timeout_seconds)?.min(ds_deadline);
    let deadline_at = call.arrived + budget_duration;
    let left = remaining(deadline_at)
        .map_err(|e| tools.ctx(&[], budget_duration.as_secs_f64()).engine(e))?;
    if call.cancel.load(Ordering::Relaxed) {
        return Err(ToolError::new("cancelled", 503, "the ask was cancelled"));
    }

    // Daily token caps checked before any model call (§3.5).
    let me = call.principal.id();
    let over = |used: u64, cap: Option<u64>| cap.is_some_and(|c| used >= c);
    if over(
        st.asks.tokens_today(&main_ds.name, None),
        settings.budget.per_dataset_per_day,
    ) || over(
        st.asks.tokens_today(&main_ds.name, Some(&me)),
        settings.budget.per_principal_per_day,
    ) {
        let reset = (chrono::Utc::now() + chrono::Duration::days(1))
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .map(|t| {
                t.and_utc()
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            });
        let mut err = ToolError::new(
            "budget-exceeded",
            429,
            "this dataset's question budget for today is used up",
        );
        err.budget = Some("tokens");
        if let Some(r) = reset {
            err = err.data(json!({ "resetAt": r }));
        }
        return Err(err);
    }

    let draft_start = match &a.try_harder {
        None => None,
        Some(id) => {
            let Some(r) = st
                .asks
                .recent(id)
                .filter(|r| r.principal == me && r.dataset == main_ds.name)
            else {
                return Err(ToolError::new(
                    "unknown-ask",
                    404,
                    format!("no recent ask {id:?} of yours"),
                ));
            };
            Some(r.draft_pair + 1)
        }
    };

    let mut lists = assistant::lists(&models, &settings);
    if override_active && !override_allows_rows {
        // Do not silently fall back to another configured provider for summarization
        // or global mode when the caller's overridden provider is schema-only.
        lists.remove(&Role::Summarize);
        lists.remove(&Role::Community);
    }
    let report_context = assistant::rows_allowed(
        &settings,
        &lists,
        &forced_pairs,
        &[Role::Draft, Role::Repair],
    );
    if let Some(k) = draft_start
        && k >= lists.get(&Role::Draft).map_or(0, Vec::len)
    {
        return Err(ToolError::new(
            "no-later-pair",
            409,
            "the draft role has no pair after the one that answered",
        ));
    }
    if let Some(id) = &a.try_harder {
        assistant::feedback(st, &main_ds, &me, id, "rejected", None);
    }

    // reviewedOnly hides agent memory graphs from every step (§8.8).
    let ask_principal = if a.reviewed_only {
        let m = crate::assist::memory_settings(st, &main_ds);
        call.principal.clone().hiding_graphs(&m.agent_graphs)
    } else {
        call.principal.clone()
    };

    let rows_allowed = settings.send >= Send::Rows && override_allows_rows;
    let id = uuid::Uuid::new_v4().simple().to_string()[..16].to_string();
    let routing = settings.routing.clone().unwrap_or_default();
    let model_routing = models.config.routing.clone().unwrap_or_default();
    let repairs = settings.repairs.or(asked_repairs);
    let mut opts = AskOptions {
        dataset: main_ds.name.clone(),
        question: prompt_question,
        id: Some(id.clone()),
        pairs: forced_pairs,
        lists: Some(lists),
        draft_start,
        context: a
            .context
            .into_iter()
            .map(|t| Turn {
                question: t.question,
                query: t.query,
            })
            .collect(),
        clarification: a.clarification.map(|c| match c {
            ClarificationArg::Answer { value, .. } | ClarificationArg::Text(value) => value,
        }),
        query: a.query,
        run: a.run.unwrap_or(true),
        summary: rows_allowed && a.summary.unwrap_or(true),
        max_rows,
        rows_for_summary: settings.rows_for_summary(),
        deadline: left,
        deadline_at: Some(deadline_at),
        max_tokens,
        complexity_threshold: routing
            .complexity_threshold
            .or(model_routing.complexity_threshold)
            .unwrap_or(crate::ask::DEFAULT_COMPLEXITY_THRESHOLD),
        example_score: routing
            .example_score
            .or(model_routing.example_score)
            .unwrap_or(crate::ask::DEFAULT_EXAMPLE_SCORE),
        at: at_val,
        branch: branch.clone(),
        reasoning: a.reasoning,
        full_results: false,
        cancel: Some(call.cancel.clone()),
        grant: call.grant.clone(),
        preparation: call.preparation.clone().map(AskPreparation),
        mode: a.mode,
        reviewed_only: a.reviewed_only,
        report_context,
        review_policy: a.review_policy,
        matching_policy: a.matching_policy,
        ..AskOptions::default()
    };
    repairs.apply(&mut opts);

    let start = target_ds.store.snapshot().pin_live_evidence();
    let pinned_to_head = match &opts.at {
        None => true,
        Some(Value::String(s)) => match s.parse::<sparkles::history::At>() {
            Ok(sparkles::history::At::Head) => true,
            Ok(sparkles::history::At::Commit(c)) => c == start.commit,
            _ => false,
        },
        Some(Value::Number(n)) => n.as_u64() == Some(start.commit),
        Some(_) => false,
    };
    let start = pinned_to_head.then_some(start);

    let inner = internal_server(server, deadline_at);
    let mut ground = Value::Null;
    let mut on = |event: &str, data: &Value| {
        if event == "ground" {
            ground = data.clone();
        }
    };
    let out = ask(&inner, &models, &ask_principal, &opts, &mut on);

    // Account tokens, metrics, recent asks and history identically to POST /{ds}/ask.
    let tokens = crate::models::budget_of(&out["usage"]);
    st.asks.add_tokens(&main_ds.name, &me, tokens);
    st.asks.record(
        &id,
        assistant::recent_of(&main_ds.name, &me, &out),
        &out["usage"],
    );
    let read = start.filter(|s| {
        let now = target_ds.store.snapshot().pin_live_evidence();
        now.commit == s.commit
            && now.managed_generation() == s.managed_generation()
            && now.evidence_visibility_key() == s.evidence_visibility_key()
            && out["result"]["commit"]
                .as_u64()
                .is_none_or(|c| c == s.commit)
    });
    let access = assistant::ask_access(
        read.as_ref(),
        &ask_principal,
        &main_ds.name,
        branch.as_deref(),
        &me,
        opts.review_policy.is_some(),
    );
    let rec = assistant::record_of(&id, &me, &out).with_answer(
        &id,
        &written,
        a.about,
        assistant::stored_answer(&out, &ground),
        access,
    );
    assistant::remember(st, &main_ds, rec);

    if out["outcome"] == "error" {
        let raw_code = out["error"]["code"].as_str().unwrap_or("internal");
        let code = if raw_code == "provider-unavailable" && call.cancel.load(Ordering::Relaxed) {
            "cancelled"
        } else if raw_code == "provider-unavailable" && Instant::now() >= deadline_at {
            "timeout"
        } else {
            raw_code
        };
        let message = out["error"]["message"]
            .as_str()
            .unwrap_or("the ask failed")
            .to_string();
        let status = crate::ask::http::status_of(code).as_u16();
        let mut err = ToolError::new(code, status, message);
        if code == "budget-exceeded" {
            err.budget = Some("tokens");
        }
        if !out["usage"].is_null() {
            err = err.data(json!({ "usage": out["usage"] }));
        }
        return Err(err);
    }

    Ok(Outcome::Structured(out))
}

//! The stricter per-agent policies of C18 §8.8 and C33:
//! - With `conversationFacts: "review"` in the agent's entry of `memory.json`, an
//!   `assert_facts` call of that agent on `main` runs on its branch
//!   `proposals.{agent}.inbox` instead, which is created when needed.
//! - With `sparqlUpdates: "review"`, a `sparql_update` call (SPARQL Update or RDF Patch)
//!   of that agent on `main` runs on its branch `proposals.{agent}.updates` instead,
//!   leaving `main` unchanged until a person merges the branch (C33 approval queue).

use crate::auth::Principal;
use crate::mcp::errors::ToolError;
use crate::mcp::tools::Tools;
use crate::mcp::{Call, McpServer, Outcome};
use serde_json::{Map, Value, json};
use sparkles::branch::MAIN;

/// A redirected tool call together with the metadata attached to its structured result.
pub(crate) struct Redirect {
    pub call: Call,
    pub notice: String,
    pub review_required: bool,
    pub review_branch: Option<String>,
}

/// The agent of `memory.json` whose policy matches `pred` and that `p` is: its user name
/// or one of its roles.
fn matched_agent(
    p: &Principal,
    settings: &crate::assist::MemorySettings,
    pred: impl Fn(&crate::assist::AgentPolicy) -> bool,
) -> Option<String> {
    let c = p.caller();
    std::iter::once(c.user.clone())
        .flatten()
        .chain(c.roles.iter().cloned())
        .find(|n| settings.agents.get(n).is_some_and(&pred))
}

/// The branch of an agent's held conversation facts.
pub(crate) fn inbox_branch(agent: &str) -> String {
    format!("proposals.{agent}.inbox")
}

/// The branch of an agent's held `sparql_update` writes (C33 approval queue).
pub(crate) fn update_branch(agent: &str) -> String {
    format!("proposals.{agent}.updates")
}

fn call_on_branch(call: &Call, branch: Option<&str>) -> Call {
    Call {
        arrived: call.arrived,
        cancel: call.cancel.clone(),
        request_id: call.request_id.clone(),
        principal: call.principal.clone().on_branch(branch),
        headers: call.headers.clone(),
        held: call.held.clone(),
        grant: call.grant.clone(),
        preparation: call.preparation.clone(),
        stored_writes: call.stored_writes,
    }
}

fn ensure_branch(
    server: &McpServer,
    call: &Call,
    ds: &std::sync::Arc<crate::state::Dataset>,
    branch: &str,
    note: String,
) -> Result<(), ToolError> {
    if server.state.branch_dataset(ds, branch).is_ok() {
        return Ok(());
    }
    let t = Tools { server, call };
    let mut a = Map::new();
    a.insert("dataset".into(), ds.name.clone().into());
    a.insert("name".into(), branch.to_string().into());
    a.insert("note".into(), note.into());
    match t.create_branch(a) {
        Ok(_) => Ok(()),
        // created meanwhile by another call
        Err(e) if server.state.branch_dataset(ds, branch).is_ok() => {
            tracing::debug!(target: "sparkles::mcp::memory::policy", "{branch}: {}", e.message);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// For `assert_facts` on `main` by an agent under the `review` policy: the call on its
/// inbox branch, created when needed, and the notice for its result.
pub(crate) fn redirect(
    server: &McpServer,
    args: &Map<String, Value>,
    call: &Call,
) -> Result<Option<Redirect>, ToolError> {
    use crate::assist::ConversationFacts;
    if call.principal.branch.as_deref().is_some_and(|b| b != MAIN) {
        return Ok(None);
    }
    let name = args.get("dataset").and_then(Value::as_str);
    let Ok(ds) = server.dataset(&call.principal, name) else {
        // the tool reports the unknown dataset itself
        return Ok(None);
    };
    let settings = crate::assist::memory_settings(&server.state, &ds);
    let Some(agent) = matched_agent(&call.principal, &settings, |a| {
        a.conversation_facts == ConversationFacts::Review
    }) else {
        return Ok(None);
    };
    let branch = inbox_branch(&agent);
    if !sparkles::branch::valid_name(&branch) {
        return Ok(None);
    }
    ensure_branch(
        server,
        call,
        &ds,
        &branch,
        format!("Conversation facts of {agent} held for review"),
    )?;
    let notice = format!(
        "conversationFacts is review for {agent}: the facts were written to branch {branch}, not main, for a person to review. Pass branch \"{branch}\" to recall to read them."
    );
    Ok(Some(Redirect {
        call: call_on_branch(call, Some(&branch)),
        notice,
        review_required: false,
        review_branch: None,
    }))
}

/// For `sparql_update` on `main` by an agent under `sparqlUpdates: "review"`: the call on
/// its review branch `proposals.{agent}.updates`, leaving `main` unchanged until a person
/// accepts and merges it (C33 approval queue). A `dryRun` never creates a branch.
pub(crate) fn redirect_update(
    server: &McpServer,
    args: &Map<String, Value>,
    call: &Call,
) -> Result<Option<Redirect>, ToolError> {
    use crate::assist::ConversationFacts;
    if call.principal.branch.as_deref().is_some_and(|b| b != MAIN) {
        return Ok(None);
    }
    let name = args.get("dataset").and_then(Value::as_str);
    let Ok(ds) = server.dataset(&call.principal, name) else {
        // the tool reports the unknown dataset itself
        return Ok(None);
    };
    let settings = crate::assist::memory_settings(&server.state, &ds);
    let Some(agent) = matched_agent(&call.principal, &settings, |a| {
        a.sparql_updates == ConversationFacts::Review
    }) else {
        return Ok(None);
    };
    let branch = update_branch(&agent);
    if !sparkles::branch::valid_name(&branch) {
        return Err(ToolError::new(
            "invalid-branch",
            400,
            format!(
                "sparqlUpdates is review for {agent}, but its review branch name '{branch}' is invalid; nothing was written to main"
            ),
        ));
    }
    let dry_run = args.get("dryRun") == Some(&Value::Bool(true));
    let (target_call, notice) = if dry_run {
        let existing = server.state.branch_dataset(&ds, &branch).is_ok();
        let notice = format!(
            "sparqlUpdates is review for {agent}: committing this update will write to review branch {branch}, not main, until a person accepts and merges it."
        );
        (
            call_on_branch(call, existing.then_some(branch.as_str())),
            notice,
        )
    } else {
        ensure_branch(
            server,
            call,
            &ds,
            &branch,
            format!("SPARQL updates of {agent} held for review"),
        )?;
        let notice = format!(
            "sparqlUpdates is review for {agent}: the update was written to review branch {branch}, not main, and awaits review and merge."
        );
        (call_on_branch(call, Some(&branch)), notice)
    };
    Ok(Some(Redirect {
        call: target_call,
        notice,
        review_required: true,
        review_branch: Some(branch),
    }))
}

/// Attach redirect notice and approval-queue metadata to a redirected tool's result.
pub(crate) fn apply_redirect(
    out: Result<Outcome, ToolError>,
    redirect: &Redirect,
) -> Result<Outcome, ToolError> {
    match out {
        Ok(Outcome::Structured(Value::Object(mut m))) => {
            m.insert("notice".into(), json!(redirect.notice));
            if redirect.review_required {
                m.insert("reviewRequired".into(), json!(true));
            }
            if let Some(b) = &redirect.review_branch {
                m.insert("reviewBranch".into(), json!(b));
            }
            Ok(Outcome::Structured(Value::Object(m)))
        }
        other => other,
    }
}

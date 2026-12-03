//! The stricter per-agent policies of C18 §8.8 and C33:
//! - With `conversationFacts: "review"` in the agent's entry of `memory.json`, an
//!   `assert_facts` call of that agent on `main` runs on its review branch
//!   (`proposals.{agent}.inbox`, or `proposals.{role}.{principal}.inbox` for a role-matched
//!   policy), created when needed and bound by `Scratch.review_queue`.
//! - With `sparqlUpdates: "review"`, a `sparql_update` call (SPARQL Update or RDF Patch)
//!   of that agent on `main` runs on its review branch (`proposals.{agent}.updates`, or
//!   `proposals.{role}.{principal}.updates` for a role-matched policy), leaving `main`
//!   unchanged until another reviewer accepts and merges it (C33 approval queue).

use crate::assist::{ConversationFacts, matched_agent_policy, try_memory_settings};
use crate::auth::Principal;
use crate::mcp::errors::ToolError;
use crate::mcp::tools::Tools;
use crate::mcp::{Call, McpServer, Outcome};
use crate::state::Dataset;
use serde_json::{Map, Value, json};
use sparkles::branch::{MAIN, ReviewQueue};
use std::sync::Arc;

/// A verified policy-bound approval-queue branch identity carried from verification into
/// branch resolution and `before_publish` enforcement (r2 P2.1).
#[derive(Clone)]
pub(crate) struct QueueBinding {
    pub main: Arc<Dataset>,
    pub branch: String,
    pub id: uuid::Uuid,
    pub creator: String,
    pub queue: ReviewQueue,
}

impl QueueBinding {
    /// Publish hook verifying that `self.id` still exists under `self.branch` with the
    /// exact creator and `ReviewQueue` scratch binding right before publication or dry-run.
    pub(crate) fn publish_hook(&self) -> sparkles::guard::PublishHook {
        let main = self.main.clone();
        let branch = self.branch.clone();
        let id = self.id;
        let creator = self.creator.clone();
        let queue = self.queue.clone();
        sparkles::guard::PublishHook::branch_metadata(move || {
            let Some((live_name, live_scratch)) = main.store.branch_name_and_scratch_by_id(id)?
            else {
                return Err(sparkles::Error::PreconditionFailed(format!(
                    "review branch {branch} no longer exists under its verified identity"
                )));
            };
            if live_name != branch {
                return Err(sparkles::Error::PreconditionFailed(format!(
                    "review branch {branch} was renamed before execution"
                )));
            }
            let valid = live_scratch
                .as_ref()
                .is_some_and(|s| s.creator == creator && s.review_queue.as_ref() == Some(&queue));
            if !valid {
                return Err(sparkles::Error::PreconditionFailed(format!(
                    "review branch {branch} no longer belongs to this {} review queue",
                    queue.kind
                )));
            }
            Ok(())
        })
    }
}

/// Outcome of [`ensure_queue_branch`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct QueueBranch {
    pub id: uuid::Uuid,
    pub created: bool,
}

/// A redirected tool call together with the metadata attached to its structured result.
pub(crate) struct Redirect {
    pub call: Call,
    pub binding: QueueBinding,
    pub notice: String,
    pub review_required: bool,
    pub review_branch: Option<String>,
}

/// A resolved `sparql_update` approval-queue plan (read-only: creates no branch).
pub(crate) struct UpdateQueuePlan {
    pub branch: String,
    pub queue: ReviewQueue,
    pub note: String,
    pub notice_dry_run: String,
    pub notice_commit: String,
}

fn principal_hash_hex(id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(id.as_bytes());
    format!(
        "{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5]
    )
}

/// A deterministic, branch-safe slug for `principal` when a role-based policy isolates
/// each matching principal onto its own queue branch under `proposals.{role}.*`.
fn principal_slug(p: &Principal) -> String {
    let raw = p.caller().user.clone().unwrap_or_else(|| p.id());
    let slug: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = slug.trim_matches(|c| !matches!(c, 'A'..='Z' | 'a'..='z' | '0'..='9'));
    if trimmed.is_empty() || !trimmed.bytes().any(|b| b.is_ascii_alphabetic()) {
        String::new()
    } else {
        trimmed.to_string()
    }
}

/// Compute the queue branch name for `(agent, by_role, suffix)` (staying within the
/// 64-byte branch name limit and matching `proposals.{agent}.*` grants). Role-matched
/// queues always carry the full 12-hex-digit SHA-256 suffix derived from `Principal::id()`
/// so principals with colliding normalized labels or shared labels across auth kinds never
/// contend for one branch. For longer role names (up to 39 bytes), the trailing kind tag
/// compacts to a single letter (`u` for `updates`, `i` for `inbox`) rather than shortening
/// the 12-hex principal hash.
pub(crate) fn queue_branch_name(p: &Principal, agent: &str, by_role: bool, suffix: &str) -> String {
    if !by_role {
        return format!("proposals.{agent}.{suffix}");
    }
    let slug = principal_slug(p);
    let hash = principal_hash_hex(&p.id());
    let fixed_len = "proposals.".len() + agent.len() + 1 + 1 + hash.len() + 1 + suffix.len();
    if !slug.is_empty() && fixed_len < 64 {
        let keep = (64 - fixed_len).min(slug.len());
        let short = slug[..keep].trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
        if !short.is_empty() {
            let candidate = format!("proposals.{agent}.{short}-{hash}.{suffix}");
            if candidate.len() <= 64 && sparkles::branch::valid_name(&candidate) {
                return candidate;
            }
        }
    }
    let compact_p = format!("proposals.{agent}.p{hash}.{suffix}");
    if compact_p.len() <= 64 && sparkles::branch::valid_name(&compact_p) {
        return compact_p;
    }
    let compact = format!("proposals.{agent}.{hash}.{suffix}");
    if compact.len() <= 64 && sparkles::branch::valid_name(&compact) {
        return compact;
    }
    let short_suffix = match suffix {
        "updates" => "u",
        "inbox" => "i",
        other => &other[..other.len().min(1)],
    };
    let short_tag = format!("proposals.{agent}.{hash}.{short_suffix}");
    if short_tag.len() <= 64 && sparkles::branch::valid_name(&short_tag) {
        return short_tag;
    }
    // Never truncate the 12-hex principal hash; callers reject names that fail `valid_name`.
    compact
}

/// The branch of an agent's held conversation facts (user-matched default name).
#[allow(dead_code)]
pub(crate) fn inbox_branch(agent: &str) -> String {
    format!("proposals.{agent}.inbox")
}

/// The branch of an agent's held `sparql_update` writes (user-matched default name).
#[allow(dead_code)]
pub(crate) fn update_branch(agent: &str) -> String {
    format!("proposals.{agent}.updates")
}

pub(crate) fn call_on_branch(call: &Call, branch: Option<&str>) -> Call {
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

/// Verify that an existing branch at `branch` genuinely belongs to this review queue
/// (same dataset `main` base, scratch mark owned by `p`, matching `ReviewQueue` binding)
/// and return its verified UUID.
pub(crate) fn verify_queue_branch(
    ds: &Dataset,
    branch: &str,
    p: &Principal,
    expected: &ReviewQueue,
) -> Result<uuid::Uuid, ToolError> {
    let info = ds.store.branch_info(branch).map_err(|e| {
        ToolError::new(
            e.code(),
            409,
            format!("cannot inspect review branch {branch}: {e}"),
        )
    })?;
    let from_main = info
        .from
        .as_ref()
        .is_some_and(|f| f.branch_id == ds.store.dataset_id());
    let matches_scratch = info
        .scratch
        .as_ref()
        .is_some_and(|s| s.creator == p.id() && s.review_queue.as_ref() == Some(expected));
    if !from_main || !matches_scratch {
        return Err(ToolError::new(
            "branch-exists",
            409,
            format!(
                "review branch {branch} is already occupied by a branch that does not belong to this {} review queue for {}; nothing was written",
                expected.kind, expected.agent
            ),
        ));
    }
    Ok(info.id)
}

/// Ensure the policy-bound queue branch exists and matches `expected`. Returns its
/// verified UUID and whether this call created it.
pub(crate) fn ensure_queue_branch(
    server: &McpServer,
    call: &Call,
    ds: &Arc<Dataset>,
    branch: &str,
    note: String,
    expected: &ReviewQueue,
) -> Result<QueueBranch, ToolError> {
    if ds.store.branch_info(branch).is_ok() {
        let id = verify_queue_branch(ds, branch, &call.principal, expected)?;
        return Ok(QueueBranch { id, created: false });
    }
    let t = Tools { server, call };
    let mut a = Map::new();
    a.insert("dataset".into(), ds.name.clone().into());
    a.insert("name".into(), branch.to_string().into());
    a.insert("note".into(), note.into());
    match t.create_branch_with_queue(a, Some(expected.clone())) {
        Ok((_, id)) => Ok(QueueBranch { id, created: true }),
        // created meanwhile by another call: verify its identity before reusing it
        Err(e) if ds.store.branch_info(branch).is_ok() => {
            tracing::debug!(target: "sparkles::mcp::memory::policy", "{branch}: {}", e.message);
            let id = verify_queue_branch(ds, branch, &call.principal, expected)?;
            Ok(QueueBranch { id, created: false })
        }
        Err(e) => Err(e),
    }
}

/// For `assert_facts` on `main` by an agent under the `review` policy: the call on its
/// verified inbox branch, created when needed, and the notice for its result.
pub(crate) fn redirect(
    server: &McpServer,
    args: &Map<String, Value>,
    call: &Call,
) -> Result<Option<Redirect>, ToolError> {
    if call.principal.branch.as_deref().is_some_and(|b| b != MAIN) {
        return Ok(None);
    }
    let name = args.get("dataset").and_then(Value::as_str);
    let Ok(ds) = server.dataset(&call.principal, name) else {
        // the tool reports the unknown dataset itself
        return Ok(None);
    };
    let settings = try_memory_settings(&server.state, &ds).map_err(|msg| {
        ToolError::new(
            "invalid-settings",
            500,
            format!("cannot enforce memory review policy: {msg}"),
        )
    })?;
    let Some((agent, by_role)) = matched_agent_policy(&call.principal, &settings, |a| {
        a.conversation_facts == ConversationFacts::Review
    }) else {
        return Ok(None);
    };
    let branch = queue_branch_name(&call.principal, &agent, by_role, "inbox");
    if !sparkles::branch::valid_name(&branch) {
        return Err(ToolError::new(
            "invalid-branch",
            400,
            format!(
                "conversationFacts is review for {agent}, but its review branch name '{branch}' is invalid; nothing was written to main"
            ),
        ));
    }
    let queue = ReviewQueue {
        kind: "conversationFacts".into(),
        agent: agent.clone(),
        target: MAIN.into(),
    };
    let qb = ensure_queue_branch(
        server,
        call,
        &ds,
        &branch,
        format!("Conversation facts of {agent} held for review"),
        &queue,
    )?;
    let binding = QueueBinding {
        main: ds,
        branch: branch.clone(),
        id: qb.id,
        creator: call.principal.id(),
        queue,
    };
    let notice = format!(
        "conversationFacts is review for {agent}: the facts were written to branch {branch}, not main, for a person to review. Pass branch \"{branch}\" to recall to read them."
    );
    Ok(Some(Redirect {
        call: call_on_branch(call, Some(&branch)),
        binding,
        notice,
        review_required: false,
        review_branch: None,
    }))
}

/// Resolve whether `sparql_update` on `ds` (when called on `main`) is redirected to an
/// approval queue, without creating any branch or touching the inbox (C33).
pub(crate) fn plan_update_redirect(
    server: &McpServer,
    ds: &Arc<Dataset>,
    call: &Call,
) -> Result<Option<UpdateQueuePlan>, ToolError> {
    if call.principal.branch.as_deref().is_some_and(|b| b != MAIN) {
        return Ok(None);
    }
    let settings = try_memory_settings(&server.state, ds).map_err(|msg| {
        ToolError::new(
            "invalid-settings",
            500,
            format!("cannot enforce sparqlUpdates review policy: {msg}"),
        )
    })?;
    let Some((agent, by_role)) = matched_agent_policy(&call.principal, &settings, |a| {
        a.sparql_updates == ConversationFacts::Review
    }) else {
        return Ok(None);
    };
    let branch = queue_branch_name(&call.principal, &agent, by_role, "updates");
    if !sparkles::branch::valid_name(&branch) {
        return Err(ToolError::new(
            "invalid-branch",
            400,
            format!(
                "sparqlUpdates is review for {agent}, but its review branch name '{branch}' is invalid; nothing was written to main"
            ),
        ));
    }
    let queue = ReviewQueue {
        kind: "sparqlUpdates".into(),
        agent: agent.clone(),
        target: MAIN.into(),
    };
    Ok(Some(UpdateQueuePlan {
        notice_dry_run: format!(
            "sparqlUpdates is review for {agent}: committing this update will write to review branch {branch}, not main, until another reviewer accepts and merges it."
        ),
        notice_commit: format!(
            "sparqlUpdates is review for {agent}: the update was written to review branch {branch}, not main, and awaits review and merge by another reviewer."
        ),
        note: format!("SPARQL updates of {agent} held for review"),
        branch,
        queue,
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

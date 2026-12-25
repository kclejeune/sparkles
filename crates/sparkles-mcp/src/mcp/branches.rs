//! Branches over MCP (spec C17 Phase 1c): the `branch` argument of the dataset tools,
//! the tools `list_branches`, `create_branch`, `merge_branch` and `delete_branch`, the
//! scratch-branch rules of C17 §5.7 and the expiry of idle scratch branches.
//!
//! A call with `branch` runs as its caller on that branch: the principal is checked on
//! `dataset@branch`, as the HTTP routes check a request that chose a branch, so a grant
//! limited to some branches covers only those, and graph grants and protections apply
//! on the branch as they do on `main`. The branch tools wrap the store's branch API,
//! which the HTTP routes of F09 use too, with the access checks of F09 §6.1 and the
//! relaxation C17 §5.7 makes for scratch branches.
//!
//! Every branch `create_branch` makes is a scratch branch: its entry in the branch table
//! records that and the principal that created it. A principal whose grants cover only
//! some graphs may create one when it may write some graph on the new branch, and may
//! merge or delete only the scratch branches it created. Its merge writes through its
//! own graph view of the target, so a branch that changes any graph it may not write
//! there is refused with `forbidden`, whoever made that change.

use super::errors::ToolError;
use super::render::Prefixes;
use super::schemas::{
    SchemaExt, ToolDef, any_arr, any_val, arr, at_sel, input_obj, int, int_range, obj, obj_req, s,
};
use super::tools::{Tools, dataset_prefixes, parse, selector};
use super::{Call, McpConfig, McpServer, Outcome};
use crate::auth::{Endpoint, Level, Principal, on_branch};
use crate::state::{AppState, Dataset};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sparkles::branch::{
    BranchInfo, BranchOptions, DeleteOptions, MAIN, MergeOptions, MergeOutcome, Scratch,
};
use sparkles::error::Error;
use sparkles::history::At;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The tools that write: offered only with `--mcp-allow-update` (`--allow-update` over
/// stdio), never on a read-only server, and listed only for a caller who may write to
/// some dataset.
pub const WRITE_TOOLS: [&str; 25] = [
    "put_view",
    "rebuild_view",
    "delete_view",
    "submit_job",
    "cancel_job",
    "put_recurring_job",
    "pause_recurring_job",
    "delete_recurring_job",
    "set_query_reasoning",
    "set_gate",
    "propose_claims",
    "review_claims",
    "withdraw_claims",
    "catalog_load",
    "catalog_reload",
    "catalog_install_bundle",
    "catalog_mint_iri",
    "sparql_update",
    "assert_facts",
    "register_source",
    "ingest_episode",
    "create_branch",
    "handoff_branch",
    "merge_branch",
    "delete_branch",
];

/// Whether a call of tool `name` with `args` writes: a write tool, `ontology_axioms`
/// with axioms to add or remove, or `ontology_classify` with a `target` graph.
/// Admission charges and scope challenges follow it.
pub fn call_writes(name: &str, args: Option<&serde_json::Value>) -> bool {
    WRITE_TOOLS.contains(&name)
        || (name == "ontology_axioms"
            && ["add", "remove"].iter().any(|k| {
                args.and_then(|a| a.get(*k))
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|v| !v.is_empty())
            }))
        || (name == "ontology_classify"
            && args
                .and_then(|a| a.get("target"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty()))
}

/// The tools listed after `sparql_update`, in `tools/list` order.
pub(super) const TOOLS_AFTER_UPDATE: [&str; 8] = [
    "assert_facts",
    "register_source",
    "ingest_episode",
    "list_branches",
    "create_branch",
    "handoff_branch",
    "merge_branch",
    "delete_branch",
];

/// The branch tools, which name branches themselves and take no `branch`.
const BRANCH_TOOLS: [&str; 5] = [
    "list_branches",
    "create_branch",
    "handoff_branch",
    "merge_branch",
    "delete_branch",
];

/// Most principals a single scratch branch may be handed off to (C33).
pub const MAX_HANDOFF_RECIPIENTS: usize = sparkles::branch::MAX_HANDOFF_RECIPIENTS;

/// Validate and canonicalize a scratch-branch handoff recipient list.
pub fn validate_handoff_recipients(raw: &[String]) -> Result<Vec<String>, String> {
    sparkles::branch::Scratch::validate_shared_with(raw)
}

/// Write tools that a retry with the same arguments does not repeat.
pub(super) const IDEMPOTENT: [&str; 2] = ["assert_facts", "register_source"];

fn branch_schema() -> Value {
    json!({"type":"string","pattern":"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$","description":"Work on this branch of the dataset instead of main (see list_branches). Your grants apply on the branch as they do on main."})
}

/// `def` with the `branch` argument when it reads or writes a dataset: when it takes
/// `dataset` and is not a branch tool.
pub(super) fn with_branch_argument(mut def: ToolDef) -> ToolDef {
    if super::services::NAMES.contains(&def.name)
        || BRANCH_TOOLS.contains(&def.name)
        || super::catalog::READ.contains(&def.name)
        || super::catalog::WRITE.contains(&def.name)
    {
        return def;
    }
    if let Some(props) = def
        .input
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        && props.contains_key("dataset")
    {
        props.insert("branch".into(), branch_schema());
    }
    def
}

/// The `branch` property of a stored query's tool.
pub(super) fn stored_branch_property(props: &mut Map<String, Value>) {
    props.insert("branch".into(), branch_schema());
}

/// The call on the branch that `args` names, with `branch` taken out of `args`, or
/// `None` for `main` and for tools without the argument (whose argument parsing then
/// refuses it as unknown).
pub(super) fn branch_call(
    server: &McpServer,
    name: &str,
    args: &mut Map<String, Value>,
    call: &Call,
) -> Result<Option<Call>, ToolError> {
    if super::services::NAMES.contains(&name)
        || BRANCH_TOOLS.contains(&name)
        || !args.contains_key("branch")
    {
        return Ok(None);
    }
    let takes = match server.tools().iter().find(|t| t.name == name) {
        Some(t) => t.input["properties"].get("branch").is_some(),
        // a stored query's tool (`<dataset>__<query>`), unless `branch` is a parameter
        None => server
            .stored_tool(&call.principal, name)
            .is_some_and(|t| !t.stored.definition.parameters.contains_key("branch")),
    };
    if !takes {
        return Ok(None);
    }
    let b = match args.remove("branch") {
        Some(Value::String(s)) => s.trim().to_string(),
        _ => return Err(ToolError::bad_argument("branch must be a branch name")),
    };
    if b == MAIN {
        return Ok(None);
    }
    if !sparkles::branch::valid_name(&b) {
        return Err(ToolError::new(
            "invalid-branch",
            400,
            format!("invalid branch name '{b}'"),
        ));
    }
    Ok(Some(Call {
        arrived: call.arrived,
        cancel: call.cancel.clone(),
        request_id: call.request_id.clone(),
        principal: call.principal.clone().on_branch(Some(&b)),
        headers: call.headers.clone(),
        held: call.held.clone(),
        grant: call.grant.clone(),

        preparation: call.preparation.clone(),
        stored_writes: call.stored_writes,
    }))
}

/// A structured result of a call on a branch other than `main` names the branch.
pub(super) fn name_branch(
    out: Result<Outcome, ToolError>,
    call: &Call,
) -> Result<Outcome, ToolError> {
    match (out, call.principal.branch.as_deref()) {
        (Ok(Outcome::Structured(Value::Object(mut m))), Some(b))
            if b != MAIN && m.contains_key("dataset") && !m.contains_key("branch") =>
        {
            m.insert("branch".into(), b.into());
            Ok(Outcome::Structured(Value::Object(m)))
        }
        (out, _) => out,
    }
}

fn no_such_branch(name: &str) -> ToolError {
    ToolError::new("no-such-branch", 404, format!("no such branch: {name}"))
        .hint("list_branches lists the branches you may see")
}

fn forbidden(msg: impl Into<String>) -> ToolError {
    ToolError::new("forbidden", 403, msg)
}

/// A store error of the branch API as a tool error.
fn store_error(e: Error, request_id: &str) -> ToolError {
    match e {
        Error::Branch(b) => ToolError::new(b.code, b.status(), b.message.clone()),
        Error::NotPermitted(m) => forbidden(m),
        Error::PreconditionFailed(m) => ToolError::new("precondition-failed", 412, m),
        Error::BudgetExceeded(b) => ToolError::new("budget-exceeded", 413, b.to_string()),
        Error::Timeout => ToolError::new("timeout", 408, "the call exceeded its timeout"),
        Error::StorageFull(m) => ToolError::new("storage-full", 507, m),
        Error::Rejected(r) => ToolError::new("validation-failed", 422, r.to_string()),
        Error::GateFailed(v) => ToolError::new("gate-failed", 422, format!("merge gate failed: {v}"))
            .hint("nothing was merged: fix the source branch so that the required gate suites pass, or ask an administrator to override the gate through the HTTP API"),
        Error::GateMissing(m) => ToolError::new("gate-missing", 503, m),
        e => {
            tracing::error!(target: "sparkles::mcp::branches", request_id, "MCP branch tool failed: {e}");
            ToolError::internal(request_id)
        }
    }
}

impl McpServer {
    /// The datasets `p` may read on some branch, in name order.
    pub(super) fn visible_any_branch(&self, p: &Principal) -> Vec<Arc<Dataset>> {
        let unbranched = p.clone().on_branch(None);
        self.tool_datasets()
            .values()
            .filter(|ds| {
                let patterns = &self.shared.cfg.datasets;
                (patterns.is_empty() || patterns.iter().any(|x| crate::auth::glob(x, &ds.name)))
                    && unbranched.level_any_branch(&ds.name).is_some()
            })
            .cloned()
            .collect()
    }

    /// The dataset object (its `main`) a branch tool names: one `p` may read on some
    /// branch.
    pub fn main_dataset(
        &self,
        p: &Principal,
        name: Option<&str>,
    ) -> Result<Arc<Dataset>, ToolError> {
        let all = self.visible_any_branch(p);
        match name {
            None if all.len() == 1 => Ok(all[0].clone()),
            None => Err(ToolError::new(
                "unknown-dataset",
                404,
                "dataset is required: this server has several datasets",
            )),
            Some(n) => all.iter().find(|d| d.name == n).cloned().ok_or_else(|| {
                ToolError::new("unknown-dataset", 404, format!("no dataset '{n}'"))
                    .hint("list_datasets lists the datasets")
            }),
        }
    }

    /// The dataset a call names, on the branch its principal works on (`main` when
    /// none): a branch the caller may not read answers as one that does not exist.
    pub(super) fn dataset_on_branch(
        &self,
        p: &Principal,
        name: Option<&str>,
    ) -> Result<Arc<Dataset>, ToolError> {
        let ds = match p.branch.as_deref().filter(|b| *b != MAIN) {
            None => self.dataset(p, name)?,
            Some(b) => {
                let main = self.main_dataset(p, name)?;
                if p.level(&main.name).is_none() {
                    return Err(no_such_branch(b));
                }
                self.state
                    .branch_dataset(&main, b)
                    .map_err(|e| store_error(e, "branch"))?
            }
        };
        if let Some(cell) = &self.serving {
            // a later resolution in the same call leaves the first one in place
            let _ = cell.set(crate::http::branches::ServingSource::of(&ds));
        }
        Ok(ds)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    dataset: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    dataset: Option<String>,
    name: String,
    from: Option<String>,
    at: Option<Value>,
    note: Option<String>,
    keep: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Expect {
    #[serde(rename = "sourceId")]
    source_id: Option<uuid::Uuid>,
    #[serde(rename = "targetId")]
    target_id: Option<uuid::Uuid>,
    source: Option<u64>,
    target: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct MergeArgs {
    dataset: Option<String>,
    source: String,
    target: Option<String>,
    dry_run: Option<bool>,
    message: Option<String>,
    squash: Option<bool>,
    expect: Option<Expect>,
    gate_override: Option<Value>,
    changes: Option<usize>,
    timeout_seconds: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteArgs {
    dataset: Option<String>,
    name: String,
    force: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HandoffArgs {
    dataset: Option<String>,
    name: String,
    to: Vec<String>,
    note: Option<String>,
    keep: Option<bool>,
}

/// Preflight only. The tool still checks the live branch under the mutation lock.
/// Look up branch metadata only after checking the full grants on that branch.
#[cfg(feature = "auth")]
pub(super) fn admin_scope_check(
    server: &McpServer,
    p: &Principal,
    full: &Principal,
    tool: &str,
    args: &Value,
) -> Option<impl FnOnce(Instant) -> sparkles::Result<Option<String>> + Send + 'static> {
    let (dataset, name) = match tool {
        "delete_branch" => {
            let a: DeleteArgs = serde_json::from_value(args.clone()).ok()?;
            (a.dataset, a.name)
        }
        "handoff_branch" => {
            let a: HandoffArgs = serde_json::from_value(args.clone()).ok()?;
            validate_handoff_recipients(&a.to).ok()?;
            (a.dataset, a.name)
        }
        _ => return None,
    };
    let name = name.trim();
    if !server.offers(tool) || name == MAIN || !sparkles::branch::valid_name(name) {
        return None;
    }
    // A scoped caller may see a single dataset and omit its name.
    let ds = server
        .main_dataset(p, dataset.as_deref())
        .or_else(|_| server.main_dataset(full, dataset.as_deref()))
        .ok()?;
    let q = on_branch(&ds.name, name);
    if full.level(&q) != Some(Level::Admin)
        || p.level(&q) == Some(Level::Admin)
        || !full.can_at(&q, Endpoint::Branches, Level::Write)
    {
        return None;
    }
    let name = name.to_owned();
    let deleting = tool == "delete_branch";
    let restricted = full.restricted(&q);
    let caller = full.id();
    Some(move |deadline| {
        let options = sparkles::guard::WriteOptions {
            deadline: Some(deadline),
            ..Default::default()
        };
        // A handoff only needs the scratch mark. Returning false for every
        // entry inspects the table without opening stores or reading heads.
        if !deleting || restricted {
            let mut eligible = false;
            ds.store
                .branches_matching_until(&options, |branch, scratch| {
                    if branch == name
                        && let Some(mark) = scratch
                    {
                        eligible = if deleting {
                            mark.allows_participant(&caller)
                        } else {
                            mark.creator != caller
                        };
                    }
                    false
                })?;
            if !eligible {
                return Ok(None);
            }
        }
        // Only deletion needs the protection flag. The branch table holds it, so a
        // broken branch, whose store cannot open, is challenged like any other.
        if deleting && !ds.store.branch_protected_until(&name, &options)? {
            return Ok(None);
        }
        Ok(Some(ds.name.clone()))
    })
}

/// When a branch last changed: its last own commit, or its creation when it has none.
fn last_activity_ms(b: &BranchInfo) -> i64 {
    let own = match (&b.head, &b.from) {
        (Some(h), Some(f)) if h.seq > f.seq => Some(h.timestamp_ms),
        _ => None,
    };
    own.unwrap_or(b.created_ms).max(b.created_ms)
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

impl Tools<'_> {
    /// The caller without the branch of the call (the branch tools name branches).
    fn caller(&self) -> Principal {
        self.call.principal.clone().on_branch(None)
    }

    pub(super) fn list_branches(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        let a: ListArgs = parse(args)?;
        let p = self.caller();
        let ds = self.server.main_dataset(&p, a.dataset.as_deref())?;
        let infos = ds
            .store
            .branches()
            .map_err(|e| store_error(e, &self.call.request_id))?;
        let ttl = dataset_ttl(&self.server.state, &ds, self.cfg().scratch_ttl);
        let window = notify_window(&self.server.state, &ds);
        let now = now_ms();
        let list: Vec<Value> = infos
            .iter()
            .filter(|b| p.level(&on_branch(&ds.name, &b.name)).is_some())
            .map(|b| {
                let mut j = json!({
                    "name": b.name,
                    "head": b.head.as_ref().map(|h| h.seq),
                    "created": sparkles::commit::rfc3339_ms(b.created_ms),
                    "lastChange": sparkles::commit::rfc3339_ms(last_activity_ms(b)),
                    "upstream": b.upstream,
                    "ahead": b.ahead,
                    "behind": b.behind,
                    "protected": b.protected,
                    "scratch": b.scratch.is_some(),
                });
                if let Some(f) = &b.from {
                    j["from"] = json!({ "branch": f.branch, "commit": f.seq });
                }
                if let Some(s) = &b.scratch {
                    j["creator"] = s.creator.clone().into();
                    if s.keep {
                        j["keep"] = true.into();
                    }
                    if !s.shared_with.is_empty() {
                        j["sharedWith"] = json!(s.shared_with);
                    }
                    if let Some(at) = expires_ms(b, ttl) {
                        j["expires"] = sparkles::commit::rfc3339_ms(at).into();
                        if window.is_some_and(|w| at - now <= w.as_millis() as i64) {
                            j["expiresSoon"] = true.into();
                        }
                    }
                }
                if let Some(n) = &b.note {
                    j["note"] = crate::mcp::render::label_text(n).into();
                }
                j
            })
            .collect();
        Ok(Outcome::Structured(json!({
            "dataset": ds.name,
            "branches": list,
        })))
    }

    pub(super) fn create_branch(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        self.create_branch_with_queue(args, None)
            .map(|(out, _)| out)
    }

    /// Check whether the caller has grants and scratch-branch quota to create `name` on `ds`
    /// from `main`, without creating any branch (used by approval-queue dry runs and preflight).
    pub(super) fn check_can_create_scratch_branch(
        &self,
        ds: &Dataset,
        name: &str,
    ) -> Result<(), ToolError> {
        let p = self.caller();
        let rid = &self.call.request_id;
        if name == MAIN || !sparkles::branch::valid_name(name) {
            return Err(ToolError::new(
                "invalid-branch",
                400,
                format!(
                    "invalid branch name '{name}': letters, digits, '.', '_' and '-', at most 64, starting with a letter or digit"
                ),
            ));
        }
        if p.level(&on_branch(&ds.name, MAIN)).is_none() {
            return Err(no_such_branch(MAIN));
        }
        let new = on_branch(&ds.name, name);
        if p.level_at(&new, Endpoint::Branches)
            .is_none_or(|l| l < Level::Write)
        {
            return Err(forbidden(format!(
                "write access to branch {name} of dataset {} required",
                ds.name
            )));
        }
        if (p.restricted(&on_branch(&ds.name, MAIN)) || p.restricted(&new))
            && !writes_some_graph(&p, &new)
        {
            return Err(forbidden(format!(
                "creating branch {name} of dataset {} needs write access to some graph on it",
                ds.name
            )));
        }
        let max = crate::assist::memory_settings(&self.server.state, ds)
            .scratch_branches
            .and_then(|s| s.max_per_principal);
        if let Some(max) = max {
            let mine = ds
                .store
                .branches()
                .map_err(|e| store_error(e, rid))?
                .iter()
                .filter(|b| b.scratch.as_ref().is_some_and(|s| s.creator == p.id()))
                .count();
            if mine >= max as usize {
                return Err(ToolError::new(
                    "scratch-branch-limit",
                    409,
                    format!(
                        "you have {mine} scratch branches in dataset {}, the most its memory.scratchBranches.maxPerPrincipal allows: delete one first, after merging it if its writes should stay, or ask an administrator to clear its scratch mark",
                        ds.name
                    ),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn create_branch_with_queue(
        &self,
        args: Map<String, Value>,
        review_queue: Option<sparkles::branch::ReviewQueue>,
    ) -> Result<(Outcome, uuid::Uuid), ToolError> {
        let a: CreateArgs = parse(args)?;
        let p = self.caller();
        let ds = self.server.main_dataset(&p, a.dataset.as_deref())?;
        let name = a.name.trim().to_string();
        if name == MAIN || !sparkles::branch::valid_name(&name) {
            return Err(ToolError::new(
                "invalid-branch",
                400,
                format!(
                    "invalid branch name '{name}': letters, digits, '.', '_' and '-', at most 64, starting with a letter or digit"
                ),
            ));
        }
        let from = a.from.as_deref().unwrap_or(MAIN).trim().to_string();
        if p.level(&on_branch(&ds.name, &from)).is_none() {
            return Err(no_such_branch(&from));
        }
        let new = on_branch(&ds.name, &name);
        if p.level_at(&new, Endpoint::Branches)
            .is_none_or(|l| l < Level::Write)
        {
            return Err(forbidden(format!(
                "write access to branch {name} of dataset {} required",
                ds.name
            )));
        }
        // F09 §6.1 asks for grants without graph restrictions; a scratch branch needs
        // only that the caller may write some graph of the dataset on it (C17 §5.7)
        if (p.restricted(&on_branch(&ds.name, &from)) || p.restricted(&new))
            && !writes_some_graph(&p, &new)
        {
            return Err(forbidden(format!(
                "creating branch {name} of dataset {} needs write access to some graph on it",
                ds.name
            )));
        }
        let actor = crate::audit::Actor::tool(&p, &self.call.request_id);
        let at = match selector(None, a.at.as_ref()).inspect_err(|error| {
            actor.failed_branch("branch_created", Some(&ds.name), &name, &error.code);
        })? {
            Some(at) => at,
            None => At::Head,
        };
        let o = BranchOptions {
            from,
            at,
            protected: false,
            note: a.note,
        };
        let rid = &self.call.request_id;
        let keep = a.keep.unwrap_or(false);
        let max = crate::assist::memory_settings(&self.server.state, &ds)
            .scratch_branches
            .and_then(|s| s.max_per_principal);
        // the count and the creation happen under one lock, so two calls at the limit
        // cannot both pass it
        let _creating = CREATING.lock();
        if let Some(max) = max {
            let mine = ds
                .store
                .branches()
                .map_err(|e| store_error(e, rid))?
                .iter()
                .filter(|b| b.scratch.as_ref().is_some_and(|s| s.creator == p.id()))
                .count();
            if mine >= max as usize {
                actor.failed_branch(
                    "branch_created",
                    Some(&ds.name),
                    &name,
                    "scratch-branch-limit",
                );
                return Err(ToolError::new(
                    "scratch-branch-limit",
                    409,
                    format!(
                        "you have {mine} scratch branches in dataset {}, the most its memory.scratchBranches.maxPerPrincipal allows: delete one first, after merging it if its writes should stay, or ask an administrator to clear its scratch mark",
                        ds.name
                    ),
                ));
            }
        }
        // names and marks change only under the lock the expiry deletes under
        let _marks = crate::assist::SCRATCH_MARKS.lock();
        // Forking exports the source history just like a merge. Check the
        // live mark while the source name and ownership are stable.
        if o.from != MAIN {
            let source = ds.store.branch_info(&o.from).map_err(|e| {
                actor.failed_branch("branch_created", Some(&ds.name), &name, e.code());
                store_error(e, rid)
            })?;
            crate::assist::check_review_transfer(
                &self.server.state,
                &ds,
                &p,
                &o.from,
                source.scratch.as_ref(),
                false,
            )
            .map_err(|(status, code, msg)| {
                actor.failed_branch("branch_created", Some(&ds.name), &name, code);
                ToolError::new(code, status, msg)
            })?;
        }
        ds.store.create_branch(&name, &o).map_err(|e| {
            actor.failed_branch("branch_created", Some(&ds.name), &name, e.code());
            store_error(e, rid)
        })?;
        let marked = ds.store.set_branch_scratch(
            &name,
            Some(Scratch {
                creator: p.id(),
                keep,
                shared_with: Vec::new(),
                review_queue,
            }),
        );
        let info = match marked {
            Ok(i) => i,
            Err(e) => {
                // an unmarked branch would keep the rights of F09 alone: remove it
                let _ = ds.dataset.delete_branch_with(
                    &name,
                    &DeleteOptions {
                        force: true,
                        reparent: false,
                        release_holds: false,
                    },
                );
                actor.failed_branch("branch_created", Some(&ds.name), &name, e.code());
                return Err(store_error(e, rid));
            }
        };
        crate::audit::dataset(
            "branch_created",
            Some(&ds.name),
            Some(ds.store.dataset_id()),
            &actor,
            crate::audit::Fields {
                branch: Some(&info.name),
                branch_id: Some(info.id),
                source: info.from.as_ref().and_then(|from| from.branch.as_deref()),
                source_commit: info.from.as_ref().map(|from| from.seq),
                ..Default::default()
            },
        );
        let mut j = json!({
            "dataset": ds.name,
            "name": info.name,
            "head": info.head.as_ref().map(|h| h.seq),
            "created": sparkles::commit::rfc3339_ms(info.created_ms),
            "scratch": true,
            "creator": p.id(),
        });
        if keep {
            j["keep"] = true.into();
        }
        if let Some(f) = &info.from {
            j["from"] = json!({ "branch": f.branch, "commit": f.seq });
        }
        if let Some(t) = dataset_ttl(&self.server.state, &ds, self.cfg().scratch_ttl)
            && !keep
        {
            j["expires"] =
                sparkles::commit::rfc3339_ms(info.created_ms + t.as_millis() as i64).into();
        }
        Ok((Outcome::Structured(j), info.id))
    }

    pub(super) fn merge_branch(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        let a: MergeArgs = parse(args)?;
        let timeout = self.timeout(a.timeout_seconds)?;
        let (dry_run, changes) =
            super::update::validate_dry_run_changes(a.dry_run, true, a.changes)?;
        let p = self.caller();
        let ds = self.server.main_dataset(&p, a.dataset.as_deref())?;
        let source = a.source.trim().to_string();
        let target = a.target.as_deref().unwrap_or(MAIN).trim().to_string();
        let (sq, tq) = (on_branch(&ds.name, &source), on_branch(&ds.name, &target));
        for (b, q) in [(&source, &sq), (&target, &tq)] {
            if p.level(q).is_none() {
                return Err(no_such_branch(b));
            }
        }
        if p.level_at(&sq, Endpoint::Merge).is_none() {
            return Err(forbidden(format!(
                "read access to branch {source} of dataset {} through the merge endpoint required",
                ds.name
            )));
        }
        if p.level_at(&tq, Endpoint::Merge)
            .is_none_or(|l| l < Level::Write)
        {
            return Err(forbidden(format!(
                "write access to branch {target} of dataset {} through the merge endpoint required",
                ds.name
            )));
        }
        let rid = &self.call.request_id;
        let source_info = ds
            .store
            .branch_info(&source)
            .map_err(|e| store_error(e, rid))?;
        crate::assist::check_review_transfer(
            &self.server.state,
            &ds,
            &p,
            &source,
            source_info.scratch.as_ref(),
            target == MAIN,
        )
        .map_err(|(status, code, msg)| ToolError::new(code, status, msg))?;
        let restricted = p.restricted(&sq) || p.restricted(&tq);
        let deadline = self.call.arrived + timeout;
        let mut o = MergeOptions {
            max_quads: self.server.state.limits.max_rows as u64,
            deadline: Some(deadline),
            cancel: Some(self.call.cancel.clone()),
            squash: a.squash.unwrap_or(false),
            gate_limits: sparkles::guard::GateLimits {
                settings: Some(
                    sparkles_runtime::settings::gate::effective(&self.server.state, &ds)
                        .map_err(|e| ToolError::new("gate-settings-unavailable", 503, e))?,
                ),
                ..crate::http::branches::gate_limits(&self.server.state)
            },
            expect_source_id: Some(source_info.id),
            ..Default::default()
        };
        if restricted {
            // A gate judges the whole candidate and writes its run record to a graph
            // the caller cannot see, so gated merges need whole-branch access (C31).
            // Core checks the requirement again under the target's writer, so a suite
            // required after this check still refuses before the gate runs.
            o.whole_access_required = true;
            let gated = !ds
                .store
                .required_suites(&target)
                .map_err(|e| store_error(e, rid))?
                .is_empty();
            if gated {
                return Err(forbidden(format!(
                    "branch {target} of dataset {} requires gate suites, and your access is limited to some graphs or triples: gated merges need access to whole branches",
                    ds.name
                )));
            }
            // C17 §5.7 & C33: only its own or handed-off scratch branches, only changes
            // readable on the source, and only into graphs it may write on the target
            if source_info
                .scratch
                .as_ref()
                .is_none_or(|s| !s.allows_participant(&p.id()))
            {
                return Err(forbidden(format!(
                    "your access to dataset {} is limited to some graphs or triples: you may merge only scratch branches you created or that were handed off to you",
                    ds.name
                )));
            }
            // P1-2: enforce source visibility over every transferred change
            o.source_graphs = p.view(&sq, Endpoint::Merge);
            o.write.graphs = Some(
                p.view(&tq, Endpoint::Merge)
                    .unwrap_or_else(|| Arc::new(sparkles::access::GraphAccess::all())),
            );
        }
        // P1-3 & P1-1 (r2 P1.2): re-verify live source branch UUID, live branch name
        // (preventing rename to an unreadable name), scratch handoff membership, and
        // reviewer eligibility on main under `metadata_publish_gate.read()` right before
        // publication (and before returning dry-run previews).
        {
            let check_ds = ds.clone();
            let check_st = self.server.state.clone();
            let check_principal = p.clone();
            let source_id = source_info.id;
            let expected_source_name = source.clone();
            let check_main = target == MAIN;
            let check_restricted = restricted;
            let prev = o.write.before_publish.take();
            let hook = sparkles::guard::PublishHook::branch_metadata(move || {
                let Some((live_name, scratch)) =
                    check_ds.store.branch_name_and_scratch_by_id(source_id)?
                else {
                    return Err(Error::PreconditionFailed(
                        "source branch no longer exists under its authorized identity".into(),
                    ));
                };
                if live_name != expected_source_name {
                    return Err(Error::PreconditionFailed(
                        "source branch was renamed before merge publication".into(),
                    ));
                }
                if check_restricted
                    && scratch
                        .as_ref()
                        .is_none_or(|s| !s.allows_participant(&check_principal.id()))
                {
                    return Err(Error::NotPermitted(
                        "scratch branch authorization was revoked before merge publication".into(),
                    ));
                }
                crate::assist::check_review_transfer(
                    &check_st,
                    &check_ds,
                    &check_principal,
                    &live_name,
                    scratch.as_ref(),
                    check_main,
                )
                .map_err(|(status, _, msg)| {
                    if status == 403 {
                        Error::NotPermitted(msg)
                    } else {
                        Error::invalid(msg)
                    }
                })?;
                #[cfg(test)]
                {
                    let hook = BEFORE_MERGE_PUBLISH
                        .lock()
                        .get(&(check_ds.store.owner_dataset_id(), source_id))
                        .cloned();
                    if let Some(hook) = hook {
                        hook(&check_ds, source_id);
                    }
                }
                Ok(())
            });
            o.write.before_publish = Some(match prev {
                Some(prev) => sparkles::guard::PublishHook::compose(prev, hook),
                None => hook,
            });
        }
        o.write.message = self.commit_message(a.message.as_deref())?;
        o.write.author = crate::http::author(&p);
        o.write.deadline = Some(deadline);
        o.write.cancel = Some(self.call.cancel.clone());
        let expect = a.expect.unwrap_or_default();
        o.expect_source = expect.source;
        o.expect_target = expect.target;
        if let Some(id) = expect.source_id
            && id != source_info.id
        {
            return Err(ToolError::new("stale-source", 409, "source branch changed"));
        }
        o.expect_target_id = expect.target_id;
        if let Some(v) = a.gate_override {
            if restricted || !p.can(&tq, Level::Admin) {
                tracing::warn!(target:"sparkles::audit",event="gate_override_refused",principal=%p.id(),dataset=%ds.name,target_branch=%target,code="forbidden");
                return Err(forbidden(
                    "gate override requires administrator access on the target",
                ));
            }
            if expect.source_id.is_none()
                || expect.target_id.is_none()
                || expect.source.is_none()
                || expect.target.is_none()
            {
                return Err(ToolError::bad_argument(
                    "gate override needs both expected branch IDs and head commits",
                ));
            }
            let request = json!({"source":source,"target":target,"gateOverride":v});
            let mut gate =
                crate::http::branches::merge_options(&self.server.state, &request, false)
                    .map_err(super::errors::from_api)?
                    .o
                    .gate_override
                    .ok_or_else(|| ToolError::bad_argument("invalid gate override"))?;
            gate.principal = p.log_name().unwrap_or_else(|| "local".into());
            o.gate_override = Some(gate);
        }
        let refused = |e: Error| match e {
            Error::NotPermitted(msg) if restricted => {
                if msg.contains("revoked") || msg.contains("reviewer") {
                    forbidden(msg)
                } else {
                    forbidden(format!(
                        "branch {source} changes graphs or triples outside your read access on {source} or write access on {target}; nothing was merged"
                    ))
                }
            }
            Error::NotPermitted(msg) => forbidden(msg),
            e => store_error(e, rid),
        };
        let st = &self.server.state;
        let t0 = Instant::now();
        if dry_run {
            let mut po = o.clone();
            po.write.dry_run = Some(sparkles::preview::DryRun {
                changes,
                max_changes: st.limits.max_rows as u64,
                ..Default::default()
            });
            let prefix_map = dataset_prefixes(&ds);
            let prefixes = Prefixes::new(&prefix_map);
            // the preview below is bound to the target and source the dry run judged
            let mut bound = o.clone();
            let mut out = match ds.store.merge(&source, &target, &po) {
                Err(Error::DryRun(pv)) => {
                    crate::http::branches::bind_preview(
                        &mut bound,
                        pv.branch_id,
                        pv.head.seq,
                        pv.gate.as_ref(),
                    );
                    let mut doc = super::update::preview_json(
                        &ds.name,
                        &pv,
                        &prefixes,
                        restricted,
                        changes,
                        super::update::elapsed_ms(t0),
                    );
                    doc["mergeable"] = true.into();
                    if let Some(g) = &pv.gate {
                        doc["gate"] = g.to_json();
                    }
                    doc
                }
                Ok(MergeOutcome::Conflicts(c)) => {
                    let mut doc = json!({
                        "dataset": ds.name,
                        "dryRun": true,
                        "committed": false,
                        "wouldCommit": false,
                        "mergeable": false,
                        "conflicts": c.conflicts,
                        "error": format!("{} conflicts: merge_branch does not resolve conflicts. A person resolves them on the merge page of the UI or with `sparkles merge`", c.conflicts),
                    });
                    if !restricted && let Ok(v) = serde_json::to_value(c.as_ref()) {
                        doc["conflictReport"] = v;
                    }
                    doc
                }
                Ok(MergeOutcome::UpToDate(_)) => json!({
                    "dataset": ds.name,
                    "dryRun": true,
                    "committed": false,
                    "wouldCommit": false,
                    "mergeable": true,
                    "upToDate": true,
                }),
                Ok(MergeOutcome::Merged(_)) => {
                    return Err(ToolError::internal(rid));
                }
                Err(e) => return Err(refused(e)),
            };
            // the heads the merge itself must send as `expect`, of the candidate the dry
            // run judged: a head that moved since is refused with head-moved
            let fields = ds
                .store
                .preview_merge(&source, &target, &bound)
                .map_err(refused)?;
            out["expect"] = json!({
                "source": fields.source.seq, "target": fields.target.seq,
                "sourceId": fields.source.branch_id, "targetId": fields.target.branch_id
            });
            let mut m = crate::http::branches::merge_json(&fields, None);
            if restricted && let Some(obj) = m.as_object_mut() {
                obj.retain(|k, _| !matches!(k.as_str(), "cells" | "graphs" | "inferences"));
            }
            out["merge"] = m;
            return Ok(Outcome::Structured(out));
        }
        if expect.source.is_none() || expect.target.is_none() {
            return Err(ToolError::bad_argument(
                "a merge with dryRun false needs expect with the source and target heads that its preview returned",
            )
            .hint("call merge_branch with dryRun true first"));
        }
        let out = ds.store.merge(&source, &target, &o);
        if let Some(gate) = &o.gate_override {
            if let Ok(MergeOutcome::Merged(r)) = &out {
                crate::http::branches::audit_gate_override(&ds.name, r);
            } else if let Some(code) = override_refusal(&out) {
                tracing::warn!(target:"sparkles::audit",event="gate_override_refused",principal=%gate.principal,dataset=%ds.name,target_branch=%target,%code);
            }
        }
        let secs = t0.elapsed().as_secs_f64();
        match &out {
            Ok(o) => crate::http::branches::count_outcome(st, &ds.name, o, secs),
            Err(_) => crate::http::branches::count_merge(st, &ds.name, "refused", None, secs),
        }
        match out.map_err(refused)? {
            MergeOutcome::Conflicts(c) => {
                let mut e = ToolError::new(
                    "merge-conflict",
                    409,
                    format!(
                        "{} conflicts merging {source} into {target}; nothing was merged",
                        c.conflicts
                    ),
                )
                .hint("merge_branch does not resolve conflicts: a person resolves them on the merge page of the UI or with `sparkles merge`");
                if !restricted && let Ok(v) = serde_json::to_value(c.as_ref()) {
                    e = e.data(v);
                }
                Err(e)
            }
            MergeOutcome::UpToDate(r) | MergeOutcome::Merged(r) => {
                let mut j = crate::http::branches::merge_json(&r, None);
                if restricted && let Some(obj) = j.as_object_mut() {
                    obj.remove("inferences");
                }
                j["dataset"] = ds.name.clone().into();
                j["committed"] = r.merged.into();
                j["elapsedMs"] = super::update::elapsed_ms(t0).into();
                Ok(Outcome::Structured(j))
            }
        }
    }

    pub(super) fn delete_branch(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        let a: DeleteArgs = parse(args)?;
        let p = self.caller();
        let ds = self.server.main_dataset(&p, a.dataset.as_deref())?;
        let name = a.name.trim().to_string();
        if name == MAIN {
            return Err(ToolError::new(
                "invalid-branch",
                400,
                "main cannot be deleted",
            ));
        }
        let q = on_branch(&ds.name, &name);
        if p.level(&q).is_none() {
            return Err(no_such_branch(&name));
        }
        if p.level_at(&q, Endpoint::Branches)
            .is_none_or(|l| l < Level::Write)
        {
            return Err(forbidden(format!(
                "write access to branch {name} of dataset {} required",
                ds.name
            )));
        }
        let rid = &self.call.request_id;
        let actor = crate::audit::Actor::tool(&p, rid);
        // P1-3: bind authorization and deletion to the branch's live UUID under the lock
        // so a concurrent rename/recreation cannot inherit the caller's authorization.
        let _marks = crate::assist::SCRATCH_MARKS.lock();
        let info = ds.store.branch_info(&name).map_err(|e| {
            if !p.restricted(&q) {
                actor.failed_branch("branch_deleted", Some(&ds.name), &name, e.code());
            }
            store_error(e, rid)
        })?;
        if info.protected && p.level(&q).is_none_or(|l| l < Level::Admin) {
            return Err(forbidden(format!(
                "branch {name} is protected: admin access required"
            )));
        }
        if p.restricted(&q)
            && info
                .scratch
                .as_ref()
                .is_none_or(|s| !s.allows_participant(&p.id()))
        {
            return Err(forbidden(format!(
                "your access to dataset {} is limited to some graphs or triples: you may delete only scratch branches you created or that were handed off to you",
                ds.name
            )));
        }
        ds.dataset
            .delete_branch_with_id(
                &name,
                info.id,
                &DeleteOptions {
                    force: a.force.unwrap_or(false),
                    reparent: false,
                    release_holds: false,
                },
            )
            .map_err(|e| {
                actor.failed_branch("branch_deleted", Some(&ds.name), &name, e.code());
                store_error(e, rid)
            })?;
        crate::audit::dataset(
            "branch_deleted",
            Some(&ds.name),
            Some(ds.store.dataset_id()),
            &actor,
            crate::audit::Fields {
                branch: Some(&name),
                branch_id: Some(info.id),
                ..Default::default()
            },
        );
        ds.branches.lock().remove(&name);
        Ok(Outcome::Structured(json!({
            "dataset": ds.name,
            "deleted": name,
        })))
    }

    /// Hand off a scratch branch to one or more reviewer principals (C33). Only the
    /// branch's creator or an admin on the branch may hand it off, and handoff never
    /// widens a recipient's grants.
    pub(super) fn handoff_branch(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        let a: HandoffArgs = parse(args)?;
        let p = self.caller();
        let ds = self.server.main_dataset(&p, a.dataset.as_deref())?;
        let name = a.name.trim().to_string();
        if name == MAIN || !sparkles::branch::valid_name(&name) {
            return Err(ToolError::new(
                "invalid-branch",
                400,
                format!("branch '{name}' cannot be handed off; only scratch branches can"),
            ));
        }
        let recipients = validate_handoff_recipients(&a.to).map_err(ToolError::bad_argument)?;
        let q = on_branch(&ds.name, &name);
        if p.level(&q).is_none() {
            return Err(no_such_branch(&name));
        }
        if p.level_at(&q, Endpoint::Branches)
            .is_none_or(|l| l < Level::Write)
        {
            return Err(forbidden(format!(
                "write access to branch {name} of dataset {} required",
                ds.name
            )));
        }
        let rid = &self.call.request_id;
        let actor = crate::audit::Actor::tool(&p, rid);
        let is_admin = p.level(&q).is_some_and(|l| l >= Level::Admin);
        let caller_id = p.id();
        let note_update = a.note.map(|n| {
            let trimmed = n.trim().to_string();
            (!trimmed.is_empty()).then_some(trimmed)
        });
        let keep_update = a.keep;
        // P1-3: authorize and mutate under the scratch-marks lock, bound to the branch's
        // live UUID so a concurrent rename/recreation cannot inherit authorization or
        // overwrite the replacement branch's creator/mark.
        let updated = {
            let _marks = crate::assist::SCRATCH_MARKS.lock();
            let info = ds
                .store
                .branch_info(&name)
                .map_err(|e| store_error(e, rid))?;
            let Some(scratch) = info.scratch else {
                return Err(ToolError::new(
                    "invalid-branch",
                    400,
                    format!("branch {name} is not a scratch branch"),
                ));
            };
            if scratch.creator != caller_id && !is_admin {
                return Err(forbidden(format!(
                    "only creator {} or an admin may hand off scratch branch {name} of dataset {}",
                    scratch.creator, ds.name
                )));
            }
            ds.store
                .update_branch_scratch_id(&name, info.id, note_update, |slot| {
                    let Some(s) = slot.as_mut() else {
                        return Err(sparkles::branch::BranchError::error(
                            sparkles::branch::BranchErrorKind::Invalid,
                            "invalid-branch",
                            format!("branch {name} is not a scratch branch"),
                        ));
                    };
                    if s.creator != caller_id && !is_admin {
                        return Err(Error::NotPermitted(format!(
                            "only creator {} or an admin may hand off scratch branch {name}",
                            s.creator
                        )));
                    }
                    s.shared_with = recipients.clone();
                    if let Some(keep) = keep_update {
                        s.keep = keep;
                    }
                    Ok(())
                })
                .map_err(|e| match e {
                    Error::NotPermitted(msg) => forbidden(msg),
                    other => store_error(other, rid),
                })?
        };
        let Some(updated_scratch) = &updated.scratch else {
            return Err(ToolError::internal(rid));
        };
        crate::audit::dataset(
            "branch_handoff",
            Some(&ds.name),
            Some(ds.store.dataset_id()),
            &actor,
            crate::audit::Fields {
                branch: Some(&updated.name),
                branch_id: Some(updated.id),
                ..Default::default()
            },
        );
        let mut j = json!({
            "dataset": ds.name,
            "name": updated.name,
            "head": updated.head.as_ref().map(|h| h.seq),
            "creator": updated_scratch.creator,
            "sharedWith": updated_scratch.shared_with,
            "keep": updated_scratch.keep,
        });
        if let Some(n) = &updated.note {
            j["note"] = crate::mcp::render::label_text(n).into();
        }
        Ok(Outcome::Structured(j))
    }
}

/// Whether `p` may write at least one graph of the dataset on branch `q`
/// (`dataset@branch`) through the update endpoint.
fn writes_some_graph(p: &Principal, q: &str) -> bool {
    if p.level_at(q, Endpoint::Update)
        .is_none_or(|l| l < Level::Write)
    {
        return false;
    }
    match p.view(q, Endpoint::Update) {
        None => true,
        Some(v) => v.write != sparkles::access::Graphs::none(),
    }
}

/// The definitions of the branch tools.
pub fn tool_defs(cfg: &McpConfig) -> Vec<ToolDef> {
    let branch_item = obj_req("name created lastChange ahead behind protected scratch")
        .strs("name created lastChange creator expires note")
        .nullables("integer", "head")
        .nullables("string", "upstream")
        .p("from", obj().nullables("string", "branch").ints("commit"))
        .ints("ahead behind")
        .bools("protected scratch keep expiresSoon")
        .str_arrs("sharedWith");
    vec![
        ToolDef::read(
            "list_branches",
            "List branches",
            "List the branches of a dataset that you may see, main first: each with its head commit, its creation time and last change, how far it is ahead of and behind its upstream, whether it is protected, and whether it is a scratch branch made by create_branch, with its creator, whether it is kept and, when the server expires idle scratch branches, when it will expire and whether that falls within the dataset's warning window (`expiresSoon`). Pass a branch name as `branch` to the other tools to read or write it.",
            input_obj("").with_dataset(),
            obj_req("dataset branches").strs("dataset").a("branches", branch_item),
        ),
        ToolDef::write(
            "create_branch",
            "Create a scratch branch",
            "Create a scratch branch of a dataset for writes you are unsure of, so main stays unchanged: write there with assert_facts or sparql_update and `branch`, read it back with `branch`, then merge it with merge_branch or discard it with delete_branch. A branch costs a few kilobytes until it is compacted. The branch starts at the head of `from` (main by default) or at the commit `at` names. With `keep: true` it never expires. A dataset may limit how many scratch branches each caller has.",
            input_obj("name")
                .with_dataset()
                .p("name", s().pattern("^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$").desc("The new branch's name"))
                .s("from", "The branch to start from (default main)")
                .p("at", at_sel())
                .p("note", s().max_len(1024).desc("A note shown in branch listings"))
                .bd("keep", false, "Keep the branch until it is merged or deleted, even when the server expires idle scratch branches"),
            obj_req("dataset name created scratch creator")
                .strs("dataset name created creator expires")
                .nullables("integer", "head")
                .bools("scratch keep")
                .objs("from"),
            false,
        ),
        ToolDef::write(
            "handoff_branch",
            "Hand off a scratch branch",
            "Share a scratch branch with one or more reviewer principals (such as `user:reviewer-claire`) so they see it in `sparkles://{ds}/branches` and may review, merge, or delete it within their own grants. Only the branch's creator or a branch admin may hand it off, and handoff never widens any principal's grants.",
            input_obj("name to")
                .with_dataset()
                .s("name", "The scratch branch to hand off")
                .p(
                    "to",
                    arr(s().len(1, 200).pattern(sparkles::branch::PRINCIPAL_ID_PATTERN))
                        .max_items(MAX_HANDOFF_RECIPIENTS as u64)
                        .desc("Canonical principal IDs (user:<name>, token:<id>, oidc:<sub-or-email>, proxy:<name>, cert:<name>, anonymous, or local; at most 16) to share the scratch branch with (replaces the current handoff list). The server trims outer whitespace, deduplicates, and sorts entries, and enforces a 200-byte UTF-8 length limit (`maxLength: 200` bounds Unicode characters) with no C0/C1 control characters or leading/trailing whitespace in `<identity>`."),
                )
                .p("note", s().max_len(1024).desc("Optional handoff note recorded on the branch"))
                .b("keep", "Optional keep flag to protect the branch from scratch expiry while awaiting review"),
            obj_req("dataset name creator sharedWith keep")
                .strs("dataset name creator note")
                .nullables("integer", "head")
                .str_arrs("sharedWith")
                .bools("keep"),
            false,
        ),
        ToolDef::write(
            "merge_branch",
            "Merge a branch",
            "Merge a branch into another (main by default). By default this is a preview (dryRun true): it lists the changes, whether they conflict, the outcome of the target's validation guard and the storage check, and returns `expect`, the heads it saw. To merge, call again with dryRun false and that `expect`: if either branch moved in between, the merge fails with head-moved and nothing changes. Conflicting merges are refused: a person resolves conflicts on the merge page of the UI or with `sparkles merge`. With grants limited to some graphs you may merge only scratch branches you created, and only into graphs you may write.",
            input_obj("source")
                .with_dataset()
                .s("source", "The branch to merge")
                .s("target", "The branch to merge into (default main)")
                .bd("dryRun", true, "Preview the merge without writing (the default)")
                .p("expect", input_obj("").desc("The heads a preview returned; required with dryRun false").p("source", int().min(0)).p("target", int().min(0)).strs("sourceId targetId"))
                .p("gateOverride",input_obj("reason checks").strs("reason").str_arrs("checks"))
                .p("message", s().max_len(1024).desc("The merge commit's message"))
                .bd("squash", false, "Make one commit without a second parent")
                .p("changes", int_range(0, super::update::MAX_CHANGES).desc("With dryRun, list up to this many changed quads"))
                .with_timeout(cfg),
            obj_req("dataset committed")
                .strs("dataset error")
                .bools("committed dryRun wouldCommit mergeable upToDate merged fastForward")
                .p("conflicts", any_val())
                .p("expect", obj().ints("source target"))
                .objs("merge validation changes source target")
                .p("graphs", any_arr())
                .e("storage", "fits refused")
                .p("commit", any_val())
                .nums("elapsedMs")
                .with_prefixes(),
            true,
        ),
        ToolDef::write(
            "delete_branch",
            "Delete a branch",
            "Delete a branch and its commits, for instance a scratch branch whose writes you discard. A branch with commits its upstream does not have needs force. With grants limited to some graphs you may delete only scratch branches you created. main cannot be deleted.",
            input_obj("name")
                .with_dataset()
                .s("name", "The branch to delete")
                .bd("force", false, "Delete it also when it has commits that were never merged"),
            obj_req("dataset deleted").strs("dataset deleted").str_arrs("note"),
            true,
        ),
    ]
}

// ------------------------------------------------------------- scratch expiry ------

/// Held while `create_branch` counts a caller's scratch branches and creates one.
static CREATING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// A test's step between the expiry's choice of a branch and its deletion.
#[doc(hidden)]
pub type BeforeExpiry = Box<dyn Fn(&Dataset, &str) + Send>;
#[doc(hidden)]
pub static BEFORE_EXPIRY: parking_lot::Mutex<Option<BeforeExpiry>> = parking_lot::Mutex::new(None);

/// A test's step between the expiry's second check and its deletion, under the lock.
#[doc(hidden)]
pub static AFTER_RECHECK: parking_lot::Mutex<Option<BeforeExpiry>> = parking_lot::Mutex::new(None);

/// A test's step right before a restricted or main-targeting merge publishes its commit,
/// scoped to a specific `(dataset_id, source_id)` so parallel tests never interfere.
#[cfg(test)]
pub type BeforeMergePublish = Arc<dyn Fn(&Dataset, uuid::Uuid) + Send + Sync>;
#[cfg(test)]
static BEFORE_MERGE_PUBLISH: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<(uuid::Uuid, uuid::Uuid), BeforeMergePublish>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
pub struct BeforeMergePublishGuard {
    key: (uuid::Uuid, uuid::Uuid),
}

#[cfg(test)]
impl Drop for BeforeMergePublishGuard {
    fn drop(&mut self) {
        BEFORE_MERGE_PUBLISH.lock().remove(&self.key);
    }
}

#[cfg(test)]
pub fn install_before_merge_publish(
    dataset_id: uuid::Uuid,
    source_id: uuid::Uuid,
    hook: impl Fn(&Dataset, uuid::Uuid) + Send + Sync + 'static,
) -> BeforeMergePublishGuard {
    let key = (dataset_id, source_id);
    BEFORE_MERGE_PUBLISH.lock().insert(key, Arc::new(hook));
    BeforeMergePublishGuard { key }
}

/// Scratch branches the expiry deleted.
static EXPIRED: AtomicU64 = AtomicU64::new(0);
/// Whether this server expires scratch branches (the metric is exported then).
static EXPIRING: AtomicBool = AtomicBool::new(false);

/// The scratch-branch TTL of `ds`: its `memory.scratchBranches.ttl` setting when it has
/// one (`off` is no expiry), else `default`, which is the server's
/// `--mcp-scratch-branch-ttl`.
pub fn dataset_ttl(st: &AppState, ds: &Dataset, default: Option<Duration>) -> Option<Duration> {
    crate::assist::memory_settings(st, ds)
        .scratch_branches
        .and_then(|s| s.choice())
        .unwrap_or(default)
}

/// The warning window of `ds`: its `memory.scratchBranches.notifyBefore`.
pub fn notify_window(st: &AppState, ds: &Dataset) -> Option<Duration> {
    crate::assist::memory_settings(st, ds)
        .scratch_branches
        .and_then(|s| s.window())
}

/// When scratch branch `b` expires under `ttl`, in milliseconds since the epoch: `None`
/// for a branch that is not a scratch branch, is kept, or has no TTL.
pub fn expires_ms(b: &BranchInfo, ttl: Option<Duration>) -> Option<i64> {
    let s = b.scratch.as_ref()?;
    if s.keep {
        return None;
    }
    Some(last_activity_ms(b) + ttl?.as_millis() as i64)
}

/// A scratch branch that expires within its dataset's warning window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expiring {
    pub name: String,
    pub creator: String,
    pub expires_ms: i64,
    /// its own commits that its upstream does not have
    pub ahead: u64,
}

impl Expiring {
    pub fn json(&self) -> Value {
        json!({
            "name": self.name,
            "creator": self.creator,
            "expires": sparkles::commit::rfc3339_ms(self.expires_ms),
            "ahead": self.ahead,
        })
    }
}

/// The branches of the dataset that `ds` is, or is a branch of. A dataset that cannot have
/// branches has none. Any other failure is an error, because a caller that read it as an
/// empty list would clear a warning or cache a count of zero.
pub(super) fn listed(ds: &Dataset) -> sparkles::error::Result<Vec<BranchInfo>> {
    let main = ds.main();
    match main.as_deref().unwrap_or(ds).store.branches() {
        Err(Error::Branch(b)) if b.code == "branches-unsupported" => Ok(Vec::new()),
        r => r,
    }
}

/// The scratch branches of `ds` that expire within its `notifyBefore` window at
/// `now_ms`, soonest first, under the TTL that `default` and the dataset's setting give.
/// Empty without a window or a TTL, and an error when the branches cannot be listed.
pub fn expiring(
    st: &AppState,
    ds: &Dataset,
    default: Option<Duration>,
    now_ms: i64,
) -> sparkles::error::Result<Vec<Expiring>> {
    let (Some(window), Some(ttl)) = (notify_window(st, ds), dataset_ttl(st, ds, default)) else {
        return Ok(Vec::new());
    };
    let infos = listed(ds)?;
    let mut out: Vec<Expiring> = infos
        .iter()
        .filter(|b| !b.broken)
        .filter_map(|b| {
            let at = expires_ms(b, Some(ttl))?;
            (at - now_ms <= window.as_millis() as i64).then(|| Expiring {
                name: b.name.clone(),
                creator: b
                    .scratch
                    .as_ref()
                    .map(|s| s.creator.clone())
                    .unwrap_or_default(),
                expires_ms: at,
                ahead: b.ahead,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        a.expires_ms
            .cmp(&b.expires_ms)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(out)
}

/// The scratch branches of `ds` that `p` created or was handed off to and may see, with
/// what the branches resource shows of each at `now_ms`.
fn own_branches(
    st: &AppState,
    ds: &Dataset,
    p: &Principal,
    default: Option<Duration>,
    now_ms: i64,
) -> Option<Vec<(BranchInfo, Option<i64>, bool)>> {
    own_branches_with(st, ds, p, default, now_ms, &Default::default())
}

fn own_branches_with(
    st: &AppState,
    ds: &Dataset,
    p: &Principal,
    default: Option<Duration>,
    now_ms: i64,
    wo: &sparkles::guard::WriteOptions,
) -> Option<Vec<(BranchInfo, Option<i64>, bool)>> {
    wo.check().ok()?;
    let p = p.clone().on_branch(None);
    let ttl = dataset_ttl(st, ds, default);
    let window = notify_window(st, ds);
    let me = p.id();
    let infos = ds
        .store
        .branches_matching_until(wo, |name, scratch| {
            scratch.is_some_and(|s| s.allows_participant(&me))
                && p.level(&on_branch(&ds.name, name)).is_some()
        })
        .ok()?;
    let mut out = Vec::new();
    for b in infos {
        wo.check().ok()?;
        if !b
            .scratch
            .as_ref()
            .is_some_and(|s| s.allows_participant(&me))
        {
            continue;
        }
        if p.level(&on_branch(&ds.name, &b.name)).is_none() {
            continue;
        }
        let at = expires_ms(&b, ttl);
        let soon = at
            .zip(window)
            .is_some_and(|(at, w)| at - now_ms <= w.as_millis() as i64);
        out.push((b, at, soon));
    }
    Some(out)
}

/// The `sparkles://{ds}/branches` resource for `p`: the scratch branches it created or
/// was handed off to, each with its expiry, and the names of those that expire within the
/// dataset's `notifyBefore` window.
pub fn own_branches_json(
    st: &AppState,
    ds: &Dataset,
    p: &Principal,
    default: Option<Duration>,
) -> Option<Value> {
    let now = now_ms();
    let me = p.clone().on_branch(None).id();
    let own = own_branches(st, ds, p, default, now)?;
    let mut expiring = Vec::new();
    let branches: Vec<Value> = own
        .iter()
        .map(|(b, at, soon)| {
            let mut j = json!({
                "name": b.name,
                "head": b.head.as_ref().map(|h| h.seq),
                "created": sparkles::commit::rfc3339_ms(b.created_ms),
                "lastChange": sparkles::commit::rfc3339_ms(last_activity_ms(b)),
                "ahead": b.ahead,
            });
            if let Some(s) = &b.scratch {
                if s.keep {
                    j["keep"] = true.into();
                }
                if !s.shared_with.is_empty() {
                    j["sharedWith"] = json!(s.shared_with);
                }
                if s.creator != me {
                    j["creator"] = s.creator.clone().into();
                    j["handedOff"] = true.into();
                }
            }
            if let Some(at) = at {
                j["expires"] = sparkles::commit::rfc3339_ms(*at).into();
            }
            if *soon {
                j["expiresSoon"] = true.into();
                expiring.push(b.name.clone());
            }
            j
        })
        .collect();
    let mut j = json!({
        "dataset": ds.name,
        "creator": p.id(),
        "branches": branches,
        "expiring": expiring,
    });
    if let Some(n) = crate::assist::memory_settings(st, ds)
        .scratch_branches
        .filter(|s| s.window().is_some())
        .and_then(|s| s.notify_before)
    {
        j["notifyBefore"] = n.into();
    }
    Some(j)
}

/// The most expiring branches the brief names one by one.
const BRIEF_BRANCHES: usize = 5;

/// The lines of the brief for the expiring branches of a branches resource `v`: one per
/// branch, each beginning with `# scratch:`, with its name escaped, as many whole lines
/// as fit in `budget` characters.
pub fn brief_lines(v: &Value, budget: usize) -> String {
    let soon: Vec<&Value> = v["branches"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["expiresSoon"] == true)
        .collect();
    let mut out = String::new();
    let mut shown = 0;
    for b in soon.iter().take(BRIEF_BRANCHES) {
        let mut name = String::new();
        super::render::escape_into(&mut name, b["name"].as_str().unwrap_or(""));
        let ahead = b["ahead"].as_u64().unwrap_or(0);
        let commits = match ahead {
            0 => "no commits of its own".to_string(),
            1 => "1 commit not merged".to_string(),
            n => format!("{n} commits not merged"),
        };
        let line = format!(
            "# scratch: branch {name} expires at {} with {commits}\n",
            b["expires"].as_str().unwrap_or("")
        );
        if out.chars().count() + line.chars().count() > budget {
            break;
        }
        out.push_str(&line);
        shown += 1;
    }
    if soon.len() > shown {
        let line = format!(
            "# scratch: {} more scratch branches expire soon\n",
            soon.len() - shown
        );
        if out.chars().count() + line.chars().count() <= budget {
            out.push_str(&line);
        }
    }
    out
}

/// What the branches resource's state hashes of one branch: its name, head, own
/// commits, whether it is kept, its expiry, whether that is within the window, and its
/// handoff recipients.
pub type BranchState = (
    String,
    Option<u64>,
    u64,
    bool,
    Option<i64>,
    bool,
    Vec<String>,
);

/// Unbounded convenience wrapper for in-process tests.
#[cfg(test)]
pub fn own_branches_state(
    st: &AppState,
    ds: &Dataset,
    p: &Principal,
    default: Option<Duration>,
) -> (Option<String>, Vec<BranchState>) {
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    own_branches_state_bounded(
        st,
        ds,
        p,
        default,
        Instant::now() + Duration::from_secs(30),
        &cancel,
    )
    .unwrap_or((None, Vec::new()))
}

/// The state of the branches resource for `p`, honoring cancellation and deadline so a
/// held branch writer cannot stall an admitted watcher past cancellation (r2 P2.3).
/// Returns `None` on cancellation, deadline, or store error.
pub fn own_branches_state_bounded(
    st: &AppState,
    ds: &Dataset,
    p: &Principal,
    default: Option<Duration>,
    deadline: Instant,
    cancel: &std::sync::Arc<AtomicBool>,
) -> Option<(Option<String>, Vec<BranchState>)> {
    let wo = sparkles::guard::WriteOptions {
        cancel: Some(cancel.clone()),
        deadline: Some(deadline),
        ..Default::default()
    };
    wo.check().ok()?;
    let notify_before = crate::assist::memory_settings(st, ds)
        .scratch_branches
        .and_then(|s| s.notify_before);
    let branches = own_branches_with(st, ds, p, default, now_ms(), &wo)?
        .into_iter()
        .map(|(b, at, soon)| {
            let keep = b.scratch.as_ref().is_some_and(|s| s.keep);
            let shared = b
                .scratch
                .as_ref()
                .map(|s| s.shared_with.clone())
                .unwrap_or_default();
            (
                b.name,
                b.head.map(|h| h.seq),
                b.ahead,
                keep,
                at,
                soon,
                shared,
            )
        })
        .collect();
    Some((notify_before, branches))
}

/// Delete the scratch branches of every dataset whose last change is older than the
/// dataset's TTL at `now_ms`, which is its `memory.scratchBranches.ttl` setting or else
/// `default` (`None`: the server sets none). A branch with a running task or a named
/// snapshot is kept, and so is a branch that other branches were created from. Returns
/// the deleted branches as `dataset@branch`.
pub fn sweep(st: &AppState, default: impl Into<Option<Duration>>, now_ms: i64) -> Vec<String> {
    let default = default.into();
    let mut out = Vec::new();
    for ds in st.datasets().values() {
        let Some(ttl) = dataset_ttl(st, ds, default) else {
            continue;
        };
        EXPIRING.store(true, Ordering::Relaxed);
        let cutoff = now_ms - ttl.as_millis() as i64;
        let infos = match listed(ds) {
            Ok(infos) => infos,
            Err(e) => {
                tracing::warn!(target: "sparkles::mcp::branches", dataset = %ds.name, "scratch-branch expiry skipped the dataset, whose branches cannot be listed: {e}");
                continue;
            }
        };
        for b in infos {
            if b.scratch.as_ref().is_none_or(|s| s.keep)
                || b.broken
                || last_activity_ms(&b) >= cutoff
            {
                continue;
            }
            let key = format!("{}@{}", ds.name, b.name);
            let busy = st.tasks.lock().iter().any(|t| {
                t.finished_at.is_none()
                    && (t.dataset == key
                        || (t.dataset == ds.name && t.target.as_deref() == Some(&b.name)))
            });
            if busy {
                continue;
            }
            let pinned = st
                .branch_dataset(ds, &b.name)
                .map(|bd| bd.dataset.history().status().snapshots > 0)
                .unwrap_or(true);
            if pinned {
                continue;
            }
            if let Some(f) = BEFORE_EXPIRY.lock().as_ref() {
                f(ds, &b.name);
            }
            // the mark and the idle time again, under the lock that clearing a mark takes,
            // so a branch an administrator kept after the listing above stays
            let _marks = crate::assist::SCRATCH_MARKS.lock();
            match ds.store.branch_info(&b.name) {
                Ok(i)
                    if i.id == b.id
                        && i.scratch.as_ref().is_some_and(|s| !s.keep)
                        && !i.broken
                        && last_activity_ms(&i) < cutoff => {}
                _ => continue,
            }
            if let Some(f) = AFTER_RECHECK.lock().as_ref() {
                f(ds, &b.name);
            }
            match ds.dataset.delete_branch_with(
                &b.name,
                &DeleteOptions {
                    force: true,
                    reparent: false,
                    release_holds: false,
                },
            ) {
                Ok(_) => {
                    crate::audit::dataset(
                        "branch_deleted",
                        Some(&ds.name),
                        Some(ds.store.dataset_id()),
                        &crate::audit::Actor::expiry(),
                        crate::audit::Fields {
                            branch: Some(&b.name),
                            reason: Some("idle-expiry"),
                            ..Default::default()
                        },
                    );
                    ds.branches.lock().remove(&b.name);
                    EXPIRED.fetch_add(1, Ordering::Relaxed);
                    tracing::info!(
                        target: "sparkles::mcp::branches",
                        "dataset {}: deleted scratch branch {} of {}, idle since {}",
                        ds.name,
                        b.name,
                        b.scratch.as_ref().map_or("", |s| s.creator.as_str()),
                        sparkles::commit::rfc3339_ms(last_activity_ms(&b))
                    );
                    out.push(key);
                }
                Err(e) => tracing::warn!(
                    target: "sparkles::mcp::branches",
                    "dataset {}: could not delete the expired scratch branch {}: {e}",
                    ds.name,
                    b.name
                ),
            }
        }
    }
    out
}

/// When the expiry of a server looks again: at least four times per shortest TTL of its
/// datasets and at most every minute.
fn adaptive_wait(st: &AppState, default: Option<Duration>) -> Duration {
    let shortest = st
        .datasets()
        .values()
        .filter_map(|ds| dataset_ttl(st, ds, default))
        .min();
    shortest.map_or(Duration::from_secs(60), |t| {
        (t / 4).clamp(Duration::from_secs(1), Duration::from_secs(60))
    })
}

/// How [`spawn_expiry_with`] schedules its passes.
#[derive(Clone, Copy, Debug)]
pub enum Cadence {
    /// a pass once the server has opened its datasets, then at least four times per
    /// shortest TTL and at most every
    /// minute (`serve`)
    Adaptive,
    /// a pass after every interval, the first one after the first interval
    /// (`sparkles mcp`, whose opening pass runs before it serves)
    Every(Duration),
}

/// The ten minutes between the passes of `sparkles mcp`.
pub const STDIO_EVERY: Duration = Duration::from_secs(600);

/// The clock of the expiry in milliseconds since the epoch. Tests replace it.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Run [`sweep`] in the background, at most every minute and at least four times per
/// shortest TTL, starting once the server has opened its datasets. `default` is the
/// server's `--mcp-scratch-branch-ttl`. Each pass reads
/// the datasets' settings again, so a change takes effect at the next pass and a dataset
/// created later is covered. The metric is exported once some dataset expires.
pub fn spawn_expiry(st: Arc<AppState>, default: impl Into<Option<Duration>>) {
    let default = default.into();
    if default.is_some() {
        EXPIRING.store(true, Ordering::Relaxed);
    }
    spawn_expiry_with(st, default, Cadence::Adaptive, Arc::new(now_ms), None);
}

/// Start the expiry of a `serve --mcp` server. It deletes branches, so it runs only on a
/// writable server whose MCP endpoint is on and allows updates (`--mcp-allow-update`),
/// whether the duration comes from the flag or from a dataset's setting. It logs the
/// decision on one info line when the endpoint is on. Returns whether it started.
pub fn spawn_server_expiry(st: &Arc<AppState>) -> bool {
    let Some(m) = crate::mcp::http::conf(st) else {
        return false;
    };
    if st.read_only {
        tracing::info!(target: "sparkles::mcp::branches", "scratch-branch expiry: off (read-only server)");
        return false;
    }
    if !m.cfg.allow_update {
        tracing::info!(target: "sparkles::mcp::branches", "scratch-branch expiry: off (no MCP update permission)");
        return false;
    }
    spawn_expiry(st.clone(), m.cfg.scratch_ttl);
    match m.cfg.scratch_ttl {
        Some(t) => tracing::info!(
            target: "sparkles::mcp::branches",
            "scratch-branch expiry: on (default {t:?}, a dataset's memory.scratchBranches.ttl overrides it)"
        ),
        None => tracing::info!(
            target: "sparkles::mcp::branches",
            "scratch-branch expiry: on (no default, only a dataset's memory.scratchBranches.ttl expires branches)"
        ),
    }
    true
}

/// `memory.review.pending` notification hook for expiring scratch branches with unmerged
/// commits (C17 §5.7), registered on `sparkles_runtime::state::McpHooks::scratch_expiring`.
pub fn scratch_expiring_event(
    st: &Arc<AppState>,
    name: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<sparkles_runtime::notify::Raised> {
    use sparkles_runtime::notify::events::{MAX_BRANCHES, delta};
    use sparkles_runtime::notify::{Condition, Event, Severity, clear, raise, settings};

    let key = format!("memory.review.pending/{name}/scratch");
    let ds = st.get(name)?;
    let server_expiry = crate::mcp::http::conf(st)
        .filter(|m| !st.read_only && m.cfg.allow_update)
        .map(|m| m.cfg.scratch_ttl);
    let soon: Vec<Expiring> = match server_expiry {
        Some(default) => match expiring(st, &ds, default, now.timestamp_millis()) {
            Ok(all) => all.into_iter().filter(|b| b.ahead > 0).collect(),
            Err(e) => {
                // the condition stays as it is until a listing says otherwise
                tracing::warn!(target: "sparkles::mcp::branches", dataset = name, "the expiring scratch branches cannot be listed: {e}");
                return None;
            }
        },
        None => Vec::new(),
    };
    if soon.is_empty() {
        clear(st, &key);
        return None;
    }
    let memory = crate::assist::memory_settings(st, &ds);
    let cfg = settings(st);
    let repeat = memory
        .review
        .as_ref()
        .and_then(|r| r.repeat_every.as_deref())
        .and_then(crate::assist::duration_days)
        .map(delta)
        .unwrap_or_else(|| cfg.repeat());
    let notify_before = memory.scratch_branches.and_then(|s| s.notify_before);
    let n = soon.len();
    let first = &soon[0];
    let enc = |s: &str| {
        percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
    };
    let ev = Event {
        kind: "memory.review.pending",
        dataset: Some(name.to_string()),
        severity: Severity::Warning,
        title: format!("Scratch branches expire soon in {name}"),
        summary: format!(
            "{n} scratch branch{} in {name} with unmerged commits expire{} within {}. The first, {} of {}, expires at {}. Merge it, or clear its scratch mark to keep it.",
            if n == 1 { "" } else { "es" },
            if n == 1 { "s" } else { "" },
            notify_before.as_deref().unwrap_or("the warning window"),
            first.name,
            first.creator,
            sparkles::commit::rfc3339_ms(first.expires_ms),
        ),
        link: Some(format!("/ui/datasets/{}", enc(name))),
        data: json!({
            "expiring": soon.iter().take(MAX_BRANCHES).map(|b| b.json()).collect::<Vec<_>>(),
            "count": n,
            "notifyBefore": notify_before,
            "repeatEvery": memory.review.as_ref().and_then(|r| r.repeat_every.clone()).unwrap_or(cfg.repeat_every),
        }),
    };
    Some(raise(
        st,
        ev,
        Some(Condition {
            key,
            repeat: Some(repeat),
        }),
        now,
    ))
}

/// [`spawn_expiry`] with a cadence and a clock. After each pass the deleted branches go
/// to `passes`, if given.
pub fn spawn_expiry_with(
    st: Arc<AppState>,
    default: Option<Duration>,
    cadence: Cadence,
    clock: Clock,
    passes: Option<tokio::sync::mpsc::UnboundedSender<Vec<String>>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if matches!(cadence, Cadence::Adaptive) {
            // `serve` opens its datasets after the listener is bound, and a pass before
            // they are open would find none and leave the next one a minute away
            while st.phase() == crate::obs::Phase::Starting {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if st.phase() == crate::obs::Phase::Draining {
                return;
            }
        }
        let mut wait = match cadence {
            Cadence::Every(d) => d,
            Cadence::Adaptive => Duration::ZERO,
        };
        loop {
            tokio::time::sleep(wait).await;
            let (st, clock) = (st.clone(), clock.clone());
            let pass = tokio::task::spawn_blocking(move || {
                let gone = sweep(&st, default, clock());
                let next = match cadence {
                    Cadence::Every(d) => d,
                    Cadence::Adaptive => adaptive_wait(&st, default),
                };
                (gone, next)
            })
            .await;
            match pass {
                Ok((gone, next)) => {
                    wait = next;
                    if let Some(tx) = &passes {
                        let _ = tx.send(gone);
                    }
                }
                Err(e) => {
                    tracing::warn!(target: "sparkles::mcp::branches", "scratch branch expiry panicked: {e}");
                    wait = match cadence {
                        Cadence::Every(d) => d,
                        Cadence::Adaptive => Duration::from_secs(60),
                    };
                }
            }
        }
    })
}

/// Expire scratch branches for `sparkles mcp --loc`, which holds its datasets itself
/// and has no server task. One pass runs now, so branches that an earlier session
/// abandoned are gone before the first tool call, and `handle` runs a pass every
/// `every` while the session lasts. `default` is none, since stdio has no flag: only a
/// dataset's `memory.scratchBranches.ttl` sets one.
pub fn expire_for_stdio(
    st: &Arc<AppState>,
    handle: &tokio::runtime::Handle,
    every: Duration,
    clock: Clock,
    default_ttl: Option<Duration>,
    passes: Option<tokio::sync::mpsc::UnboundedSender<Vec<String>>>,
) -> Vec<String> {
    let gone = sweep(st, default_ttl, clock());
    let _enter = handle.enter();
    spawn_expiry_with(
        st.clone(),
        default_ttl,
        Cadence::Every(every),
        clock,
        passes,
    );
    gone
}

/// The expiry's counter in the Prometheus text format, when this server expires
/// scratch branches.
pub fn metrics(out: &mut String) {
    use std::fmt::Write;
    if !EXPIRING.load(Ordering::Relaxed) {
        return;
    }
    let _ = writeln!(
        out,
        "# HELP sparkles_mcp_scratch_branches_expired_total Scratch branches deleted because they were idle for longer than the dataset's scratch-branch TTL (--mcp-scratch-branch-ttl or memory.scratchBranches.ttl)."
    );
    let _ = writeln!(
        out,
        "# TYPE sparkles_mcp_scratch_branches_expired_total counter"
    );
    let _ = writeln!(
        out,
        "sparkles_mcp_scratch_branches_expired_total {}",
        EXPIRED.load(Ordering::Relaxed)
    );
}

/// The expiry counter (tests).
#[cfg(test)]
pub fn expired_total() -> u64 {
    EXPIRED.load(Ordering::Relaxed)
}

/// Keep the engine's specific refusal in the audit record, including for
/// gate failures whose public tool error has been redacted.
fn override_refusal(outcome: &sparkles::Result<MergeOutcome>) -> Option<&str> {
    match outcome {
        Err(error) => Some(error.code()),
        Ok(MergeOutcome::Conflicts(_)) => Some("merge-conflict"),
        Ok(MergeOutcome::UpToDate(_) | MergeOutcome::Merged(_)) => None,
    }
}

#[test]
fn gate_override_audit_preserves_the_refusal_code() {
    let missing = Err(Error::GateMissing("missing pinned suite".into()));
    assert_eq!(override_refusal(&missing), Some("gate-missing"));
}

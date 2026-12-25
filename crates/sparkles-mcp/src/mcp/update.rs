//! `sparql_update`: the one write tool. It is offered only when the operator turns it on
//! (`sparkles mcp --allow-update`, `serve --mcp-allow-update`), never on a read-only
//! server, and only to callers that may write to the dataset. LOAD is refused, the write
//! passes the dataset's write-time validation, and the commit carries a message. With
//! `dryRun` the update is previewed instead: it runs up to its commit, and the result
//! says what the commit would be (see `docs/specs/C15-write-previews.md`).
//!
//! The tool also applies RDF Patch in its text form (`patch` instead of `update`), as
//! `/{ds}/patch` does, with the caller's write grant on the `patch` endpoint. `ifHead`
//! makes either write conditional on the dataset's head, checked with the writer lock
//! held.

use super::Outcome;
use super::errors::ToolError;
use super::memory::policy::{QueueBinding, UpdateQueuePlan};
use super::render::{Prefixes, Terms};
use super::tools::{Tools, dataset_prefixes, parse};
use crate::auth::{Endpoint, Level, Principal};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use spargebra::{GraphUpdateOperation, SparqlParser};
use sparkles::commit::CommitKind;
use sparkles::guard::Precondition;
use sparkles::store::{PatchOptions, Snapshot};
use std::sync::Arc;
use std::time::Instant;

/// The longest update text, in characters.
const MAX_UPDATE_CHARS: usize = 1 << 20;

/// The most changed quads a dry run lists.
pub(super) const MAX_CHANGES: usize = 100;

/// Validate `dryRun` and `changes` preview arguments against [`MAX_CHANGES`].
pub(super) fn validate_dry_run_changes(
    dry_run: Option<bool>,
    default_dry_run: bool,
    changes: Option<usize>,
) -> Result<(bool, usize), ToolError> {
    let dry_run = dry_run.unwrap_or(default_dry_run);
    let changes = changes.unwrap_or(0);
    if changes > MAX_CHANGES {
        return Err(ToolError::bad_argument(format!(
            "changes must be at most {MAX_CHANGES}"
        )));
    }
    if changes > 0 && !dry_run {
        return Err(ToolError::bad_argument("changes needs dryRun"));
    }
    Ok((dry_run, changes))
}

/// Build dry-run preview options when `dry_run` is enabled.
pub(super) fn dry_run_options(dry_run: bool, changes: usize) -> Option<sparkles::preview::DryRun> {
    dry_run.then_some(sparkles::preview::DryRun {
        changes,
        ..Default::default()
    })
}

/// Require write access on both `dataset` and `endpoint`.
pub(super) fn require_write_access(
    p: &Principal,
    dataset: &str,
    endpoint: Endpoint,
) -> Result<(), ToolError> {
    if !p.can(dataset, Level::Write) || !p.can_at(dataset, endpoint, Level::Write) {
        return Err(ToolError::new(
            "forbidden",
            403,
            format!(
                "write access to the {} endpoint of dataset {dataset} required",
                endpoint.as_str(),
            ),
        )
        .hint("this caller may only read the dataset"));
    }
    Ok(())
}

/// Error returned when a write guard rejects a write for a caller with a restricted
/// graph view (which must not learn the guard's full-dataset findings).
pub(super) fn restricted_validation_failed(subject: &str) -> ToolError {
    ToolError::new(
        "validation-failed",
        422,
        format!("{subject} not conform to the dataset's validation guard; nothing was written"),
    )
}

/// Serialize the write guard's validation summary unless the caller is restricted to a
/// subset of graphs (the summary covers the whole dataset).
pub(super) fn validation_json(
    validation: Option<&sparkles::guard::ValidationSummary>,
    restricted: bool,
) -> Option<Value> {
    validation
        .filter(|_| !restricted)
        .and_then(|v| serde_json::to_value(v).ok())
}

/// Elapsed wall time since `t0` in milliseconds, rounded to microseconds.
pub(super) fn elapsed_ms(t0: Instant) -> f64 {
    (t0.elapsed().as_secs_f64() * 1e6).round() / 1000.0
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct UpdateArgs {
    dataset: Option<String>,
    update: Option<String>,
    message: Option<String>,
    timeout_seconds: Option<f64>,
    dry_run: Option<bool>,
    changes: Option<usize>,
    if_head: Option<u64>,
    patch: Option<String>,
}

/// The branch that an update of a caller is written to. Commit numbers repeat across
/// branches, so a head alone does not say which branch it was read on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WriteTarget {
    pub(super) branch: String,
    /// the id of the branch, or `None` for a review branch that the update creates
    pub(super) id: Option<String>,
}

impl WriteTarget {
    pub(super) fn existing(branch: &str, id: uuid::Uuid) -> Self {
        WriteTarget {
            branch: branch.to_string(),
            id: Some(id.to_string()),
        }
    }
}

/// Check that `head` is still commit `expected`, returning `PreconditionFailed` otherwise.
pub(super) fn check_if_head(head: &Snapshot, expected: u64) -> sparkles::Result<()> {
    if head.commit == expected {
        Ok(())
    } else {
        Err(sparkles::Error::PreconditionFailed(format!(
            "ifHead: the head of the dataset is commit {}, not {expected}",
            head.commit
        )))
    }
}

/// `ifHead`: the write goes ahead only while commit `expected` is the dataset's head.
/// The store checks it with the writer lock held, so that no other commit can come
/// between the check and the write, as for an HTTP `If-Match`.
pub(super) fn if_head(expected: u64) -> Precondition {
    Precondition::new(move |head: &Snapshot| check_if_head(head, expected))
}

/// Deletes the empty review branch a call created when the call writes nothing.
pub(super) struct CreatedQueueCleanup {
    main: Arc<crate::state::Dataset>,
    branch: String,
    id: uuid::Uuid,
    pub(super) armed: bool,
}

impl Drop for CreatedQueueCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self
            .main
            .dataset
            .delete_empty_branch_with_id(&self.branch, self.id)
            .is_ok()
        {
            let mut cached = self.main.branches.lock();
            if cached
                .get(&self.branch)
                .is_some_and(|d| d.store.branch_id() == self.id)
            {
                cached.remove(&self.branch);
            }
        }
    }
}

/// The dataset an update writes, and for an update held for review its approval queue.
pub(super) struct QueueTarget {
    pub(super) ds: Arc<crate::state::Dataset>,
    /// whether the review branch existed before the call
    pub(super) existed: bool,
    pub(super) binding: Option<QueueBinding>,
    pub(super) cleanup: Option<CreatedQueueCleanup>,
}

impl QueueTarget {
    /// The target of an update that no review policy redirects.
    pub(super) fn direct(ds: Arc<crate::state::Dataset>) -> Self {
        QueueTarget {
            ds,
            existed: false,
            binding: None,
            cleanup: None,
        }
    }
}

/// What the update parses to, as far as this tool cares.
enum Parsed {
    Update,
    /// at least one `LOAD` operation
    Load,
    /// a query (`sparql_query` runs those)
    Query,
    /// not parsed here: the engine reports the error with its own parser
    Unknown,
}

fn classify(u: &str, prefixes: &[(String, String)]) -> Parsed {
    let parser = || {
        let mut p = SparqlParser::new();
        for (k, v) in prefixes {
            p = p.with_prefix(k, v).ok()?;
        }
        Some(p)
    };
    let Some(p) = parser() else {
        return Parsed::Unknown;
    };
    match p.parse_update(u) {
        Ok(up) => {
            if up
                .operations
                .iter()
                .any(|op| matches!(op, GraphUpdateOperation::Load { .. }))
            {
                Parsed::Load
            } else {
                Parsed::Update
            }
        }
        Err(_) => match parser().map(|p| p.parse_query(u)) {
            Some(Ok(_)) => Parsed::Query,
            _ => Parsed::Unknown,
        },
    }
}

impl Tools<'_> {
    /// The review branch of `plan`, created when it does not exist and the call is not a
    /// preview. A preview of the first update reads `main`, where the branch would start.
    /// With `gone`, a missing branch is that error instead.
    pub(super) fn open_queue(
        &self,
        main_ds: &Arc<crate::state::Dataset>,
        plan: &UpdateQueuePlan,
        dry_run: bool,
        gone: Option<ToolError>,
        engine: &dyn Fn(sparkles::Error) -> ToolError,
    ) -> Result<QueueTarget, ToolError> {
        if self.call.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(engine(sparkles::Error::Cancelled));
        }
        let binding = |id| QueueBinding {
            main: main_ds.clone(),
            branch: plan.branch.clone(),
            id,
            creator: self.call.principal.id(),
            queue: plan.queue.clone(),
        };
        let open = |id| {
            self.server
                .state
                .branch_dataset_by_id(main_ds, &plan.branch, id)
                .map_err(engine)
        };
        if main_ds.store.branch_info(&plan.branch).is_ok() {
            let id = super::memory::policy::verify_queue_branch(
                main_ds,
                &plan.branch,
                &self.call.principal,
                &plan.queue,
            )?;
            return Ok(QueueTarget {
                ds: open(id)?,
                existed: true,
                binding: Some(binding(id)),
                cleanup: None,
            });
        }
        if let Some(e) = gone {
            return Err(e);
        }
        // Verify branch-creation grants and limits before either a first dry run
        // or a committing write so both see the same admission contract.
        self.check_can_create_scratch_branch(main_ds, &plan.branch)?;
        if dry_run {
            return Ok(QueueTarget::direct(main_ds.clone()));
        }
        let qb = super::memory::policy::ensure_queue_branch(
            self.server,
            self.call,
            main_ds,
            &plan.branch,
            plan.note.clone(),
            &plan.queue,
        )?;
        let cleanup = qb.created.then(|| CreatedQueueCleanup {
            main: main_ds.clone(),
            branch: plan.branch.clone(),
            id: qb.id,
            armed: true,
        });
        Ok(QueueTarget {
            ds: open(qb.id)?,
            existed: false,
            binding: Some(binding(qb.id)),
            cleanup,
        })
    }

    pub(super) fn sparql_update(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        self.update_on(args, None)
    }

    /// [`Tools::sparql_update`]. With `expected`, the update is written only when it goes
    /// to that branch, and is `precondition-failed` when the review policy or the branch
    /// changed meanwhile. The result then has the branch as `target`.
    pub(super) fn update_on(
        &self,
        args: Map<String, Value>,
        expected: Option<&WriteTarget>,
    ) -> Result<Outcome, ToolError> {
        let a: UpdateArgs = parse(args)?;
        let (text, is_patch) = match (&a.update, &a.patch) {
            (Some(u), None) => (u.as_str(), false),
            (None, Some(p)) => (p.as_str(), true),
            (Some(_), Some(_)) => {
                return Err(ToolError::bad_argument(
                    "give update (SPARQL Update) or patch (RDF Patch), not both",
                ));
            }
            (None, None) => {
                return Err(ToolError::bad_argument(
                    "update (SPARQL Update) or patch (RDF Patch) is required",
                ));
            }
        };
        let what = if is_patch { "patch" } else { "update" };
        if text.trim().is_empty() {
            return Err(ToolError::bad_argument(format!("{what} must not be empty")));
        }
        if text.chars().count() > MAX_UPDATE_CHARS {
            return Err(ToolError::bad_argument(format!(
                "{what} must be at most {MAX_UPDATE_CHARS} characters"
            )));
        }
        let timeout = self.timeout(a.timeout_seconds)?;
        let (dry_run, changes) = validate_dry_run_changes(a.dry_run, false, a.changes)?;
        let main_ds = self.dataset(a.dataset.as_deref())?;
        let plan = super::memory::policy::plan_update_redirect(self.server, &main_ds, self.call)?;
        let effective_call = plan
            .as_ref()
            .map(|p| super::memory::policy::call_on_branch(self.call, Some(&p.branch)));
        let auth_call = effective_call.as_ref().unwrap_or(self.call);
        let auth_tools = Tools {
            server: self.server,
            call: auth_call,
        };
        let p = &auth_call.principal;
        let endpoint = if is_patch {
            Endpoint::Patch
        } else {
            Endpoint::Update
        };
        require_write_access(p, &main_ds.name, endpoint)?;
        let message = self.commit_message(a.message.as_deref())?;
        let prefix_map = dataset_prefixes(&main_ds);
        let prefixes = Prefixes::new(&prefix_map);
        let names = prefixes.names();
        let ctx = auth_tools.ctx(&names, timeout.as_secs_f64());
        let target_branch = plan
            .as_ref()
            .map(|p| p.branch.as_str())
            .or(p.branch.as_deref())
            .unwrap_or(sparkles::branch::MAIN);
        let moved = |e: &WriteTarget| {
            ctx.engine(sparkles::Error::PreconditionFailed(format!(
                "the update goes to branch {target_branch}, which is not the branch {} that was read",
                e.branch
            )))
        };
        // before a review branch is created
        if let Some(e) = expected
            && e.branch != target_branch
        {
            return Err(moved(e));
        }
        let pv: Vec<(String, String)> = prefix_map
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !is_patch {
            match classify(text, &pv) {
                Parsed::Load => {
                    return Err(ToolError::new(
                        "load-disabled",
                        403,
                        "LOAD is disabled for MCP updates",
                    )
                    .hint("insert the data with INSERT DATA, or load files with the HTTP API"));
                }
                Parsed::Query => {
                    return Err(
                        ToolError::new("not-an-update", 400, "this is a SPARQL query")
                            .hint("use sparql_query"),
                    );
                }
                Parsed::Update | Parsed::Unknown => {}
            }
        }
        let t0 = Instant::now();
        let deadline = self.call.arrived + timeout;
        let mut opts = auth_tools
            .query_options(&main_ds.name, endpoint, false, deadline, &prefix_map)
            .map_err(|e| ctx.engine(e))?;
        // the engine refuses LOAD too, should the check above not have parsed the update
        opts.forbid_remote_load = true;
        opts.forbid_file_load = true;
        if plan.is_some() {
            if is_patch {
                // Reject RDF Patch syntax errors before allocating a review branch.
                let mut reader = sparkles::patch::PatchReader::text(text.as_bytes());
                let mut rows = 0usize;
                while reader.next_row().map_err(|e| ctx.engine(e))?.is_some() {
                    rows += 1;
                    if rows.is_multiple_of(1024) {
                        if self.call.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                            return Err(ctx.engine(sparkles::Error::Cancelled));
                        }
                        if Instant::now() >= deadline {
                            return Err(ctx.engine(sparkles::Error::Timeout));
                        }
                    }
                }
            } else {
                // Reject SPARQL Update syntax errors before allocating a review branch.
                sparkles::sparql::update::parse_update(text, &opts).map_err(|e| ctx.engine(e))?;
            }
        }
        let QueueTarget {
            ds: target_ds,
            existed: branch_existed,
            binding: queue_binding,
            cleanup: mut cleanup_guard,
        } = match &plan {
            Some(plan) => self.open_queue(
                &main_ds,
                plan,
                dry_run,
                // The branch that was read is gone, and a new one would not be that branch.
                expected.filter(|e| e.id.is_some()).map(&moved),
                &|e| ctx.engine(e),
            )?,
            None => QueueTarget::direct(main_ds.clone()),
        };
        if let Some(e) = expected {
            let created = plan.is_some() && (queue_binding.is_none() || cleanup_guard.is_some());
            let id = (!created).then(|| target_ds.store.branch_id().to_string());
            if e.id != id {
                return Err(moved(e));
            }
        }
        opts.write = sparkles::guard::WriteOptions {
            deadline: Some(deadline),
            cancel: Some(self.call.cancel.clone()),
            message: message.clone(),
            author: crate::http::author(&auth_call.principal),
            precondition: a.if_head.map(if_head),
            preview_as_new_branch: dry_run && plan.is_some() && !branch_existed,
            before_publish: queue_binding.as_ref().map(QueueBinding::publish_hook),
            graphs: opts.graphs.clone(),
            dry_run: dry_run_options(dry_run, changes),
            ..Default::default()
        };
        // a caller limited to some graphs learns that the guard refused, not its results
        let restricted = opts.graphs.is_some();
        let refused = |e: sparkles::Error| match e {
            sparkles::Error::Rejected(_) if restricted => {
                restricted_validation_failed(&format!("the {what} does"))
            }
            e => ctx.engine(e),
        };
        let preview_outcome = |p: &sparkles::preview::Preview| {
            let mut doc = preview_json(
                &target_ds.name,
                p,
                &prefixes,
                restricted,
                changes,
                elapsed_ms(t0),
            );
            if let Some(plan) = &plan {
                doc["notice"] = json!(plan.notice_dry_run);
                doc["reviewRequired"] = json!(true);
                doc["reviewBranch"] = json!(plan.branch);
                if branch_existed {
                    doc["branch"] = json!(plan.branch);
                }
            }
            Outcome::Structured(doc)
        };
        // (receipt, inserted, deleted, the patch's own counts)
        let (receipt, inserted, deleted, patch) = if is_patch {
            let po = PatchOptions {
                write: opts.write.clone(),
                binary: false,
            };
            match target_ds.store.apply_patch(text.as_bytes(), &po) {
                Err(sparkles::Error::DryRun(p)) => return Ok(preview_outcome(&p)),
                Err(e) => return Err(refused(e)),
                Ok(o) => {
                    let counts = json!({
                        "rows": o.rows,
                        "aborted": o.aborted,
                        "prevChecked": o.prev_checked,
                        "prefixesSet": o.prefixes_set,
                        "prefixesRemoved": o.prefixes_removed,
                    });
                    (o.receipt, o.inserted, o.deleted, Some(counts))
                }
            }
        } else {
            match sparkles::sparql::update::update_as(
                &target_ds.store,
                text,
                &opts,
                CommitKind::Update,
            ) {
                Err(sparkles::Error::DryRun(p)) => return Ok(preview_outcome(&p)),
                Err(e) => return Err(refused(e)),
                Ok(stats) => {
                    let Some(receipt) = stats.commit else {
                        return Err(ToolError::internal(&self.call.request_id));
                    };
                    (receipt, stats.inserted, stats.deleted, None)
                }
            }
        };
        if let Some(guard) = &mut cleanup_guard {
            guard.armed = false;
        }
        let mut out = write_outcome(
            &target_ds.name,
            &receipt,
            inserted,
            deleted,
            message.as_deref(),
            restricted,
            elapsed_ms(t0),
        );
        if let Some(counts) = patch {
            out["patch"] = counts;
        }
        if let Some(plan) = &plan {
            out["branch"] = json!(plan.branch);
            out["notice"] = json!(plan.notice_commit);
            out["reviewRequired"] = json!(true);
            out["reviewBranch"] = json!(plan.branch);
        }
        if expected.is_some() {
            out["target"] = json!(WriteTarget::existing(
                target_branch,
                target_ds.store.branch_id()
            ));
        }
        Ok(Outcome::Structured(out))
    }

    /// The commit message: the `message` argument, else the HTTP request's
    /// `Sparkles-Commit-Message` header, checked like the HTTP API's.
    pub(super) fn commit_message(&self, arg: Option<&str>) -> Result<Option<Arc<str>>, ToolError> {
        match arg {
            Some(m) => sparkles::annotations::validate_user_message(m)
                .map_err(|e| ToolError::bad_argument(format!("message: {e}"))),
            None => match &self.call.headers {
                Some(h) => crate::http::commit_message_header(h).map_err(ToolError::bad_argument),
                None => Ok(None),
            },
        }
    }
}

/// The result of a committed write of `sparql_update` and of a stored update's tool: the
/// commit's number, the changed counts and the commit message. The guard's validation
/// summary covers every graph, so a caller limited to some graphs (`restricted`) gets
/// none.
pub(super) fn write_outcome(
    dataset: &str,
    receipt: &sparkles::commit::Receipt,
    inserted: impl serde::Serialize,
    deleted: impl serde::Serialize,
    message: Option<&str>,
    restricted: bool,
    elapsed_ms: f64,
) -> Value {
    let mut out = json!({
        "dataset": dataset,
        "committed": receipt.committed,
        "commit": receipt.commit.seq,
        "inserted": inserted,
        "deleted": deleted,
        "elapsedMs": elapsed_ms,
    });
    if let Some(m) = message {
        out["message"] = json!(m);
    }
    if let Some(v) = validation_json(receipt.validation.as_deref(), restricted) {
        out["validation"] = v;
    }
    out
}

/// The result of a dry run: what the commit would be, its counts by graph, the first
/// `changes` changed quads as rendered terms, and the checks the write would meet. A
/// rejected or refused update is a result here, not a tool error, so that an agent can
/// read the findings and revise the update.
pub(super) fn preview_json(
    dataset: &str,
    p: &sparkles::preview::Preview,
    prefixes: &Prefixes,
    restricted: bool,
    changes: usize,
    elapsed_ms: f64,
) -> Value {
    let c = p.receipt_commit();
    let mut terms = Terms::new(prefixes, 500);
    let mut out = json!({
        "dataset": dataset,
        "dryRun": true,
        "committed": false,
        "wouldCommit": p.commit.is_some(),
        "outcome": p.outcome().name(),
        "head": p.head.seq,
        "commit": c.seq,
        "inserted": if p.commit.is_some() { c.inserted } else { 0 },
        "deleted": if p.commit.is_some() { c.deleted } else { 0 },
        "graphs": p.graphs.iter().map(|g| {
            let name = match &g.graph {
                oxrdf::GraphName::DefaultGraph => Value::Null,
                oxrdf::GraphName::NamedNode(n) => json!(terms.term(&oxrdf::Term::NamedNode(n.clone()))),
                oxrdf::GraphName::BlankNode(b) => json!(b.to_string()),
            };
            json!({ "graph": name, "inserted": g.inserted, "deleted": g.deleted })
        }).collect::<Vec<_>>(),
        "storage": if p.storage.refused.is_some() { "refused" } else { "fits" },
        "elapsedMs": elapsed_ms,
    });
    if let Some(m) = &p.message {
        out["message"] = json!(m.as_ref());
    }
    if let Some(total) = p.changes_total.filter(|_| changes > 0) {
        let rows: Vec<Value> = p
            .changes
            .iter()
            .take(changes)
            .map(|(op, q)| {
                let mut line = format!(
                    "{} {} {} {}",
                    op.sign(),
                    terms.term(&q.subject.clone().into()),
                    terms.term(&oxrdf::Term::NamedNode(q.predicate.clone())),
                    terms.term(&q.object),
                );
                match &q.graph_name {
                    oxrdf::GraphName::DefaultGraph => {}
                    oxrdf::GraphName::NamedNode(n) => {
                        line.push(' ');
                        line.push_str(&terms.term(&oxrdf::Term::NamedNode(n.clone())));
                    }
                    oxrdf::GraphName::BlankNode(b) => {
                        line.push(' ');
                        line.push_str(&b.to_string());
                    }
                }
                json!(line)
            })
            .collect();
        out["changes"] = json!({
            "total": total,
            "truncated": (rows.len() as u64) < total,
            "quads": rows,
        });
    }
    if let Some(v) = validation_json(p.validation.as_deref(), restricted) {
        out["validation"] = v;
    }
    match p.outcome() {
        sparkles::preview::Outcome::Rejected if restricted => {
            out["error"] = json!(
                "the update does not conform to the dataset's validation guard; it would not be committed"
            );
        }
        _ => {
            if let Some(e) = p.error() {
                out["error"] = json!(e);
            }
        }
    }
    out["prefixes"] = json!(terms.used());
    out
}

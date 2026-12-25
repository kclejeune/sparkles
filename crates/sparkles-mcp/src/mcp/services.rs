//! Dataset tools. Inspection always uses the authenticated caller's grants.
use super::Outcome;
use super::errors::ToolError;
use super::schemas::{ToolDef, any_val, input_obj, obj};
use super::tools::{Tools, evidence_bytes, parse};
use crate::auth::{Endpoint, Level};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sparkles::jobs::{ListFilter, Submission};
use uuid::Uuid;

pub(super) const NAMES: &[&str] = &[
    "list_views",
    "read_view",
    "watch_query",
    "put_view",
    "rebuild_view",
    "delete_view",
    "list_jobs",
    "get_job",
    "submit_job",
    "cancel_job",
    "list_deliveries",
    "list_recurring_jobs",
    "put_recurring_job",
    "pause_recurring_job",
    "delete_recurring_job",
    "get_query_reasoning",
    "set_query_reasoning",
    "get_gate",
    "set_gate",
    "gate_runs",
];

pub(super) fn definitions() -> Vec<ToolDef> {
    let inputs = [
        ("List readable incremental views", input_obj("")),
        (
            "Read the current rows of a table view",
            input_obj("name").strs("name cursor").ints("maxRows offset"),
        ),
        (
            "Watch a query in this session and return a live resource URI",
            input_obj("query").strs("query").ints("after"),
        ),
        (
            "Define an incremental view",
            input_obj("name view").strs("name").p("view", obj()),
        ),
        (
            "Rebuild an incremental view",
            input_obj("name").strs("name"),
        ),
        ("Delete an incremental view", input_obj("name").strs("name")),
        (
            "List redacted job runs visible to the caller",
            input_obj("").strs("definition state").ints("limit cursor"),
        ),
        (
            "Read a redacted job run by UUID",
            input_obj("run").strs("run"),
        ),
        (
            "Submit a job to a registered definition",
            input_obj("definition idempotencyKey payload")
                .strs("definition idempotencyKey")
                .p("payload", any_val())
                .strs("checkpoint message")
                .a(
                    "inputs",
                    input_obj("branchId seq").strs("branchId").ints("seq"),
                ),
        ),
        ("Cancel a job by UUID", input_obj("run").strs("run")),
        (
            "List delivery records after a delivery UUID",
            input_obj("").strs("after").ints("limit"),
        ),
        ("List recurring jobs", input_obj("")),
        (
            "Set a recurring job definition",
            input_obj("name schedule").strs("name").p("schedule", obj()),
        ),
        (
            "Pause or resume a recurring job",
            input_obj("name paused").strs("name").bools("paused"),
        ),
        ("Delete a recurring job", input_obj("name").strs("name")),
        ("Read the dataset query reasoning policy", input_obj("")),
        (
            "Set the query reasoning policy or pass null to clear it",
            input_obj("setting").p("setting", obj().nullable()),
        ),
        (
            "Read required gate suites on a branch",
            input_obj("branch").strs("branch"),
        ),
        (
            "Pin required gate suites on a branch",
            input_obj("branch suites").strs("branch").str_arrs("suites"),
        ),
        (
            "Read a page of merge gate runs",
            input_obj("branch").strs("branch").ints("limit after"),
        ),
    ];
    NAMES
        .iter()
        .zip(inputs)
        .map(|(&name, (description, input))| {
            let input = input.with_dataset();
            if super::branches::WRITE_TOOLS.contains(&name) {
                ToolDef::write(name, description, description, input, obj(), true)
            } else {
                ToolDef::read_in(name, description, description, input)
            }
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Args {
    view: Option<sparkles::incr::ViewDef>,
    dataset: Option<String>,
    name: Option<String>,
    branch: Option<String>,
    suites: Option<Vec<String>>,
    limit: Option<usize>,
    after: Option<Value>,
    cursor: Option<Value>,
    state: Option<sparkles::jobs::State>,
    definition: Option<String>,
    idempotency_key: Option<String>,
    payload: Option<Value>,
    checkpoint: Option<String>,
    message: Option<String>,
    #[serde(default)]
    inputs: Vec<sparkles::branch::CommitRef>,
    run: Option<Uuid>,
    schedule: Option<sparkles::jobs::RecurringDefinition>,
    paused: Option<bool>,
    setting: Option<sparkles::reasoning::QuerySetting>,
    query: Option<String>,
    max_rows: Option<u64>,
    offset: Option<u64>,
}

fn missing() -> ToolError {
    ToolError::bad_argument("missing required argument")
}
fn forbidden() -> ToolError {
    ToolError::new("forbidden", 403, "insufficient dataset access")
}
fn optional<T: serde::de::DeserializeOwned>(v: Option<Value>) -> Result<Option<T>, ToolError> {
    v.map(|v| serde_json::from_value(v).map_err(|e| ToolError::bad_argument(e.to_string())))
        .transpose()
}

impl Tools<'_> {
    pub(super) fn service(&self, op: &str, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        let def = self
            .server
            .tools()
            .iter()
            .find(|t| t.name == op)
            .ok_or_else(forbidden)?;
        if args
            .keys()
            .any(|k| def.input["properties"].get(k).is_none())
        {
            return Err(ToolError::bad_argument("unknown argument"));
        }
        for key in def.input["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !args.contains_key(key) {
                return Err(missing());
            }
        }
        let a: Args = parse(args)?;
        let st = &self.server.state;
        let p = &self.call.principal;
        let ds = self.dataset(a.dataset.as_deref())?;
        let name = &ds.name;
        let write = super::branches::WRITE_TOOLS.contains(&op);
        if !st.access_current(p) || write && (st.read_only || !self.cfg().allow_update) {
            return Err(forbidden());
        }
        let ctl = self
            .server
            .call_control(self.call)
            .map_err(|e| self.server.call_error(self.call, e))?;
        let error = |e| self.server.call_error(self.call, e);
        let admin = || {
            if p.can(name, Level::Admin) && !p.restricted(name) {
                Ok(())
            } else {
                Err(forbidden())
            }
        };
        // Mirror the HTTP route's whole-dataset and endpoint checks. A graph
        // filter cannot redact rule text or the setting's input graph names.
        match op {
            "get_query_reasoning" => {
                self.read_endpoint(name, Endpoint::Info)?;
                if p.view(name, Endpoint::Info).is_some() {
                    return Err(forbidden());
                }
            }
            "list_jobs" | "get_job" => self.read_endpoint(name, Endpoint::Query)?,
            _ => {}
        }
        let jobs = ds.dataset.jobs();
        let caller = sparkles_runtime::jobs::caller(st, name, p);
        let run = || a.run.ok_or_else(missing);
        let key = || a.name.as_deref().ok_or_else(missing);
        let limit = a.limit.unwrap_or(100).min(self.cfg().max_rows);
        let definition_ok = |def: &str| {
            if jobs
                .settings()
                .map_err(error)?
                .settings
                .definitions
                .get(def)
                .is_some_and(|d| d.kind == sparkles::jobs::KIND_GIT_IMPORT)
            {
                return Err(forbidden());
            }
            Ok(())
        };
        let out = match op {
            "list_views" | "read_view" | "watch_query" => {
                self.read_endpoint(name, Endpoint::Query)?;
                let reader = p.view_reader(name).ok_or_else(forbidden)?;
                let views = ds.dataset.views();
                if op == "watch_query" {
                    return self.watch(&ds, a.query.ok_or_else(missing)?, optional(a.after)?);
                }
                if op == "read_view" {
                    let view = key()?;
                    if !views
                        .authorize(view, reader.as_ref(), sparkles::incr::ViewOp::Read)
                        .map_err(error)?
                        .allowed()
                    {
                        return Err(forbidden());
                    }
                    let (info, true) = views
                        .get_readable(view, reader.as_ref())
                        .ok_or_else(forbidden)?
                    else {
                        return Err(forbidden());
                    };
                    // SERVICE rechecks containment on the definition it actually reads.
                    let columns = info
                        .columns
                        .iter()
                        .map(|c| {
                            oxrdf::Variable::new(c)
                                .map(|v| v.to_string())
                                .map_err(|_| ToolError::bad_argument("invalid view column"))
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    if columns.is_empty() {
                        return Err(ToolError::new("view-not-ready", 409, "view has no columns"));
                    }
                    let query = format!(
                        "PREFIX view: <urn:x-sparkles:view#> SELECT * WHERE {{ SERVICE view:read {{ [] view:name {} ; view:bind {} }} }}",
                        oxrdf::Literal::new_simple_literal(view),
                        columns.join(", ")
                    );
                    let args = json!({"dataset":name,"query":query,"maxRows":a.max_rows,"offset":a.offset,"cursor":a.cursor});
                    return self.run_sparql(
                        parse(args.as_object().unwrap().clone())?,
                        Default::default(),
                    );
                }
                let visible=views.list_readable(reader.as_ref()).into_iter().filter(|(_,ok)|*ok)
                    .map(|(v,_)|json!({"name":v.name,"columns":v.columns,"commit":v.commit,"rows":v.rows})).collect::<Vec<_>>();
                json!({"dataset":name,"views":visible})
            }
            "put_view" | "rebuild_view" | "delete_view" => {
                admin()?;
                let view = key()?;
                let views = &ds.dataset.inner_state().views;
                // Check both the replacement and the existing definition under the catalog lock.
                let authorize = |def: &sparkles::incr::ViewDef| {
                    if def.branches.iter().all(|b| {
                        if b.contains('*') {
                            p.admin_every_branch(name)
                        } else {
                            p.can(&crate::auth::on_branch(name, b), Level::Admin)
                        }
                    }) {
                        Ok(())
                    } else {
                        Err(sparkles::incr::error(
                            "view-access",
                            "view management requires admin on every selected branch",
                        ))
                    }
                };
                let result = match op {
                    "put_view" => {
                        let mut def = a.view.ok_or_else(missing)?;
                        authorize(&def).map_err(error)?;
                        if def.principal.is_none()
                            && !p.is_local()
                            && (def.branches.iter().any(|b| b != sparkles::branch::MAIN)
                                || p.view(name, Endpoint::Query).is_some())
                        {
                            if p.kind != crate::auth::Kind::User {
                                return Err(forbidden());
                            }
                            def.principal = Some(p.name.to_string());
                        }
                        let info = views
                            .put_authorized(&ds.store, view, def, authorize)
                            .map_err(error)?;
                        sparkles_runtime::http::views_ctx::declassified(
                            name,
                            view,
                            &info.definition,
                            p,
                        );
                        json!({ "view": info })
                    }
                    "rebuild_view" => {
                        views.rebuild_authorized(view, authorize).map_err(error)?;
                        json!({"rebuilt":view})
                    }
                    _ => {
                        views
                            .remove(&ds.store, view, false, authorize)
                            .map_err(error)?;
                        json!({"deleted":view})
                    }
                };
                tracing::info!(target:"sparkles::audit",event=op,principal=%p.id(),dataset=%name,view);
                result
            }
            "get_query_reasoning" | "set_query_reasoning" => {
                if write {
                    admin()?;
                    if let Some(s) = &a.setting {
                        s.validate().map_err(error)?;
                    }
                    if !st
                        .settings
                        .write_query_reasoning(&self.server.state, &ds, a.setting, &p.id())
                        .map_err(error)?
                    {
                        return Err(ToolError::new(
                            "locked",
                            409,
                            "query reasoning policy is locked",
                        ));
                    }
                }
                json!({"dataset":name,"setting":ds.dataset.query_reasoning()})
            }
            "get_gate" | "set_gate" | "gate_runs" => {
                let b = a.branch.ok_or_else(missing)?;
                let branch = p.clone().on_branch(Some(&b));
                if !branch.can(name, if write { Level::Admin } else { Level::Read })
                    || branch.restricted(name)
                {
                    return Err(forbidden());
                }
                if op == "gate_runs" {
                    use sparkles::gate::merge::{MAX_RUNS_PAGE, Staleness, runs_page};
                    if limit == 0 || limit > MAX_RUNS_PAGE {
                        return Err(ToolError::bad_argument("invalid page size"));
                    }
                    let store = ds.store.branch(&b).map_err(error)?;
                    let snap = store.snapshot();
                    let cancel = Some(self.call.cancel.as_ref());
                    let page = runs_page(
                        &snap,
                        &store.branch_id().to_string(),
                        optional(a.after)?,
                        limit,
                        ctl.deadline,
                        cancel,
                    )
                    .map_err(error)?;
                    let mut stale = Staleness::new(&snap, Some(&ds.queries), ctl.deadline, cancel);
                    let runs = page
                        .runs
                        .into_iter()
                        .map(|r| {
                            let changed = stale.of(&r)?;
                            Ok(r.into_json(Some(&changed)))
                        })
                        .collect::<sparkles::Result<Vec<_>>>()
                        .map_err(error)?;
                    json!({"dataset":name,"branch":b,"runs":runs,"next":page.next})
                } else {
                    let suites = if write {
                        let wo = sparkles::guard::WriteOptions {
                            cancel: Some(self.call.cancel.clone()),
                            deadline: ctl.deadline,
                            ..Default::default()
                        };
                        let suites = sparkles::gate::merge::require_with(
                            &ds.store,
                            &b,
                            &a.suites.ok_or_else(missing)?,
                            &wo,
                        )
                        .map_err(error)?;
                        tracing::info!(target:"sparkles::audit",event="gate_set",principal=%p.id(),dataset=%name,branch=%b,suites=?suites);
                        suites
                    } else {
                        ds.store.required_suites(&b).map_err(error)?
                    };
                    crate::http::branches::gate_json_of(
                        &b,
                        &ds.store,
                        &suites,
                        ctl.deadline,
                        Some(&self.call.cancel),
                    )
                    .map_err(error)?
                }
            }
            "list_jobs" => json!(
                jobs.list_page(
                    &ListFilter {
                        state: a.state,
                        definition: a.definition,
                        limit: Some(limit)
                    },
                    &caller,
                    optional(a.cursor)?
                )
                .map_err(error)?
            ),
            "get_job" => json!({"job":jobs.get(run()?,&caller).map_err(error)?}),
            "submit_job" | "cancel_job" => {
                if !p.can_at(name, Endpoint::Update, Level::Write) {
                    return Err(forbidden());
                }
                if op == "cancel_job" {
                    json!(jobs.cancel(run()?, &caller).map_err(error)?)
                } else {
                    let def = a.definition.ok_or_else(missing)?;
                    if sparkles_runtime::jobs::durable_principal(st, caller.principal.as_str())
                        .is_none()
                    {
                        return Err(forbidden());
                    }
                    definition_ok(&def)?;
                    #[cfg(feature = "ontology")]
                    sparkles_runtime::jobs::classify::check_submission(st, &ds, name, &def, p)
                        .map_err(super::errors::from_api)?;
                    let mut s = Submission::new(
                        &def,
                        a.payload.unwrap_or_default(),
                        &a.idempotency_key.ok_or_else(missing)?,
                    );
                    s.message = a.message;
                    s.checkpoint = a.checkpoint;
                    s.inputs = a.inputs;
                    json!(
                        jobs.submit_with_delivery_authority(
                            &s,
                            &caller,
                            sparkles_runtime::jobs::has_durable_identity(p)
                        )
                        .map_err(error)?
                    )
                }
            }
            "list_deliveries" => {
                json!({"deliveries":jobs.deliveries(optional(a.after)?,limit,&caller).map_err(error)?})
            }
            "list_recurring_jobs" => json!({"recurring":jobs.recurring(&caller).map_err(error)?}),
            "put_recurring_job" => {
                admin()?;
                let schedule = a.schedule.ok_or_else(missing)?;
                definition_ok(&schedule.definition)?;
                json!(
                    jobs.put_recurring(key()?, &schedule, &caller)
                        .map_err(error)?
                )
            }
            "pause_recurring_job" => json!(
                jobs.pause_recurring(key()?, a.paused.ok_or_else(missing)?, &caller)
                    .map_err(error)?
            ),
            "delete_recurring_job" => {
                jobs.delete_recurring(key()?, &caller).map_err(error)?;
                json!({"deleted":true})
            }
            _ => return Err(missing()),
        };
        if !write && !st.access_current(p) {
            return Err(forbidden());
        }
        evidence_bytes(&out, self.cfg().max_bytes, &self.ctx(&[], 0.0))?;
        Ok(Outcome::Structured(out))
    }
}

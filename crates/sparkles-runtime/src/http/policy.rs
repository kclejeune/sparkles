//! Router policy runs after authentication and before admission. A body-aware
//! action retains its handler's authorization and writer checks.
use super::{
    ApiError,
    catalog::{self, Action, BranchSelector, CATALOG, Case, Effect, Resolver, Rule, Selector},
};
use crate::{
    config::{Domain, Operation, Refusal, Registry},
    state::AppState,
};
use axum::{
    extract::{MatchedPath, Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::sync::Arc;

fn domain(a: &Action) -> Domain {
    match a.effect {
        Effect::ConfigServerCatalog => Domain::Sources,
        Effect::ConfigServerBackups => Domain::Backup,
        Effect::ConfigServerSecrets => Domain::Secrets,
        Effect::ConfigDatasetReplication => Domain::Replication,
        Effect::Auth => Domain::Tokens,
        _ => Domain::Settings,
    }
}

fn check(st: &AppState, a: &Action, scope: Domain) -> Result<(), Refusal> {
    check_rules(st, a.read_only, a.lock_config, scope)
}

fn check_rules(st: &AppState, read_only: Rule, lock: Rule, scope: Domain) -> Result<(), Refusal> {
    if st.read_only
        && (read_only == Rule::Deny
            || (matches!(read_only, Rule::OptInPreview | Rule::OptInPreviewOnly)
                && !st.allow_dry_runs))
    {
        return Err(Refusal::ServerReadOnly);
    }
    if lock == Rule::Deny {
        let r = registry(st);
        // Backup files and replication declarations own individual entries.
        // Their writers check the selected entry again under the edit lock.
        if r.lock_config || !matches!(scope, Domain::Backup | Domain::Replication) {
            r.check(Operation::Config(scope))?;
        }
    }
    Ok(())
}
/// Check the policy of a resolved body after the handler has verified its grant.
pub fn resolved(st: &AppState, resolver: Resolver, effect: Effect) -> Result<(), ApiError> {
    for case in &CATALOG.resolvers[&resolver] {
        if let Case::Resolved {
            effect: selected,
            read_only,
            lock_config,
            ..
        } = case
            && *selected == effect
        {
            return check_rules(st, *read_only, *lock_config, Domain::Settings).map_err(Into::into);
        }
    }
    Err(super::err(
        StatusCode::INTERNAL_SERVER_ERROR,
        "missing operation policy",
    ))
}

fn registry(st: &AppState) -> Registry {
    let mut r = crate::reload::request_generation(st)
        .registry
        .clone()
        .unwrap_or_else(|| st.config_registry.clone());
    r.read_only = st.read_only;
    r.lock_config = st.config_registry.lock_config;
    r
}
fn config_domain(binding: &catalog::Binding, action: &Action) -> Option<Domain> {
    if binding.template.contains("/replication/") && action.effect == Effect::Operational {
        return Some(Domain::Replication);
    }
    if action.lock_config == Rule::Deny || action.effect == Effect::Auth {
        return Some(domain(action));
    }
    None
}

fn config_actions() -> impl Iterator<Item = (&'static str, &'static Action, Domain)> {
    CATALOG.bindings.iter().filter_map(|b| {
        let a = &CATALOG.actions[&b.action_id];
        let scope = config_domain(b, a)?;
        catalog::enabled(&b.feature_gate).then_some((b.action_id.as_str(), a, scope))
    })
}

pub fn locked(st: &AppState) -> Vec<Domain> {
    let mut r = registry(st);
    // Ownership is independent of the server's read-only mode. An individually
    // declared upstream or repository does not lock unrelated entries.
    r.read_only = false;
    let actions: std::collections::BTreeSet<_> = config_actions()
        .filter_map(|(_, a, d)| (a.lock_config == Rule::Deny).then_some(d))
        .chain([Domain::Connections, Domain::Models])
        .collect();
    Domain::SECTIONS
        .into_iter()
        .map(|(_, d)| d)
        .chain([Domain::Secrets, Domain::Tokens])
        .filter(|d| {
            r.lock_config
                || (actions.contains(d)
                    && !matches!(d, Domain::Backup | Domain::Replication)
                    && r.check(Operation::Config(*d)).is_err())
        })
        .collect()
}

pub fn capabilities(st: &AppState) -> Value {
    let r = registry(st);
    let describe = |id: &str, a: &Action, scope: Domain, write: bool| {
        let reason = check(st, a, scope).err();
        json!({
            "action": id, "permission": a.auth.permission,
            "domain": scope, "owner": r.owner(scope),
            "writable": write && reason.is_none(), "reason": reason
        })
    };
    let mut operations = serde_json::Map::new();
    for (id, a, scope) in config_actions() {
        operations.insert(id.to_owned(), describe(id, a, scope, true));
    }
    let mut server = serde_json::Map::new();
    for (name, scope) in SERVER_KINDS {
        let mut methods = serde_json::Map::new();
        for b in &CATALOG.bindings {
            if b.template == "/api/v1/server/settings/{kind}" {
                let a = &CATALOG.actions[&b.action_id];
                methods.insert(
                    b.method.clone(),
                    describe(&b.action_id, a, scope, b.method != "GET"),
                );
            }
        }
        server.insert(name.to_owned(), json!({"methods": methods}));
    }
    let mut methods = serde_json::Map::new();
    for (name, k) in &CATALOG.dataset_settings {
        if !k.discoverable || !catalog::enabled(&k.feature_gate) {
            continue;
        }
        let mut ops = serde_json::Map::new();
        for (m, id) in &k.methods {
            let a = &CATALOG.actions[id];
            ops.insert(m.clone(), describe(id, a, domain(a), m != "GET"));
        }
        methods.insert(name.clone(), json!({"layered":k.layered,"methods":ops}));
    }
    json!({
        "version": 1, "generation": crate::reload::request_generation(st).number,
        "lockConfig": r.lock_config, "owners": r.owners(), "locked": locked(st),
        "operations": operations, "serverSettings": server, "datasetSettings": methods
    })
}

const SERVER_KINDS: [(&str, Domain); 5] = [
    ("models", Domain::Models),
    ("connections", Domain::Connections),
    ("notifications", Domain::Settings),
    ("outbound", Domain::Settings),
    ("registries", Domain::Settings),
];

fn decide(st: &AppState, req: &Request) -> Result<(), ApiError> {
    let Some(route) = req.extensions().get::<MatchedPath>().map(|m| m.as_str()) else {
        return Ok(());
    };
    if req.method() == Method::OPTIONS {
        return Ok(());
    }
    let Some(b) = catalog::binding(route, req.method()) else {
        if catalog::dataset_settings_route(route)
            || catalog::ROUTES.iter().any(|(r, _)| *r == route)
        {
            return Err(super::err(
                StatusCode::METHOD_NOT_ALLOWED,
                "unsupported method",
            ));
        }
        return Ok(());
    };
    let kind = percent_encoding::percent_decode_str(
        req.uri().path().rsplit('/').next().unwrap_or_default(),
    )
    .decode_utf8_lossy();
    if b.template == catalog::SETTINGS
        && !CATALOG
            .dataset_settings
            .get(kind.as_ref())
            .is_some_and(|s| catalog::enabled(&s.feature_gate))
    {
        return Err(super::err_code(
            StatusCode::NOT_FOUND,
            "unknown-kind",
            "unknown settings kind",
        ));
    }
    let a = catalog::action(route, req.method(), req.uri()).ok_or_else(|| {
        super::err(
            StatusCode::METHOD_NOT_ALLOWED,
            "unsupported settings method",
        )
    })?;
    let scope = if route == "/api/v1/server/settings/{kind}" {
        SERVER_KINDS
            .into_iter()
            .find_map(|(name, scope)| (name == kind).then_some(scope))
            .ok_or_else(|| {
                super::err_code(
                    StatusCode::NOT_FOUND,
                    "unknown-kind",
                    "unknown server settings kind",
                )
            })?
    } else {
        domain(a)
    };
    // These routes admit callers who can see any branch. Resolve the actual
    // branch before disclosing whether configuration is locked.
    if a.effect == Effect::ConfigDatasetBranches {
        use crate::auth::{Level, Principal, routes::path_param};
        let p = req
            .extensions()
            .get::<Principal>()
            .ok_or_else(|| ApiError::internal("missing principal"))?;
        let ds = path_param(route, req.uri(), "{ds}")
            .ok_or_else(|| ApiError::bad_request("missing dataset"))?;
        if b.action_id == "setGate" {
            let branch = path_param(route, req.uri(), "{name}")
                .ok_or_else(|| ApiError::bad_request("missing branch"))?;
            super::branches::check(p, &ds, &branch, Level::Admin, None)?;
            super::branches::whole(p, &ds, &branch)?;
        } else {
            super::branches::check(p, &ds, sparkles::branch::MAIN, Level::Admin, None)?;
        }
    }
    if a.resolve == Some(Resolver::Bundle) {
        resolved(st, Resolver::Bundle, Effect::DataWrite)?;
    }
    if a.resolve == Some(Resolver::Ingest) {
        resolved(st, Resolver::Ingest, Effect::Operational)?;
    }
    if super::branches::current().is_some_and(|branch| branch != sparkles::branch::MAIN)
        && matches!(a.branch, BranchSelector::None | BranchSelector::Main)
    {
        return Err(super::err_code(
            StatusCode::BAD_REQUEST,
            "invalid-branch",
            "this operation does not take a branch",
        ));
    }
    if let Some(q) = req.uri().query() {
        let mut dry = None;
        for (key, value) in form_urlencoded::parse(q.as_bytes()) {
            match key.as_ref() {
                "at" if !a
                    .history
                    .iter()
                    .any(|s| matches!(s, Selector::At | Selector::PinAt))
                    && a.resolve != Some(Resolver::Root) =>
                {
                    if a.effect == Effect::DataWrite {
                        return Err(super::err_code(
                            StatusCode::BAD_REQUEST,
                            "at-on-write",
                            "writes cannot target a past state",
                        ));
                    }
                    return Err(ApiError::bad_request("this operation does not take at"));
                }
                "dryRun"
                    if value == "estimate"
                        && (route.ends_with("/data")
                            || route.ends_with("/upload")
                            || route == "/{ds}")
                        && matches!(*req.method(), Method::POST | Method::PUT) => {}
                // Stored updates parse this flag inside their audit scope.
                "dryRun" if a.resolve == Some(Resolver::Stored) => {}
                "dryRun" => {
                    let flag = super::dry_run::flag(&value, "dryRun")?;
                    if dry.replace(flag).is_some_and(|old| old != flag) || !a.dry_run {
                        return Err(ApiError::bad_request("unsupported or conflicting dryRun"));
                    }
                }
                _ => {}
            }
        }
    }
    if let Err(reason) = check(st, a, scope) {
        if matches!(
            b.action_id.as_str(),
            "putView" | "deleteView" | "rebuildView"
        ) && let Some(p) = req.extensions().get::<crate::auth::Principal>()
            && let Some(ds) = crate::obs::ds_param(Some(route), req.uri())
            && let Some(name) = req.uri().path().split('/').nth(6)
        {
            let view = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
            super::views::manage_refused(
                &ds,
                &view,
                p,
                if reason == Refusal::ServerReadOnly {
                    "read-only"
                } else {
                    "locked-by-config"
                },
            );
        }
        return Err(reason.into());
    }
    Ok(())
}
pub async fn guard(State(st): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    if let Err(error) = decide(&st, &req) {
        let mut response = error.into_response();
        let id = req
            .headers()
            .get(&crate::obs::X_REQUEST_ID)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        super::add_request_id(&mut response, id);
        return response;
    }
    next.run(req).await
}

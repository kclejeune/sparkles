//! The watch routes: `GET` and `POST /api/v1/server/watches`, `DELETE /api/v1/server/watches/{id}`,
//! `GET /api/v1/server/watches/{id}/matches` and `POST /api/v1/server/watches/{id}/seen`.
//!
//! Every route answers only the caller's own watches, and only those whose graph the
//! caller can read now on the watch's branch, with its token scopes and its
//! branch-qualified grants, so a token limited to one dataset sees nothing of another.
//! A match is listed only while the caller's triple protections hide no more of the
//! graph than they hid when it was made ([`Sight::shows`]).

use super::{Match, NewWatch, Owner, Refusal, Scope, Watch};
use crate::auth::{Endpoint, Level, Principal};
use crate::http::{ApiError, ApiResult, blocking, err_code};
use crate::state::{AppState, Dataset};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sparkles::access::TripleRules;
use std::sync::Arc;

type St = State<Arc<AppState>>;

/// The most matches one answer lists.
const MAX_LIMIT: usize = 200;
/// The deepest depth limit a watch with a subtree takes.
const MAX_DEPTH: u32 = 1_000;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/server/watches", get(list).post(create))
        .route("/api/v1/server/watches/{id}", axum::routing::delete(remove))
        .route("/api/v1/server/watches/{id}/matches", get(matches))
        .route("/api/v1/server/watches/{id}/seen", post(seen))
}

/// What a principal sees of a watched graph through the history endpoint.
#[derive(Clone, Debug, Default)]
pub struct Sight {
    /// the triple protections that hide some of the graph's quads, which decide each
    /// quad by its predicate alone
    pub rules: Option<Arc<TripleRules>>,
    /// a digest of what `rules` hide in the graph, `None` exactly when `rules` is
    pub view: Option<String>,
    /// the principal reads every quad of the dataset, in queries as in the history, as
    /// a read of the kept classification needs
    pub everything: bool,
}

impl Sight {
    /// Whether a reader with this sight may see `m`: it hides nothing of the graph, or
    /// just what was hidden when the match was made. A match made with more shown may
    /// tell of a hidden change, so it is withheld, and one that rests on the kept
    /// classification is shown only to a reader of everything.
    pub fn shows(&self, m: &Match) -> bool {
        (self.view.is_none() || self.view == m.view) && (self.everything || !m.inferred)
    }

    fn of_everything(everything: bool) -> Sight {
        Sight {
            everything,
            ..Default::default()
        }
    }
}

/// Why a principal's changes to a graph cannot be followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blind {
    /// it does not read the graph
    Unreadable,
    /// the change feed refuses its view, since what the view hides depends on the state
    /// of the data at each commit
    Protections,
}

pub(super) fn graph_term(graph: Option<&str>) -> Option<oxrdf::Term> {
    graph.map(|g| oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(g)))
}

/// What `p` sees of `graph` (the default graph for `None`) of dataset `main` on
/// `branch` through the history endpoint.
pub fn sight(
    p: &Principal,
    main: &Dataset,
    branch: &str,
    graph: Option<&str>,
) -> Result<Sight, Blind> {
    if p.is_local() {
        return Ok(Sight::of_everything(true));
    }
    let on = (branch != sparkles::branch::MAIN).then_some(branch);
    let p = p.clone().on_branch(on);
    if p.level(&main.name).is_none() {
        return Err(Blind::Unreadable);
    }
    // a view that limits only writes reads everything
    let queries_everything = p.can_at(&main.name, Endpoint::Query, Level::Read)
        && p.view(&main.name, Endpoint::Query)
            .is_none_or(|v| v.reads_everything());
    let Some(v) = p.view(&main.name, Endpoint::Diff) else {
        return Ok(Sight::of_everything(queries_everything));
    };
    let term = graph_term(graph);
    if !v.settled().readable(term.as_ref()) {
        return Err(Blind::Unreadable);
    }
    // the branches of a dataset share what makes the feed refuse a view
    main.store
        .change_feed_admits(&v)
        .map_err(|_| Blind::Protections)?;
    let key = v.triples.as_ref().and_then(|t| t.graph_key(term.as_ref()));
    Ok(Sight {
        rules: v.triples.clone().filter(|_| key.is_some()),
        view: key.map(|k| crate::resources::recipe::hash(k.as_bytes())),
        everything: queries_everything && v.reads_everything(),
    })
}

fn refusal(r: Refusal) -> ApiError {
    match r {
        Refusal::Unavailable(m) => {
            sparkles::error::report_internal(format_args!("watches file refused: {m}"));
            err_code(
                StatusCode::SERVICE_UNAVAILABLE,
                "watches-unavailable",
                "the watches file is refused; the server's log holds the reason",
            )
        }
        Refusal::Limit(m) => err_code(StatusCode::CONFLICT, "watch-limit", m),
        Refusal::Missing => err_code(StatusCode::NOT_FOUND, "no-such-watch", "no such watch"),
        Refusal::Save(m) => {
            sparkles::error::report_internal(format_args!("watch not saved: {m}"));
            err_code(
                StatusCode::INTERNAL_SERVER_ERROR,
                "watches-not-saved",
                "the watch could not be saved; the server's log holds the reason",
            )
        }
    }
}

fn owner(p: &Principal) -> ApiResult<Owner> {
    Owner::of(p).ok_or_else(|| {
        err_code(
            StatusCode::FORBIDDEN,
            "watch-needs-owner",
            "watches belong to a user or an account; anonymous callers and static tokens have none",
        )
    })
}

fn bad(m: impl Into<String>) -> ApiError {
    err_code(StatusCode::BAD_REQUEST, "bad-request", m)
}

/// A watch as the routes show it to a reader with `sight` of its graph.
pub fn watch_json(w: &Watch, sight: &Sight) -> Value {
    let mut j = json!({
        "id": w.id,
        "dataset": w.dataset,
        "branch": w.branch,
        "entity": w.entity,
        "scope": w.scope,
        "mailOwn": w.mail_own,
        "created": w.created,
        "since": w.since,
        "seen": w.seen,
        "unread": w.shown(sight).filter(|m| m.commit > w.seen).count(),
        "overflow": w.overflow,
        "truncated": w.truncated,
    });
    if let Some(g) = &w.graph {
        j["graph"] = json!(g);
    }
    if let Some(d) = w.depth {
        j["depth"] = json!(d);
    }
    if let Some(m) = w.shown(sight).last() {
        j["latest"] = json!(m.commit);
    }
    j
}

#[derive(Deserialize)]
struct ListQuery {
    dataset: Option<String>,
    entity: Option<String>,
    graph: Option<String>,
}

async fn list(
    State(st): St,
    Extension(p): Extension<Principal>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    blocking(move || {
        let o = owner(&p)?;
        let ws = st.watches.list(&st, &o).map_err(refusal)?;
        let graph = q.graph.as_deref().map(|g| (g != "default").then_some(g));
        let out: Vec<Value> = ws
            .iter()
            .filter(|w| q.dataset.as_deref().is_none_or(|d| d == w.dataset))
            .filter(|w| q.entity.as_deref().is_none_or(|e| e == w.entity))
            .filter(|w| graph.is_none_or(|g| g == w.graph.as_deref()))
            .filter_map(|w| Some(watch_json(w, &watch_sight(&st, &p, w)?)))
            .collect();
        let unread: usize = out.iter().filter_map(|w| w["unread"].as_u64()).sum::<u64>() as usize;
        let owner = ws
            .first()
            .map(|w| w.owner.clone())
            .unwrap_or_else(|| st.watches.vouched_owner(&o));
        Ok(Json(
            json!({ "watches": out, "unread": unread, "mail": super::deliver::mail_json(&st, &owner) }),
        ))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateBody {
    dataset: String,
    #[serde(default)]
    branch: Option<String>,
    /// the graph's IRI; absent or `default` for the default graph
    #[serde(default)]
    graph: Option<String>,
    entity: String,
    #[serde(default)]
    scope: Option<Scope>,
    #[serde(default)]
    depth: Option<u32>,
    /// mail the owner's own commits too; absent leaves an existing watch as it is
    #[serde(default)]
    mail_own: Option<bool>,
}

async fn create(
    State(st): St,
    Extension(p): Extension<Principal>,
    Json(b): Json<CreateBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    blocking(move || {
        let o = owner(&p)?;
        oxrdf::NamedNode::new(&b.entity).map_err(|e| bad(format!("entity: {e}")))?;
        let graph = match b.graph.as_deref() {
            None | Some("default") => None,
            Some(g) => {
                oxrdf::NamedNode::new(g).map_err(|e| bad(format!("graph: {e}")))?;
                Some(g.to_string())
            }
        };
        let scope = b.scope.unwrap_or(Scope::Entity);
        if let Some(d) = b.depth
            && (scope == Scope::Entity || !(1..=MAX_DEPTH).contains(&d))
        {
            return Err(bad(format!(
                "depth: from 1 to {MAX_DEPTH}, and only for the subtree and inferred scopes"
            )));
        }
        let branch = b
            .branch
            .unwrap_or_else(|| sparkles::branch::MAIN.to_string());
        let missing = || {
            err_code(
                StatusCode::NOT_FOUND,
                "not-found",
                format!("no such dataset or branch: /{}@{branch}", b.dataset),
            )
        };
        let main = match st.lookup(&b.dataset) {
            crate::state::Lookup::Open(ds) => ds,
            crate::state::Lookup::Unavailable(u) => {
                return Err(crate::http::unavailable_error(&b.dataset, &u));
            }
            crate::state::Lookup::Missing => return Err(missing()),
        };
        let on = (branch != sparkles::branch::MAIN).then_some(branch.as_str());
        let pb = p.clone().on_branch(on);
        if !p.is_local() && pb.level(&b.dataset).is_none() {
            return Err(missing());
        }
        let branch_id = main.store.branch_id_of(&branch).map_err(|_| missing())?;
        let ds = st
            .branch_dataset(&main, &branch)
            .map_err(|_| missing())?;
        let sight = sight(&p, &main, &branch, graph.as_deref()).map_err(|e| match e {
            Blind::Unreadable => err_code(
                StatusCode::FORBIDDEN,
                "forbidden",
                "you cannot read this graph",
            ),
            Blind::Protections => err_code(
                StatusCode::CONFLICT,
                "watch-unsupported-protections",
                "watches are not available while what you read in this dataset depends on its data, as with a protection of classes or patterns",
            ),
        })?;
        if scope == Scope::Inferred && !sight.everything {
            return Err(err_code(
                StatusCode::CONFLICT,
                "watch-unsupported-scope",
                "the inferred scope follows the kept classification, which needs access to every graph of the dataset without triple protections",
            ));
        }
        let n = NewWatch {
            dataset: b.dataset,
            branch,
            branch_id,
            graph,
            entity: b.entity,
            scope,
            depth: b.depth,
            mail_own: b.mail_own,
            head: ds.store.snapshot().commit,
        };
        let (w, made) = st
            .watches
            .create(&st, &o, n, chrono::Utc::now())
            .map_err(refusal)?;
        let status = if made {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        Ok((status, Json(watch_json(&w, &sight))))
    })
    .await
}

/// The dataset of watch `w`'s branch and the branch's name now, either of which a rename
/// may have changed since the follower last recorded them; `None` when the branch is
/// gone.
fn current(st: &AppState, w: &Watch) -> Option<(Arc<Dataset>, String)> {
    match super::follow::locate(st, &w.dataset, w.branch_id) {
        super::follow::Place::Found(d, b) => Some((d, b)),
        _ => None,
    }
}

/// What `p` sees of watch `w`'s graph now, on its branch's current name, `None` when it
/// can no longer follow it.
fn watch_sight(st: &AppState, p: &Principal, w: &Watch) -> Option<Sight> {
    let (ds, b) = current(st, w)?;
    sight(p, &ds, &b, w.graph.as_deref()).ok()
}

/// The caller's watch `id` with what the caller sees of its graph, when it may still
/// follow the graph.
fn visible(st: &AppState, p: &Principal, o: &Owner, id: &str) -> ApiResult<(Watch, Sight)> {
    let w = st.watches.get(st, o, id).map_err(refusal)?;
    match watch_sight(st, p, &w) {
        Some(s) => Ok((w, s)),
        None => Err(err_code(
            StatusCode::FORBIDDEN,
            "watch-access-lost",
            "you can no longer read the watched graph",
        )),
    }
}

async fn remove(
    State(st): St,
    Extension(p): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    blocking(move || {
        let o = owner(&p)?;
        visible(&st, &p, &o, &id)?;
        st.watches.delete(&st, &o, &id).map_err(refusal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
struct MatchQuery {
    /// only commits above this one
    after: Option<u64>,
    /// only commits below this one, for the next page
    before: Option<u64>,
    limit: Option<usize>,
}

async fn matches(
    State(st): St,
    Extension(p): Extension<Principal>,
    Path(id): Path<String>,
    Query(q): Query<MatchQuery>,
) -> ApiResult<Json<Value>> {
    blocking(move || {
        let o = owner(&p)?;
        let limit = q.limit.unwrap_or(50);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(bad(format!("limit: from 1 to {MAX_LIMIT}")));
        }
        let (w, sight) = visible(&st, &p, &o, &id)?;
        let mut all: Vec<&Match> = w
            .shown(&sight)
            .filter(|m| q.after.is_none_or(|a| m.commit > a))
            .filter(|m| q.before.is_none_or(|b| m.commit < b))
            .collect();
        all.reverse();
        let more = all.len() > limit;
        let page: Vec<Value> = all
            .into_iter()
            .take(limit)
            .map(|m| {
                let mut j = serde_json::to_value(m).unwrap_or_default();
                j["unread"] = json!(m.commit > w.seen);
                if let Some(o) = j.as_object_mut() {
                    // what a protection hid is the server's own record
                    o.remove("view");
                }
                j
            })
            .collect();
        Ok(Json(
            json!({ "watch": watch_json(&w, &sight), "matches": page, "more": more }),
        ))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeenBody {
    commit: u64,
}

async fn seen(
    State(st): St,
    Extension(p): Extension<Principal>,
    Path(id): Path<String>,
    Json(b): Json<SeenBody>,
) -> ApiResult<Json<Value>> {
    blocking(move || {
        let o = owner(&p)?;
        let (w, sight) = visible(&st, &p, &o, &id)?;
        let head = current(&st, &w)
            .and_then(|(ds, b)| st.branch_dataset(&ds, &b).ok())
            .map(|d| d.store.snapshot().commit);
        if head.is_some_and(|h| b.commit > h) {
            return Err(bad("commit: above the branch's head"));
        }
        let w = st.watches.seen(&st, &o, &id, b.commit).map_err(refusal)?;
        Ok(Json(watch_json(&w, &sight)))
    })
    .await
}

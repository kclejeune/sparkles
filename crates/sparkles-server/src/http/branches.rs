//! Branches and merges over HTTP ([F09](../../../../docs/specs/F09-branches-and-merges.md)):
//! the branch a request works on (`?branch=NAME` or the path form `/{ds}@{branch}/…`),
//! the branch routes `/$/branches/{ds}[/{name}]`, and merges `/$/merge/{ds}`.

use super::*;
use crate::auth::{Endpoint, on_branch};
use sparkles::branch::{
    BranchInfo, BranchOptions, ConflictScope, MAIN, MergeOptions, MergeOutcome, MergeReport,
    NamedCommitRef, Resolution, Take,
};
use sparkles::history::At;

/// Merge counters by dataset label: results, conflicts, changes and time.
#[derive(Default)]
struct MergeCounts {
    results: std::collections::BTreeMap<&'static str, u64>,
    conflicts: u64,
    inserted: u64,
    deleted: u64,
    seconds: f64,
    count: u64,
}

static MERGES: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::BTreeMap<String, MergeCounts>>,
> = std::sync::LazyLock::new(Default::default);

pub(crate) fn count_merge(
    st: &AppState,
    ds: &str,
    result: &'static str,
    r: Option<&MergeReport>,
    secs: f64,
) {
    let mut m = MERGES.lock();
    let c = m.entry(st.metrics.dataset_label(Some(ds))).or_default();
    *c.results.entry(result).or_default() += 1;
    if let Some(r) = r {
        c.conflicts += r.conflicts_found;
        if r.merged {
            c.inserted += r.inserted;
            c.deleted += r.deleted;
        }
    }
    c.seconds += secs;
    c.count += 1;
}

/// Branch and merge metrics in the Prometheus text format.
pub(crate) fn metrics(st: &AppState, out: &mut String) {
    use std::fmt::Write;
    let label = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let family = |o: &mut String, name: &str, kind: &str, help: &str| {
        let _ = writeln!(o, "# HELP {name} {help}");
        let _ = writeln!(o, "# TYPE {name} {kind}");
    };
    let datasets: Vec<Arc<Dataset>> = st.datasets().values().cloned().collect();
    let mut gauges: std::collections::BTreeMap<String, (u64, u64, u64)> = Default::default();
    // per branch: quads, delta inserts and deletes, log bytes, own disk bytes
    type Per = std::collections::BTreeMap<(String, String), [u64; 5]>;
    let mut per: Per = Default::default();
    let cap = st.metrics.max_datasets().max(1);
    for d in datasets.iter().filter(|d| d.kind == DbType::Persistent) {
        let open = d
            .store
            .branch_set()
            .map(|s| s.open_stores())
            .unwrap_or_default();
        let linked = open
            .iter()
            .filter(|b| b.snapshot().generation.linked().is_some())
            .count() as u64;
        let ds = st.metrics.existing_dataset_label(&d.name);
        let g = gauges.entry(ds.clone()).or_default();
        g.0 += d.store.branch_count() as u64;
        g.1 += linked;
        g.2 += d.store.branch_held_bytes();
        // main, then the open branches by name; past the cap they add up under $other
        let mut stores: Vec<(String, &sparkles::store::Store)> =
            open.iter().map(|b| (b.branch_name(), b.as_ref())).collect();
        stores.sort_by(|a, b| a.0.cmp(&b.0));
        stores.insert(0, (MAIN.to_string(), &d.store));
        for (i, (name, s)) in stores.into_iter().enumerate() {
            let label = if i < cap { name } else { "$other".to_string() };
            let snap = s.snapshot();
            let e = per.entry((ds.clone(), label)).or_default();
            e[0] += snap.len();
            e[1] += snap.delta.inserts() as u64;
            e[2] += snap.delta.deletes() as u64;
            e[3] += s.wal_bytes();
            e[4] += s.branch_own_bytes();
        }
    }
    if !per.is_empty() {
        for (i, (name, help)) in [
            ("sparkles_branch_quads", "Quads on each branch."),
            (
                "sparkles_branch_delta_quads",
                "Inserted and deleted quads of each branch not yet compacted into its index.",
            ),
            (
                "sparkles_branch_wal_bytes",
                "Size of each branch's write-ahead log.",
            ),
            (
                "sparkles_branch_disk_bytes",
                "Size of each branch's own directory (main's: the dataset's, less its branches).",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            family(out, name, "gauge", help);
            for ((ds, b), v) in &per {
                let labels = format!("dataset=\"{}\",branch=\"{}\"", label(ds), label(b));
                match i {
                    0 => {
                        let _ = writeln!(out, "{name}{{{labels}}} {}", v[0]);
                    }
                    1 => {
                        let _ = writeln!(out, "{name}{{{labels},kind=\"insert\"}} {}", v[1]);
                        let _ = writeln!(out, "{name}{{{labels},kind=\"delete\"}} {}", v[2]);
                    }
                    n => {
                        let _ = writeln!(out, "{name}{{{labels}}} {}", v[n + 1]);
                    }
                }
            }
        }
    }
    if !gauges.is_empty() {
        family(
            out,
            "sparkles_branches",
            "gauge",
            "Branches per dataset, main included.",
        );
        for (ds, (n, _, _)) in &gauges {
            let _ = writeln!(out, "sparkles_branches{{dataset=\"{}\"}} {n}", label(ds));
        }
        family(
            out,
            "sparkles_branch_linked",
            "gauge",
            "Open branches that still read their upstream's index files.",
        );
        for (ds, (_, n, _)) in &gauges {
            let _ = writeln!(
                out,
                "sparkles_branch_linked{{dataset=\"{}\"}} {n}",
                label(ds)
            );
        }
        family(
            out,
            "sparkles_branch_held_bytes",
            "gauge",
            "Bytes kept on disk only for branches: upstream generations their links read, and retired branches.",
        );
        for (ds, (_, _, n)) in &gauges {
            let _ = writeln!(
                out,
                "sparkles_branch_held_bytes{{dataset=\"{}\"}} {n}",
                label(ds)
            );
        }
    }
    let m = MERGES.lock();
    if m.is_empty() {
        return;
    }
    family(
        out,
        "sparkles_merges_total",
        "counter",
        "Merges by result: merged, fast-forward, up-to-date, conflict or refused.",
    );
    for (ds, c) in m.iter() {
        for (r, n) in &c.results {
            let _ = writeln!(
                out,
                "sparkles_merges_total{{dataset=\"{}\",result=\"{r}\"}} {n}",
                label(ds)
            );
        }
    }
    family(
        out,
        "sparkles_merge_conflicts_total",
        "counter",
        "Conflicting groups that merges found.",
    );
    for (ds, c) in m.iter() {
        let _ = writeln!(
            out,
            "sparkles_merge_conflicts_total{{dataset=\"{}\"}} {}",
            label(ds),
            c.conflicts
        );
    }
    family(
        out,
        "sparkles_merge_changes_total",
        "counter",
        "Quads that merges inserted and deleted.",
    );
    for (ds, c) in m.iter() {
        let _ = writeln!(
            out,
            "sparkles_merge_changes_total{{dataset=\"{}\",op=\"insert\"}} {}",
            label(ds),
            c.inserted
        );
        let _ = writeln!(
            out,
            "sparkles_merge_changes_total{{dataset=\"{}\",op=\"delete\"}} {}",
            label(ds),
            c.deleted
        );
    }
    family(
        out,
        "sparkles_merge_seconds",
        "summary",
        "Time spent in merges.",
    );
    for (ds, c) in m.iter() {
        let _ = writeln!(
            out,
            "sparkles_merge_seconds_sum{{dataset=\"{}\"}} {}",
            label(ds),
            c.seconds
        );
        let _ = writeln!(
            out,
            "sparkles_merge_seconds_count{{dataset=\"{}\"}} {}",
            label(ds),
            c.count
        );
    }
}

/// Response header: the branch a response comes from (absent for `main`).
pub(crate) const SPARKLES_BRANCH: &str = "sparkles-branch";
/// Response header: that branch's id.
pub(crate) const SPARKLES_BRANCH_ID: &str = "sparkles-branch-id";

/// The branch a request chose (request extension, set before routing). The grant check
/// reads it, so a build without the `auth` feature never does.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "auth"), allow(dead_code))]
pub(crate) struct SelectedBranch(pub String);

/// Evidence captured from the Store that actually served a response. Never inferred
/// from a request name or an expected UUID after a handler has returned.
#[derive(Clone)]
pub(super) struct ServingSource {
    owner: uuid::Uuid,
    branch: uuid::Uuid,
    name: String,
}

impl ServingSource {
    pub(super) fn of(ds: &Dataset) -> Self {
        Self {
            owner: ds.store.owner_dataset_id(),
            branch: ds.store.branch_id(),
            name: ds.store.branch_name(),
        }
    }

    pub(super) fn attach(&self, response: &mut Response) {
        let headers = response.headers_mut();
        headers.insert(
            SPARKLES_DATASET_ID,
            self.owner.to_string().parse().expect("UUID header"),
        );
        if self.branch == self.owner {
            headers.remove(SPARKLES_BRANCH);
            headers.remove(SPARKLES_BRANCH_ID);
        } else {
            if let Ok(name) = self.name.parse() {
                headers.insert(SPARKLES_BRANCH, name);
            }
            headers.insert(
                SPARKLES_BRANCH_ID,
                self.branch.to_string().parse().expect("UUID header"),
            );
        }
        response.extensions_mut().insert(self.clone());
    }
}

tokio::task_local! {
    /// The branch the request being handled chose (`None`: `main`).
    static BRANCH: Option<String>;
    /// Captured by dataset() only after routing/authorization. Snapshot and receipt
    /// response extensions take precedence over this metadata-response fallback.
    static SERVING: std::cell::RefCell<Option<ServingSource>>;
}

pub(super) fn served(ds: &Dataset) {
    let _ = SERVING.try_with(|source| *source.borrow_mut() = Some(ServingSource::of(ds)));
}

fn with_report(
    mut response: Response,
    owner: uuid::Uuid,
    report: &MergeReport,
    seq: u64,
) -> Response {
    response.headers_mut().insert(SPARKLES_COMMIT, seq.into());
    ServingSource {
        owner,
        branch: report.target.branch_id,
        name: report
            .target
            .branch
            .clone()
            .unwrap_or_else(|| MAIN.to_string()),
    }
    .attach(&mut response);
    response
}

/// The branch of the request being handled (`None`: `main`).
pub(crate) fn current() -> Option<String> {
    BRANCH.try_with(|b| b.clone()).ok().flatten()
}

/// Admin routes that take `branch` (the others refuse one other than `main`).
const ADMIN_BRANCH_ROUTES: &[&str] = &[
    "commits",
    "snapshots",
    "history",
    "compaction",
    "compact",
    "stats",
    "schema",
    "graph",
    "forms",
    "ontology",
    "reason",
    "validation",
    "prefixes",
    "describe",
    "text",
    "geo",
    "vector",
    "rdfs",
    "cache",
    "backups",
];

/// Admin routes whose `branch` names the branch a commit-level merge writes to: their
/// handlers check it.
const PICK_ROUTES: &[&str] = &["revert", "cherry-pick"];

fn bad_branch(msg: impl Into<String>) -> Response {
    let body = json!({ "error": msg.into(), "code": "invalid-branch" });
    let mut r = (StatusCode::BAD_REQUEST, Json(body.clone())).into_response();
    r.extensions_mut().insert(ErrorJson(body));
    r
}

/// Before routing: take the branch from the path form `/{ds}@{branch}/…` (rewriting the
/// path to `/{ds}/…`), from `branch=` in the query string, or from `branch=` in a form
/// body, check that they agree, and run the request with that branch. Responses from a
/// branch other than `main` name it in `Sparkles-Branch` and `Sparkles-Branch-Id`.
pub(crate) async fn select(
    st: St,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    // a kept read's refusal here is not cached, as `security_headers` marks the
    // responses of the routes this layer runs
    let kept = super::kept_request(req.method(), req.uri());
    let mut resp = select_branch(st, req, next).await;
    if kept {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    }
    resp
}

async fn select_branch(
    State(st): St,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path().to_string();
    let mut chosen: Vec<String> = Vec::new();
    let mut rewrite_kept = false;
    let admin = path.starts_with("/$/");
    // the path form
    if !admin && !path.starts_with("/ui") {
        let rest = &path[1..];
        let (first, tail) = rest.split_once('/').map_or((rest, ""), |(a, b)| (a, b));
        let decoded = percent_encoding::percent_decode_str(first).decode_utf8_lossy();
        if let Some((ds, b)) = decoded.split_once('@') {
            let new_path = if tail.is_empty() && !rest.contains('/') {
                format!("/{ds}")
            } else {
                format!("/{ds}/{tail}")
            };
            let pq = match req.uri().query() {
                Some(q) => format!("{new_path}?{q}"),
                None => new_path,
            };
            if ds.is_empty() || b.is_empty() {
                let mut r = bad_branch(format!("invalid dataset and branch '{decoded}'"));
                let mut parts = req.uri().clone().into_parts();
                if let Ok(p) = pq.parse() {
                    parts.path_and_query = Some(p);
                    if let Ok(u) = Uri::from_parts(parts) {
                        rewrite_kept = super::kept_request(req.method(), &u);
                    }
                }
                if rewrite_kept {
                    r.headers_mut().insert(
                        header::CACHE_CONTROL,
                        header::HeaderValue::from_static("no-store"),
                    );
                }
                return r;
            }
            chosen.push(b.to_string());
            let mut parts = req.uri().clone().into_parts();
            match pq.parse() {
                Ok(p) => parts.path_and_query = Some(p),
                Err(_) => return bad_branch("invalid path"),
            }
            match Uri::from_parts(parts) {
                Ok(u) => {
                    *req.uri_mut() = u;
                    rewrite_kept = super::kept_request(req.method(), req.uri());
                }
                Err(_) => return bad_branch("invalid path"),
            }
        }
    }
    // the parameter, in the query string
    // (parsed only when it names a branch, so other requests pay for a substring check)
    if req.uri().query().is_some_and(|q| q.contains("branch=")) {
        chosen.extend(Params::from_query(req.uri()).all("branch"));
    }
    // and in a form body (not compressed: the decompression layer runs later)
    let form = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|c| c.starts_with("application/x-www-form-urlencoded"));
    if form && req.method() == Method::POST && !req.headers().contains_key(header::CONTENT_ENCODING)
    {
        let limit = st
            .limits
            .max_admin_body_bytes
            .map_or(64 << 20, |b| b as usize)
            .max(64 << 20);
        let (parts, body) = req.into_parts();
        let bytes = match axum::body::to_bytes(body, limit).await {
            Ok(b) => b,
            Err(e) => return err(StatusCode::PAYLOAD_TOO_LARGE, e.to_string()).into_response(),
        };
        if bytes.windows(7).any(|w| w == b"branch=") {
            let mut p = Params::default();
            p.extend_form(&bytes);
            chosen.extend(p.all("branch"));
        }
        req = axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes));
    }
    chosen.dedup();
    let mut distinct = chosen.clone();
    distinct.sort();
    distinct.dedup();
    if distinct.len() > 1 {
        let mut r = bad_branch(format!(
            "the request names more than one branch: {}",
            distinct.join(", ")
        ));
        if rewrite_kept {
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("no-store"),
            );
        }
        return r;
    }
    let Some(branch) = distinct.pop() else {
        return next.run(req).await;
    };
    if branch != MAIN && !sparkles::branch::valid_name(&branch) {
        let mut r = bad_branch(format!("invalid branch name '{branch}'"));
        if rewrite_kept {
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("no-store"),
            );
        }
        return r;
    }
    if admin {
        let seg = path.split('/').nth(2).unwrap_or("");
        // `/$/datasets/{ds}/clone` copies a branch too
        let clone = seg == "datasets" && path.ends_with("/clone");
        // reverts and cherry-picks name their branch with `branch`, and check it
        if PICK_ROUTES.contains(&seg) {
            return next.run(req).await;
        }
        // an algorithm run reads a branch; its handler refuses a write-back run there
        let algo_run = seg == "algo" && path.ends_with("/run");
        // the memberships route answers `available: false` off main itself
        let memberships = seg == "graphrag" && path.ends_with("/memberships");
        // rebuilding a resolution map works on any branch
        let rebuild_identities = seg == "evidence" && path.ends_with("/identities/rebuild");
        let evidence_reconcile = seg == "evidence" && path.ends_with("/projections/reconcile");
        // Index settings display the selected branch's inherited codec.
        let index_settings = path
            .strip_prefix("/$/settings/")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(_, kind)| {
                percent_encoding::percent_decode_str(kind).decode_utf8_lossy()
                    == crate::settings::index::INDEX.name
            });
        if branch != MAIN
            && !clone
            && !algo_run
            && !memberships
            && !rebuild_identities
            && !evidence_reconcile
            && !index_settings
            && !ADMIN_BRANCH_ROUTES.contains(&seg)
        {
            return bad_branch(format!("{path} does not take a branch"));
        }
        if seg == "branches" || seg == "merge" {
            return next.run(req).await;
        }
    }
    req.extensions_mut().insert(SelectedBranch(branch.clone()));
    #[cfg(test)]
    let response_gate = req
        .extensions()
        .get::<super::algo::probe::Probe>()
        .and_then(|p| p.branch_response.clone());
    let (mut resp, captured) = SERVING
        .scope(std::cell::RefCell::new(None), async {
            let response = BRANCH.scope(Some(branch), next.run(req)).await;
            let source = SERVING.with(|source| source.borrow().clone());
            (response, source)
        })
        .await;
    #[cfg(test)]
    if let Some(gate) = response_gate {
        tokio::task::spawn_blocking(move || {
            let _completion = super::algo::probe::Completion(gate.clone());
            gate.wait();
        })
        .await
        .expect("branch response test gate");
    }
    let source = resp
        .extensions()
        .get::<ServingSource>()
        .cloned()
        .or_else(|| {
            (resp.status().is_success() || resp.status() == StatusCode::NOT_MODIFIED)
                .then_some(captured)
                .flatten()
        });
    if let Some(source) = source {
        source.attach(&mut resp);
    }
    resp
}

/// The JSON body of a branch error.
pub(crate) fn error_body(b: &sparkles::branch::BranchError) -> J {
    if let Some(c) = &b.conflicts {
        return serde_json::to_value(c.as_ref()).unwrap_or_else(|_| json!({}));
    }
    let mut body = json!({ "error": b.message, "code": b.code });
    if !b.candidates.is_empty() {
        body["candidates"] = b
            .candidates
            .iter()
            .map(|c| json!({ "branch": c.branch, "branchId": c.branch_id, "seq": c.seq }))
            .collect();
    }
    if let Some(c) = &b.inherited {
        body["commit"] = json!({ "branchId": c.branch_id, "seq": c.seq });
    }
    body
}

fn not_found(name: &str) -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        json!({ "error": format!("no such branch: {name}"), "code": "no-such-branch" }),
    )
}

fn forbidden(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::FORBIDDEN, json!({ "error": msg.into() }))
}

fn invalid(code: &str, msg: impl Into<String>) -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        json!({ "error": msg.into(), "code": code }),
    )
}

/// The answer of every mutating branch route on a read-only server, as the update
/// endpoint gives it.
pub(crate) fn writable(st: &AppState) -> ApiResult<()> {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    Ok(())
}

/// The dataset's own object, for the branch routes (which name branches themselves).
pub(crate) fn main_dataset(st: &AppState, name: &str) -> ApiResult<Arc<Dataset>> {
    let ds = st
        .get(name)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, format!("no such dataset: /{name}")))?;
    Ok(ds)
}

/// A branch name as one URL path segment: a `git/<remote>/<ref>` tracking branch's `/`
/// is percent-encoded, which the `{name}` routes decode.
pub(crate) fn path_segment(name: &str) -> String {
    name.replace('/', "%2F")
}

/// A branch the caller may see at `lvl` (through endpoint `e`, when given), or the
/// answer for one that does not exist.
pub(crate) fn check(
    p: &Principal,
    ds: &str,
    name: &str,
    lvl: Level,
    e: Option<Endpoint>,
) -> ApiResult<()> {
    let q = on_branch(ds, name);
    let have = match e {
        Some(e) => p.level_at(&q, e),
        None => p.level(&q),
    };
    if p.level(&q).is_none() && name != MAIN {
        return Err(not_found(name));
    }
    if have.is_none_or(|h| h < lvl) {
        return Err(forbidden(format!(
            "{} access to branch {name} of /{ds} required",
            lvl.as_str()
        )));
    }
    Ok(())
}

/// Branch creation, merges and deletes act on whole datasets: grants limited to some
/// graphs do not allow them.
pub(crate) fn whole(p: &Principal, ds: &str, name: &str) -> ApiResult<()> {
    if p.restricted(&on_branch(ds, name)) {
        return Err(forbidden(format!(
            "your access to branch {name} of /{ds} is limited to some graphs or triples; branches and merges act on whole datasets"
        )));
    }
    Ok(())
}

pub(super) fn commit_ref(c: &NamedCommitRef) -> J {
    json!({ "branch": c.branch, "branchId": c.branch_id, "seq": c.seq })
}

/// A branch as JSON (the `Branch` type of the API).
pub(crate) fn branch_json(b: &BranchInfo) -> J {
    json!({
        "name": b.name,
        "id": b.id,
        "ordinal": b.ordinal,
        "head": b.head.map(|h| h.seq),
        "modified": b.head.map(|h| h.timestamp()),
        "from": b.from.as_ref().map(commit_ref),
        "upstream": b.upstream,
        "mergeBase": b.merge_base.as_ref().map(|m| json!({ "branch": m.branch, "seq": m.seq })),
        "ahead": b.ahead,
        "behind": b.behind,
        "protected": b.protected,
        "changeRequests": b.change_requests,
        "note": b.note,
        "created": sparkles::commit::rfc3339_ms(b.created_ms),
        "storage": {
            "linked": b.storage.linked,
            "ownBytes": b.storage.own_bytes,
            "heldBytes": b.storage.held_bytes,
            "generation": b.storage.generation,
        },
        "broken": b.broken,
        "scratch": b.scratch.as_ref().map(|s| {
            let mut j = json!({ "creator": s.creator });
            if s.keep {
                j["keep"] = true.into();
            }
            if !s.shared_with.is_empty() {
                j["sharedWith"] = json!(s.shared_with);
            }
            j
        }),
    })
}

/// `GET /$/branches/{ds}`: the branches the caller may see, `main` first.
pub(crate) async fn list(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    let ds = main_dataset(&st, &name)?;
    let n = name.clone();
    let v = blocking(move || Ok(ds.store.branches()?)).await?;
    let branches: Vec<J> = v
        .iter()
        .filter(|b| p.level(&on_branch(&n, &b.name)).is_some())
        .map(branch_json)
        .collect();
    let ds = main_dataset(&st, &name)?;
    let exempt: Vec<String> = ds
        .store
        .merge_exempt()?
        .into_iter()
        .map(|p| p.into_string())
        .collect();
    Ok(Json(json!({
        "dataset": name,
        "datasetId": ds.store.dataset_id(),
        "branches": branches,
        "exemptPredicates": exempt,
    }))
    .into_response())
}

/// IRIs of predicates, as `<iri>` or plain.
fn predicates(v: &J, what: &str) -> ApiResult<Vec<oxrdf::NamedNode>> {
    let bad = || {
        invalid(
            "invalid-merge",
            format!("{what}: an array of predicate IRIs"),
        )
    };
    v.as_array()
        .ok_or_else(bad)?
        .iter()
        .map(|p| {
            let s = p.as_str().ok_or_else(bad)?;
            let s = s
                .strip_prefix('<')
                .and_then(|s| s.strip_suffix('>'))
                .unwrap_or(s);
            oxrdf::NamedNode::new(s)
                .map_err(|_| invalid("invalid-merge", format!("{what}: not an IRI: {s}")))
        })
        .collect()
}

/// `PATCH /$/branches/{ds}`: the dataset's branch settings, `exemptPredicates`, the
/// predicates whose cells never conflict in its merges. Needs admin on `main`.
pub(crate) async fn patch_settings(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    body: Bytes,
) -> ApiResult {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    check(&p, &name, MAIN, Level::Admin, None)?;
    let v: J = serde_json::from_slice(&body)
        .map_err(|e| invalid("invalid-branch", format!("invalid request body: {e}")))?;
    let obj = v
        .as_object()
        .ok_or_else(|| invalid("invalid-branch", "the body is a JSON object"))?;
    if let Some(k) = obj.keys().find(|k| *k != "exemptPredicates") {
        return Err(invalid(
            "invalid-branch",
            format!("unknown field {k}: exemptPredicates can change"),
        ));
    }
    let preds = match obj.get("exemptPredicates") {
        Some(x) => Some(predicates(x, "exemptPredicates")?),
        None => None,
    };
    let exempt = blocking(move || {
        Ok(match preds {
            Some(ps) => ds.store.set_merge_exempt(&ps)?,
            None => ds.store.merge_exempt()?,
        })
    })
    .await?;
    let exempt: Vec<String> = exempt.into_iter().map(|p| p.into_string()).collect();
    Ok(Json(json!({ "dataset": name, "exemptPredicates": exempt })).into_response())
}

/// `GET /$/branches/{ds}/{name}`.
pub(crate) async fn get_branch(
    State(st): St,
    Path((name, branch)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    let ds = main_dataset(&st, &name)?;
    check(&p, &name, &branch, Level::Read, None)?;
    let info = blocking(move || Ok(ds.store.branch_info(&branch)?)).await?;
    Ok(Json(branch_json(&info)).into_response())
}

/// The gate suites a branch requires, each with its state on the branch now: `current`
/// when the branch holds the pinned revision, `changed`, `missing` or `invalid`.
fn gate_json(
    name: &str,
    store: &sparkles::store::Store,
    deadline: Option<std::time::Instant>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> sparkles::Result<J> {
    let required = store.required_suites(name)?;
    gate_json_of(name, store, &required, deadline, cancel)
}

/// [`gate_json`] of the suites `required`. A state assembled after the deadline or the
/// cancel is not answered, whatever the reads found.
pub(super) fn gate_json_of(
    name: &str,
    store: &sparkles::store::Store,
    required: &[sparkles::store::RequiredSuite],
    deadline: Option<std::time::Instant>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> sparkles::Result<J> {
    use sparkles::gate::merge::{RunRecord, Staleness, read_suite_stopping};
    let stopped = || -> sparkles::Result<()> {
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(sparkles::Error::Cancelled);
        }
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            return Err(sparkles::Error::Timeout);
        }
        Ok(())
    };
    stopped()?;
    let snap = store.branch(name)?.snapshot();
    // a shapes graph that several suites read is digested once
    let mut staleness = Staleness::new(&snap, None, deadline, cancel);
    let suites: Vec<J> = required
        .iter()
        .map(|r| {
            // a read stopped by the deadline or a disconnect is an error, not a state
            let (state, now) = match read_suite_stopping(&snap, &r.iri, deadline, cancel)? {
                Ok(s) if s.revision() == r.revision => {
                    // the shapes graphs it reads are pinned with it too
                    let record = RunRecord {
                        suite: r.iri.clone(),
                        revision: r.revision.clone(),
                        inputs: r.inputs.clone(),
                        ..RunRecord::default()
                    };
                    let changed = !staleness.of(&record)?.is_empty();
                    (
                        if changed { "changed" } else { "current" },
                        Some(s.revision()),
                    )
                }
                Ok(s) => ("changed", Some(s.revision())),
                Err(("suite-missing", _)) => ("missing", None),
                Err(_) => ("invalid", None),
            };
            Ok(json!({
                "suite": r.iri,
                "revision": r.revision,
                "inputs": r.inputs,
                "state": state,
                "currentRevision": now,
            }))
        })
        .collect::<sparkles::Result<_>>()?;
    stopped()?;
    Ok(json!({ "branch": name, "suites": suites }))
}

/// `GET /$/gate/{ds}/{branch}`: the gate suites that merges into the branch must pass.
pub(crate) async fn get_gate(
    State(st): St,
    Path((name, branch)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    let ds = main_dataset(&st, &name)?;
    check(&p, &name, &branch, Level::Read, None)?;
    whole(&p, &name, &branch)?;
    let (cancel, _guard) = cancel_on_drop();
    let deadline = Some(std::time::Instant::now() + st.default_timeout);
    let j = blocking(move || Ok(gate_json(&branch, &ds.store, deadline, Some(&cancel))?)).await?;
    Ok(Json(j).into_response())
}

/// `PUT /$/gate/{ds}/{branch}`: require gate suites on the branch's merges, each pinned
/// at the revision the branch holds now (`{"suites": [IRI, …]}`, empty to remove the
/// requirement). Needs `admin` on the branch, which must be protected.
pub(crate) async fn put_gate(
    State(st): St,
    Path((name, branch)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    body: Bytes,
) -> ApiResult {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    check(&p, &name, &branch, Level::Admin, None)?;
    whole(&p, &name, &branch)?;
    let bad = || invalid("invalid-gate", "the body is {\"suites\": [IRI, …]}");
    let v: J = serde_json::from_slice(&body).map_err(|_| bad())?;
    let obj = v.as_object().ok_or_else(bad)?;
    if obj.keys().any(|k| k != "suites") {
        return Err(bad());
    }
    let iris = obj
        .get("suites")
        .and_then(J::as_array)
        .ok_or_else(bad)?
        .iter()
        .map(|i| i.as_str().map(str::to_string).ok_or_else(bad))
        .collect::<ApiResult<Vec<_>>>()?;
    let (cancel, _guard) = cancel_on_drop();
    let deadline = Some(std::time::Instant::now() + st.default_timeout);
    // The worker that saves the policy writes its audit event, with the list it saved,
    // under the request's dispatcher, so it is written even when the request is gone
    // or times out before its answer.
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    let principal = p.log_name().unwrap_or_else(|| "local".into());
    let j = blocking(move || {
        let o = sparkles::guard::WriteOptions {
            cancel: Some(cancel.clone()),
            deadline,
            ..Default::default()
        };
        let saved = sparkles::gate::merge::require_with(&ds.store, &branch, &iris, &o)?;
        let listed: Vec<J> = saved
            .iter()
            .map(|r| json!({ "suite": r.iri, "revision": r.revision }))
            .collect();
        tracing::dispatcher::with_default(&dispatch, || {
            tracing::info!(
                target: "sparkles::audit",
                event = "gate_requirement",
                principal = %principal,
                dataset = %name,
                branch = %branch,
                suites = %J::Array(listed),
                "required gate suites changed"
            );
        });
        Ok(gate_json_of(
            &branch,
            &ds.store,
            &saved,
            deadline,
            Some(&cancel),
        )?)
    })
    .await?;
    Ok(Json(j).into_response())
}

/// The run records one page of `GET /$/gate/{ds}/{branch}/runs` holds unless `limit`
/// asks for another number.
const RUNS_PAGE: usize = 100;

/// `GET /$/gate/{ds}/{branch}/runs?limit=&after=`: a page of the run records of the
/// gated merges into the branch, oldest first, each marked `stale` when an input it
/// read, the suite, a shapes graph or a pinned stored query, is different on the branch
/// now. `next`, when set, is the `after` of the next page.
pub(crate) async fn gate_runs(
    State(st): St,
    Path((name, branch)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult {
    let ds = main_dataset(&st, &name)?;
    check(&p, &name, &branch, Level::Read, None)?;
    whole(&p, &name, &branch)?;
    let params = Params::from_query(&uri);
    let max = sparkles::gate::merge::MAX_RUNS_PAGE;
    let limit = match params.get("limit") {
        None => RUNS_PAGE,
        Some(l) => l
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| invalid("invalid-limit", format!("limit: 1 to {max}")))?,
    };
    let after = params
        .get("after")
        .map(|a| {
            a.parse::<u64>()
                .map_err(|_| invalid("invalid-after", "after: a commit number"))
        })
        .transpose()?;
    let (cancel, _guard) = cancel_on_drop();
    let deadline = Some(std::time::Instant::now() + st.default_timeout);
    #[cfg(test)]
    let probe = super::algo::probe::current();
    let body = blocking(move || {
        let b = ds.store.branch(&branch)?;
        let snap = b.snapshot();
        let id = b.branch_id().to_string();
        // a branch's runs graph holds the records it inherited from its upstream too,
        // which the page passes over
        let page =
            sparkles::gate::merge::runs_page(&snap, &id, after, limit, deadline, Some(&cancel))?;
        // the dataset's open catalog of stored queries: no file is read
        let mut stale = sparkles::gate::merge::Staleness::new(
            &snap,
            Some(&*ds.queries),
            deadline,
            Some(&cancel),
        );
        let runs = page
            .runs
            .into_iter()
            .map(|r| {
                let s = stale.of(&r)?;
                Ok(r.into_json(Some(&s)))
            })
            .collect::<sparkles::Result<Vec<J>>>()?;
        // The run values move into the page, and the page is serialized here, so that
        // nothing of a long page is assembled after the last stop check below.
        let mut envelope = serde_json::Map::new();
        envelope.insert("branch".into(), J::String(branch));
        envelope.insert("runs".into(), J::Array(runs));
        envelope.insert("next".into(), page.next.map_or(J::Null, J::from));
        let body = serde_json::to_vec(&J::Object(envelope))
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        #[cfg(test)]
        if let Some(hook) = &probe.runs_page_ready {
            hook(&body, deadline, &cancel);
        }
        // a page prepared after the deadline or the disconnect is no answer
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(sparkles::Error::Cancelled.into());
        }
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            return Err(sparkles::Error::Timeout.into());
        }
        Ok(body)
    })
    .await?;
    Ok((
        [(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json"),
        )],
        body,
    )
        .into_response())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateBody {
    name: String,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    at: Option<String>,
    #[serde(default)]
    protected: bool,
    #[serde(default)]
    note: Option<String>,
}

/// `POST /$/branches/{ds}`: create a branch.
pub(crate) async fn create(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    body: Bytes,
) -> ApiResult {
    let actor = crate::audit::Actor::request(&p);
    let mut pending_failure = None;
    let result = create_inner(st, name.clone(), p, body, &actor, &mut pending_failure).await;
    if let (Some(branch), Err(error)) = (&pending_failure, &result) {
        actor.failed_branch("branch_created", Some(&name), branch, error.audit_code());
    }
    result
}

async fn create_inner(
    st: Arc<AppState>,
    name: String,
    p: Principal,
    body: Bytes,
    actor: &crate::audit::Actor,
    pending_failure: &mut Option<String>,
) -> ApiResult {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    let b: CreateBody = serde_json::from_slice(&body)
        .map_err(|e| invalid("invalid-branch", format!("invalid request body: {e}")))?;
    let from = b.from.clone().unwrap_or_else(|| MAIN.to_string());
    check(&p, &name, &from, Level::Read, None)?;
    // the new name: write on it, through the branches endpoint
    let q = on_branch(&name, &b.name);
    if p.level_at(&q, Endpoint::Branches)
        .is_none_or(|l| l < Level::Write)
    {
        return Err(forbidden(format!(
            "write access to branch {} of /{name} required",
            b.name
        )));
    }
    whole(&p, &name, &from)?;
    whole(&p, &name, &b.name)?;
    *pending_failure = Some(b.name.clone());
    let at = match &b.at {
        Some(a) => a.parse::<At>()?,
        None => At::Head,
    };
    let o = BranchOptions {
        from,
        at,
        protected: b.protected,
        note: b.note,
    };
    let new = b.name.clone();
    let identity = ds.store.dataset_id();
    let actor = actor.clone();
    let audit_name = name.clone();
    // Failure ownership transfers from the authorized handler to its worker.
    *pending_failure = None;
    let info = blocking(move || {
        let result: ApiResult<_> = {
            // names change only under the lock the scratch-branch expiry deletes under
            let _marks = crate::assist::SCRATCH_MARKS.lock();
            ds.store.create_branch(&new, &o).map_err(Into::into)
        };
        match &result {
            Ok(info) => crate::audit::dataset(
                "branch_created",
                Some(&audit_name),
                Some(identity),
                &actor,
                crate::audit::Fields {
                    branch: Some(&info.name),
                    branch_id: Some(info.id),
                    source: info.from.as_ref().and_then(|from| from.branch.as_deref()),
                    source_commit: info.from.as_ref().map(|from| from.seq),
                    ..Default::default()
                },
            ),
            Err(error) => actor.failed_branch(
                "branch_created",
                Some(&audit_name),
                &new,
                error.audit_code(),
            ),
        }
        result
    })
    .await?;
    let loc = format!("/$/branches/{name}/{}", path_segment(&info.name));
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, loc)],
        Json(branch_json(&info)),
    )
        .into_response())
}

/// `PATCH /$/branches/{ds}/{name}`: change `protected` or `note` (`null` removes it),
/// rename the branch, or clear its scratch mark with `scratch: false` (C17 §5.7), which
/// needs `admin` and turns a scratch branch into an ordinary one.
pub(crate) async fn patch_branch(
    State(st): St,
    Path((name, branch)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    body: Bytes,
) -> ApiResult {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    let v: J = serde_json::from_slice(&body)
        .map_err(|e| invalid("invalid-branch", format!("invalid request body: {e}")))?;
    let obj = v
        .as_object()
        .ok_or_else(|| invalid("invalid-branch", "the body is a JSON object"))?;
    if let Some(k) = obj.keys().find(|k| {
        !matches!(
            k.as_str(),
            "protected" | "note" | "name" | "scratch" | "sharedWith"
        )
    }) {
        return Err(invalid(
            "invalid-branch",
            format!("unknown field {k}: name, protected, note, scratch and sharedWith can change"),
        ));
    }
    let unscratch = match obj.get("scratch") {
        None => false,
        Some(J::Bool(false)) => true,
        Some(_) => {
            return Err(invalid(
                "invalid-branch",
                "scratch: false, which clears the mark; the MCP tool create_branch makes scratch branches",
            ));
        }
    };
    let shared_with = match obj.get("sharedWith") {
        None => None,
        Some(J::Array(items)) => {
            let mut raw = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(invalid(
                        "invalid-branch",
                        "sharedWith: an array of principal id strings",
                    ));
                };
                raw.push(s.to_string());
            }
            Some(
                sparkles::branch::Scratch::validate_shared_with(&raw)
                    .map_err(|m| invalid("invalid-branch", m))?,
            )
        }
        Some(_) => {
            return Err(invalid(
                "invalid-branch",
                "sharedWith: an array of principal id strings",
            ));
        }
    };
    if unscratch && shared_with.is_some() {
        return Err(invalid(
            "invalid-branch",
            "cannot combine scratch: false with sharedWith",
        ));
    }
    let rename = match obj.get("name") {
        None => None,
        Some(J::String(n)) if *n == branch => None,
        Some(J::String(n)) => Some(n.clone()),
        Some(_) => return Err(invalid("invalid-branch", "name: a string")),
    };
    let protected = match obj.get("protected") {
        None => None,
        Some(J::Bool(b)) => Some(*b),
        Some(_) => return Err(invalid("invalid-branch", "protected: true or false")),
    };
    let note = match obj.get("note") {
        None => None,
        Some(J::Null) => Some(None),
        Some(J::String(s)) => Some(Some(s.clone())),
        Some(_) => return Err(invalid("invalid-branch", "note: a string or null")),
    };
    if protected.is_some() || unscratch {
        check(&p, &name, &branch, Level::Admin, None)?;
    } else {
        check(&p, &name, &branch, Level::Write, Some(Endpoint::Branches))?;
    }
    if shared_with.is_some() && branch == MAIN {
        return Err(invalid(
            "invalid-branch",
            "main is not a scratch branch and cannot be handed off",
        ));
    }
    if let Some(new) = &rename {
        // a rename moves the branch out of the grants of its old name and into those of
        // the new one: write on both, whole datasets (protected admin is rechecked under
        // the scratch-marks lock below against the live branch UUID)
        let q = on_branch(&name, new);
        if p.level_at(&q, Endpoint::Branches)
            .is_none_or(|l| l < Level::Write)
        {
            return Err(forbidden(format!(
                "write access to branch {new} of /{name} required"
            )));
        }
        whole(&p, &name, &branch)?;
        whole(&p, &name, new)?;
    }
    let is_admin = p
        .level(&on_branch(&name, &branch))
        .is_some_and(|l| l >= Level::Admin);
    let caller_id = p.id();
    let d = ds.clone();
    let st_ren = st.clone();
    let p_check = p.clone();
    let ds_name = name.clone();
    let (b, r) = (branch.clone(), rename.clone());
    let info = blocking(move || {
        // P1-3: read live branch info, authorize against it, and bind every mutation to
        // its UUID under SCRATCH_MARKS so a concurrent rename/recreation cannot inherit
        // creator/admin authorization or overwrite a replacement branch.
        let _marks = crate::assist::SCRATCH_MARKS.lock();
        let initial = d.store.branch_info(&b)?;
        let expected_id = initial.id;
        if r.is_some() && initial.protected {
            check(&p_check, &ds_name, &b, Level::Admin, None)?;
        }
        if shared_with.is_some() {
            let Some(s) = &initial.scratch else {
                return Err(invalid(
                    "invalid-branch",
                    format!("branch {b} is not a scratch branch"),
                ));
            };
            if s.creator != caller_id && !is_admin {
                return Err(forbidden(format!(
                    "only creator {} or an admin may update sharedWith on scratch branch {b}",
                    s.creator
                )));
            }
        }
        let b = match &r {
            Some(new) => {
                let renamed = d.dataset.rename_branch_id(&b, expected_id, new)?.name;
                // Publish the renamed handle immediately beside the committed rename so a
                // cancelled request or a failing subsequent metadata update cannot leave
                // the server's branch map stale.
                st_ren.renamed_branch(&d, &b, &renamed);
                renamed
            }
            None => b,
        };
        if let Some(on) = protected {
            d.store.set_branch_protected_id(&b, expected_id, on)?;
        }
        if let Some(note) = note {
            d.store.set_branch_note_id(&b, expected_id, note)?;
        }
        if unscratch && b != sparkles::branch::MAIN {
            d.store
                .update_branch_scratch_id(&b, expected_id, None, |slot| {
                    *slot = None;
                    Ok(())
                })?;
        }
        if let Some(recipients) = shared_with {
            let recipients_clone = recipients.clone();
            let caller_id_clone = caller_id.clone();
            let b_err = b.clone();
            d.store
                .update_branch_scratch_id(&b, expected_id, None, move |slot| {
                    let Some(s) = slot.as_mut() else {
                        return Err(sparkles::branch::BranchError::error(
                            sparkles::branch::BranchErrorKind::Invalid,
                            "invalid-branch",
                            format!("branch {b_err} is not a scratch branch"),
                        ));
                    };
                    if s.creator != caller_id_clone && !is_admin {
                        return Err(Error::NotPermitted(format!(
                            "only creator {} or an admin may update sharedWith on scratch branch {b_err}",
                            s.creator
                        )));
                    }
                    s.shared_with = recipients_clone.clone();
                    Ok(())
                })?;
        }
        Ok(d.store.branch_info(&b)?)
    })
    .await?;
    let mut j = branch_json(&info);
    let Some(new) = rename else {
        return Ok(Json(j).into_response());
    };
    // grants name branches in the configuration, which a rename leaves as written
    let changing = grants_changing(&st, &name, &branch, &new);
    if !changing.is_empty() {
        tracing::warn!(
            target: "sparkles::http::branches",
            "/{name}: renaming branch {branch} to {new} changes what {} grant{} cover: {}",
            changing.len(),
            if changing.len() == 1 { "" } else { "s" },
            changing.join("; ")
        );
    }
    j["grantsChanged"] = json!(changing.len());
    let loc = format!("/$/branches/{name}/{}", path_segment(&new));
    Ok(([(header::LOCATION, loc)], Json(j)).into_response())
}

/// The configured grants that cover one of branches `old` and `new` of `ds` but not
/// the other.
fn grants_changing(st: &AppState, ds: &str, old: &str, new: &str) -> Vec<String> {
    #[cfg(feature = "auth")]
    if let Some(a) = &st.auth {
        return a.policy().branch_grants_changing(ds, old, new);
    }
    let _ = (st, ds, old, new);
    Vec::new()
}

/// `DELETE /$/branches/{ds}/{name}`: delete a branch (`?force=true` with unmerged
/// commits, `?releaseHolds=true`, which needs `admin`, while source holds name it).
pub(crate) async fn delete_branch(
    State(st): St,
    Path((name, branch)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult {
    let actor = crate::audit::Actor::request(&p);
    delete_branch_inner(st, name, branch, p, uri, &actor).await
}

async fn delete_branch_inner(
    st: Arc<AppState>,
    name: String,
    branch: String,
    p: Principal,
    uri: Uri,
    actor: &crate::audit::Actor,
) -> ApiResult {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let flag = |k: &str| matches!(params.get(k), Some("true" | "1" | ""));
    let o = sparkles::branch::DeleteOptions {
        force: flag("force"),
        reparent: flag("reparent"),
        release_holds: flag("releaseHolds"),
    };
    check(&p, &name, &branch, Level::Write, Some(Endpoint::Branches))?;
    // Releasing source holds gives up retained evidence, a retention decision for the
    // whole dataset: a hold that names this branch can also hold main's commits, so it
    // takes what the hold routes take.
    if o.release_holds && !p.admin_everywhere(&name) {
        return Err(forbidden(format!(
            "releasing source holds needs admin on every branch and graph of /{name}"
        )));
    }
    // P1-3: bind protected/scratch-participant authorization and deletion to the branch's
    // live UUID under SCRATCH_MARKS inside the blocking worker so a concurrent replacement
    // cannot inherit authorization from a prior branch of the same name.
    let actor = actor.clone();
    let identity = ds.store.dataset_id();
    blocking(move || {
        let mut deleted_id = None;
        let mut authorized = false;
        let result = (|| -> ApiResult {
            {
                let _marks = crate::assist::SCRATCH_MARKS.lock();
                if branch != MAIN {
                    let info = match ds.store.branch_info(&branch) {
                        Ok(info) => info,
                        Err(e) => {
                            whole(&p, &name, &branch)?;
                            authorized = true;
                            return Err(e.into());
                        }
                    };
                    if info.protected {
                        check(&p, &name, &branch, Level::Admin, None)?;
                    }
                    // the rule of creation and merges, relaxed as in C17 §5.7 & C33: grants limited to
                    // some graphs delete only scratch branches their holder created or was handed off to
                    let own = info
                        .scratch
                        .as_ref()
                        .is_some_and(|s| s.allows_participant(&p.id()));
                    if !own {
                        whole(&p, &name, &branch)?;
                    }
                    authorized = true;
                    deleted_id = Some(info.id);
                    ds.dataset.delete_branch_with_id(&branch, info.id, &o)?;
                } else {
                    authorized = true;
                    ds.dataset.delete_branch_with(&branch, &o)?;
                }
            }
            ds.branches.lock().remove(&branch);
            #[cfg(feature = "mcp")]
            crate::mcp::memory::pending::touch(&st, &name);
            crate::audit::dataset(
                "branch_deleted",
                Some(&name),
                Some(identity),
                &actor,
                crate::audit::Fields {
                    branch: Some(&branch),
                    branch_id: deleted_id,
                    ..Default::default()
                },
            );
            Ok(StatusCode::NO_CONTENT.into_response())
        })();
        if authorized && let Err(error) = &result {
            actor.failed_branch("branch_deleted", Some(&name), &branch, error.audit_code());
        }
        result
    })
    .await
}

/// A term of a resolution, in N-Triples (Turtle literals such as `33` too).
fn parse_term(s: &str, what: &str) -> ApiResult<oxrdf::Term> {
    let doc = format!("<urn:x-s> <urn:x-p> {s} .");
    let bad = || invalid("invalid-merge", format!("{what}: not a term: {s}"));
    let q = oxrdfio::RdfParser::from_format(RdfFormat::Turtle)
        .for_slice(doc.as_bytes())
        .next()
        .ok_or_else(bad)?
        .map_err(|_| bad())?;
    Ok(q.object)
}

fn parse_resolution(v: &J) -> ApiResult<Resolution> {
    let graph = match v.get("graph") {
        None | Some(J::Null) => oxrdf::GraphName::DefaultGraph,
        Some(J::String(s)) => match parse_term(s, "graph")? {
            oxrdf::Term::NamedNode(n) => oxrdf::GraphName::NamedNode(n),
            oxrdf::Term::BlankNode(b) => oxrdf::GraphName::BlankNode(b),
            _ => return Err(invalid("invalid-merge", "graph: an IRI or blank node")),
        },
        Some(_) => return Err(invalid("invalid-merge", "graph: a string or null")),
    };
    let subject = match v.get("subject").and_then(J::as_str) {
        Some(s) => Some(parse_term(s, "subject")?),
        None => None,
    };
    let predicate = match v.get("predicate").and_then(J::as_str) {
        Some(s) => match parse_term(s, "predicate")? {
            oxrdf::Term::NamedNode(n) => Some(n),
            _ => return Err(invalid("invalid-merge", "predicate: an IRI")),
        },
        None => None,
    };
    let take = match v.get("take").and_then(J::as_str) {
        Some("objects") => {
            let objs = v
                .get("objects")
                .and_then(J::as_array)
                .ok_or_else(|| invalid("invalid-merge", "take objects needs objects"))?;
            let mut out = Vec::new();
            for o in objs {
                let s = o
                    .as_str()
                    .ok_or_else(|| invalid("invalid-merge", "objects: strings"))?;
                out.push(parse_term(s, "objects")?);
            }
            Take::Objects(out)
        }
        Some(t) => Take::parse(t).ok_or_else(|| {
            invalid(
                "invalid-merge",
                format!("take: ours, theirs, base, union or objects, not {t}"),
            )
        })?,
        None => return Err(invalid("invalid-merge", "a resolution needs take")),
    };
    Ok(Resolution {
        graph,
        subject,
        predicate,
        take,
    })
}

/// The server's limits on the checks of a merge gate: the query limits of its requests
/// and the server's query memory pool (spec C31).
pub(crate) fn gate_limits(st: &AppState) -> sparkles::guard::GateLimits {
    sparkles::guard::GateLimits {
        max_memory_bytes: st.limits.query_memory_bytes,
        max_rows: Some(st.limits.max_rows),
        max_rows_produced: st.limits.max_rows_produced,
        max_results: None,
        max_report_bytes: None,
        pool: st.catalog.pool().cloned(),
    }
}

/// What a merge request asks for: source, target and options.
pub(crate) struct MergeAsk {
    pub(crate) source: String,
    pub(crate) target: String,
    pub(crate) o: MergeOptions,
    pub(crate) dry_run: bool,
}

pub(crate) fn merge_options(st: &AppState, v: &J, preview: bool) -> ApiResult<MergeAsk> {
    let s = |k: &str| v.get(k).and_then(J::as_str).map(str::to_string);
    let source = s("source").ok_or_else(|| invalid("invalid-merge", "source is required"))?;
    let target = s("target").unwrap_or_else(|| MAIN.to_string());
    let mut o = MergeOptions {
        max_quads: st.limits.max_rows as u64,
        deadline: Some(std::time::Instant::now() + st.default_timeout.max(Duration::from_secs(60))),
        gate_limits: gate_limits(st),
        ..Default::default()
    };
    match s("ff").as_deref() {
        None | Some("auto") => {}
        Some("only") => o.ff_only = true,
        Some("replay") => o.replay = true,
        Some(x) => {
            return Err(invalid(
                "invalid-merge",
                format!("ff: auto, only or replay, not {x}"),
            ));
        }
    }
    match v.get("squash") {
        None | Some(J::Null) => {}
        Some(J::Bool(b)) => o.squash = *b,
        Some(_) => return Err(invalid("invalid-merge", "squash: true or false")),
    }
    if let Some(c) = s("conflicts") {
        o.scope = ConflictScope::parse(&c).ok_or_else(|| {
            invalid(
                "invalid-merge",
                format!("conflicts: cell, subject or quad, not {c}"),
            )
        })?;
    }
    match s("onConflict").as_deref() {
        None | Some("fail") => {}
        Some(t) => {
            o.on_conflict = Some(Take::parse(t).filter(|t| *t != Take::Base).ok_or_else(|| {
                invalid(
                    "invalid-merge",
                    format!("onConflict: fail, ours, theirs or union, not {t}"),
                )
            })?)
        }
    }
    if let Some(x) = v.get("exempt") {
        o.exempt = predicates(x, "exempt")?;
    }
    if let Some(rs) = v.get("resolutions") {
        let rs = rs
            .as_array()
            .ok_or_else(|| invalid("invalid-merge", "resolutions: an array"))?;
        for r in rs {
            o.resolutions.push(parse_resolution(r)?);
        }
    }
    if let Some(e) = v.get("expect") {
        let e = e
            .as_object()
            .ok_or_else(|| invalid("invalid-merge", "expect must be an object"))?;
        let head = |field: &str| -> ApiResult<Option<u64>> {
            e.get(field)
                .map(|value| {
                    value.as_u64().ok_or_else(|| {
                        invalid(
                            "invalid-merge",
                            format!("expect.{field} must be an unsigned integer head"),
                        )
                    })
                })
                .transpose()
        };
        o.expect_source = head("source")?;
        o.expect_target = head("target")?;
        let id = |field: &str| -> ApiResult<Option<uuid::Uuid>> {
            e.get(field)
                .map(|id| {
                    id.as_str().and_then(|id| id.parse().ok()).ok_or_else(|| {
                        invalid(
                            "invalid-merge",
                            format!("expect.{field} must be a branch UUID"),
                        )
                    })
                })
                .transpose()
        };
        o.expect_target_id = id("targetId")?;
        o.expect_source_id = id("sourceId")?;
    }
    match s("inferences").as_deref() {
        None | Some("exclude") => {}
        Some("include") => o.include_inferences = true,
        Some(x) => {
            return Err(invalid(
                "invalid-merge",
                format!("inferences: exclude or include, not {x}"),
            ));
        }
    }
    if let Some(l) = v.get("limit") {
        o.limit =
            l.as_u64()
                .filter(|n| (1..=10_000).contains(n))
                .ok_or_else(|| invalid("invalid-merge", "limit: 1 to 10000"))? as usize;
    }
    if let Some(m) = s("message") {
        o.write.message = sparkles::annotations::validate_user_message(&m)?;
    }
    if let Some(g) = v.get("gateOverride") {
        o.gate_override = Some(gate_override(g)?);
    }
    let dry_run = match v.get("dryRun") {
        None | Some(J::Null) => false,
        Some(J::Bool(b)) => *b,
        Some(_) => {
            return Err(invalid("invalid-merge", "dryRun must be a boolean"));
        }
    } && !preview;
    Ok(MergeAsk {
        source,
        target,
        o,
        dry_run,
    })
}

/// `gateOverride` of a merge body: the reason and the blocking checks it accepts. The
/// principal is the caller, filled in once `admin` on the target is checked.
fn gate_override(v: &J) -> ApiResult<sparkles::guard::GateOverride> {
    let bad = || {
        invalid(
            "invalid-merge",
            "gateOverride: an object with a reason and the IRIs of the checks it accepts",
        )
    };
    let obj = v.as_object().ok_or_else(bad)?;
    if obj.keys().any(|k| k != "reason" && k != "checks") {
        return Err(bad());
    }
    let reason = obj
        .get("reason")
        .and_then(J::as_str)
        .filter(|r| !r.trim().is_empty())
        .ok_or_else(bad)?
        .to_string();
    let checks = obj
        .get("checks")
        .and_then(J::as_array)
        .ok_or_else(bad)?
        .iter()
        .map(|c| c.as_str().map(str::to_string).ok_or_else(bad))
        .collect::<ApiResult<Vec<_>>>()?;
    Ok(sparkles::guard::GateOverride {
        principal: String::new(),
        reason,
        checks,
    })
}

pub(crate) fn merge_json(r: &MergeReport, stale: Option<bool>) -> J {
    let side = |c: &NamedCommitRef| json!({ "branch": c.branch, "seq": c.seq });
    let commit = r.commit.as_ref().filter(|rc| rc.committed).map(|rc| {
        let mut j = json!(sparkles::commit::AnnotatedCommit {
            commit: &rc.commit,
            annotation: Some(&rc.annotation),
        });
        j["branch"] = json!(r.target.branch);
        j["branchId"] = json!(r.target.branch_id);
        // a merge that records its second parent
        if rc.commit.kind == sparkles::commit::CommitKind::Merge && !r.squashed {
            j["mergedFrom"] = commit_ref(&r.source);
        }
        j
    });
    let mut j = json!({
        "merged": r.merged,
        "upToDate": r.up_to_date,
        "fastForward": r.fast_forward,
        "squashed": r.squashed,
        "source": side(&r.source),
        "target": side(&r.target),
        "base": r.base.as_ref().map(side),
        "changes": { "inserted": r.inserted, "deleted": r.deleted },
        "conflicts": { "found": r.conflicts_found, "resolved": r.conflicts_resolved },
        "commit": commit,
        "replayed": (!r.replayed.is_empty()).then(|| {
            r.replayed
                .iter()
                .map(|c| json!({
                    "from": commit_ref(&c.from),
                    "commit": c.receipt.as_ref().map(|rc| rc.commit.seq),
                }))
                .collect::<Vec<J>>()
        }),
        "inferences": r.inferences_excluded.map(|n| json!({
            "excluded": n,
            "stale": stale.unwrap_or(false),
        })),
    });
    if let Some(v) = r.commit.as_ref().and_then(|rc| rc.validation.as_ref()) {
        j["validation"] = json!(v.as_ref());
    }
    if let Some(g) = &r.gate {
        j["gate"] = g.to_json();
    }
    if let Some(c) = &r.conflicts
        && let (Some(obj), Ok(J::Object(cj))) = (j.as_object_mut(), serde_json::to_value(c))
    {
        for (k, v) in cj {
            if k != "conflicts" {
                obj.insert(k, v);
            }
        }
        obj.insert("conflictCount".into(), json!(c.conflicts));
    }
    j
}

/// A merge of some kind: what it merges, and where.
#[derive(Clone, Debug)]
pub(crate) enum Op {
    Merge {
        source: String,
        target: String,
    },
    /// undo commit `commit` of `branch`'s history on that branch
    Revert {
        branch: String,
        commit: u64,
    },
    /// apply commit `commit` of `source`'s history to `branch`
    CherryPick {
        source: String,
        commit: u64,
        branch: String,
    },
}

impl Op {
    /// The branch the operation writes to.
    fn target(&self) -> &str {
        match self {
            Op::Merge { target, .. } => target,
            Op::Revert { branch, .. } | Op::CherryPick { branch, .. } => branch,
        }
    }

    /// The branch whose changes are merged: the source, or the reverted branch.
    fn source(&self) -> &str {
        match self {
            Op::Merge { source, .. } | Op::CherryPick { source, .. } => source,
            Op::Revert { branch, .. } => branch,
        }
    }

    fn run(&self, s: &sparkles::store::Store, o: &MergeOptions) -> sparkles::Result<MergeOutcome> {
        match self {
            Op::Merge { source, target } => s.merge(source, target, o),
            Op::Revert { branch, commit } => s.revert(branch, *commit, o),
            Op::CherryPick {
                source,
                commit,
                branch,
            } => s.cherry_pick(source, *commit, branch, o),
        }
    }

    fn preview(
        &self,
        s: &sparkles::store::Store,
        o: &MergeOptions,
    ) -> sparkles::Result<MergeReport> {
        match self {
            Op::Merge { source, target } => s.preview_merge(source, target, o),
            Op::Revert { branch, commit } => s.preview_revert(branch, *commit, o),
            Op::CherryPick {
                source,
                commit,
                branch,
            } => s.preview_cherry_pick(source, *commit, branch, o),
        }
    }

    /// The caller's access: read on what is merged, write on the target, from grants
    /// without graph restrictions.
    fn access(&self, p: &Principal, ds: &str) -> ApiResult<()> {
        let source = self.source();
        check(p, ds, source, Level::Read, Some(Endpoint::Merge))?;
        check(p, ds, self.target(), Level::Write, Some(Endpoint::Merge))?;
        whole(p, ds, source)?;
        whole(p, ds, self.target())
    }

    /// The result's JSON: the merge fields, and what a revert undid.
    fn json(&self, r: &MergeReport, stale: Option<bool>) -> J {
        let mut j = merge_json(r, stale);
        if let Op::Revert { branch, commit } = self {
            j["reverted"] = json!({ "branch": branch, "seq": commit });
        }
        if let Op::CherryPick { source, commit, .. } = self {
            j["picked"] = json!({ "branch": source, "seq": commit });
        }
        j
    }
}

/// `GET /$/merge/{ds}?source=&target=`: what a merge would do, without writing.
pub(crate) async fn preview(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = main_dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let v = query_options(&params, &["source", "target", "ff"])?;
    let ask = merge_options(&st, &v, true)?;
    let op = Op::Merge {
        source: ask.source,
        target: ask.target,
    };
    if params
        .get("entailments")
        .map(|value| dry_run::flag(value, "entailments"))
        .transpose()?
        .unwrap_or(false)
    {
        return preview_entailments(&st, &p, &name, ds, op, ask.o, &params, &headers).await;
    }
    run_preview(&p, &name, ds, op, ask.o).await
}

/// Merge options given as query parameters (the previews), as the JSON body has them.
fn query_options(params: &Params, own: &[&str]) -> ApiResult<J> {
    let mut v = serde_json::Map::new();
    for k in own
        .iter()
        .copied()
        .chain(["conflicts", "onConflict", "inferences"])
    {
        if let Some(x) = params.get(k) {
            v.insert(k.into(), x.into());
        }
    }
    if let Some(x) = params.get("squash") {
        v.insert("squash".into(), matches!(x, "true" | "1" | "").into());
    }
    let exempt = params.all("exempt");
    if !exempt.is_empty() {
        v.insert("exempt".into(), exempt.into());
    }
    if let Some(l) = params.get("limit") {
        v.insert(
            "limit".into(),
            l.parse::<u64>()
                .map_err(|_| invalid("invalid-merge", "limit: 1 to 10000"))?
                .into(),
        );
    }
    Ok(J::Object(v))
}

async fn run_preview(
    p: &Principal,
    name: &str,
    ds: Arc<Dataset>,
    op: Op,
    o: MergeOptions,
) -> ApiResult {
    op.access(p, name)?;
    let owner = ds.store.owner_dataset_id();
    let op2 = op.clone();
    let r = blocking(move || Ok(op2.preview(&ds.store, &o)?)).await?;
    Ok(with_report(
        Json(op.json(&r, None)).into_response(),
        owner,
        &r,
        r.target.seq,
    ))
}

/// Compute the target before/after the complete merge candidate under pinned heads.
#[allow(clippy::too_many_arguments)]
async fn preview_entailments(
    st: &Arc<AppState>,
    p: &Principal,
    name: &str,
    ds: Arc<Dataset>,
    op: Op,
    mut options: MergeOptions,
    params: &Params,
    headers: &HeaderMap,
) -> ApiResult {
    op.access(p, name)?;
    let target = st.branch_dataset(&ds, op.target())?;
    let mut parameters = Params(params.0.clone());
    parameters.0.push(("dryRun".into(), "true".into()));
    let dry = dry_run::parse(st, &parameters, headers)?.expect("explicit dry run");
    let (cancel, _guard) = cancel_on_drop();
    options.cancel = Some(cancel.clone());
    options.write.cancel = Some(cancel);
    options.write.deadline = options.deadline;
    let request = dry_run::Request::for_write(
        st,
        headers,
        &parameters,
        &dry,
        false,
        Some(p),
        &target,
        &options.write,
    )?;
    options.write.dry_run = Some(dry);
    let op2 = op.clone();
    blocking(move || {
        let report = op2.preview(&ds.store, &options)?;
        if report.target.branch_id != target.store.branch_id() {
            return Err(
                Error::PreconditionFailed("the preview target identity changed".into()).into(),
            );
        }
        let mut doc = op2.json(&report, None);
        if report.conflicts.is_some() && report.conflicts_found > report.conflicts_resolved {
            doc["entailments"] = J::Null;
            doc["entailmentsUnavailable"] =
                json!("resolve the merge conflicts to compute a candidate");
            return Ok(with_report(
                Json(doc).into_response(),
                ds.store.owner_dataset_id(),
                &report,
                report.target.seq,
            ));
        }
        options.expect_source = Some(report.source.seq);
        options.expect_target = Some(report.target.seq);
        options.expect_target_id = Some(report.target.branch_id);
        match op2.run(&ds.store, &options) {
            Err(Error::DryRun(preview)) => {
                if preview.branch_id != report.target.branch_id
                    || preview.dataset_id != target.store.owner_dataset_id()
                {
                    return Err(Error::PreconditionFailed(
                        "the preview target identity changed".into(),
                    )
                    .into());
                }
                let checked = request.json_checked(&target, &preview)?;
                doc["entailments"] = checked.get("entailments").cloned().unwrap_or(J::Null);
                if let Some(reason) = checked.get("entailmentsUnavailable") {
                    doc["entailmentsUnavailable"] = reason.clone();
                }
                doc["previewOutcome"] = json!(preview.outcome().name());
            }
            Ok(MergeOutcome::UpToDate(_)) => {
                doc["entailments"] = request.unchanged_entailments(&target, report.target.seq)?;
            }
            Ok(MergeOutcome::Conflicts(_)) => {
                return Err(invalid(
                    "head-moved",
                    "merge conflicts changed while computing the preview",
                ));
            }
            Ok(MergeOutcome::Merged(_)) => {
                return Err(err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "a merge dry run unexpectedly committed",
                ));
            }
            Err(error) => return Err(error.into()),
        }
        Ok(with_report(
            Json(doc).into_response(),
            ds.store.owner_dataset_id(),
            &report,
            report.target.seq,
        ))
    })
    .await
}

fn analysis_parameters(value: &J) -> ApiResult<Params> {
    let mut params = Params(Vec::new());
    match value.get("entailments") {
        None | Some(J::Null) | Some(J::Bool(false)) => {}
        Some(J::Bool(true)) => params.0.push(("entailments".into(), "true".into())),
        Some(_) => {
            return Err(invalid(
                "invalid-merge",
                "entailments must be true or false",
            ));
        }
    }
    for key in [
        "profile",
        "rules",
        "inputs",
        "vocabularies",
        "geoDefaultGeometry",
        "timeout",
        "maxMemory",
        "maxInferred",
        "threads",
    ] {
        if let Some(value) = value.get(key) {
            params.0.push((
                key.into(),
                if let Some(text) = value.as_str() {
                    text.to_string()
                } else {
                    value.to_string()
                },
            ));
        }
    }
    Ok(params)
}

/// `POST /$/merge/{ds}`: merge, or (`dryRun`) preview the merge commit with the
/// target's write-time validation and quota.
pub(crate) async fn merge(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    let v: J = serde_json::from_slice(&body)
        .map_err(|e| invalid("invalid-merge", format!("invalid request body: {e}")))?;
    let ask = merge_options(&st, &v, false)?;
    let op = Op::Merge {
        source: ask.source,
        target: ask.target,
    };
    execute(&st, &p, &name, ds, &headers, &v, op, ask.o, ask.dry_run).await
}

/// The options of a revert or a cherry-pick: the JSON body's merge options, which may
/// not choose how fast-forwards are made or squash.
fn pick_options(st: &AppState, body: &Bytes, preview: bool) -> ApiResult<(J, MergeAsk)> {
    let mut v: J = if body.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice(body)
            .map_err(|e| invalid("invalid-merge", format!("invalid request body: {e}")))?
    };
    let obj = v
        .as_object_mut()
        .ok_or_else(|| invalid("invalid-merge", "the body is a JSON object"))?;
    if obj.contains_key("gateOverride") {
        return Err(invalid(
            "invalid-merge",
            "gateOverride applies to merges: a branch that requires gate suites is protected, and a protected branch refuses reverts and cherry-picks",
        ));
    }
    for k in ["source", "target", "ff", "squash", "base"] {
        if obj.contains_key(k) {
            return Err(invalid(
                "invalid-merge",
                format!("{k} does not apply here: the query names the branches and the commit"),
            ));
        }
    }
    if let Some(e) = obj.get("expect")
        && (e.get("source").is_some() || e.get("sourceId").is_some())
    {
        return Err(invalid(
            "invalid-merge",
            "expect takes target and targetId here: the query names the commit, which does not move",
        ));
    }
    obj.insert("source".into(), MAIN.into());
    let ask = merge_options(st, &v, preview)?;
    Ok((v, ask))
}

/// `commit=N` of a revert or a cherry-pick.
fn commit_param(params: &Params) -> ApiResult<u64> {
    let c = params
        .get("commit")
        .ok_or_else(|| invalid("invalid-merge", "commit is required"))?;
    c.strip_prefix("commit:")
        .unwrap_or(c)
        .parse()
        .map_err(|_| invalid("invalid-merge", format!("commit: a commit number, not {c}")))
}

/// The branch `branch=` names (default `main`).
fn branch_param(params: &Params) -> String {
    params.get("branch").unwrap_or(MAIN).to_string()
}

/// `GET /$/revert/{ds}?branch=&commit=`: what reverting the commit would do.
pub(crate) async fn preview_revert(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult {
    let ds = main_dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let mut v = query_options(&params, &[])?;
    v["source"] = MAIN.into();
    let ask = merge_options(&st, &v, true)?;
    let op = Op::Revert {
        branch: branch_param(&params),
        commit: commit_param(&params)?,
    };
    run_preview(&p, &name, ds, op, ask.o).await
}

/// `POST /$/revert/{ds}?branch=&commit=`: revert a commit of the branch's history on the
/// branch, with the merge options of the JSON body, if any.
pub(crate) async fn revert(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> ApiResult {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let (v, ask) = pick_options(&st, &body, false)?;
    let op = Op::Revert {
        branch: branch_param(&params),
        commit: commit_param(&params)?,
    };
    execute(&st, &p, &name, ds, &headers, &v, op, ask.o, ask.dry_run).await
}

/// Run a merge of some kind and answer its result: `200` with the result, `409` with
/// the conflicts, or for a dry run the write preview with the merge fields.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute(
    st: &Arc<AppState>,
    p: &Principal,
    name: &str,
    ds: Arc<Dataset>,
    headers: &HeaderMap,
    v: &J,
    op: Op,
    mut o: MergeOptions,
    dry_run: bool,
) -> ApiResult {
    // A gate override is an administrator's decision about this target, recorded under
    // the name the caller authenticated with (spec C31). Every refusal of a merge that
    // asked for one is audited, from the first access check on.
    if let Some(g) = &mut o.gate_override {
        // without authentication, the server's operator
        g.principal = p.log_name().unwrap_or_else(|| "local".into());
    }
    if let Err(e) = op.access(p, name) {
        if let Some(g) = &o.gate_override {
            audit_override_refused(name, op.target(), g, api_code(&e));
        }
        return Err(e);
    }
    // C33 approval queue (P1-1 / r2 P1.1): bind the live source branch (failing closed on
    // any source lookup error), enforce reviewer eligibility upfront, and re-verify live
    // source identity, name, review-queue mark, and policy right before publication.
    if matches!(op, Op::Merge { .. } | Op::CherryPick { .. }) && op.target() == MAIN {
        let source_name = op.source().to_string();
        let source_info = match ds.store.branch_info(&source_name) {
            Ok(info) => info,
            Err(e) => return Err(refused_override(name, &op, &o, dry_run, e.into())),
        };
        if let Err((status, code, msg)) =
            crate::assist::check_publish_to_main(st, &ds, p, Some(&source_info))
        {
            let sc = StatusCode::from_u16(status).unwrap_or(StatusCode::FORBIDDEN);
            let e = err_code(sc, code, msg);
            return Err(refused_override(name, &op, &o, dry_run, e));
        }
        o.expect_source_id.get_or_insert(source_info.id);
        let check_st = st.clone();
        let check_ds = ds.clone();
        let check_p = p.clone();
        let source_id = source_info.id;
        let prev = o.write.before_publish.take();
        let hook = sparkles::guard::PublishHook::branch_metadata(move || {
            let Some((live_name, live_scratch)) =
                check_ds.store.branch_name_and_scratch_by_id(source_id)?
            else {
                return Err(Error::PreconditionFailed(
                    "source branch no longer exists under its authorized identity".into(),
                ));
            };
            if live_name != source_name {
                return Err(Error::PreconditionFailed(
                    "source branch was renamed before publication".into(),
                ));
            }
            let settings =
                crate::assist::try_memory_settings(&check_st, &check_ds).map_err(|msg| {
                    Error::invalid(format!("cannot enforce sparqlUpdates policy: {msg}"))
                })?;
            if crate::assist::matched_agent_policy(&check_p, &settings, |a| {
                a.sparql_updates == crate::assist::ConversationFacts::Review
            })
            .is_some()
            {
                return Err(Error::NotPermitted(
                    "sparqlUpdates review policy requires another reviewer to merge into main"
                        .into(),
                ));
            }
            if let Some(s) = &live_scratch
                && let Some(q) = &s.review_queue
                && q.kind == "sparqlUpdates"
                && q.target == MAIN
                && !check_p.is_local()
                && (s.creator == check_p.id()
                    || crate::assist::principal_matches_agent_key(&check_p, &q.agent))
            {
                return Err(Error::NotPermitted(
                    "another reviewer must approve and merge this review queue into main".into(),
                ));
            }
            Ok(())
        });
        o.write.before_publish = Some(match prev {
            Some(prev) => sparkles::guard::PublishHook::compose(prev, hook),
            None => hook,
        });
    }
    if let Some(a) = p.log_name() {
        o.write.author = Some(a.into());
    }
    if let Some(g) = &o.gate_override
        && let Err(e) = check(p, name, op.target(), Level::Admin, None)
    {
        audit_override_refused(name, op.target(), g, api_code(&e));
        return Err(e);
    }
    // The steps before the merge runs refuse a parsed override's merge on the record.
    let prepared = (|| -> ApiResult<_> {
        let params = analysis_parameters(v)?;
        let requested = params.get("entailments").is_some();
        if requested && !dry_run {
            return Err(invalid("invalid-merge", "entailments requires a dry run"));
        }
        let retained = if requested {
            let mut parameters = Params(params.0.clone());
            parameters.0.push(("dryRun".into(), "true".into()));
            dry_run::parse(st, &parameters, headers)?
        } else {
            None
        };
        Ok((params, requested, retained))
    })();
    let (params, requested, retained) = match prepared {
        Ok(p) => p,
        Err(e) => return Err(refused_override(name, &op, &o, dry_run, e)),
    };
    let (cancel, _analysis_guard) = cancel_on_drop();
    if requested {
        o.write.deadline = o.deadline;
    }
    let dr = dry_run.then(|| sparkles::preview::DryRun {
        changes: v
            .get("changes")
            .and_then(J::as_u64)
            .unwrap_or(0)
            .min(sparkles::preview::MAX_LISTED_CHANGES as u64) as usize,
        all_changes: false,
        max_changes: st.limits.max_rows as u64,
        retain_states: retained.is_some(),
        state_max_memory: retained.as_ref().and_then(|dry| dry.state_max_memory),
    });
    o.write.dry_run = dr.clone();
    let tds = match st.branch_dataset(&ds, op.target()) {
        Ok(t) => t,
        Err(e) => return Err(refused_override(name, &op, &o, dry_run, e.into())),
    };
    if dr.is_none() && respond_async(headers) {
        return start_task(st, name, ds, op, o);
    }
    // a request merge stops when its client goes away, before anything is published
    o.cancel = Some(cancel.clone());
    o.write.cancel = Some(cancel);
    let response = match dr
        .as_ref()
        .map(|dry| {
            dry_run::Request::for_write(st, headers, &params, dry, false, Some(p), &tds, &o.write)
        })
        .transpose()
    {
        Ok(r) => r,
        Err(e) => return Err(refused_override(name, &op, &o, dry_run, e)),
    };
    let reasoned = tds.read_reasoning().is_some();
    let d = ds.clone();
    let (op2, o2) = (op.clone(), o.clone());
    let t0 = std::time::Instant::now();
    // The override's audit event is written by the worker that merged, under the
    // request's dispatcher, so it is written even when the client is gone by then.
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    let audited = name.to_string();
    let out = blocking(move || {
        Ok(match op2.run(&d.store, &o2) {
            Err(Error::DryRun(p)) => Err(*p),
            Ok(o) => {
                if let MergeOutcome::Merged(r) = &o {
                    tracing::dispatcher::with_default(&dispatch, || {
                        audit_gate_override(&audited, r)
                    });
                }
                Ok(o)
            }
            Err(e) => return Err(e.into()),
        })
    })
    .await;
    let secs = t0.elapsed().as_secs_f64();
    let out = match out {
        Ok(o) => o,
        Err(e) => {
            count_merge(st, name, "refused", None, secs);
            if let Some(g) = o.gate_override.as_ref().filter(|_| !dry_run) {
                audit_override_refused(name, op.target(), g, api_code(&e));
            }
            return Err(e);
        }
    };
    if let Ok(o) = &out {
        count_outcome(st, name, o, secs);
    }
    match out {
        Err(preview) => {
            if preview.branch_id != tds.store.branch_id()
                || preview.dataset_id != tds.store.owner_dataset_id()
            {
                return Err(Error::PreconditionFailed(
                    "the preview target identity changed".into(),
                )
                .into());
            }
            let preview_id = preview.branch_id;
            let preview_head = preview.head.seq;
            let gate = preview.gate.clone();
            // a dry run: the C15 preview of the merge commit, with the merge fields
            let req = response.expect("only a dry run previews");
            let target = tds.clone();
            let mut doc = blocking(move || req.json_checked(&target, &preview)).await?;
            let d = ds.clone();
            let mut po = o;
            bind_preview(&mut po, preview_id, preview_head, gate.as_ref());
            let op2 = op.clone();
            let mut fields = blocking(move || Ok(op2.preview(&d.store, &po)?)).await?;
            // the preview does not run the gate: the dry run's own verdict is the one
            fields.gate = gate;
            if let Some(obj) = doc.as_object_mut() {
                obj.insert("merge".into(), op.json(&fields, None));
            }
            Ok(with_report(
                Json(doc).into_response(),
                ds.store.owner_dataset_id(),
                &fields,
                preview_head,
            ))
        }
        Ok(MergeOutcome::Conflicts(c)) => {
            if let Some(g) = o.gate_override.as_ref().filter(|_| !dry_run) {
                audit_override_refused(name, op.target(), g, MERGE_CONFLICT);
            }
            Err(ApiError(
                StatusCode::CONFLICT,
                serde_json::to_value(c.as_ref()).unwrap_or_default(),
            ))
        }
        Ok(MergeOutcome::UpToDate(r)) => {
            let mut doc = op.json(&r, None);
            if requested {
                if r.target.branch_id != tds.store.branch_id() {
                    return Err(Error::PreconditionFailed(
                        "the preview target identity changed".into(),
                    )
                    .into());
                }
                let target = tds.clone();
                let req = response.expect("analysis requires dry run");
                let commit = r.target.seq;
                doc["entailments"] =
                    blocking(move || req.unchanged_entailments(&target, commit)).await?;
            }
            Ok(with_report(
                Json(doc).into_response(),
                ds.store.owner_dataset_id(),
                &r,
                r.target.seq,
            ))
        }
        Ok(MergeOutcome::Merged(r)) => {
            // a merged review branch leaves the memory review inbox
            #[cfg(feature = "mcp")]
            crate::mcp::memory::pending::touch(st, name);
            let stale = reasoned && (r.inserted + r.deleted) > 0;
            let seq = r.commit.as_ref().map_or(r.target.seq, |c| c.commit.seq);
            let resp = Json(op.json(&r, Some(stale))).into_response();
            Ok(with_report(resp, ds.store.owner_dataset_id(), &r, seq))
        }
    }
}

/// `e`, after auditing it as the refusal of the gate override `o` names, if any. A dry
/// run would not merge in any case, so its refusals here are not audited.
fn refused_override(name: &str, op: &Op, o: &MergeOptions, dry_run: bool, e: ApiError) -> ApiError {
    if let Some(g) = o.gate_override.as_ref().filter(|_| !dry_run) {
        audit_override_refused(name, op.target(), g, api_code(&e));
    }
    e
}

/// The options of the preview that gives a dry run's merge fields: no dry run, and
/// bound to the target the dry run wrote to and, when it ran a gate, to the source the
/// verdict judged, so the fields and the verdict describe one candidate. The MCP
/// `merge_branch` dry run binds its preview the same way.
pub(crate) fn bind_preview(
    po: &mut MergeOptions,
    target_id: uuid::Uuid,
    target_head: u64,
    gate: Option<&sparkles::guard::GateVerdict>,
) {
    po.write.dry_run = None;
    po.expect_target_id = Some(target_id);
    po.expect_target = Some(target_head);
    if let Some(source) = gate.and_then(|g| g.source.as_ref()) {
        po.expect_source_id = Some(source.branch_id);
        po.expect_source = Some(source.seq);
    }
}

/// Whether the request asks for an asynchronous answer (RFC 7240 `Prefer:
/// respond-async`).
fn respond_async(h: &HeaderMap) -> bool {
    h.get_all("prefer").iter().any(|v| {
        v.to_str().is_ok_and(|s| {
            s.split(',')
                .any(|p| p.trim().eq_ignore_ascii_case("respond-async"))
        })
    })
}

/// Run a merge as a cancellable task: `202` with the task and `Location: /$/tasks/{id}`.
/// The task's `detail` is the result, or the conflict report of a merge that conflicts
/// (the task then fails).
fn start_task(
    st: &Arc<AppState>,
    name: &str,
    ds: Arc<Dataset>,
    op: Op,
    o: MergeOptions,
) -> ApiResult {
    if let Err(e) = task_start_check(st, None, name) {
        if let Some(g) = &o.gate_override {
            audit_override_refused(name, op.target(), g, api_code(&e));
        }
        return Err(e);
    }
    // the task's audit events go where the request's go
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    let kind = match &op {
        Op::Merge { .. } => "merge",
        Op::Revert { .. } => "revert",
        Op::CherryPick { .. } => "cherry-pick",
    };
    let (st2, n) = (st.clone(), name.to_string());
    // The task shows the gate verdict and the conflicts of both branches, so it is
    // visible only to callers who may read both whole, and only while the names list
    // the incarnations it runs on. The queued merge is bound to the same incarnations.
    let ids = (|| -> sparkles::Result<(uuid::Uuid, uuid::Uuid)> {
        Ok((
            ds.store.branch_id_of(op.source())?,
            ds.store.branch_id_of(op.target())?,
        ))
    })();
    let (source_id, target_id) = match ids {
        Ok(ids) => ids,
        Err(e) => {
            let e = ApiError::from(e);
            if let Some(g) = &o.gate_override {
                audit_override_refused(name, op.target(), g, api_code(&e));
            }
            return Err(e);
        }
    };
    let mut o = o;
    o.expect_source_id.get_or_insert(source_id);
    o.expect_target_id.get_or_insert(target_id);
    let branches = vec![
        (op.source().to_string(), source_id),
        (op.target().to_string(), target_id),
    ];
    let dataset_id = ds.store.owner_dataset_id();
    let task = st.start_task_branches(
        st.next_task_id(),
        kind,
        name,
        dataset_id,
        branches,
        move |h| {
            tracing::dispatcher::with_default(&dispatch, || {
                let ctl = h.control();
                // A task has no request deadline. It keeps its own, and the merge gate applies
                // its default bound, since it runs under the target's writer lock.
                let mut o = o;
                o.deadline = None;
                o.write.deadline = None;
                let o = o.with_control(&ctl);
                let t0 = std::time::Instant::now();
                let out = op.run(&ds.store, &o);
                let secs = t0.elapsed().as_secs_f64();
                match out {
                    Err(e) => {
                        count_merge(&st2, &n, "refused", None, secs);
                        if let Some(g) = &o.gate_override {
                            audit_override_refused(&n, op.target(), g, e.code());
                        }
                        if let Error::GateFailed(v) = &e {
                            h.set_detail(json!({ "code": "gate-failed", "gate": v.to_json() }));
                        }
                        Err(e.into())
                    }
                    Ok(out) => {
                        if let MergeOutcome::Merged(r) = &out {
                            audit_gate_override(&n, r);
                        }
                        count_outcome(&st2, &n, &out, secs);
                        match out {
                            MergeOutcome::Conflicts(c) => {
                                if let Some(g) = &o.gate_override {
                                    audit_override_refused(&n, op.target(), g, MERGE_CONFLICT);
                                }
                                h.set_detail(serde_json::to_value(c.as_ref()).unwrap_or_default());
                                Err(anyhow::anyhow!("{}", c.error))
                            }
                            MergeOutcome::UpToDate(r) => {
                                h.set_detail(op.json(&r, None));
                                Ok("up to date: nothing to change".into())
                            }
                            MergeOutcome::Merged(r) => {
                                h.set_detail(op.json(&r, None));
                                Ok(match r.commit.as_ref() {
                                    Some(c) => format!(
                                        "commit {} on {}: +{} -{}",
                                        c.commit.seq,
                                        op.target(),
                                        r.inserted,
                                        r.deleted
                                    ),
                                    None => format!("+{} -{}", r.inserted, r.deleted),
                                })
                            }
                        }
                    }
                }
            })
        },
    );
    let loc = format!("/$/tasks/{}", task.id);
    Ok((
        StatusCode::ACCEPTED,
        [
            (header::LOCATION, loc),
            (
                header::HeaderName::from_static("preference-applied"),
                "respond-async".to_string(),
            ),
        ],
        Json(task),
    )
        .into_response())
}

/// The longest override reason and the most checks an audit event repeats. The core
/// limits apply only once the caller is authorized, and a refused caller's text is
/// logged too.
const AUDIT_REASON_CHARS: usize = 512;
const AUDIT_CHECKS: usize = 32;

fn audit_reason(g: &sparkles::guard::GateOverride) -> String {
    g.reason.chars().take(AUDIT_REASON_CHARS).collect()
}

fn audit_checks(g: &sparkles::guard::GateOverride) -> Vec<&str> {
    g.checks
        .iter()
        .take(AUDIT_CHECKS)
        .map(|c| match c.char_indices().nth(AUDIT_REASON_CHARS) {
            Some((i, _)) => &c[..i],
            None => c.as_str(),
        })
        .collect()
}

/// The `code` of an API error's body, or one for its status when the body has none.
fn api_code(e: &ApiError) -> &str {
    if let Some(c) = e.1.get("code").and_then(J::as_str) {
        return c;
    }
    match e.0 {
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not-found",
        StatusCode::CONFLICT => "conflict",
        StatusCode::SERVICE_UNAVAILABLE => "unavailable",
        _ => "error",
    }
}

/// Write the `gate_override` audit event of a merge that an override let through. The
/// worker that ran the merge writes it, on the request and the task path alike.
pub(crate) fn audit_gate_override(name: &str, r: &MergeReport) {
    if let Some(ov) = r.gate.as_ref().and_then(|g| g.overridden.as_ref()) {
        tracing::info!(
            target: "sparkles::audit",
            event = "gate_override",
            principal = %ov.principal,
            dataset = %name,
            target_branch = ?r.target.branch,
            reason = %audit_reason(ov),
            checks = ?audit_checks(ov),
            "a failing merge gate was overridden"
        );
    }
}

/// Write the `gate_override_refused` audit event of a merge that asked for a gate
/// override and did not merge: the caller lacks `admin` on the target, the override
/// does not cover the verdict, the merge failed otherwise, or it conflicts. `code` is
/// the refusal's error code. A dry run that fails after the authorization check
/// writes none, since it would not have merged in any case.
fn audit_override_refused(name: &str, target: &str, g: &sparkles::guard::GateOverride, code: &str) {
    tracing::warn!(
        target: "sparkles::audit",
        event = "gate_override_refused",
        principal = %g.principal,
        dataset = %name,
        target_branch = %target,
        code = %code,
        reason = %audit_reason(g),
        checks = ?audit_checks(g),
        checks_named = g.checks.len(),
        "a merge gate override was refused"
    );
}

/// The code of a merge's conflict refusal.
const MERGE_CONFLICT: &str = "merge-conflict";

/// Count a merge's outcome in the merge metrics.
pub(crate) fn count_outcome(st: &AppState, name: &str, out: &MergeOutcome, secs: f64) {
    match out {
        MergeOutcome::Conflicts(c) => {
            let mut m = MERGES.lock();
            let e = m.entry(st.metrics.dataset_label(Some(name))).or_default();
            e.conflicts += c.conflicts;
            *e.results.entry("conflict").or_default() += 1;
            e.seconds += secs;
            e.count += 1;
        }
        MergeOutcome::UpToDate(r) => count_merge(st, name, "up-to-date", Some(r), secs),
        MergeOutcome::Merged(r) => count_merge(
            st,
            name,
            if r.fast_forward && !r.squashed {
                "fast-forward"
            } else {
                "merged"
            },
            Some(r),
            secs,
        ),
    }
}

/// The cherry-pick a request names: `source=` and `commit=` the commit, `branch=` the
/// branch it is applied to (default `main`).
fn cherry_pick_op(params: &Params) -> ApiResult<Op> {
    let source = params
        .get("source")
        .ok_or_else(|| invalid("invalid-merge", "source is required"))?
        .to_string();
    if source != MAIN && !sparkles::branch::valid_name(&source) {
        return Err(invalid(
            "invalid-branch",
            format!("invalid branch name '{source}'"),
        ));
    }
    Ok(Op::CherryPick {
        source,
        commit: commit_param(params)?,
        branch: branch_param(params),
    })
}

/// `GET /$/cherry-pick/{ds}?source=&commit=&branch=`: what applying the commit would do.
pub(crate) async fn preview_cherry_pick(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult {
    let ds = main_dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let mut v = query_options(&params, &[])?;
    v["source"] = MAIN.into();
    let ask = merge_options(&st, &v, true)?;
    let op = cherry_pick_op(&params)?;
    run_preview(&p, &name, ds, op, ask.o).await
}

/// `POST /$/cherry-pick/{ds}?source=&commit=&branch=`: apply a commit of the source
/// branch's history to the branch, with the merge options of the JSON body, if any.
pub(crate) async fn cherry_pick(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> ApiResult {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let (v, ask) = pick_options(&st, &body, false)?;
    let op = cherry_pick_op(&params)?;
    execute(&st, &p, &name, ds, &headers, &v, op, ask.o, ask.dry_run).await
}

/// The answer of a relink: the report of the new linked generation, with the branch.
fn relink_json(name: &str, branch: &str, id: &str, r: &sparkles::store::CompactReport) -> J {
    let mut j = json!({ "dataset": name, "branch": branch, "branchId": id });
    if let (Some(obj), J::Object(rep)) = (j.as_object_mut(), json!(r)) {
        obj.extend(rep);
    }
    j
}

/// The answer of a relink the library refuses because the branch cannot be relinked:
/// it owns its index, or it belongs to an in-memory dataset.
fn relink_error(e: Error) -> ApiError {
    match e {
        Error::Unsupported(m) => ApiError(
            StatusCode::CONFLICT,
            json!({ "error": m, "code": "not-relinkable" }),
        ),
        e => e.into(),
    }
}

/// `POST /$/branches/{ds}/{name}/relink`: move a persistent linked branch onto main's
/// current index. The branch keeps its id, head, commits and state. Needs admin on the
/// branch. With `Prefer: respond-async` it runs as a cancellable task.
pub(crate) async fn relink(
    State(st): St,
    Path((name, branch)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    if !body.iter().all(u8::is_ascii_whitespace) {
        let v: J = serde_json::from_slice(&body)
            .map_err(|e| invalid("invalid-branch", format!("invalid request body: {e}")))?;
        match v.as_object() {
            Some(o) if o.is_empty() => {}
            Some(o) => {
                let k = o.keys().next().map(String::as_str).unwrap_or_default();
                return Err(invalid(
                    "invalid-branch",
                    format!("unknown field {k}: a relink takes no options"),
                ));
            }
            None => return Err(invalid("invalid-branch", "the body is a JSON object")),
        }
    }
    check(&p, &name, &branch, Level::Admin, None)?;
    if branch == MAIN {
        return Err(invalid(
            "invalid-branch",
            "main cannot be relinked: relinking moves a linked branch onto main's index",
        ));
    }
    let id = {
        let d = ds.clone();
        let b = branch.clone();
        blocking(move || Ok(d.store.branch_info(&b)?.id.to_string())).await?
    };
    if respond_async(&headers) {
        task_start_check(&st, None, &name)?;
        let (n, b) = (name.clone(), branch.clone());
        let task = st.start_task_opts(
            st.next_task_id(),
            "relink",
            &name,
            Some(&branch),
            true,
            move |h| {
                let ctl = h.control();
                let r = ds
                    .dataset
                    .relink_branch_with(&b, &Default::default(), &ctl)?;
                h.set_detail(relink_json(&n, &b, &id, &r));
                Ok(match &r.abandoned {
                    Some(why) => format!("relink of {b} abandoned: {why}"),
                    None => format!(
                        "relinked branch {b} into {} ({} quads, base commit {})",
                        r.generation, r.quads, r.base_commit
                    ),
                })
            },
        );
        let loc = format!("/$/tasks/{}", task.id);
        return Ok((
            StatusCode::ACCEPTED,
            [
                (header::LOCATION, loc),
                (
                    header::HeaderName::from_static("preference-applied"),
                    "respond-async".to_string(),
                ),
            ],
            Json(task),
        )
            .into_response());
    }
    let b = branch.clone();
    let r = blocking(move || {
        ds.dataset
            .relink_branch_with(&b, &Default::default(), &sparkles::task::Control::none())
            .map_err(relink_error)
    })
    .await?;
    Ok(Json(relink_json(&name, &branch, &id, &r)).into_response())
}

//! Shared branch selection task-locals, serving-source headers, auth checks, and merge metrics.

use super::*;
use crate::auth::{Endpoint, on_branch};
use sparkles::branch::{MAIN, MergeReport};

/// Response header: the dataset's UUID.
pub const SPARKLES_DATASET_ID: &str = "sparkles-dataset-id";
/// Response header: the branch a response comes from (absent for `main`).
pub const SPARKLES_BRANCH: &str = "sparkles-branch";
/// Response header: that branch's id.
pub const SPARKLES_BRANCH_ID: &str = "sparkles-branch-id";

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

pub fn count_merge_conflict(st: &AppState, ds: &str, conflicts: u64, secs: f64) {
    let mut m = MERGES.lock();
    let e = m.entry(st.metrics.dataset_label(Some(ds))).or_default();
    e.conflicts += conflicts;
    *e.results.entry("conflict").or_default() += 1;
    e.seconds += secs;
    e.count += 1;
}

pub fn count_merge(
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
pub fn metrics(st: &AppState, out: &mut String) {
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

/// The branch a request chose (request extension, set before routing). The grant check
/// reads it, so a build without the `auth` feature never does.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "auth"), allow(dead_code))]
pub struct SelectedBranch(pub String);

/// Evidence captured from the Store that actually served a response. Never inferred
/// from a request name or an expected UUID after a handler has returned.
#[derive(Clone)]
pub struct ServingSource {
    pub owner: uuid::Uuid,
    pub branch: uuid::Uuid,
    pub name: String,
}

impl ServingSource {
    pub fn of(ds: &Dataset) -> Self {
        Self {
            owner: ds.store.owner_dataset_id(),
            branch: ds.store.branch_id(),
            name: ds.store.branch_name(),
        }
    }

    pub fn attach(&self, response: &mut Response) {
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

pub fn served(ds: &Dataset) {
    let _ = SERVING.try_with(|source| *source.borrow_mut() = Some(ServingSource::of(ds)));
}

/// Run `fut` with `branch` bound as the active request branch, returning the future's
/// output and the [`ServingSource`] recorded by `dataset()` (if any).
pub async fn run_scoped<F, T>(branch: Option<String>, fut: F) -> (T, Option<ServingSource>)
where
    F: std::future::Future<Output = T>,
{
    SERVING
        .scope(std::cell::RefCell::new(None), async {
            let output = BRANCH.scope(branch, fut).await;
            let source = SERVING.with(|source| source.borrow().clone());
            (output, source)
        })
        .await
}

/// The branch of the request being handled (`None`: `main`).
pub fn current() -> Option<String> {
    BRANCH.try_with(|b| b.clone()).ok().flatten()
}

/// The JSON body of a branch error.
pub fn error_body(b: &sparkles::branch::BranchError) -> J {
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

pub fn not_found(name: &str) -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        json!({ "error": format!("no such branch: {name}"), "code": "no-such-branch" }),
    )
}

pub fn forbidden(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::FORBIDDEN, json!({ "error": msg.into() }))
}

/// The answer of every mutating branch route on a read-only server, as the update
/// endpoint gives it.
pub fn writable(st: &AppState) -> ApiResult<()> {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    Ok(())
}

/// The dataset's own object, for the branch routes (which name branches themselves).
pub fn main_dataset(st: &AppState, name: &str) -> ApiResult<Arc<Dataset>> {
    let ds = st
        .get(name)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, format!("no such dataset: /{name}")))?;
    Ok(ds)
}

/// A branch name as one URL path segment: a `git/<remote>/<ref>` tracking branch's `/`
/// is percent-encoded, which the `{name}` routes decode.
pub fn path_segment(name: &str) -> String {
    name.replace('/', "%2F")
}

/// A branch the caller may see at `lvl` (through endpoint `e`, when given), or the
/// answer for one that does not exist.
pub fn check(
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
pub fn whole(p: &Principal, ds: &str, name: &str) -> ApiResult<()> {
    if p.restricted(&on_branch(ds, name)) {
        return Err(forbidden(format!(
            "your access to branch {name} of /{ds} is limited to some graphs or triples; branches and merges act on whole datasets"
        )));
    }
    Ok(())
}

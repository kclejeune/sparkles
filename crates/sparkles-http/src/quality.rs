//! The quality record of write-time validation (spec U07): the results each validated
//! commit introduced and resolved (`/$/validation/{ds}/timeline`), those of a recorded
//! commit with the commits that introduced them (`…/results`), the validation of commits
//! before the record (`…/backfill`), and the search for the introducing commit of a
//! result older than it (`…/introduced`).
//!
//! Result keys and counts tell about every graph the guard reads, so the routes refuse a
//! caller whose grants cover only some graphs, as `/{ds}/shacl` does.

use super::*;
use sparkles::commit::CommitInfo;
use sparkles::guard::introduced::Search;
use sparkles::guard::quality::{
    GapReason, Group, QualityDelta, QualityLog, QualityResult, Results, Staged, TimelineEntry,
    TimelineRange, Totals, Tracked, key_text, parse_key,
};
use sparkles::guard::{GuardLanguage, Severity, WriteOptions};
use sparkles::history::At;
use sparkles::write_guard::WriteGuard;
use sparkles_runtime::state::TaskHandle;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

/// The entries of a timeline request without `limit`.
const DEFAULT_ENTRIES: usize = 500;
/// The most entries a request may ask for.
const MAX_ENTRIES: usize = 10_000;
/// The most entries with their result keys.
const MAX_KEYED_ENTRIES: usize = 1_000;
/// The results a group lists without `limit`.
const DEFAULT_RESULTS: usize = 100;
/// The most results a request lists.
const MAX_LISTED: usize = 10_000;
/// The introducing commits listed for a group. The rest are counted together.
const MAX_INTRODUCING: usize = 100;
/// The results one search looks for.
const MAX_SEARCHED: usize = 100;
/// The validations a search runs before it continues as a task.
const MAX_INLINE_VALIDATIONS: usize = 10;

fn bad(msg: impl Into<String>) -> ApiError {
    err(StatusCode::BAD_REQUEST, msg)
}

fn coded(status: StatusCode, code: &str, msg: impl Into<String>) -> ApiError {
    ApiError(status, json!({ "error": msg.into(), "code": code }))
}

fn not_recorded(ds: &Dataset, commit: u64) -> ApiError {
    coded(
        StatusCode::NOT_FOUND,
        "not-recorded",
        format!(
            "the validation record of /{} does not have commit {commit}",
            ds.name
        ),
    )
}

/// A dataset's guard with the record of one of its languages.
#[derive(Clone)]
struct Recorded {
    guard: WriteGuard,
    language: GuardLanguage,
    log: Arc<QualityLog>,
}

impl Recorded {
    /// `language` picks a guard of combined validation, whose default is SHACL.
    fn of(ds: &Dataset, language: Option<&str>) -> ApiResult<Recorded> {
        let language = match language {
            None => None,
            Some("shacl") => Some(GuardLanguage::Shacl),
            Some("shex") => Some(GuardLanguage::Shex),
            Some(l) => return Err(bad(format!("language must be shacl or shex, not {l:?}"))),
        };
        let none = |why: String| coded(StatusCode::NOT_FOUND, "no-validation-record", why);
        let Some(guard) = ds.validation.read().clone() else {
            return Err(none(format!("/{} has no write-time validation", ds.name)));
        };
        let found = [GuardLanguage::Shacl, GuardLanguage::Shex]
            .into_iter()
            .filter(|l| language.is_none_or(|x| x == *l))
            .find_map(|l| Some((l, guard.quality(l)?)));
        let Some((language, log)) = found else {
            return Err(none(format!(
                "the write-time validation of /{} keeps no {}record",
                ds.name,
                language.map_or(String::new(), |l| format!("{} ", l.title()))
            )));
        };
        Ok(Recorded {
            guard,
            language,
            log,
        })
    }

    /// Validate `snap` with the guard's configuration as it is now.
    fn validate(
        &self,
        snap: &Arc<sparkles::store::Snapshot>,
        focus: Option<&[oxrdf::Term]>,
        cancel: &Arc<AtomicBool>,
        deadline: Option<std::time::Instant>,
    ) -> sparkles::Result<(Vec<QualityResult>, Totals)> {
        let o = WriteOptions {
            cancel: Some(cancel.clone()),
            deadline,
            ..Default::default()
        };
        let run = || match self.language {
            #[cfg(feature = "shex")]
            GuardLanguage::Shex => self
                .guard
                .shex()
                .expect("the guard of the record")
                .quality_results(snap, focus, &o),
            #[cfg(feature = "shacl")]
            GuardLanguage::Shacl => self
                .guard
                .shacl()
                .expect("the guard of the record")
                .quality_results(snap, focus, &o),
            #[allow(unreachable_patterns)]
            _ => Err(Error::unsupported("no validator for this language")),
        };
        // half the cores, as for the validation routes
        match sparkles_runtime::validation_common::validation_pool() {
            Some(pool) => pool.install(run),
            None => run(),
        }
    }
}

/// What the timeline and the results say about a commit.
struct Commits<'a> {
    ds: &'a Dataset,
    main: Arc<Dataset>,
    known: HashMap<u64, Option<CommitInfo>>,
}

impl<'a> Commits<'a> {
    fn new(ds: &'a Arc<Dataset>) -> Commits<'a> {
        Commits {
            ds,
            main: ds.main().unwrap_or_else(|| ds.clone()),
            known: HashMap::new(),
        }
    }

    fn info(&mut self, seq: u64) -> Option<CommitInfo> {
        if let Some(c) = self.known.get(&seq) {
            return *c;
        }
        let mut page = Vec::new();
        let c = if self.ds.kind == DbType::Persistent {
            // a commit a branch shares with its upstream is in the upstream's catalog
            self.main
                .store
                .timeline_page(&self.ds.store, seq, seq, &mut page)
                .ok()
                .and_then(|()| page.first().copied())
        } else {
            self.ds.store.commit(seq)
        };
        self.known.insert(seq, c);
        c
    }

    fn json(&mut self, seq: u64) -> J {
        let mut j = json!({ "commit": seq });
        self.describe(seq, &mut j);
        j
    }

    /// Add the time, kind, author and message of a commit that is still retained.
    fn describe(&mut self, seq: u64, j: &mut J) {
        let Some(c) = self.info(seq) else { return };
        j["time"] = json!(c.timestamp());
        j["kind"] = json!(c.kind.name());
        // the store that made the commit has its message and its author
        let owner = [&self.ds.store, &self.main.store]
            .into_iter()
            .find(|s| s.commit(seq) == Some(c));
        if let Some(s) = owner {
            if let Some(a) = s.commit_author(seq) {
                j["author"] = json!(&*a);
            }
            if let Some(m) = s.annotation(seq).and_then(|a| a.message) {
                j["message"] = json!(&*m);
            }
        }
    }
}

/// The groups of a response, which entries name by their position.
#[derive(Default)]
struct Groups {
    index: HashMap<Arc<Group>, usize>,
    list: Vec<Arc<Group>>,
}

impl Groups {
    fn of(&mut self, g: &Arc<Group>) -> usize {
        if let Some(i) = self.index.get(g) {
            return *i;
        }
        let i = self.list.len();
        self.list.push(g.clone());
        self.index.insert(g.clone(), i);
        i
    }

    fn counts(&mut self, v: &[(Arc<Group>, u64)]) -> J {
        v.iter()
            .map(|(g, n)| json!({ "group": self.of(g), "count": n }))
            .collect()
    }

    fn keys(&mut self, v: &[(u128, Arc<Group>)]) -> J {
        v.iter()
            .map(|(k, g)| json!({ "key": key_text(*k), "group": self.of(g) }))
            .collect()
    }

    fn json(&self) -> J {
        self.list.iter().map(|g| json!(**g)).collect()
    }
}

/// Counts the bytes of a response against `--max-result-bytes`.
struct Meter {
    max: Option<u64>,
    used: u64,
}

impl Meter {
    fn new(st: &AppState) -> Meter {
        Meter {
            max: st.limits.max_result_bytes,
            used: 0,
        }
    }

    fn add(&mut self, bytes: usize) -> ApiResult<()> {
        self.used += bytes as u64;
        match self.max {
            Some(limit) if self.used > limit => Err(Error::BudgetExceeded(sparkles::Budget {
                kind: BudgetKind::ResultBytes,
                limit,
                requested: self.used,
            })
            .into()),
            _ => Ok(()),
        }
    }
}

fn totals_json(t: &Totals) -> J {
    json!({ "violation": t.violation, "warning": t.warning, "info": t.info })
}

fn entry_json(e: &TimelineEntry, keys: bool, groups: &mut Groups) -> J {
    let mut j = json!({ "commit": e.commit });
    if e.missed_before && !e.backfilled {
        j["missedBefore"] = json!(true);
    }
    if e.backfilled {
        j["backfilled"] = json!(true);
    }
    if let Some(gap) = e.gap {
        j["gap"] = json!(match gap {
            GapReason::Bypassed => "bypassed",
            GapReason::Unrecorded => "unrecorded",
        });
        return j;
    }
    if e.start {
        j["start"] = json!(true);
    }
    if e.reconfigured {
        j["reconfigured"] = json!(true);
    }
    if let Some(b) = e.base {
        j["base"] = json!(b);
    }
    if let Some(t) = &e.totals {
        j["conforms"] = json!(t.conforms);
        j["strategy"] = json!(if t.incremental { "incremental" } else { "full" });
        j["bySeverity"] = totals_json(t);
    }
    j["byGroup"] = groups.counts(&e.by_group);
    j["introducedCount"] = json!(e.introduced_count);
    j["resolvedCount"] = json!(e.resolved_count);
    j["introducedByGroup"] = groups.counts(&e.introduced_groups);
    if keys {
        j["introduced"] = groups.keys(&e.introduced);
        j["resolved"] = groups.keys(&e.resolved);
    }
    j["truncated"] = json!(e.truncated);
    j
}

/// The commit number a selector names.
fn commit_of(ds: &Dataset, at: &At) -> ApiResult<u64> {
    Ok(match at {
        At::Head => ds.store.snapshot().commit,
        At::Commit(n) => *n,
        at => {
            history::snapshot_for(ds, Some(at), &QueryOptions::default())?
                .0
                .commit
        }
    })
}

fn selector(ds: &Dataset, params: &Params, k: &str) -> ApiResult<Option<u64>> {
    params
        .get(k)
        .map(|v| {
            let at = v.parse::<At>().map_err(|e| bad(format!("{k}: {e}")))?;
            commit_of(ds, &at)
        })
        .transpose()
}

fn limit(params: &Params, default: usize, max: usize) -> ApiResult<usize> {
    params.get("limit").map_or(Ok(default), |v| {
        v.parse()
            .ok()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| bad(format!("limit must be from 1 to {max}")))
    })
}

fn check(cancel: &Arc<AtomicBool>, end: std::time::Instant) -> impl Fn() -> sparkles::Result<()> {
    let cancel = cancel.clone();
    move || {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if std::time::Instant::now() >= end {
            return Err(Error::Timeout);
        }
        Ok(())
    }
}

/// `GET /$/validation/{ds}/timeline`.
pub(super) async fn timeline(State(st): St, Path(name): Path<String>, uri: Uri) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let rec = Recorded::of(&ds, params.get("language"))?;
    let keys = params.get("keys").is_some_and(truthy);
    let max = if keys { MAX_KEYED_ENTRIES } else { MAX_ENTRIES };
    let limit = limit(&params, DEFAULT_ENTRIES, max)?;
    let end = std::time::Instant::now() + timeout_param(&st, &params);
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    let mut meter = Meter::new(&st);
    blocking(move || {
        let from = selector(&ds, &params, "from")?.unwrap_or(0);
        let to = selector(&ds, &params, "to")?.unwrap_or(u64::MAX);
        if from > to {
            return Err(bad("from is after to"));
        }
        let check = check(&cancel, end);
        let head = ds.store.snapshot().commit;
        let range = TimelineRange {
            from,
            to,
            limit,
            keys,
        };
        let t = rec.log.reader()?.timeline(&range, &check)?;
        let mut commits = Commits::new(&ds);
        let mut groups = Groups::default();
        let mut entries = Vec::with_capacity(t.entries.len());
        for e in &t.entries {
            check()?;
            let mut j = entry_json(e, keys, &mut groups);
            commits.describe(e.commit, &mut j);
            meter.add(json_bytes(&j))?;
            entries.push(j);
        }
        Ok(Json(json!({
            "dataset": name,
            "language": rec.language.name(),
            "head": head,
            // the record has the results of the head
            "current": rec.log.knows(head),
            "firstCommit": t.first,
            "recordedFrom": t.recorded_from,
            "more": t.more,
            "groups": groups.json(),
            "entries": entries,
        }))
        .into_response())
    })
    .await
}

fn json_bytes(j: &J) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 += b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count(0);
    let _ = serde_json::to_writer(&mut c, j);
    c.0
}

/// The results at `commit`: of the live state when it is the head's.
fn results_at(
    rec: &Recorded,
    commit: u64,
    check: &dyn Fn() -> sparkles::Result<()>,
) -> sparkles::Result<Option<Results>> {
    if let Some(r) = rec.log.head(commit, |_| true)? {
        return Ok(Some(r));
    }
    rec.log.reader()?.results_at(commit, check)
}

/// The introducing commits of a group's results.
#[derive(Default)]
struct Introducing {
    count: u64,
    severity: Option<Severity>,
    by: BTreeMap<u64, u64>,
    older: u64,
}

impl Introducing {
    fn add(&mut self, t: &Tracked) {
        let n = u64::from(t.count);
        self.count += n;
        self.severity = self.severity.max(Some(t.severity));
        match t.since {
            Some(c) => *self.by.entry(c).or_default() += n,
            None => self.older += n,
        }
    }
}

/// `GET /$/validation/{ds}/results`, and `POST` with the parameters as a form.
pub(super) async fn results(
    State(st): St,
    Path(name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    QueryBody(body): QueryBody,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    if content_type(&headers) == "application/x-www-form-urlencoded" {
        params.extend_form(&body);
    } else if !body.iter().all(u8::is_ascii_whitespace) {
        return Err(bad("give the parameters in the query string or as a form"));
    }
    let rec = Recorded::of(&ds, params.get("language"))?;
    let at = history::at_param(&params)?;
    let focus = params.all("focus");
    if focus.len() > super::MAX_FOCUS_NODES {
        return Err(bad(format!(
            "too many focus nodes: {} (at most {})",
            focus.len(),
            super::MAX_FOCUS_NODES
        )));
    }
    let bound = sparkles_runtime::settings::prefixes::bound(&st, &ds);
    let focus = focus
        .iter()
        .map(|t| Ok(shacl::shacl_target(t, &bound)?.to_string()))
        .collect::<ApiResult<HashSet<String>>>()?;
    let text = |k: &str| params.get(k).map(str::to_string);
    let (shape, component, path) = (text("shape"), text("component"), text("path"));
    let one_group = shape.is_some() || component.is_some() || path.is_some();
    // every result of the focus nodes asked for, or the first of a group
    let max = if focus.is_empty() {
        limit(&params, DEFAULT_RESULTS, MAX_LISTED)?
    } else {
        limit(&params, MAX_LISTED, MAX_LISTED)?
    };
    let end = std::time::Instant::now() + timeout_param(&st, &params);
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    let mut meter = Meter::new(&st);
    blocking(move || {
        let check = check(&cancel, end);
        let head = ds.store.snapshot().commit;
        let commit = at.as_ref().map_or(Ok(head), |a| commit_of(&ds, a))?;
        let keep = |t: &Tracked| {
            (focus.is_empty() || focus.contains(&*t.focus))
                && shape.as_ref().is_none_or(|s| *s == t.group.shape)
                && component.as_ref().is_none_or(|c| *c == t.group.component)
                // an empty path asks for the results without one
                && path
                    .as_ref()
                    .is_none_or(|p| *p == *t.group.path.as_deref().unwrap_or_default())
        };
        let found = match rec.log.head(commit, keep)? {
            Some(r) => Some(r),
            None => rec.log.reader()?.results_at(commit, &check)?.map(|mut r| {
                if let Some(rs) = &mut r.results {
                    rs.retain(|(_, t)| keep(t));
                }
                r
            }),
        };
        let Some(r) = found else {
            return Err(not_recorded(&ds, commit));
        };
        let mut commits = Commits::new(&ds);
        let mut j = json!({
            "dataset": name,
            "language": rec.language.name(),
            "head": head,
            "commit": commit,
            "validated": r.validated,
            "origin": r.origin,
            "conforms": r.totals.conforms,
            "bySeverity": totals_json(&r.totals),
            "truncated": r.results.is_none(),
        });
        let Some(mut list) = r.results else {
            // too many results to follow one by one
            j["groups"] = r
                .groups
                .iter()
                .map(|(g, n)| {
                    json!({
                        "shape": g.shape, "component": g.component, "path": g.path,
                        "count": n, "introducedIn": [], "older": null,
                    })
                })
                .collect();
            if !focus.is_empty() || one_group {
                return Err(coded(
                    StatusCode::NOT_FOUND,
                    "not-recorded",
                    "the state has more results than the validation record follows",
                ));
            }
            return Ok(with_commit(Json(j).into_response(), &ds, commit));
        };
        let mut by: BTreeMap<Arc<Group>, Introducing> = BTreeMap::new();
        for (_, t) in &list {
            by.entry(t.group.clone()).or_default().add(t);
        }
        let mut groups: Vec<_> = by.into_iter().collect();
        groups.sort_by(|a, b| b.1.count.cmp(&a.1.count).then_with(|| a.0.cmp(&b.0)));
        let mut out = Vec::with_capacity(groups.len());
        for (g, i) in &groups {
            check()?;
            // the latest commits first
            let shown: Vec<J> =
                i.by.iter()
                    .rev()
                    .take(MAX_INTRODUCING)
                    .map(|(c, n)| {
                        let mut j = commits.json(*c);
                        j["count"] = json!(n);
                        j
                    })
                    .collect();
            let rest: u64 = i.by.iter().rev().skip(MAX_INTRODUCING).map(|e| e.1).sum();
            let g = json!({
                "shape": g.shape, "component": g.component, "path": g.path,
                "count": i.count, "severity": i.severity,
                "introducedIn": shown, "introducedInOthers": rest, "older": i.older,
            });
            meter.add(json_bytes(&g))?;
            out.push(g);
        }
        j["groups"] = J::Array(out);
        if !focus.is_empty() || one_group {
            list.sort_by(|a, b| a.1.focus.cmp(&b.1.focus).then_with(|| a.0.cmp(&b.0)));
            j["total"] = json!(list.len());
            let mut out = Vec::with_capacity(list.len().min(max));
            for (k, t) in list.iter().take(max) {
                check()?;
                meter.add(t.json().len() + 100)?;
                let result: J = serde_json::from_str(t.json())
                    .map_err(std::io::Error::other)
                    .map_err(Error::from)?;
                out.push(json!({
                    "key": key_text(*k), "count": t.count,
                    "introducedIn": t.since, "result": result,
                }));
            }
            j["results"] = J::Array(out);
        }
        Ok(with_commit(Json(j).into_response(), &ds, commit))
    })
    .await
}

fn accepted(task: sparkles_runtime::state::Task) -> Response {
    (
        StatusCode::ACCEPTED,
        [(header::LOCATION, format!("/$/tasks/{}", task.id))],
        Json(task),
    )
        .into_response()
}

/// Start a task whose detail only callers who may read the whole branch see.
fn start(
    st: &Arc<AppState>,
    ds: &Arc<Dataset>,
    name: &str,
    kind: &str,
    work: impl FnOnce(&TaskHandle) -> anyhow::Result<String> + Send + 'static,
) -> ApiResult {
    task_start_check(st, None, name)?;
    let branch = (ds.store.branch_name().to_string(), ds.store.branch_id());
    Ok(accepted(st.start_task_branches(
        st.next_task_id(),
        kind,
        &ds.name,
        ds.store.owner_dataset_id(),
        vec![branch],
        work,
    )))
}

/// The commits whose state can be read, as inclusive ranges in order.
fn readable(
    ds: &Dataset,
    cancel: &Arc<AtomicBool>,
    st: &AppState,
) -> sparkles::Result<Vec<(u64, u64)>> {
    let room = st.limits.query_memory_bytes.unwrap_or(u64::MAX);
    let prep = sparkles::access::Preparation::new(
        sparkles::task::Control::with_cancel(cancel.clone()),
        room,
    )?;
    let ranges = ds
        .store
        .published_history_ranges(&prep, room.saturating_sub(prep.used()))?;
    prep.check()?;
    Ok(ranges)
}

/// The state of a past commit, or `None` when it aged out since the ranges were read.
fn past(
    st: &AppState,
    ds: &Dataset,
    commit: u64,
    cancel: &Arc<AtomicBool>,
) -> sparkles::Result<Option<Arc<sparkles::store::Snapshot>>> {
    let o = QueryOptions {
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    match history::snapshot_for_limited(
        ds,
        Some(&At::Commit(commit)),
        &o,
        st.limits.query_memory_bytes,
    ) {
        Ok((snap, _, _)) => Ok(Some(snap)),
        Err(Error::HistoryGone(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BackfillBody {
    from: Option<J>,
    to: Option<J>,
    every: Option<u64>,
    language: Option<String>,
}

/// A commit given as a number or a selector.
fn commit_arg(ds: &Dataset, k: &str, v: Option<&J>) -> ApiResult<Option<u64>> {
    match v {
        None | Some(J::Null) => Ok(None),
        Some(J::String(s)) => {
            let at = s.parse::<At>().map_err(|e| bad(format!("{k}: {e}")))?;
            commit_of(ds, &at).map(Some)
        }
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| bad(format!("{k} must be a commit number or a selector"))),
    }
}

/// The commits of `ranges` between `from` and `to` to validate: the last one, and every
/// `every`-th readable one before it, oldest first.
fn picked(ranges: &[(u64, u64)], from: u64, to: u64, every: u64) -> Vec<u64> {
    let mut out = Vec::new();
    let mut left = 0;
    for &(a, b) in ranges.iter().rev() {
        let (a, b) = (a.max(from), b.min(to));
        if a > b {
            continue;
        }
        let mut c = b.checked_sub(left);
        while let Some(x) = c.filter(|x| *x >= a) {
            out.push(x);
            c = x.checked_sub(every);
        }
        // the distance from the end of the next range that keeps the step
        left = match out.last() {
            Some(last) if *last >= a => (every - 1).saturating_sub(last - a),
            _ => left.saturating_sub(b - a + 1),
        };
    }
    out.reverse();
    out
}

fn body_of<T: serde::de::DeserializeOwned>(body: &[u8]) -> ApiResult<T> {
    let body = if body.iter().all(u8::is_ascii_whitespace) {
        b"{}"
    } else {
        body
    };
    serde_json::from_slice(body).map_err(|e| bad(format!("invalid JSON: {e}")))
}

/// `POST /$/validation/{ds}/backfill`: validate the readable commits before the record.
pub(super) async fn backfill(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(body): AdminBody,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    let b: BackfillBody = body_of(&body)?;
    let every = b.every.unwrap_or(1);
    if every == 0 {
        return Err(bad("every must be at least 1"));
    }
    let rec = Recorded::of(&ds, b.language.as_deref())?;
    blocking(move || {
        let first = rec.log.first_commit()?.ok_or_else(|| {
            coded(
                StatusCode::CONFLICT,
                "nothing-to-backfill",
                "the validation record is empty: it starts with the next validated write",
            )
        })?;
        let from = commit_arg(&ds, "from", b.from.as_ref())?.unwrap_or(0);
        let last = first.checked_sub(1);
        let to = match (commit_arg(&ds, "to", b.to.as_ref())?, last) {
            (Some(t), Some(l)) => t.min(l),
            (None, Some(l)) => l,
            (_, None) => 0,
        };
        if from > to {
            return Err(bad(format!(
                "nothing to validate: the record begins at commit {first}"
            )));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let commits = if last.is_some() {
            picked(&readable(&ds, &cancel, &st)?, from, to, every)
        } else {
            Vec::new()
        };
        if commits.is_empty() {
            return Err(coded(
                StatusCode::CONFLICT,
                "nothing-to-backfill",
                format!("no commit before {first}, where the record begins, can be read"),
            ));
        }
        let (st2, ds2) = (st.clone(), ds.clone());
        start(&st, &ds, &name, "backfill", move |h| {
            run_backfill(&st2, &ds2, &rec, &commits, h)
        })
    })
    .await
}

fn run_backfill(
    st: &AppState,
    ds: &Dataset,
    rec: &Recorded,
    commits: &[u64],
    h: &TaskHandle,
) -> anyhow::Result<String> {
    let cancel = h.cancel_flag();
    let old = QualityLog::open(rec.language, None, u64::MAX, &rec.log.config());
    let (mut done, mut last) = (0u64, None);
    for (i, &commit) in commits.iter().enumerate() {
        h.progress(
            i as f32 / commits.len() as f32,
            &format!("commit {commit} ({} of {})", i + 1, commits.len()),
        );
        if h.is_cancelled() {
            return Err(Error::Cancelled.into());
        }
        // a commit that aged out meanwhile is left out
        let Some(snap) = past(st, ds, commit, &cancel)? else {
            continue;
        };
        let (after, totals) = rec.validate(&snap, None, &cancel, None)?;
        let delta = QualityDelta {
            full: true,
            after,
            ..Default::default()
        };
        old.committed(commit, Staged::Delta(Box::new(delta), totals));
        (done, last) = (done + 1, Some(commit));
    }
    let Some(last) = last else {
        anyhow::bail!("the commits before the record can no longer be read");
    };
    h.begin_publication()?;
    let same = ds
        .validation
        .read()
        .as_ref()
        .and_then(|g| g.quality(rec.language))
        .is_some_and(|l| Arc::ptr_eq(&l, &rec.log));
    if !same {
        return Err(Error::Conflict(
            "the write-time validation changed while the backfill ran".into(),
        )
        .into());
    }
    rec.log.set_backfill(&old, last)?;
    h.set_detail(json!({
        "language": rec.language.name(),
        "from": commits.first(), "to": last, "validated": done,
    }));
    Ok(format!("validated {done} commits up to commit {last}"))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct IntroducedBody {
    keys: Option<Vec<String>>,
    group: Option<Group>,
    language: Option<String>,
}

/// A search for introducing commits, which can move from the request into a task.
struct Finder {
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    rec: Recorded,
    name: String,
    head: u64,
    /// the results asked for, with the commit the record names
    keys: Vec<(u128, Option<u64>)>,
    /// the focus nodes of the results to search for
    focus: HashMap<u128, oxrdf::Term>,
    search: Search,
    validations: usize,
    /// a group has more older results than one search looks for
    more: bool,
}

impl Finder {
    /// Validate commits until every result is placed or `most` validations have run.
    fn run(
        &mut self,
        most: usize,
        cancel: &Arc<AtomicBool>,
        deadline: Option<std::time::Instant>,
        progress: impl Fn(u64, usize),
    ) -> sparkles::Result<bool> {
        let mut ran = 0;
        while let Some(commit) = self.search.next_commit() {
            if ran == most {
                return Ok(false);
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            progress(commit, self.validations);
            let Some(snap) = past(&self.st, &self.ds, commit, cancel)? else {
                self.search.unreadable(commit);
                continue;
            };
            // one validation of the focus nodes of every result still searched for
            let nodes: HashSet<&oxrdf::Term> = self
                .search
                .open()
                .filter_map(|k| self.focus.get(&k))
                .collect();
            let nodes: Vec<oxrdf::Term> = nodes.into_iter().cloned().collect();
            let (found, _) = self.rec.validate(&snap, Some(&nodes), cancel, deadline)?;
            let present: HashSet<u128> = found.iter().map(|r| r.key).collect();
            self.search.observe(commit, &present);
            ran += 1;
            self.validations += 1;
        }
        Ok(true)
    }

    fn json(&self) -> J {
        let placed: HashMap<u128, _> = self.search.placed().collect();
        let mut commits = Commits::new(&self.ds);
        let results: Vec<J> = self
            .keys
            .iter()
            .map(|(k, since)| {
                let mut j = match (since, placed.get(k)) {
                    (Some(c), _) => json!({ "commit": c, "exact": true, "source": "record" }),
                    (None, Some(p)) if p.exact() => {
                        json!({ "commit": p.commit, "exact": true, "source": "search" })
                    }
                    // introduced after `after`, up to `commit`
                    (None, Some(p)) => json!({
                        "commit": p.commit, "after": p.after,
                        "exact": false, "source": "search",
                    }),
                    (None, None) => json!({ "commit": null, "exact": false, "source": null }),
                };
                j["key"] = json!(key_text(*k));
                if j["exact"] == true
                    && let Some(c) = j["commit"].as_u64()
                {
                    commits.describe(c, &mut j);
                }
                j
            })
            .collect();
        json!({
            "dataset": self.name,
            "language": self.rec.language.name(),
            "head": self.head,
            "validations": self.validations,
            "more": self.more,
            "results": results,
        })
    }
}

/// The term of a focus node in N-Triples syntax.
fn term(s: &str) -> Option<oxrdf::Term> {
    s.parse().ok()
}

/// `POST /$/validation/{ds}/introduced`: the commits that introduced results of the head.
pub(super) async fn introduced(
    State(st): St,
    Path(name): Path<String>,
    uri: Uri,
    QueryBody(body): QueryBody,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let b: IntroducedBody = body_of(&body)?;
    let keys = match (&b.keys, &b.group) {
        (Some(_), Some(_)) | (None, None) => return Err(bad("give either keys or a group")),
        (Some(ks), None) => {
            if ks.is_empty() || ks.len() > MAX_SEARCHED {
                return Err(bad(format!("give from 1 to {MAX_SEARCHED} keys")));
            }
            let mut out = Vec::with_capacity(ks.len());
            for k in ks {
                let key = parse_key(k).ok_or_else(|| bad(format!("invalid result key {k:?}")))?;
                if !out.contains(&key) {
                    out.push(key);
                }
            }
            Some(out)
        }
        (None, Some(_)) => None,
    };
    let rec = Recorded::of(&ds, b.language.as_deref())?;
    let end = std::time::Instant::now() + timeout_param(&st, &Params::from_query(&uri));
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    blocking(move || {
        let check = check(&cancel, end);
        let head = ds.store.snapshot().commit;
        let r = results_at(&rec, head, &check)?.ok_or_else(|| not_recorded(&ds, head))?;
        let origin = r.origin;
        let Some(results) = r.results else {
            return Err(coded(
                StatusCode::CONFLICT,
                "too-many-results",
                "the state has more results than the validation record follows",
            ));
        };
        let mut more = false;
        let mut wanted: Vec<(u128, Tracked)> = match &keys {
            Some(ks) => {
                let mut by: HashMap<u128, Tracked> = results.into_iter().collect();
                ks.iter()
                    .map(|k| {
                        by.remove(k).map(|t| (*k, t)).ok_or_else(|| {
                            err(
                                StatusCode::NOT_FOUND,
                                format!("commit {head} has no result {}", key_text(*k)),
                            )
                        })
                    })
                    .collect::<ApiResult<_>>()?
            }
            None => {
                let mut v: Vec<_> = results
                    .into_iter()
                    .filter(|(_, t)| t.since.is_none() && Some(&*t.group) == b.group.as_ref())
                    .collect();
                v.sort_by(|a, b| a.1.focus.cmp(&b.1.focus).then_with(|| a.0.cmp(&b.0)));
                more = v.len() > MAX_SEARCHED;
                v
            }
        };
        wanted.truncate(MAX_SEARCHED);
        // a literal focus node or one that cannot be read back is not searched for
        let focus: HashMap<u128, oxrdf::Term> = wanted
            .iter()
            .filter(|(_, t)| t.since.is_none())
            .filter_map(|(k, t)| Some((*k, term(&t.focus)?)))
            .collect();
        let open: Vec<u128> = focus.keys().copied().collect();
        let ranges = if open.is_empty() {
            Vec::new()
        } else {
            readable(&ds, &cancel, &st)?
        };
        let mut f = Finder {
            search: Search::new(&open, origin, &ranges),
            st: st.clone(),
            ds: ds.clone(),
            rec,
            name: name.clone(),
            head,
            keys: wanted.iter().map(|(k, t)| (*k, t.since)).collect(),
            focus,
            validations: 0,
            more,
        };
        if f.run(MAX_INLINE_VALIDATIONS, &cancel, Some(end), |_, _| {})? {
            return Ok(Json(f.json()).into_response());
        }
        start(&st, &ds, &name, "introduced", move |h| {
            let cancel = h.cancel_flag();
            f.run(usize::MAX, &cancel, None, |commit, n| {
                h.progress(0.0, &format!("commit {commit} (validation {})", n + 1));
            })?;
            h.set_detail(f.json());
            Ok(format!("searched with {} validations", f.validations))
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::picked;

    #[test]
    fn the_last_commit_and_every_nth_before_it_are_validated() {
        assert_eq!(picked(&[(0, 9)], 0, 9, 1), (0..=9).collect::<Vec<_>>());
        assert_eq!(picked(&[(0, 9)], 2, 8, 3), [2, 5, 8]);
        assert_eq!(picked(&[(0, 9)], 0, 9, 4), [1, 5, 9]);
        // the step counts only the commits that can be read
        assert_eq!(picked(&[(0, 3), (7, 9)], 0, 9, 2), [0, 2, 7, 9]);
        assert_eq!(picked(&[(0, 3)], 5, 9, 1), Vec::<u64>::new());
        assert_eq!(picked(&[(0, 9)], 0, 9, 100), [9]);
    }
}

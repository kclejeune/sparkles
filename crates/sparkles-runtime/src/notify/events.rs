//! The events of spec C21 §3.1 and when they fire.
//!
//! [`spawn`] checks the lasting conditions once a minute: the review branches of agent
//! memory that wait longer than a dataset's `memory.review.notifyAfter`, and the model
//! providers whose daily token budget is spent. [`backup_run`] reports the end of a
//! backup policy run, and the other `backup_*` functions the other backup failures: a
//! backup started by hand, a policy run that stops or cannot start, a verification, a
//! GC and a policy that is overdue. [`repository_refresh_failed`] reports a repository
//! whose background refresh keeps failing, for each dataset that asks for it.

use super::{Condition, Event, Raised, Severity, clear, raise, settings};
use crate::state::AppState;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// How often the conditions are checked.
const TICK: Duration = Duration::from_secs(60);
/// The branches an event lists.
pub const MAX_BRANCHES: usize = 10;

/// Check the conditions once a minute, from the first minute after the start.
pub fn spawn(st: Arc<AppState>) {
    let weak = Arc::downgrade(&st);
    drop(st);
    tokio::spawn(async move {
        let mut t = tokio::time::interval_at(tokio::time::Instant::now() + TICK, TICK);
        loop {
            t.tick().await;
            let Some(st) = weak.upgrade() else { return };
            let _ = tokio::task::spawn_blocking(move || check(&st, Utc::now())).await;
        }
    });
}

/// One check of the lasting conditions at `now`.
pub fn check(st: &Arc<AppState>, now: DateTime<Utc>) {
    if !settings(st).enabled {
        return;
    }
    for ds in st.datasets().values() {
        memory_review(st, &ds.name, now);
        scratch_expiring(st, &ds.name, now);
    }
    model_budgets(st, now);
    #[cfg(feature = "backup")]
    if let Some(b) = &st.backup {
        b.refreshes.sweep(st, b);
    }
}

pub fn delta(days: f64) -> TimeDelta {
    TimeDelta::milliseconds((days * 86_400_000.0) as i64)
}

fn has_compact_queue_suffix(name: &str, suffix: &str) -> bool {
    let Some(prefix) = name.strip_suffix(suffix) else {
        return false;
    };
    let Some((_, hash)) = prefix.rsplit_once('.') else {
        return false;
    };
    hash.len() == 12
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// The branch name prefixes of review work, as the memory inbox reads them.
fn review_kind(name: &str) -> Option<&'static str> {
    if name.starts_with("ingest.") || name.starts_with("ingest-") {
        Some("ingest")
    } else if name.starts_with("review.") {
        Some("review")
    } else if name.starts_with("consolidation.") {
        Some("consolidation")
    } else if name.starts_with("proposals.") || name.starts_with("proposals-") {
        if name.ends_with(".inbox") || has_compact_queue_suffix(name, ".i") {
            Some("inbox")
        } else if name.ends_with(".updates") || has_compact_queue_suffix(name, ".u") {
            Some("proposal")
        } else if name.contains("consolidat") {
            Some("consolidation")
        } else {
            Some("proposal")
        }
    } else {
        None
    }
}

fn branch_review_kind(info: &sparkles::branch::BranchInfo) -> Option<&'static str> {
    if let Some(q) = info.scratch.as_ref().and_then(|s| s.review_queue.as_ref()) {
        match q.kind.as_str() {
            "conversationFacts" => return Some("inbox"),
            "sparqlUpdates" => return Some("proposal"),
            _ => {}
        }
    }
    review_kind(&info.name)
}

fn days_text(d: TimeDelta) -> String {
    let h = d.num_hours();
    if h >= 48 {
        format!("{} days", h / 24)
    } else if h >= 2 {
        format!("{h} hours")
    } else {
        format!("{} minutes", d.num_minutes().max(1))
    }
}

/// `memory.review.pending` for the dataset `name` (§3.1): the oldest open review
/// branch is older than `notifyAfter`. The condition clears when no review branch is
/// open, and a dataset without `notifyAfter` has none.
pub fn memory_review(st: &Arc<AppState>, name: &str, now: DateTime<Utc>) -> Option<Raised> {
    let key = format!("memory.review.pending/{name}");
    let ds = st.get(name)?;
    let review = crate::assist::memory_settings(st, &ds).review;
    let Some(after) = review
        .as_ref()
        .and_then(|r| r.notify_after.as_deref())
        .and_then(crate::assist::duration_days)
    else {
        clear(st, &key);
        return None;
    };
    let mut open: Vec<_> = ds
        .store
        .branches()
        .ok()?
        .into_iter()
        .filter(|b| branch_review_kind(b).is_some() && b.ahead > 0)
        .collect();
    if open.is_empty() {
        clear(st, &key);
        return None;
    }
    open.sort_by_key(|b| b.created_ms);
    let oldest = &open[0];
    let created = DateTime::from_timestamp_millis(oldest.created_ms)?;
    let age = now - created;
    if age < delta(after) {
        return None;
    }
    let cfg = settings(st);
    let repeat = review
        .as_ref()
        .and_then(|r| r.repeat_every.as_deref())
        .and_then(crate::assist::duration_days)
        .map(delta)
        .unwrap_or_else(|| cfg.repeat());
    let n = open.len();
    let enc = |s: &str| {
        percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
    };
    let ev = Event {
        kind: "memory.review.pending",
        dataset: Some(name.to_string()),
        severity: Severity::Warning,
        title: format!("Memory review waiting in {name}"),
        summary: format!(
            "{n} review branch{} in {name} wait{} for review. The oldest, {}, was created {} ago.",
            if n == 1 { "" } else { "es" },
            if n == 1 { "s" } else { "" },
            oldest.name,
            days_text(age)
        ),
        link: Some(format!("/ui/memory?ds={}&tab=inbox", enc(name))),
        data: json!({
            "open": n,
            "oldest": {
                "branch": oldest.name,
                "kind": branch_review_kind(oldest),
                "created": super::rfc3339(created),
            },
            "branches": open.iter().take(MAX_BRANCHES).map(|b| b.name.clone()).collect::<Vec<_>>(),
            "notifyAfter": review.as_ref().and_then(|r| r.notify_after.clone()),
            "repeatEvery": review.as_ref().and_then(|r| r.repeat_every.clone()).unwrap_or(cfg.repeat_every),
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

/// `memory.review.pending` for the scratch branches of dataset `name` that expire within
/// its `memory.scratchBranches.notifyBefore` window and hold commits of their own, which
/// are proposals nobody merged (C17 §5.7). Delegates to `sparkles-mcp` via `AppState::mcp_hooks`.
pub fn scratch_expiring(st: &Arc<AppState>, name: &str, now: DateTime<Utc>) -> Option<Raised> {
    st.mcp_hooks()
        .scratch_expiring
        .and_then(|f| f(st, name, now))
}

/// `models.budget.exceeded` (§3.1): a provider's tokens counted today reach its daily
/// budget. Once per provider until the count falls below the budget again, which it
/// does at midnight UTC.
pub fn model_budgets(st: &Arc<AppState>, now: DateTime<Utc>) {
    let Some(m) = st.configured_models() else {
        return;
    };
    let d = m.describe();
    for p in d["providers"].as_array().into_iter().flatten() {
        let Some(name) = p["name"].as_str() else {
            continue;
        };
        let key = format!("models.budget.exceeded/{name}");
        let (Some(cap), Some(used)) = (
            p["budget"]["tokensPerDay"].as_u64(),
            p["budget"]["usedToday"].as_u64(),
        ) else {
            clear(st, &key);
            continue;
        };
        if used < cap {
            clear(st, &key);
            continue;
        }
        let ev = Event {
            kind: "models.budget.exceeded",
            dataset: None,
            severity: Severity::Warning,
            title: format!("Model budget used up: {name}"),
            summary: format!(
                "Provider {name} has used {used} of its {cap} tokens for today. Requests to it fail until midnight UTC."
            ),
            link: Some("/ui/server".into()),
            data: json!({ "provider": name, "tokensPerDay": cap, "usedToday": used }),
        };
        raise(st, ev, Some(Condition { key, repeat: None }), now);
    }
}

/// The end of a backup policy run (§3.1): `backup.failed` for a failed or partial run,
/// or for a run whose backups succeeded but whose retention failed, held back for
/// `repeatEvery` per policy, and the condition cleared by a run that succeeded in full.
#[cfg_attr(not(feature = "backup"), allow(dead_code))]
pub fn backup_run(
    st: &Arc<AppState>,
    policy: &str,
    repository: &str,
    result: &str,
    run: &Value,
    consecutive_failures: u64,
    now: DateTime<Utc>,
) -> Option<Raised> {
    let key = format!("backup.failed/{policy}");
    let retention_error = run["retention"]["error"].as_str().filter(|e| !e.is_empty());
    match (result, retention_error) {
        ("ok", None) => {
            clear(st, &key);
            clear(st, &format!("backup.overdue/{policy}"));
            return None;
        }
        // the backups are there, so the policy is not overdue
        ("ok", Some(_)) => clear(st, &format!("backup.overdue/{policy}")),
        ("failed" | "partial", _) => {}
        _ => return None,
    }
    let failed: Vec<Value> = run["datasets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["result"] == "failed")
        .map(|d| {
            let mut o = json!({ "dataset": d["dataset"] });
            if let Some(e) = d.get("reason").filter(|e| !e.is_null()) {
                o["reason"] = e.clone();
            }
            o
        })
        .collect();
    let names: Vec<&str> = failed
        .iter()
        .filter_map(|d| d["dataset"].as_str())
        .collect();
    let ev = Event {
        kind: "backup.failed",
        dataset: None,
        severity: if result == "failed" {
            Severity::Critical
        } else {
            Severity::Warning
        },
        title: if result == "ok" {
            format!("Backup policy {policy}: retention failed")
        } else {
            format!("Backup policy {policy} {result}")
        },
        summary: {
            let mut t = if names.is_empty() {
                format!("The run of backup policy {policy} ended {result}.")
            } else {
                format!(
                    "The run of backup policy {policy} ended {result}. It did not back up {}.",
                    names.join(", ")
                )
            };
            if let Some(e) = retention_error {
                t.push_str(&format!(" Its retention failed: {e}"));
            }
            t
        },
        link: Some("/ui/backups".into()),
        data: json!({
            "policy": policy,
            "run": run["id"],
            "result": result,
            "repository": repository,
            "failedDatasets": failed,
            "consecutiveFailures": consecutive_failures,
        }),
    };
    let mut ev = ev;
    if let Some(e) = retention_error {
        ev.data["retentionError"] = e.into();
    }
    let repeat = settings(st).repeat();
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

/// One backup failure that is not the end of a policy run: its event type, the key of
/// its condition and what the event says.
#[cfg_attr(not(feature = "backup"), allow(dead_code))]
pub struct BackupFailure<'a> {
    /// `backup.failed`, `backup.verify.failed` or `backup.gc.failed`
    pub kind: &'static str,
    pub key: String,
    pub title: String,
    pub summary: String,
    pub repository: &'a str,
    /// the event's other `data` members
    pub data: Value,
}

/// Raise a backup failure, held back for `repeatEvery` per key until it clears.
#[cfg_attr(not(feature = "backup"), allow(dead_code))]
pub fn backup_failure(st: &Arc<AppState>, f: BackupFailure, now: DateTime<Utc>) -> Raised {
    let mut data = f.data;
    data["repository"] = f.repository.into();
    let ev = Event {
        kind: f.kind,
        dataset: None,
        severity: Severity::Critical,
        title: f.title,
        summary: f.summary,
        link: Some("/ui/backups".into()),
        data,
    };
    let repeat = settings(st).repeat();
    raise(
        st,
        ev,
        Some(Condition {
            key: f.key,
            repeat: Some(repeat),
        }),
        now,
    )
}

/// The condition key of a backup started by hand of `dataset` into `repository`.
pub fn manual_backup_key(repository: &str, dataset: &str) -> String {
    format!("backup.failed/manual/{repository}/{dataset}")
}

/// A backup of `dataset` into `repository` succeeded, whether started by hand or by a
/// policy: the condition of a failed backup of it started by hand clears.
#[cfg_attr(not(feature = "backup"), allow(dead_code))]
pub fn backup_created(st: &AppState, dataset: &str, repository: &str) {
    clear(st, &manual_backup_key(repository, dataset));
}

/// The end of a backup started by hand: `backup.failed` with `trigger: "manual"` when
/// it failed, and the condition cleared when it succeeded. A cancelled backup sends
/// nothing.
#[cfg_attr(not(feature = "backup"), allow(dead_code))]
pub fn backup_manual(
    st: &Arc<AppState>,
    dataset: &str,
    repository: &str,
    error: Option<&str>,
    now: DateTime<Utc>,
) -> Option<Raised> {
    let key = manual_backup_key(repository, dataset);
    let Some(e) = error else {
        clear(st, &key);
        return None;
    };
    Some(backup_failure(
        st,
        BackupFailure {
            kind: "backup.failed",
            key,
            title: format!("Backup of {dataset} failed"),
            summary: format!(
                "The backup of {dataset} into {repository} that was started by hand failed: {e}"
            ),
            repository,
            data: json!({ "trigger": "manual", "dataset": dataset, "error": e }),
        },
        now,
    ))
}

/// A backup policy run that failed before it recorded a result: `backup.failed` with
/// the failing `stage`, `start` for a scheduled run that could not start and `run` for
/// a run that stopped on an error. It shares the key of the policy's runs, so the next
/// successful run clears it.
#[cfg_attr(not(feature = "backup"), allow(dead_code))]
pub fn backup_policy_error(
    st: &Arc<AppState>,
    policy: &str,
    repository: &str,
    stage: &str,
    error: &str,
    now: DateTime<Utc>,
) -> Raised {
    let what = if stage == "start" {
        "could not start"
    } else {
        "stopped on an error"
    };
    backup_failure(
        st,
        BackupFailure {
            kind: "backup.failed",
            key: format!("backup.failed/{policy}"),
            title: format!("Backup policy {policy} failed"),
            summary: format!("A run of backup policy {policy} {what}: {error}"),
            repository,
            data: json!({ "policy": policy, "stage": stage, "error": error }),
        },
        now,
    )
}

/// The order of verification levels: a check at a level also checks what the lower
/// ones do.
fn verify_rank(level: &str) -> u8 {
    match level {
        "exists" => 0,
        "data" => 1,
        _ => 2,
    }
}

/// The end of a verification of `repository` at `level`: `backup.verify.failed`, keyed
/// per repository, when it failed (`error`) or found backups in error (`broken`).
/// `whole` is a verification of the whole repository, whose report lists every backup
/// in `checked`, and `names` are the backups a selected one asked for.
///
/// Each problem is also kept as a condition of its own that sends nothing: a damaged
/// backup as `backup.verify.failed/{repository}/{backup}@{level}`, a selected
/// verification that failed as `…/{backup}!@{level}` for each backup it asked for, and
/// a whole verification that failed as `…/*@{level}`. A backup's problems clear when a
/// verification at the same or a higher level finds it ok, or when a whole verification
/// no longer lists it, since it was deleted. A failed whole verification clears only
/// when a whole verification succeeds at the same level, or at `data` for one at
/// `restore`, which a whole verification does not offer over HTTP. The repository's
/// condition clears once none of its problems is left. The change is one step under
/// the notifier's lock, so two verifications cannot interleave between the check and
/// the clearing.
#[cfg_attr(not(feature = "backup"), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub fn backup_verify(
    st: &Arc<AppState>,
    repository: &str,
    whole: bool,
    level: &str,
    names: &[String],
    checked: &[String],
    broken: &[String],
    error: Option<&str>,
    now: DateTime<Utc>,
) -> Option<Raised> {
    let key = format!("backup.verify.failed/{repository}");
    let prefix = format!("{key}/");
    let rank = verify_rank(level);
    let mut marks: Vec<String> = broken
        .iter()
        .map(|b| format!("{prefix}{b}@{level}"))
        .collect();
    if error.is_some() {
        if whole {
            marks.push(format!("{prefix}*@{level}"));
        } else {
            marks.extend(names.iter().map(|b| format!("{prefix}{b}!@{level}")));
        }
    }
    let ok: std::collections::HashSet<&str> = if error.is_none() {
        checked
            .iter()
            .map(String::as_str)
            .filter(|b| !broken.iter().any(|x| x == b))
            .collect()
    } else {
        Default::default()
    };
    let update = |active: &mut std::collections::BTreeMap<String, super::Active>| {
        let before = active.len();
        if error.is_none() {
            active.retain(|k, _| {
                let Some(rest) = k.strip_prefix(&prefix) else {
                    return true;
                };
                let Some((what, at)) = rest.rsplit_once('@') else {
                    return true;
                };
                let at = verify_rank(at);
                if what == "*" {
                    return !(whole && rank >= at.min(1));
                }
                let backup = what.strip_suffix('!').unwrap_or(what);
                let deleted = whole && !checked.iter().any(|c| c == backup);
                let passed = ok.contains(backup) && rank >= at;
                !(deleted || passed)
            });
        }
        for m in &marks {
            active.entry(m.clone()).or_insert_with(|| super::Active {
                event: "backup.verify.failed".into(),
                dataset: None,
                first: super::rfc3339(now),
                last: super::rfc3339(now),
                count: 0,
            });
        }
        let left = active
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(k, _)| k.starts_with(&prefix));
        let cleared = !left && active.remove(&key).is_some();
        let changed = active.len() != before || cleared || !marks.is_empty();
        (!marks.is_empty(), changed)
    };
    let summary = match error {
        Some(e) => format!("A verification of repository {repository} failed: {e}"),
        None => format!(
            "A verification of repository {repository} found {} backup{} in error: {}.",
            broken.len(),
            if broken.len() == 1 { "" } else { "s" },
            broken.join(", ")
        ),
    };
    let mut data = json!({ "level": level, "backups": broken, "repository": repository });
    if let Some(e) = error {
        data["error"] = e.into();
    }
    let ev = Event {
        kind: "backup.verify.failed",
        dataset: None,
        severity: Severity::Critical,
        title: format!("Backup verification failed in {repository}"),
        summary,
        link: Some("/ui/backups".into()),
        data,
    };
    let repeat = settings(st).repeat();
    // the problems, the repository's condition and its repeat are one step, so that a
    // verification that clears cannot come between another's problems and its event
    super::raise_with(
        st,
        ev,
        Some(Condition {
            key: key.clone(),
            repeat: Some(repeat),
        }),
        now,
        Some(update),
    )
}

/// The end of a GC of `repository` (`dry_run`: one that deletes nothing), or a GC that
/// a policy could not start: `backup.gc.failed` keyed per repository, cleared by a GC
/// that deletes and succeeds, since a dry run takes no exclusive lock and does not
/// sweep.
#[cfg_attr(not(feature = "backup"), allow(dead_code))]
pub fn backup_gc(
    st: &Arc<AppState>,
    repository: &str,
    stage: &str,
    dry_run: bool,
    error: Option<&str>,
    now: DateTime<Utc>,
) -> Option<Raised> {
    let key = format!("backup.gc.failed/{repository}");
    let Some(e) = error else {
        if !dry_run {
            clear(st, &key);
        }
        return None;
    };
    Some(backup_failure(
        st,
        BackupFailure {
            kind: "backup.gc.failed",
            key,
            title: format!("Backup GC failed in {repository}"),
            summary: format!("A GC of repository {repository} failed: {e}"),
            repository,
            data: json!({ "stage": stage, "error": e }),
        },
        now,
    ))
}

/// Where the missed instants of `backup.overdue` are counted from.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(feature = "backup"), allow(dead_code))]
pub enum OverdueSince {
    /// the policy's last success
    Success(DateTime<Utc>),
    /// when a policy without a success was enabled on its present schedule
    Enabled(DateTime<Utc>),
}

#[cfg_attr(not(feature = "backup"), allow(dead_code))]
impl OverdueSince {
    pub fn at(self) -> DateTime<Utc> {
        match self {
            OverdueSince::Success(t) | OverdueSince::Enabled(t) => t,
        }
    }
}

/// `backup.overdue` for a policy. `missed` is where its instants are counted from and
/// the second scheduled instant after that, and is `None` for a disabled policy. The
/// policy is overdue once `now` is past the second instant while no run of the policy is
/// going on. Held back for `repeatEvery` and cleared once the policy is not overdue.
#[cfg_attr(not(feature = "backup"), allow(dead_code))]
pub fn backup_overdue(
    st: &Arc<AppState>,
    policy: &str,
    repository: &str,
    missed: Option<(OverdueSince, DateTime<Utc>)>,
    running: bool,
    now: DateTime<Utc>,
) -> Option<Raised> {
    let key = format!("backup.overdue/{policy}");
    if running {
        // the run may be the one that succeeds
        return None;
    }
    let Some((since, second)) = missed.filter(|(_, second)| now > *second) else {
        clear(st, &key);
        return None;
    };
    let ago = days_text(now - since.at());
    let mut data = json!({
        "policy": policy,
        "repository": repository,
        "missedSince": super::rfc3339(second),
    });
    let summary = match since {
        OverdueSince::Success(last) => {
            data["lastSuccess"] = super::rfc3339(last).into();
            format!(
                "Backup policy {policy} last succeeded {ago} ago and has missed at least two scheduled runs since."
            )
        }
        OverdueSince::Enabled(enabled) => {
            data["enabledSince"] = super::rfc3339(enabled).into();
            format!(
                "Backup policy {policy} was enabled {ago} ago and has missed at least two scheduled runs without a success."
            )
        }
    };
    let ev = Event {
        kind: "backup.overdue",
        dataset: None,
        severity: Severity::Warning,
        title: format!("Backup policy {policy} is overdue"),
        summary,
        link: Some("/ui/backups".into()),
        data,
    };
    let repeat = settings(st).repeat();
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

/// The conditions of policies that are gone, which no later run can clear.
#[cfg_attr(not(feature = "backup"), allow(dead_code))]
pub fn backup_policies_present(st: &AppState, policies: &[&str]) {
    super::clear_where(st, |k| {
        ["backup.overdue/", "backup.failed/"].iter().any(|p| {
            k.strip_prefix(p)
                .is_some_and(|name| !name.starts_with("manual/") && !policies.contains(&name))
        })
    });
}

/// The prefix of the keys of `repository.refresh.failed`, before `{repository}/{dataset}`.
/// A repository's name has no `/`.
#[cfg(feature = "backup")]
const REFRESH_KEY: &str = "repository.refresh.failed/";

/// Consecutive failed refreshes of a repository, for one dataset.
#[cfg(feature = "backup")]
pub struct RefreshFailure<'a> {
    pub repository: &'a str,
    pub dataset: &'a str,
    /// why the last one failed
    pub error: &'a str,
    pub failures: u32,
    /// the dataset's `backup.refresh.notifyAfterFailures`
    pub notify_after: u32,
    /// when the first of them failed
    pub since: DateTime<Utc>,
}

/// `repository.refresh.failed` for a dataset whose `notifyAfterFailures` is reached: held
/// back for `repeatEvery` and cleared by [`repository_refreshed`].
#[cfg(feature = "backup")]
pub fn repository_refresh_failed(
    st: &Arc<AppState>,
    f: &RefreshFailure,
    now: DateTime<Utc>,
) -> Raised {
    let RefreshFailure {
        repository,
        dataset,
        error,
        failures,
        ..
    } = f;
    let ev = Event {
        kind: "repository.refresh.failed",
        dataset: Some(dataset.to_string()),
        severity: Severity::Warning,
        title: format!("Backup repository {repository} cannot be refreshed"),
        summary: format!(
            "The last {} of repository {repository}, which holds backups of /{dataset}, failed: {error}",
            if *failures == 1 {
                "refresh".to_string()
            } else {
                format!("{failures} refreshes")
            }
        ),
        link: Some("/ui/backups".into()),
        data: json!({
            "repository": repository,
            "error": error,
            "consecutiveFailures": failures,
            "notifyAfterFailures": f.notify_after,
            "since": super::rfc3339(f.since),
        }),
    };
    let repeat = settings(st).repeat();
    raise(
        st,
        ev,
        Some(Condition {
            key: format!("{REFRESH_KEY}{repository}/{dataset}"),
            repeat: Some(repeat),
        }),
        now,
    )
}

/// A refresh of `repository` succeeded: its conditions clear for every dataset.
#[cfg(feature = "backup")]
pub fn repository_refreshed(st: &AppState, repository: &str) {
    let prefix = format!("{REFRESH_KEY}{repository}/");
    super::clear_where(st, |k| k.starts_with(&prefix));
}

/// The active conditions of `repository.refresh.failed`: key, repository and dataset.
#[cfg(feature = "backup")]
pub fn refresh_conditions(st: &AppState) -> Vec<(String, String, String)> {
    super::active_with_prefix(st, REFRESH_KEY)
        .into_iter()
        .filter_map(|key| {
            let (repository, dataset) = key.strip_prefix(REFRESH_KEY)?.split_once('/')?;
            let (repository, dataset) = (repository.to_string(), dataset.to_string());
            Some((key, repository, dataset))
        })
        .collect()
}

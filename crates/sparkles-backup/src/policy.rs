//! Lifecycle policies as pure functions: schedules (cron in a time zone, or
//! `every <duration>`), name templates, and retention. The server's scheduler and the
//! CLI's `backup policy preview` call these; nothing here reads a clock.
//!
//! Schedule rules (a test pins them):
//! * cron has 5 fields, or 6 with seconds first, evaluated in naive local time of the
//!   policy's IANA zone, then mapped to UTC: a local time that does not exist (spring
//!   forward) runs at the first instant after the gap; an ambiguous one (fall back)
//!   runs once, at its first occurrence;
//! * `every <duration>` (at least 1 minute) counts from the Unix epoch in UTC
//!   (`every 6h`: 00:00, 06:00, … UTC), so it is stable across restarts.
//!
//! Croner finds the matching wall clock times (it sees them as `NaiveDateTime`s, so it
//! knows nothing of the zone); [`resolve`] maps each to an instant with the rules above.
//! That mapping never decreases as the wall clock time grows, which is what lets
//! [`next_runs`] and [`latest_due`] walk the wall clock and keep the first instant on
//! the right side of their bound.

use crate::error::Result;
use crate::layout::{time_tag, valid_backup_name, valid_repo_name};
use crate::{BackupError, BackupSummary, Code, PolicyConfig, Retention};
use chrono::{DateTime, LocalResult, NaiveDateTime, TimeDelta, TimeZone, Timelike, Utc};
pub use chrono_tz::Tz;
use croner::Cron;
use croner::parser::{CronParser, Seconds, Year};
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

/// A parsed schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    /// the text it was parsed from
    pub(crate) source: String,
    kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    /// wall clock times in the policy's zone
    Cron(Box<Cron>),
    /// every so many seconds since the Unix epoch
    Every(i64),
}

impl Schedule {
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The interval of an `every <duration>` schedule (`None` for cron).
    pub fn interval(&self) -> Option<Duration> {
        match self.kind {
            Kind::Every(s) => Some(Duration::from_secs(s as u64)),
            Kind::Cron(_) => None,
        }
    }
}

/// Bounds the walks over wall clock matches that map to instants already passed (the
/// repeated hour of a fall-back transition, or the times inside a spring-forward gap):
/// at most one match per second of a few hours.
const MAX_STEPS: usize = 100_000;

fn bad_schedule(msg: impl std::fmt::Display) -> BackupError {
    BackupError::new(Code::InvalidSchedule, format!("invalid schedule: {msg}"))
}

/// Parse a schedule: cron (5 or 6 fields) or `every <duration>` (see
/// [`parse_duration`]; at least 1 minute). Errors are `400 invalid-schedule` with a
/// message for people.
pub fn parse_schedule(s: &str) -> Result<Schedule> {
    let src = s.trim();
    if let Some(rest) = strip_every(src) {
        let d = parse_duration(rest).map_err(|e| bad_schedule(e.message()))?;
        if d < Duration::from_secs(60) {
            return Err(bad_schedule("an interval must be at least 1 minute"));
        }
        if d.subsec_nanos() != 0 || d.as_secs() > i64::MAX as u64 {
            return Err(bad_schedule("an interval must be whole seconds"));
        }
        return Ok(Schedule {
            source: src.to_string(),
            kind: Kind::Every(d.as_secs() as i64),
        });
    }
    let fields = src.split_whitespace().count();
    if src.contains('@') || !(fields == 5 || fields == 6) {
        return Err(bad_schedule(
            "a cron schedule has 5 fields (or 6 with seconds first), or use \"every <duration>\"",
        ));
    }
    let cron = CronParser::builder()
        .seconds(Seconds::Optional)
        .year(Year::Disallowed)
        .build()
        .parse(src)
        .map_err(bad_schedule)?;
    // a pattern like `0 0 31 2 *` parses but never runs
    let probe = chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .expect("a valid date");
    if cron.find_next_occurrence(&probe, false).is_err() {
        return Err(bad_schedule("the schedule never runs"));
    }
    Ok(Schedule {
        source: src.to_string(),
        kind: Kind::Cron(Box::new(cron)),
    })
}

/// `every <rest>` (any case) → `<rest>`.
fn strip_every(s: &str) -> Option<&str> {
    let head = s.get(..5)?;
    let rest = &s[5..];
    (head.eq_ignore_ascii_case("every") && rest.starts_with(char::is_whitespace))
        .then(|| rest.trim_start())
}

/// An IANA time zone name (`400 invalid-schedule` for an unknown one).
pub fn parse_timezone(s: &str) -> Result<Tz> {
    s.parse::<Tz>()
        .map_err(|_| BackupError::new(Code::InvalidSchedule, format!("unknown time zone {s:?}")))
}

/// A retention, grace or schedule duration, as
/// [`sparkles_core::duration::parse_duration`] reads it (`30d`, `12h`, `1w`, `90m`,
/// `1d 12h`). `400 invalid-config` otherwise, and for a zero duration.
pub fn parse_duration(s: &str) -> Result<Duration> {
    let bad = || {
        BackupError::new(
            Code::InvalidConfig,
            format!("cannot read the duration {s:?}"),
        )
    };
    let total = sparkles_core::duration::parse_duration(s).ok_or_else(bad)?;
    if total.is_zero() {
        return Err(BackupError::new(
            Code::InvalidConfig,
            format!("the duration {s:?} is zero"),
        ));
    }
    Ok(total)
}

/// The instant a wall clock time `local` of `tz` stands for: itself when it exists
/// once, its first occurrence when the clock goes back over it, and the first instant
/// after the gap when the clock skips it (transitions fall on whole minutes).
fn resolve(tz: Tz, local: NaiveDateTime) -> Option<DateTime<Utc>> {
    let pick = |r: LocalResult<DateTime<Tz>>| match r {
        LocalResult::Single(t) => Some(t.to_utc()),
        LocalResult::Ambiguous(a, b) => Some(a.min(b).to_utc()),
        LocalResult::None => None,
    };
    if let Some(t) = pick(tz.from_local_datetime(&local)) {
        return Some(t);
    }
    let mut m = local.with_second(0)?.with_nanosecond(0)?;
    for _ in 0..48 * 60 {
        m += TimeDelta::minutes(1);
        if let Some(t) = pick(tz.from_local_datetime(&m)) {
            return Some(t);
        }
    }
    None
}

/// The first instant of `s` strictly after `after`.
fn next_after(s: &Schedule, tz: Tz, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
    match &s.kind {
        Kind::Every(step) => {
            let t = after.timestamp().div_euclid(*step).checked_add(1)? * step;
            DateTime::from_timestamp(t, 0)
        }
        Kind::Cron(cron) => {
            // wall clock matches after `after`'s own wall clock time; those that map
            // to `after` or earlier (the repeated hour, or a gap already resolved to
            // `after`) ran already
            let mut cursor = after.with_timezone(&tz).naive_local();
            for _ in 0..MAX_STEPS {
                let cand = cron.find_next_occurrence(&cursor, false).ok()?;
                let t = resolve(tz, cand)?;
                if t > after {
                    return Some(t);
                }
                cursor = cand;
            }
            None
        }
    }
}

/// The last instant of `s` at or before `now`.
fn last_at_or_before(s: &Schedule, tz: Tz, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    match &s.kind {
        Kind::Every(step) => DateTime::from_timestamp(now.timestamp().div_euclid(*step) * step, 0),
        Kind::Cron(cron) => {
            let mut cursor = now.with_timezone(&tz).naive_local();
            // in the second pass of a repeated hour, wall clock times later than now's
            // ran already in the first pass: start past the repeated range
            if matches!(tz.from_local_datetime(&cursor), LocalResult::Ambiguous(..)) {
                cursor += TimeDelta::hours(3);
            }
            let mut inclusive = true;
            for _ in 0..MAX_STEPS {
                let cand = cron.find_previous_occurrence(&cursor, inclusive).ok()?;
                let t = resolve(tz, cand)?;
                if t <= now {
                    return Some(t);
                }
                cursor = cand;
                inclusive = false;
            }
            None
        }
    }
}

/// The next `n` instants of `s` strictly after `after`.
pub fn next_runs(s: &Schedule, tz: Tz, after: DateTime<Utc>, n: usize) -> Vec<DateTime<Utc>> {
    let mut out = Vec::with_capacity(n);
    let mut at = after;
    while out.len() < n {
        match next_after(s, tz, at) {
            Some(t) => {
                out.push(t);
                at = t;
            }
            None => break,
        }
    }
    out
}

/// The most recent instant of `s` at or before `now` that is later than `since` (the
/// persisted `lastScheduledFor`; `None`: never ran, and then the most recent instant
/// counts — the server records one when it first sees a policy, so a new policy waits
/// for its next instant): the instant a (catch-up) run is due for. `None` when nothing
/// is due. Monotonic in `since`, so a backward clock jump never re-runs an instant.
pub fn latest_due(
    s: &Schedule,
    tz: Tz,
    now: DateTime<Utc>,
    since: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    let t = last_at_or_before(s, tz, now)?;
    match since {
        Some(since) if t <= since => None,
        _ => Some(t),
    }
}

/// Whether a run for `due` also covers earlier instants missed since `since` (then it
/// is a catch-up run; otherwise `due` is simply the instant after `since`).
pub fn missed_before(s: &Schedule, tz: Tz, since: DateTime<Utc>, due: DateTime<Utc>) -> bool {
    next_after(s, tz, since).is_some_and(|t| t < due)
}

const DAY_NAMES: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// A human description (`Every day at 02:30 (Europe/Berlin)`, `Every 6 hours, counted
/// from 00:00 UTC`); uncommon cron patterns get croner's English description.
pub fn describe(s: &Schedule, tz: Tz) -> String {
    let cron = match &s.kind {
        Kind::Every(secs) => {
            let secs = *secs;
            let (n, unit) = if secs % 86_400 == 0 {
                (secs / 86_400, "day")
            } else if secs % 3600 == 0 {
                (secs / 3600, "hour")
            } else if secs % 60 == 0 {
                (secs / 60, "minute")
            } else {
                (secs, "second")
            };
            return if n == 1 {
                format!("Every {unit}, counted from 00:00 UTC")
            } else {
                format!("Every {n} {unit}s, counted from 00:00 UTC")
            };
        }
        Kind::Cron(c) => c,
    };
    let f: Vec<&str> = s.source.split_whitespace().collect();
    let (sec, rest) = if f.len() == 6 {
        (f[0], &f[1..])
    } else {
        ("0", &f[..])
    };
    let num = |x: &str| !x.is_empty() && x.len() <= 2 && x.bytes().all(|c| c.is_ascii_digit());
    if let [min, hour, dom, mon, dow] = rest
        && sec == "0"
        && *dom == "*"
        && *mon == "*"
    {
        let dow = dow.to_ascii_uppercase();
        if num(min) && *hour == "*" && dow == "*" {
            return format!("Every hour at minute {}", min.parse::<u32>().unwrap_or(0));
        }
        if let Some(n) = min.strip_prefix("*/")
            && num(n)
            && *hour == "*"
            && dow == "*"
        {
            return format!("Every {} minutes", n.parse::<u32>().unwrap_or(0));
        }
        if num(min) && num(hour) {
            let (h, m) = (
                hour.parse::<u32>().unwrap_or(0),
                min.parse::<u32>().unwrap_or(0),
            );
            let hm = format!("{h:02}:{m:02}");
            if dow == "*" {
                return format!("Every day at {hm} ({tz})");
            }
            if num(&dow) {
                let d = dow.parse::<usize>().unwrap_or(0) % 7;
                return format!("Every {} at {hm} ({tz})", DAY_NAMES[d]);
            }
            if dow == "1-5" || dow == "MON-FRI" {
                return format!("At {hm} on weekdays ({tz})");
            }
        }
    }
    let d = cron.describe();
    format!("{} ({tz})", d.trim_end_matches('.'))
}

/// What a name template can refer to.
#[derive(Clone, Debug)]
pub struct NameCtx<'a> {
    pub policy: &'a str,
    pub dataset: &'a str,
    /// the dataset's head commit
    pub seq: u64,
    /// the run id (`{run}` is its first 8 hex digits)
    pub run: uuid::Uuid,
    /// the scheduled instant (`{time}`: `YYYYMMDDtHHMMSSz` in UTC)
    pub time: DateTime<Utc>,
    /// the policy's zone (`{date:FMT}` is rendered in it; FMT is a subset of strftime:
    /// `%Y %m %d %H %M %S %j %V`)
    pub tz: Tz,
}

fn bad_template(msg: impl std::fmt::Display) -> BackupError {
    BackupError::new(Code::InvalidConfig, format!("name template: {msg}"))
}

/// Render `template` with `dataset` in place of `{dataset}`.
fn render_with(template: &str, ctx: &NameCtx, dataset: &str) -> Result<String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        if rest.as_bytes()[i] == b'}' {
            return Err(bad_template("a '}' without its '{'"));
        }
        let Some(len) = rest[i + 1..].find('}') else {
            return Err(bad_template("a '{' without its '}'"));
        };
        let name = &rest[i + 1..i + 1 + len];
        match name {
            "policy" => out.push_str(ctx.policy),
            "dataset" => out.push_str(dataset),
            "seq" => out.push_str(&ctx.seq.to_string()),
            "run" => out.push_str(&ctx.run.simple().to_string()[..8]),
            "time" => out.push_str(&time_tag(ctx.time)),
            _ => match name.strip_prefix("date:") {
                Some(fmt) => render_date(fmt, ctx, &mut out)?,
                None if name.contains('{') => {
                    return Err(bad_template("a '{' inside a placeholder"));
                }
                None => return Err(bad_template(format!("unknown placeholder {{{name}}}"))),
            },
        }
        rest = &rest[i + 2 + len..];
    }
    out.push_str(rest);
    Ok(out)
}

/// `{date:FMT}`: `%Y %m %d %H %M %S %j %V` in the policy's zone, other characters as
/// they are.
fn render_date(fmt: &str, ctx: &NameCtx, out: &mut String) -> Result<()> {
    let local = ctx.time.with_timezone(&ctx.tz);
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some(d @ ('Y' | 'm' | 'd' | 'H' | 'M' | 'S' | 'j' | 'V')) => {
                out.push_str(&local.format(&format!("%{d}")).to_string())
            }
            Some(d) => {
                return Err(bad_template(format!(
                    "unknown date directive %{d} (use %Y %m %d %H %M %S %j %V)"
                )));
            }
            None => return Err(bad_template("a '%' at the end of a date format")),
        }
    }
    Ok(())
}

/// Render a name template (`{policy}`, `{dataset}`, `{seq}`, `{run}`, `{time}`,
/// `{date:FMT}`). The result must be a valid backup name (`400 invalid-config`
/// otherwise, as are unknown placeholders and format directives). Characters of the
/// dataset name outside the backup-name grammar become `-`, and a dataset name that
/// makes the result longer than 64 characters is shortened to fit.
pub fn render_name(template: &str, ctx: &NameCtx) -> Result<String> {
    let dataset: String = ctx
        .dataset
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let mut out = render_with(template, ctx, &dataset)?;
    let uses = template.matches("{dataset}").count();
    if out.len() > 64 && uses > 0 {
        let cut = (out.len() - 64).div_ceil(uses);
        if cut < dataset.len() {
            out = render_with(template, ctx, &dataset[..dataset.len() - cut])?;
        }
    }
    if !valid_backup_name(&out) {
        return Err(bad_template(format!(
            "it renders {out:?}, which is not a valid backup name \
             (1 to 64 of A-Z, a-z, 0-9, '.', '_', '-', starting with a letter or digit)"
        )));
    }
    Ok(out)
}

/// Check a policy's settings (the repository's existence is the server's business):
/// the name (the repository-name grammar, and not `preview`), the schedule and time
/// zone (`invalid-schedule`), `expireAfter`, `maxCount ≥ 1`, the dataset patterns, and
/// the name template rendered with a sample (`invalid-config`). Returns the parsed
/// schedule and zone.
pub fn check_policy(p: &PolicyConfig) -> Result<(Schedule, Tz)> {
    if !valid_repo_name(&p.name) || p.name == "preview" {
        return Err(BackupError::new(
            Code::InvalidName,
            format!(
                "invalid policy name {:?}: 1 to 64 of a-z, 0-9, '_' and '-', starting with a letter or digit, and not \"preview\"",
                p.name
            ),
        ));
    }
    let tz = parse_timezone(&p.timezone)?;
    let schedule = parse_schedule(&p.schedule)?;
    if let Some(e) = &p.retention.expire_after {
        parse_duration(e).map_err(|e| {
            BackupError::new(Code::InvalidConfig, format!("expireAfter: {}", e.message()))
        })?;
    }
    if p.retention.max_count == Some(0) {
        return Err(BackupError::new(
            Code::InvalidConfig,
            "maxCount must be at least 1 (or null)",
        ));
    }
    for d in &p.datasets {
        let ok = !d.is_empty()
            && d.len() <= 64
            && d.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '*'));
        if !ok {
            return Err(BackupError::new(
                Code::InvalidConfig,
                format!("invalid dataset name or pattern {d:?} (names, or '*' globs)"),
            ));
        }
    }
    render_name(
        &p.name_template,
        &NameCtx {
            policy: &p.name,
            dataset: "dataset",
            seq: 42,
            run: uuid::Uuid::from_u128(0x0123_4567_89ab_4def_8123_4567_89ab_cdef),
            time: DateTime::from_timestamp(1_790_000_000, 0).expect("a valid instant"),
            tz,
        },
    )?;
    Ok((schedule, tz))
}

/// Why retention keeps or deletes a backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetentionReason {
    /// one of the newest `minCount`
    MinCount,
    /// within `maxCount` and younger than `expireAfter`
    Retained,
    /// would be deleted, but a restore or verify uses it (until the next evaluation)
    Busy,
    /// at an index ≥ `maxCount`
    MaxCount,
    /// completed longer than `expireAfter` ago
    Expired,
}

impl RetentionReason {
    pub fn deletes(self) -> bool {
        matches!(self, RetentionReason::MaxCount | RetentionReason::Expired)
    }

    /// A short explanation for people.
    pub fn describe(self) -> &'static str {
        match self {
            RetentionReason::MinCount => "kept: one of the newest minCount",
            RetentionReason::Retained => "kept: within maxCount and expireAfter",
            RetentionReason::Busy => "kept: a restore or verify uses it",
            RetentionReason::MaxCount => "deleted: beyond maxCount",
            RetentionReason::Expired => "deleted: older than expireAfter",
        }
    }
}

/// What retention does to a policy's backups.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RetentionPlan {
    /// newest `completed` first
    pub delete: Vec<BackupSummary>,
    /// newest `completed` first
    pub keep: Vec<BackupSummary>,
    /// why, by backup name
    pub reasons: BTreeMap<String, RetentionReason>,
}

fn completed_at(b: &BackupSummary) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&b.completed)
        .ok()
        .map(|t| t.to_utc())
}

fn newest_first(a: &BackupSummary, b: &BackupSummary) -> std::cmp::Ordering {
    completed_at(b)
        .cmp(&completed_at(a))
        .then_with(|| b.completed.cmp(&a.completed))
        .then_with(|| b.name.cmp(&a.name))
}

/// Retention of policy `policy`: only backups whose `policy` is `policy` are
/// considered (others are in neither list). Per dataset id, newest `completed` first:
/// the first `minCount` are kept; of the rest, those at index ≥ `maxCount` or with
/// `completed + expireAfter < now` are deleted, except names in `busy` (a restore or
/// verify uses them), which are kept until the next evaluation. An `expireAfter` that
/// does not parse sets no age limit (policies are checked when saved).
pub fn retention(
    backups: &[BackupSummary],
    policy: &str,
    r: &Retention,
    now: DateTime<Utc>,
    busy: &HashSet<String>,
) -> RetentionPlan {
    let expire = r
        .expire_after
        .as_deref()
        .and_then(|s| parse_duration(s).ok())
        .and_then(|d| TimeDelta::from_std(d).ok());
    let mut groups: BTreeMap<uuid::Uuid, Vec<&BackupSummary>> = BTreeMap::new();
    for b in backups
        .iter()
        .filter(|b| b.policy.as_deref() == Some(policy))
    {
        groups.entry(b.dataset.id).or_default().push(b);
    }
    let mut plan = RetentionPlan::default();
    for group in groups.values_mut() {
        group.sort_by(|a, b| newest_first(a, b));
        for (i, b) in group.iter().enumerate() {
            let expired = expire.is_some_and(|e| {
                completed_at(b).is_some_and(|c| c.checked_add_signed(e).is_some_and(|x| x < now))
            });
            let mut why = if i < r.min_count as usize {
                RetentionReason::MinCount
            } else if r.max_count.is_some_and(|m| i >= m as usize) {
                RetentionReason::MaxCount
            } else if expired {
                RetentionReason::Expired
            } else {
                RetentionReason::Retained
            };
            if why.deletes() && busy.contains(&b.name) {
                why = RetentionReason::Busy;
            }
            if why.deletes() {
                plan.delete.push((*b).clone());
            } else {
                plan.keep.push((*b).clone());
            }
            plan.reasons.insert(b.name.clone(), why);
        }
    }
    plan.delete.sort_by(newest_first);
    plan.keep.sort_by(newest_first);
    plan
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;

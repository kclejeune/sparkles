//! Checks of what upstream serves, and their schedules (spec C30, phase 3B).
//!
//! A check belongs to the server and not to a dataset. `source-state.json` holds what the
//! last one learned, the schedule and the proposed version. It is a cache of upstream
//! state: repeating an interrupted check is harmless, since a proposal is keyed by its
//! digests and a transfer continues its saved prefix. A file of an unknown format, or one
//! that does not parse, disables checks and is never rewritten.

mod check;

use super::load::Validators;
use super::{Error, Resource, Result, VersionInput, harvest, invalid, task};
use crate::auth::Principal;
use crate::http::{ApiError, ApiResult, blocking, err_code};
use crate::state::AppState;
use crate::watches::Owner;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use chrono::{DateTime, SecondsFormat, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sparkles::guard::WriteOptions;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The state's file in the data directory.
pub const FILE: &str = "source-state.json";
const MAX_FILE_BYTES: u64 = 64 << 20;
/// The checks that run at once.
const CHECKS: usize = 4;
/// The shortest and the longest interval of a schedule, in seconds.
const INTERVAL: std::ops::RangeInclusive<u64> = 15 * 60..=366 * 86_400;
const DAY: u64 = 86_400;
/// The longest pause that an origin can ask for.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(7 * DAY);

type Time = DateTime<Utc>;

fn text(at: Time) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parsed(at: Option<&String>) -> Option<Time> {
    Some(DateTime::parse_from_rfc3339(at?).ok()?.to_utc())
}

/// What to look at. Without a watch a check reads the URLs of the current version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Watch {
    url: String,
    /// The registry format of the document at `url`. Without one `url` is the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<harvest::Kind>,
    /// The entry of the registry document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    entry: Option<String>,
}

/// The members of a schedule that its writer gives.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Plan {
    /// The pause between two checks. `None` leaves checks to requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interval_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    watch: Option<Watch>,
    /// Whether a scheduled check adds what it finds to the catalog.
    #[serde(default)]
    promote: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Schedule {
    plan: Plan,
    /// Whose grants a scheduled check needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    creator: Option<Owner>,
    /// Counts the replacements, so that a schedule that comes back with the same members is
    /// another one.
    revision: u64,
}

/// The file that a URL served last.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Known {
    validators: Validators,
    sha256: String,
    byte_size: u64,
    /// The URL and each redirect, without query strings.
    hops: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Document {
    url: String,
    validators: Validators,
    /// The version and the files of the watched entry. The files behind stable URLs can
    /// change while the document does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    distributions: Vec<super::Distribution>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Verdict {
    /// Upstream serves the current version, or what the last check found.
    Unchanged,
    /// Upstream serves an earlier version of the catalog.
    Known,
    Proposed,
    /// The found version was added to the catalog.
    Promoted,
    Failed,
    /// The creator of the schedule may no longer change the resource.
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Checked {
    at: String,
    result: Verdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

/// A version that upstream serves and the catalog does not have.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Proposal {
    at: String,
    /// The body that `POST /$/resources/{id}/versions` takes.
    version: VersionInput,
    /// How each URL was reached.
    hops: BTreeMap<String, Vec<String>>,
    /// Why a schedule did not add the version itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocked: Option<String>,
}

impl Proposal {
    fn digests(&self) -> impl Iterator<Item = &String> {
        self.version
            .distributions
            .iter()
            .filter_map(|d| d.sha256.as_ref())
    }

    /// Whether the catalog got every file meanwhile.
    fn adopted(&self, resource: &Resource) -> bool {
        let known = digests(resource);
        self.digests().all(|d| known.contains(d.as_str()))
    }
}

/// The bytes that checks fetched on one day.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Spent {
    day: String,
    bytes: u64,
}

impl Spent {
    fn today(&mut self, now: Time) -> &mut u64 {
        let day = now.format("%Y-%m-%d").to_string();
        if self.day != day {
            *self = Spent { day, bytes: 0 };
        }
        &mut self.bytes
    }
}

/// The upstream state of one resource.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Source {
    /// When the resource was created. A later resource with its id starts anew.
    since: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    files: BTreeMap<String, Known>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    document: Option<Document>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checked: Option<Checked>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    due: Option<String>,
    /// The failures since the last check that worked.
    #[serde(default)]
    failures: u32,
    /// When the origin accepts requests again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    schedule: Option<Schedule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proposal: Option<Proposal>,
    #[serde(default)]
    spent: Spent,
}

impl Source {
    fn new(resource: &Resource) -> Source {
        Source {
            since: resource.created.at.clone(),
            files: BTreeMap::new(),
            document: None,
            checked: None,
            due: None,
            failures: 0,
            retry_at: None,
            schedule: None,
            proposal: None,
            spent: Spent::default(),
        }
    }

    /// The state `old` if it belongs to `r`, and a new one otherwise.
    fn of(old: Option<Source>, r: &Resource) -> Source {
        old.filter(|s| s.since == r.created.at)
            .unwrap_or_else(|| Source::new(r))
    }

    fn plan(&self) -> Plan {
        self.schedule
            .as_ref()
            .map(|s| s.plan.clone())
            .unwrap_or_default()
    }

    fn interval(&self) -> Option<u64> {
        self.schedule.as_ref()?.plan.interval_seconds
    }

    /// Set the time of the next scheduled check, a little later than asked so that
    /// sources of one schedule spread out.
    fn wait(&mut self, now: Time, seconds: u64) {
        let spread = Duration::from_secs(seconds).as_millis() as u64 / 10;
        let jitter = uuid::Uuid::new_v4().as_u64_pair().0 % spread.max(1);
        let at = now + Duration::from_secs(seconds) + Duration::from_millis(jitter);
        self.due = self.interval().map(|_| text(at));
    }

    fn succeed(&mut self, now: Time) {
        self.failures = 0;
        self.retry_at = None;
        self.wait(now, self.interval().unwrap_or(0));
    }

    /// Back off from a quarter of an hour to a day, and at least as long as the origin
    /// asked for.
    fn fail(&mut self, now: Time, message: String, retry_after: Option<Duration>) {
        self.failures = self.failures.saturating_add(1);
        let backoff = (INTERVAL.start() << (self.failures - 1).min(7)).min(DAY);
        let asked = retry_after.map(|d| d.min(MAX_RETRY_AFTER));
        self.retry_at = asked.map(|d| text(now + d));
        self.wait(now, backoff.max(asked.map_or(0, |d| d.as_secs())));
        self.checked = Some(Checked {
            at: text(now),
            result: Verdict::Failed,
            message: Some(message),
        });
    }
}

/// Whether the catalog still has the resource that `r` was read from, and not a later one
/// with its id.
fn exists(st: &AppState, r: &Resource) -> bool {
    st.resources
        .read()
        .is_ok_and(|c| super::find(&c, &r.id).is_some_and(|now| now.created == r.created))
}

/// Every digest that the versions of `r` pin.
fn digests(r: &Resource) -> BTreeSet<&str> {
    r.versions
        .iter()
        .flat_map(|v| &v.input.distributions)
        .filter_map(|d| d.sha256.as_deref())
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sources {
    sources: BTreeMap<String, Source>,
}

type Loaded = std::result::Result<Sources, String>;

#[derive(Default)]
struct Busy {
    sources: BTreeSet<String>,
    hosts: BTreeSet<String>,
    /// When a schedule last started each source, in case its state cannot be written.
    started: BTreeMap<String, Instant>,
}

/// A place among the running checks, or the only request to a host.
struct Turn {
    busy: Arc<Mutex<Busy>>,
    source: Option<String>,
    host: Option<String>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut busy = self.busy.lock();
        if let Some(id) = &self.source {
            busy.sources.remove(id);
        }
        if let Some(host) = &self.host {
            busy.hosts.remove(host);
        }
    }
}

/// The upstream state of a server: its file, or memory without a data directory.
pub struct Store {
    path: Option<PathBuf>,
    state: Mutex<Loaded>,
    busy: Arc<Mutex<Busy>>,
}

fn load(path: &std::path::Path) -> Loaded {
    let named = |e: String| format!("{}: {e}", path.display());
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Sources::default()),
        Err(e) => return Err(named(e.to_string())),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| named(e.to_string()))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(named(format!("larger than {MAX_FILE_BYTES} bytes")));
    }
    let mut raw: Value = serde_json::from_slice(&bytes).map_err(|e| named(e.to_string()))?;
    sparkles::formats::check_settings(FILE, &raw).map_err(|e| named(e.to_string()))?;
    if let Some(o) = raw.as_object_mut() {
        o.remove("format");
    }
    serde_json::from_value(raw).map_err(|e| named(e.to_string()))
}

impl Store {
    pub fn open(dir: &std::path::Path) -> Store {
        let path = (!dir.as_os_str().is_empty()).then(|| dir.join(FILE));
        let state = path.as_deref().map_or_else(|| Ok(Sources::default()), load);
        if let Err(reason) = &state {
            tracing::error!(
                target: "sparkles::resources",
                reason,
                "the upstream state cannot be read, so source checks are disabled"
            );
        }
        Store {
            path,
            state: Mutex::new(state),
            busy: Arc::default(),
        }
    }

    /// Whether scheduled checks read the current version of `r`. An unreadable state may
    /// hold a schedule.
    pub(super) fn scheduled(&self, r: &Resource) -> bool {
        self.read(r).map_or(true, |s| s.interval().is_some())
    }

    fn read(&self, r: &Resource) -> Result<Source> {
        match &*self.state.lock() {
            Ok(file) => Ok(file
                .sources
                .get(&r.id)
                .filter(|s| s.since == r.created.at)
                .cloned()
                .unwrap_or_else(|| Source::new(r))),
            Err(reason) => Err(Error::Unreadable(reason.clone())),
        }
    }

    fn save(&self, file: &Sources) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let bytes = sparkles::formats::settings_to_vec_at(FILE, file, 1)
            .map_err(|e| Error::Io(e.to_string()))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(Error::Limit("the upstream state is too large".into()));
        }
        sparkles::fsutil::write_atomic(path, &bytes)
            .map_err(|e| Error::Io(format!("writing {}: {e}", path.display())))
    }

    fn change(&self, id: &str, f: impl FnOnce(Option<Source>) -> Option<Source>) -> Result<()> {
        let mut state = self.state.lock();
        let file = state
            .as_mut()
            .map_err(|reason| Error::Unreadable(reason.clone()))?;
        let old = file.sources.remove(id);
        if let Some(new) = f(old.clone()) {
            file.sources.insert(id.to_owned(), new);
        }
        if let Err(e) = self.save(file) {
            file.sources.remove(id);
            file.sources.extend(old.map(|old| (id.to_owned(), old)));
            return Err(e);
        }
        Ok(())
    }

    /// Change the state of `r`, unless the resource was removed or created again since `r`
    /// was read.
    fn update(
        &self,
        st: &AppState,
        r: &Resource,
        f: impl FnOnce(&mut Source),
    ) -> Result<Option<Source>> {
        let mut out = None;
        self.change(&r.id, |old| {
            if !exists(st, r) {
                return old;
            }
            let mut new = Source::of(old, r);
            f(&mut new);
            out = Some(new.clone());
            Some(new)
        })?;
        Ok(out)
    }

    /// Record what a check of `r` learned, unless the resource changed since or `fence`
    /// refuses the state as it is now. A change of the schedule waits for `f`, which can
    /// still give up by returning false. Returns `None` when nothing was recorded.
    fn finish(
        &self,
        st: &AppState,
        r: &Resource,
        fence: impl FnOnce(&Source) -> bool,
        f: impl FnOnce(&mut Source) -> bool,
    ) -> Result<Option<Source>> {
        let mut out = None;
        self.change(&r.id, |old| {
            let mut new = Source::of(old.clone(), r);
            let same = st
                .resources
                .read()
                .is_ok_and(|c| super::find(&c, &r.id) == Some(r));
            if !same || !fence(&new) || !f(&mut new) {
                return old;
            }
            out = Some(new.clone());
            Some(new)
        })?;
        Ok(out)
    }

    /// Count the bytes of a file that a check of `r` completed, whatever becomes of the
    /// check. A resource that was removed meanwhile leaves no state behind.
    fn charge(&self, st: &AppState, r: &Resource, spent: &Spent) -> Result<()> {
        self.update(st, r, |s| s.spent = spent.clone()).map(|_| ())
    }

    /// Drop the state under `id` unless it belongs to the resource that `catalog` has now.
    /// The catalog is read under the lock of the state, so the state of a resource that was
    /// created again meanwhile stays. An unreadable catalog keeps every state. An entry
    /// that stays by mistake is ignored, since a new resource has another creation time.
    pub(super) fn forget(&self, catalog: &super::Resources, id: &str) {
        let known = matches!(&*self.state.lock(), Ok(f) if f.sources.contains_key(id));
        let dropped = |old: Option<Source>| {
            let Ok(now) = catalog.read() else {
                return old;
            };
            old.filter(|s| super::find(&now, id).is_some_and(|r| r.created.at == s.since))
        };
        if known && let Err(e) = self.change(id, dropped) {
            tracing::warn!(target: "sparkles::resources", error = %super::message(&e), "cannot drop the upstream state of a removed resource");
        }
    }

    /// Take a place among the running checks. `None` while all are taken.
    fn try_begin(&self, id: &str) -> Result<Option<Turn>> {
        let mut busy = self.busy.lock();
        if busy.sources.contains(id) {
            return Err(Error::Conflict(
                "source-check-running",
                format!("a check of {id} is running"),
            ));
        }
        if busy.sources.len() >= CHECKS {
            return Ok(None);
        }
        busy.sources.insert(id.to_owned());
        Ok(Some(Turn {
            busy: self.busy.clone(),
            source: Some(id.to_owned()),
            host: None,
        }))
    }

    fn begin(&self, id: &str, opts: &WriteOptions) -> ApiResult<Turn> {
        loop {
            opts.check()?;
            if let Some(turn) = self.try_begin(id)? {
                return Ok(turn);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Wait until no other check talks to `host`.
    fn host(&self, host: String, opts: &WriteOptions) -> ApiResult<Turn> {
        loop {
            opts.check()?;
            if self.busy.lock().hosts.insert(host.clone()) {
                return Ok(Turn {
                    busy: self.busy.clone(),
                    source: None,
                    host: Some(host),
                });
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The scheduled checks that are due, the longest overdue first.
    fn due(&self, now: Time) -> Vec<String> {
        let state = self.state.lock();
        let Ok(file) = &*state else {
            return Vec::new();
        };
        let mut due: Vec<_> = file
            .sources
            .iter()
            .filter(|(_, s)| s.interval().is_some())
            .filter_map(|(id, s)| {
                // an unreadable time is due, and the check then writes a new one
                let at = parsed(s.due.as_ref()).unwrap_or_default();
                (at <= now).then_some((at, id))
            })
            .collect();
        due.sort_unstable();
        due.into_iter().map(|(_, id)| id.clone()).collect()
    }
}

fn api(e: Error) -> ApiError {
    match e {
        Error::Unreadable(reason) => {
            sparkles::error::report_internal(format_args!("source state: {reason}"));
            err_code(
                StatusCode::SERVICE_UNAVAILABLE,
                "source-state-unreadable",
                "the upstream state cannot be read, so source checks are disabled",
            )
        }
        e => e.into(),
    }
}

fn resource(st: &AppState, id: &str) -> ApiResult<Resource> {
    let catalog = st.resources.read()?;
    Ok(super::find(&catalog, id)
        .cloned()
        .ok_or_else(|| super::no_such(id))?)
}

/// Start the scheduled checks that are due and find a free place.
#[doc(hidden)]
pub fn tick(st: &Arc<AppState>, runtime: &tokio::runtime::Handle) {
    let monitor = &st.resources.monitor;
    let rest = Duration::from_secs(*INTERVAL.start());
    for id in monitor.due(Utc::now()) {
        if monitor
            .busy
            .lock()
            .started
            .get(&id)
            .is_some_and(|at| at.elapsed() < rest)
        {
            continue;
        }
        let turn = match monitor.try_begin(&id) {
            Ok(Some(turn)) => turn,
            Ok(None) => return,
            Err(_) => continue,
        };
        let Some(permit) = st.workers.enter() else {
            return;
        };
        monitor
            .busy
            .lock()
            .started
            .insert(id.clone(), Instant::now());
        let (state, runtime) = (st.clone(), runtime.clone());
        let started = std::thread::Builder::new()
            .name("source-check".into())
            .spawn(move || {
                let _permit = permit;
                let _runtime = runtime.enter();
                check::scheduled(&state, &id, turn);
            });
        if let Err(e) = started {
            tracing::warn!(target: "sparkles::resources", error = %e, "cannot start a source check");
            return;
        }
    }
}

/// The schedule and the last check, as every reader of the resource sees them.
fn shown(st: &AppState, r: &Resource, s: &Source) -> Value {
    let plan = s.plan();
    let creator = s.schedule.as_ref().and_then(|s| s.creator.as_ref());
    let mut spent = s.spent.clone();
    json!({
        "resource": r.id,
        "intervalSeconds": plan.interval_seconds,
        "watch": plan.watch,
        "promote": plan.promote,
        "creator": creator.map(Owner::key),
        "nextCheck": s.due,
        "lastCheck": s.checked,
        "failures": s.failures,
        "retryAt": s.retry_at,
        "proposal": s.proposal.as_ref().filter(|p| !p.adopted(r)),
        "fetchedToday": *spent.today(Utc::now()),
        "dailyLimit": st.source_store.source_check_bytes,
    })
}

type St = State<Arc<AppState>>;

/// `GET /$/resources/{id}/schedule`
pub(super) async fn read_schedule(
    State(st): St,
    Path(id): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Response> {
    super::manager::view(&st, &p).reads(&id)?;
    blocking(move || {
        let r = resource(&st, &id)?;
        let s = st.resources.monitor.read(&r).map_err(api)?;
        Ok(Json(shown(&st, &r, &s)).into_response())
    })
    .await
}

/// `PUT /$/resources/{id}/schedule`: replace the schedule. The caller becomes the creator,
/// whose grants every scheduled check needs.
pub(super) async fn write_schedule(
    State(st): St,
    Path(id): Path<String>,
    Extension(p): Extension<Principal>,
    body: Bytes,
) -> ApiResult<Response> {
    let view = super::manager::view(&st, &p);
    view.changes(&id)?;
    super::http::writable(&st)?;
    let plan: Plan = super::manager::parse(&body)?;
    if let Some(seconds) = plan.interval_seconds
        && !INTERVAL.contains(&seconds)
    {
        return Err(invalid(format!(
            "intervalSeconds is from {} to {}",
            INTERVAL.start(),
            INTERVAL.end()
        ))
        .into());
    }
    let creator = Owner::of(&p);
    if plan.interval_seconds.is_some() && creator.is_none() {
        return Err(Error::Forbidden(
            "a scheduled check needs the account of a user, which this caller does not have".into(),
        )
        .into());
    }
    if let Some(watch) = &plan.watch {
        watch.check(&st, &view)?;
    }
    blocking(move || {
        let r = resource(&st, &id)?;
        let replace = |s: &mut Source| {
            if s.plan().watch != plan.watch {
                s.document = None;
            }
            // the first check runs now, or once the origin accepts requests again
            let now = Utc::now();
            let first = parsed(s.retry_at.as_ref()).map_or(now, |at| at.max(now));
            s.due = plan.interval_seconds.map(|_| text(first));
            let revision = s.schedule.as_ref().map_or(0, |s| s.revision) + 1;
            s.schedule = Some(Schedule {
                plan,
                creator,
                revision,
            });
        };
        // a schedule can pin the files of a retired version
        let monitor = &st.resources.monitor;
        let s = super::load::unevicted(&st, || monitor.update(&st, &r, replace))?
            .map_err(api)?
            .ok_or_else(|| super::no_such(&id))?;
        st.resources.monitor.busy.lock().started.remove(&id);
        tracing::info!(
            target: "sparkles::audit",
            event = "resource_schedule_replace",
            resource = id.as_str(),
            principal = p.id().as_str()
        );
        Ok(Json(shown(&st, &r, &s)).into_response())
    })
    .await
}

impl Watch {
    fn check(&self, st: &AppState, view: &super::grants::View) -> Result<()> {
        use super::load::Location;
        let location = Location::parse(&self.url)?;
        view.registers(
            Some(&st.data_dir),
            &VersionInput {
                distributions: vec![super::Distribution {
                    url: self.url.clone(),
                    media_type: None,
                    byte_size: None,
                    sha256: None,
                }],
                ..Default::default()
            },
        )?;
        match self.kind {
            None if self.entry.is_some() => Err(invalid("entry belongs to a registry document")),
            None => Ok(()),
            Some(harvest::Kind::Qleverfile) => {
                Err(invalid("a Qleverfile names no versions to watch"))
            }
            Some(_) if !matches!(location, Location::Http) => {
                Err(invalid("a registry document needs an HTTP or HTTPS URL"))
            }
            Some(_) => Ok(()),
        }
    }
}

/// `POST /$/resources/{id}/check`: check upstream now.
pub(super) async fn check_now(
    State(st): St,
    Path(id): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let source = id.clone();
    task::respond(
        st,
        p,
        task::CHECK,
        (id.clone(), String::new()),
        &uri,
        &headers,
        move |st, p| {
            st.resources.grants.view(p).changes(&id)?;
            let r = resource(st, &id)?;
            check::ready(&st.resources.monitor.read(&r).map_err(api)?)
        },
        move |st, p, opts, progress| check::requested(st, p, &source, opts, progress),
    )
    .await
}

/// `POST /$/resources/{id}/versions/{version}/fetch`: fill the store from a pinned
/// version.
pub(super) async fn fetch(
    State(st): St,
    Path((resource, version)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    use super::load;
    let pin = super::Pin { resource, version };
    let wanted = pin.clone();
    task::respond(
        st,
        p,
        task::FETCH,
        (pin.resource.clone(), String::new()),
        &uri,
        &headers,
        move |st, p| {
            let view = st.resources.grants.view(p);
            load::fetchable(st, &view, &pin, &WriteOptions::default()).map(|_| ())
        },
        move |st, p, opts, progress| {
            let files = load::fetch(st, p, &wanted, opts, progress)?;
            Ok(json!({"resource": wanted.resource, "version": wanted.version, "files": files}))
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources::Resources;

    fn create(catalog: &Resources) -> Resource {
        let input = serde_json::from_value(json!({"kind": "source", "title": "t"})).unwrap();
        catalog
            .admin()
            .create("open", input, Vec::new(), "user:alice")
            .unwrap()
    }

    #[test]
    fn a_late_cleanup_keeps_the_state_of_a_resource_that_was_created_again() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Resources::at_dir(dir.path());
        let failing = |r: &Resource| Source {
            failures: 3,
            ..Source::new(r)
        };
        let first = create(&catalog);
        let old = failing(&first);
        catalog.monitor.change("open", |_| Some(old)).unwrap();
        catalog.admin().delete("open", None).unwrap();
        let second = create(&catalog);
        let new = failing(&second);
        catalog
            .monitor
            .change("open", |old| {
                assert_eq!(old, None);
                Some(new)
            })
            .unwrap();
        // a check that read the first resource cleans up only now
        catalog.monitor.forget(&catalog, "open");
        assert_eq!(catalog.monitor.read(&second).unwrap().failures, 3);
        assert_eq!(catalog.monitor.read(&first).unwrap().failures, 0);

        // what a removed resource left behind goes
        let stale = failing(&first);
        catalog.monitor.change("open", |_| Some(stale)).unwrap();
        catalog.monitor.forget(&catalog, "open");
        catalog
            .monitor
            .change("open", |old| {
                assert_eq!(old, None);
                None
            })
            .unwrap();
    }

    #[test]
    fn a_resource_that_is_created_again_at_once_has_another_creation_time() {
        let catalog = Resources::at_dir(std::path::Path::new(""));
        let mut last = String::new();
        for _ in 0..200 {
            let r = create(&catalog);
            assert!(r.created.at > last, "{} after {last}", r.created.at);
            last = r.created.at;
            catalog.admin().delete("open", None).unwrap();
        }
    }
}

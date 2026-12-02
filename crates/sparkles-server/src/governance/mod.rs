//! Vocabulary governance and change requests (spec U12, roadmap item 627).
//!
//! A governed vocabulary names one protected release branch of a dataset, the graphs that
//! hold the vocabulary there, and the identities that hold its three roles. Editors open
//! change requests, which collect edits on a source branch. Reviewers comment and ask for
//! changes. Approvers approve, reject and merge. The release branch takes merges only
//! through change requests that enough approvers approved at the source's current head:
//! the server sets the branch's `changeRequests` requirement in `branches.json`, so core
//! refuses every other merge on every surface.
//!
//! Roles narrow access and never widen it. Every action also needs the ordinary grants:
//! reading the release branch to see a vocabulary, writing the source branch to open a
//! request, and the merge access of `POST /$/merge/{ds}` to merge one.
//!
//! The vocabularies and requests live in `<dataDir>/governance.json`, outside every
//! dataset, written privately and atomically. A file of a newer format, or one that does
//! not parse, is refused and never rewritten: the routes answer `503
//! governance-unavailable`, and the release branches keep refusing merges.

pub mod http;
#[cfg(all(test, feature = "auth"))]
mod tests;
#[cfg(test)]
mod tests_open;

use crate::auth::{Kind, Principal};
use crate::watches::Owner;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// The file in the data directory.
pub const FILE: &str = "governance.json";
/// The most vocabularies of a server.
pub const MAX_VOCABULARIES: usize = 1000;
/// The most change requests a server keeps. Once full, the oldest merged or rejected
/// request makes room, and a server whose requests are all open refuses new ones.
pub const MAX_REQUESTS: usize = 10_000;
/// The most events (reviews, edits and state changes) of one request. Non-terminal
/// events stop one short of this limit so a merge or rejection can always be recorded.
pub const MAX_EVENTS: usize = 500;
/// Bytes kept free below [`MAX_FILE_BYTES`] for each open, non-merging request so it can
/// always admit and settle a merge or be rejected.
pub const TERMINAL_RESERVE_PER_OPEN: usize = 2048;
/// Bytes kept free below [`MAX_FILE_BYTES`] for each request with an in-flight merge
/// intent so merge settlement or crash reconciliation always fits.
pub const TERMINAL_RESERVE_PER_MERGING: usize = 1024;
/// Bytes kept free below [`MAX_FILE_BYTES`] for server-owned cleanup journal entries
/// (such as pending identity-replacement forgets).
const SYSTEM_RESERVE_BYTES: usize = 4096;
/// The most members of one role, and the most graphs of one vocabulary.
pub const MAX_MEMBERS: usize = 64;
pub const MAX_GRAPHS: usize = 64;
/// The longest title, and the longest description or review body, in bytes.
pub const MAX_TITLE: usize = 256;
pub const MAX_TEXT: usize = 16 * 1024;
/// The most approvals a vocabulary can require.
pub const MAX_APPROVALS: u32 = 10;
/// The largest file.
pub const MAX_FILE_BYTES: usize = 16 << 20;

/// What a role allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// opens change requests and edits its own
    Editor,
    /// comments, approves and asks for changes; an approval does not count
    Reviewer,
    /// what a reviewer does, with approvals that count, and rejects and merges
    Approver,
}

/// Who did something, and when (RFC 3339, milliseconds, UTC).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stamp {
    pub by: String,
    pub at: String,
}

impl Stamp {
    pub fn now(by: &str) -> Stamp {
        Stamp {
            by: by.to_string(),
            at: now(),
        }
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// A governed vocabulary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Vocabulary {
    pub id: String,
    pub title: String,
    /// the dataset's name when the vocabulary was last written; a rename changes it
    pub dataset: String,
    /// the dataset's id: records follow a rename, and a dataset made again under the
    /// name starts without them
    pub dataset_id: uuid::Uuid,
    /// the release branch's name when it was last read; a rename changes it
    pub branch: String,
    /// the release branch's id: a branch made again under the name is another branch
    pub branch_id: uuid::Uuid,
    /// the graphs of the release branch that hold the vocabulary
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub editors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approvers: Vec<String>,
    pub required_approvals: u32,
    /// counts every change of the roles or the required approvals; reviews made under an
    /// earlier revision no longer count
    pub revision: u64,
    pub created: Stamp,
    pub modified: Stamp,
}

impl Vocabulary {
    fn members(&self, r: Role) -> &[String] {
        match r {
            Role::Editor => &self.editors,
            Role::Reviewer => &self.reviewers,
            Role::Approver => &self.approvers,
        }
    }
}

/// The stored state of a change request. `approved` is not stored: a request in
/// review is approved while its approvals hold at the source's current head.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Draft,
    Review,
    Merged,
    Rejected,
}

impl Status {
    pub fn open(self) -> bool {
        matches!(self, Status::Draft | Status::Review)
    }
}

/// What a review says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Approve,
    Changes,
    Comment,
}

/// What an event records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventKind {
    Created,
    Edited,
    Status,
    Review,
    Merged,
}

/// One entry of a request's history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Event {
    pub kind: EventKind,
    pub by: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// the strongest role the reviewer held when it reviewed
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// the source head a review is about, or the source head a merge took
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<u64>,
    /// the vocabulary's revision when it reviewed
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    /// the approver entry an approval rested on: the reviewer's identity, or the
    /// `group:` or `role:` entry it held the role through
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// the merge commit on the release branch (`None` when a crash left it unknown)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<u64>,
}

impl Event {
    fn new(kind: EventKind, by: &str) -> Event {
        Event {
            kind,
            by: by.to_string(),
            at: now(),
            verdict: None,
            role: None,
            head: None,
            revision: None,
            via: None,
            status: None,
            body: None,
            commit: None,
        }
    }
}

/// A merge that started: written before the merge runs, so a crash between the merge
/// commit and the request's update can be reconciled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Merging {
    pub head: u64,
    pub by: String,
    pub at: String,
    /// the release branch's head when the merge was admitted
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<u64>,
    /// whether the release branch already descended from `head` when the merge was admitted
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub baseline: bool,
    /// whether admission enforced `expect.target` slot binding (`target + 1`) and
    /// per-target serialization (format 2); absent on parent-version intents
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub target_bound: bool,
}

/// A change request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ChangeRequest {
    pub id: String,
    pub vocabulary: String,
    /// the dataset's name when the request was opened
    pub dataset: String,
    pub dataset_id: uuid::Uuid,
    /// the source branch's name when it was last read
    pub source: String,
    pub source_id: uuid::Uuid,
    /// the release branch's name when the request was opened or last read
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
    pub target_id: uuid::Uuid,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub author: String,
    pub created: String,
    pub updated: String,
    pub status: Status,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<Event>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merging: Option<Merging>,
}

/// How far a request in review is from being approved at one source head.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Approvals {
    /// the approvers whose latest verdict approves this head
    pub approved_by: Vec<String>,
    /// the reviewers and approvers whose latest verdict asks for changes
    pub changes_by: Vec<String>,
    pub required: u32,
    pub approved: bool,
}

/// Whether an approval's membership holds now (see [`Verifier`]).
pub trait Verify {
    /// Whether `by`, which approved through the approver entry `via`, still holds the
    /// approver role of `v`.
    fn holds_now(&self, v: &Vocabulary, by: &str, via: &str) -> bool;
}

/// What re-checks the approvals of a request. An identity entry that is still listed
/// holds. A `group:` or `role:` entry holds for the caller, whose principal is live, and
/// for a configured user, whose roles the auth configuration gives now. The groups and
/// roles of other OIDC and proxy accounts are known only from their own sign-in, so
/// their approvals through such an entry do not count.
pub struct Verifier<'a> {
    pub caller: &'a Principal,
    pub auth: Option<&'a crate::auth::Auth>,
}

impl Verify for Verifier<'_> {
    fn holds_now(&self, v: &Vocabulary, by: &str, via: &str) -> bool {
        if !v.approvers.iter().any(|m| m == via) {
            return false;
        }
        if via == by {
            return true;
        }
        if let Some(name) = by.strip_prefix("user:")
            && self.auth.is_some()
        {
            return configured_user(self.auth, name).is_some_and(|p| member_of(&p, via));
        }
        if identity(self.caller).as_deref() == Some(by) {
            return member_of(self.caller, via);
        }
        false
    }
}

/// The configured user `name` as the auth configuration gives it now.
#[cfg(feature = "auth")]
pub(crate) fn configured_user(auth: Option<&crate::auth::Auth>, name: &str) -> Option<Principal> {
    auth?.user_principal(name)
}

#[cfg(not(feature = "auth"))]
pub(crate) fn configured_user(_: Option<&crate::auth::Auth>, _: &str) -> Option<Principal> {
    None
}

impl ChangeRequest {
    /// The approvals that hold at source head `head` under vocabulary `v`. A verdict
    /// counts only when it is the reviewer's latest, at the vocabulary's current revision.
    /// An approval also needs the approver role, this head, a reviewer other than the
    /// author, and membership that `verify` confirms now. A request for changes blocks
    /// until the reviewer approves.
    pub fn approvals(&self, v: &Vocabulary, head: u64, verify: &dyn Verify) -> Approvals {
        let mut latest: BTreeMap<&str, &Event> = BTreeMap::new();
        for e in &self.events {
            if e.kind == EventKind::Review
                && matches!(e.verdict, Some(Verdict::Approve | Verdict::Changes))
                && e.revision == Some(v.revision)
            {
                latest.insert(&e.by, e);
            }
        }
        let mut a = Approvals {
            required: v.required_approvals,
            ..Default::default()
        };
        for (by, e) in latest {
            match e.verdict {
                Some(Verdict::Approve)
                    if e.role == Some(Role::Approver)
                        && e.head == Some(head)
                        && by != self.author
                        && verify.holds_now(v, by, e.via.as_deref().unwrap_or(by)) =>
                {
                    a.approved_by.push(by.to_string());
                }
                Some(Verdict::Changes) => a.changes_by.push(by.to_string()),
                _ => {}
            }
        }
        a.approved = self.status == Status::Review
            && a.changes_by.is_empty()
            && a.approved_by.len() as u64 >= u64::from(v.required_approvals.max(1));
        a
    }
}

/// A dataset identity whose replacement started and whose governance records may be
/// removed once retirement is confirmed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PendingForget {
    pub dataset: String,
    pub dataset_id: uuid::Uuid,
}

/// The content of the file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Body {
    #[serde(default)]
    pub vocabularies: Vec<Vocabulary>,
    #[serde(default)]
    pub requests: Vec<ChangeRequest>,
    /// dataset identities whose replacement was prepared and whose cleanup replays on
    /// startup once retirement is confirmed
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_forgets: Vec<PendingForget>,
}

/// Exact byte overhead added to pretty-printed `governance.json` by a request's
/// `"merging"` field, so merge admission and refusal are zero-sum on `bytes + reserve`
/// and unrelated edits cannot consume the space required to return a refused merge to
/// review.
pub(crate) fn merging_serialized_bytes(m: &Merging) -> usize {
    let base = serde_json::to_vec_pretty(&serde_json::json!({
        "requests": [{ "a": 1 }]
    }))
    .map_or(0, |v| v.len());
    let with = serde_json::to_vec_pretty(&serde_json::json!({
        "requests": [{ "a": 1, "merging": m }]
    }))
    .map_or(base, |v| v.len());
    with.saturating_sub(base)
}

/// Bytes that must stay free below [`MAX_FILE_BYTES`] to guarantee every remaining open
/// request and in-flight merge intent can still settle or return to review.
pub(crate) fn reserve_bytes(b: &Body) -> usize {
    b.requests
        .iter()
        .map(|r| {
            if r.status.open() {
                match &r.merging {
                    Some(m) => {
                        TERMINAL_RESERVE_PER_OPEN.saturating_sub(merging_serialized_bytes(m))
                    }
                    None => TERMINAL_RESERVE_PER_OPEN,
                }
            } else if r.merging.is_some() {
                TERMINAL_RESERVE_PER_MERGING
            } else {
                0
            }
        })
        .fold(0usize, usize::saturating_add)
}

/// Which reserve policy applies to a governance file write.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteKind {
    Ordinary,
    Terminal,
    System,
}

/// Why the store refused.
#[derive(Debug)]
pub enum Refusal {
    /// the file is of a newer format, does not parse, or cannot be read
    Unavailable(String),
    /// a limit of the store
    Limit(String),
    /// the file could not be written
    Save(String),
}

/// File metadata stamp used to share a parsed [`Body`] across concurrent reads when the
/// underlying `governance.json` has not changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    mtime: Option<SystemTime>,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

fn file_stamp(meta: &std::fs::Metadata) -> FileStamp {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    FileStamp {
        len: meta.len(),
        mtime: meta.modified().ok(),
        #[cfg(unix)]
        ctime: meta.ctime(),
        #[cfg(unix)]
        ctime_nsec: meta.ctime_nsec(),
        #[cfg(unix)]
        dev: meta.dev(),
        #[cfg(unix)]
        ino: meta.ino(),
    }
}

struct CachedBody {
    /// `None` when the file did not exist (or for an in-memory store).
    stamp: Option<FileStamp>,
    body: Arc<Body>,
}

#[cfg(test)]
type AfterWriteHook = Arc<dyn Fn(&Path) + Send + Sync>;

/// The governance store of a server (`AppState::governance`).
pub struct Governance {
    path: Option<PathBuf>,
    /// the cached content (and for a file-backed store, the lock of read-modify-write)
    mem: Mutex<Option<CachedBody>>,
    /// serializes vocabulary PUT/DELETE and restore enforcement with the core branch
    /// requirement flag; always taken before `main_dataset` so waiters hold no dataset
    requirement: Mutex<()>,
    /// the requests whose merge runs in this process, mapped to `(dataset_id, target_id)`
    /// so at most one merge runs per release branch at a time
    live: Mutex<HashMap<String, (uuid::Uuid, uuid::Uuid)>>,
    #[cfg(test)]
    after_write_hook: Mutex<Option<AfterWriteHook>>,
    #[cfg(all(test, feature = "backup"))]
    skip_forget_after_swap: std::sync::atomic::AtomicBool,
}

impl Default for Governance {
    fn default() -> Self {
        Governance::in_dir(Path::new(""))
    }
}

impl Governance {
    /// The store of a data directory, or one in memory when `dir` is empty.
    pub fn in_dir(dir: &Path) -> Governance {
        let path = (!dir.as_os_str().is_empty()).then(|| dir.join(FILE));
        let initial = path.is_none().then(|| CachedBody {
            stamp: None,
            body: Arc::new(Body::default()),
        });
        Governance {
            path,
            mem: Mutex::new(initial),
            requirement: Mutex::new(()),
            live: Mutex::new(HashMap::new()),
            #[cfg(test)]
            after_write_hook: Mutex::new(None),
            #[cfg(all(test, feature = "backup"))]
            skip_forget_after_swap: std::sync::atomic::AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_after_write_hook(&self, hook: Option<AfterWriteHook>) {
        *self.after_write_hook.lock() = hook;
    }

    /// Test helper scoped to this server's governance store: simulate a shutdown right
    /// after catalog publication and before the replaced identity's governance records
    /// are forgotten.
    #[cfg(all(test, feature = "backup"))]
    pub(crate) fn set_skip_forget_after_swap(&self, on: bool) {
        self.skip_forget_after_swap
            .store(on, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(all(test, feature = "backup"))]
    pub(crate) fn skip_forget_after_swap(&self) -> bool {
        self.skip_forget_after_swap
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether governance state is persisted to `<dataDir>/governance.json`.
    pub(crate) fn is_persistent(&self) -> bool {
        self.path.is_some()
    }

    /// Serialize changes to the core branch change-request requirement flag across
    /// vocabulary registration, deletion and restore enforcement. Callers must take this
    /// lock before acquiring an `Arc<Dataset>` so waiting callers never stall a restore
    /// drain.
    pub(crate) fn lock_requirement(&self) -> parking_lot::MutexGuard<'_, ()> {
        self.requirement.lock()
    }

    fn load_cached(&self, slot: &mut Option<CachedBody>) -> Result<Arc<Body>, Refusal> {
        let Some(path) = &self.path else {
            let entry = slot.get_or_insert_with(|| CachedBody {
                stamp: None,
                body: Arc::new(Body::default()),
            });
            return Ok(Arc::clone(&entry.body));
        };
        let meta = match std::fs::metadata(path) {
            Ok(m) => Some(m),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                *slot = None;
                return Err(Refusal::Unavailable(format!("{}: {e}", path.display())));
            }
        };
        let Some(meta) = meta else {
            if let Some(c) = slot.as_ref()
                && c.stamp.is_none()
            {
                return Ok(Arc::clone(&c.body));
            }
            let body = Arc::new(Body::default());
            *slot = Some(CachedBody {
                stamp: None,
                body: Arc::clone(&body),
            });
            return Ok(body);
        };
        let stamp = file_stamp(&meta);
        if let Some(c) = slot.as_ref()
            && c.stamp == Some(stamp)
        {
            return Ok(Arc::clone(&c.body));
        }
        let file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let body = Arc::new(Body::default());
                *slot = Some(CachedBody {
                    stamp: None,
                    body: Arc::clone(&body),
                });
                return Ok(body);
            }
            Err(e) => {
                *slot = None;
                return Err(Refusal::Unavailable(format!("{}: {e}", path.display())));
            }
        };
        let fd_stamp_before = file.metadata().ok().map(|m| file_stamp(&m));
        let mut bytes = Vec::new();
        if let Err(e) = std::io::Read::read_to_end(
            &mut std::io::Read::take(&file, MAX_FILE_BYTES as u64 + 1),
            &mut bytes,
        ) {
            *slot = None;
            return Err(Refusal::Unavailable(format!("{}: {e}", path.display())));
        }
        let fd_stamp_after = file.metadata().ok().map(|m| file_stamp(&m));
        let fd_stamp = match (fd_stamp_before, fd_stamp_after) {
            (Some(a), Some(b)) if a == b => Some(a),
            _ => None,
        };
        if bytes.len() > MAX_FILE_BYTES {
            *slot = None;
            return Err(Refusal::Unavailable(format!(
                "{} is larger than {MAX_FILE_BYTES} bytes",
                path.display()
            )));
        }
        let mut raw: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => {
                *slot = None;
                return Err(Refusal::Unavailable(format!("{}: {e}", path.display())));
            }
        };
        if let Err(e) = sparkles::formats::check_settings(FILE, &raw) {
            *slot = None;
            return Err(Refusal::Unavailable(format!("{}: {e}", path.display())));
        }
        if let Some(o) = raw.as_object_mut() {
            o.remove("format");
            o.remove("writtenBy");
        }
        let body: Body = match serde_json::from_value(raw) {
            Ok(b) => b,
            Err(e) => {
                *slot = None;
                return Err(Refusal::Unavailable(format!("{}: {e}", path.display())));
            }
        };
        let body = Arc::new(body);
        *slot = fd_stamp.map(|s| CachedBody {
            stamp: Some(s),
            body: Arc::clone(&body),
        });
        Ok(body)
    }

    /// Read everything, sharing one parsed copy while the file is unchanged.
    pub fn read(&self) -> Result<Arc<Body>, Refusal> {
        let mut mem = self.mem.lock();
        self.load_cached(&mut mem)
    }

    /// Change the content: `f` changes a copy, which is written whole when `f` succeeds.
    /// Every write keeps [`reserve_bytes`] free below [`MAX_FILE_BYTES`] for every
    /// remaining open request and in-flight merge intent.
    pub fn update<T, E: From<Refusal>>(
        &self,
        f: impl FnOnce(&mut Body) -> Result<T, E>,
    ) -> Result<T, E> {
        self.update_inner(WriteKind::Ordinary, |b| f(b).map(|out| (out, true)))
    }

    /// Like [`update`](Self::update), for terminal updates (merge admission/settlement,
    /// rejection, vocabulary deletion, dataset cleanup). Remaining open requests and
    /// in-flight merge intents keep their full byte reserves; closing or advancing a
    /// request frees only that request's own reserve, and terminal transitions on
    /// upgraded files with an inherited reservation deficit may proceed while staying
    /// within [`MAX_FILE_BYTES`] without raising `bytes + reserve`.
    pub fn update_terminal<T, E: From<Refusal>>(
        &self,
        f: impl FnOnce(&mut Body) -> Result<T, E>,
    ) -> Result<T, E> {
        self.update_inner(WriteKind::Terminal, |b| f(b).map(|out| (out, true)))
    }

    /// Like [`update`](Self::update), writing only when `f` reports `changed == true`.
    pub fn update_maybe<T, E: From<Refusal>>(
        &self,
        terminal: bool,
        f: impl FnOnce(&mut Body) -> Result<(T, bool), E>,
    ) -> Result<T, E> {
        let kind = if terminal {
            WriteKind::Terminal
        } else {
            WriteKind::Ordinary
        };
        self.update_inner(kind, f)
    }

    fn update_system<T, E: From<Refusal>>(
        &self,
        f: impl FnOnce(&mut Body) -> Result<(T, bool), E>,
    ) -> Result<T, E> {
        self.update_inner(WriteKind::System, f)
    }

    fn update_inner<T, E: From<Refusal>>(
        &self,
        kind: WriteKind,
        f: impl FnOnce(&mut Body) -> Result<(T, bool), E>,
    ) -> Result<T, E> {
        let mut mem = self.mem.lock();
        let cur = self.load_cached(&mut mem)?;
        let prev_reserve = reserve_bytes(&cur);
        let mut b = (*cur).clone();
        let (out, changed) = f(&mut b)?;
        if !changed {
            return Ok(out);
        }
        if b.vocabularies.len() > MAX_VOCABULARIES {
            return Err(Refusal::Limit(format!("at most {MAX_VOCABULARIES} vocabularies")).into());
        }
        prune(&mut b).map_err(E::from)?;
        let bytes = sparkles::formats::settings_to_vec(FILE, &b)
            .map_err(|e| Refusal::Save(e.to_string()))?;
        let new_reserve = reserve_bytes(&b);
        let total_reserve = match kind {
            WriteKind::System => new_reserve,
            WriteKind::Ordinary | WriteKind::Terminal => {
                new_reserve.saturating_add(SYSTEM_RESERVE_BYTES)
            }
        };
        let limit = MAX_FILE_BYTES.saturating_sub(total_reserve);
        if bytes.len() > limit {
            let prev_len = sparkles::formats::settings_to_vec(FILE, cur.as_ref())
                .map(|prev| prev.len())
                .ok();
            // A strictly shrinking cleanup (such as deleting a vocabulary or forgetting a
            // retired dataset) is allowed when it reduces serialized size without raising
            // the reserve and still fits under MAX_FILE_BYTES.
            let shrinking = bytes.len() <= MAX_FILE_BYTES
                && new_reserve <= prev_reserve
                && prev_len.is_some_and(|prev| bytes.len() < prev);
            // A pure terminal transition (pure rejection, merge admission, completion or
            // refusal reconciliation) on an upgraded file carrying an inherited
            // reservation deficit is allowed when it stays within MAX_FILE_BYTES and does
            // not increase `bytes + reserve`, preserving other requests' obligations.
            let terminal_deficit_ok = kind == WriteKind::Terminal
                && bytes.len() <= MAX_FILE_BYTES
                && prev_len.is_some_and(|prev| {
                    bytes.len().saturating_add(new_reserve) <= prev.saturating_add(prev_reserve)
                });
            if !shrinking && !terminal_deficit_ok {
                return Err(Refusal::Limit(format!(
                    "the governance file would take {} bytes, more than {limit} bytes",
                    bytes.len()
                ))
                .into());
            }
        }
        match &self.path {
            Some(path) => {
                // Invalidate before writing and keep uncached until the next read opens
                // the descriptor, so an external atomic replacement is never paired with
                // stale in-memory bytes.
                *mem = None;
                write_private(path, &bytes).map_err(|e| Refusal::Save(e.to_string()))?;
                #[cfg(test)]
                if let Some(hook) = self.after_write_hook.lock().as_ref() {
                    hook(path);
                }
            }
            None => {
                *mem = Some(CachedBody {
                    stamp: None,
                    body: Arc::new(b),
                });
            }
        }
        Ok(out)
    }

    /// Mark request `id`'s merge on `(dataset_id, target_id)` as running in this process;
    /// `false` when this request or another request targeting the same release branch
    /// already runs.
    pub(crate) fn start_merge(
        &self,
        id: &str,
        dataset_id: uuid::Uuid,
        target_id: uuid::Uuid,
    ) -> bool {
        let mut live = self.live.lock();
        if live.contains_key(id) || live.values().any(|v| *v == (dataset_id, target_id)) {
            return false;
        }
        live.insert(id.to_string(), (dataset_id, target_id));
        true
    }

    pub(crate) fn end_merge(&self, id: &str) {
        self.live.lock().remove(id);
    }

    /// Whether `dataset` currently has any vocabulary, change request, or pending-forget
    /// entry in `governance.json`.
    #[cfg(feature = "backup")]
    pub(crate) fn has_records_for(&self, dataset: uuid::Uuid) -> Result<bool, Refusal> {
        let cur = self.read()?;
        Ok(cur.vocabularies.iter().any(|v| v.dataset_id == dataset)
            || cur.requests.iter().any(|r| r.dataset_id == dataset)
            || cur.pending_forgets.iter().any(|p| p.dataset_id == dataset))
    }

    /// Durably record that `dataset` (`dataset_id`) is being replaced so cleanup replays
    /// on startup if the process stops between catalog publication and [`forget`].
    #[cfg(any(feature = "backup", all(test, feature = "auth")))]
    pub(crate) fn record_pending_forget(
        &self,
        dataset: &str,
        dataset_id: uuid::Uuid,
    ) -> Result<(), Refusal> {
        self.update_system(|b| -> Result<((), bool), Refusal> {
            if b.pending_forgets.iter().any(|p| p.dataset_id == dataset_id) {
                return Ok(((), false));
            }
            b.pending_forgets.push(PendingForget {
                dataset: dataset.to_string(),
                dataset_id,
            });
            Ok(((), true))
        })
    }

    /// Remove a pending-forget journal entry without touching the dataset's governance
    /// records (used when a replacement rolls back or startup confirms the identity is
    /// still live).
    pub(crate) fn clear_pending_forget(&self, dataset_id: uuid::Uuid) -> Result<(), Refusal> {
        self.update_system(|b| -> Result<((), bool), Refusal> {
            let before = b.pending_forgets.len();
            b.pending_forgets.retain(|p| p.dataset_id != dataset_id);
            Ok(((), b.pending_forgets.len() != before))
        })
    }

    /// Drop the records of a deleted or replaced dataset. Its branches went with it, so
    /// nothing is left to refuse merges; this keeps the file from holding records no
    /// route reaches.
    pub(crate) fn forget(&self, dataset: uuid::Uuid) -> Result<(), Refusal> {
        let held = |b: &Body| {
            b.vocabularies.iter().any(|v| v.dataset_id == dataset)
                || b.requests.iter().any(|r| r.dataset_id == dataset)
                || b.pending_forgets.iter().any(|p| p.dataset_id == dataset)
        };
        let cur = self.read()?;
        if !held(&cur) {
            return Ok(());
        }
        drop(cur);
        self.update_system(|b| -> Result<((), bool), Refusal> {
            let had = held(b);
            b.vocabularies.retain(|v| v.dataset_id != dataset);
            b.requests.retain(|r| r.dataset_id != dataset);
            b.pending_forgets.retain(|p| p.dataset_id != dataset);
            Ok(((), had))
        })
    }

    /// Whether request `id`'s merge runs in this process now.
    pub(crate) fn merging_here(&self, id: &str) -> bool {
        self.live.lock().contains_key(id)
    }
}

fn refusal_to_store_error(e: Refusal) -> sparkles::Error {
    match e {
        Refusal::Unavailable(m) => {
            sparkles::Error::Corrupt(format!("reading governance file for enforcement: {m}"))
        }
        Refusal::Limit(m) | Refusal::Save(m) => {
            sparkles::Error::Invalid(format!("governance enforcement failed: {m}"))
        }
    }
}

/// Reapply branch protection and the change-request requirement to every listed branch of
/// `store` that a vocabulary record of `st.governance` names. Callers must hold
/// `st.governance.lock_requirement()`.
pub(crate) fn enforce_store_locked(
    st: &crate::state::AppState,
    store: &sparkles::store::Store,
) -> sparkles::Result<()> {
    if st.read_only || (st.governance.is_persistent() && store.root().is_none()) {
        return Ok(());
    }
    let body = st.governance.read().map_err(refusal_to_store_error)?;
    let did = store.dataset_id();
    let mut branches: Vec<uuid::Uuid> = body
        .vocabularies
        .iter()
        .filter(|v| v.dataset_id == did)
        .map(|v| v.branch_id)
        .collect();
    branches.sort();
    branches.dedup();
    if branches.is_empty() {
        return Ok(());
    }
    let opts = sparkles::guard::WriteOptions {
        deadline: Some(Instant::now() + Duration::from_secs(30)),
        ..Default::default()
    };
    for branch_id in branches {
        let Some(name) = store.branch_name_of(branch_id)? else {
            continue;
        };
        let info = store.branch_info(&name)?;
        if !info.protected {
            store.set_branch_protected(&name, true)?;
        }
        if !info.change_requests {
            store.set_change_requests(&name, true, Some(branch_id), &opts)?;
        }
    }
    Ok(())
}

/// Reapply branch protection and the change-request requirement to a staged restored
/// store directory before it is published in the catalog. Callers must hold
/// `st.governance.lock_requirement()`.
#[cfg(feature = "backup")]
pub(crate) fn enforce_staged_locked(
    st: &crate::state::AppState,
    dir: &Path,
) -> sparkles::Result<()> {
    if st.read_only {
        return Ok(());
    }
    let body = st.governance.read().map_err(refusal_to_store_error)?;
    if body.vocabularies.is_empty() {
        return Ok(());
    }
    let store = sparkles::store::Store::open(dir, st.store_opts.clone())?;
    enforce_store_locked(st, &store)
}

/// Protect and require change requests on every listed branch of a catalog dataset before
/// it is published to routing, serialized with vocabulary PUT/DELETE.
pub(crate) fn enforce_dataset(
    st: &crate::state::AppState,
    ds: &sparkles::Dataset,
) -> sparkles::Result<()> {
    let _req = st.governance.lock_requirement();
    enforce_store_locked(st, ds.store())
}

/// Protect and require change requests on every listed branch of `ds` that a vocabulary
/// record names, serialized with vocabulary PUT/DELETE.
pub(crate) fn enforce(
    st: &crate::state::AppState,
    ds: &crate::state::Dataset,
) -> sparkles::Result<()> {
    let _req = st.governance.lock_requirement();
    enforce_store_locked(st, &ds.store)
}

/// Enforce vocabulary governance across every currently open dataset of `st` (used on
/// startup for datasets attached after deferred open, propagating failures so an
/// unprotected dataset is never released).
pub(crate) fn enforce_all(st: &crate::state::AppState) -> anyhow::Result<()> {
    if st.read_only {
        return Ok(());
    }
    for (name, ds) in st.open_datasets() {
        enforce(st, &ds).map_err(|e| {
            tracing::error!(
                target: "sparkles::governance",
                dataset = %name,
                error = %e,
                "could not enforce vocabulary governance on dataset at startup"
            );
            anyhow::anyhow!("could not enforce vocabulary governance on /{name}: {e}")
        })?;
    }
    Ok(())
}

/// Replay durably journaled identity-replacement cleanups after startup opens datasets.
/// Coordinates with the restore journal writer via `lock_requirement()` and pins the
/// catalog's management state through both the retirement decision and governance file
/// update so concurrent renames or in-flight restores cannot omit a live UUID or clear
/// an active swap's journal entry. A pending entry whose identity is still live is
/// cleared without deleting its records; an entry is forgotten only when every registered
/// dataset is open and accounted for and none holds that identity.
pub(crate) fn replay_pending_forgets(st: &crate::state::AppState) -> anyhow::Result<()> {
    if st.read_only {
        return Ok(());
    }
    let _req = st.governance.lock_requirement();
    let body = st
        .governance
        .read()
        .map_err(|e| anyhow::anyhow!("reading governance file for cleanup replay: {e:?}"))?;
    if body.pending_forgets.is_empty() {
        return Ok(());
    }
    let pinned = st
        .catalog
        .pin_identities_for_cleanup()
        .map_err(|e| anyhow::anyhow!("pinning catalog state for governance cleanup replay: {e}"))?;
    for pf in &body.pending_forgets {
        if pinned.is_live(pf.dataset_id) {
            st.governance
                .clear_pending_forget(pf.dataset_id)
                .map_err(|e| {
                    anyhow::anyhow!(
                        "clearing live pending governance cleanup for /{}: {e:?}",
                        pf.dataset
                    )
                })?;
        } else if pinned.all_accounted() {
            st.governance.forget(pf.dataset_id).map_err(|e| {
                anyhow::anyhow!(
                    "replaying retired governance cleanup for /{}: {e:?}",
                    pf.dataset
                )
            })?;
        }
    }
    drop(pinned);
    Ok(())
}

/// Governance steps run by the production startup callback after datasets open.
/// Enforces any open datasets attached after deferred open, then replays durably
/// journaled identity-replacement cleanups. An unavailable `governance.json` already
/// refused registered datasets during per-dataset open (which stops startup under
/// `--require-all-datasets` and serves degraded mode otherwise), so cleanup replay logs
/// and continues instead of turning degraded startup into a fatal process exit.
pub(crate) fn after_open(
    st: &crate::state::AppState,
    stop: &crate::startup::StopFlag,
) -> anyhow::Result<()> {
    enforce_all(st)?;
    stop.check()?;
    if let Err(e) = replay_pending_forgets(st) {
        tracing::warn!(
            target: "sparkles::governance",
            error = %e,
            "skipping governance pending-cleanup replay at startup"
        );
    }
    Ok(())
}

/// Summary of what historical merge evidence outstanding non-baseline pending merge
/// intents on one `(dataset_id, target_id)` can still consult during crash reconciliation.
#[derive(Default)]
struct PendingReconcileNeeds {
    /// Minimum admission target commit `t0` among legacy (`!target_bound && !baseline`)
    /// intents: `None` means no legacy intent on this target, `Some(None)` means an
    /// unbounded legacy intent, and `Some(Some(t0))` covers commits `seq > t0`.
    /// Legacy intents also consult commit-less historical merges on the same target.
    legacy_floor: Option<Option<u64>>,
    /// Exact admitted commit slots (`target + 1`) of non-baseline `target_bound` intents.
    bound_slots: HashSet<u64>,
    /// Whether a non-baseline `target_bound` intent lacks `target`, so any explicit merged
    /// commit on this target may be checked against `claimed`.
    bound_unbounded: bool,
}

/// Summarize per-`(dataset_id, target_id)` reconciliation evidence needs from all
/// outstanding pending merge intents. Baseline intents generate no candidates and need no
/// historical records.
fn pending_reconcile_needs(
    requests: &[ChangeRequest],
) -> HashMap<(uuid::Uuid, uuid::Uuid), PendingReconcileNeeds> {
    let mut needs: HashMap<(uuid::Uuid, uuid::Uuid), PendingReconcileNeeds> = HashMap::new();
    for r in requests {
        let Some(m) = &r.merging else {
            continue;
        };
        if m.baseline {
            continue;
        }
        let entry = needs.entry((r.dataset_id, r.target_id)).or_default();
        if m.target_bound {
            match m.target {
                Some(t0) => {
                    if let Some(slot) = t0.checked_add(1) {
                        entry.bound_slots.insert(slot);
                    }
                }
                None => entry.bound_unbounded = true,
            }
        } else {
            entry.legacy_floor = Some(match (entry.legacy_floor, m.target) {
                (None, t) => t,
                (Some(Some(a)), Some(b)) => Some(a.min(b)),
                (Some(_), _) => None,
            });
        }
    }
    needs
}

/// Whether a closed request carries merge ownership evidence that an outstanding
/// pending merge intent on the same `(dataset_id, target_id)` may still need during
/// crash reconciliation.
fn needed_for_pending_reconcile(
    r: &ChangeRequest,
    needs: &HashMap<(uuid::Uuid, uuid::Uuid), PendingReconcileNeeds>,
) -> bool {
    let Some(need) = needs.get(&(r.dataset_id, r.target_id)) else {
        return false;
    };
    let mut saw_merged_event = false;
    for e in &r.events {
        if e.kind == EventKind::Merged {
            saw_merged_event = true;
            match e.commit {
                Some(seq) => {
                    if need.bound_unbounded || need.bound_slots.contains(&seq) {
                        return true;
                    }
                    if let Some(floor) = need.legacy_floor
                        && floor.is_none_or(|t0| seq > t0)
                    {
                        return true;
                    }
                }
                None => {
                    if need.legacy_floor.is_some() {
                        return true;
                    }
                }
            }
        }
    }
    need.legacy_floor.is_some() && r.status == Status::Merged && !saw_merged_event
}

/// Keep the requests within [`MAX_REQUESTS`] by dropping the oldest closed ones that are
/// not needed as merge ownership evidence for any outstanding pending merge intent.
fn prune(b: &mut Body) -> Result<(), Refusal> {
    if b.requests.len() <= MAX_REQUESTS {
        return Ok(());
    }
    let needs = pending_reconcile_needs(&b.requests);
    while b.requests.len() > MAX_REQUESTS {
        let Some(i) = b
            .requests
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                !r.status.open() && r.merging.is_none() && !needed_for_pending_reconcile(r, &needs)
            })
            .min_by(|x, y| x.1.updated.cmp(&y.1.updated))
            .map(|(i, _)| i)
        else {
            return Err(Refusal::Limit(format!(
                "at most {MAX_REQUESTS} change requests, and none can be pruned while open requests or pending merges need them"
            )));
        };
        b.requests.remove(i);
    }
    Ok(())
}

#[cfg(feature = "auth")]
fn write_private(p: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    crate::auth::write_private(p, bytes)
}

#[cfg(not(feature = "auth"))]
fn write_private(p: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    crate::settings::secrets::write_atomic(p, bytes, 0o600)?;
    Ok(())
}

/// The key that names the caller in roles and history: `user:bob`, `oidc:…`, `proxy:…`
/// or `local` without auth. A minted token acts for its owner. Anonymous callers and
/// static tokens have none, so they hold no role.
pub fn identity(p: &Principal) -> Option<String> {
    Owner::of(p).map(|o| o.key())
}

/// Whether a member string is well formed: `user:`, `oidc:`, `proxy:`, `group:` or
/// `role:` and a name, or `local`.
pub fn valid_member(m: &str) -> bool {
    if m == "local" {
        return true;
    }
    let Some((kind, name)) = m.split_once(':') else {
        return false;
    };
    matches!(kind, "user" | "oidc" | "proxy" | "group" | "role")
        && !name.is_empty()
        && name.len() <= 256
        && !name.chars().any(char::is_control)
}

/// Whether `p` holds role `r` of `v`. The caller's identity, its provider's or proxy's
/// groups and its configured roles are read from the live principal. An approver also
/// holds the reviewer role.
pub fn holds(p: &Principal, v: &Vocabulary, r: Role) -> bool {
    match r {
        Role::Reviewer => {
            entry(p, v.members(Role::Reviewer)).is_some()
                || entry(p, v.members(Role::Approver)).is_some()
        }
        r => entry(p, v.members(r)).is_some(),
    }
}

/// Whether `p` is a member of the single role entry `m`: its own identity, a `group:`
/// from its provider or proxy, or a `role:` from its auth configuration.
pub fn member_of(p: &Principal, m: &str) -> bool {
    let Some(me) = identity(p) else {
        return false;
    };
    if m == me {
        return true;
    }
    let caller = p.caller();
    m.strip_prefix("group:")
        .is_some_and(|g| caller.groups.iter().any(|x| x == g))
        || (p.kind != Kind::Anonymous
            && m.strip_prefix("role:")
                .is_some_and(|r| caller.roles.iter().any(|x| x == r)))
}

/// The entry of `list` that `p` is a member through: its identity when listed, else the
/// first `group:` or `role:` entry it holds.
pub fn entry(p: &Principal, list: &[String]) -> Option<String> {
    let me = identity(p)?;
    if list.contains(&me) {
        return Some(me);
    }
    list.iter().find(|m| member_of(p, m)).cloned()
}

/// The strongest reviewing role `p` holds on `v`.
pub fn reviewing_role(p: &Principal, v: &Vocabulary) -> Option<Role> {
    if holds(p, v, Role::Approver) {
        Some(Role::Approver)
    } else if holds(p, v, Role::Reviewer) {
        Some(Role::Reviewer)
    } else {
        None
    }
}

/// Whether `id` is a vocabulary id: 1 to 64 letters, digits, `.`, `_` and `-`, starting
/// with a letter or digit.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Whether `e` is a terminal event (`Merged` or `Status` to `Rejected`) that may use the
/// reserved final slot of [`MAX_EVENTS`].
fn is_terminal_event(e: &Event) -> bool {
    e.kind == EventKind::Merged
        || (e.kind == EventKind::Status && e.status == Some(Status::Rejected))
}

/// Append `e` to `r`'s history within [`MAX_EVENTS`]. Non-terminal events stop at
/// `MAX_EVENTS - 1`, leaving the last slot for the request's terminal merge or rejection.
pub(crate) fn push_event(r: &mut ChangeRequest, e: Event) -> Result<(), Refusal> {
    let cap = if is_terminal_event(&e) {
        MAX_EVENTS
    } else {
        MAX_EVENTS - 1
    };
    if r.events.len() >= cap {
        return Err(Refusal::Limit(format!(
            "change request {} holds {cap} events, the most it may",
            r.id
        )));
    }
    r.updated = e.at.clone();
    r.events.push(e);
    Ok(())
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    fn sample_request() -> ChangeRequest {
        ChangeRequest {
            id: "r1".into(),
            vocabulary: "onto".into(),
            dataset: "ds".into(),
            dataset_id: uuid::Uuid::new_v4(),
            source: "dev".into(),
            source_id: uuid::Uuid::new_v4(),
            target: "main".into(),
            target_id: uuid::Uuid::new_v4(),
            title: "T".into(),
            description: String::new(),
            author: "user:ed".into(),
            created: now(),
            updated: now(),
            status: Status::Review,
            events: Vec::new(),
            merging: None,
        }
    }

    #[test]
    fn push_event_reserves_the_last_slot_for_terminal_events() {
        let mut r = sample_request();
        for _ in 0..(MAX_EVENTS - 1) {
            let mut e = Event::new(EventKind::Review, "user:rev");
            e.verdict = Some(Verdict::Comment);
            push_event(&mut r, e).unwrap();
        }
        assert_eq!(r.events.len(), MAX_EVENTS - 1);
        let mut extra = Event::new(EventKind::Review, "user:rev");
        extra.verdict = Some(Verdict::Comment);
        assert!(matches!(push_event(&mut r, extra), Err(Refusal::Limit(_))));
        let mut draft = Event::new(EventKind::Status, "user:ed");
        draft.status = Some(Status::Draft);
        assert!(matches!(push_event(&mut r, draft), Err(Refusal::Limit(_))));
        let mut r2 = r.clone();
        let mut rej = Event::new(EventKind::Status, "user:app1");
        rej.status = Some(Status::Rejected);
        push_event(&mut r, rej).unwrap();
        assert_eq!(r.events.len(), MAX_EVENTS);
        let merged = Event::new(EventKind::Merged, "user:app1");
        push_event(&mut r2, merged).unwrap();
        assert_eq!(r2.events.len(), MAX_EVENTS);
    }

    #[test]
    fn member_of_checks_the_exact_entry() {
        let mut p = Principal::local();
        p.kind = Kind::Oidc;
        p.name = Arc::from("alice@example");
        p.info = Arc::new(crate::auth::PrincipalInfo {
            owner: Some(crate::auth::Identity {
                kind: Kind::Oidc,
                name: "alice@example".into(),
                groups: vec!["editors".into()],
                display_name: None,
            }),
            ..Default::default()
        });
        assert!(member_of(&p, "oidc:alice@example"));
        assert!(member_of(&p, "group:editors"));
        assert!(!member_of(&p, "group:ops"));
        assert!(!member_of(&p, "role:admins"));
        assert!(!member_of(&p, "user:alice@example"));
    }

    #[test]
    fn read_shares_one_parsed_body_until_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let g = Governance::in_dir(dir.path());
        g.update(|b| -> Result<(), Refusal> {
            b.requests.push(sample_request());
            Ok(())
        })
        .unwrap();
        let a = g.read().unwrap();
        let b = g.read().unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        g.update(|body| -> Result<(), Refusal> {
            body.requests[0].title = "T2".into();
            Ok(())
        })
        .unwrap();
        let c = g.read().unwrap();
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!(c.requests[0].title, "T2");
    }

    #[test]
    fn external_atomic_replacement_after_write_is_not_masked_by_cache() {
        let dir = tempfile::tempdir().unwrap();
        let g = Governance::in_dir(dir.path());
        g.set_after_write_hook(Some(Arc::new(|path: &Path| {
            let tmp = path.with_extension("ext.tmp");
            std::fs::write(&tmp, br#"{"format":99,"vocabularies":[],"requests":[]}"#).unwrap();
            std::fs::rename(&tmp, path).unwrap();
        })));
        g.update(|b| -> Result<(), Refusal> {
            b.requests.push(sample_request());
            Ok(())
        })
        .unwrap();
        g.set_after_write_hook(None);
        assert!(matches!(g.read(), Err(Refusal::Unavailable(_))));
    }

    #[test]
    fn prune_preserves_merge_ownership_evidence_needed_by_pending_intents() {
        let did = uuid::Uuid::new_v4();
        let tid = uuid::Uuid::new_v4();
        let make = |id: &str, updated: &str, status: Status| ChangeRequest {
            id: id.into(),
            vocabulary: "v".into(),
            dataset: "ds".into(),
            dataset_id: did,
            source: "dev".into(),
            source_id: uuid::Uuid::new_v4(),
            target: "main".into(),
            target_id: tid,
            title: "T".into(),
            description: String::new(),
            author: "user:ed".into(),
            created: updated.into(),
            updated: updated.into(),
            status,
            events: Vec::new(),
            merging: None,
        };
        let mut body = Body::default();
        // Oldest closed request: merged with commit > t0 (needed by pending intent).
        let mut pinned_commit = make("pinned-commit", "2020-01-01T00:00:00.000Z", Status::Merged);
        let mut ev = Event::new(EventKind::Merged, "user:app1");
        ev.head = Some(5);
        ev.commit = Some(12);
        pinned_commit.events.push(ev);
        body.requests.push(pinned_commit);

        // Second oldest: commit-less historical merge (needed by pending intent).
        let mut pinned_commitless = make(
            "pinned-commitless",
            "2020-01-01T00:00:01.000Z",
            Status::Merged,
        );
        let mut ev = Event::new(EventKind::Merged, "user:app1");
        ev.head = Some(5);
        pinned_commitless.events.push(ev);
        body.requests.push(pinned_commitless);

        // Third oldest: merged at commit <= t0 (outside pending window -> prunable).
        let mut old_safe = make("old-safe", "2020-01-01T00:00:02.000Z", Status::Merged);
        let mut ev = Event::new(EventKind::Merged, "user:app1");
        ev.head = Some(2);
        ev.commit = Some(10);
        old_safe.events.push(ev);
        body.requests.push(old_safe);

        // Pending legacy intent at t0 = 10.
        let mut pending = make("pending-a", "2022-01-01T00:00:00.000Z", Status::Review);
        pending.merging = Some(Merging {
            head: 5,
            by: "user:app1".into(),
            at: now(),
            target: Some(10),
            baseline: false,
            target_bound: false,
        });
        body.requests.push(pending);

        // Fill remaining slots with open requests so only `old-safe` is prunable.
        for i in 0..(MAX_REQUESTS - 3) {
            body.requests.push(make(
                &format!("open-{i}"),
                "2023-01-01T00:00:00.000Z",
                Status::Review,
            ));
        }
        assert_eq!(body.requests.len(), MAX_REQUESTS + 1);
        prune(&mut body).unwrap();
        assert_eq!(body.requests.len(), MAX_REQUESTS);
        assert!(body.requests.iter().any(|r| r.id == "pinned-commit"));
        assert!(body.requests.iter().any(|r| r.id == "pinned-commitless"));
        assert!(!body.requests.iter().any(|r| r.id == "old-safe"));

        // Adding one more request with no prunable closed requests refuses with Limit
        // rather than dropping pinned ownership evidence.
        body.requests
            .push(make("overflow", "2024-01-01T00:00:00.000Z", Status::Review));
        assert!(matches!(prune(&mut body), Err(Refusal::Limit(_))));
        assert!(body.requests.iter().any(|r| r.id == "pinned-commit"));
        assert!(body.requests.iter().any(|r| r.id == "pinned-commitless"));

        // Once the pending intent settles, the pinned requests become prunable again.
        body.requests
            .iter_mut()
            .find(|r| r.id == "pending-a")
            .unwrap()
            .merging = None;
        prune(&mut body).unwrap();
        assert_eq!(body.requests.len(), MAX_REQUESTS);
        assert!(!body.requests.iter().any(|r| r.id == "pinned-commit"));
    }

    #[test]
    fn prune_slot_bound_and_baseline_intents_do_not_pin_unrelated_merges() {
        let did = uuid::Uuid::new_v4();
        let tid = uuid::Uuid::new_v4();
        let make = |id: &str, updated: &str, status: Status| ChangeRequest {
            id: id.into(),
            vocabulary: "v".into(),
            dataset: "ds".into(),
            dataset_id: did,
            source: "dev".into(),
            source_id: uuid::Uuid::new_v4(),
            target: "main".into(),
            target_id: tid,
            title: "T".into(),
            description: String::new(),
            author: "user:ed".into(),
            created: updated.into(),
            updated: updated.into(),
            status,
            events: Vec::new(),
            merging: None,
        };
        let make_merged = |id: &str, updated: &str, commit: Option<u64>| {
            let mut r = make(id, updated, Status::Merged);
            let mut ev = Event::new(EventKind::Merged, "user:app1");
            ev.head = Some(5);
            ev.commit = commit;
            r.events.push(ev);
            r
        };

        // Case 1: Slot-bound intent at target = 10 protects ONLY commit 11 (target + 1).
        // Oldest commit-less merge and later commit 12 must be evicted before younger rejected
        // rows, while exact slot commit 11 stays protected.
        let mut body = Body::default();
        body.requests.push(make_merged(
            "oldest-commitless",
            "2020-01-01T00:00:00.000Z",
            None,
        ));
        body.requests.push(make_merged(
            "older-commit-12",
            "2020-01-01T00:00:01.000Z",
            Some(12),
        ));
        body.requests.push(make_merged(
            "pinned-slot-11",
            "2020-01-01T00:00:02.000Z",
            Some(11),
        ));
        body.requests.push(make(
            "younger-rejected",
            "2020-01-01T00:00:03.000Z",
            Status::Rejected,
        ));
        let mut bound = make("pending-bound", "2022-01-01T00:00:00.000Z", Status::Review);
        bound.merging = Some(Merging {
            head: 5,
            by: "user:app1".into(),
            at: now(),
            target: Some(10),
            baseline: false,
            target_bound: true,
        });
        body.requests.push(bound);
        let fill = MAX_REQUESTS - body.requests.len();
        for i in 0..fill {
            body.requests.push(make(
                &format!("open-{i}"),
                "2023-01-01T00:00:00.000Z",
                Status::Review,
            ));
        }
        assert_eq!(body.requests.len(), MAX_REQUESTS);

        // First overflow evicts `oldest-commitless`, preserving `younger-rejected`.
        body.requests
            .push(make("new-1", "2024-01-01T00:00:00.000Z", Status::Review));
        prune(&mut body).unwrap();
        assert!(!body.requests.iter().any(|r| r.id == "oldest-commitless"));
        assert!(body.requests.iter().any(|r| r.id == "younger-rejected"));

        // Second overflow evicts `older-commit-12` (not the exact target + 1 slot).
        body.requests
            .push(make("new-2", "2024-01-01T00:00:01.000Z", Status::Review));
        prune(&mut body).unwrap();
        assert!(!body.requests.iter().any(|r| r.id == "older-commit-12"));
        assert!(body.requests.iter().any(|r| r.id == "younger-rejected"));

        // Third overflow protects `pinned-slot-11` (exact target + 1 slot) and evicts
        // `younger-rejected` instead.
        body.requests
            .push(make("new-3", "2024-01-01T00:00:02.000Z", Status::Review));
        prune(&mut body).unwrap();
        assert!(body.requests.iter().any(|r| r.id == "pinned-slot-11"));
        assert!(!body.requests.iter().any(|r| r.id == "younger-rejected"));

        // Case 2: Baseline-only intent protects nothing (neither commit-less merges nor
        // exact target + 1 commits).
        let mut body = Body::default();
        body.requests.push(make_merged(
            "oldest-commitless",
            "2020-01-01T00:00:00.000Z",
            None,
        ));
        body.requests.push(make_merged(
            "older-commit-11",
            "2020-01-01T00:00:01.000Z",
            Some(11),
        ));
        body.requests.push(make(
            "younger-rejected",
            "2020-01-01T00:00:02.000Z",
            Status::Rejected,
        ));
        let mut base = make(
            "pending-baseline",
            "2022-01-01T00:00:00.000Z",
            Status::Review,
        );
        base.merging = Some(Merging {
            head: 5,
            by: "user:app1".into(),
            at: now(),
            target: Some(10),
            baseline: true,
            target_bound: false,
        });
        body.requests.push(base);
        let fill = MAX_REQUESTS - body.requests.len();
        for i in 0..fill {
            body.requests.push(make(
                &format!("open-{i}"),
                "2023-01-01T00:00:00.000Z",
                Status::Review,
            ));
        }
        body.requests
            .push(make("new-1", "2024-01-01T00:00:00.000Z", Status::Review));
        body.requests
            .push(make("new-2", "2024-01-01T00:00:01.000Z", Status::Review));
        prune(&mut body).unwrap();
        assert!(!body.requests.iter().any(|r| r.id == "oldest-commitless"));
        assert!(!body.requests.iter().any(|r| r.id == "older-commit-11"));
        assert!(body.requests.iter().any(|r| r.id == "younger-rejected"));

        // Case 3: Adding an overlapping legacy intent still protects the oldest commit-less
        // merge and evicts `younger-rejected` instead.
        let mut body = Body::default();
        body.requests.push(make_merged(
            "oldest-commitless",
            "2020-01-01T00:00:00.000Z",
            None,
        ));
        body.requests.push(make(
            "younger-rejected",
            "2020-01-01T00:00:01.000Z",
            Status::Rejected,
        ));
        let mut bound = make("pending-bound", "2022-01-01T00:00:00.000Z", Status::Review);
        bound.merging = Some(Merging {
            head: 5,
            by: "user:app1".into(),
            at: now(),
            target: Some(10),
            baseline: false,
            target_bound: true,
        });
        body.requests.push(bound);
        let mut legacy = make("pending-legacy", "2022-01-01T00:00:01.000Z", Status::Review);
        legacy.merging = Some(Merging {
            head: 5,
            by: "user:app1".into(),
            at: now(),
            target: Some(10),
            baseline: false,
            target_bound: false,
        });
        body.requests.push(legacy);
        let fill = MAX_REQUESTS - body.requests.len();
        for i in 0..fill {
            body.requests.push(make(
                &format!("open-{i}"),
                "2023-01-01T00:00:00.000Z",
                Status::Review,
            ));
        }
        body.requests
            .push(make("new-1", "2024-01-01T00:00:00.000Z", Status::Review));
        prune(&mut body).unwrap();
        assert!(body.requests.iter().any(|r| r.id == "oldest-commitless"));
        assert!(!body.requests.iter().any(|r| r.id == "younger-rejected"));
    }
}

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
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// The file in the data directory.
pub const FILE: &str = "governance.json";
/// The most vocabularies of a server.
pub const MAX_VOCABULARIES: usize = 1000;
/// The most change requests a server keeps. Once full, the oldest merged or rejected
/// request makes room, and a server whose requests are all open refuses new ones.
pub const MAX_REQUESTS: usize = 10_000;
/// The most events (reviews, edits and state changes) of one request.
pub const MAX_EVENTS: usize = 500;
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
        if identity(self.caller).as_deref() == Some(by) {
            return holds(self.caller, v, Role::Approver);
        }
        by.strip_prefix("user:")
            .and_then(|name| configured_user(self.auth, name))
            .is_some_and(|p| holds(&p, v, Role::Approver))
    }
}

/// The configured user `name` as the auth configuration gives it now.
#[cfg(feature = "auth")]
fn configured_user(auth: Option<&crate::auth::Auth>, name: &str) -> Option<Principal> {
    auth?.user_principal(name)
}

#[cfg(not(feature = "auth"))]
fn configured_user(_: Option<&crate::auth::Auth>, _: &str) -> Option<Principal> {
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

/// The content of the file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Body {
    #[serde(default)]
    pub vocabularies: Vec<Vocabulary>,
    #[serde(default)]
    pub requests: Vec<ChangeRequest>,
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

/// The governance store of a server (`AppState::governance`).
pub struct Governance {
    path: Option<PathBuf>,
    /// the content without a file; with one, the lock of read-modify-write
    mem: Mutex<Body>,
    /// the requests whose merge runs in this process
    live: Mutex<HashSet<String>>,
}

impl Default for Governance {
    fn default() -> Self {
        Governance::in_dir(Path::new(""))
    }
}

impl Governance {
    /// The store of a data directory, or one in memory when `dir` is empty.
    pub fn in_dir(dir: &Path) -> Governance {
        Governance {
            path: (!dir.as_os_str().is_empty()).then(|| dir.join(FILE)),
            mem: Mutex::new(Body::default()),
            live: Mutex::new(HashSet::new()),
        }
    }

    fn load(&self, mem: &Body) -> Result<Body, Refusal> {
        let Some(path) = &self.path else {
            return Ok(mem.clone());
        };
        let file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Body::default()),
            Err(e) => return Err(Refusal::Unavailable(format!("{}: {e}", path.display()))),
        };
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(
            &mut std::io::Read::take(file, MAX_FILE_BYTES as u64 + 1),
            &mut bytes,
        )
        .map_err(|e| Refusal::Unavailable(format!("{}: {e}", path.display())))?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(Refusal::Unavailable(format!(
                "{} is larger than {MAX_FILE_BYTES} bytes",
                path.display()
            )));
        }
        let mut raw: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| Refusal::Unavailable(format!("{}: {e}", path.display())))?;
        sparkles::formats::check_settings(FILE, &raw)
            .map_err(|e| Refusal::Unavailable(format!("{}: {e}", path.display())))?;
        if let Some(o) = raw.as_object_mut() {
            o.remove("format");
            o.remove("writtenBy");
        }
        serde_json::from_value(raw)
            .map_err(|e| Refusal::Unavailable(format!("{}: {e}", path.display())))
    }

    /// Read everything.
    pub fn read(&self) -> Result<Body, Refusal> {
        let mem = self.mem.lock();
        self.load(&mem)
    }

    /// Change the content: `f` changes a copy, which is written whole when `f` succeeds.
    pub fn update<T, E: From<Refusal>>(
        &self,
        f: impl FnOnce(&mut Body) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut mem = self.mem.lock();
        let mut b = self.load(&mem)?;
        let out = f(&mut b)?;
        if b.vocabularies.len() > MAX_VOCABULARIES {
            return Err(Refusal::Limit(format!("at most {MAX_VOCABULARIES} vocabularies")).into());
        }
        prune(&mut b).map_err(E::from)?;
        let bytes = sparkles::formats::settings_to_vec(FILE, &b)
            .map_err(|e| Refusal::Save(e.to_string()))?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(Refusal::Limit(format!(
                "the governance file would take {} bytes, more than {MAX_FILE_BYTES}",
                bytes.len()
            ))
            .into());
        }
        match &self.path {
            Some(path) => write_private(path, &bytes).map_err(|e| Refusal::Save(e.to_string()))?,
            None => *mem = b,
        }
        Ok(out)
    }

    /// Mark request `id`'s merge as running in this process; `false` when one runs.
    pub(crate) fn start_merge(&self, id: &str) -> bool {
        self.live.lock().insert(id.to_string())
    }

    pub(crate) fn end_merge(&self, id: &str) {
        self.live.lock().remove(id);
    }

    /// Drop the records of a deleted dataset. Its branches went with it, so nothing is
    /// left to refuse merges; this keeps the file from holding records no route reaches.
    pub(crate) fn forget(&self, dataset: uuid::Uuid) -> Result<(), Refusal> {
        let held = |b: &Body| {
            b.vocabularies.iter().any(|v| v.dataset_id == dataset)
                || b.requests.iter().any(|r| r.dataset_id == dataset)
        };
        if !held(&self.read()?) {
            return Ok(());
        }
        self.update(|b| -> Result<(), Refusal> {
            b.vocabularies.retain(|v| v.dataset_id != dataset);
            b.requests.retain(|r| r.dataset_id != dataset);
            Ok(())
        })
    }

    /// Whether request `id`'s merge runs in this process now.
    pub(crate) fn merging_here(&self, id: &str) -> bool {
        self.live.lock().contains(id)
    }
}

/// Keep the requests within [`MAX_REQUESTS`] by dropping the oldest closed ones.
fn prune(b: &mut Body) -> Result<(), Refusal> {
    while b.requests.len() > MAX_REQUESTS {
        let Some(i) = b
            .requests
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.status.open() && r.merging.is_none())
            .min_by(|x, y| x.1.updated.cmp(&y.1.updated))
            .map(|(i, _)| i)
        else {
            return Err(Refusal::Limit(format!(
                "at most {MAX_REQUESTS} change requests, and all of them are open"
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

/// The entry of `list` that `p` is a member through: its identity when listed, else the
/// first `group:` or `role:` entry it holds.
pub fn entry(p: &Principal, list: &[String]) -> Option<String> {
    let me = identity(p)?;
    if list.contains(&me) {
        return Some(me);
    }
    let caller = p.caller();
    list.iter()
        .find(|m| {
            m.strip_prefix("group:")
                .is_some_and(|g| caller.groups.iter().any(|x| x == g))
                || (p.kind != Kind::Anonymous
                    && m.strip_prefix("role:")
                        .is_some_and(|g| caller.roles.iter().any(|x| x == g)))
        })
        .cloned()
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

/// Append `e` to `r`'s history within [`MAX_EVENTS`]. A full history refuses, so no
/// review or state change is ever dropped.
pub(crate) fn push_event(r: &mut ChangeRequest, e: Event) -> Result<(), Refusal> {
    if r.events.len() >= MAX_EVENTS {
        return Err(Refusal::Limit(format!(
            "change request {} holds {MAX_EVENTS} events, the most it may",
            r.id
        )));
    }
    r.updated = e.at.clone();
    r.events.push(e);
    Ok(())
}

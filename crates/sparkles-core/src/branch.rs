//! Branches and merges ([F09](../../../docs/specs/F09-branches-and-merges.md)).
//!
//! A branch is a named, writable line of commits that starts from a commit of another
//! branch. Every persistent dataset has the branch `main`, which is the dataset's own
//! store. Other branches live under `<dataset>/branches/<branch id>/`, each a store with
//! its own write-ahead log, commits, history and writer lock. A new branch writes no
//! index: its first generation is *linked*, which means it reads the base files of the
//! generation that owns its starting commit and replays that generation's log up to the
//! commit. The branch owns a full index only after its first rebuild.
//!
//! This module holds the public types of the branch API. The engine is in
//! `store/branching.rs` (the branch table, creation, deletion, holds and merge bases)
//! and `store/merge.rs` (three-way merges).

use crate::commit::CommitInfo;
use crate::error::{Error, Result};
use oxrdf::{GraphName, NamedNode, Term};
use serde::Serialize;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

/// The name of every dataset's own branch.
pub const MAIN: &str = "main";

/// The most branches a dataset may have, `main` included, unless the store options
/// say otherwise.
pub const DEFAULT_MAX_BRANCHES: usize = 64;

/// The most log segments a linked generation chains before a new branch is built as its
/// own generation.
pub const DEFAULT_MAX_BRANCH_DEPTH: usize = 4;

/// Bits of a stored blank node's payload that count nodes within one branch. The bits
/// above them hold the branch's ordinal.
pub const BNODE_COUNTER_BITS: u32 = 43;

/// The first blank-node payload of the branch with `ordinal`.
pub fn bnode_range_start(ordinal: u16) -> u64 {
    (ordinal as u64) << BNODE_COUNTER_BITS
}

/// The branch ordinal of a stored blank node's payload.
pub fn bnode_ordinal(payload: u64) -> u64 {
    payload >> BNODE_COUNTER_BITS
}

/// The last counter value records exhaustion so the persisted frontier always
/// belongs to the allocating branch, even after a restart.
pub(crate) fn advance_bnode(payload: u64) -> Option<u64> {
    let next = payload.checked_add(1)?;
    (payload < crate::id::Id::LOCAL_BNODE_BIT && bnode_ordinal(next) == bnode_ordinal(payload))
        .then_some(next)
}

/// Maximum byte length of a hierarchical `git/<remote>/<ref>` tracking branch name. It
/// matches the limit `branch.json` enforces on every branch name.
pub const MAX_GIT_TRACKING_BRANCH_BYTES: usize = 64;

/// The prefix of the branch names that only the Git importer creates (F25 Phase 3).
pub const GIT_TRACKING_PREFIX: &str = "git/";

/// Whether `name` is a `git/<remote>/<ref>` tracking branch name.
pub fn is_git_tracking_name(name: &str) -> bool {
    name.starts_with(GIT_TRACKING_PREFIX)
}

/// Whether `name` is a valid branch name:
/// - a single segment matching `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`, with at least one letter
///   and not `head`, or
/// - a hierarchical git-tracking branch `git/<remote>/<ref>` (with one or more `/`-separated
///   ref segments) up to [`MAX_GIT_TRACKING_BRANCH_BYTES`] bytes where every segment after
///   `git` matches `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`.
pub fn valid_name(name: &str) -> bool {
    if let Some(rest) = name.strip_prefix("git/") {
        if name.len() > MAX_GIT_TRACKING_BRANCH_BYTES || rest.is_empty() {
            return false;
        }
        let mut parts = rest.split('/');
        let Some(remote) = parts.next() else {
            return false;
        };
        if !crate::history::valid_name(remote) {
            return false;
        }
        let mut ref_segments = 0usize;
        for seg in parts {
            if !crate::history::valid_name(seg) {
                return false;
            }
            ref_segments += 1;
        }
        return ref_segments >= 1;
    }
    crate::history::valid_name(name)
        && name.bytes().any(|b| b.is_ascii_alphabetic())
        && name != "head"
}

/// A commit of some branch: the branch id and the seq.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub struct CommitRef {
    pub branch_id: uuid::Uuid,
    pub seq: u64,
}

/// A commit named by its branch name (`None` when that branch was deleted).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NamedCommitRef {
    pub branch: Option<String>,
    pub branch_id: uuid::Uuid,
    pub seq: u64,
}

/// What a branch holds on disk.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchStorage {
    /// the branch still reads an upstream generation's base files
    pub linked: bool,
    /// bytes of the branch's own directory
    pub own_bytes: u64,
    /// bytes of upstream generations that are no longer current there and that this
    /// branch's link keeps
    pub held_bytes: u64,
    /// the current generation of the branch (`gen-0001` while linked)
    pub generation: String,
}

/// One branch, as listings show it.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchInfo {
    pub name: String,
    pub id: uuid::Uuid,
    pub ordinal: u16,
    /// the head commit (`None` when the branch's files cannot be read)
    #[serde(skip)]
    pub head: Option<CommitInfo>,
    /// the commit the branch started from (`None` for `main`)
    pub from: Option<NamedCommitRef>,
    /// the branch it was created from (`None` for `main`)
    pub upstream: Option<String>,
    /// the merge base with the upstream
    pub merge_base: Option<NamedCommitRef>,
    /// own commits the upstream does not descend from, and the reverse
    pub ahead: u64,
    pub behind: u64,
    pub protected: bool,
    /// merges into the branch need an approved change request (spec U12, item 627)
    pub change_requests: bool,
    pub note: Option<String>,
    pub created_ms: i64,
    pub storage: BranchStorage,
    /// the branch's directory is listed but missing or unreadable
    pub broken: bool,
    /// set on a scratch branch, which an MCP agent created for speculative writes
    pub scratch: Option<Scratch>,
}

/// What approval queue a scratch branch serves (spec C18 §8.8, C33).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewQueue {
    /// Queue kind: `"sparqlUpdates"` or `"conversationFacts"`.
    pub kind: String,
    /// The configured agent key in `memory.json` (user name or role name).
    pub agent: String,
    /// The target branch this queue buffers writes for (always `"main"`).
    pub target: String,
}

/// The mark of a scratch branch (spec C17 §5.7, C33): a branch that an agent created
/// through the MCP server's `create_branch` tool. Its creator — and any principal it was
/// handed off to in `shared_with` — may merge and delete it even with grants limited to
/// some graphs (still bounded by the caller's own grants), and the server may delete it
/// once it has been idle for longer than the operator allows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scratch {
    /// the principal that created the branch, as the server names it in its logs
    pub creator: String,
    /// the branch never expires, as `create_branch` with `keep: true` asks; a table that
    /// holds a kept branch is format 3 of `branches.json`
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    /// principals this scratch branch has been handed off to for review (C33); a table
    /// with any non-empty `shared_with` or `review_queue` is format 7 of `branches.json`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_with: Vec<String>,
    /// set when the branch was provisioned as a policy-bound approval queue (C18 §8.8, C33)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_queue: Option<ReviewQueue>,
}

/// Most principals a single scratch branch may be handed off to (C33).
pub const MAX_HANDOFF_RECIPIENTS: usize = 16;

/// ECMA-262 JSON Schema / OpenAPI regex pattern matching [`is_valid_principal_id`]'s
/// canonical principal ID format and boundary character class.
///
/// The boundary class excludes exactly Unicode `White_Space` and C0/C1 control
/// characters (`char::is_whitespace() || char::is_control()` in Rust), avoiding
/// ECMAScript `\s`'s inclusion of U+FEFF (which Rust `str::trim()` preserves).
pub const PRINCIPAL_ID_PATTERN: &str = r"^(local|anonymous|(user|token|oidc|proxy|cert):([^\u0000-\u0020\u007f-\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]|[^\u0000-\u0020\u007f-\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000][^\u0000-\u001f\u007f-\u009f]*[^\u0000-\u0020\u007f-\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]))$";

/// Canonical `Principal::id` validation for scratch-branch handoff recipients.
///
/// Accepts `"local"`, `"anonymous"`, or `"<kind>:<identity>"` where `<kind>` is one of
/// `"user"`, `"token"`, `"oidc"`, `"proxy"`, or `"cert"` and `<identity>` is non-empty, has no
/// leading/trailing whitespace, and contains no control characters (total length <= 200).
pub fn is_valid_principal_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 200 || id.chars().any(|c| c.is_control()) {
        return false;
    }
    if matches!(id, "local" | "anonymous") {
        return true;
    }
    let Some((kind, rest)) = id.split_once(':') else {
        return false;
    };
    matches!(kind, "user" | "token" | "oidc" | "proxy" | "cert")
        && !rest.is_empty()
        && rest.trim() == rest
}

impl Scratch {
    /// Whether this scratch mark carries format-7 fields (`sharedWith` or `reviewQueue`).
    pub fn uses_format_7(&self) -> bool {
        !self.shared_with.is_empty() || self.review_queue.is_some()
    }

    /// Whether `principal_id` is the branch's creator or an explicit handoff recipient.
    pub fn allows_participant(&self, principal_id: &str) -> bool {
        self.creator == principal_id || self.shared_with.iter().any(|p| p == principal_id)
    }

    /// Validate and canonicalize a scratch-branch handoff recipient list.
    pub fn validate_shared_with(raw: &[String]) -> std::result::Result<Vec<String>, String> {
        if raw.len() > MAX_HANDOFF_RECIPIENTS {
            return Err(format!(
                "at most {MAX_HANDOFF_RECIPIENTS} handoff recipients per scratch branch"
            ));
        }
        let mut out = Vec::with_capacity(raw.len());
        for entry in raw {
            let trimmed = entry.trim();
            if !is_valid_principal_id(trimmed) {
                return Err(format!(
                    "invalid principal id {entry:?}: expected user:<name>, token:<id>, oidc:<sub-or-email>, proxy:<name>, cert:<name>, anonymous, or local (1 to 200 non-control characters)"
                ));
            }
            out.push(trimmed.to_string());
        }
        out.sort();
        out.dedup();
        Ok(out)
    }
}

/// Options of [`Store::create_branch`](crate::store::Store::create_branch).
#[derive(Clone, Debug)]
pub struct BranchOptions {
    /// the branch to start from
    pub from: String,
    /// the commit of `from` to start at
    pub at: crate::history::At,
    pub protected: bool,
    pub note: Option<String>,
}

impl Default for BranchOptions {
    fn default() -> Self {
        BranchOptions {
            from: MAIN.to_string(),
            at: crate::history::At::Head,
            protected: false,
            note: None,
        }
    }
}

/// Options of [`Store::delete_branch_with`](crate::store::Store::delete_branch_with).
#[derive(Clone, Copy, Debug, Default)]
pub struct DeleteOptions {
    /// delete it also with commits its upstream does not have
    pub force: bool,
    /// delete it also when other branches were created from it: they take its upstream
    /// as theirs, and its storage stays while their history needs it
    pub reparent: bool,
    /// delete it also when source holds name it, releasing them first (see
    /// [`crate::holds`])
    pub release_holds: bool,
}

/// What counts as one value when both sides changed it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConflictScope {
    /// a graph, a subject and a predicate
    #[default]
    Cell,
    /// a graph and a subject
    Subject,
    /// never a conflict: the quad-level three-way result everywhere
    Quad,
}

impl ConflictScope {
    pub fn parse(s: &str) -> Option<ConflictScope> {
        match s {
            "cell" => Some(ConflictScope::Cell),
            "subject" => Some(ConflictScope::Subject),
            "quad" => Some(ConflictScope::Quad),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ConflictScope::Cell => "cell",
            ConflictScope::Subject => "subject",
            ConflictScope::Quad => "quad",
        }
    }
}

/// How a conflict is resolved.
#[derive(Clone, Debug, PartialEq)]
pub enum Take {
    /// keep the target's state of the group
    Ours,
    /// take the source's state of the group
    Theirs,
    /// put the group back as it was at the merge base
    Base,
    /// the quad-level result: both sides' changes
    Union,
    /// set the cell to these objects
    Objects(Vec<Term>),
}

impl Take {
    pub fn parse(s: &str) -> Option<Take> {
        match s {
            "ours" => Some(Take::Ours),
            "theirs" => Some(Take::Theirs),
            "base" => Some(Take::Base),
            "union" => Some(Take::Union),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Take::Ours => "ours",
            Take::Theirs => "theirs",
            Take::Base => "base",
            Take::Union => "union",
            Take::Objects(_) => "objects",
        }
    }
}

/// A choice for the conflicts of a graph, a subject or a cell.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolution {
    pub graph: GraphName,
    pub subject: Option<Term>,
    pub predicate: Option<NamedNode>,
    pub take: Take,
}

/// Options of [`Store::merge`](crate::store::Store::merge).
#[derive(Clone, Default)]
pub struct MergeOptions {
    /// refuse anything but a fast-forward
    pub ff_only: bool,
    /// Refuse with `not-fast-forward` unless the target holds exactly the merge base's
    /// quads, judged by stored quad identity, so that a relabelled blank node counts as
    /// a change. Unlike `ff_only` it accepts a target whose head is a later commit with
    /// no net change, such as the merge commit an earlier fast-forward recorded, and it
    /// applies to a merge with nothing new to take too, which then answers up to date
    /// only when the target is unchanged. It needs one real merge base, so several are
    /// refused unless `base` names one. The proof is computed against the two heads the
    /// merge read, and the commit then checks under the target's writer that its head
    /// is still that one, retrying a moved head. The quad counts of the two commits are
    /// compared first, so a target of another size is refused before any change is
    /// read. Otherwise the changes of both chains since the commit they share are read
    /// as stored keys, even for a merge with nothing new, which holds about the keys of
    /// the two chains' largest states, added together. Where the change log supplies an
    /// interval that the generations no longer hold, the read folds opposite changes to the same key
    /// during the scan. It cannot be combined with `squash` or `replay`.
    pub require_unchanged_target: bool,
    /// apply the source's changes as one commit that records no second parent, so the
    /// target does not descend from the source afterwards
    pub squash: bool,
    /// when the target holds the merge base's state, replay the source's commits one by
    /// one, each with its kind, message and author, instead of one merge commit
    pub replay: bool,
    pub scope: ConflictScope,
    /// the rule for every conflict no resolution covers (`None`: fail)
    pub on_conflict: Option<Take>,
    pub resolutions: Vec<Resolution>,
    /// predicates whose cells never conflict: both sides' changes are kept, as with the
    /// quad scope (added to the dataset's own list,
    /// [`Store::merge_exempt`](crate::store::Store::merge_exempt))
    pub exempt: Vec<NamedNode>,
    /// the source head the caller saw
    pub expect_source: Option<u64>,
    /// the target head the caller saw
    pub expect_target: Option<u64>,
    /// The target store UUID the caller saw, including the branch incarnation.
    pub expect_target_id: Option<uuid::Uuid>,
    /// The source store UUID the caller saw, including the branch incarnation.
    pub expect_source_id: Option<uuid::Uuid>,
    /// the merge base to use when there are several
    pub base: Option<CommitRef>,
    /// merge the inferred graph like any other graph
    pub include_inferences: bool,
    /// the commit's message and the write's options (guard, deadline, dry run)
    pub write: crate::guard::WriteOptions,
    /// Optional caller read view on the source branch (C33 handoff confidentiality).
    /// When set, every source change transferred or inspected during the merge or its
    /// preview/dry-run must be readable under this view, preventing a caller with
    /// narrower source grants and wider target grants from copying source-hidden data.
    pub source_graphs: Option<Arc<crate::access::GraphAccess>>,
    /// the most quads the two change sets may hold (0: no limit)
    pub max_quads: u64,
    /// the most conflict cells a report lists (0: 100)
    pub limit: usize,
    pub cancel: Option<Arc<AtomicBool>>,
    pub deadline: Option<Instant>,
    /// where the merge reports how far it got
    pub progress: crate::task::Progress,
    /// an administrator's override of a failing merge gate (spec C31). The caller
    /// authorizes it. The merge requires `expect_source`, `expect_target`,
    /// `expect_source_id` and `expect_target_id` with it, so the override applies to
    /// one incarnation of each branch at one head.
    pub gate_override: Option<crate::guard::GateOverride>,
    /// The caller's resource limits on the target's merge gate (spec C31).
    pub gate_limits: crate::guard::GateLimits,
    /// Only recover merge fields for a dry run that already judges the candidate.
    /// Never suppresses a gate on publication.
    pub preview_plan_only: bool,
    /// Suite pins reviewed on a protected branch. Refuse if they changed.
    pub reviewed_suites: Option<Vec<crate::store::RequiredSuite>>,
    /// Publish this approved proposal revision. Core verifies both identities,
    /// heads and suite pins and rechecks the live approval at publication.
    pub merge_request: Option<(uuid::Uuid, u64)>,
    /// Refuse with `forbidden` when the target requires gate suites, read under the
    /// target's writer before the candidate is built. A caller whose access is limited
    /// to some graphs sets it, since a gate judges the whole candidate and writes a
    /// record that caller cannot see.
    pub whole_access_required: bool,
    /// The approved change request a merge into a branch that requires one carries
    /// (spec U12, roadmap item 627). The caller authorizes it. The merge requires
    /// `expect_source`, `expect_source_id` and `expect_target_id` with it, so the
    /// approval applies to the reviewed source head of one incarnation of each branch,
    /// and refuses resolutions, a conflict rule, squashing and replaying, so nothing that
    /// was not reviewed on the source reaches the target.
    pub approval: Option<MergeApproval>,
}

/// The approval of a change request that lets a merge into a branch that requires one
/// through (see [`MergeOptions::approval`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeApproval {
    /// the change request's id
    pub request: String,
}

impl MergeOptions {
    /// These options under `ctl`: its cancel flag stops the merge at its next check,
    /// before the commit is published, its deadline ends it with a timeout, and its
    /// progress hears how far the merge got.
    pub fn with_control(mut self, ctl: &crate::task::Control) -> MergeOptions {
        self.cancel = Some(ctl.cancel.flag());
        self.deadline = ctl.deadline.or(self.deadline);
        self.progress = ctl.progress.clone();
        self
    }
}

/// The objects of one side of a conflicting group, in N-Triples.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ConflictCell {
    /// the graph (`None`: the default graph)
    pub graph: Option<String>,
    pub subject: String,
    /// `None` for a conflict of the subject scope
    #[serde(skip_serializing_if = "Option::is_none")]
    pub predicate: Option<String>,
    /// the group's quads at the base, in ours and in theirs: objects for a cell,
    /// `predicate object` pairs for a subject
    pub base: Vec<String>,
    pub ours: Vec<String>,
    pub theirs: Vec<String>,
}

/// Conflicts counted by graph.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GraphConflicts {
    pub graph: Option<String>,
    pub conflicts: u64,
}

/// The conflicts that stopped a merge.
#[derive(Clone, Debug, Serialize)]
pub struct ConflictReport {
    pub error: String,
    pub code: &'static str,
    pub source: NamedCommitRef,
    pub target: NamedCommitRef,
    pub base: Option<NamedCommitRef>,
    pub scope: ConflictScope,
    pub conflicts: u64,
    pub truncated: bool,
    pub graphs: Vec<GraphConflicts>,
    pub cells: Vec<ConflictCell>,
}

/// What a merge did, or would do.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeReport {
    pub merged: bool,
    pub up_to_date: bool,
    pub fast_forward: bool,
    /// a squash merge: one commit without a second parent
    pub squashed: bool,
    pub source: NamedCommitRef,
    pub target: NamedCommitRef,
    pub base: Option<NamedCommitRef>,
    pub inserted: u64,
    pub deleted: u64,
    /// conflicting groups found, and how many of them resolutions or the rule settled
    pub conflicts_found: u64,
    pub conflicts_resolved: u64,
    /// the merge commit
    #[serde(skip)]
    pub commit: Option<crate::commit::Receipt>,
    /// changes of the inferred graph left out
    pub inferences_excluded: Option<u64>,
    /// the conflicts that remain (previews only)
    #[serde(skip)]
    pub conflicts: Option<ConflictReport>,
    /// a replayed fast-forward: the source commits replayed, in order
    #[serde(skip)]
    pub replayed: Vec<ReplayedCommit>,
    /// the gate verdict, when the target has required suites (C31)
    #[serde(skip)]
    pub gate: Option<crate::guard::GateVerdict>,
}

/// One commit of a replayed fast-forward.
#[derive(Clone, Debug)]
pub struct ReplayedCommit {
    /// the source commit replayed
    pub from: NamedCommitRef,
    /// the commit it became on the target (`None` in a preview)
    pub receipt: Option<crate::commit::Receipt>,
}

impl MergeReport {
    /// A report of nothing done yet, merging `source` into `target` over `base`.
    pub fn new(
        source: NamedCommitRef,
        target: NamedCommitRef,
        base: Option<NamedCommitRef>,
    ) -> MergeReport {
        MergeReport {
            merged: false,
            up_to_date: false,
            fast_forward: false,
            squashed: false,
            source,
            target,
            base,
            inserted: 0,
            deleted: 0,
            conflicts_found: 0,
            conflicts_resolved: 0,
            commit: None,
            inferences_excluded: None,
            conflicts: None,
            replayed: Vec::new(),
            gate: None,
        }
    }
}

/// The outcome of [`Store::merge`](crate::store::Store::merge).
#[derive(Clone, Debug)]
pub enum MergeOutcome {
    /// the source's changes are already in the target: nothing was written
    UpToDate(MergeReport),
    Merged(MergeReport),
    /// conflicts remain: nothing was written
    Conflicts(Box<ConflictReport>),
}

/// The class of a branch error, which decides its HTTP status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchErrorKind {
    /// 400
    Invalid,
    /// 403
    Forbidden,
    /// 404
    NotFound,
    /// 409
    Conflict,
    /// 410
    Gone,
    /// 501
    Unsupported,
}

/// An error of the branch API, with its stable code.
#[derive(Clone, Debug)]
pub struct BranchError {
    pub kind: BranchErrorKind,
    /// `no-such-branch`, `branch-exists`, `branch-limit`, `unmerged`, `has-children`,
    /// `branch-protected`, `merge-conflict`, `not-fast-forward`, `head-moved`,
    /// `ambiguous-merge-base`, `merge-base-gone`, `invalid-branch`, `invalid-merge`,
    /// `branches-unsupported`, `inherited-commit`, `change-request-required` or
    /// `change-requests-required`
    pub code: &'static str,
    pub message: String,
    /// the conflicts of a `merge-conflict`
    pub conflicts: Option<Box<ConflictReport>>,
    /// the candidates of an `ambiguous-merge-base`
    pub candidates: Vec<NamedCommitRef>,
    /// the commit an `inherited-commit` read should be served from
    pub inherited: Option<CommitRef>,
}

impl BranchError {
    /// The error of `kind` with `code`.
    pub fn error(kind: BranchErrorKind, code: &'static str, message: impl Into<String>) -> Error {
        Error::Branch(Box::new(BranchError {
            kind,
            code,
            message: message.into(),
            conflicts: None,
            candidates: Vec::new(),
            inherited: None,
        }))
    }

    /// The HTTP status of the error.
    pub fn status(&self) -> u16 {
        match self.kind {
            BranchErrorKind::Invalid => 400,
            BranchErrorKind::Forbidden => 403,
            BranchErrorKind::NotFound => 404,
            BranchErrorKind::Conflict => 409,
            BranchErrorKind::Gone => 410,
            BranchErrorKind::Unsupported => 501,
        }
    }
}

impl std::fmt::Display for BranchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub(crate) fn no_such_branch(name: &str) -> Error {
    BranchError::error(
        BranchErrorKind::NotFound,
        "no-such-branch",
        format!("no such branch: {name}"),
    )
}

pub(crate) fn invalid_branch(msg: impl Into<String>) -> Error {
    BranchError::error(BranchErrorKind::Invalid, "invalid-branch", msg)
}

pub(crate) fn invalid_merge(msg: impl Into<String>) -> Error {
    BranchError::error(BranchErrorKind::Invalid, "invalid-merge", msg)
}

pub(crate) fn conflict(code: &'static str, msg: impl Into<String>) -> Error {
    BranchError::error(BranchErrorKind::Conflict, code, msg)
}

/// The refusal of a merge into a branch that takes merges only through approved change
/// requests, when the merge carries no approval.
pub(crate) fn change_request_required(name: &str) -> Error {
    BranchError::error(
        BranchErrorKind::Forbidden,
        "change-request-required",
        format!("branch {name} takes merges only through approved change requests"),
    )
}

pub(crate) fn protected(name: &str) -> Error {
    BranchError::error(
        BranchErrorKind::Forbidden,
        "branch-protected",
        format!("branch {name} is protected: it takes changes through merges only"),
    )
}

/// Check a branch name for creation or as the new name of a rename. Names under
/// [`GIT_TRACKING_PREFIX`] are reserved for the Git importer, which passes
/// `tracking = true`.
pub(crate) fn check_name(name: &str, tracking: bool) -> Result<()> {
    if is_git_tracking_name(name) != tracking {
        return Err(invalid_branch(if tracking {
            format!("{name:?} is not a git/<remote>/<ref> tracking branch name")
        } else {
            "branch names under git/ are reserved for Git tracking branches, which imports create"
                .to_string()
        }));
    }
    if name == MAIN {
        return Err(conflict(
            "branch-exists",
            "branch main exists in every dataset",
        ));
    }
    if !valid_name(name) {
        return Err(invalid_branch(format!(
            "invalid branch name {name:?}: letters, digits, '.', '_' and '-', 1 to 64, starting with a letter or digit, with at least one letter, and not 'head' (or a git/<remote>/<ref> tracking branch up to {MAX_GIT_TRACKING_BRANCH_BYTES} bytes)"
        )));
    }
    Ok(())
}

/// The commit that an [`Error::Branch`] with code `inherited-commit` names: a branch
/// store asked for a commit it shares with its upstream.
pub fn inherited_commit(e: &Error) -> Option<CommitRef> {
    match e {
        Error::Branch(b) if b.code == "inherited-commit" => b.inherited,
        _ => None,
    }
}

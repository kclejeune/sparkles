//! `import` and `sync` (spec C18 §8.10.6 and §10.2): compare the scanned files with the
//! sources on the server, register each changed file's text with `POST /{ds}/sources`,
//! and write the difference with `POST /{ds}/facts`.
//!
//! The server holds the record. A file's graph is also its source's IRI, and the
//! source's `spk:contentDigest` says what was imported: the digest of the file's bytes,
//! or of its redacted text when redaction changed it. A sync lists the principal's
//! import graphs with their digests in one query, and then per file:
//!
//! - a graph that does not exist yet gets the file's text as a rendition and every
//!   structural fact, with its quote and the span of that quote;
//! - a graph with another digest gets the new text with `reanchor`, which moves the
//!   prose facts an agent extracted to the new text, and is then diffed against the
//!   structural facts it holds now: single-valued predicates are replaced (the old value
//!   is superseded), new values of other predicates are added, and values the file no
//!   longer gives are retracted;
//! - a file whose graph is gone but whose bytes match a source that lost its file is a
//!   rename. Registration copies the approved prose facts with `reanchorSelection`. The
//!   new graph can link to its predecessor with `dcterms:replaces` before retirement. Neither the link nor the copy carries a value
//!   that the current redaction policy masks, so a policy that masks a file's name or
//!   directory leaves the old IRI and the facts that show it out of the new graph;
//! - a Codex instruction file whose key a new redaction policy moved takes over its old
//!   graph in the same way, and the old graph is retracted only once the new one is
//!   published and has copied the old one's facts, in this sync or a later one;
//! - a source under a fully scanned area without a file is deleted: every live fact of
//!   its graph is retracted and the source description stays, with
//!   `prov:invalidatedAtTime`.
//!
//! The import's own facts name the agent `sparkles-import/<harness>`, which the server's
//! `needsExtraction` rule leaves out. The diff reads back only the import's structural
//! predicates, so facts an agent extracted are left to the re-anchoring.
//!
//! The local cache lets a sync skip listing and reconciling the server's sources when
//! nothing changed. A file counts as
//! unchanged without a read only when its change-sensitive identity
//! ([`sparkles_memory_import::FileIdentity`]) matches the one recorded from the stable
//! read that gave its digest, and when the entry was recorded under the current
//! redaction policy. A file without such an identity is read and hashed. The cache
//! records a salted fingerprint of the redaction policy, on the cache and on each entry,
//! and a new policy revokes every reconciled area and every entry's shortcut, because
//! redaction decides a memory's key and so its graph. A policy with known values gets no
//! fingerprint, since a stored digest of the values would let anyone holding the cache
//! file test guesses of them, so a sync under such a policy takes no shortcut.

use super::conn::{CmdError, Conn, obj, val};
use crate::mcp::memory::ingest::{CopySelection, copy_fingerprint};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sparkles_memory_import::redact::Policy;
use sparkles_memory_import::vocab::{self, MEM, XSD_DATETIME};
use sparkles_memory_import::{Fact, FileIdentity, FileImport, FileKind, Obj, Scan};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

const RDF_REIFIES: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies";
const PROV: &str = "http://www.w3.org/ns/prov#";
const SPK: &str = "urn:x-sparkles:";
/// The agent of the import's own facts: `sparkles-import/<harness>`.
pub const IMPORT_AGENT: &str = "sparkles-import/";

/// The text as `register_source` stores it: line ends folded to `\n`, then NFC.
pub fn normalize(text: &str) -> String {
    sparkles::sparql::nfc(&text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// The digest the server records for a file's source: of the bytes, unless redaction
/// changed the text, then of the normalized text, since the bytes never leave the
/// machine.
pub fn source_digest(f: &FileImport) -> String {
    if f.redactions.is_empty() {
        f.digest.clone()
    } else {
        sparkles_memory_import::ids::digest(normalize(&f.text).as_bytes())
    }
}

/// The source description that `register_source` writes: the import leaves it out of
/// its facts and its diff.
fn register_owned(graph: &str, s: &str, p: &str, o: &Obj) -> bool {
    s == graph
        && (p == vocab::DCT_TITLE
            || p == vocab::DCT_FORMAT
            || p == vocab::SPK_CONTENT_DIGEST
            || (p == vocab::RDF_TYPE && *o == Obj::Iri(vocab::PROV_ENTITY.into())))
}

/// The code-point span of the first occurrence of `quote` in `text`.
fn find_span(text: &str, quote: &str) -> Option<(usize, usize)> {
    if quote.is_empty() {
        return None;
    }
    let at = text.find(quote)?;
    let start = text[..at].chars().count();
    Some((start, start + quote.chars().count()))
}

/// The registered text of one file and its rendition, which the facts' spans cite.
pub struct Spans {
    text: String,
    rendition: Option<String>,
}

impl Spans {
    /// The fact's quote as the rendition holds it, and its span when found.
    fn cite(&self, quote: &str) -> (String, Option<Value>) {
        let q = normalize(quote);
        let span = self.rendition.as_ref().and_then(|r| {
            find_span(&self.text, &q).map(|(a, e)| json!({ "rendition": r, "start": a, "end": e }))
        });
        (q, span)
    }
}
/// What `assert_facts` takes in one call.
const MAX_PER_CALL: usize = 400;

/// The local state of one server and dataset: each file's last imported digest and
/// modification time.
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cache {
    #[serde(default)]
    version: u64,
    #[serde(default)]
    pub files: BTreeMap<String, CacheEntry>,
    /// Only a complete server reconciliation can certify absence: the areas a sync
    /// listed in full and reconciled, and the graphs it listed and reconciled in an area
    /// it listed in part ([`Scan::reconciled_keys`]).
    #[serde(default)]
    reconciled_areas: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync: Option<String>,
    /// The redaction policy the reconciled areas were reconciled under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy: Option<PolicyStamp>,
}

/// A salted fingerprint of a redaction policy ([`Policy::fingerprint`]), without one
/// for a policy with known values.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PolicyStamp {
    salt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fingerprint: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheEntry {
    pub digest: String,
    pub body_digest: String,
    pub graph: String,
    pub mtime: i128,
    pub len: u64,
    /// The file's identity from the stable read that gave `digest`. A file without one
    /// is read again on the next sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    /// The fingerprint of the redaction policy the entry was recorded under. An entry
    /// without one, or with another than the current policy's, is read again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
}

/// [`FileIdentity`] as the cache stores it.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    dev: u64,
    ino: u64,
    len: u64,
    mtime_ns: i128,
    ctime_ns: i128,
}

impl From<FileIdentity> for Identity {
    fn from(i: FileIdentity) -> Identity {
        Identity {
            dev: i.dev,
            ino: i.ino,
            len: i.len,
            mtime_ns: i.mtime_ns,
            ctime_ns: i.ctime_ns,
        }
    }
}

/// The state directory: `$XDG_STATE_HOME/sparkles/memory`, else
/// `~/.local/state/sparkles/memory`.
pub fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join(".local/state")
        });
    base.join("sparkles").join("memory")
}

/// The cache, lock and queued rerun share one branch-specific identity.
pub fn state_key(label: &str, dataset: &str, principal: &str, branch: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(format!("{label}\0{dataset}\0{principal}"));
    // Preserve the existing main cache and coordinate with older main syncs.
    if branch != sparkles::branch::MAIN {
        hash.update([0]);
        hash.update(branch);
    }
    let h = hash.finalize();
    h.iter().take(12).map(|b| format!("{b:02x}")).collect()
}

impl Cache {
    /// Revoke any completed listing that overlaps a refusal, even when this run
    /// scans only one file or the connection fails before reconciliation finishes.
    pub fn invalidate_incomplete(&mut self, scan: &Scan) -> bool {
        let previous = self.reconciled_areas.len();
        self.reconciled_areas.retain(|area| !incomplete(scan, area));
        self.reconciled_areas.len() != previous
    }

    /// Record the redaction policy of this run. A policy other than the one the cache
    /// recorded revokes every reconciled area, so no shortcut trusts a key or graph that
    /// the old policy derived until a sync reconciles the area again, and the entries
    /// recorded under the old policy no longer vouch for their files
    /// ([`Self::vouches`]). A policy with known values records no fingerprint
    /// ([`Policy::has_known_values`]), so it always counts as changed. Returns whether
    /// the policy changed.
    pub fn apply_policy(&mut self, policy: &Policy) -> bool {
        let salt = self
            .policy
            .as_ref()
            .map(|p| p.salt.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        let stamp = PolicyStamp {
            fingerprint: (!policy.has_known_values()).then(|| policy.fingerprint(salt.as_bytes())),
            salt,
        };
        let same = stamp.fingerprint.is_some() && self.policy.as_ref() == Some(&stamp);
        self.policy = Some(stamp);
        if same {
            return false;
        }
        self.reconciled_areas.clear();
        true
    }

    /// The fingerprint of the policy of this run, when it has one.
    fn fingerprint(&self) -> Option<&String> {
        self.policy.as_ref()?.fingerprint.as_ref()
    }

    /// The cache's record of a file under the current policy, with the identity of the
    /// read that gave its digest.
    pub fn record(
        &self,
        digest: String,
        body_digest: String,
        graph: String,
        identity: Option<FileIdentity>,
    ) -> CacheEntry {
        let (mtime, len) = identity.map_or((0, 0), |i| (i.mtime_ns, i.len));
        CacheEntry {
            digest,
            body_digest,
            graph,
            mtime,
            len,
            identity: identity.map(Identity::from),
            // an entry without an identity vouches for nothing, and needs no stamp
            policy: identity.and(self.fingerprint().cloned()),
        }
    }

    /// The entry of `path` when it vouches for the file without a read: it was recorded
    /// under the current redaction policy, from a stable read whose identity the file
    /// still has.
    pub fn vouches(&self, path: &Path) -> Option<&CacheEntry> {
        let current = self.fingerprint()?;
        let e = self.files.get(&path.display().to_string())?;
        let recorded = e.identity?;
        (e.policy.as_ref() == Some(current)
            && Some(recorded) == FileIdentity::of_path(path).map(Identity::from))
        .then_some(e)
    }

    /// Version 2 added file identities and the policy fingerprint. Version 3 leaves the
    /// fingerprint out under a policy with known values and reconciles the Codex
    /// instruction files graph by graph. An older cache loads without trusting any
    /// shortcut it recorded: its reconciliations are dropped and its entries vouch for
    /// no file, so its files are read again and its areas reconciled again. A newer
    /// version is refused.
    pub fn load(path: &Path) -> Result<Cache, CmdError> {
        const VERSION: u64 = 3;
        let value = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .unwrap_or(Value::Null);
        if let Some(version) = value.get("version")
            && !matches!(version.as_u64(), Some(1..=VERSION))
        {
            return Err(CmdError::error(
                "unsupported-cache-version",
                format!(
                    "unsupported memory cache version {version} in {}",
                    path.display()
                ),
            ));
        }
        // Legacy caches have no version or evidence of a complete listing.
        let mut cache: Cache = serde_json::from_value(value).unwrap_or_default();
        if cache.version < VERSION {
            cache.reconciled_areas.clear();
            for e in cache.files.values_mut() {
                e.policy = None;
            }
        }
        cache.version = VERSION;
        Ok(cache)
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap_or_default())?;
        std::fs::rename(tmp, path)
    }
}

/// A file's modification time in nanoseconds, and its length.
pub fn stamp(p: &Path) -> Option<(i128, u64)> {
    let m = std::fs::metadata(p).ok()?;
    let t = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos() as i128;
    Some((t, m.len()))
}

/// One source on the server.
#[derive(Clone, Debug)]
pub struct Listed {
    pub digest: String,
    pub file_path: Option<String>,
    pub deleted: bool,
    /// the current rendition; none for a source that an import before renditions wrote
    pub rendition: Option<String>,
}

/// The import graphs under `prefix` with their digests, and the head they were read at.
pub fn list_sources(
    conn: &Conn,
    prefix: &str,
    branch: Option<&str>,
) -> Result<(BTreeMap<String, Listed>, Option<u64>), CmdError> {
    let q = format!(
        "SELECT ?g ?d ?fp ?inv ?rend WHERE {{ GRAPH ?g {{ ?g <{}> ?d \
         OPTIONAL {{ ?g <{MEM}filePath> ?fp }} OPTIONAL {{ ?g <{PROV}invalidatedAtTime> ?inv }} \
         OPTIONAL {{ ?g <{SPK}rendition> ?rend }} }} \
         FILTER(STRSTARTS(STR(?g), {})) }}",
        vocab::SPK_CONTENT_DIGEST,
        sparkles_memory_import::quoted(prefix)
    );
    let sel = conn.select_branch(&q, branch)?;
    let mut out = BTreeMap::new();
    for row in &sel.rows {
        let (Some(g), Some(d)) = (val(row, "g"), val(row, "d")) else {
            continue;
        };
        out.insert(
            g,
            Listed {
                digest: d,
                file_path: val(row, "fp"),
                deleted: val(row, "inv").is_some(),
                rendition: val(row, "rend"),
            },
        );
    }
    Ok((out, sel.head))
}

/// The structural facts a graph holds now: no reifier, activity, agent, rendition or
/// chunk, and not the source description that `register_source` owns.
pub(super) fn current_facts(
    conn: &Conn,
    graph: &str,
    branch: Option<&str>,
) -> Result<BTreeSet<(String, String, Obj)>, CmdError> {
    let q = format!(
        "SELECT ?s ?p ?o WHERE {{ GRAPH <{graph}> {{ ?s ?p ?o }} \
         FILTER NOT EXISTS {{ GRAPH <{graph}> {{ ?s <{RDF_REIFIES}> ?x }} }} \
         FILTER NOT EXISTS {{ GRAPH <{graph}> {{ ?s a ?k VALUES ?k {{ <{PROV}Activity> <{PROV}SoftwareAgent> <{SPK}TextRendition> <{SPK}Chunk> }} }} }} }}"
    );
    let sel = conn.select_branch(&q, branch)?;
    let mut out = BTreeSet::new();
    for row in &sel.rows {
        let (Some(s), Some(p), Some(o)) = (val(row, "s"), val(row, "p"), obj(row, "o")) else {
            continue;
        };
        if row["s"]["type"] != "uri" || !vocab::structural(&p) || register_owned(graph, &s, &p, &o)
        {
            continue;
        }
        out.insert((s, p, o));
    }
    Ok(out)
}

/// What one sync did to one file.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileReport {
    pub path: String,
    pub graph: String,
    pub harness: String,
    pub kind: String,
    /// `new`, `edited`, `renamed`, `deleted`, `unchanged`, `skipped` or `failed`
    pub status: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub added: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub replaced: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub retracted: usize,
    /// prose facts whose citations moved to the new text
    #[serde(skip_serializing_if = "is_zero")]
    pub reanchored: usize,
    /// prose facts copied from the old graph of a rename
    #[serde(skip_serializing_if = "is_zero")]
    pub copied: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub redactions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renamed_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<u64>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl FileReport {
    /// One line for people, such as `staging-db.md: edited, 1 fact replaced, 1 added`.
    pub fn line(&self) -> String {
        let mut parts = vec![self.status.clone()];
        let n = |k: usize, what: &str| format!("{k} fact{} {what}", if k == 1 { "" } else { "s" });
        if self.added > 0 {
            parts.push(n(self.added, "added"));
        }
        if self.replaced > 0 {
            parts.push(n(self.replaced, "replaced"));
        }
        if self.retracted > 0 {
            parts.push(n(self.retracted, "retracted"));
        }
        if self.reanchored > 0 {
            parts.push(n(self.reanchored, "re-anchored"));
        }
        if self.copied > 0 {
            parts.push(n(self.copied, "copied"));
        }
        if !self.redactions.is_empty() {
            parts.push(format!("{} redacted", self.redactions.len()));
        }
        if let Some(r) = &self.renamed_from {
            parts.push(format!("from {r}"));
        }
        if let Some(r) = &self.reason {
            parts.push(r.clone());
        }
        if let Some(e) = &self.error {
            parts.push(e["error"].as_str().unwrap_or("failed").to_string());
        }
        format!("{}: {}", self.path, parts.join(", "))
    }
}

/// The options of one sync.
pub struct SyncOpts {
    pub branch: Option<String>,
    pub dry_run: bool,
    /// only this file (a hook's)
    pub only: Option<PathBuf>,
    /// deletions only under `…/instructions/`
    pub instructions_only: bool,
    /// the principal's prefix: `<base><principal>/`
    pub prefix: String,
}

pub(super) struct Change {
    pub adds: Vec<Value>,
    pub replaced: usize,
    pub retracts: Vec<Value>,
}

fn fact_json(f: &Fact, mode: Option<&str>, spans: Option<&Spans>) -> Value {
    let mut j = json!({ "s": format!("<{}>", f.s), "p": format!("<{}>", f.p), "o": f.o.sparql() });
    if let Some(m) = mode {
        j["mode"] = m.into();
    }
    if let Some(q) = &f.quote
        && !q.trim().is_empty()
    {
        match spans {
            Some(sp) => {
                let (q, span) = sp.cite(q);
                j["quote"] = q.into();
                if let Some(s) = span {
                    j["span"] = s;
                }
            }
            None => j["quote"] = q.clone().into(),
        }
    }
    j
}

fn retract_json(s: &str, p: &str, o: &Obj, graph: &str) -> Value {
    json!({ "s": format!("<{s}>"), "p": format!("<{p}>"), "o": o.sparql(), "graph": graph })
}

/// The changes that turn `current` into the file's facts. With `all`, facts the graph
/// already holds are sent again, so that a source registered for the first time gains
/// their spans.
pub(super) fn diff<'a>(
    graph: &str,
    facts: impl Iterator<Item = &'a Fact>,
    current: &BTreeSet<(String, String, Obj)>,
    all: bool,
    spans: Option<&Spans>,
) -> Change {
    let mut wanted: BTreeMap<(String, String, Obj), &Fact> = BTreeMap::new();
    for f in facts {
        if register_owned(graph, &f.s, &f.p, &f.o) {
            continue;
        }
        wanted
            .entry((f.s.clone(), f.p.clone(), f.o.clone()))
            .or_insert(f);
    }
    let mut adds = Vec::new();
    let mut replaced = 0;
    let mut replaced_sp: BTreeSet<(String, String)> = BTreeSet::new();
    for (k, f) in &wanted {
        if current.contains(k) {
            if all {
                adds.push(fact_json(f, None, spans));
            }
            continue;
        }
        let single =
            vocab::single_valued(&f.p) && current.iter().any(|(s, p, _)| s == &f.s && p == &f.p);
        if single {
            replaced += 1;
            replaced_sp.insert((f.s.clone(), f.p.clone()));
            adds.push(fact_json(f, Some("replace"), spans));
        } else {
            adds.push(fact_json(f, None, spans));
        }
    }
    let mut retracts = Vec::new();
    for k in current {
        // a rename's link to the old source and a copy's link to its original are the
        // sync's own, not the file's
        if wanted.contains_key(k)
            || replaced_sp.contains(&(k.0.clone(), k.1.clone()))
            || k.1 == vocab::DCT_REPLACES
            || k.1 == vocab::mem("copyOf")
        {
            continue;
        }
        retracts.push(retract_json(&k.0, &k.1, &k.2, graph));
    }
    Change {
        adds,
        replaced,
        retracts,
    }
}

/// The predicates of a deleted source's description, which stay.
fn kept_on_delete(p: &str) -> bool {
    [
        vocab::RDF_TYPE,
        vocab::DCT_TITLE,
        vocab::DCT_FORMAT,
        vocab::SPK_CONTENT_DIGEST,
        vocab::DCT_MODIFIED,
    ]
    .contains(&p)
        || p.strip_prefix(MEM)
            .is_some_and(|l| matches!(l, "harness" | "filePath" | "redactions" | "project"))
}

fn idem_key(graph: &str, old: &str, new: &str, head: Option<u64>, part: usize) -> String {
    let h = Sha256::digest(format!("{graph}\0{old}\0{new}\0{head:?}\0{part}").as_bytes());
    let hex: String = h.iter().take(24).map(|b| format!("{b:02x}")).collect();
    format!("import:{hex}")
}

/// Send the changes of one graph in calls of at most [`MAX_PER_CALL`] items. Returns the
/// last commit.
#[allow(clippy::too_many_arguments)]
pub(super) fn write(
    conn: &Conn,
    graph: &str,
    adds: Vec<Value>,
    retracts: Vec<Value>,
    message: &str,
    keys: (&str, &str, Option<u64>),
    harness: &str,
    opts: &SyncOpts,
) -> Result<Option<u64>, CmdError> {
    let mut commit = None;
    let mut part = 0;
    let mut adds = adds.into_iter().peekable();
    let mut retracts = retracts.into_iter().peekable();
    while adds.peek().is_some() || retracts.peek().is_some() || part == 0 {
        let a: Vec<Value> = adds.by_ref().take(MAX_PER_CALL).collect();
        let r: Vec<Value> = if a.is_empty() {
            retracts.by_ref().take(MAX_PER_CALL).collect()
        } else {
            Vec::new()
        };
        if a.is_empty() && r.is_empty() {
            break;
        }
        let mut args = json!({
            "graph": graph,
            "source": { "iri": graph },
            "facts": a,
            "message": message,
            "idempotencyKey": idem_key(graph, keys.0, keys.1, keys.2, part),
            "allowUnknownIris": true,
            "agent": { "name": format!("{IMPORT_AGENT}{harness}") },
        });
        if !r.is_empty() {
            args["retract"] = r.into();
        }
        if opts.dry_run {
            args["dryRun"] = true.into();
        }
        if let Some(b) = &opts.branch {
            args["branch"] = b.clone().into();
        }
        let out = conn.tool("facts", &args)?;
        if let Some(c) = out["commit"].as_u64() {
            commit = Some(c);
        }
        part += 1;
    }
    Ok(commit)
}

/// Register a file's text as its source's rendition with `POST /{ds}/sources`: with
/// `reanchor` for an edit, with `from` for a rename. The bytes go along when they differ
/// from the text and redaction left the file alone, so an export can write them back.
#[allow(clippy::too_many_arguments)]
fn register(
    conn: &Conn,
    f: &FileImport,
    text: &str,
    reanchor: bool,
    from: Option<&CopySelection>,
    message: &str,
    opts: &SyncOpts,
) -> Result<Value, CmdError> {
    let original = (f.redactions.is_empty() && f.text != text).then_some(f.text.as_str());
    register_text(
        conn,
        RegisterText {
            graph: &f.graph,
            iri: &f.graph,
            title: &f.title,
            format: "text/markdown",
            text,
            original,
        },
        reanchor,
        from,
        message,
        opts,
    )
}

/// One text for `POST /{ds}/sources`.
pub(super) struct RegisterText<'a> {
    pub graph: &'a str,
    pub iri: &'a str,
    pub title: &'a str,
    pub format: &'a str,
    pub text: &'a str,
    /// the file's bytes, when they differ from the text
    pub original: Option<&'a str>,
}

pub(super) fn register_text(
    conn: &Conn,
    t: RegisterText,
    reanchor: bool,
    from: Option<&CopySelection>,
    message: &str,
    opts: &SyncOpts,
) -> Result<Value, CmdError> {
    let mut args = json!({
        "graph": t.graph,
        "iri": t.iri,
        "title": t.title,
        "format": t.format,
        "text": t.text,
        "message": message,
    });
    if let Some(o) = t.original {
        use base64::Engine;
        args["original"] = base64::engine::general_purpose::STANDARD
            .encode(o.as_bytes())
            .into();
    }
    if reanchor {
        args["reanchor"] = true.into();
    }
    if let Some(o) = from {
        args["reanchorSelection"] = json!(o);
    }
    if opts.dry_run {
        args["dryRun"] = true.into();
    }
    if let Some(b) = &opts.branch {
        args["branch"] = b.clone().into();
    }
    conn.tool("sources", &args)
}

/// The rendition IRI of `register_source`'s answer.
fn rendition_of(out: &Value) -> Option<String> {
    out["rendition"]
        .as_str()
        .map(|r| r.trim_start_matches('<').trim_end_matches('>').to_string())
}

pub(super) fn count(out: &Value, k: &str) -> usize {
    out[k].as_u64().unwrap_or(0) as usize
}

/// Every live fact of a graph, for a deletion: the asserted triples of its live reifiers
/// and its structural facts.
fn live_facts(
    conn: &Conn,
    graph: &str,
    branch: Option<&str>,
) -> Result<BTreeSet<(String, String, Obj)>, CmdError> {
    let mut out = current_facts(conn, graph, branch)?;
    let q = format!(
        "SELECT DISTINCT ?s ?p ?o WHERE {{ GRAPH <{graph}> {{ ?r <{RDF_REIFIES}> ?t \
         FILTER NOT EXISTS {{ ?r <{PROV}wasInvalidatedBy> ?z }} \
         BIND(SUBJECT(?t) AS ?s) BIND(PREDICATE(?t) AS ?p) BIND(OBJECT(?t) AS ?o) ?s ?p ?o }} }}"
    );
    for row in &conn.select_branch(&q, branch)?.rows {
        let (Some(s), Some(p), Some(o)) = (val(row, "s"), val(row, "p"), obj(row, "o")) else {
            continue;
        };
        if row["s"]["type"] != "uri" || register_owned(graph, &s, &p, &o) {
            continue;
        }
        out.insert((s, p, o));
    }
    Ok(out)
}

pub(super) fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn incomplete(scan: &Scan, area: &str) -> bool {
    scan.incomplete_areas
        .iter()
        .any(|a| a.starts_with(area) || area.starts_with(a))
}

/// The files `cache` recorded for each graph, indexed on first use. Only a source in an
/// area listed in part that neither its stored path nor its key places needs the index,
/// so a sync without such a source never builds it.
struct CachedFiles<'a> {
    cache: &'a Cache,
    index: std::cell::OnceCell<HashMap<&'a str, Vec<&'a Path>>>,
}

impl<'a> CachedFiles<'a> {
    fn new(cache: &'a Cache) -> CachedFiles<'a> {
        CachedFiles {
            cache,
            index: std::cell::OnceCell::new(),
        }
    }

    /// The candidate file of `scan` that the cache recorded for `graph`, for a source
    /// without a usable stored path ([`Scan::listed_file`]).
    fn listed_file<'s>(
        &self,
        scan: &'s Scan,
        graph: &str,
        stored: Option<&str>,
    ) -> Option<&'s Path> {
        // a usable stored path decides alone, and only an area listed in part has
        // candidate files
        if stored.is_some_and(|p| !p.contains("[redacted:")) || !scan.in_partial_area(graph) {
            return None;
        }
        let index = self.index.get_or_init(|| {
            let mut index: HashMap<&str, Vec<&Path>> = HashMap::new();
            for (p, e) in &self.cache.files {
                index
                    .entry(e.graph.as_str())
                    .or_default()
                    .push(Path::new(p));
            }
            index
        });
        index
            .get(graph)?
            .iter()
            .find_map(|f| scan.listed_file(graph, stored, Some(f)))
    }
}

/// The sources that lost their file: in a place the scan listed ([`Scan::lists_source`],
/// by graph, by the stored path or, for a source without a usable stored path, by its
/// hashed key or the file the cache recorded for the graph), not in an incomplete
/// area, and absent from the scan. A transcript stays when the harness deletes its
/// file.
fn gone_sources(
    scan: &Scan,
    listed: &BTreeMap<String, Listed>,
    instructions_only: bool,
    cached: &CachedFiles,
) -> BTreeSet<String> {
    let scanned: HashSet<&str> = scan.files.iter().map(|f| f.graph.as_str()).collect();
    let mut gone = BTreeSet::new();
    for (g, l) in listed {
        if l.deleted || scanned.contains(g.as_str()) || g.contains("/sessions/") {
            continue;
        }
        let stored = l.file_path.as_deref();
        let in_place =
            scan.lists_source(g, stored, None) || cached.listed_file(scan, g, stored).is_some();
        if !in_place || (instructions_only && !g.contains("/instructions/")) {
            continue;
        }
        // A refusal or an unreadable directory can obscure a source's old key, leave
        // imports undiscovered or hide a file that is still there.
        if scan.incomplete_areas.iter().any(|area| g.starts_with(area)) {
            continue;
        }
        gone.insert(g.clone());
    }
    gone
}

/// The sources of `gone` that a scanned file still holds under another graph of the
/// same area listed in part, because a new redaction policy moved the file's key: each
/// old graph with the file's new graph. The source's stored path names the file
/// ([`Scan::listed_file`]), or its hashed key or the file the cache recorded for the
/// graph when the source has no usable stored path. The new graph must lie in the old
/// graph's own area, since another adapter, such as the generic one given the same
/// `AGENTS.md` with `--path`, imports the file into another area. A sync copies the
/// old graph's extracted facts to the new one and retracts the old graph only once the
/// new one is published and the copy is made.
fn rekeyed_sources(
    scan: &Scan,
    listed: &BTreeMap<String, Listed>,
    gone: &BTreeSet<String>,
    cached: &CachedFiles,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for g in gone {
        let stored = listed[g].file_path.as_deref();
        let file = scan
            .listed_file(g, stored, None)
            .or_else(|| cached.listed_file(scan, g, stored));
        let Some(file) = file else {
            continue;
        };
        let same_area = |graph: &str| {
            (scan.partial_areas.keys())
                .any(|a| g.starts_with(a.as_str()) && graph.starts_with(a.as_str()))
        };
        if let Some(f) =
            (scan.files.iter()).find(|f| f.path == file && &f.graph != g && same_area(&f.graph))
        {
            out.insert(g.clone(), f.graph.clone());
        }
    }
    out
}

/// Whether `policy` masks something in `text`.
fn exposes(policy: &Policy, text: &str) -> bool {
    policy.first_match(text).is_some()
}

/// `text` with its percent escapes decoded, as an IRI's segments encode a key's text.
fn percent_decoded(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (
                b.get(i + 1).copied().and_then(hex),
                b.get(i + 2).copied().and_then(hex),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether the IRI of a graph shows a value `policy` masks: in its text, with its
/// percent escapes decoded, or with the dots of a path key read as the slashes of the
/// path it stands for.
fn iri_exposes(policy: &Policy, iri: &str) -> bool {
    let decoded = percent_decoded(iri);
    exposes(policy, iri) || exposes(policy, &decoded) || exposes(policy, &decoded.replace('.', "/"))
}

/// A graph reference can disclose its original file even when the graph key
/// itself is opaque or uses a different spelling of the path.
fn source_exposes(policy: &Policy, graph: &str, stored_path: Option<&str>) -> bool {
    iri_exposes(policy, graph) || stored_path.is_some_and(|p| exposes(policy, p))
}

/// Inspect every component of a SPARQL results term, including literal metadata
/// and nested triple terms. Unknown term forms cannot authorize a copy.
fn term_exposes(policy: &Policy, term: &Value) -> bool {
    let value = &term["value"];
    match term["type"].as_str() {
        Some("triple") => ["subject", "predicate", "object"]
            .iter()
            .any(|key| term_exposes(policy, &value[key])),
        Some("uri") => value.as_str().is_none_or(|v| iri_exposes(policy, v)),
        Some("bnode") => value.as_str().is_none_or(|v| exposes(policy, v)),
        Some("literal" | "typed-literal") => {
            let Ok(oxrdf::Term::Literal(lit)) =
                sparkles::overview::rdf_term_from_json(term, "fact")
            else {
                return true;
            };
            exposes(policy, lit.value())
                || exposes(policy, &percent_decoded(lit.value()))
                || exposes(policy, &lit.to_string())
                || iri_exposes(policy, lit.datatype().as_str())
                || lit.language().is_some_and(|tag| exposes(policy, tag))
                || term["its:dir"]
                    .as_str()
                    .is_some_and(|dir| exposes(policy, dir))
        }
        _ => true,
    }
}

/// A decision for each cited fact, keyed by its complete contents. The server
/// checks its actual copy candidates against these decisions before publishing.
fn copy_selection(
    conn: &Conn,
    old: &str,
    policy: &Policy,
    branch: Option<&str>,
) -> Result<CopySelection, CmdError> {
    let graph_digest = sparkles_memory_import::ids::digest(old.as_bytes());
    let q = format!(
        "SELECT ?r ?s ?p ?o ?quote WHERE {{ GRAPH ?g {{ \
         ?g <{SPK}rendition> ?rend . \
         ?r <{RDF_REIFIES}> ?t ; <{PROV}wasDerivedFrom> ?span ; <{SPK}quote> ?quote . \
         FILTER(isIRI(?r) && isIRI(?span) && STRSTARTS(STR(?span), CONCAT(STR(?rend), \"#char=\"))) \
         FILTER NOT EXISTS {{ ?x <{RDF_REIFIES}> ?t ; <{PROV}wasGeneratedBy> ?act . \
         ?act <{PROV}wasAssociatedWith> ?agent . ?agent <http://www.w3.org/2000/01/rdf-schema#label> ?name \
         FILTER(STRSTARTS(STR(?name), \"{IMPORT_AGENT}\")) }} \
         FILTER NOT EXISTS {{ ?r <{PROV}wasInvalidatedBy> ?z }} \
         BIND(SUBJECT(?t) AS ?s) BIND(PREDICATE(?t) AS ?p) BIND(OBJECT(?t) AS ?o) }} \
         FILTER(CONCAT(\"sha256:\", SHA256(STR(?g))) = \"{graph_digest}\") }}"
    );
    let mut selection = CopySelection {
        graph_digest,
        ..Default::default()
    };
    for row in conn.select_branch(&q, branch)?.rows {
        let Some(quote) = row["quote"]["value"].as_str() else {
            continue;
        };
        let key = copy_fingerprint(&row["r"], &row["s"], &row["p"], &row["o"], quote);
        if ["r", "s", "p", "o", "quote"]
            .iter()
            .any(|key| term_exposes(policy, &row[key]))
        {
            selection.excluded.insert(key);
        } else {
            selection.approved.insert(key);
        }
    }
    Ok(selection)
}

fn replaces_json(graph: &str, old: &str) -> Value {
    json!({ "s": format!("<{graph}>"), "p": format!("<{}>", vocab::DCT_REPLACES), "o": format!("<{old}>") })
}

/// The stored path of the replaced source `old` for a report, else its graph.
fn former_path(listed: &BTreeMap<String, Listed>, old: &str) -> Option<String> {
    (listed.get(old).and_then(|l| l.file_path.clone())).or_else(|| Some(old.to_owned()))
}

/// Keep the cache entry of `path` while it names the file's old graph `old`, which is
/// still live, so that it places that graph for the next sync, but let it vouch for the
/// file no more. Any other entry of the path is dropped, as after a failed sync.
fn unvouch(cache: &mut Cache, path: &str, old: &str) {
    match cache.files.get_mut(path) {
        Some(e) if e.graph == old => {
            e.identity = None;
            e.policy = None;
        }
        _ => {
            cache.files.remove(path);
        }
    }
}

/// Run one sync under the redaction policy `policy` that gave `scan`. Returns a report
/// per file, in path order.
pub fn sync(
    conn: &Conn,
    scan: &Scan,
    cache: &mut Cache,
    opts: &SyncOpts,
    policy: &Policy,
) -> Result<Vec<FileReport>, CmdError> {
    let (listed, head) = list_sources(conn, &opts.prefix, opts.branch.as_deref())?;
    let mut reports = Vec::new();
    let only = opts
        .only
        .as_ref()
        .map(|p| sparkles_memory_import::project::absolute(p));
    // the sources that lost their file, and the old graphs that a scanned file still
    // holds under a new key
    let (gone, rekeyed) = {
        let cached = CachedFiles::new(cache);
        let gone = if only.is_none() {
            gone_sources(scan, &listed, opts.instructions_only, &cached)
        } else {
            BTreeSet::new()
        };
        let rekeyed = rekeyed_sources(scan, &listed, &gone, &cached);
        (gone, rekeyed)
    };
    let mut rekeyed_to: HashMap<&str, &str> = HashMap::new();
    for (old, new) in &rekeyed {
        rekeyed_to.entry(new.as_str()).or_insert(old.as_str());
    }
    // the digests of the sources that lost their file, for renames
    let mut by_digest: HashMap<&str, &str> = HashMap::new();
    for g in gone.iter().filter(|g| !rekeyed.contains_key(*g)) {
        by_digest.insert(listed[g].digest.as_str(), g.as_str());
    }
    let mut by_body: HashMap<String, String> = HashMap::new();
    for (path, e) in &cache.files {
        if gone.contains(&e.graph) && !rekeyed.contains_key(&e.graph) && !Path::new(path).exists() {
            by_body.insert(e.body_digest.clone(), e.graph.clone());
        }
    }
    let mut selected: BTreeSet<String> = BTreeSet::new();
    let mut migrated: HashSet<String> = HashSet::new();
    let mut pending: HashMap<String, (String, CacheEntry)> = HashMap::new();
    for s in scan.skipped.iter().filter(|_| only.is_none()) {
        reports.push(FileReport {
            path: s.path.display().to_string(),
            status: "skipped".into(),
            reason: Some(s.reason.clone()),
            ..Default::default()
        });
    }
    let mut files: Vec<&FileImport> = scan.files.iter().collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    for f in files {
        if let Some(o) = &only
            && &f.path != o
        {
            continue;
        }
        let path_key = f.path.display().to_string();
        let mut rep = FileReport {
            path: path_key.clone(),
            graph: f.graph.clone(),
            harness: f.harness.segment().into(),
            kind: f.kind.name().into(),
            redactions: f.redactions.clone(),
            ..Default::default()
        };
        let server = listed.get(&f.graph);
        // Frontmatter names can collide. In an incomplete area, a stored path
        // identifies this file only if neither a refusal nor an unvisited import can share it.
        if let Some(l) = server
            && !l.deleted
            && scan.incomplete_areas.iter().any(|a| f.graph.starts_with(a))
            && (l.file_path.as_deref() != Some(f.rel_path.as_str())
                || f.rel_path.contains("[redacted:")
                || scan.has_refused_path(&f.graph, &f.rel_path)
                || scan.hidden_path_collision(&f.graph, &f.rel_path))
        {
            rep.status = "skipped".into();
            rep.reason = Some("uncertain-source-owner".into());
            reports.push(rep);
            continue;
        }
        let expected = source_digest(f);
        let unchanged = server.is_some_and(|l| {
            !l.deleted
                && l.rendition.is_some()
                && l.digest == expected
                && l.file_path.as_deref() == Some(f.rel_path.as_str())
        });
        // the file's own graph under an earlier policy, which is still live
        let rekeyed_from = rekeyed_to.get(f.graph.as_str()).copied();
        // Reserve a rename before any fallible preflight or write. A partially
        // registered target has no stored path until its structural write succeeds.
        let predecessor = rekeyed_from
            .or_else(|| {
                if server.is_some_and(|l| l.file_path.is_some()) {
                    return None;
                }
                by_digest
                    .get(expected.as_str())
                    .or_else(|| by_digest.get(f.digest.as_str()))
                    .copied()
                    .or_else(|| by_body.get(&f.body_digest).map(String::as_str))
            })
            .filter(|g| selected.insert((*g).to_owned()));
        // An index also depends on the identities of its linked files. Diff its
        // facts even when its own text and path match the stored source. A graph that
        // an earlier sync published before it could copy the facts of the file's old
        // graph copies them now.
        if unchanged && f.kind != FileKind::Index && predecessor.is_none() {
            rep.status = "unchanged".into();
            if !opts.dry_run {
                let e = entry(cache, f);
                cache.files.insert(path_key, e);
            }
            reports.push(rep);
            continue;
        }
        let message = format!(
            "sparkles memory sync: {} ({})",
            f.rel_path,
            f.harness.segment()
        );
        let harness = f.harness.segment();
        let result = (|| -> Result<(), CmdError> {
            let mut spans = Spans {
                text: normalize(&f.text),
                rendition: None,
            };
            let from = predecessor
                .filter(|old| listed[*old].rendition.is_some())
                .map(|old| copy_selection(conn, old, policy, opts.branch.as_deref()))
                .transpose()?;
            let link = predecessor.filter(|old| {
                !source_exposes(policy, old, listed[*old].file_path.as_deref())
                    && !(rekeyed_from.is_some() && f.rel_path.contains("[redacted:"))
            });
            if let Some(old) = predecessor {
                rep.renamed_from = former_path(&listed, old);
                if from.as_ref().is_some_and(|s| !s.excluded.is_empty()) {
                    rep.reason = Some("excluded facts that match the redaction policy".into());
                }
            }
            let copy_of = vocab::mem("copyOf");
            let publishable = f.facts.iter().filter(|fact| {
                if fact.p == copy_of
                    && let Obj::Iri(original) = &fact.o
                {
                    let path = listed.get(original).and_then(|l| l.file_path.as_deref());
                    return !source_exposes(policy, original, path);
                }
                true
            });
            match server {
                Some(l) => {
                    // edited, recreated after a deletion, or written before renditions
                    let fresh = l.rendition.is_none();
                    spans.rendition = l.rendition.clone();
                    // a graph published before the facts of the file's old graph were
                    // copied registers its text again to copy them
                    if fresh || l.deleted || l.digest != expected || from.is_some() {
                        let out = register(
                            conn,
                            f,
                            &spans.text,
                            !fresh && !l.deleted,
                            from.as_ref(),
                            &message,
                            opts,
                        )?;
                        rep.reanchored = count(&out, "reanchored");
                        rep.retracted += count(&out, "retracted");
                        rep.copied = count(&out, "copied");
                        spans.rendition = rendition_of(&out);
                        if out["committed"] == true {
                            rep.commit = out["head"].as_u64().or(out["commit"].as_u64());
                        }
                    }
                    if opts.dry_run {
                        spans.rendition = None;
                    }
                    let current = current_facts(conn, &f.graph, opts.branch.as_deref())?;
                    let mut ch = diff(&f.graph, publishable, &current, fresh, Some(&spans));
                    if let Some(old) = link
                        && !current.contains(&(
                            f.graph.clone(),
                            vocab::DCT_REPLACES.to_owned(),
                            Obj::Iri(old.into()),
                        ))
                    {
                        ch.adds.push(replaces_json(&f.graph, old));
                    }
                    if unchanged
                        && predecessor.is_none()
                        && ch.adds.is_empty()
                        && ch.retracts.is_empty()
                    {
                        rep.status = "unchanged".into();
                        return Ok(());
                    }
                    rep.status = if predecessor.is_some() {
                        "renamed"
                    } else if l.deleted {
                        "new"
                    } else {
                        "edited"
                    }
                    .into();
                    rep.added = ch.adds.len() - ch.replaced;
                    rep.replaced = ch.replaced;
                    rep.retracted += ch.retracts.len();
                    rep.commit = write(
                        conn,
                        &f.graph,
                        ch.adds,
                        ch.retracts,
                        &message,
                        (&l.digest, &expected, head),
                        harness,
                        opts,
                    )?
                    .or(rep.commit);
                }
                None => {
                    let out = register(conn, f, &spans.text, false, from.as_ref(), &message, opts)?;
                    rep.copied = count(&out, "copied");
                    if !opts.dry_run {
                        spans.rendition = rendition_of(&out);
                    }
                    let mut adds: Vec<Value> = publishable
                        .filter(|x| !register_owned(&f.graph, &x.s, &x.p, &x.o))
                        .map(|x| fact_json(x, None, Some(&spans)))
                        .collect();
                    rep.status = "new".into();
                    // a byte copy of a live source elsewhere, such as an exported file
                    let explicit_copy = f.facts.iter().any(|x| x.p == copy_of);
                    if !explicit_copy && predecessor.is_none() {
                        for (g, l) in &listed {
                            if g != &f.graph
                                && !l.deleted
                                && !gone.contains(g)
                                && l.digest == expected
                                && !source_exposes(policy, g, l.file_path.as_deref())
                            {
                                adds.push(json!({ "s": format!("<{}>", f.graph), "p": format!("<{}>", vocab::mem("copyOf")), "o": format!("<{g}>") }));
                            }
                        }
                    }
                    if predecessor.is_some() {
                        if let Some(old) = link {
                            adds.push(replaces_json(&f.graph, old));
                        }
                        rep.status = "renamed".into();
                    }
                    rep.added = adds.len();
                    rep.commit = write(
                        conn,
                        &f.graph,
                        adds,
                        Vec::new(),
                        &message,
                        ("", &expected, head),
                        harness,
                        opts,
                    )?;
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                if let Some(old) = predecessor {
                    migrated.insert(old.to_owned());
                }
                if opts.dry_run {
                } else if let Some(old) = rekeyed_from {
                    // the old graph is still live: the entry waits for its retraction
                    unvouch(cache, &path_key, old);
                    pending.insert(old.to_owned(), (path_key, entry(cache, f)));
                } else {
                    let e = entry(cache, f);
                    cache.files.insert(path_key, e);
                }
            }
            Err(e) if e.exit == super::EXIT_UNREACHABLE => return Err(e),
            Err(e) => {
                rep.status = "failed".into();
                rep.error = Some(super::conn::err_json(&e));
                match rekeyed_from {
                    // the old graph stays live, and the entry that places it stays
                    Some(old) => unvouch(cache, &path_key, old),
                    None => {
                        cache.files.remove(&path_key);
                    }
                }
            }
        }
        reports.push(rep);
    }
    // deletions, and the old graphs of renames
    for g in &gone {
        // An old key's graph is retracted only once its file's new key is published and
        // has taken over its extracted facts, so a failed replacement leaves the file's
        // live facts where they were.
        if (rekeyed.contains_key(g) || selected.contains(g)) && !migrated.contains(g) {
            continue;
        }
        let l = &listed[g];
        let mut rep = FileReport {
            path: l.file_path.clone().unwrap_or_else(|| g.clone()),
            graph: g.clone(),
            status: "deleted".into(),
            ..Default::default()
        };
        if migrated.contains(g) {
            rep.reason = Some("renamed".into());
        }
        let harness = g
            .strip_prefix(opts.prefix.as_str())
            .and_then(|r| r.split('/').next())
            .unwrap_or("generic")
            .to_string();
        let result = (|| -> Result<(), CmdError> {
            let current = live_facts(conn, g, opts.branch.as_deref())?;
            let retracts: Vec<Value> = current
                .iter()
                .filter(|(s, p, _)| !(s == g && kept_on_delete(p)))
                .map(|(s, p, o)| retract_json(s, p, o, g))
                .collect();
            rep.retracted = retracts.len();
            let at = json!({
                "s": format!("<{g}>"),
                "p": format!("<{}>", vocab::PROV_INVALIDATED_AT),
                "o": Obj::typed(now_rfc3339(), XSD_DATETIME).sparql(),
            });
            // the invalidation first, then the retractions (one call per kind)
            rep.commit = write(
                conn,
                g,
                vec![at],
                Vec::new(),
                &format!("sparkles memory sync: {} deleted", rep.path),
                (&l.digest, "deleted", head),
                &harness,
                opts,
            )?;
            if !retracts.is_empty() {
                rep.commit = write(
                    conn,
                    g,
                    Vec::new(),
                    retracts,
                    &format!("sparkles memory sync: {} deleted", rep.path),
                    (&l.digest, "deleted-facts", head),
                    &harness,
                    opts,
                )?
                .or(rep.commit);
            }
            Ok(())
        })();
        if let Err(e) = result {
            if e.exit == super::EXIT_UNREACHABLE {
                return Err(e);
            }
            rep.status = "failed".into();
            rep.error = Some(super::conn::err_json(&e));
        } else if !opts.dry_run {
            cache.files.retain(|_, e| &e.graph != g);
            if let Some((path, e)) = pending.remove(g) {
                cache.files.insert(path, e);
            }
        }
        reports.push(rep);
    }
    if !opts.dry_run {
        if reports.iter().any(|r| r.status == "failed") {
            cache.reconciled_areas.retain(|area| {
                !scan
                    .areas
                    .iter()
                    .any(|a| a.starts_with(area) || area.starts_with(a))
            });
        } else if only.is_none() {
            // a scan that listed an area in part reconciles only the graphs it listed
            cache.reconciled_areas.extend(
                scan.reconciled_keys()
                    .filter(|key| !incomplete(scan, key))
                    .map(str::to_owned),
            );
        }
        cache.last_sync = Some(now_rfc3339());
    }
    Ok(reports)
}

/// Local change detection includes the linked identities that produce index facts.
fn cache_digest(f: &FileImport) -> String {
    if f.kind != FileKind::Index {
        return f.digest.clone();
    }
    let mut hash = Sha256::new();
    hash.update(f.digest.as_bytes());
    for fact in &f.facts {
        if matches!(
            fact.p.strip_prefix(MEM),
            Some("indexPosition" | "indexText")
        ) {
            for term in [&fact.s, &fact.p, &fact.o.sparql()] {
                hash.update(term.as_bytes());
                hash.update([0]);
            }
        }
    }
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// The cache's record of a file, with the identity of the read that gave its digest.
fn entry(cache: &Cache, f: &FileImport) -> CacheEntry {
    cache.record(
        cache_digest(f),
        f.body_digest.clone(),
        f.graph.clone(),
        f.identity,
    )
}

/// Whether the cache says no scanned file changed since the last sync, so a sync may
/// skip the server entirely (files only; deletions are found by the listing). The scan
/// read every file, so its digests prove the content.
pub fn unchanged_by_cache(scan: &Scan, cache: &Cache) -> bool {
    listing_unchanged(scan, cache)
        && scan.files.iter().all(|f| {
            cache
                .files
                .get(&f.path.display().to_string())
                .is_some_and(|e| e.graph == f.graph && e.digest == cache_digest(f))
        })
}

/// Record the identities of a scan that [`unchanged_by_cache`] found unchanged, so the
/// next sync can vouch for its files without reading them.
pub fn refresh_identities(scan: &Scan, cache: &mut Cache) {
    for f in &scan.files {
        let key = f.path.display().to_string();
        if cache
            .files
            .get(&key)
            .is_some_and(|e| e.graph == f.graph && e.digest == cache_digest(f))
        {
            let e = entry(cache, f);
            cache.files.insert(key, e);
        }
    }
}

/// The file graph the cache recorded for `path` while its entry vouches for the file
/// ([`Cache::vouches`]): what [`sparkles_memory_import::scan_unchanged`] takes as
/// unchanged without reading it.
pub fn known_unchanged(cache: &Cache) -> impl Fn(&Path) -> Option<String> + '_ {
    |path| cache.vouches(path).map(|e| e.graph.clone())
}

/// Whether a probe of [`sparkles_memory_import::scan_unchanged`], whose files the cache
/// vouched for one by one, leaves the sync nothing to do: every listed area was
/// reconciled before, none is incomplete, every scanned file is the one the cache
/// recorded, and every file the cache recorded in the listed areas was found again.
pub fn unchanged_by_probe(probe: &Scan, cache: &Cache) -> bool {
    listing_unchanged(probe, cache)
        && probe.files.iter().all(|f| {
            cache
                .files
                .get(&f.path.display().to_string())
                .is_some_and(|e| e.graph == f.graph)
        })
}

/// The checks of a scan's listing: what it listed was reconciled before under the
/// current redaction policy ([`Scan::reconciled_keys`]), none is incomplete, and the
/// scan found every file the cache recorded in the places it listed
/// ([`Scan::lists_source`]). A scan that reaches a Codex instruction file no earlier
/// reconciliation listed needs the server, even when a scan from another directory
/// reconciled the same area. A recorded file that is gone, or that discovery no longer
/// lists, such as one replaced by a symbolic link, needs a sync. Transcripts are left
/// out, as a sync keeps a transcript whose file is gone.
fn listing_unchanged(scan: &Scan, cache: &Cache) -> bool {
    let found: HashSet<&Path> = scan.files.iter().map(|f| f.path.as_path()).collect();
    scan.incomplete_areas.is_empty()
        && scan.reconciled_keys().all(|k| {
            cache
                .reconciled_areas
                .iter()
                .any(|known| reconciles(known, k))
        })
        && cache.files.iter().all(|(p, e)| {
            let p = Path::new(p);
            e.graph.contains("/sessions/")
                || !scan.lists_source(&e.graph, None, Some(p))
                || found.contains(p)
        })
}

/// Whether the reconciled key `known` covers the key `key` of a scan
/// ([`Scan::reconciled_keys`]). A whole area's key ends with `/` and covers every graph
/// under it. A graph's key, from an area listed in part, covers only itself, since the
/// key of a file named like a directory, such as `…/instructions/AGENTS.md`, is a prefix
/// of the keys of the files below that directory.
fn reconciles(known: &str, key: &str) -> bool {
    key == known || (known.ends_with('/') && key.starts_with(known))
}

/// The lock of a sync: a held lock marks `again` and returns `None`.
pub struct Lock {
    _file: std::fs::File,
    again: PathBuf,
}

impl Lock {
    pub fn take(dir: &Path, key: &str) -> Result<Option<Lock>, CmdError> {
        std::fs::create_dir_all(dir)?;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join(format!("{key}.lock")))?;
        let again = dir.join(format!("{key}.again"));
        match f.try_lock() {
            Ok(()) => {
                let _ = std::fs::remove_file(&again);
                Ok(Some(Lock { _file: f, again }))
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                std::fs::write(&again, b"")?;
                Ok(None)
            }
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// Whether another sync asked for one more run while this one held the lock; the
    /// mark is cleared.
    pub fn again(&self) -> bool {
        std::fs::remove_file(&self.again).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles_memory_import::Adapter;

    fn fi(facts: Vec<Fact>) -> FileImport {
        FileImport {
            adapter: sparkles_memory_import::Adapter::ClaudeCode,
            harness: sparkles_memory_import::Harness::ClaudeCode,
            kind: sparkles_memory_import::FileKind::Memory,
            scope: None,
            path: "/x/a.md".into(),
            rel_path: "a.md".into(),
            local_path_digest: None,
            key: "a".into(),
            graph: "urn:g".into(),
            entity: None,
            digest: "d".into(),
            body_digest: "b".into(),
            title: "a.md".into(),
            redactions: vec![],
            facts,
            text: String::new(),
            identity: None,
        }
    }

    fn f(s: &str, p: &str, o: Obj) -> Fact {
        Fact {
            s: s.into(),
            p: p.into(),
            o,
            quote: None,
        }
    }

    #[test]
    fn cache_migrates_legacy_files_and_refuses_unknown_versions() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("cache.json");
        std::fs::write(&path, r#"{"files":{},"lastSync":"previous sync"}"#).unwrap();
        let cache = Cache::load(&path).unwrap();
        assert_eq!(cache.last_sync.as_deref(), Some("previous sync"));
        assert!(cache.reconciled_areas.is_empty());
        cache.save(&path).unwrap();
        assert_eq!(Cache::load(&path).unwrap().version, 3);
        // a version 1 cache has no identities, so its files are read again
        let v1 = r#"{"version":1,"files":{"/a.md":{"digest":"d","bodyDigest":"b","graph":"g","mtime":7,"len":3}},"reconciledAreas":["g"]}"#;
        std::fs::write(&path, v1).unwrap();
        let cache = Cache::load(&path).unwrap();
        assert!(cache.files["/a.md"].identity.is_none());
        assert!(known_unchanged(&cache)(Path::new("/a.md")).is_none());
        // a version 2 cache loads without trusting its reconciliations or its entries
        let v2 = r#"{"version":2,"files":{"/a.md":{"digest":"d","bodyDigest":"b","graph":"g","mtime":7,"len":3,"identity":{"dev":1,"ino":2,"len":3,"mtimeNs":7,"ctimeNs":7},"policy":"fp"}},"reconciledAreas":["g"],"policy":{"salt":"s","fingerprint":"fp"}}"#;
        std::fs::write(&path, v2).unwrap();
        let cache = Cache::load(&path).unwrap();
        assert_eq!(cache.version, 3);
        assert!(cache.reconciled_areas.is_empty());
        assert!(cache.files["/a.md"].policy.is_none());
        assert!(cache.files["/a.md"].identity.is_some());
        // a version 3 cache keeps both
        let v3 = v2.replace(r#""version":2"#, r#""version":3"#);
        std::fs::write(&path, &v3).unwrap();
        let cache = Cache::load(&path).unwrap();
        assert!(cache.reconciled_areas.contains("g"));
        assert_eq!(cache.files["/a.md"].policy.as_deref(), Some("fp"));
        let future = r#"{"version":4,"files":"future format"}"#;
        std::fs::write(&path, future).unwrap();
        assert!(Cache::load(&path).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), future);
    }

    #[test]
    fn diff_replaces_single_values_and_retracts_the_rest() {
        let desc = vocab::SCHEMA_DESCRIPTION;
        let refs = vocab::DCT_REFERENCES;
        let file = fi(vec![
            f("urn:m", desc, Obj::lit("new")),
            f("urn:m", refs, Obj::Iri("urn:b".into())),
            f("urn:m", refs, Obj::Iri("urn:c".into())),
        ]);
        let current: BTreeSet<_> = [
            ("urn:m".to_string(), desc.to_string(), Obj::lit("old")),
            (
                "urn:m".to_string(),
                refs.to_string(),
                Obj::Iri("urn:a".into()),
            ),
            (
                "urn:m".to_string(),
                refs.to_string(),
                Obj::Iri("urn:b".into()),
            ),
        ]
        .into_iter()
        .collect();
        let ch = diff(&file.graph, file.facts.iter(), &current, false, None);
        assert_eq!(ch.replaced, 1);
        assert_eq!(ch.adds.len(), 2);
        assert!(
            ch.adds
                .iter()
                .any(|a| a["mode"] == "replace" && a["o"] == "\"new\"")
        );
        assert_eq!(ch.retracts.len(), 1);
        assert_eq!(ch.retracts[0]["o"], "<urn:a>");
        // nothing to do when equal
        let same: BTreeSet<_> = file
            .facts
            .iter()
            .map(|x| (x.s.clone(), x.p.clone(), x.o.clone()))
            .collect();
        let ch = diff(&file.graph, file.facts.iter(), &same, false, None);
        assert!(ch.adds.is_empty() && ch.retracts.is_empty());
    }

    #[test]
    fn idempotency_keys_fit() {
        let k = idem_key(&"x".repeat(5000), "a", "b", Some(7), 3);
        assert!(k.len() <= 128);
        assert_ne!(k, idem_key("x", "a", "b", Some(7), 3));
    }

    /// A Claude Code project with a memory directory, scanned under a redaction policy.
    struct Fixture {
        _dir: tempfile::TempDir,
        repo: PathBuf,
        memdir: PathBuf,
        roots: sparkles_memory_import::Roots,
        ctx: sparkles_memory_import::Ctx,
        patterns: Vec<sparkles_memory_import::redact::Pattern>,
    }

    impl Fixture {
        fn new() -> Fixture {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            let repo = dir.path().join("src/shop");
            std::fs::create_dir_all(repo.join(".git")).unwrap();
            let roots = sparkles_memory_import::Roots {
                claude: home.join(".claude"),
                codex: home.join(".codex"),
                gemini: home.join(".gemini"),
                cursor: home.join(".cursor"),
                copilot: home.join(".copilot"),
                managed: dir.path().join("etc"),
                home: home.clone(),
            };
            let project = sparkles_memory_import::Project::of(&repo);
            let name: String = project
                .dir
                .to_string_lossy()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            let memdir = roots.claude.join("projects").join(name).join("memory");
            std::fs::create_dir_all(&memdir).unwrap();
            Fixture {
                _dir: dir,
                repo,
                memdir,
                roots,
                ctx: sparkles_memory_import::Ctx {
                    base: "https://example.org/memory/import/".into(),
                    principal: "ana".into(),
                    dataset_id: uuid::Uuid::nil(),
                },
                patterns: sparkles_memory_import::redact::builtin(),
            }
        }

        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.memdir.join(name), text).unwrap();
        }

        fn req(&self) -> sparkles_memory_import::Request<'_> {
            self.req_at(&self.repo, vec![Adapter::ClaudeCode], vec![])
        }

        /// A request from `cwd` with `adapters` and the files `paths` names.
        fn req_at(
            &self,
            cwd: &Path,
            adapters: Vec<Adapter>,
            paths: Vec<PathBuf>,
        ) -> sparkles_memory_import::Request<'_> {
            sparkles_memory_import::Request {
                ctx: &self.ctx,
                roots: &self.roots,
                adapters,
                project: Some(sparkles_memory_import::Project::of(cwd)),
                user_scope: false,
                paths,
                instructions_only: false,
                patterns: &self.patterns,
            }
        }

        /// The cache a complete sync under `policy` leaves.
        fn synced(&self, policy: &Policy) -> Cache {
            self.synced_at(&self.req(), policy)
        }

        /// The cache a complete sync of `req` under `policy` leaves.
        fn synced_at(&self, req: &sparkles_memory_import::Request<'_>, policy: &Policy) -> Cache {
            let scan = sparkles_memory_import::scan_with_policy(req, policy);
            let mut cache = Cache::default();
            cache.apply_policy(policy);
            for f in &scan.files {
                let e = entry(&cache, f);
                cache.files.insert(f.path.display().to_string(), e);
            }
            cache
                .reconciled_areas
                .extend(scan.reconciled_keys().map(str::to_owned));
            assert!(unchanged_by_cache(&scan, &cache));
            cache
        }

        /// Whether a sync under `policy` would find nothing to do without a full scan.
        fn probe(&self, policy: &Policy, cache: &Cache) -> bool {
            self.probe_at(&self.req(), policy, cache)
        }

        fn probe_at(
            &self,
            req: &sparkles_memory_import::Request<'_>,
            policy: &Policy,
            cache: &Cache,
        ) -> bool {
            let known = known_unchanged(cache);
            let (probe, _) = sparkles_memory_import::scan_unchanged(req, policy, &known);
            probe.is_some_and(|p| unchanged_by_probe(&p, cache))
        }

        /// Whether a full scan under `policy` would skip the server.
        fn full(&self, policy: &Policy, cache: &Cache) -> bool {
            self.full_at(&self.req(), policy, cache)
        }

        fn full_at(
            &self,
            req: &sparkles_memory_import::Request<'_>,
            policy: &Policy,
            cache: &Cache,
        ) -> bool {
            let scan = sparkles_memory_import::scan_with_policy(req, policy);
            unchanged_by_cache(&scan, cache)
        }
    }

    /// The server's sources after a sync of `scan`.
    fn listed_of(scan: &Scan) -> BTreeMap<String, Listed> {
        scan.files
            .iter()
            .map(|f| {
                let l = Listed {
                    digest: f.digest.clone(),
                    file_path: Some(f.rel_path.clone()),
                    deleted: false,
                    rendition: Some(format!("{}#rendition", f.graph)),
                };
                (f.graph.clone(), l)
            })
            .collect()
    }

    /// A sync from a directory below the root imports the Codex instruction files from
    /// the root down to it. A later sync from the root lists only the root's, and neither
    /// finds the files below missing nor retracts them, while a sync from the directory
    /// again still finds a deletion there.
    #[test]
    fn a_sync_from_the_root_keeps_the_codex_files_below_it() {
        settled(|| {
            let fx = Fixture::new();
            let policy = Policy::from_patterns(fx.patterns.clone());
            let sub = fx.repo.join("subdir");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(fx.repo.join("AGENTS.md"), "Root rules.\n").unwrap();
            std::fs::write(sub.join("AGENTS.md"), "Subdir rules.\n").unwrap();
            let codex = |cwd: &Path| fx.req_at(cwd, vec![Adapter::Codex], vec![]);
            let from_sub = sparkles_memory_import::scan_with_policy(&codex(&sub), &policy);
            assert_eq!(from_sub.files.len(), 2);
            let sub_graph = (from_sub.files.iter())
                .find(|f| f.path == sub.join("AGENTS.md"))
                .unwrap()
                .graph
                .clone();
            let cache = fx.synced_at(&codex(&sub), &policy);
            let listed = listed_of(&from_sub);

            let from_root = sparkles_memory_import::scan_with_policy(&codex(&fx.repo), &policy);
            assert_eq!(from_root.files.len(), 1);
            assert!(!from_root.lists(&sub_graph));
            assert!(from_root.lists(&from_root.files[0].graph));
            assert!(gone_sources(&from_root, &listed, false, &CachedFiles::new(&cache)).is_empty());
            assert!(fx.full_at(&codex(&fx.repo), &policy, &cache));
            assert_eq!(fx.probe_at(&codex(&fx.repo), &policy, &cache), cfg!(unix));

            // a sync from the directory itself still finds its file deleted
            std::fs::remove_file(sub.join("AGENTS.md")).unwrap();
            let again = sparkles_memory_import::scan_with_policy(&codex(&sub), &policy);
            assert!(again.lists(&sub_graph));
            assert_eq!(
                gone_sources(&again, &listed, false, &CachedFiles::new(&cache)),
                [sub_graph].into()
            );
            assert!(!fx.full_at(&codex(&sub), &policy, &cache));
            assert!(!fx.probe_at(&codex(&sub), &policy, &cache));
        });
    }

    /// A sync from the root reconciles only the Codex instruction files it listed. A
    /// file below the root that another machine imported and that was deleted since is
    /// left alone by the root's sync, and a later sync from its directory, whose cache
    /// knows nothing of it, still asks the server and finds it gone.
    #[test]
    fn a_root_sync_reconciles_only_the_codex_files_it_listed() {
        settled(|| {
            let fx = Fixture::new();
            let policy = Policy::from_patterns(fx.patterns.clone());
            let sub = fx.repo.join("subdir");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(fx.repo.join("AGENTS.md"), "Root rules.\n").unwrap();
            std::fs::write(sub.join("AGENTS.md"), "Subdir rules.\n").unwrap();
            let codex = |cwd: &Path| fx.req_at(cwd, vec![Adapter::Codex], vec![]);
            // another machine imported both files
            let elsewhere = sparkles_memory_import::scan_with_policy(&codex(&sub), &policy);
            let listed = listed_of(&elsewhere);
            let sub_graph = (elsewhere.files.iter())
                .find(|f| f.path == sub.join("AGENTS.md"))
                .unwrap()
                .graph
                .clone();
            std::fs::remove_file(sub.join("AGENTS.md")).unwrap();

            // this machine syncs from the root first, and keeps the file below it
            let from_root = sparkles_memory_import::scan_with_policy(&codex(&fx.repo), &policy);
            let cache = fx.synced_at(&codex(&fx.repo), &policy);
            assert!(gone_sources(&from_root, &listed, false, &CachedFiles::new(&cache)).is_empty());
            assert!(
                !cache
                    .reconciled_areas
                    .iter()
                    .any(|k| sub_graph.starts_with(k))
            );
            assert!(fx.full_at(&codex(&fx.repo), &policy, &cache));

            // a sync from the directory reaches a file no reconciliation listed
            assert!(!fx.full_at(&codex(&sub), &policy, &cache));
            assert!(!fx.probe_at(&codex(&sub), &policy, &cache));
            let from_sub = sparkles_memory_import::scan_with_policy(&codex(&sub), &policy);
            assert_eq!(
                gone_sources(&from_sub, &listed, false, &CachedFiles::new(&cache)),
                [sub_graph].into()
            );
        });
    }

    /// A redaction pattern that masks the path of a Codex instruction file moves its
    /// graph. The old graph, found by its unredacted stored path or by the file the
    /// cache recorded for it, belongs to a directory the scan listed and is retracted,
    /// while a source whose path is redacted and not in the cache is kept.
    #[test]
    fn a_masked_codex_path_retracts_its_old_graph() {
        settled(|| {
            let fx = Fixture::new();
            let plain = Policy::from_patterns(fx.patterns.clone());
            let sub = fx.repo.join("hiddendir");
            std::fs::create_dir_all(&sub).unwrap();
            let file = sub.join("AGENTS.md");
            std::fs::write(fx.repo.join("AGENTS.md"), "Root rules.\n").unwrap();
            std::fs::write(&file, "Inner rules.\n").unwrap();
            let codex = |cwd: &Path| fx.req_at(cwd, vec![Adapter::Codex], vec![]);
            let before = sparkles_memory_import::scan_with_policy(&codex(&sub), &plain);
            let old = before.files.iter().find(|f| f.path == file).unwrap();
            assert_eq!(old.rel_path, "hiddendir/AGENTS.md");
            let old_graph = old.graph.clone();
            let mut listed = listed_of(&before);

            let mut patterns = fx.patterns.clone();
            patterns
                .push(sparkles_memory_import::redact::Pattern::new("dir", "hiddendir").unwrap());
            let strict = Policy::from_patterns(patterns);
            let after = sparkles_memory_import::scan_with_policy(&codex(&sub), &strict);
            let new = after.files.iter().find(|f| f.path == file).unwrap();
            assert_ne!(new.graph, old_graph, "the pattern moves the file's graph");
            assert!(!after.lists(&old_graph));
            // by the stored path
            assert_eq!(
                gone_sources(&after, &listed, false, &CachedFiles::new(&Cache::default())),
                [old_graph.clone()].into()
            );
            // by the cache's record of the file, when the stored path is unknown
            listed.get_mut(&old_graph).unwrap().file_path = None;
            assert!(
                gone_sources(&after, &listed, false, &CachedFiles::new(&Cache::default()))
                    .is_empty()
            );
            let cache = fx.synced_at(&codex(&sub), &plain);
            assert_eq!(cache.files[&file.display().to_string()].graph, old_graph);
            assert_eq!(
                gone_sources(&after, &listed, false, &CachedFiles::new(&cache)),
                [old_graph.clone()].into()
            );
            // a redacted stored path establishes no ownership
            listed.get_mut(&old_graph).unwrap().file_path = Some("[redacted:dir]/AGENTS.md".into());
            assert!(
                gone_sources(&after, &listed, false, &CachedFiles::new(&Cache::default()))
                    .is_empty()
            );
        });
    }

    /// The calls a [`fake_server`] received: each route with its arguments.
    type Calls = std::sync::Arc<std::sync::Mutex<Vec<(&'static str, Value)>>>;

    /// A stand-in for the server: it lists `listed` as the import graphs, each with its
    /// rendition, answers every other query with no rows, records each `sources` and
    /// `facts` call, and refuses a call for a graph in `refuse`.
    fn fake_server(listed: &BTreeMap<String, Listed>, refuse: &[&str]) -> (Conn, Calls) {
        fake_server_with(listed, refuse, Some(Vec::new()))
    }

    /// [`fake_server`], answering the query of [`copy_selection`] with `copyable`.
    fn fake_server_with(
        listed: &BTreeMap<String, Listed>,
        refuse: &[&str],
        copyable: Option<Vec<Value>>,
    ) -> (Conn, Calls) {
        use axum::http::StatusCode;
        use axum::routing::post;
        let rows: Vec<Value> = listed
            .iter()
            .map(|(g, l)| {
                let mut row = json!({
                    "g": { "type": "uri", "value": g },
                    "d": { "type": "literal", "value": l.digest },
                });
                if let Some(r) = &l.rendition {
                    row["rend"] = json!({ "type": "uri", "value": r });
                }
                if let Some(p) = &l.file_path {
                    row["fp"] = json!({ "type": "literal", "value": p });
                }
                row
            })
            .collect();
        let calls: Calls = Default::default();
        let refuse: Vec<String> = refuse.iter().map(|g| g.to_string()).collect();
        let tool = |route: &'static str| {
            let calls = calls.clone();
            let refuse = refuse.clone();
            move |axum::Json(args): axum::Json<Value>| {
                let calls = calls.clone();
                let refuse = refuse.clone();
                async move {
                    let graph = args["graph"].as_str().unwrap_or_default().to_string();
                    calls.lock().unwrap().push((route, args));
                    if refuse.contains(&graph) {
                        let e = json!({ "error": "no write access", "code": "forbidden" });
                        return (StatusCode::FORBIDDEN, axum::Json(e));
                    }
                    let out = if route == "sources" {
                        json!({ "rendition": format!("<{graph}#rendition2>"), "copied": 0 })
                    } else {
                        json!({ "commit": 1 })
                    };
                    (StatusCode::OK, axum::Json(out))
                }
            }
        };
        let sparql = move |q: String| {
            let rows = rows.clone();
            let copyable = copyable.clone();
            async move {
                // only the listing of the import graphs asks for stored paths, and only
                // the check of a copy for quotes
                let bindings = if q.contains("?fp") {
                    rows
                } else if q.contains("?quote") {
                    let Some(rows) = copyable else {
                        return (
                            StatusCode::REQUEST_TIMEOUT,
                            axum::Json(json!({"error": "query timed out"})),
                        );
                    };
                    rows
                } else {
                    Vec::new()
                };
                (
                    StatusCode::OK,
                    axum::Json(
                        json!({ "head": { "vars": [] }, "results": { "bindings": bindings } }),
                    ),
                )
            }
        };
        let router = axum::Router::new()
            .route("/api/v1/datasets/ds/sparql", post(sparql))
            .route("/api/v1/datasets/ds/memory/sources", post(tool("sources")))
            .route("/api/v1/datasets/ds/memory/facts", post(tool("facts")));
        (Conn::with_router("ds", router), calls)
    }

    fn sync_opts() -> SyncOpts {
        SyncOpts {
            branch: None,
            dry_run: false,
            only: None,
            instructions_only: false,
            prefix: "https://example.org/memory/import/ana/".into(),
        }
    }

    /// A Codex instruction file whose graph a change of the redaction policy moved.
    struct Rekeyed {
        /// the server's sources before the change
        listed: BTreeMap<String, Listed>,
        /// the scan after the change
        scan: Scan,
        old: String,
        new: String,
        /// the policy after the change
        policy: Policy,
        file: PathBuf,
    }

    /// A pattern that masks the directory `hiddendir`.
    fn masking(fx: &Fixture) -> Policy {
        let mut patterns = fx.patterns.clone();
        patterns.push(sparkles_memory_import::redact::Pattern::new("dir", "hiddendir").unwrap());
        Policy::from_patterns(patterns)
    }

    /// A Codex instruction file under `hiddendir` imported under the built-in patterns,
    /// and the scan after a pattern that masks `hiddendir` moved its graph.
    fn rekeyed_codex_file(fx: &Fixture) -> Rekeyed {
        let plain = Policy::from_patterns(fx.patterns.clone());
        rekeyed_between(fx, &plain, masking(fx), vec![Adapter::Codex])
    }

    /// A Codex instruction file under `hiddendir` imported under `before`, and the scan
    /// with `adapters` under `after`, which moved its graph.
    fn rekeyed_between(
        fx: &Fixture,
        before: &Policy,
        after: Policy,
        adapters: Vec<Adapter>,
    ) -> Rekeyed {
        let sub = fx.repo.join("hiddendir");
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("AGENTS.md");
        std::fs::write(fx.repo.join("AGENTS.md"), "Root rules.\n").unwrap();
        std::fs::write(&file, "Inner rules.\n").unwrap();
        let codex = fx.req_at(&sub, vec![Adapter::Codex], vec![]);
        let earlier = sparkles_memory_import::scan_with_policy(&codex, before);
        let codex_graph = |scan: &Scan| {
            (scan.files.iter())
                .find(|f| f.path == file && f.graph.contains("/codex/"))
                .unwrap()
                .graph
                .clone()
        };
        let old = codex_graph(&earlier);
        let paths = if adapters.contains(&Adapter::Generic) {
            vec![file.clone()]
        } else {
            vec![]
        };
        let scan =
            sparkles_memory_import::scan_with_policy(&fx.req_at(&sub, adapters, paths), &after);
        let new = codex_graph(&scan);
        assert_ne!(new, old);
        Rekeyed {
            listed: listed_of(&earlier),
            scan,
            old,
            new,
            policy: after,
            file,
        }
    }

    fn report_of<'a>(reports: &'a [FileReport], graph: &str) -> Option<&'a FileReport> {
        reports.iter().find(|r| r.graph == graph)
    }

    /// The position of the first call for `graph` on `route`, any route when `None`.
    fn call_of(calls: &[(&str, Value)], route: Option<&str>, graph: &str) -> Option<usize> {
        (calls.iter()).position(|(r, a)| route.is_none_or(|x| x == *r) && a["graph"] == graph)
    }

    /// When a new redaction pattern moves a Codex instruction file's graph and the new
    /// graph cannot be published, the old graph keeps its live facts: the sync neither
    /// invalidates nor retracts it. Once the new graph is published, the old one is
    /// retracted after it.
    #[test]
    fn a_failed_codex_replacement_keeps_the_old_graph() {
        settled(|| {
            let fx = Fixture::new();
            let r = rekeyed_codex_file(&fx);
            let (conn, calls) = fake_server(&r.listed, &[r.new.as_str()]);
            let mut cache = Cache::default();
            let reports = sync(&conn, &r.scan, &mut cache, &sync_opts(), &r.policy).unwrap();
            assert_eq!(report_of(&reports, &r.new).unwrap().status, "failed");
            assert!(report_of(&reports, &r.old).is_none(), "{reports:#?}");
            assert!(
                call_of(&calls.lock().unwrap(), None, &r.old).is_none(),
                "{:#?}",
                calls.lock().unwrap()
            );

            let (conn, calls) = fake_server(&r.listed, &[]);
            let reports = sync(&conn, &r.scan, &mut cache, &sync_opts(), &r.policy).unwrap();
            assert_eq!(report_of(&reports, &r.new).unwrap().status, "renamed");
            let old = report_of(&reports, &r.old).unwrap();
            assert_eq!(old.status, "deleted");
            assert_eq!(old.reason.as_deref(), Some("renamed"));
            let calls = calls.lock().unwrap();
            let published = call_of(&calls, Some("facts"), &r.new).unwrap();
            let retracted = call_of(&calls, None, &r.old).unwrap();
            assert!(published < retracted, "{calls:#?}");
        });
    }

    /// A same-file Codex rekey selects its predecessor even when the stored content
    /// digest matches neither the original bytes nor the newly redacted text.
    #[test]
    fn a_codex_rekey_carries_extracted_facts() {
        settled(|| {
            let fx = Fixture::new();
            let mut r = rekeyed_codex_file(&fx);
            r.listed.get_mut(&r.old).unwrap().digest = "sha256:masked-by-an-older-policy".into();
            let (conn, calls) = fake_server(&r.listed, &[]);
            let mut cache = Cache::default();
            let reports = sync(&conn, &r.scan, &mut cache, &sync_opts(), &r.policy).unwrap();
            assert_eq!(report_of(&reports, &r.new).unwrap().status, "renamed");
            let calls = calls.lock().unwrap();
            let register = &calls[call_of(&calls, Some("sources"), &r.new).unwrap()];
            assert_eq!(
                register.1["reanchorSelection"]["graphDigest"],
                sparkles_memory_import::ids::digest(r.old.as_bytes()),
                "{calls:#?}"
            );
        });
    }

    #[test]
    fn a_masking_rekey_sends_only_fingerprints_and_selects_each_complete_fact() {
        settled(|| {
            let fx = Fixture::new();
            let mut r = rekeyed_codex_file(&fx);
            r.policy
                .patterns
                .push(sparkles_memory_import::redact::Pattern::new("tag", "^en-x-mask$").unwrap());
            let uri = |s: &str| json!({ "type": "uri", "value": s });
            let lit = |s: &str| json!({ "type": "literal", "value": s });
            let safe = json!({"r":uri("urn:uuid:1"), "s":uri("urn:x:s"), "p":uri("urn:x:p"),
                "o":lit("safe"), "quote":lit("Inner rules.")});
            let mut rows = vec![safe.clone()];
            for (field, term) in [
                ("s", uri(&r.old)),
                ("p", uri("urn:x:hiddendir")),
                ("o", lit("kept in hiddendir")),
                (
                    "o",
                    json!({"type":"literal","value":"safe","datatype":"urn:x:hiddendir"}),
                ),
                (
                    "o",
                    json!({"type":"literal","value":"safe","xml:lang":"en-x-mask"}),
                ),
                ("r", uri("urn:uuid:hiddendir")),
                ("quote", lit("hiddendir")),
            ] {
                let mut row = safe.clone();
                row[field] = term;
                rows.push(row);
            }
            let (conn, calls) = fake_server_with(&r.listed, &[], Some(rows));
            let reports = sync(
                &conn,
                &r.scan,
                &mut Cache::default(),
                &sync_opts(),
                &r.policy,
            )
            .unwrap();
            assert_eq!(report_of(&reports, &r.new).unwrap().status, "renamed");
            assert_eq!(report_of(&reports, &r.old).unwrap().status, "deleted");
            let calls = calls.lock().unwrap();
            for (_, request) in calls.iter().filter(|(_, a)| a["graph"] == r.new) {
                let sent = request.to_string();
                assert!(
                    !sent.contains("hiddendir") && !sent.contains(vocab::DCT_REPLACES),
                    "{sent}"
                );
            }
            let register = &calls[call_of(&calls, Some("sources"), &r.new).unwrap()].1;
            assert!(register.get("reanchorFrom").is_none());
            let decision = &register["reanchorSelection"];
            let approved = copy_fingerprint(
                &safe["r"],
                &safe["s"],
                &safe["p"],
                &safe["o"],
                "Inner rules.",
            );
            assert_eq!(decision["approved"], json!([approved]));
            assert_eq!(decision["excluded"].as_array().unwrap().len(), 7);
        });
    }

    #[test]
    fn registration_checks_actual_copy_candidates_and_preserves_provenance_on_retry() {
        let state = crate::state::AppState::standalone(
            Default::default(),
            std::time::Duration::from_secs(30),
        );
        let ds = state
            .attach("ds", crate::state::DbType::Memory, None)
            .unwrap();
        let conn = Conn::with_router("ds", crate::router(std::sync::Arc::new(state)));
        let old = "urn:file:masked-directory";
        let new = "urn:file:new";
        let body = |graph: &str| json!({"iri":graph, "graph":graph, "text":"A quotation."});
        let source = conn.tool("sources", &body(old)).unwrap();
        let rendition = rendition_of(&source).unwrap();
        let insert = |rf: &str, object: &str| {
            let update = format!(
                r#"INSERT DATA {{ GRAPH <{old}> {{
                <urn:subject> <urn:predicate> {object} .
                <{rf}> <{RDF_REIFIES}> <<( <urn:subject> <urn:predicate> {object} )>> ;
                    <{PROV}wasDerivedFrom> <{rendition}#char=0,11> ; <{SPK}quote> "A quotation" .
            }} }}"#
            );
            sparkles::sparql::update::update(&ds.store, &update, &Default::default()).unwrap();
        };
        let policy = Policy::from_patterns(vec![
            sparkles_memory_import::redact::Pattern::new("mask", "masked").unwrap(),
        ]);
        insert("urn:uuid:first", r#""safe"@en"#);
        let mut registration = body(new);
        registration["reanchorSelection"] =
            json!(copy_selection(&conn, old, &policy, None).unwrap());
        // Extraction publishes between preflight and registration, with a matching quote.
        insert("urn:uuid:second", r#""safe"^^<urn:masked-datatype>"#);
        let head = ds.store.head_commit().seq;
        let err = conn.tool("sources", &registration).unwrap_err();
        assert_eq!(err.code, "conflict", "{err:?}");
        assert_eq!(ds.store.head_commit().seq, head);

        let selection = copy_selection(&conn, old, &policy, None).unwrap();
        assert_eq!((selection.approved.len(), selection.excluded.len()), (1, 1));
        registration["reanchorSelection"] = json!(selection);
        let result = conn.tool("sources", &registration).unwrap();
        assert_eq!(result["copied"], 1);
        let triples = conn
            .select(&format!(
                "SELECT ?o WHERE {{ GRAPH <{new}> {{ <urn:subject> <urn:predicate> ?o }} }}"
            ))
            .unwrap();
        assert_eq!(
            triples.rows,
            [json!({"o":{"type":"literal","value":"safe","xml:lang":"en"}})]
        );
        let provenance = || {
            conn.select(&format!("SELECT ?r ?activity ?time WHERE {{ GRAPH <{new}> {{ ?r <{PROV}wasDerivedFrom> <urn:uuid:first> ; <{PROV}wasGeneratedBy> ?activity ; <{PROV}generatedAtTime> ?time }} }}")).unwrap().rows
        };
        let copied = provenance();
        assert_eq!(copied.len(), 1);
        let head = ds.store.head_commit().seq;
        let retry = conn.tool("sources", &registration).unwrap();
        assert_eq!(retry["committed"], false);
        assert_eq!(retry["copied"], 0);
        assert_eq!(ds.store.head_commit().seq, head);
        assert_eq!(provenance(), copied);
        registration["title"] = "A new title".into();
        let retitled = conn.tool("sources", &registration).unwrap();
        assert_eq!(retitled["committed"], true);
        assert_eq!(retitled["copied"], 0);
        assert_eq!(provenance(), copied);

        // Direct callers using the original source-IRI form get the same retry semantics.
        let mut direct = body("urn:file:direct");
        direct["reanchorFrom"] = old.into();
        assert_eq!(conn.tool("sources", &direct).unwrap()["copied"], 2);
        let head = ds.store.head_commit().seq;
        let retry = conn.tool("sources", &direct).unwrap();
        assert_eq!(retry["copied"], 0);
        assert_eq!(retry["committed"], false);
        assert_eq!(ds.store.head_commit().seq, head);
    }

    #[test]
    fn an_ordinary_rename_keeps_its_predecessor_after_a_preflight_timeout() {
        settled(|| {
            let fx = Fixture::new();
            let policy = Policy::default();
            fx.write("old.md", "Same body.\n");
            let listed = listed_of(&sparkles_memory_import::scan_with_policy(
                &fx.req(),
                &policy,
            ));
            let old = listed.keys().next().unwrap();
            std::fs::rename(fx.memdir.join("old.md"), fx.memdir.join("new.md")).unwrap();
            let scan = sparkles_memory_import::scan_with_policy(&fx.req(), &policy);
            let new = &scan.files[0].graph;
            assert_ne!(old, new);
            let mut cache = Cache::default();
            let (conn, calls) = fake_server_with(&listed, &[], None);
            let reports = sync(&conn, &scan, &mut cache, &sync_opts(), &policy).unwrap();
            assert_eq!(
                report_of(&reports, new).unwrap().status,
                "failed",
                "{reports:?}"
            );
            assert!(report_of(&reports, old).is_none());
            assert!(call_of(&calls.lock().unwrap(), None, old).is_none());
            let (conn, _) = fake_server(&listed, &[]);
            let reports = sync(&conn, &scan, &mut cache, &sync_opts(), &policy).unwrap();
            assert_eq!(report_of(&reports, new).unwrap().status, "renamed");
            assert_eq!(report_of(&reports, old).unwrap().status, "deleted");
        });
    }

    #[test]
    fn a_digest_copy_checks_the_originals_stored_path() {
        settled(|| {
            let fx = Fixture::new();
            let sub = fx.repo.join("nested");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("AGENTS.md"), "Same rules.\n").unwrap();
            let before = fx.req_at(&sub, vec![Adapter::Codex], vec![]);
            let listed = listed_of(&sparkles_memory_import::scan_with_policy(
                &before,
                &Policy::default(),
            ));
            let original = listed.keys().next().unwrap();
            std::fs::write(fx.repo.join("AGENTS.md"), "Same rules.\n").unwrap();
            for (pattern, permitted) in [(r"^nested/AGENTS[.]md$", false), ("unrelated", true)] {
                let policy = Policy::from_patterns(vec![
                    sparkles_memory_import::redact::Pattern::new("path", pattern).unwrap(),
                ]);
                assert!(!iri_exposes(&policy, original));
                let scan = sparkles_memory_import::scan_with_policy(
                    &fx.req_at(&fx.repo, vec![Adapter::Codex], vec![]),
                    &policy,
                );
                let (conn, calls) = fake_server(&listed, &[]);
                let reports =
                    sync(&conn, &scan, &mut Cache::default(), &sync_opts(), &policy).unwrap();
                assert_eq!(
                    report_of(&reports, &scan.files[0].graph).unwrap().status,
                    "new"
                );
                let calls = calls.lock().unwrap();
                let facts = &calls[call_of(&calls, Some("facts"), &scan.files[0].graph).unwrap()].1
                    ["facts"];
                assert_eq!(
                    facts
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|fact| fact["p"] == format!("<{}>", vocab::mem("copyOf"))
                            && fact["o"] == format!("<{original}>")),
                    permitted
                );
            }
        });
    }

    /// A graph IRI shows a masked value in its text, with its percent escapes decoded,
    /// or with the dots of a path key read as slashes.
    #[test]
    fn an_iri_exposes_masked_values_in_every_spelling() {
        let p = |expr: &str| {
            Policy::from_patterns(vec![
                sparkles_memory_import::redact::Pattern::new("x", expr).unwrap(),
            ])
        };
        let g = "https://e.org/m/ana/codex/p/instructions/";
        assert!(iri_exposes(
            &p("hiddendir"),
            &format!("{g}hiddendir.AGENTS.md")
        ));
        assert!(iri_exposes(
            &p("caf\u{e9}"),
            &format!("{g}caf%C3%A9.AGENTS.md")
        ));
        assert!(iri_exposes(
            &p("hidden/dir"),
            &format!("{g}hidden.dir.AGENTS.md")
        ));
        assert!(!iri_exposes(
            &p("hiddendir"),
            &format!("{g}other.AGENTS.md")
        ));
        assert_eq!(percent_decoded("a%2Fb%zz%4"), "a/b%zz%4");
    }

    /// A sync given the same `AGENTS.md` for the generic adapter, before Codex, imports
    /// the file twice. The replacement of the file's old Codex graph is its new Codex
    /// graph, so a failure to publish that graph keeps the old one live even when the
    /// generic graph is published.
    #[test]
    fn a_rekey_replacement_lies_in_the_old_graph_s_area() {
        settled(|| {
            let fx = Fixture::new();
            let plain = Policy::from_patterns(fx.patterns.clone());
            let r = rekeyed_between(
                &fx,
                &plain,
                masking(&fx),
                vec![Adapter::Generic, Adapter::Codex],
            );
            let generic = (r.scan.files.iter())
                .position(|f| f.path == r.file && f.graph != r.new)
                .expect("the generic adapter imports the file");
            let codex = (r.scan.files.iter())
                .position(|f| f.graph == r.new)
                .unwrap();
            assert!(generic < codex, "{:?}", r.scan.files);
            let generic = r.scan.files[generic].graph.clone();
            let cache = Cache::default();
            let cached = CachedFiles::new(&cache);
            let gone = gone_sources(&r.scan, &r.listed, false, &cached);
            assert!(gone.contains(&r.old), "{gone:?}");
            assert_eq!(
                rekeyed_sources(&r.scan, &r.listed, &gone, &cached),
                [(r.old.clone(), r.new.clone())].into()
            );

            let (conn, calls) = fake_server(&r.listed, &[r.new.as_str()]);
            let reports = sync(
                &conn,
                &r.scan,
                &mut Cache::default(),
                &sync_opts(),
                &r.policy,
            )
            .unwrap();
            assert_eq!(report_of(&reports, &generic).unwrap().status, "new");
            assert_eq!(report_of(&reports, &r.new).unwrap().status, "failed");
            assert!(report_of(&reports, &r.old).is_none(), "{reports:#?}");
            assert!(call_of(&calls.lock().unwrap(), None, &r.old).is_none());
        });
    }

    /// A Codex graph that a sync published while the root's instruction file could not
    /// be read, and so before the file's old graph was found, takes over the old graph's
    /// facts in a later sync before the old graph is retracted, even though the new
    /// graph is unchanged by then.
    #[cfg(unix)]
    #[test]
    fn a_rekey_published_early_copies_the_facts_before_retiring() {
        use std::os::unix::fs::PermissionsExt;
        settled(|| {
            let fx = Fixture::new();
            let r = rekeyed_codex_file(&fx);
            let root = fx.repo.join("AGENTS.md");
            let mode = |m: u32| {
                std::fs::set_permissions(&root, std::fs::Permissions::from_mode(m)).unwrap();
            };
            mode(0o000);
            if std::fs::read(&root).is_ok() {
                // the permission does not bind this user, such as root
                mode(0o644);
                return;
            }
            let sub = r.file.parent().unwrap();
            let req = fx.req_at(sub, vec![Adapter::Codex], vec![]);
            let partial = sparkles_memory_import::scan_with_policy(&req, &r.policy);
            mode(0o644);
            assert!(!partial.incomplete_areas.is_empty());
            let mut cache = Cache::default();
            let (conn, calls) = fake_server(&r.listed, &[]);
            let reports = sync(&conn, &partial, &mut cache, &sync_opts(), &r.policy).unwrap();
            assert_eq!(report_of(&reports, &r.new).unwrap().status, "new");
            assert!(call_of(&calls.lock().unwrap(), None, &r.old).is_none());

            // the next sync finds the new graph unchanged
            let f = r.scan.files.iter().find(|f| f.graph == r.new).unwrap();
            let mut listed = r.listed.clone();
            listed.insert(
                r.new.clone(),
                Listed {
                    digest: source_digest(f),
                    file_path: Some(f.rel_path.clone()),
                    deleted: false,
                    rendition: Some(format!("{}#rendition", r.new)),
                },
            );
            let (conn, calls) = fake_server(&listed, &[]);
            let reports = sync(&conn, &r.scan, &mut cache, &sync_opts(), &r.policy).unwrap();
            assert_eq!(report_of(&reports, &r.new).unwrap().status, "renamed");
            assert_eq!(report_of(&reports, &r.old).unwrap().status, "deleted");
            let calls = calls.lock().unwrap();
            let copied = call_of(&calls, Some("sources"), &r.new).unwrap();
            assert_eq!(
                calls[copied].1["reanchorSelection"]["graphDigest"],
                sparkles_memory_import::ids::digest(r.old.as_bytes()),
                "{calls:#?}"
            );
            assert!(
                copied < call_of(&calls, None, &r.old).unwrap(),
                "{calls:#?}"
            );
            assert_eq!(cache.files[&r.file.display().to_string()].graph, r.new);
        });
    }

    /// A pattern removed from the policy unmasks a Codex file's path and moves its graph
    /// from the hashed key back to the plain one. The old graph's stored path is
    /// redacted, so its hashed key places it, and the cache keeps placing it until it
    /// is retracted: when the new graph cannot be published, and when the old graph
    /// cannot be retracted, a later sync still copies its facts and retracts it.
    #[test]
    fn an_unmasking_rekey_keeps_the_old_graph_placed_until_it_is_retired() {
        settled(|| {
            let fx = Fixture::new();
            let plain = Policy::from_patterns(fx.patterns.clone());
            let r = rekeyed_between(&fx, &masking(&fx), plain.clone(), vec![Adapter::Codex]);
            let key = r.file.display().to_string();
            assert!(
                r.listed[&r.old]
                    .file_path
                    .as_deref()
                    .unwrap()
                    .contains("[redacted:")
            );
            let codex = fx.req_at(r.file.parent().unwrap(), vec![Adapter::Codex], vec![]);
            let synced = fx.synced_at(&codex, &masking(&fx));
            assert_eq!(synced.files[&key].graph, r.old);
            // the hashed key places the old graph without the cache
            let none = Cache::default();
            let gone = gone_sources(&r.scan, &r.listed, false, &CachedFiles::new(&none));
            assert_eq!(gone, [r.old.clone()].into());

            for refuse in [r.new.as_str(), r.old.as_str()] {
                let mut cache = Cache::default();
                cache.apply_policy(&plain);
                cache.files = synced.files.clone();
                let (conn, _) = fake_server(&r.listed, &[refuse]);
                let reports = sync(&conn, &r.scan, &mut cache, &sync_opts(), &plain).unwrap();
                assert!(reports.iter().any(|x| x.status == "failed"), "{reports:#?}");
                // the cache still places the old graph, and vouches for nothing
                let e = &cache.files[&key];
                assert_eq!(e.graph, r.old, "refused {refuse}");
                assert!(e.identity.is_none() && e.policy.is_none());
                let mut listed = r.listed.clone();
                listed.get_mut(&r.old).unwrap().file_path = None;
                let cached = CachedFiles::new(&cache);
                assert!(gone_sources(&r.scan, &listed, false, &cached).contains(&r.old));

                let (conn, calls) = fake_server(&r.listed, &[]);
                let reports = sync(&conn, &r.scan, &mut cache, &sync_opts(), &plain).unwrap();
                assert_eq!(report_of(&reports, &r.old).unwrap().status, "deleted");
                let calls = calls.lock().unwrap();
                let register = &calls[call_of(&calls, Some("sources"), &r.new).unwrap()];
                assert_eq!(
                    register.1["reanchorSelection"]["graphDigest"],
                    sparkles_memory_import::ids::digest(r.old.as_bytes()),
                    "{calls:#?}"
                );
                assert_eq!(cache.files[&key].graph, r.new);
            }
        });
    }

    /// A source imported before renditions has none, so the server could not copy its
    /// facts: its replacement registers without `reanchorFrom` and is still published
    /// before the old graph is retracted.
    #[test]
    fn a_legacy_source_is_replaced_without_reanchoring() {
        settled(|| {
            let fx = Fixture::new();
            let mut r = rekeyed_codex_file(&fx);
            r.listed.get_mut(&r.old).unwrap().rendition = None;
            let (conn, calls) = fake_server(&r.listed, &[]);
            let reports = sync(
                &conn,
                &r.scan,
                &mut Cache::default(),
                &sync_opts(),
                &r.policy,
            )
            .unwrap();
            assert_eq!(report_of(&reports, &r.new).unwrap().status, "renamed");
            assert_eq!(report_of(&reports, &r.old).unwrap().status, "deleted");
            let calls = calls.lock().unwrap();
            let register = &calls[call_of(&calls, Some("sources"), &r.new).unwrap()];
            assert!(
                register.1.get("reanchorSelection").is_none()
                    && register.1.get("reanchorFrom").is_none(),
                "{register:?}"
            );
            let published = call_of(&calls, Some("facts"), &r.new).unwrap();
            assert!(
                published < call_of(&calls, None, &r.old).unwrap(),
                "{calls:#?}"
            );
        });
    }

    /// The index of the cache's files is built only for a source that neither its
    /// stored path nor its key places in an area listed in part.
    #[test]
    fn the_cache_index_is_built_only_when_a_source_needs_it() {
        settled(|| {
            let fx = Fixture::new();
            let mut r = rekeyed_codex_file(&fx);
            let codex = fx.req_at(r.file.parent().unwrap(), vec![Adapter::Codex], vec![]);
            let cache = fx.synced_at(&codex, &Policy::from_patterns(fx.patterns.clone()));
            let cached = CachedFiles::new(&cache);
            let gone = gone_sources(&r.scan, &r.listed, false, &cached);
            assert_eq!(gone, [r.old.clone()].into());
            assert_eq!(rekeyed_sources(&r.scan, &r.listed, &gone, &cached).len(), 1);
            assert!(rekeyed_sources(&r.scan, &r.listed, &BTreeSet::new(), &cached).is_empty());
            assert!(
                cached.index.get().is_none(),
                "the stored paths place every source"
            );
            // a source without a stored path needs the cache
            r.listed.get_mut(&r.old).unwrap().file_path = None;
            assert_eq!(gone_sources(&r.scan, &r.listed, false, &cached), gone);
            assert!(cached.index.get().is_some());
        });
    }

    /// Two paths such as `zq.v/AGENTS.md` and `zq/v/AGENTS.md` share one graph. When
    /// another checkout published the second path to the graph this checkout's cache
    /// recorded for the first, the stored path decides: a pattern that moves only the
    /// first path's graph leaves the other checkout's source alone.
    #[test]
    fn a_cached_path_never_overrides_the_stored_path() {
        settled(|| {
            let fx = Fixture::new();
            let plain = Policy::from_patterns(fx.patterns.clone());
            let sub = fx.repo.join("zq.v");
            std::fs::create_dir_all(&sub).unwrap();
            let file = sub.join("AGENTS.md");
            std::fs::write(&file, "Dotted rules.\n").unwrap();
            let codex = |cwd: &Path| fx.req_at(cwd, vec![Adapter::Codex], vec![]);
            let before = sparkles_memory_import::scan_with_policy(&codex(&sub), &plain);
            let graph = (before.files.iter().find(|f| f.path == file))
                .unwrap()
                .graph
                .clone();
            assert!(graph.ends_with("/instructions/zq.v.AGENTS.md"), "{graph}");
            let cache = fx.synced_at(&codex(&sub), &plain);
            assert_eq!(cache.files[&file.display().to_string()].graph, graph);
            let mut listed = listed_of(&before);

            let mut patterns = fx.patterns.clone();
            patterns.push(sparkles_memory_import::redact::Pattern::new("dot", "zq\\.v").unwrap());
            let strict = Policy::from_patterns(patterns);
            let after = sparkles_memory_import::scan_with_policy(&codex(&sub), &strict);
            assert!(after.files.iter().all(|f| f.graph != graph));
            // this checkout's own source is retracted once its new graph is published
            let gone = gone_sources(&after, &listed, false, &CachedFiles::new(&cache));
            assert_eq!(gone, [graph.clone()].into());
            assert_eq!(
                rekeyed_sources(&after, &listed, &gone, &CachedFiles::new(&cache)).len(),
                1
            );

            // another checkout's file published last
            listed.get_mut(&graph).unwrap().file_path = Some("zq/v/AGENTS.md".into());
            let gone = gone_sources(&after, &listed, false, &CachedFiles::new(&cache));
            assert!(gone.is_empty(), "{gone:?}");
            assert!(
                rekeyed_sources(
                    &after,
                    &listed,
                    &[graph.clone()].into(),
                    &CachedFiles::new(&cache)
                )
                .is_empty()
            );
            // without a stored path, the cache places the source
            listed.get_mut(&graph).unwrap().file_path = None;
            assert_eq!(
                gone_sources(&after, &listed, false, &CachedFiles::new(&cache)),
                [graph.clone()].into()
            );
        });
    }

    /// A reconciled graph key from an area listed in part covers only itself. A root
    /// scan reconciles the key of `AGENTS.md` even when `AGENTS.md` is a directory, and
    /// that key is a prefix of the keys of the files in the directory, which a sync from
    /// inside it must still reconcile with the server.
    #[test]
    fn a_reconciled_file_key_covers_only_itself() {
        settled(|| {
            let fx = Fixture::new();
            let policy = Policy::from_patterns(fx.patterns.clone());
            let dir = fx.repo.join("AGENTS.md");
            std::fs::create_dir_all(&dir).unwrap();
            let codex = |cwd: &Path| fx.req_at(cwd, vec![Adapter::Codex], vec![]);
            let cache = fx.synced_at(&codex(&fx.repo), &policy);
            assert!(
                (cache.reconciled_areas.iter()).any(|k| k.ends_with("/instructions/AGENTS.md")),
                "{:?}",
                cache.reconciled_areas
            );
            // another checkout imported `AGENTS.md/AGENTS.md`, which is gone since
            assert!(!fx.full_at(&codex(&dir), &policy, &cache));
            assert!(!fx.probe_at(&codex(&dir), &policy, &cache));
            assert!(fx.full_at(&codex(&fx.repo), &policy, &cache));
            // a whole area's key still covers the graphs under it
            assert!(reconciles("urn:a/p/", "urn:a/p/memory/x"));
            assert!(reconciles("urn:a/p/i/AGENTS.md", "urn:a/p/i/AGENTS.md"));
            assert!(!reconciles(
                "urn:a/p/i/AGENTS.md",
                "urn:a/p/i/AGENTS.md.AGENTS.md"
            ));
        });
    }

    /// `memory status` reports a source as ambiguous, not as without a file, when a
    /// new redaction pattern moved its Codex file's graph and the file cannot be read,
    /// as a sync keeps it.
    #[cfg(unix)]
    #[test]
    fn status_finds_an_unreadable_rekeyed_codex_file_ambiguous() {
        use std::os::unix::fs::PermissionsExt;
        settled(|| {
            let fx = Fixture::new();
            let Rekeyed {
                listed,
                old: old_graph,
                ..
            } = rekeyed_codex_file(&fx);
            let sub = fx.repo.join("hiddendir");
            let file = sub.join("AGENTS.md");
            let mode = |m: u32| {
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(m)).unwrap();
            };
            mode(0o000);
            if std::fs::read(&file).is_ok() {
                // the permission does not bind this user, such as root
                mode(0o644);
                return;
            }
            let mut patterns = fx.patterns.clone();
            patterns
                .push(sparkles_memory_import::redact::Pattern::new("dir", "hiddendir").unwrap());
            let strict = Policy::from_patterns(patterns);
            let req = fx.req_at(&sub, vec![Adapter::Codex], vec![]);
            let key = req
                .project
                .as_ref()
                .unwrap()
                .redacted_key(&strict)
                .into_owned();
            let scan = sparkles_memory_import::scan_for_status(&req, &strict, key);
            let synced = sparkles_memory_import::scan_with_policy(&req, &strict);
            mode(0o644);
            assert!(!scan.lists(&old_graph));
            assert!(
                gone_sources(
                    &synced,
                    &listed,
                    false,
                    &CachedFiles::new(&Cache::default())
                )
                .is_empty()
            );
            let (files, missing) =
                super::super::ops::status_files(&scan, None, &listed, |g| Some(g.to_string()));
            assert!(
                (missing.iter()).all(|m| m["source"] != old_graph.as_str()),
                "{missing:#?}"
            );
            assert!(
                files
                    .iter()
                    .any(|f| f["source"] == old_graph.as_str() && f["status"] == "ambiguous"),
                "{files:#?}"
            );
        });
    }

    /// A Claude instruction file that imports a file in the user's directory, which in
    /// turn imports a project file: when the user file's directory cannot be searched,
    /// both instruction scopes are incomplete, so the project file that only the user
    /// file imports is not retracted.
    #[cfg(unix)]
    #[test]
    fn a_hidden_user_import_keeps_both_instruction_scopes() {
        use std::os::unix::fs::PermissionsExt;
        settled(|| {
            let fx = Fixture::new();
            let policy = Policy::from_patterns(fx.patterns.clone());
            let shared = fx.roots.home.join(".claude/shared");
            std::fs::create_dir_all(&shared).unwrap();
            std::fs::create_dir_all(fx.repo.join("docs")).unwrap();
            std::fs::write(fx.repo.join("CLAUDE.md"), "@~/.claude/shared/x.md\n").unwrap();
            let y = fx.repo.join("docs/y.md");
            std::fs::write(shared.join("x.md"), format!("@{}\n", y.display())).unwrap();
            std::fs::write(&y, "Project rules.\n").unwrap();
            let full = sparkles_memory_import::scan_with_policy(&fx.req(), &policy);
            let y_graph = (full.files.iter())
                .find(|f| f.path == y)
                .expect("the project file is imported through the user file")
                .graph
                .clone();
            let listed = listed_of(&full);
            let mode = |m: u32| {
                std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(m)).unwrap();
            };
            mode(0o000);
            if std::fs::metadata(shared.join("x.md")).is_ok() {
                // the permission does not bind this user, such as root
                mode(0o755);
                return;
            }
            let scan = sparkles_memory_import::scan_with_policy(&fx.req(), &policy);
            mode(0o755);
            assert!(scan.files.iter().all(|f| f.path != y));
            assert!(
                scan.incomplete_areas.iter().any(|a| y_graph.starts_with(a)),
                "{:?}",
                scan.incomplete_areas
            );
            assert!(
                !gone_sources(&scan, &listed, false, &CachedFiles::new(&Cache::default()))
                    .contains(&y_graph)
            );
            assert!(scan.absence_uncertain(&y_graph, Some("docs/y.md")));
        });
    }

    /// A directory that cannot be listed or searched, or a file that cannot be read,
    /// makes its area incomplete, so neither shortcut skips the sync and the sync
    /// retracts none of its sources.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_directory_hides_no_deletion() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path, m: u32| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        settled(|| {
            let fx = Fixture::new();
            let policy = Policy::from_patterns(fx.patterns.clone());
            fx.write("a.md", "---\nname: Alpha\n---\nFirst.\n");
            fx.write("b.md", "# Beta\nSecond.\n");
            let cache = fx.synced(&policy);
            let full = sparkles_memory_import::scan_with_policy(&fx.req(), &policy);
            assert_eq!(full.files.len(), 2);
            let listed = listed_of(&full);
            let projects = fx.roots.claude.join("projects");
            let a = fx.memdir.join("a.md");
            // the memory directory can be searched but not listed, the projects
            // directory not even searched, and a memory file not read
            for (p, m, files) in [
                (&fx.memdir, 0o111, 0),
                (&projects, 0o000, 0),
                (&a, 0o000, 1),
            ] {
                mode(p, m);
                if std::fs::read_dir(&fx.memdir).is_ok() && std::fs::read(&a).is_ok() {
                    // the permission does not bind this user, such as root
                    mode(p, 0o755);
                    return;
                }
                let scan = sparkles_memory_import::scan_with_policy(&fx.req(), &policy);
                assert_eq!(scan.files.len(), files, "{}", p.display());
                assert!(!scan.incomplete_areas.is_empty(), "{}", p.display());
                assert!(gone_sources(&scan, &listed, false, &CachedFiles::new(&cache)).is_empty());
                assert!(!fx.probe(&policy, &cache), "{}", p.display());
                assert!(!fx.full(&policy, &cache), "{}", p.display());
                mode(p, if m == 0o000 && p == &a { 0o644 } else { 0o755 });
            }
            // readable again, the deletion of a file is found
            std::fs::remove_file(&a).unwrap();
            let scan = sparkles_memory_import::scan_with_policy(&fx.req(), &policy);
            assert!(scan.incomplete_areas.is_empty());
            assert_eq!(
                gone_sources(&scan, &listed, false, &CachedFiles::new(&cache)).len(),
                1
            );
        });
    }

    /// A note synced with `--path` keeps the policy it was recorded under on its own
    /// entry, so a project sync without it that records a new policy leaves the note
    /// read again, not vouched for under the old key.
    #[test]
    fn a_path_note_keeps_no_shortcut_across_a_policy_change() {
        settled(|| {
            let fx = Fixture::new();
            let note = fx.repo.join("notes/n.md");
            std::fs::create_dir_all(note.parent().unwrap()).unwrap();
            std::fs::write(&note, "---\nname: staging-alias\n---\nPort 5433.\n").unwrap();
            let adapters = || vec![Adapter::ClaudeCode, Adapter::Generic];
            let with_note = fx.req_at(&fx.repo, adapters(), vec![note.clone()]);
            let policy = Policy::from_patterns(fx.patterns.clone());
            let mut cache = fx.synced_at(&with_note, &policy);
            assert_eq!(fx.probe_at(&with_note, &policy, &cache), cfg!(unix));

            // a project sync without the note under a policy that changes its key
            let mut patterns = fx.patterns.clone();
            patterns.push(
                sparkles_memory_import::redact::Pattern::new("alias", "staging-alias").unwrap(),
            );
            let strict = Policy::from_patterns(patterns);
            assert!(cache.apply_policy(&strict));
            let project = fx.req_at(&fx.repo, adapters(), vec![]);
            let scan = sparkles_memory_import::scan_with_policy(&project, &strict);
            for f in &scan.files {
                let e = entry(&cache, f);
                cache.files.insert(f.path.display().to_string(), e);
            }
            cache
                .reconciled_areas
                .extend(scan.reconciled_keys().map(str::to_owned));

            let old = cache.files[&note.display().to_string()].graph.clone();
            let now = sparkles_memory_import::scan_with_policy(&with_note, &strict);
            let now = &now.files.iter().find(|f| f.path == note).unwrap().graph;
            assert_ne!(&old, now, "the rule changes the note's key");
            assert!(known_unchanged(&cache)(&note).is_none());
            assert!(!fx.probe_at(&with_note, &strict, &cache));
            assert!(!fx.full_at(&with_note, &strict, &cache));
        });
    }

    /// A policy with known values stores no fingerprint, on the cache or on an entry,
    /// so the cache file gives no digest to test guesses of the values against, and a
    /// sync under such a policy takes no shortcut.
    #[test]
    fn a_policy_with_known_values_stores_no_fingerprint() {
        settled(|| {
            let fx = Fixture::new();
            fx.write("a.md", "---\nname: Alpha\n---\nFirst.\n");
            let policy = Policy::from_patterns(fx.patterns.clone())
                .with_known_values(["hunter2-very-secret-value"], "k");
            let mut cache = fx.synced(&policy);
            cache.version = 3;
            assert!(cache.files.values().all(|e| e.policy.is_none()));
            assert!(known_unchanged(&cache)(&fx.memdir.join("a.md")).is_none());
            assert!(!fx.probe(&policy, &cache));
            let salt = cache.policy.as_ref().unwrap().salt.clone();
            let path = fx.memdir.parent().unwrap().join("cache.json");
            cache.save(&path).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(!text.contains(&policy.fingerprint(salt.as_bytes())));
            assert!(!text.contains("fingerprint"), "{text}");
            // the same policy again cannot show that the policy is unchanged
            let mut cache = Cache::load(&path).unwrap();
            assert!(cache.apply_policy(&policy));
            assert!(cache.reconciled_areas.is_empty());
            // a policy without known values stamps the cache and its entries again
            let plain = Policy::from_patterns(fx.patterns.clone());
            assert!(fx.synced(&plain).files.values().all(|e| e.policy.is_some()));
        });
    }

    fn settled<T>(f: impl FnOnce() -> T) -> T {
        sparkles_memory_import::identity::with_racy_window(std::time::Duration::ZERO, f)
    }

    /// A sync asks the cache before reading: files whose identity it recorded from a
    /// stable read are vouched for, and a changed, new or deleted file sends it to the
    /// full scan.
    #[test]
    fn the_cache_vouches_for_unchanged_files_before_any_read() {
        settled(|| {
            let fx = Fixture::new();
            let policy = Policy::from_patterns(fx.patterns.clone());
            fx.write("a.md", "---\nname: Alpha\n---\nFirst.\n");
            fx.write("b.md", "# Beta\nSecond.\n");
            let cache = fx.synced(&policy);
            assert_eq!(fx.probe(&policy, &cache), cfg!(unix));
            // a file the cache recorded under another graph
            let mut other = fx.synced(&policy);
            other.files.values_mut().next().unwrap().graph = "urn:elsewhere/memory/a".into();
            assert!(!fx.probe(&policy, &other));

            // a changed file
            fx.write("a.md", "---\nname: Alpha\n---\nFirst, edited.\n");
            assert!(!fx.probe(&policy, &cache));
            assert!(!fx.full(&policy, &cache));
            let cache = fx.synced(&policy);
            assert_eq!(fx.probe(&policy, &cache), cfg!(unix));

            // a new file
            fx.write("c.md", "Third.\n");
            assert!(!fx.probe(&policy, &cache));
            let cache = fx.synced(&policy);

            // a deleted file
            std::fs::remove_file(fx.memdir.join("b.md")).unwrap();
            assert!(!fx.probe(&policy, &cache));
            assert!(!fx.full(&policy, &cache));
        });
    }

    /// A read too close to the file's last change records no identity, so the next sync
    /// reads and hashes the file, and a full scan that found it unchanged records the
    /// identity for the sync after it.
    #[test]
    fn a_racy_read_is_hashed_again() {
        let fx = Fixture::new();
        let policy = Policy::from_patterns(fx.patterns.clone());
        fx.write("a.md", "---\nname: Alpha\n---\nFirst.\n");
        let mut cache = fx.synced(&policy);
        assert!(cache.files.values().all(|e| e.identity.is_none()));
        assert!(!fx.probe(&policy, &cache));
        settled(|| {
            let scan = sparkles_memory_import::scan_with_policy(&fx.req(), &policy);
            assert!(unchanged_by_cache(&scan, &cache));
            refresh_identities(&scan, &mut cache);
            assert!(fx.probe(&policy, &cache) == cfg!(unix));
        });
    }

    /// An edit that keeps the length and puts the modification time back still changes
    /// the file's identity, so the probe reads it and the digest finds the edit.
    #[test]
    fn a_same_length_edit_that_keeps_the_mtime_is_found() {
        settled(|| {
            let fx = Fixture::new();
            let policy = Policy::from_patterns(fx.patterns.clone());
            let path = fx.memdir.join("a.md");
            fx.write("a.md", "---\nname: Alpha\n---\nPort 5433.\n");
            let cache = fx.synced(&policy);
            assert!(fx.probe(&policy, &cache) == cfg!(unix));
            let before = std::fs::metadata(&path).unwrap();
            // past the coarsest kernel timestamp tick, which the racy window covers
            // outside tests
            std::thread::sleep(std::time::Duration::from_millis(30));
            fx.write("a.md", "---\nname: Alpha\n---\nPort 5434.\n");
            let f = std::fs::File::options().write(true).open(&path).unwrap();
            f.set_modified(before.modified().unwrap()).unwrap();
            drop(f);
            let after = std::fs::metadata(&path).unwrap();
            assert_eq!(after.len(), before.len());
            assert_eq!(after.modified().unwrap(), before.modified().unwrap());
            assert!(known_unchanged(&cache)(&path).is_none());
            assert!(!fx.probe(&policy, &cache));
            assert!(!fx.full(&policy, &cache));

            // a file replaced by a rename keeps neither inode nor status-change time
            let cache = fx.synced(&policy);
            let tmp = fx.memdir.join("a.tmp");
            std::fs::write(&tmp, "---\nname: Alpha\n---\nPort 5435.\n").unwrap();
            let f = std::fs::File::options().write(true).open(&tmp).unwrap();
            f.set_modified(std::fs::metadata(&path).unwrap().modified().unwrap())
                .unwrap();
            drop(f);
            std::fs::rename(&tmp, &path).unwrap();
            assert!(known_unchanged(&cache)(&path).is_none());
            assert!(!fx.full(&policy, &cache));
        });
    }

    /// A redaction rule that matches a memory's frontmatter name gives the memory
    /// another key, so a new policy revokes the reconciled areas and neither shortcut
    /// keeps the old graph.
    #[test]
    fn a_new_redaction_rule_invalidates_the_shortcuts() {
        settled(|| {
            let fx = Fixture::new();
            let policy = Policy::from_patterns(fx.patterns.clone());
            fx.write("a.md", "---\nname: staging-alias\n---\nPort 5433.\n");
            let mut cache = fx.synced(&policy);
            assert!(fx.probe(&policy, &cache) == cfg!(unix));
            assert!(!cache.apply_policy(&policy));

            let mut patterns = fx.patterns.clone();
            patterns.push(
                sparkles_memory_import::redact::Pattern::new("alias", "staging-alias").unwrap(),
            );
            let strict = Policy::from_patterns(patterns);
            let old = cache.files.values().next().unwrap().graph.clone();
            let scan = sparkles_memory_import::scan_with_policy(&fx.req(), &strict);
            assert_ne!(scan.files[0].graph, old, "the rule changes the key");
            assert!(cache.apply_policy(&strict));
            assert!(cache.reconciled_areas.is_empty());
            assert!(!fx.probe(&strict, &cache));
            assert!(!fx.full(&strict, &cache));
            // a sync under the new policy records the new graph and trusts it again
            let cache = fx.synced(&strict);
            assert_ne!(cache.files.values().next().unwrap().graph, old);
            assert!(fx.probe(&strict, &cache) == cfg!(unix));
            // a known value is part of the policy too
            let mut known = fx.synced(&strict);
            assert!(known.apply_policy(&strict.clone().with_known_values(["hunter2-secret"], "k")));
        });
    }

    /// A recorded file that discovery no longer lists, such as one replaced by a
    /// symbolic link, still exists but needs a sync.
    #[cfg(unix)]
    #[test]
    fn a_file_replaced_by_a_symlink_needs_a_sync() {
        settled(|| {
            let fx = Fixture::new();
            let policy = Policy::from_patterns(fx.patterns.clone());
            fx.write("a.md", "---\nname: Alpha\n---\nFirst.\n");
            fx.write("b.md", "# Beta\nSecond.\n");
            fx.write("MEMORY.md", "- [Alpha](a.md)\n- [Beta](b.md)\n");
            let cache = fx.synced(&policy);
            assert!(fx.probe(&policy, &cache));
            std::fs::rename(fx.memdir.join("a.md"), fx.memdir.join("a.txt")).unwrap();
            std::os::unix::fs::symlink("a.txt", fx.memdir.join("a.md")).unwrap();
            assert!(fx.memdir.join("a.md").exists());
            assert!(!fx.probe(&policy, &cache));
            assert!(!fx.full(&policy, &cache));
        });
    }

    #[test]
    fn a_held_lock_marks_again() {
        let d = tempfile::tempdir().unwrap();
        let l = Lock::take(d.path(), "k").unwrap().unwrap();
        assert!(Lock::take(d.path(), "k").unwrap().is_none());
        assert!(l.again());
        assert!(!l.again());
        drop(l);
        assert!(Lock::take(d.path(), "k").unwrap().is_some());
    }
}

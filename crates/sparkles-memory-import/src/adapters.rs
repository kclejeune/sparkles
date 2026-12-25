//! The adapters of spec C18 §8.10.1 and §8.10.4: which files each reads, and the
//! structural facts each file gives.

use crate::frontmatter;
use crate::identity::{self, FileIdentity, Stable};
use crate::ids::{self, Ctx};
use crate::project::{self, Project};
use crate::redact::{self, Pattern};
use crate::vocab::*;
use crate::{Adapter, Fact, FileImport, FileKind, Harness, MAX_FILE_BYTES, Obj, Scope};
use regex::Regex;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// The most `@path` hops followed from one instruction file, as Claude Code allows.
const MAX_IMPORT_DEPTH: usize = 5;
/// Quotes are cut to this many characters (the limit of `assert_facts`).
const QUOTE_CHARS: usize = 1000;

/// Where the harnesses keep their files.
#[derive(Clone, Debug)]
pub struct Roots {
    pub home: PathBuf,
    /// `CLAUDE_CONFIG_DIR`, else `~/.claude`
    pub claude: PathBuf,
    /// `CODEX_HOME`, else `~/.codex`
    pub codex: PathBuf,
    /// `$GEMINI_CLI_HOME/.gemini`, else `~/.gemini`
    pub gemini: PathBuf,
    /// `~/.cursor`
    pub cursor: PathBuf,
    /// `COPILOT_HOME`, else `~/.copilot`
    pub copilot: PathBuf,
    /// the directory of Claude Code's managed `CLAUDE.md`
    pub managed: PathBuf,
}

impl Roots {
    /// The roots from the environment: `HOME`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
    /// `GEMINI_CLI_HOME` and `COPILOT_HOME`.
    pub fn from_env() -> Roots {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let var = |k: &str| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let managed = var("SPARKLES_CLAUDE_MANAGED_DIR").unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                PathBuf::from("/Library/Application Support/ClaudeCode")
            } else {
                PathBuf::from("/etc/claude-code")
            }
        });
        Roots {
            claude: var("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude")),
            codex: var("CODEX_HOME").unwrap_or_else(|| home.join(".codex")),
            gemini: var("GEMINI_CLI_HOME")
                .map(|h| h.join(".gemini"))
                .unwrap_or_else(|| home.join(".gemini")),
            cursor: home.join(".cursor"),
            copilot: var("COPILOT_HOME").unwrap_or_else(|| home.join(".copilot")),
            managed,
            home,
        }
    }

    /// The transcripts read in each directory for the one a project's `cwd` names.
    const MAX_TRANSCRIPTS: usize = 50;

    /// Claude Code's directory for a project: the path with every character other than a
    /// letter or a digit turned into `-`. The name is computed from the path and never
    /// decoded. When no such directory exists, a transcript whose `cwd` is the project
    /// names it.
    pub fn claude_project_dir(&self, p: &Project) -> Option<PathBuf> {
        self.find_claude_project_dir(p).0
    }

    /// [`Self::claude_project_dir`], and whether the search read every directory it
    /// looked in. A directory it could not read, that holds more transcripts than the
    /// search reads, or with a transcript that names no `cwd` in the lines it reads, may
    /// be the project's. A search that found none and passed over such a directory does
    /// not show that the project has none.
    pub fn find_claude_project_dir(&self, p: &Project) -> (Option<PathBuf>, bool) {
        let projects = self.claude.join("projects");
        let mut complete = true;
        for d in [&p.dir, &p.root] {
            let name: String = d
                .to_string_lossy()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            let cand = projects.join(&name);
            match std::fs::metadata(&cand) {
                Ok(m) if m.is_dir() => return (Some(cand), true),
                Ok(_) => {}
                Err(e) => complete &= absent(&e),
            }
        }
        let want: Vec<String> = [&p.dir, &p.root]
            .iter()
            .map(|d| d.to_string_lossy().into_owned())
            .collect();
        let entries = match std::fs::read_dir(&projects) {
            Ok(rd) => rd,
            Err(e) => return (None, complete && absent(&e)),
        };
        for e in entries {
            let Ok(e) = e else {
                complete = false;
                continue;
            };
            let dir = e.path();
            let files = match std::fs::read_dir(&dir) {
                Ok(files) => files,
                Err(e) => {
                    complete &= absent(&e);
                    continue;
                }
            };
            let mut transcripts = 0;
            for f in files {
                let Ok(f) = f else {
                    complete = false;
                    continue;
                };
                let fp = f.path();
                if fp.extension().is_none_or(|x| x != "jsonl") {
                    continue;
                }
                if transcripts == Self::MAX_TRANSCRIPTS {
                    complete = false;
                    break;
                }
                transcripts += 1;
                match transcript_cwd(&fp) {
                    Ok(Some(c)) if want.contains(&c) => return (Some(dir), true),
                    Ok(_) => {}
                    // a transcript that could not be read may name the project
                    Err(e) => complete &= absent(&e),
                }
            }
        }
        (None, complete)
    }

    /// Whether a path is in one of Claude Code's memory directories.
    pub fn in_claude_memory(&self, path: &Path) -> bool {
        let projects = self.claude.join("projects");
        path.strip_prefix(&projects).is_ok_and(|rest| {
            let mut c = rest.components();
            c.next().is_some() && c.next().is_some_and(|m| m.as_os_str() == "memory")
        })
    }
}

/// The lines of a transcript read for its `cwd`.
const TRANSCRIPT_LINES: usize = 20;

/// The `cwd` of the first lines of a transcript, `None` when the whole transcript names
/// none, or an error when it could not be read or goes on after those lines, which
/// leaves open whether it names the project.
fn transcript_cwd(p: &Path) -> std::io::Result<Option<String>> {
    use std::io::{BufRead, Read};
    let mut r = std::io::BufReader::new(std::fs::File::open(p)?);
    for line in r.by_ref().lines().take(TRANSCRIPT_LINES) {
        let line = line?;
        if let Some(i) = line.find("\"cwd\":\"") {
            let rest = &line[i + 7..];
            let Some(end) = rest.find('"') else {
                return Ok(None);
            };
            return Ok(Some(rest[..end].replace("\\\\", "\\")));
        }
    }
    if r.fill_buf()?.is_empty() {
        Ok(None)
    } else {
        Err(std::io::Error::other(
            "the first lines of the transcript name no cwd",
        ))
    }
}

/// What to scan.
pub struct Request<'a> {
    pub ctx: &'a Ctx,
    pub roots: &'a Roots,
    pub adapters: Vec<Adapter>,
    pub project: Option<Project>,
    /// the user-scope files: `~/.claude/CLAUDE.md`, user rules, `~/.codex/AGENTS.md`,
    /// Codex's memories, the user's `GEMINI.md` and the managed `CLAUDE.md`
    pub user_scope: bool,
    /// Markdown files for the generic adapter
    pub paths: Vec<PathBuf>,
    /// leave out memory files and the index
    pub instructions_only: bool,
    pub patterns: &'a [Pattern],
}

/// A file the scan did not import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub path: PathBuf,
    /// Why the file was skipped, including when redaction refused a linked file.
    pub reason: String,
}

/// The files of one scan.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub files: Vec<FileImport>,
    pub skipped: Vec<Skipped>,
    /// graph prefixes this scan listed in full: a source under one of them without a
    /// file was deleted
    pub areas: Vec<String>,
    /// Prefixes where a redaction refusal prevented the scan from establishing absence.
    pub incomplete_areas: HashSet<String>,
    /// Refused files, keyed by graph area using the same relative paths as readable files.
    pub refused_paths: HashMap<String, HashSet<String>>,
    /// Graphs of refused instructions that status observed, including imports outside the listed areas.
    pub refused_instruction_graphs: HashSet<String>,
    /// Local lookup for formerly unmasked stored paths under the current redaction policy.
    masked_refusal_digests: HashMap<String, HashSet<String>>,
    /// Instruction areas reachable from a parent whose imports could not be read.
    hidden_import_areas: HashSet<String>,
    /// Areas of [`Self::areas`] that this scan listed only in part, with the graphs it
    /// listed in each. Codex reads one instruction file per directory from the
    /// repository's root down to the working directory, so a scan from the root does not
    /// list the files of the directories below it, which a scan from one of those
    /// imported into the same area.
    pub partial_areas: HashMap<String, HashSet<String>>,
    /// The candidate files of each area in [`Self::partial_areas`]: each file by the
    /// digest of its path relative to the project's root, and the files themselves. A
    /// source whose stored path, or whose cached file, is one of these belongs to a
    /// directory the scan listed even when the current redaction policy gives it another
    /// graph.
    partial_paths: HashMap<String, (HashMap<String, PathBuf>, HashSet<PathBuf>)>,
}

impl Scan {
    /// Whether this scan listed the place of `graph`, so that a source with that graph
    /// and no file in the scan was deleted: `graph` is under an area the scan listed in
    /// full, or is one of the graphs it listed in an area it listed in part.
    pub fn lists(&self, graph: &str) -> bool {
        self.areas.iter().any(|a| {
            graph.starts_with(a.as_str())
                && self
                    .partial_areas
                    .get(a)
                    .is_none_or(|listed| listed.contains(graph))
        })
    }

    /// Whether this scan listed the place of a source with `graph`, as [`Self::lists`]
    /// decides, or by the source's own path in an area listed in part
    /// ([`Self::listed_file`]). A source whose path is redacted or unknown and that the
    /// cache does not place keeps only [`Self::lists`].
    pub fn lists_source(
        &self,
        graph: &str,
        stored_path: Option<&str>,
        cached_file: Option<&Path>,
    ) -> bool {
        self.lists(graph) || self.listed_file(graph, stored_path, cached_file).is_some()
    }

    /// The candidate file of an area listed in part that a source with `graph` names,
    /// even when a change of the redaction policy moved that file's graph within the
    /// area. The source's unredacted `stored_path` relative to the project's root names
    /// it when the server has one. A source without a usable stored path is placed by
    /// its key when that key is the digest of a candidate's path, as a policy that
    /// masked the path gave it, and otherwise by its file in the cache, `cached_file`.
    /// The cache never overrides a stored path, since the stored path records the file
    /// that published the graph last, and two paths such as `a.b/AGENTS.md` and
    /// `a/b/AGENTS.md` can share one graph.
    pub fn listed_file(
        &self,
        graph: &str,
        stored_path: Option<&str>,
        cached_file: Option<&Path>,
    ) -> Option<&Path> {
        let stored = stored_path
            .filter(|p| !p.contains("[redacted:"))
            .map(|p| ids::digest(p.as_bytes()));
        self.partial_paths
            .iter()
            .filter(|(area, _)| graph.starts_with(area.as_str()))
            .find_map(|(area, (digests, files))| match &stored {
                Some(d) => digests.get(d).map(PathBuf::as_path),
                None => hashed_path_key(graph, area)
                    .and_then(|d| digests.get(&d))
                    .or_else(|| cached_file.and_then(|f| files.get(f)))
                    .map(PathBuf::as_path),
            })
    }

    /// Whether `graph` lies in an area this scan listed in part, where a source's
    /// stored path, its hashed key or its cached file can place it
    /// ([`Self::listed_file`]).
    pub fn in_partial_area(&self, graph: &str) -> bool {
        self.partial_areas
            .keys()
            .any(|area| graph.starts_with(area.as_str()))
    }

    /// Whether `graph` lies in an area listed in part that this scan could not read in
    /// full, such as one whose instruction file is unreadable. A source that the area's
    /// candidate files place there may then belong to a file the scan did not read.
    pub fn in_incomplete_partial_area(&self, graph: &str) -> bool {
        self.partial_areas
            .keys()
            .any(|area| graph.starts_with(area.as_str()))
            && self
                .incomplete_areas
                .iter()
                .any(|i| graph.starts_with(i.as_str()))
    }

    /// The keys this scan reconciles once a sync compares it with the server: each
    /// area it listed in full, and each graph it listed in an area it listed in part. A
    /// later scan whose keys a reconciliation covered may skip the server, and one that
    /// reaches a graph no scan reconciled may not.
    pub fn reconciled_keys(&self) -> impl Iterator<Item = &str> {
        self.areas
            .iter()
            .flat_map(|a| match self.partial_areas.get(a) {
                Some(listed) => {
                    let mut v: Vec<&str> = listed.iter().map(String::as_str).collect();
                    v.sort_unstable();
                    v
                }
                None => vec![a.as_str()],
            })
    }

    /// Whether a refusal could have hidden the owner of this graph at this path.
    pub fn has_refused_path(&self, graph: &str, rel_path: &str) -> bool {
        self.refused_paths
            .iter()
            .any(|(area, paths)| graph.starts_with(area) && paths.contains(rel_path))
    }

    fn may_hide_imports(&self, graph: &str) -> bool {
        self.hidden_import_areas
            .iter()
            .any(|area| graph.starts_with(area))
    }

    /// Whether an unmasked stored path matches a file refused by this status scan.
    pub fn refused_local_path(&self, graph: &str, path: &str) -> bool {
        self.has_refused_path(graph, path)
            || self.masked_refusal_digests.iter().any(|(area, digests)| {
                graph.starts_with(area) && digests.contains(&ids::digest(path.as_bytes()))
            })
    }

    /// Without a readable candidate, a refused parent may have hidden even a unique path.
    pub fn absence_uncertain(&self, graph: &str, stored_path: Option<&str>) -> bool {
        self.may_hide_imports(graph)
            || self.incomplete_areas.contains(graph)
            || match stored_path.filter(|p| !p.contains("[redacted:")) {
                Some(path) => self.refused_local_path(graph, path),
                None => self
                    .incomplete_areas
                    .iter()
                    .any(|area| graph.starts_with(area)),
            }
    }

    /// A hidden import may have a distinct OS path with the same normalized spelling.
    pub fn hidden_path_collision(&self, graph: &str, path: &str) -> bool {
        (path.contains(char::REPLACEMENT_CHARACTER)
            || (!std::path::is_separator('\\') && path.contains('/')))
            && self.may_hide_imports(graph)
    }
}

/// Run the adapters of `req`.
pub fn scan(req: &Request) -> Scan {
    scan_with_policy(req, &redact::Policy::from_patterns(req.patterns.to_vec()))
}

/// Run the adapters of `req` with a full redaction [`redact::Policy`] instead of
/// `req.patterns`.
pub fn scan_with_policy(req: &Request, policy: &redact::Policy) -> Scan {
    scan_with_project_key(req, policy, None)
}

/// Scan with an optional override for the published identity of the requested project.
pub fn scan_with_project_key(
    req: &Request,
    policy: &redact::Policy,
    project_key: Option<String>,
) -> Scan {
    collect_files(req, policy, project_key, false, None, Carried::default()).0
}

/// Keep every distinct file that could own a source when comparing disk with the server.
pub fn scan_for_status(req: &Request, policy: &redact::Policy, project_key: String) -> Scan {
    collect_files(
        req,
        policy,
        Some(project_key),
        true,
        None,
        Carried::default(),
    )
    .0
}

/// What a caller recorded of a file it imported before: the file's graph when the
/// file's metadata still matches the record, else `None`.
pub type Known<'a> = &'a dyn Fn(&Path) -> Option<String>;

/// The scan of [`scan_with_policy`] when `known` vouches for every file it would import,
/// reading only what discovering the files needs.
///
/// A memory file or an index that `known` vouches for is neither read, hashed nor
/// projected, nor is an instruction file that imports nothing. An instruction file that
/// may import others is read and redacted to follow its `@path` lines, and is not hashed
/// or projected either. `known` vouches for a file when its graph is the one this scan
/// gives it: in full for an instruction file or an index, and up to the area for a
/// memory file, whose key its frontmatter names.
///
/// The scan is `None` as soon as the scan would import a file `known` does not vouch
/// for, a new or changed one, and the caller then makes the full scan with
/// [`scan_carried`], which reuses every file this probe read instead of reading and
/// redacting it again. Otherwise the files carry only their identity (adapter, harness,
/// kind, scope, path and graph, and the key of an instruction file or index) and no
/// text, facts or digests. Files skipped, refused or missing are recorded as the full
/// scan records them, so a file that is gone is absent and the caller finds its deletion
/// by comparing its record with the files.
pub fn scan_unchanged(
    req: &Request,
    policy: &redact::Policy,
    known: Known<'_>,
) -> (Option<Scan>, Carried) {
    let (scan, changed, carried) =
        collect_files(req, policy, None, false, Some(known), Carried::default());
    ((!changed).then_some(scan), carried)
}

/// The scan of [`scan_with_policy`], taking the files a probe of [`scan_unchanged`]
/// with the same request and policy already read from `carried` instead of reading
/// them again.
pub fn scan_carried(req: &Request, policy: &redact::Policy, carried: Carried) -> Scan {
    collect_files(req, policy, None, false, None, carried).0
}

/// The most bytes of file contents a probe of [`scan_unchanged`] carries to the full
/// scan after it. A probe reads at most the instruction files that import others and the
/// first file it finds changed, so this is seldom reached, and the full scan reads again
/// any file the probe did not carry.
pub const CARRIED_BYTES: usize = 8 << 20;

/// The files a probe of [`scan_unchanged`] read, each read once and redacted, for the
/// full scan that follows it, up to [`CARRIED_BYTES`] of them. The cap counts every
/// allocation the copies keep: each kept path, the heap buffers of each read, and the
/// map's whole table, including its unused buckets, at the size it grows to before an
/// insertion that would grow it. A probe that meets many skipped or refused files thus
/// keeps no unbounded copy of the listing.
pub struct Carried {
    reads: HashMap<PathBuf, Loaded>,
    /// the heap bytes of the kept paths and reads ([`Carried::cost`]), without the table
    bytes: usize,
    limit: usize,
}

impl Default for Carried {
    fn default() -> Carried {
        Carried::with_limit(CARRIED_BYTES)
    }
}

/// The control bytes a hash table keeps past its last bucket, with room for the
/// alignment of its control bytes.
const TABLE_TAIL: usize = 32;

impl Carried {
    fn with_limit(limit: usize) -> Carried {
        Carried {
            reads: HashMap::new(),
            bytes: 0,
            limit,
        }
    }

    /// The heap bytes keeping `loaded` at `path` costs outside the table: the read's
    /// buffers ([`Loaded::size`]) and the path's key.
    fn cost(path: &Path, loaded: &Loaded) -> usize {
        loaded.size() + path.as_os_str().len()
    }

    /// The bytes a table that holds `capacity` entries allocates: a power of two of
    /// buckets, at most seven eighths full once it has eight, each with an entry's slot
    /// and a control byte. The estimate is never below the table's allocation.
    fn table_bytes(capacity: usize) -> usize {
        if capacity == 0 {
            return 0;
        }
        let buckets = if capacity < 8 {
            (capacity + 1).next_power_of_two()
        } else {
            (capacity * 8).div_ceil(7).next_power_of_two()
        };
        buckets * (std::mem::size_of::<(PathBuf, Loaded)>() + 1) + TABLE_TAIL
    }

    /// The bytes all kept copies hold, with the table.
    #[cfg(test)]
    fn held(&self) -> usize {
        self.bytes + Carried::table_bytes(self.reads.capacity())
    }

    /// Keep a copy of what the probe read at `path` when it fits the cap with the table
    /// at the size the insertion needs. A read that does not fit is left for the full
    /// scan to read again.
    fn keep(&mut self, path: &Path, loaded: &Loaded) {
        let size = Carried::cost(path, loaded);
        let (len, capacity) = (self.reads.len(), self.reads.capacity());
        // a full table grows to about twice its capacity
        let needed = if len < capacity {
            capacity
        } else {
            (capacity * 2).max(3)
        };
        let fits = |table: usize, bytes: usize| {
            bytes
                .checked_add(size)
                .and_then(|b| b.checked_add(table))
                .is_some_and(|total| total <= self.limit)
        };
        if !fits(Carried::table_bytes(needed), self.bytes) {
            return;
        }
        if len == capacity && self.reads.try_reserve(needed - len).is_err() {
            return;
        }
        if !fits(Carried::table_bytes(self.reads.capacity()), self.bytes) {
            // the table grew past the estimate: keep nothing more
            self.reads.shrink_to_fit();
            return;
        }
        self.bytes += size;
        self.reads.insert(path.to_path_buf(), loaded.clone());
    }
}

fn collect_files(
    req: &Request,
    policy: &redact::Policy,
    project_key: Option<String>,
    keep_collisions: bool,
    known: Option<Known<'_>>,
    carried: Carried,
) -> (Scan, bool, Carried) {
    let mut s = Scanner {
        keep_collisions,
        req,
        policy,
        project_key: req
            .project
            .as_ref()
            .map(|p| project_key.unwrap_or_else(|| p.redacted_key(policy).into_owned())),
        out: Scan::default(),
        seen: HashMap::new(),
        attempted_instructions: HashMap::new(),
        known,
        changed: false,
        carried,
    };
    for a in &req.adapters {
        match a {
            Adapter::ClaudeCode => s.claude_code(),
            Adapter::Codex => s.codex(),
            Adapter::Generic => s.generic(),
            // these read transcripts only, which the command line handles
            Adapter::GeminiCli | Adapter::Cursor | Adapter::Copilot | Adapter::Aider => {}
        }
    }
    let mut areas: Vec<String> = std::mem::take(&mut s.out.areas);
    areas.sort();
    areas.dedup();
    s.out.areas = areas;
    (s.out, s.changed, s.carried)
}

/// A file read and redacted.
#[derive(Clone)]
struct Read {
    bytes: Vec<u8>,
    text: String,
    redactions: Vec<String>,
    edits: Vec<redact::Edit>,
    modified: String,
    identity: Option<FileIdentity>,
}

/// What reading a file gave, before the scan records a skip or a refusal.
#[derive(Clone)]
enum Loaded {
    Skip(&'static str),
    /// Redaction refused the text.
    Refused,
    Read(Read),
}

impl Loaded {
    /// The bytes a copy of this read holds on the heap. A clone allocates each buffer at
    /// its length, so the backing storage of `redactions` counts its `String` headers.
    fn size(&self) -> usize {
        match self {
            Loaded::Skip(_) | Loaded::Refused => 0,
            Loaded::Read(r) => {
                r.bytes.len()
                    + r.text.len()
                    + r.modified.len()
                    + std::mem::size_of_val(r.redactions.as_slice())
                    + r.redactions.iter().map(String::len).sum::<usize>()
                    + std::mem::size_of_val(r.edits.as_slice())
            }
        }
    }
}

struct Scanner<'a> {
    req: &'a Request<'a>,
    policy: &'a redact::Policy,
    project_key: Option<String>,
    out: Scan,
    /// Files already produced for each graph. Imports retain only the first owner.
    seen: HashMap<String, HashSet<PathBuf>>,
    /// Includes refused and discarded paths, which never enter `seen`.
    attempted_instructions: HashMap<String, HashSet<PathBuf>>,
    keep_collisions: bool,
    /// [`scan_unchanged`]'s record of the files imported before
    known: Option<Known<'a>>,
    /// [`scan_unchanged`] met a file `known` does not vouch for, and stops
    changed: bool,
    /// The reads of a probe, which it records and the full scan after it takes.
    carried: Carried,
}

fn rel(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// A path relative to its root as a key: `/` turned into `.`.
fn path_key(rel: &str) -> String {
    rel.replace('/', ".")
}

/// The path digest that a key in `area` stands for when the key is the hex digest that
/// a redaction policy gives a matching path ([`Scanner::path_key`]). A plain key
/// always ends with an instruction file's name, so it is never such a digest.
fn hashed_path_key(graph: &str, area: &str) -> Option<String> {
    let key = graph.strip_prefix(area)?;
    (key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| format!("sha256:{key}"))
}

/// A memory name as Claude Code names files: lower case, spaces turned into `-`.
pub fn norm_name(n: &str) -> String {
    n.trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
}

fn cut(s: &str) -> String {
    if s.chars().count() <= QUOTE_CHARS {
        s.to_string()
    } else {
        s.chars().take(QUOTE_CHARS).collect()
    }
}

fn fact(s: &str, p: &str, o: Obj, quote: Option<&str>) -> Fact {
    Fact {
        s: s.to_string(),
        p: p.to_string(),
        o,
        quote: quote.map(cut).filter(|q| !q.trim().is_empty()),
    }
}

/// Whether an error of a file system call means that the path is not there, as opposed
/// to there but unreadable.
fn absent(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// Markdown files below `dir`, sorted, without following symbolic links, and whether
/// the listing read every directory below `dir`. A directory that is missing is listed
/// in full, and one that could not be read is not.
fn markdown_files(dir: &Path, ext: &[&str]) -> (Vec<PathBuf>, bool) {
    let mut out = Vec::new();
    let mut complete = true;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let rd = match std::fs::read_dir(&d) {
            Ok(rd) => rd,
            Err(e) => {
                complete &= absent(&e);
                continue;
            }
        };
        for e in rd {
            let Ok(e) = e else {
                complete = false;
                continue;
            };
            let Ok(ft) = e.file_type() else {
                complete = false;
                continue;
            };
            let p = e.path();
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file()
                && p.extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| ext.contains(&x))
            {
                out.push(p);
            }
        }
    }
    out.sort();
    (out, complete)
}

/// `[[name]]` links outside code fences, with their lines.
fn wiki_links(body: &str) -> Vec<(String, String)> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[\[([^\]\|#\n]+)(?:[#|][^\]\n]*)?\]\]").expect("regex"));
    let mut out = Vec::new();
    let mut fenced = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        for c in RE.captures_iter(line) {
            out.push((c[1].trim().to_string(), line.trim().to_string()));
        }
    }
    out
}

/// `@path` imports outside code fences, with their lines.
fn at_imports(body: &str) -> Vec<(String, String)> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|\s)@([~./A-Za-z0-9_][^\s`'\x22)]*)").expect("regex"));
    let mut out = Vec::new();
    let mut fenced = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        for c in RE.captures_iter(line) {
            let raw = c[1].trim_end_matches(['.', ',', ';', ':']).to_string();
            if raw.contains('/') || raw.contains('.') || raw.starts_with('~') {
                out.push((raw, line.trim().to_string()));
            }
        }
    }
    out
}

fn mtime(modified: Option<std::time::SystemTime>) -> String {
    let t: chrono::DateTime<chrono::Utc> =
        modified.map(Into::into).unwrap_or_else(chrono::Utc::now);
    t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// A frontmatter time as `xsd:dateTime` when it is one, else as a plain literal.
fn time_obj(s: &str) -> Obj {
    match chrono::DateTime::parse_from_rfc3339(s.trim()) {
        Ok(t) => Obj::typed(
            t.with_timezone(&chrono::Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            XSD_DATETIME,
        ),
        Err(_) => match chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d") {
            Ok(d) => Obj::typed(format!("{d}T00:00:00Z"), XSD_DATETIME),
            Err(_) => Obj::lit(s.trim()),
        },
    }
}

impl Scanner<'_> {
    fn ctx(&self) -> &Ctx {
        self.req.ctx
    }

    fn project_key(&self) -> Option<&str> {
        self.project_key.as_deref()
    }

    fn project_segment(&self) -> String {
        self.project_key()
            .map_or_else(|| "user".to_string(), project::segment_of)
    }

    /// The part of a harness directory included in this listing.
    fn list_area(&mut self, harness: Harness, project_segment: &str) {
        let tail = if self.req.instructions_only {
            "instructions/"
        } else {
            ""
        };
        self.out
            .areas
            .push(self.ctx().graph(harness.segment(), project_segment, tail));
    }

    /// The instruction area of a harness and project segment.
    fn instructions_area(&self, harness: Harness, project_segment: &str) -> String {
        self.ctx()
            .graph(harness.segment(), project_segment, "instructions/")
    }

    /// Whether `path` is a file. A path whose metadata cannot be read for another reason
    /// than its absence, such as one in a directory that cannot be searched, makes
    /// `area` incomplete, so that no file of it counts as deleted.
    fn is_file(&mut self, path: &Path, area: &str) -> bool {
        match std::fs::metadata(path) {
            Ok(m) => m.is_file(),
            Err(e) => {
                if !absent(&e) {
                    self.out.incomplete_areas.insert(area.to_owned());
                }
                false
            }
        }
    }

    /// The Markdown files below `dir` ([`markdown_files`]). A directory below it that
    /// could not be read makes each of `areas` incomplete.
    fn list_files(&mut self, dir: &Path, ext: &[&str], areas: &[&str]) -> Vec<PathBuf> {
        let (files, complete) = markdown_files(dir, ext);
        if !complete {
            self.out
                .incomplete_areas
                .extend(areas.iter().map(|a| (*a).to_owned()));
        }
        files
    }

    /// Read a file: the size limit, UTF-8, the generated marker, then redaction. A probe
    /// keeps what it read in [`Self::carried`], and a full scan takes a carried read
    /// instead of reading the file again.
    fn read(&mut self, path: &Path, rel_path: &str, graph_prefix: &str) -> Option<Read> {
        let loaded = if self.known.is_some() {
            match self.carried.reads.get(path) {
                Some(l) => l.clone(),
                None => {
                    let l = self.load(path);
                    self.carried.keep(path, &l);
                    l
                }
            }
        } else {
            match self.carried.reads.remove(path) {
                Some(l) => l,
                None => self.load(path),
            }
        };
        let skip = |me: &mut Self, reason: &str| {
            me.out.skipped.push(Skipped {
                path: path.to_path_buf(),
                reason: reason.into(),
            });
            None
        };
        match loaded {
            Loaded::Read(r) => Some(r),
            Loaded::Skip(reason) => {
                // A file that is there but cannot be read was not deleted.
                if reason == "unreadable" {
                    self.out.incomplete_areas.insert(graph_prefix.to_owned());
                }
                skip(self, reason)
            }
            Loaded::Refused => {
                let published = self.redact(rel_path).text;
                if self.keep_collisions && published != rel_path {
                    self.out
                        .masked_refusal_digests
                        .entry(graph_prefix.to_owned())
                        .or_default()
                        .insert(ids::digest(rel_path.as_bytes()));
                }
                self.out.incomplete_areas.insert(graph_prefix.to_owned());
                self.out
                    .refused_paths
                    .entry(graph_prefix.to_owned())
                    .or_default()
                    .insert(published);
                skip(self, "redaction-too-large")
            }
        }
    }

    /// Read a file from disk and redact it, recording its identity when the read was
    /// stable.
    fn load(&self, path: &Path) -> Loaded {
        #[cfg(test)]
        tests::READS.with(|r| r.borrow_mut().push(path.to_path_buf()));
        let (modified, bytes, identity) = match identity::read_stable(path, MAX_FILE_BYTES) {
            Stable::Unreadable => return Loaded::Skip("unreadable"),
            Stable::TooLarge => return Loaded::Skip("too-large"),
            Stable::Read(modified, bytes, identity) => (modified, bytes, identity),
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return Loaded::Skip("not-utf8");
        };
        if crate::is_generated(text) {
            return Loaded::Skip("generated");
        }
        let Ok((r, edits)) = self.policy.redact_bounded(
            text,
            MAX_FILE_BYTES as usize,
            || Ok(()),
            || "redaction-too-large",
        ) else {
            return Loaded::Refused;
        };
        Loaded::Read(Read {
            modified: mtime(modified),
            text: r.text,
            redactions: r.names,
            edits,
            bytes,
            identity,
        })
    }

    fn redact(&self, value: &str) -> redact::Redacted {
        self.policy.redact(value)
    }

    fn path_key(&self, path: &str) -> String {
        if self.policy.first_match(path).is_none() {
            path_key(path)
        } else {
            // Keep distinct files distinct without embedding the matched path in their IRIs.
            ids::digest(path.as_bytes())
                .trim_start_matches("sha256:")
                .to_string()
        }
    }

    /// The source's description and the project's facts, which every file's graph has.
    #[allow(clippy::too_many_arguments)]
    fn source_facts(
        &self,
        graph: &str,
        harness: Harness,
        path: &Path,
        rel_path: &str,
        read: &Read,
        with_project: bool,
        facts: &mut Vec<Fact>,
    ) {
        let title = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        facts.push(fact(graph, RDF_TYPE, Obj::Iri(PROV_ENTITY.into()), None));
        facts.push(fact(
            graph,
            DCT_TITLE,
            Obj::lit(self.redact(&title).text),
            None,
        ));
        facts.push(fact(graph, DCT_FORMAT, Obj::lit("text/markdown"), None));
        facts.push(fact(
            graph,
            SPK_CONTENT_DIGEST,
            Obj::lit(ids::digest(&read.bytes)),
            None,
        ));
        facts.push(fact(graph, &mem("harness"), Obj::Iri(harness.iri()), None));
        facts.push(fact(
            graph,
            &mem("filePath"),
            Obj::lit(self.redact(rel_path).text),
            None,
        ));
        facts.push(fact(
            graph,
            DCT_MODIFIED,
            Obj::typed(read.modified.clone(), XSD_DATETIME),
            None,
        ));
        facts.push(fact(
            graph,
            &mem("redactions"),
            Obj::typed(read.redactions.len().to_string(), XSD_INTEGER),
            None,
        ));
        if with_project && let Some(key) = self.project_key() {
            let p = self.ctx().project_iri(key);
            facts.push(fact(graph, &mem("project"), Obj::Iri(p.clone()), None));
            facts.push(fact(&p, RDF_TYPE, Obj::Iri(mem("Project")), None));
            facts.push(fact(&p, RDFS_LABEL, Obj::lit(key), None));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        adapter: Adapter,
        harness: Harness,
        kind: FileKind,
        scope: Option<Scope>,
        path: &Path,
        rel_path: String,
        key: String,
        graph: String,
        entity: Option<String>,
        read: Read,
        body_offset: usize,
        facts: Vec<Fact>,
    ) {
        let paths = self.seen.entry(graph.clone()).or_default();
        if (!self.keep_collisions && !paths.is_empty()) || !paths.insert(path.to_owned()) {
            return;
        }
        let title = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let body = read.bytes.get(body_offset..).unwrap_or(&[]);
        let mut facts = facts;
        for (iri, line) in crate::copies_of(&read.text) {
            facts.push(fact(&graph, &mem("copyOf"), Obj::Iri(iri), Some(&line)));
        }
        let title = self.redact(&title).text;
        let published_path = self.redact(&rel_path).text;
        let local_path_digest = (self.keep_collisions && published_path != rel_path)
            .then(|| ids::digest(rel_path.as_bytes()));
        self.out.files.push(FileImport {
            adapter,
            harness,
            kind,
            scope,
            path: path.to_path_buf(),
            rel_path: published_path,
            local_path_digest,
            key,
            digest: ids::digest(&read.bytes),
            body_digest: ids::digest(body),
            graph,
            entity,
            title,
            redactions: read.redactions,
            facts,
            text: read.text,
            identity: read.identity,
        });
    }

    /// Whether [`scan_unchanged`]'s record vouches for `path` under `graph`, or under a
    /// graph in `area` with `in_area`.
    fn vouched(&self, path: &Path, graph: &str, in_area: bool) -> Option<String> {
        let g = (self.known?)(path)?;
        let ok = if in_area {
            g.len() > graph.len() && g.starts_with(graph)
        } else {
            g == graph
        };
        ok.then_some(g)
    }

    /// A file [`scan_unchanged`] knows unchanged: its identity alone, kept or left out
    /// as [`Self::push`] keeps or leaves out a file that it reads.
    #[allow(clippy::too_many_arguments)]
    fn push_known(
        &mut self,
        adapter: Adapter,
        harness: Harness,
        kind: FileKind,
        scope: Option<Scope>,
        path: &Path,
        key: String,
        graph: String,
    ) {
        let paths = self.seen.entry(graph.clone()).or_default();
        if (!self.keep_collisions && !paths.is_empty()) || !paths.insert(path.to_owned()) {
            return;
        }
        self.out.files.push(FileImport {
            adapter,
            harness,
            kind,
            scope,
            path: path.to_path_buf(),
            rel_path: String::new(),
            local_path_digest: None,
            key,
            digest: String::new(),
            body_digest: String::new(),
            graph,
            entity: None,
            title: String::new(),
            redactions: Vec::new(),
            facts: Vec::new(),
            text: String::new(),
            identity: None,
        });
    }

    /// The offset of the body in the original bytes: the frontmatter's length, which
    /// redaction may have changed in the text but not in the bytes.
    fn body_offset(bytes: &[u8]) -> usize {
        let Ok(t) = std::str::from_utf8(bytes) else {
            return 0;
        };
        let d = frontmatter::parse(t);
        t.len() - d.body.len()
    }

    // ------------------------------------------------------------- memories ------

    /// A memory file: Claude Code's, Codex's generated ones, or a generic one.
    #[allow(clippy::too_many_arguments)]
    fn memory(
        &mut self,
        adapter: Adapter,
        harness: Harness,
        path: &Path,
        rel_path: String,
        project_key: &str,
        project_segment: &str,
        generated: bool,
    ) {
        let area = self
            .ctx()
            .graph(harness.segment(), project_segment, "memory/");
        if self.changed {
            return;
        }
        if let Some(graph) = self.vouched(path, &area, true) {
            let kind = FileKind::Memory;
            self.push_known(adapter, harness, kind, None, path, String::new(), graph);
            return;
        }
        let Some(read) = self.read(path, &rel_path, &area) else {
            return;
        };
        if self.known.is_some() {
            self.changed = true;
            return;
        }
        let doc = frontmatter::parse(&read.text);
        let name = doc
            .scalar("name")
            .or_else(|| doc.scalar("title"))
            .map(|(v, l)| (v.to_string(), l.to_string()));
        let key = match &name {
            Some((n, _)) if !norm_name(n).is_empty() => norm_name(n),
            _ => self.path_key(&rel_path),
        };
        let graph = format!("{area}{}", ids::segment(&key));
        let m = self.ctx().memory_iri(harness.segment(), project_key, &key);
        let mut facts = Vec::new();
        facts.push(fact(&m, RDF_TYPE, Obj::Iri(mem("Memory")), None));
        let kind = doc
            .get_nested("metadata", "type")
            .or_else(|| doc.get("type"))
            .and_then(|e| match &e.value {
                frontmatter::Value::Scalar(s) if !s.is_empty() => Some((s.clone(), e.line.clone())),
                _ => None,
            });
        match &kind {
            Some((k, line)) => {
                let class = match k.as_str() {
                    "user" => Some("UserMemory"),
                    "feedback" => Some("FeedbackMemory"),
                    "project" => Some("ProjectMemory"),
                    "reference" => Some("ReferenceMemory"),
                    "generated" => Some("GeneratedMemory"),
                    _ => None,
                };
                if let Some(c) = class {
                    facts.push(fact(&m, RDF_TYPE, Obj::Iri(mem(c)), Some(line)));
                }
                facts.push(fact(&m, &mem("kind"), Obj::lit(k.clone()), Some(line)));
            }
            None if generated => {
                facts.push(fact(&m, RDF_TYPE, Obj::Iri(mem("GeneratedMemory")), None));
                facts.push(fact(&m, &mem("kind"), Obj::lit("generated"), None));
            }
            None => {}
        }
        if generated && kind.is_some() {
            facts.push(fact(&m, RDF_TYPE, Obj::Iri(mem("GeneratedMemory")), None));
        }
        let label = match &name {
            Some((n, l)) => (n.clone(), Some(l.clone())),
            None => (heading_or_name(doc.body, path, self.policy), None),
        };
        facts.push(fact(&m, RDFS_LABEL, Obj::lit(label.0), label.1.as_deref()));
        if let Some((d, l)) = doc.scalar("description") {
            facts.push(fact(&m, SCHEMA_DESCRIPTION, Obj::lit(d), Some(l)));
        }
        match doc.scalar("modified") {
            Some((t, l)) => facts.push(fact(&m, DCT_MODIFIED, time_obj(t), Some(l))),
            None => facts.push(fact(
                &m,
                DCT_MODIFIED,
                Obj::typed(read.modified.clone(), XSD_DATETIME),
                None,
            )),
        }
        if let Some((globs, l)) = doc.list("globs").or_else(|| doc.list("paths")) {
            for g in globs {
                facts.push(fact(&m, &mem("appliesTo"), Obj::lit(g), Some(l)));
            }
        }
        facts.push(fact(&m, &mem("harness"), Obj::Iri(harness.iri()), None));
        if project_key != "user" {
            facts.push(fact(
                &m,
                &mem("project"),
                Obj::Iri(self.ctx().project_iri(project_key)),
                None,
            ));
        }
        facts.push(fact(
            &m,
            &mem("filePath"),
            Obj::lit(self.redact(&rel_path).text),
            None,
        ));
        facts.push(fact(&m, &mem("file"), Obj::Iri(graph.clone()), None));
        let mut linked = BTreeSet::new();
        for (target, line) in wiki_links(doc.body) {
            let t = self
                .ctx()
                .memory_iri(harness.segment(), project_key, &norm_name(&target));
            if t != m && linked.insert(t.clone()) {
                facts.push(fact(&m, DCT_REFERENCES, Obj::Iri(t), Some(&line)));
            }
        }
        self.source_facts(
            &graph,
            harness,
            path,
            &rel_path,
            &read,
            project_key != "user",
            &mut facts,
        );
        let off = Self::body_offset(&read.bytes);
        self.push(
            adapter,
            harness,
            FileKind::Memory,
            None,
            path,
            rel_path,
            key,
            graph,
            Some(m),
            read,
            off,
            facts,
        );
    }

    /// `MEMORY.md`: each line that links to a memory file gives that memory its position
    /// and the line's text.
    fn index(&mut self, path: &Path, memdir: &Path, project_key: &str, project_segment: &str) {
        static LINK: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\[([^\]]*)\]\(([^)\s]+)\)").expect("regex"));
        let harness = Harness::ClaudeCode;
        let graph = self
            .ctx()
            .graph(harness.segment(), project_segment, "index");
        let rel_path = rel(path, memdir);
        if self.changed {
            return;
        }
        if let Some(graph) = self.vouched(path, &graph, false) {
            let kind = FileKind::Index;
            let a = Adapter::ClaudeCode;
            self.push_known(a, harness, kind, None, path, "index".into(), graph);
            return;
        }
        let Some(read) = self.read(path, &rel_path, &graph) else {
            return;
        };
        if self.known.is_some() {
            self.changed = true;
            return;
        }
        let mut facts = Vec::new();
        let mut position = 0usize;
        let mut done = HashSet::new();
        let keys: std::collections::HashMap<_, _> = self
            .out
            .files
            .iter()
            .filter(|f| f.kind == FileKind::Memory && f.path.starts_with(memdir))
            .map(|f| (f.path.as_path(), f.key.as_str()))
            .collect();
        let original = std::str::from_utf8(&read.bytes).expect("read checked UTF-8");
        let offset = |at| redact::remap_byte_offset(&read.edits, at);
        let mut end = 0;
        for line in original.split_inclusive('\n') {
            let start = end;
            end += line.len();
            let Some(c) = LINK.captures(line) else {
                continue;
            };
            let target = c[2].trim();
            if target.contains("://") || !target.ends_with(".md") {
                continue;
            }
            let file = project::normalize(&memdir.join(target));
            if !file.starts_with(memdir) {
                continue;
            }
            if self
                .out
                .skipped
                .iter()
                .any(|s| s.reason == "redaction-too-large" && s.path == file)
            {
                // A refused target might have had a different imported key. Keep
                // the prior index until the target can be read again.
                self.out.skipped.push(Skipped {
                    path: path.to_path_buf(),
                    reason: "linked-redaction-too-large".into(),
                });
                self.out.incomplete_areas.insert(graph);
                return;
            }
            position += 1;
            let fallback;
            let key = match keys.get(file.as_path()) {
                Some(&key) => key,
                None => {
                    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
                    fallback = if self.policy.first_match(&stem).is_some() {
                        self.path_key(&rel(&file, memdir))
                    } else {
                        norm_name(&stem)
                    };
                    &fallback
                }
            };
            let m = self.ctx().memory_iri(harness.segment(), project_key, key);
            if !done.insert(m.clone()) {
                continue;
            }
            let m0 = c.get(0).expect("group 0");
            let quote = read.text[offset(start)..offset(end)].trim();
            let text = read.text[offset(start + m0.end())..offset(end)]
                .trim()
                .trim_start_matches(['—', '–', '-', ':'])
                .trim();
            facts.push(fact(
                &m,
                &mem("indexPosition"),
                Obj::typed(position.to_string(), XSD_INTEGER),
                Some(quote),
            ));
            if !text.is_empty() {
                facts.push(fact(&m, &mem("indexText"), Obj::lit(text), Some(quote)));
            }
        }
        self.source_facts(&graph, harness, path, &rel_path, &read, true, &mut facts);
        self.push(
            Adapter::ClaudeCode,
            harness,
            FileKind::Index,
            None,
            path,
            rel_path,
            "index".into(),
            graph,
            None,
            read,
            0,
            facts,
        );
    }

    // --------------------------------------------------------- instructions ------

    /// An instruction file, and with `at_imports` the files its `@path` lines import,
    /// breadth first up to [`MAX_IMPORT_DEPTH`] hops.
    #[allow(clippy::too_many_arguments)]
    fn instructions(
        &mut self,
        adapter: Adapter,
        harness: Harness,
        scope: Scope,
        user_area: bool,
        path: &Path,
        root: &Path,
        key_prefix: &str,
        follow_imports: bool,
    ) {
        let user = user_area;
        let mut queue: VecDeque<(PathBuf, Scope, bool, PathBuf, String, usize)> = VecDeque::new();
        queue.push_back((
            path.to_path_buf(),
            scope,
            user,
            root.to_path_buf(),
            key_prefix.to_string(),
            0,
        ));
        while let Some((path, scope, user, root, key_prefix, depth)) = queue.pop_front() {
            if self.changed {
                return;
            }
            let project_key = if user {
                "user".to_string()
            } else {
                self.project_key().unwrap_or("user").to_string()
            };
            let project_segment = if user {
                "user".to_string()
            } else {
                self.project_segment()
            };
            let rel_path = rel(&path, &root);
            let key = format!("{key_prefix}{}", self.path_key(&rel_path));
            let area = self
                .ctx()
                .graph(harness.segment(), &project_segment, "instructions/");
            let graph = format!("{area}{}", ids::segment(&key));
            if !self
                .attempted_instructions
                .entry(graph.clone())
                .or_default()
                .insert(path.clone())
            {
                continue;
            }
            let vouched = self
                .known
                .map(|_| self.vouched(&path, &graph, false).is_some());
            if vouched == Some(true) && !follow_imports {
                let kind = FileKind::Instructions;
                self.push_known(adapter, harness, kind, Some(scope), &path, key, graph);
                continue;
            }
            let Some(read) = self.read(&path, &rel_path, &area) else {
                // A refused or unreadable file can hide imports in either instruction
                // scope.
                let reason = self.out.skipped.last().map(|s| s.reason.as_str());
                let refused = reason == Some("redaction-too-large");
                if refused && self.keep_collisions {
                    // Status can recognize an observed import outside its listed areas.
                    // Ownership still depends on the path because instruction keys can collide.
                    self.out.refused_instruction_graphs.insert(graph);
                }
                if follow_imports && (refused || reason == Some("unreadable")) {
                    self.hide_imports(harness);
                }
                continue;
            };
            if vouched == Some(false) {
                self.changed = true;
                return;
            }
            // Read distinct paths even when sync will keep only the first graph.
            // A refusal on a colliding path affects whether the first can be synced.
            if !self.keep_collisions && self.seen.contains_key(&graph) {
                continue;
            }
            let doc = frontmatter::parse(&read.text);
            if vouched == Some(true) {
                // unchanged: only the files it imports, which may have changed
                let base_dir = path.parent().unwrap_or(&root).to_path_buf();
                for (raw, _) in at_imports(doc.body) {
                    if let Some((t, tscope, tuser, troot, tprefix)) =
                        self.resolve_import(&raw, &base_dir)
                        && depth < MAX_IMPORT_DEPTH
                        && self.import_is_file(&t, harness)
                    {
                        queue.push_back((t, tscope, tuser, troot, tprefix, depth + 1));
                    }
                }
                let kind = FileKind::Instructions;
                self.push_known(adapter, harness, kind, Some(scope), &path, key, graph);
                continue;
            }
            let i = self
                .ctx()
                .instructions_iri(harness.segment(), &project_key, &key);
            let mut facts = vec![
                fact(&i, RDF_TYPE, Obj::Iri(mem("Instructions")), None),
                fact(&i, RDFS_LABEL, Obj::lit(self.redact(&rel_path).text), None),
                fact(&i, &mem("scope"), Obj::Iri(scope.iri()), None),
                fact(&i, &mem("harness"), Obj::Iri(harness.iri()), None),
                fact(
                    &i,
                    &mem("filePath"),
                    Obj::lit(self.redact(&rel_path).text),
                    None,
                ),
                fact(&i, &mem("file"), Obj::Iri(graph.clone()), None),
            ];
            if !user && let Some(k) = self.project_key() {
                facts.push(fact(
                    &i,
                    &mem("project"),
                    Obj::Iri(self.ctx().project_iri(k)),
                    None,
                ));
            }
            if let Some((d, l)) = doc.scalar("description") {
                facts.push(fact(&i, SCHEMA_DESCRIPTION, Obj::lit(d), Some(l)));
            }
            if let Some((globs, l)) = doc.list("paths").or_else(|| doc.list("globs")) {
                for g in globs {
                    facts.push(fact(&i, &mem("appliesTo"), Obj::lit(g), Some(l)));
                }
            }
            if let Some((v, l)) = doc.scalar("alwaysApply") {
                let b = matches!(v.to_ascii_lowercase().as_str(), "true" | "yes");
                facts.push(fact(
                    &i,
                    &mem("alwaysApply"),
                    Obj::typed(b.to_string(), XSD_BOOLEAN),
                    Some(l),
                ));
            }
            if follow_imports {
                let base_dir = path.parent().unwrap_or(&root).to_path_buf();
                for (raw, line) in at_imports(doc.body) {
                    let target = self.resolve_import(&raw, &base_dir);
                    let iri = match target {
                        Some((t, tscope, tuser, troot, tprefix)) => {
                            let tkey = format!("{tprefix}{}", self.path_key(&rel(&t, &troot)));
                            let pk = if tuser {
                                "user".to_string()
                            } else {
                                self.project_key().unwrap_or("user").to_string()
                            };
                            let iri = self.ctx().instructions_iri(harness.segment(), &pk, &tkey);
                            if depth < MAX_IMPORT_DEPTH && self.import_is_file(&t, harness) {
                                queue.push_back((t, tscope, tuser, troot, tprefix, depth + 1));
                            }
                            iri
                        }
                        // not followed: outside the project and the user directory
                        None => self
                            .ctx()
                            .dangling_iri(harness.segment(), &project_key, &raw),
                    };
                    if iri != i {
                        facts.push(fact(&i, &mem("imports"), Obj::Iri(iri), Some(&line)));
                    }
                }
            }
            self.source_facts(&graph, harness, &path, &rel_path, &read, !user, &mut facts);
            let off = Self::body_offset(&read.bytes);
            self.push(
                adapter,
                harness,
                FileKind::Instructions,
                Some(scope),
                &path,
                rel_path,
                key,
                graph,
                Some(i),
                read,
                off,
                facts,
            );
        }
    }

    /// Whether an import's target is a file. When that cannot be told, such as for a
    /// target in a directory that cannot be searched, the target may import files of
    /// either instruction scope, so both are incomplete ([`Self::hide_imports`]).
    fn import_is_file(&mut self, target: &Path, harness: Harness) -> bool {
        match std::fs::metadata(target) {
            Ok(m) => m.is_file(),
            Err(e) => {
                if !absent(&e) {
                    self.hide_imports(harness);
                }
                false
            }
        }
    }

    /// Mark both instruction scopes of `harness` incomplete and reachable from a file
    /// whose imports could not be read. A file of either scope may import files of the
    /// other, so a file that could not be found, read or redacted may hide the imports
    /// of both, and no source of either counts as deleted.
    fn hide_imports(&mut self, harness: Harness) {
        let areas = [
            self.instructions_area(harness, "user"),
            self.instructions_area(harness, &self.project_segment()),
        ];
        self.out.incomplete_areas.extend(areas.iter().cloned());
        self.out.hidden_import_areas.extend(areas);
    }

    /// Where an `@path` import leads, when it is inside the project or the harness's user
    /// directory: the file, its scope, the root its key is relative to and the key's
    /// prefix. The check is lexical and, for a file that exists, also on its real path,
    /// so a symbolic link cannot lead outside.
    fn resolve_import(
        &self,
        raw: &str,
        base: &Path,
    ) -> Option<(PathBuf, Scope, bool, PathBuf, String)> {
        let roots = self.req.roots;
        let p = if let Some(r) = raw.strip_prefix("~/") {
            roots.home.join(r)
        } else if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            base.join(raw)
        };
        let p = project::normalize(&p);
        let real = std::fs::canonicalize(&p).ok();
        let inside = |root: &Path| {
            let root = project::normalize(root);
            let real_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
            p.starts_with(&root) && real.as_ref().is_none_or(|r| r.starts_with(&real_root))
        };
        if let Some(pr) = &self.req.project
            && inside(&pr.root)
        {
            return Some((p, Scope::Project, false, pr.root.clone(), String::new()));
        }
        if inside(&roots.claude) {
            return Some((p, Scope::User, true, roots.claude.clone(), String::new()));
        }
        None
    }

    // ------------------------------------------------------------- adapters ------

    fn claude_code(&mut self) {
        let roots = self.req.roots.clone();
        if let Some(project) = self.req.project.clone() {
            let key = self.project_key().expect("project key").to_string();
            let seg = self.project_segment();
            self.list_area(Harness::ClaudeCode, &seg);
            let instructions = self.instructions_area(Harness::ClaudeCode, &seg);
            if !self.req.instructions_only {
                let harness = Harness::ClaudeCode.segment();
                let memories = [
                    self.ctx().graph(harness, &seg, "memory/"),
                    self.ctx().graph(harness, &seg, "index"),
                ];
                let memories = [memories[0].as_str(), memories[1].as_str()];
                let (pdir, complete) = roots.find_claude_project_dir(&project);
                if !complete {
                    self.out
                        .incomplete_areas
                        .extend(memories.iter().map(|a| (*a).to_owned()));
                }
                let memdir = pdir.map(|d| d.join("memory"));
                let files = match &memdir {
                    Some(memdir) => self.list_files(memdir, &["md"], &memories),
                    None => Vec::new(),
                };
                let memdir = memdir.unwrap_or_default();
                let mut index = None;
                for f in files {
                    let r = rel(&f, &memdir);
                    if r == "MEMORY.md" {
                        index = Some(f);
                        continue;
                    }
                    self.memory(
                        Adapter::ClaudeCode,
                        Harness::ClaudeCode,
                        &f,
                        r,
                        &key,
                        &seg,
                        false,
                    );
                }
                if let Some(index) = index {
                    self.index(&index, &memdir, &key, &seg);
                }
            }
            let root = project.root.clone();
            let files: Vec<(PathBuf, Scope)> = [
                (root.join("CLAUDE.md"), Scope::Project),
                (root.join(".claude/CLAUDE.md"), Scope::Project),
                (root.join("CLAUDE.local.md"), Scope::Local),
            ]
            .into_iter()
            .chain(
                self.list_files(&root.join(".claude/rules"), &["md"], &[&instructions])
                    .into_iter()
                    .map(|f| (f, Scope::Rule)),
            )
            .collect();
            for (f, scope) in files {
                if self.is_file(&f, &instructions) {
                    self.instructions(
                        Adapter::ClaudeCode,
                        Harness::ClaudeCode,
                        scope,
                        false,
                        &f,
                        &root,
                        "",
                        true,
                    );
                }
            }
        }
        if self.req.user_scope {
            self.list_area(Harness::ClaudeCode, "user");
            let instructions = self.instructions_area(Harness::ClaudeCode, "user");
            let user: Vec<(PathBuf, Scope, PathBuf, &str)> = [(
                roots.claude.join("CLAUDE.md"),
                Scope::User,
                roots.claude.clone(),
                "",
            )]
            .into_iter()
            .chain(
                self.list_files(&roots.claude.join("rules"), &["md"], &[&instructions])
                    .into_iter()
                    .map(|f| (f, Scope::Rule, roots.claude.clone(), "")),
            )
            .chain([(
                roots.managed.join("CLAUDE.md"),
                Scope::Managed,
                roots.managed.clone(),
                "managed.",
            )])
            .collect();
            for (f, scope, root, prefix) in user {
                if self.is_file(&f, &instructions) {
                    self.instructions(
                        Adapter::ClaudeCode,
                        Harness::ClaudeCode,
                        scope,
                        true,
                        &f,
                        &root,
                        prefix,
                        true,
                    );
                }
            }
        }
    }

    fn codex(&mut self) {
        let roots = self.req.roots.clone();
        if let Some(project) = self.req.project.clone() {
            let area = self.instructions_area(Harness::Codex, &self.project_segment());
            self.out.areas.push(area.clone());
            // one file per directory, from the repository's root down to the project's
            let mut dirs = vec![project.dir.clone()];
            let mut d = project.dir.as_path();
            while d != project.root {
                match d.parent() {
                    Some(p) if p.starts_with(&project.root) => {
                        dirs.push(p.to_path_buf());
                        d = p;
                    }
                    _ => break,
                }
            }
            dirs.reverse();
            // Only these directories are listed, so only their files' graphs are: a
            // scan from the root leaves alone the files a scan from below imported.
            let mut listed = HashSet::new();
            let mut digests = HashMap::new();
            let mut files = HashSet::new();
            for dir in &dirs {
                for name in ["AGENTS.override.md", "AGENTS.md"] {
                    let file = dir.join(name);
                    let rel_path = rel(&file, &project.root);
                    let key = self.path_key(&rel_path);
                    listed.insert(format!("{area}{}", ids::segment(&key)));
                    digests.insert(ids::digest(rel_path.as_bytes()), file.clone());
                    files.insert(file);
                }
            }
            self.out
                .partial_areas
                .entry(area.clone())
                .or_default()
                .extend(listed);
            let paths = self.out.partial_paths.entry(area.clone()).or_default();
            paths.0.extend(digests);
            paths.1.extend(files);
            for dir in dirs {
                let f = [dir.join("AGENTS.override.md"), dir.join("AGENTS.md")]
                    .into_iter()
                    .find(|f| self.is_file(f, &area));
                if let Some(f) = f {
                    self.instructions(
                        Adapter::Codex,
                        Harness::Codex,
                        Scope::Project,
                        false,
                        &f,
                        &project.root,
                        "",
                        false,
                    );
                }
            }
        }
        if self.req.user_scope {
            self.list_area(Harness::Codex, "user");
            let area = self.instructions_area(Harness::Codex, "user");
            if let Some(f) = [
                roots.codex.join("AGENTS.override.md"),
                roots.codex.join("AGENTS.md"),
            ]
            .into_iter()
            .find(|f| self.is_file(f, &area))
            {
                self.instructions(
                    Adapter::Codex,
                    Harness::Codex,
                    Scope::User,
                    true,
                    &f,
                    &roots.codex,
                    "",
                    false,
                );
            }
            // Codex's generated memories: read-only, through the generic reading
            if !self.req.instructions_only {
                let memdir = roots.codex.join("memories");
                let memories = self
                    .ctx()
                    .graph(Harness::Codex.segment(), "user", "memory/");
                for f in self.list_files(&memdir, &["md", "txt"], &[&memories]) {
                    let r = rel(&f, &memdir);
                    self.memory(
                        Adapter::Generic,
                        Harness::Codex,
                        &f,
                        r,
                        "user",
                        "user",
                        true,
                    );
                }
            }
        }
    }

    fn generic(&mut self) {
        let roots = self.req.roots.clone();
        if let Some(project) = self.req.project.as_ref() {
            let root = project.root.clone();
            let seg = self.project_segment();
            for h in [Harness::GeminiCli, Harness::Cursor, Harness::Generic] {
                let area = self.instructions_area(h, &seg);
                self.out.areas.push(area);
            }
            let mut files: Vec<(PathBuf, Harness, Scope)> = vec![
                (root.join("GEMINI.md"), Harness::GeminiCli, Scope::Project),
                (root.join(".cursorrules"), Harness::Cursor, Scope::Project),
                (
                    root.join(".github/copilot-instructions.md"),
                    Harness::Generic,
                    Scope::Project,
                ),
            ];
            let cursor = self.instructions_area(Harness::Cursor, &seg);
            for f in self.list_files(&root.join(".cursor/rules"), &["mdc", "md"], &[&cursor]) {
                files.push((f, Harness::Cursor, Scope::Rule));
            }
            for (f, h, scope) in files {
                let area = self.instructions_area(h, &seg);
                if self.is_file(&f, &area) {
                    self.instructions(Adapter::Generic, h, scope, false, &f, &root, "", false);
                }
            }
        }
        if self.req.user_scope {
            let area = self.instructions_area(Harness::GeminiCli, "user");
            self.out.areas.push(area.clone());
            let f = roots.gemini.join("GEMINI.md");
            if self.is_file(&f, &area) {
                self.instructions(
                    Adapter::Generic,
                    Harness::GeminiCli,
                    Scope::User,
                    true,
                    &f,
                    &roots.gemini,
                    "",
                    false,
                );
            }
        }
        // files named on the command line
        for p in self.req.paths.clone() {
            let p = project::absolute(&p);
            let (root, pk, seg) = match &self.req.project {
                Some(pr) if p.starts_with(&pr.root) => (
                    pr.root.clone(),
                    self.project_key().expect("project key").to_string(),
                    self.project_segment(),
                ),
                _ => (
                    p.parent().map(Path::to_path_buf).unwrap_or_default(),
                    "user".to_string(),
                    "user".to_string(),
                ),
            };
            if !p.is_file() {
                self.out.skipped.push(Skipped {
                    path: p,
                    reason: "unreadable".into(),
                });
                continue;
            }
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let known = matches!(
                name.as_str(),
                "GEMINI.md"
                    | "AGENTS.md"
                    | "CLAUDE.md"
                    | ".cursorrules"
                    | "copilot-instructions.md"
            ) || name.ends_with(".mdc");
            if known {
                let scope = if pk == "user" {
                    Scope::User
                } else {
                    Scope::Project
                };
                self.instructions(
                    Adapter::Generic,
                    Harness::Generic,
                    scope,
                    pk == "user",
                    &p,
                    &root,
                    "",
                    false,
                );
            } else {
                let r = rel(&p, &root);
                self.memory(Adapter::Generic, Harness::Generic, &p, r, &pk, &seg, false);
            }
        }
    }
}

/// A file's label when its frontmatter has no name: its first heading, else its name.
fn heading_or_name(body: &str, path: &Path, policy: &redact::Policy) -> String {
    body.lines()
        .find_map(|l| {
            let t = l.trim_start();
            t.starts_with('#')
                .then(|| t.trim_start_matches('#').trim().to_string())
                .filter(|h| !h.is_empty())
        })
        .unwrap_or_else(|| {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            policy.redact(&stem).text
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// The files `Scanner::read` read on this thread.
        pub(super) static READS: std::cell::RefCell<Vec<PathBuf>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// The limit of the search counts transcripts, and a directory it cuts short leaves
    /// the search incomplete.
    #[test]
    fn a_project_search_that_stops_early_is_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("src/shop");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let roots = Roots {
            claude: home.join(".claude"),
            codex: home.join(".codex"),
            gemini: home.join(".gemini"),
            cursor: home.join(".cursor"),
            copilot: home.join(".copilot"),
            managed: dir.path().join("etc/claude-code"),
            home: home.clone(),
        };
        let p = Project::of(&repo);
        let renamed = home.join(".claude/projects/renamed");
        // files that are not transcripts do not count
        for i in 0..200 {
            write(&renamed.join(format!("{i}.txt")), "x");
        }
        let cwd = serde_json::to_string(&p.dir.to_string_lossy()).unwrap();
        let t = renamed.join("t.jsonl");
        write(&t, &format!("{{\"cwd\":{cwd}}}\n"));
        assert_eq!(
            roots.find_claude_project_dir(&p),
            (Some(renamed.clone()), true)
        );
        std::fs::remove_file(&t).unwrap();
        assert_eq!(roots.find_claude_project_dir(&p), (None, true));
        // more transcripts than are read may name the project
        for i in 0..50 {
            write(
                &renamed.join(format!("{i}.jsonl")),
                "{\"cwd\":\"/other\"}\n",
            );
        }
        assert_eq!(roots.find_claude_project_dir(&p), (None, true));
        write(&renamed.join("50.jsonl"), "{\"cwd\":\"/other\"}\n");
        assert_eq!(roots.find_claude_project_dir(&p), (None, false));
        // a transcript that names the project after the lines that are read
        std::fs::remove_dir_all(&renamed).unwrap();
        let head = "{\"type\":\"summary\"}\n".repeat(20);
        write(&t, &head);
        assert_eq!(roots.find_claude_project_dir(&p), (None, true));
        write(&t, &format!("{head}{{\"cwd\":{cwd}}}\n"));
        assert_eq!(roots.find_claude_project_dir(&p), (None, false));
    }

    /// A project directory that only a transcript's `cwd` names: a transcript that
    /// cannot be read leaves the search incomplete, since it may name the project.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_transcript_leaves_the_project_search_incomplete() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("src/shop");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let roots = Roots {
            claude: home.join(".claude"),
            codex: home.join(".codex"),
            gemini: home.join(".gemini"),
            cursor: home.join(".cursor"),
            copilot: home.join(".copilot"),
            managed: dir.path().join("etc/claude-code"),
            home: home.clone(),
        };
        let project = Project::of(&repo);
        let pdir = roots.claude.join("projects/renamed-project");
        let transcript = pdir.join("t.jsonl");
        let cwd = serde_json::to_string(&project.dir.to_string_lossy()).unwrap();
        write(&transcript, &format!("{{\"cwd\":{cwd}}}\n"));
        assert_eq!(
            roots.find_claude_project_dir(&project),
            (Some(pdir.clone()), true)
        );
        std::fs::set_permissions(&transcript, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&transcript).is_ok() {
            // the permission does not bind this user, such as root
            return;
        }
        assert_eq!(roots.find_claude_project_dir(&project), (None, false));
        std::fs::set_permissions(&transcript, std::fs::Permissions::from_mode(0o644)).unwrap();
        // a transcript of another project is a nonmatch, and the search is complete
        write(&transcript, "{\"cwd\":\"/elsewhere\"}\n");
        assert_eq!(roots.find_claude_project_dir(&project), (None, true));
        assert!(matches!(transcript_cwd(&transcript), Ok(Some(c)) if c == "/elsewhere"));
        assert!(transcript_cwd(&pdir.join("missing.jsonl")).is_err());
    }

    /// Each imported file's graph and metadata, as a caller records them.
    type Record = HashMap<PathBuf, (String, Option<(std::time::SystemTime, u64)>)>;

    fn stamp(p: &Path) -> Option<(std::time::SystemTime, u64)> {
        let m = std::fs::metadata(p).ok()?;
        Some((m.modified().ok()?, m.len()))
    }

    /// A probe reads no memory file, index or instruction file that imports nothing
    /// while the record vouches for them, gives the full scan's graphs, and gives up on
    /// a changed, new or newly imported file.
    #[test]
    fn a_probe_reads_only_what_discovery_needs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("src/shop");
        write(
            &repo.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:acme/shop.git\n",
        );
        let roots = Roots {
            claude: home.join(".claude"),
            codex: home.join(".codex"),
            gemini: home.join(".gemini"),
            cursor: home.join(".cursor"),
            copilot: home.join(".copilot"),
            managed: dir.path().join("etc/claude-code"),
            home: home.clone(),
        };
        let project = Project::of(&repo);
        let name: String = project
            .dir
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let memdir = roots.claude.join("projects").join(name).join("memory");
        write(
            &memdir.join("a.md"),
            "---\nname: Staging DB\n---\nPort 5433.\n",
        );
        write(&memdir.join("b.md"), "# Deploy\nRun the checklist.\n");
        write(
            &memdir.join("MEMORY.md"),
            "- [Staging](a.md) — port\n- [Deploy](b.md)\n",
        );
        write(
            &repo.join("CLAUDE.md"),
            "Use pnpm.\n@docs/testing.md\n@docs/later.md\n",
        );
        write(&repo.join("docs/testing.md"), "Run `pnpm test`.\n");
        write(&repo.join("AGENTS.md"), "Codex: use pnpm.\n");
        let ctx = Ctx {
            base: "https://example.org/memory/import/".into(),
            principal: "ana".into(),
            dataset_id: uuid::Uuid::nil(),
        };
        let patterns = redact::builtin();
        let req = Request {
            ctx: &ctx,
            roots: &roots,
            adapters: vec![Adapter::ClaudeCode, Adapter::Codex],
            project: Some(project),
            user_scope: false,
            paths: vec![],
            instructions_only: false,
            patterns: &patterns,
        };
        let policy = redact::Policy::from_patterns(redact::builtin());
        let identity = |s: &Scan| -> BTreeSet<(PathBuf, String, &'static str)> {
            s.files
                .iter()
                .map(|f| (f.path.clone(), f.graph.clone(), f.kind.name()))
                .collect()
        };
        // the record of an import: each file's graph and metadata
        let record = |s: &Scan| -> Record {
            s.files
                .iter()
                .map(|f| (f.path.clone(), (f.graph.clone(), stamp(&f.path))))
                .collect()
        };
        let probe = |rec: &Record| {
            READS.with(|r| r.borrow_mut().clear());
            let known = |p: &Path| {
                rec.get(p)
                    .filter(|(_, st)| st.is_some() && *st == stamp(p))
                    .map(|(g, _)| g.clone())
            };
            let (out, carried) = scan_unchanged(&req, &policy, &known);
            (out, READS.with(|r| r.borrow().clone()), carried)
        };

        let full = scan_with_policy(&req, &policy);
        assert_eq!(full.files.len(), 6, "{:?}", identity(&full));
        let rec = record(&full);
        let (unchanged, read, _) = probe(&rec);
        let unchanged = unchanged.expect("nothing changed");
        assert_eq!(identity(&unchanged), identity(&full));
        assert_eq!(unchanged.areas, full.areas);
        assert!(unchanged.incomplete_areas.is_empty());
        // only the instruction files that follow imports were read
        assert_eq!(
            read.iter().cloned().collect::<BTreeSet<_>>(),
            [repo.join("CLAUDE.md"), repo.join("docs/testing.md")]
                .into_iter()
                .collect(),
        );
        assert!(
            unchanged
                .files
                .iter()
                .all(|f| f.facts.is_empty() && f.digest.is_empty())
        );

        // a changed memory file, read at once, and not again by the full scan
        write(&memdir.join("b.md"), "# Deploy\nRun the checklist twice.\n");
        let (out, read, carried) = probe(&rec);
        assert!(out.is_none());
        assert!(read.contains(&memdir.join("b.md")));
        READS.with(|r| r.borrow_mut().clear());
        let full = scan_carried(&req, &policy, carried);
        let reread = READS.with(|r| r.borrow().clone());
        for p in &read {
            assert!(!reread.contains(p), "{} read twice", p.display());
        }
        let fresh = scan_with_policy(&req, &policy);
        let digests = |s: &Scan| -> BTreeSet<(PathBuf, String, String)> {
            s.files
                .iter()
                .map(|f| (f.path.clone(), f.graph.clone(), f.digest.clone()))
                .collect()
        };
        assert_eq!(digests(&full), digests(&fresh));
        let rec = record(&scan_with_policy(&req, &policy));
        assert!(probe(&rec).0.is_some());

        // a metadata change alone counts as a change
        let f = std::fs::File::options()
            .write(true)
            .open(memdir.join("a.md"))
            .unwrap();
        f.set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(7))
            .unwrap();
        drop(f);
        assert!(probe(&rec).0.is_none());
        let rec = record(&scan_with_policy(&req, &policy));

        // a new memory file
        write(&memdir.join("c.md"), "A new note.\n");
        assert!(probe(&rec).0.is_none());
        let rec = record(&scan_with_policy(&req, &policy));
        assert!(probe(&rec).0.is_some());

        // a file an unchanged instruction file names appears
        write(&repo.join("docs/later.md"), "Later notes.\n");
        let (out, read, _) = probe(&rec);
        assert!(out.is_none());
        assert!(read.contains(&repo.join("docs/later.md")));
        let rec = record(&scan_with_policy(&req, &policy));

        // a deleted file is absent from the probe, which the caller compares with its
        // record
        std::fs::remove_file(memdir.join("c.md")).unwrap();
        let (out, read, _) = probe(&rec);
        let out = out.expect("a deletion reads nothing new");
        assert!(out.files.iter().all(|f| f.path != memdir.join("c.md")));
        assert_eq!(out.files.len() + 1, rec.len());
        assert!(!read.iter().any(|p| p.starts_with(&memdir)));

        // a record under another graph is not vouched for
        let mut moved = rec.clone();
        moved
            .get_mut(&repo.join("AGENTS.md"))
            .unwrap()
            .0
            .push_str("-old");
        assert!(probe(&moved).0.is_none());
    }

    /// A probe carries at most its cap of what it read, and the full scan after it reads
    /// again from disk each file the probe did not carry.
    #[test]
    fn a_probe_carries_at_most_its_cap() {
        let read = |n: usize| {
            Loaded::Read(Read {
                bytes: vec![b'x'; n],
                text: "x".repeat(n),
                redactions: Vec::new(),
                edits: Vec::new(),
                modified: String::new(),
                identity: None,
            })
        };
        assert_eq!(Carried::cost(Path::new("/a"), &read(30)), 60 + 2);
        // a copy's redaction names hold their headers as well as their bytes
        let mut named = read(30);
        if let Loaded::Read(r) = &mut named {
            r.redactions = vec!["github-token".into()];
        }
        assert_eq!(
            Carried::cost(Path::new("/a"), &named),
            62 + std::mem::size_of::<String>() + 12
        );
        // the table's unused buckets count: four buckets hold three entries
        let slot = std::mem::size_of::<(PathBuf, Loaded)>() + 1;
        assert_eq!(Carried::table_bytes(3), 4 * slot + TABLE_TAIL);
        assert_eq!(Carried::table_bytes(7), 8 * slot + TABLE_TAIL);
        assert_eq!(Carried::table_bytes(14), 16 * slot + TABLE_TAIL);
        // room for /a and /c, not for /a and /b
        let table = Carried::table_bytes(3);
        let mut c = Carried::with_limit(94 + table);
        c.keep(Path::new("/a"), &read(30));
        c.keep(Path::new("/b"), &read(30));
        c.keep(Path::new("/c"), &read(10));
        assert_eq!(c.bytes, 84);
        assert!(c.held() <= 94 + table, "{}", c.held());
        assert!(c.reads.contains_key(Path::new("/a")));
        assert!(!c.reads.contains_key(Path::new("/b")));
        assert!(c.reads.contains_key(Path::new("/c")));
        assert_eq!(Carried::default().limit, CARRIED_BYTES);
        // a full table keeps no more entries when its growth would pass the cap, even
        // when the entry's own bytes fit
        let limit = table + 100;
        assert!(Carried::table_bytes(6) > limit);
        let mut c = Carried::with_limit(limit);
        for i in 0..8 {
            c.keep(
                &PathBuf::from(format!("/s/{i}.md")),
                &Loaded::Skip("generated"),
            );
        }
        assert_eq!(c.reads.len(), 3);
        assert!(c.bytes < 100 && c.held() <= limit, "{}", c.held());
        // skips and refusals hold no contents, but their paths and the table count
        let limit = Carried::table_bytes(14) + 1000;
        let mut c = Carried::with_limit(limit);
        for i in 0..1000 {
            let p = PathBuf::from(format!("/generated/{i}.md"));
            c.keep(
                &p,
                if i % 2 == 0 {
                    &Loaded::Refused
                } else {
                    &Loaded::Skip("generated")
                },
            );
        }
        assert!(c.held() <= limit, "{}", c.held());
        assert!(c.reads.len() <= 14, "{}", c.reads.len());
        assert!(
            Carried::table_bytes(c.reads.capacity()) <= Carried::table_bytes(14),
            "{}",
            c.reads.capacity()
        );

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("src/shop");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        write(&repo.join("CLAUDE.md"), "@docs/a.md\n@docs/b.md\n");
        write(&repo.join("docs/a.md"), &"Alpha. ".repeat(100));
        write(&repo.join("docs/b.md"), &"Beta. ".repeat(100));
        let roots = Roots {
            claude: home.join(".claude"),
            codex: home.join(".codex"),
            gemini: home.join(".gemini"),
            cursor: home.join(".cursor"),
            copilot: home.join(".copilot"),
            managed: dir.path().join("etc/claude-code"),
            home: home.clone(),
        };
        let ctx = Ctx {
            base: "https://example.org/memory/import/".into(),
            principal: "ana".into(),
            dataset_id: uuid::Uuid::nil(),
        };
        let patterns = redact::builtin();
        let req = Request {
            ctx: &ctx,
            roots: &roots,
            adapters: vec![Adapter::ClaudeCode],
            project: Some(Project::of(&repo)),
            user_scope: false,
            paths: vec![],
            instructions_only: false,
            patterns: &patterns,
        };
        let policy = redact::Policy::from_patterns(redact::builtin());
        let graphs: HashMap<PathBuf, String> = scan_with_policy(&req, &policy)
            .files
            .into_iter()
            .map(|f| (f.path, f.graph))
            .collect();
        assert_eq!(graphs.len(), 3);
        // every file is vouched for but the last import, which the probe reads last
        let b = repo.join("docs/b.md");
        write(&b, &"Beta, edited. ".repeat(100));
        let known = |p: &Path| (p != b).then(|| graphs[p].clone());
        READS.with(|r| r.borrow_mut().clear());
        let limit = Carried::table_bytes(3) + 700;
        let (_, changed, carried) = collect_files(
            &req,
            &policy,
            None,
            false,
            Some(&known),
            Carried::with_limit(limit),
        );
        assert!(changed);
        assert_eq!(READS.with(|r| r.borrow().len()), 3);
        assert!(carried.held() <= limit);
        assert!(carried.reads.contains_key(&repo.join("CLAUDE.md")));
        assert!(!carried.reads.contains_key(&repo.join("docs/a.md")));
        assert!(!carried.reads.contains_key(&b));
        READS.with(|r| r.borrow_mut().clear());
        let full = scan_carried(&req, &policy, carried);
        let reread = READS.with(|r| r.borrow().clone());
        assert!(!reread.contains(&repo.join("CLAUDE.md")));
        assert!(reread.contains(&repo.join("docs/a.md")) && reread.contains(&b));
        let digests = |s: &Scan| -> BTreeSet<(PathBuf, String)> {
            s.files
                .iter()
                .map(|f| (f.path.clone(), f.digest.clone()))
                .collect()
        };
        assert_eq!(digests(&full), digests(&scan_with_policy(&req, &policy)));
    }

    #[test]
    fn links_and_imports() {
        let l =
            wiki_links("see [[deploy-checklist]] and [[Deploy Checklist|x]]\n```\n[[no]]\n```\n");
        assert_eq!(
            l.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(),
            vec!["deploy-checklist", "Deploy Checklist"]
        );
        assert_eq!(norm_name("Deploy  Checklist"), "deploy-checklist");
        let i =
            at_imports("@docs/testing.md\nmail a@b.org\nSee @README.md.\n@~/../../etc/passwd\n");
        assert_eq!(
            i.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(),
            vec!["docs/testing.md", "README.md", "~/../../etc/passwd"]
        );
    }
}

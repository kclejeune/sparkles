//! The merge gate (spec C31, roadmap item 1136): the suites a protected branch requires,
//! run on each merge candidate, and the run records gated merges write.
//!
//! A suite is stored as a named graph of the dataset whose name is the suite's IRI. A
//! branch pins each required suite to its revision in `branches.json`, and a merge into
//! the branch reads the suite from the state it starts from. A suite that is missing,
//! invalid or no longer at its pinned revision fails the gate and cannot be overridden.
//!
//! Each gated merge writes one run record per required suite into
//! [`RUNS_GRAPH`](super::RUNS_GRAPH) in the merge commit itself. A record names the
//! suite and its revision, the source and target heads, the report, the digests of the
//! shapes graphs the suite read and any override. Merges never carry the runs graph to
//! another branch. [`stale_inputs`] compares a record with a later state.

use super::{CheckKind, GateControls, Inputs, Shapes, Suite, run_controlled};
use oxrdf::{GraphName, Literal, NamedNode, Quad, Term, Triple};
use sparkles_core::guard::{
    GateOptions, GateOverride, GateRecordContext, GateVerdict, MergeGate, RUNS_GRAPH, SuiteVerdict,
};
use sparkles_core::index::{Key, Perm};
use sparkles_core::store::{Chunk, RequiredSuite, Snapshot, Store};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The most triples read from one suite or shapes graph for a gate.
pub const MAX_GRAPH_TRIPLES: usize = 200_000;

const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
const XSD_BOOLEAN: &str = "http://www.w3.org/2001/XMLSchema#boolean";
const XSD_DATETIME: &str = "http://www.w3.org/2001/XMLSchema#dateTime";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const DCT_CREATED: &str = "http://purl.org/dc/terms/created";

/// The longest a merge gate runs, from its start, when the merge brings no earlier
/// deadline. A merge task has no request deadline, and the gate runs under the
/// target's writer lock, so this bounds how long a gated merge holds it.
pub const DEFAULT_GATE_TIMEOUT: Duration = Duration::from_secs(300);

/// The longest one gate check runs when the merge sets no per-check bound.
pub const DEFAULT_CHECK_TIMEOUT: Duration = Duration::from_secs(60);

/// The merge gate that runs gate suites with this crate's runner.
pub struct SuiteGate {
    /// the dataset directory, for its stored queries
    root: Option<PathBuf>,
    /// the bound on the whole gate when the merge brings no earlier deadline
    gate_timeout: Duration,
    /// the bound on each check when the merge sets none
    check_timeout: Duration,
}

impl SuiteGate {
    /// A gate that reads stored queries from the dataset at `root`, with the default
    /// bounds [`DEFAULT_GATE_TIMEOUT`] and [`DEFAULT_CHECK_TIMEOUT`].
    pub fn new(root: Option<&Path>) -> SuiteGate {
        SuiteGate {
            root: root.map(Path::to_path_buf),
            gate_timeout: DEFAULT_GATE_TIMEOUT,
            check_timeout: DEFAULT_CHECK_TIMEOUT,
        }
    }

    /// The same gate with other default bounds on the whole gate and on each check.
    pub fn with_timeouts(mut self, gate: Duration, check: Duration) -> SuiteGate {
        self.gate_timeout = gate;
        self.check_timeout = check;
        self
    }
}

/// Install the merge gate on `store`. Every surface that opens a dataset installs it
/// through [`crate::write_guard::install`], and a merge into a branch that requires
/// gate suites refuses with `gate-missing` on a store without it.
pub fn install(store: &Store) {
    store.set_merge_gate(Some(Arc::new(SuiteGate::new(store.root()))));
}

fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

/// When a gate's reads stop: a deadline and a cancel flag.
#[derive(Clone, Copy, Default)]
struct Stop<'a> {
    deadline: Option<Instant>,
    cancel: Option<&'a AtomicBool>,
}

impl Stop<'_> {
    fn check(&self) -> sparkles_core::Result<()> {
        if self.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(sparkles_core::Error::Cancelled);
        }
        if expired(self.deadline) {
            return Err(sparkles_core::Error::Timeout);
        }
        Ok(())
    }
}

/// The triples of graph `iri` in `snap` (`Ok(None)`: the graph holds nothing).
pub fn read_graph(
    snap: &Snapshot,
    iri: &str,
    deadline: Option<Instant>,
) -> Result<Option<Vec<Triple>>, String> {
    read_graph_until(
        snap,
        iri,
        Stop {
            deadline,
            cancel: None,
        },
    )
}

fn read_graph_until(
    snap: &Snapshot,
    iri: &str,
    stop: Stop<'_>,
) -> Result<Option<Vec<Triple>>, String> {
    let Some(g) = sparkles_core::validation::graph_id(snap, iri) else {
        return Ok(None);
    };
    let mut out = Vec::new();
    let r = snap.scan_checked(
        Perm::Gspo,
        &[g.0],
        || stop.check(),
        |c| {
            let mut add = |k: Key| -> sparkles_core::Result<()> {
                if out.len() >= MAX_GRAPH_TRIPLES {
                    return Err(sparkles_core::Error::invalid(format!(
                        "the graph <{iri}> holds more than {MAX_GRAPH_TRIPLES} triples"
                    )));
                }
                let q = Perm::Gspo.to_quad(&k);
                let q = snap.quad_to_terms(&q).ok_or_else(|| {
                    sparkles_core::Error::invalid(format!("cannot decode quad {q:?}"))
                })?;
                out.push(Triple::new(q.subject, q.predicate, q.object));
                Ok(())
            };
            match c {
                Chunk::Block(b, s, e) => {
                    for i in s..e {
                        if i % 256 == 0 {
                            stop.check()?;
                        }
                        add(b.key(i))?;
                    }
                }
                Chunk::Row(k) => add(k)?,
            }
            Ok(true)
        },
    );
    r.map_err(|e| e.to_string())?;
    Ok((!out.is_empty()).then_some(out))
}

/// The `sha256:` digest of graph `iri` in `snap`: its N-Triples lines, sorted. An empty
/// graph's digest is that of no lines.
pub fn graph_digest(
    snap: &Snapshot,
    iri: &str,
    deadline: Option<Instant>,
) -> Result<String, String> {
    graph_digest_until(
        snap,
        iri,
        Stop {
            deadline,
            cancel: None,
        },
    )
}

fn graph_digest_until(snap: &Snapshot, iri: &str, stop: Stop<'_>) -> Result<String, String> {
    let mut lines: Vec<String> = read_graph_until(snap, iri, stop)?
        .unwrap_or_default()
        .iter()
        .map(|t| format!("{t} .\n"))
        .collect();
    lines.sort_unstable();
    lines.dedup();
    Ok(sparkles_core::managed::settings_digest(
        lines.concat().as_bytes(),
    ))
}

/// Why a suite cannot be judged: a code and a message.
type Unjudged = (&'static str, String);

/// Read and parse suite `iri` from `snap`.
pub fn read_suite(
    snap: &Snapshot,
    iri: &str,
    deadline: Option<Instant>,
) -> Result<Suite, Unjudged> {
    read_suite_until(
        snap,
        iri,
        Stop {
            deadline,
            cancel: None,
        },
    )
}

fn read_suite_until(snap: &Snapshot, iri: &str, stop: Stop<'_>) -> Result<Suite, Unjudged> {
    let triples = read_graph_until(snap, iri, stop).map_err(|e| ("suite-invalid", e))?;
    let Some(triples) = triples else {
        return Err((
            "suite-missing",
            format!("the gate suite graph <{iri}> is empty in the state the merge starts from"),
        ));
    };
    let suite = Suite::from_triples(triples).map_err(|e| ("suite-invalid", e.0))?;
    if suite.iri().as_str() != iri {
        return Err((
            "suite-invalid",
            format!(
                "the graph <{iri}> holds the suite <{}>, not <{iri}>",
                suite.iri().as_str()
            ),
        ));
    }
    Ok(suite)
}

/// The shapes graphs a suite reads from the state the change starts from.
fn input_graphs(suite: &Suite) -> Vec<String> {
    let mut gs: Vec<String> = suite
        .checks()
        .iter()
        .filter_map(|c| match &c.kind {
            CheckKind::Shacl {
                shapes: Shapes::Graph(g),
                ..
            } => Some(g.as_str().to_string()),
            _ => None,
        })
        .collect();
    gs.sort();
    gs.dedup();
    gs
}

/// The digests of the inputs a suite reads, by graph IRI.
fn input_digests(
    suite: &Suite,
    snap: &Snapshot,
    stop: Stop<'_>,
) -> Result<BTreeMap<String, String>, String> {
    input_graphs(suite)
        .into_iter()
        .map(|g| graph_digest_until(snap, &g, stop).map(|d| (g, d)))
        .collect()
}

fn unjudged(r: &RequiredSuite, (code, message): Unjudged) -> SuiteVerdict {
    SuiteVerdict {
        suite_iri: r.iri.clone(),
        revision: r.revision.clone(),
        passed: false,
        blocked: Vec::new(),
        error: Some(code.to_string()),
        report_json: serde_json::json!({ "code": code, "error": message }),
    }
}

impl MergeGate for SuiteGate {
    fn check(
        &self,
        base: &Arc<Snapshot>,
        candidate: &Arc<Snapshot>,
        required: &[RequiredSuite],
        opts: &GateOptions,
    ) -> sparkles_core::Result<GateVerdict> {
        let stored = sparkles_core::stored::Catalog::open_or_broken(self.root.as_deref());
        // The gate runs under the target's writer lock, so it always has a deadline: the
        // merge's, or its own default when the merge has none (a merge task).
        let own = Instant::now()
            .checked_add(self.gate_timeout)
            .ok_or_else(|| sparkles_core::Error::invalid("the merge gate's bound is too large"))?;
        let deadline = Some(opts.deadline.map_or(own, |d| d.min(own)));
        let stop = Stop {
            deadline,
            cancel: opts.cancel.as_deref(),
        };
        let controls = GateControls {
            deadline,
            cancel: opts.cancel.clone(),
            ..Default::default()
        };
        let timeout = Some(opts.timeout_per_check.unwrap_or(self.check_timeout));
        let mut suites = Vec::with_capacity(required.len());
        for r in required {
            stop.check()?;
            let suite = match read_suite_until(base, &r.iri, stop) {
                Ok(s) => s,
                Err(e) => {
                    // a read cut short by a cancel or the deadline is no verdict
                    stop.check()?;
                    suites.push(unjudged(r, e));
                    continue;
                }
            };
            let revision = suite.revision();
            if revision != r.revision {
                suites.push(unjudged(
                    r,
                    (
                        "suite-revision-mismatch",
                        format!(
                            "the gate suite <{}> is at revision {revision}, not the pinned {}; \
                             require it again to pin the new revision",
                            r.iri, r.revision
                        ),
                    ),
                ));
                continue;
            }
            let inputs = match input_digests(&suite, base, stop) {
                Ok(i) => i,
                Err(e) => {
                    stop.check()?;
                    suites.push(unjudged(r, ("suite-invalid", e)));
                    continue;
                }
            };
            let report = run_controlled(
                &suite,
                &Inputs {
                    before: base,
                    after: candidate,
                    stored: Some(&stored),
                    timeout,
                },
                &controls,
            );
            // a suite the cancel or the gate's deadline cut short is no verdict
            stop.check()?;
            let mut json = report.to_json();
            json["inputs"] = serde_json::json!(inputs);
            // A blocking check that could not run (it timed out, or this build cannot
            // run it) leaves the suite unjudged, and an override never covers it.
            let error = report
                .failed()
                .find(|c| c.status == super::Status::Error)
                .map(|c| c.code.unwrap_or("check-error").to_string());
            suites.push(SuiteVerdict {
                suite_iri: r.iri.clone(),
                revision: r.revision.clone(),
                passed: report.passed(),
                blocked: report
                    .failed()
                    .map(|c| c.check.as_str().to_string())
                    .collect(),
                error,
                report_json: json,
            });
        }
        Ok(GateVerdict {
            passed: suites.iter().all(|s| s.passed),
            suites,
            overridden: None,
        })
    }

    fn record(
        &self,
        verdict: &GateVerdict,
        ctx: &GateRecordContext,
    ) -> sparkles_core::Result<Vec<Quad>> {
        let g = GraphName::NamedNode(NamedNode::new_unchecked(RUNS_GRAPH));
        let chk = |local: &str| NamedNode::new_unchecked(format!("{}{local}", super::NS));
        let int =
            |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), nn(XSD_INTEGER)));
        let text = |s: &str| Term::Literal(Literal::new_simple_literal(s));
        let mut out = Vec::new();
        for (i, s) in verdict.suites.iter().enumerate() {
            let run = NamedNode::new_unchecked(format!(
                "urn:x-sparkles:checks:run:{}:{}:{i}",
                ctx.target.branch_id, ctx.target.seq
            ));
            let mut add = |p: NamedNode, o: Term| {
                out.push(Quad::new(run.clone(), p, o, g.clone()));
            };
            add(nn(RDF_TYPE), chk("Run").into());
            add(
                chk("suite"),
                Term::NamedNode(
                    NamedNode::new(&s.suite_iri)
                        .map_err(|e| sparkles_core::Error::invalid(format!("suite IRI: {e}")))?,
                ),
            );
            add(chk("revision"), text(&s.revision));
            add(
                chk("passed"),
                Term::Literal(Literal::new_typed_literal(
                    s.passed.to_string(),
                    nn(XSD_BOOLEAN),
                )),
            );
            add(chk("sourceBranch"), text(&ctx.source.branch_id.to_string()));
            add(chk("sourceCommit"), int(ctx.source.seq));
            add(chk("targetBranch"), text(&ctx.target.branch_id.to_string()));
            add(chk("parentCommit"), int(ctx.target.seq));
            add(chk("report"), text(&s.report_json.to_string()));
            if let Some(inputs) = s.report_json.get("inputs").and_then(|i| i.as_object()) {
                for (graph, digest) in inputs {
                    if let Some(d) = digest.as_str() {
                        add(chk("input"), text(&format!("{graph} {d}")));
                    }
                }
            }
            add(
                nn(DCT_CREATED),
                Term::Literal(Literal::new_typed_literal(
                    sparkles_core::commit::rfc3339_ms(ctx.at_millis),
                    nn(XSD_DATETIME),
                )),
            );
            if let Some(o) = verdict.overridden.as_ref().filter(|_| !s.passed) {
                add(chk("overriddenBy"), text(&o.principal));
                add(chk("overrideReason"), text(&o.reason));
                for c in &s.blocked {
                    if let Ok(c) = NamedNode::new(c) {
                        add(chk("overriddenCheck"), c.into());
                    }
                }
            }
        }
        Ok(out)
    }
}

fn nn(iri: &str) -> NamedNode {
    NamedNode::new_unchecked(iri)
}

/// Pin the gate suites `iris` on branch `branch` at the revisions the branch holds now,
/// and require them on its merges (see
/// [`Store::set_required_suites`](sparkles_core::store::Store::set_required_suites)).
/// Each suite must be stored in the graph named by its IRI and parse. An empty list
/// removes the requirement. `store` is the dataset's own store, and the caller
/// authorizes the change.
pub fn require(
    store: &Store,
    branch: &str,
    iris: &[String],
) -> sparkles_core::Result<Vec<RequiredSuite>> {
    let snap = store.branch(branch)?.snapshot();
    let mut out = Vec::with_capacity(iris.len());
    for iri in iris {
        let suite = read_suite(&snap, iri, None)
            .map_err(|(code, msg)| sparkles_core::Error::invalid(format!("{code}: {msg}")))?;
        out.push(RequiredSuite {
            iri: iri.clone(),
            revision: suite.revision(),
        });
    }
    store.set_required_suites(branch, &out)
}

/// A run record read from the runs graph.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRecord {
    pub iri: String,
    pub suite: String,
    pub revision: String,
    pub passed: bool,
    pub source_branch: String,
    pub source_commit: u64,
    pub target_branch: String,
    /// the target head the merge commit follows
    pub parent_commit: u64,
    pub created: Option<String>,
    pub report: serde_json::Value,
    /// the digest of each input graph, by IRI
    pub inputs: BTreeMap<String, String>,
    pub overridden: Option<GateOverride>,
}

impl RunRecord {
    /// The record as JSON, with `stale` and the inputs that changed when given.
    pub fn to_json(&self, stale: Option<&[String]>) -> serde_json::Value {
        let mut j = serde_json::json!({
            "run": self.iri,
            "suite": self.suite,
            "revision": self.revision,
            "passed": self.passed,
            "source": { "branchId": self.source_branch, "seq": self.source_commit },
            "target": { "branchId": self.target_branch, "parent": self.parent_commit },
            "created": self.created,
            "inputs": self.inputs,
            "overridden": self.overridden,
            "report": self.report,
        });
        if let Some(s) = stale {
            j["stale"] = serde_json::json!(!s.is_empty());
            j["staleInputs"] = serde_json::json!(s);
        }
        j
    }
}

/// The run records of the runs graph of `snap`, oldest first.
pub fn runs(snap: &Snapshot) -> sparkles_core::Result<Vec<RunRecord>> {
    let triples = read_graph(snap, RUNS_GRAPH, None)
        .map_err(sparkles_core::Error::invalid)?
        .unwrap_or_default();
    let mut by: BTreeMap<String, Vec<(String, Term)>> = BTreeMap::new();
    for t in triples {
        if let oxrdf::NamedOrBlankNode::NamedNode(s) = t.subject {
            by.entry(s.into_string())
                .or_default()
                .push((t.predicate.into_string(), t.object));
        }
    }
    let local = |p: &str| p.strip_prefix(super::NS).map(str::to_string);
    let lit = |t: &Term| match t {
        Term::Literal(l) => Some(l.value().to_string()),
        Term::NamedNode(n) => Some(n.as_str().to_string()),
        _ => None,
    };
    let mut out = Vec::new();
    for (iri, props) in by {
        let mut r = RunRecord {
            iri,
            suite: String::new(),
            revision: String::new(),
            passed: false,
            source_branch: String::new(),
            source_commit: 0,
            target_branch: String::new(),
            parent_commit: 0,
            created: None,
            report: serde_json::Value::Null,
            inputs: BTreeMap::new(),
            overridden: None,
        };
        let mut is_run = false;
        let mut ov = GateOverride::default();
        for (p, o) in &props {
            if p == RDF_TYPE {
                is_run |=
                    matches!(o, Term::NamedNode(n) if n.as_str() == format!("{}Run", super::NS));
                continue;
            }
            if p == DCT_CREATED {
                r.created = lit(o);
                continue;
            }
            let Some(v) = lit(o) else { continue };
            match local(p).as_deref() {
                Some("suite") => r.suite = v,
                Some("revision") => r.revision = v,
                Some("passed") => r.passed = v == "true",
                Some("sourceBranch") => r.source_branch = v,
                Some("sourceCommit") => r.source_commit = v.parse().unwrap_or(0),
                Some("targetBranch") => r.target_branch = v,
                Some("parentCommit") => r.parent_commit = v.parse().unwrap_or(0),
                Some("report") => r.report = serde_json::from_str(&v).unwrap_or_default(),
                Some("input") => {
                    if let Some((g, d)) = v.split_once(' ') {
                        r.inputs.insert(g.to_string(), d.to_string());
                    }
                }
                Some("overriddenBy") => ov.principal = v,
                Some("overrideReason") => ov.reason = v,
                Some("overriddenCheck") => ov.checks.push(v),
                _ => {}
            }
        }
        if !is_run {
            continue;
        }
        if !ov.principal.is_empty() {
            ov.checks.sort();
            r.overridden = Some(ov);
        }
        out.push(r);
    }
    out.sort_by(|a, b| {
        (a.target_branch.as_str(), a.parent_commit, a.iri.as_str()).cmp(&(
            b.target_branch.as_str(),
            b.parent_commit,
            b.iri.as_str(),
        ))
    });
    Ok(out)
}

/// The inputs of `record` that `snap` holds differently: `suite` when the suite is
/// missing, invalid or at another revision, and each input graph whose digest changed.
/// Empty when the record is current.
pub fn stale_inputs(record: &RunRecord, snap: &Snapshot) -> Vec<String> {
    let mut out = Vec::new();
    match read_suite(snap, &record.suite, None) {
        Ok(s) if s.revision() == record.revision => {
            let now: Vec<String> = input_graphs(&s);
            let recorded: Vec<&String> = record.inputs.keys().collect();
            if now.iter().collect::<Vec<_>>() != recorded {
                out.push(record.suite.clone());
                return out;
            }
            for (g, d) in &record.inputs {
                if graph_digest(snap, g, None).ok().as_ref() != Some(d) {
                    out.push(g.clone());
                }
            }
        }
        _ => out.push(record.suite.clone()),
    }
    out
}

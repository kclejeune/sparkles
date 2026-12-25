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

use super::{CheckKind, GateControls, Inputs, Shapes, Suite, json_len, run_charged};
use oxrdf::{GraphName, Literal, NamedNode, Quad, Term, Triple};
use sparkles_core::guard::{
    GateOptions, GateOverride, GateRecordContext, GateVerdict, MergeGate, RUNS_GRAPH, SuiteVerdict,
};
use sparkles_core::index::{Key, Perm};
use sparkles_core::store::{Chunk, RequiredSuite, Snapshot, Store};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The most triples read from one suite or shapes graph for a gate.
pub const MAX_GRAPH_TRIPLES: usize = 200_000;

/// The most bytes of N-Triples of one input graph, such as a shapes graph, that a gate
/// digests.
pub const MAX_INPUT_BYTES: usize = 64 << 20;

/// The estimated memory of one query of a gate check, unless the merge sets less.
pub const DEFAULT_GATE_MEMORY_BYTES: u64 = 2 << 30;

/// The rows the queries of one gate check produce together, unless the merge sets fewer.
pub const DEFAULT_GATE_ROWS_PRODUCED: u64 = 1_000_000_000;

/// The validation results one gate check retains, unless the merge sets fewer.
pub const DEFAULT_GATE_RESULTS: usize = 100_000;

/// The estimated bytes of the retained results of one gate check, unless the merge sets
/// fewer.
pub const DEFAULT_GATE_REPORT_BYTES: u64 = 16 << 20;

/// The most bytes of suite reports one gate holds, unless the gate sets fewer. Each
/// check's result is charged as it is retained, and each suite is then charged the run
/// record it writes, as a page of run history charges it. A suite whose results or
/// record would pass it is left unjudged with `gate-report-too-large`, and so is every
/// later suite, which is not read. The compact verdicts of those suites are set aside
/// from the budget before the first suite runs.
pub const MAX_GATE_REPORT_BYTES: usize = 64 << 20;

const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
const XSD_BOOLEAN: &str = "http://www.w3.org/2001/XMLSchema#boolean";
const XSD_DATETIME: &str = "http://www.w3.org/2001/XMLSchema#dateTime";
const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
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
    /// the bound on the whole gate when the merge brings no earlier deadline
    gate_timeout: Duration,
    /// the bound on each check when the merge sets none
    check_timeout: Duration,
    /// the gate's own budgets for each check, which a merge's limits lower
    budgets: GateBudgets,
    /// the dataset's stored-query catalog, opened before any merge takes a writer
    /// (`None`: a dataset in memory without one, whose stored-query checks cannot run)
    catalog: Option<Arc<sparkles_core::stored::Catalog>>,
    /// a test's hook, run before each judged suite's record is admitted
    #[cfg(test)]
    pub(crate) before_admit: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// The budgets of each check of a [`SuiteGate`] before a merge's limits lower them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GateBudgets {
    pub memory_bytes: u64,
    pub rows_produced: u64,
    pub results: usize,
    pub report_bytes: u64,
    /// the bytes of suite reports the whole gate holds
    pub gate_report_bytes: usize,
}

impl Default for GateBudgets {
    /// [`DEFAULT_GATE_MEMORY_BYTES`], [`DEFAULT_GATE_ROWS_PRODUCED`],
    /// [`DEFAULT_GATE_RESULTS`], [`DEFAULT_GATE_REPORT_BYTES`] and
    /// [`MAX_GATE_REPORT_BYTES`].
    fn default() -> GateBudgets {
        GateBudgets {
            memory_bytes: DEFAULT_GATE_MEMORY_BYTES,
            rows_produced: DEFAULT_GATE_ROWS_PRODUCED,
            results: DEFAULT_GATE_RESULTS,
            report_bytes: DEFAULT_GATE_REPORT_BYTES,
            gate_report_bytes: MAX_GATE_REPORT_BYTES,
        }
    }
}

impl SuiteGate {
    /// A gate that reads stored queries from the catalog of the dataset at `root`, which
    /// it opens now, so that a gated merge reads no file under the target's writer lock,
    /// with the default bounds [`DEFAULT_GATE_TIMEOUT`] and [`DEFAULT_CHECK_TIMEOUT`].
    /// The gate sees the stored queries as they were when it was made, which suits a
    /// process that merges once, such as the CLI. A dataset that keeps its catalog open,
    /// as [`crate::Dataset`] does, passes it with [`with_catalog`](Self::with_catalog) or
    /// [`install_with_catalog`], so its gate sees each change.
    pub fn new(root: Option<&Path>) -> SuiteGate {
        SuiteGate::with_stored(
            root.map(|r| Arc::new(sparkles_core::stored::Catalog::open_or_broken(Some(r)))),
        )
    }

    fn with_stored(catalog: Option<Arc<sparkles_core::stored::Catalog>>) -> SuiteGate {
        SuiteGate {
            gate_timeout: DEFAULT_GATE_TIMEOUT,
            check_timeout: DEFAULT_CHECK_TIMEOUT,
            budgets: GateBudgets::default(),
            catalog,
            #[cfg(test)]
            before_admit: None,
        }
    }

    /// The same gate reading stored queries from `catalog`, the dataset's open catalog,
    /// so that a gated merge reads no file under the target's writer lock.
    pub fn with_catalog(mut self, catalog: Arc<sparkles_core::stored::Catalog>) -> SuiteGate {
        self.catalog = Some(catalog);
        self
    }

    /// The same gate with other budgets for each check, which a merge's limits still
    /// lower. The gate's report budget is at most [`MAX_GATE_REPORT_BYTES`], since a page
    /// of run history passes over a merge whose records pass that bound by
    /// [`MAX_RUN_MERGE_BYTES`], and a larger one is lowered to it.
    pub fn with_budgets(mut self, budgets: GateBudgets) -> SuiteGate {
        self.budgets = GateBudgets {
            gate_report_bytes: budgets.gate_report_bytes.min(MAX_GATE_REPORT_BYTES),
            ..budgets
        };
        self
    }

    /// The budgets the gate runs with.
    pub fn budgets(&self) -> GateBudgets {
        self.budgets
    }

    /// The same gate with other default bounds on the whole gate and on each check.
    pub fn with_timeouts(mut self, gate: Duration, check: Duration) -> SuiteGate {
        self.gate_timeout = gate;
        self.check_timeout = check;
        self
    }

    /// The resource bounds of each check of a gate that ends at `deadline`: the gate's
    /// finite budgets ([`GateBudgets::default`] unless
    /// [`with_budgets`](Self::with_budgets) set others) lowered by the merge's limits,
    /// and the merge's query pool. A check past one of them is an error,
    /// so its suite is unjudged and no override covers it.
    pub fn controls(&self, opts: &GateOptions, deadline: Option<Instant>) -> GateControls {
        fn low<T: Ord>(own: T, theirs: Option<T>) -> Option<T> {
            Some(match theirs {
                Some(t) => t.min(own),
                None => own,
            })
        }
        let l = &opts.limits;
        let own = l.settings.map_or(self.budgets, |s| GateBudgets {
            memory_bytes: s.query_memory_bytes,
            rows_produced: s.max_rows_produced,
            results: s.max_results,
            report_bytes: s.max_report_bytes,
            gate_report_bytes: s.gate_report_bytes.min(MAX_GATE_REPORT_BYTES),
        });
        GateControls {
            budgets: crate::Budgets {
                timeout: None,
                max_rows: l
                    .settings
                    .map_or(l.max_rows, |s| low(s.max_rows, l.max_rows)),
                max_memory_bytes: low(own.memory_bytes, l.max_memory_bytes),
                max_rows_produced: low(own.rows_produced, l.max_rows_produced),
                max_spill_bytes: None,
            },
            deadline,
            cancel: opts.cancel.clone(),
            cancellation: None,
            max_results: low(own.results, l.max_results),
            max_report_bytes: low(own.report_bytes, l.max_report_bytes),
            pool: l.pool.clone(),
            work: None,
        }
    }
}

/// Install the merge gate on `store`. Every surface that opens a dataset installs it
/// through [`crate::write_guard::install`], and a merge into a branch that requires
/// gate suites refuses with `gate-missing` on a store without it.
/// A gate already installed stays, so a reload of the write guard keeps the gate a
/// dataset installed with its catalog ([`install_with_catalog`]).
pub fn install(store: &Store) {
    if store.merge_gate().is_none() {
        store.set_merge_gate(Some(Arc::new(SuiteGate::new(store.root()))));
    }
}

/// [`install`] with the dataset's open stored-query catalog, which a [`crate::Dataset`]
/// passes once it has opened the catalog, so that a gated merge reads no file.
pub fn install_with_catalog(store: &Store, catalog: Arc<sparkles_core::stored::Catalog>) {
    store.set_merge_gate(Some(Arc::new(SuiteGate::with_stored(Some(catalog)))));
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

#[cfg(feature = "fmt")]
pub(super) fn lint_graph(
    snap: &Snapshot,
    iri: &str,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Triple>, String> {
    read_graph_capped(snap, iri, Stop { deadline, cancel }, Some(MAX_INPUT_BYTES))?
        .ok_or_else(|| format!("the shapes graph <{iri}> is empty"))
}

fn read_graph_until(
    snap: &Snapshot,
    iri: &str,
    stop: Stop<'_>,
) -> Result<Option<Vec<Triple>>, String> {
    read_graph_capped(snap, iri, stop, None)
}

/// [`read_graph_until`] that also stops past `max_bytes` of N-Triples lines.
fn read_graph_capped(
    snap: &Snapshot,
    iri: &str,
    stop: Stop<'_>,
    max_bytes: Option<usize>,
) -> Result<Option<Vec<Triple>>, String> {
    let Some(g) = sparkles_core::validation::graph_id(snap, iri) else {
        return Ok(None);
    };
    let mut out = Vec::new();
    let mut bytes = 0usize;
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
                let t = Triple::new(q.subject, q.predicate, q.object);
                if let Some(max) = max_bytes {
                    bytes = bytes.saturating_add(t.to_string().len() + 3);
                    if bytes > max {
                        return Err(sparkles_core::Error::invalid(format!(
                            "the graph <{iri}> holds more than {max} bytes of N-Triples"
                        )));
                    }
                }
                out.push(t);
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
    let Some(g) = sparkles_core::validation::graph_id(snap, iri) else {
        return Ok(sparkles_core::managed::settings_digest(b""));
    };
    // the lines alone, within a byte budget, and hashed in order without a joined copy
    let mut lines: Vec<String> = Vec::new();
    let mut bytes = 0usize;
    snap.scan_checked(
        Perm::Gspo,
        &[g.0],
        || stop.check(),
        |c| {
            let mut add = |k: Key| -> sparkles_core::Result<()> {
                let q = Perm::Gspo.to_quad(&k);
                let q = snap.quad_to_terms(&q).ok_or_else(|| {
                    sparkles_core::Error::invalid(format!("cannot decode quad {q:?}"))
                })?;
                let line = format!("{} .\n", Triple::new(q.subject, q.predicate, q.object));
                bytes = bytes.saturating_add(line.len());
                if bytes > MAX_INPUT_BYTES {
                    return Err(sparkles_core::Error::invalid(format!(
                        "the graph <{iri}> holds more than {MAX_INPUT_BYTES} bytes of N-Triples"
                    )));
                }
                lines.push(line);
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
    )
    .map_err(|e| e.to_string())?;
    stop.check().map_err(|e| e.to_string())?;
    lines.sort_unstable();
    lines.dedup();
    stop.check().map_err(|e| e.to_string())?;
    Ok(sparkles_core::managed::settings_digest_parts(
        lines.iter().map(|l| l.as_bytes()),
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

/// [`read_suite`] that also stops when `cancel` is set: `Err` when the read was stopped,
/// and otherwise the suite or why it cannot be judged.
pub fn read_suite_stopping(
    snap: &Snapshot,
    iri: &str,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
) -> sparkles_core::Result<Result<Suite, Unjudged>> {
    let stop = Stop { deadline, cancel };
    let r = read_suite_until(snap, iri, stop);
    // a suite whose read ended after the stop is no answer either
    stop.check()?;
    Ok(r)
}

fn read_suite_until(snap: &Snapshot, iri: &str, stop: Stop<'_>) -> Result<Suite, Unjudged> {
    // no more than a suite's limit of N-Triples is read before the suite is parsed
    let triples = read_graph_capped(snap, iri, stop, Some(super::MAX_SUITE_BYTES))
        .map_err(|e| ("suite-invalid", e))?;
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
            }
            | CheckKind::LintShapes(g) => Some(g.as_str().to_string()),
            _ => None,
        })
        .collect();
    gs.sort();
    gs.dedup();
    // a suite with many checks on one graph keeps no room for the duplicates
    gs.shrink_to_fit();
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

fn unjudged(r: &RequiredSuite, (code, mut message): Unjudged) -> SuiteVerdict {
    super::run::cut_message(&mut message);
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
        // The gate runs under the target's writer lock, so it always has a deadline: the
        // merge's, or its own default when the merge has none (a merge task). Its clock
        // starts before anything is read.
        let settings = opts.limits.settings;
        let report_limit = settings.map_or(self.budgets.gate_report_bytes, |s| {
            s.gate_report_bytes.min(MAX_GATE_REPORT_BYTES)
        });
        let own = Instant::now()
            .checked_add(
                settings.map_or(self.gate_timeout, |s| Duration::from_millis(s.timeout_ms)),
            )
            .ok_or_else(|| sparkles_core::Error::invalid("the merge gate's bound is too large"))?;
        let deadline = Some(opts.deadline.map_or(own, |d| d.min(own)));
        let stop = Stop {
            deadline,
            cancel: opts.cancel.as_deref(),
        };
        stop.check()?;
        let controls = self.controls(opts, deadline);
        let per_check = settings.map_or(self.check_timeout, |s| {
            Duration::from_millis(s.check_timeout_ms)
        });
        let timeout = Some(
            opts.timeout_per_check
                .map_or(per_check, |t| t.min(per_check)),
        );
        let mut full = false;
        let too_large = |r: &RequiredSuite| {
            unjudged(
                r,
                (
                    "gate-report-too-large",
                    format!(
                        "the reports of the required gate suites hold more than {} bytes",
                        report_limit
                    ),
                ),
            )
        };
        // The compact verdict of every suite is set aside first, so a suite past the
        // budget can always be answered. Every other verdict is charged the run record
        // it writes against the rest.
        // A budget that cannot hold even those compact verdicts is refused once, before
        // any suite is read.
        let reserves: Vec<usize> = required
            .iter()
            .map(|r| record_bytes(&too_large(r)))
            .collect();
        let reserved = reserves.iter().fold(0usize, |a, b| a.saturating_add(*b));
        let Some(mut left) = report_limit.checked_sub(reserved) else {
            return Err(sparkles_core::Error::BudgetExceeded(
                sparkles_core::Budget {
                    kind: sparkles_core::BudgetKind::ResultBytes,
                    limit: report_limit as u64,
                    requested: reserved as u64,
                },
            ));
        };
        let mut suites = Vec::with_capacity(required.len());
        // A suite starts with its own reservation added to what is left, so its verdict
        // uses that room. A verdict whose record passes it becomes
        // `gate-report-too-large`, and what is left goes back to `funded`, its value
        // before the suite, so the reservation pays for that verdict.
        let admit = |r: &RequiredSuite,
                     v: SuiteVerdict,
                     spent: usize,
                     funded: usize,
                     left: &mut usize,
                     full: &mut bool| {
            let more = record_bytes(&v).saturating_sub(spent);
            match left.checked_sub(more) {
                Some(rest) => {
                    *left = rest;
                    v
                }
                None => {
                    *full = true;
                    *left = funded;
                    too_large(r)
                }
            }
        };
        for (r, reserve) in required.iter().zip(&reserves) {
            stop.check()?;
            // once the reports fill the budget, the later suites are not read
            if full {
                suites.push(too_large(r));
                continue;
            }
            let funded = left;
            left = left.saturating_add(*reserve);
            let suite = match read_suite_until(base, &r.iri, stop) {
                Ok(s) => s,
                Err(e) => {
                    // a read cut short by a cancel or the deadline is no verdict
                    stop.check()?;
                    suites.push(admit(r, unjudged(r, e), 0, funded, &mut left, &mut full));
                    continue;
                }
            };
            let revision = suite.revision();
            if revision != r.revision {
                suites.push(admit(
                    r,
                    unjudged(
                        r,
                        (
                            "suite-revision-mismatch",
                            format!(
                                "the gate suite <{}> is at revision {revision}, not the pinned {}; \
                             require it again to pin the new revision",
                                r.iri, r.revision
                            ),
                        ),
                    ),
                    0,
                    funded,
                    &mut left,
                    &mut full,
                ));
                continue;
            }
            let inputs = match input_digests(&suite, base, stop) {
                Ok(i) => i,
                Err(e) => {
                    stop.check()?;
                    suites.push(admit(
                        r,
                        unjudged(r, ("suite-invalid", e)),
                        0,
                        funded,
                        &mut left,
                        &mut full,
                    ));
                    continue;
                }
            };
            // The inputs are pinned with the revision, so a merge that changed a shapes
            // graph leaves the suite unjudged until it is required again.
            if inputs != r.inputs {
                let changed: Vec<&String> = inputs
                    .keys()
                    .chain(r.inputs.keys())
                    .filter(|g| inputs.get(*g) != r.inputs.get(*g))
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect();
                suites.push(admit(
                    r,
                    unjudged(
                        r,
                        (
                            "suite-input-changed",
                            format!(
                                "the inputs of the gate suite <{}> are not the ones pinned with it \
                             (changed: {}); require it again to pin them",
                                r.iri,
                                changed
                                    .iter()
                                    .map(|g| format!("<{g}>"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                        ),
                    ),
                    0,
                    funded,
                    &mut left,
                    &mut full,
                ));
                continue;
            }
            let stored = self.catalog.as_deref();
            let before = left;
            // the suite's header and its inputs, then each result as it is retained
            let header = json_len(&serde_json::json!({
                "suite": r.iri,
                "revision": r.revision,
                "passed": false,
                "inputs": inputs,
                "results": [],
            }));
            let report = match left.checked_sub(header) {
                None => Err(0),
                Some(rest) => {
                    left = rest;
                    run_charged(
                        &suite,
                        &Inputs {
                            before: base,
                            after: candidate,
                            stored,
                            timeout,
                        },
                        &controls,
                        &mut left,
                    )
                }
            };
            // a suite the cancel or the gate's deadline cut short is no verdict
            stop.check()?;
            let Ok(report) = report else {
                full = true;
                left = funded;
                suites.push(too_large(r));
                continue;
            };
            let mut json = report.to_json();
            json["inputs"] = serde_json::json!(inputs);
            // A blocking check that could not run (it timed out, or this build cannot
            // run it) leaves the suite unjudged, and an override never covers it.
            let error = report
                .failed()
                .find(|c| c.status == super::Status::Error)
                .map(|c| c.code.unwrap_or("check-error").to_string());
            let verdict = SuiteVerdict {
                suite_iri: r.iri.clone(),
                revision: r.revision.clone(),
                passed: report.passed(),
                blocked: report
                    .failed()
                    .map(|c| c.check.as_str().to_string())
                    .collect(),
                error,
                report_json: json,
            };
            drop(report);
            // the results were charged as they were retained, and the rest of the
            // record now
            #[cfg(test)]
            if let Some(hook) = &self.before_admit {
                hook();
            }
            suites.push(admit(
                r,
                verdict,
                before - left,
                funded,
                &mut left,
                &mut full,
            ));
        }
        // a verdict assembled after the cancel or the gate's deadline is no verdict
        stop.check()?;
        Ok(GateVerdict {
            passed: suites.iter().all(|s| s.passed),
            suites,
            overridden: None,
            source: None,
            target: None,
        })
    }

    fn record(
        &self,
        verdict: &GateVerdict,
        ctx: &GateRecordContext,
    ) -> sparkles_core::Result<Vec<Quad>> {
        let mut out = Vec::new();
        out.push(index_quad(
            ctx.namespace,
            &ctx.target.branch_id.to_string(),
            ctx.target.seq,
        )?);
        for (i, s) in verdict.suites.iter().enumerate() {
            let overridden = verdict.overridden.as_ref().filter(|_| !s.passed);
            out.extend(suite_record(i, s, overridden, ctx)?);
        }
        Ok(out)
    }
}

// The Gspo range (runs graph, namespace + branch, parent predicate, inline
// integer) is ordered by parent, independently of vocabulary insertion order.
pub(super) fn index_quad(
    namespace: uuid::Uuid,
    branch: &str,
    parent: u64,
) -> sparkles_core::Result<Quad> {
    if parent >= 1 << 59 {
        return Err(sparkles_core::Error::invalid(
            "gate parent exceeds the inline index range",
        ));
    }
    Ok(Quad::new(
        nn(&format!("urn:x-sparkles:checks:index:{namespace}:{branch}")),
        nn(&format!("{}indexedParent", super::NS)),
        Literal::new_typed_literal(parent.to_string(), nn(XSD_INTEGER)),
        nn(RUNS_GRAPH),
    ))
}

/// The quads of the run record of suite `s`, the `i`th of its merge.
fn suite_record(
    i: usize,
    s: &SuiteVerdict,
    overridden: Option<&GateOverride>,
    ctx: &GateRecordContext,
) -> sparkles_core::Result<Vec<Quad>> {
    let g = GraphName::NamedNode(NamedNode::new_unchecked(RUNS_GRAPH));
    let chk = |local: &str| NamedNode::new_unchecked(format!("{}{local}", super::NS));
    let int = |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), nn(XSD_INTEGER)));
    let text = |s: &str| Term::Literal(Literal::new_simple_literal(s));
    let mut out = Vec::new();
    let run = NamedNode::new_unchecked(format!(
        "urn:x-sparkles:checks:run:{}:{}:{}:{i}",
        ctx.namespace, ctx.target.branch_id, ctx.target.seq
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
    if let Some(o) = overridden {
        add(chk("overriddenBy"), text(&o.principal));
        add(chk("overrideReason"), text(&o.reason));
        for c in &s.blocked {
            if let Ok(c) = NamedNode::new(c) {
                add(chk("overriddenCheck"), c.into());
            }
        }
    }
    Ok(out)
}

/// The bytes a page of run history charges for the quad of predicate `p` and object
/// `o`, or `None` for an object it does not keep.
fn quad_bytes(p: &str, o: &Term) -> Option<usize> {
    let object = match o {
        Term::Literal(l) => l
            .value()
            .len()
            .saturating_add(l.datatype().as_str().len())
            .saturating_add(l.language().map_or(0, str::len)),
        Term::NamedNode(n) => n.as_str().len(),
        _ => return None,
    };
    Some(
        RUN_QUAD_BYTES
            .saturating_add(p.len())
            .saturating_add(object),
    )
}

/// The bytes a typed value that the store keeps inline, such as a commit number or a
/// timestamp, is charged beyond its written form, since it can decode to a longer
/// canonical form.
const INLINE_TERM_SLACK: usize = 32;

/// The bytes a page of run history charges at most for the record of `s`. The record is
/// built with the widest context a merge can give it, and every blocked check is
/// charged the `chk:overriddenCheck` quad an override would add. An override's
/// principal and reason are not charged, and [`MAX_RUN_MERGE_BYTES`] leaves room for
/// them.
pub(super) fn record_bytes(s: &SuiteVerdict) -> usize {
    let widest = sparkles_core::branch::NamedCommitRef {
        branch: None,
        branch_id: uuid::Uuid::nil(),
        seq: u64::MAX,
    };
    let ctx = GateRecordContext {
        namespace: uuid::Uuid::nil(),
        source: widest.clone(),
        target: widest,
        // the last millisecond of the year 9999, the widest timestamp of four digits
        at_millis: 253_402_300_799_999,
    };
    let Ok(quads) = suite_record(0, s, None, &ctx) else {
        return usize::MAX;
    };
    let typed = |o: &Term| matches!(o, Term::Literal(l) if l.datatype().as_str() != XSD_STRING && l.language().is_none());
    let check = format!("{}overriddenCheck", super::NS);
    quads
        .iter()
        .filter_map(|q| {
            quad_bytes(q.predicate.as_str(), &q.object).map(|n| {
                n.saturating_add(if typed(&q.object) {
                    INLINE_TERM_SLACK
                } else {
                    0
                })
            })
        })
        .chain(s.blocked.iter().map(|c| {
            RUN_QUAD_BYTES
                .saturating_add(check.len())
                .saturating_add(c.len())
        }))
        .fold(0, usize::saturating_add)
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
    require_with(store, branch, iris, &Default::default())
}

/// [`require`] whose wait for the branch's writer and whose reads stop when `o` is
/// cancelled or past its deadline. The suites and the digests of their inputs are read
/// from the branch's head under its writer lock, so they are pinned on the state the
/// next merge starts from.
pub fn require_with(
    store: &Store,
    branch: &str,
    iris: &[String],
    o: &sparkles_core::guard::WriteOptions,
) -> sparkles_core::Result<Vec<RequiredSuite>> {
    store.set_required_suites_with(branch, o, |snap| {
        let stop = Stop {
            deadline: o.deadline,
            cancel: o.cancel.as_deref(),
        };
        let mut out = Vec::with_capacity(iris.len());
        for iri in iris {
            let suite = read_suite_until(snap, iri, stop).map_err(|(code, msg)| {
                stop.check()
                    .err()
                    .unwrap_or_else(|| sparkles_core::Error::invalid(format!("{code}: {msg}")))
            })?;
            let inputs = input_digests(&suite, snap, stop).map_err(|e| {
                stop.check()
                    .err()
                    .unwrap_or_else(|| sparkles_core::Error::invalid(format!("suite-invalid: {e}")))
            })?;
            out.push(RequiredSuite {
                iri: iri.clone(),
                revision: suite.revision(),
                inputs,
            });
        }
        Ok(out)
    })
}

/// A run record read from the runs graph.
#[derive(Clone, Debug, Default, PartialEq)]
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
        self.clone().into_json(stale)
    }

    /// [`to_json`](Self::to_json) without copying the report.
    pub fn into_json(self, stale: Option<&[String]>) -> serde_json::Value {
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
        });
        // moved, not serialized again
        j["report"] = self.report;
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
    let Some(namespace) = snap.runs_namespace() else {
        return Ok(Vec::new());
    };
    let prefix = format!("urn:x-sparkles:checks:run:{namespace}:");
    let mut by: BTreeMap<String, Vec<(String, Term)>> = BTreeMap::new();
    for t in triples {
        if let oxrdf::NamedOrBlankNode::NamedNode(s) = t.subject
            && s.as_str().starts_with(&prefix)
        {
            by.entry(s.into_string())
                .or_default()
                .push((t.predicate.into_string(), t.object));
        }
    }
    let mut out: Vec<RunRecord> = by
        .into_iter()
        .filter_map(|(iri, props)| decode_record(iri, &props))
        .collect();
    out.sort_by(|a, b| {
        (a.target_branch.as_str(), a.parent_commit, a.iri.as_str()).cmp(&(
            b.target_branch.as_str(),
            b.parent_commit,
            b.iri.as_str(),
        ))
    });
    Ok(out)
}

/// The run record of subject `iri` with properties `props`, if it is one.
fn decode_record(iri: String, props: &[(String, Term)]) -> Option<RunRecord> {
    let local = |p: &str| p.strip_prefix(super::NS).map(str::to_string);
    let lit = |t: &Term| match t {
        Term::Literal(l) => Some(l.value().to_string()),
        Term::NamedNode(n) => Some(n.as_str().to_string()),
        _ => None,
    };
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
    for (p, o) in props {
        if p == RDF_TYPE {
            is_run |= matches!(o, Term::NamedNode(n) if n.as_str() == format!("{}Run", super::NS));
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
        return None;
    }
    if !ov.principal.is_empty() {
        ov.checks.sort();
        r.overridden = Some(ov);
    }
    Some(r)
}

/// The most run records one page of [`runs_page`] holds.
pub const MAX_RUNS_PAGE: usize = 1000;

/// The bytes of decoded run records after which a page of [`runs_page`] ends, at the
/// end of the merge that passes them. A page holds at least one whole merge.
pub const MAX_RUNS_PAGE_BYTES: usize = 16 << 20;

/// The most bytes of decoded run records of one merge. A gate under the default budgets
/// charges each record as a page charges it and keeps them within
/// [`MAX_GATE_REPORT_BYTES`], so a merge's records fit. The 16 MiB beyond it hold an
/// override's principal and reason, each at most 4096 bytes, on every record. Records
/// past it are passed over as records a gate cannot have written, and the next page
/// starts after that merge.
pub const MAX_RUN_MERGE_BYTES: usize = MAX_GATE_REPORT_BYTES + (16 << 20);

/// The bytes each decoded quad of a run record is charged at least.
const RUN_QUAD_BYTES: usize = 64;

/// A page of the run records of one branch's gated merges, oldest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunsPage {
    pub runs: Vec<RunRecord>,
    /// the parent commit to pass as `after` for the next page, when there is one
    pub next: Option<u64>,
}

/// The decode budgets of a page of run history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunsBudget {
    /// the bytes after which the page ends at the end of a merge
    pub page_bytes: usize,
    /// the most bytes of one merge's records
    pub merge_bytes: usize,
}

impl Default for RunsBudget {
    /// [`MAX_RUNS_PAGE_BYTES`] and [`MAX_RUN_MERGE_BYTES`].
    fn default() -> RunsBudget {
        RunsBudget {
            page_bytes: MAX_RUNS_PAGE_BYTES,
            merge_bytes: MAX_RUN_MERGE_BYTES,
        }
    }
}

/// The run records of the gated merges into the branch with id `branch_id` whose parent
/// commit follows `after`, oldest first, in whole merges of at least `limit` records
/// (at most [`MAX_RUNS_PAGE`]) when that many remain, within the default
/// [`RunsBudget`]. Seek past the cursor in the branch's managed index and
/// decode only this page. Legacy records lack a trusted namespace.
pub fn runs_page(
    snap: &Snapshot,
    branch_id: &str,
    after: Option<u64>,
    limit: usize,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
) -> sparkles_core::Result<RunsPage> {
    runs_page_within(
        snap,
        branch_id,
        after,
        limit,
        RunsBudget::default(),
        deadline,
        cancel,
    )
}

/// [`runs_page`] within the decode budgets `budget`.
pub fn runs_page_within(
    snap: &Snapshot,
    branch_id: &str,
    after: Option<u64>,
    limit: usize,
    budget: RunsBudget,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
) -> sparkles_core::Result<RunsPage> {
    let stop = Stop { deadline, cancel };
    stop.check()?;
    let Some(namespace) = snap.runs_namespace() else {
        return Ok(RunsPage::default());
    };
    indexed_page(
        snap, branch_id, after, limit, budget, stop, namespace, RUNS_GRAPH,
    )
}

#[cfg(test)]
pub(super) fn fixture_page(
    snap: &Snapshot,
    branch_id: &str,
    after: Option<u64>,
    limit: usize,
    budget: RunsBudget,
) -> sparkles_core::Result<RunsPage> {
    indexed_page(
        snap,
        branch_id,
        after,
        limit,
        budget,
        Stop::default(),
        uuid::Uuid::nil(),
        "urn:fixture",
    )
}

#[allow(clippy::too_many_arguments)]
fn indexed_page(
    snap: &Snapshot,
    branch_id: &str,
    after: Option<u64>,
    limit: usize,
    budget: RunsBudget,
    stop: Stop<'_>,
    namespace: uuid::Uuid,
    graph: &str,
) -> sparkles_core::Result<RunsPage> {
    use sparkles_core::{id::Id, store::MAX_REQUIRED_SUITES};
    let limit = limit.clamp(1, MAX_RUNS_PAGE);
    let first = after.map_or(0, |a| a.saturating_add(1));
    if first >= 1 << 59 {
        return Ok(RunsPage::default());
    }
    let Some(g) = sparkles_core::validation::graph_id(snap, graph) else {
        return Ok(RunsPage::default());
    };
    let Some(s) = snap.lookup_iri(&format!(
        "urn:x-sparkles:checks:index:{namespace}:{branch_id}"
    )) else {
        return Ok(RunsPage::default());
    };
    let Some(p) = snap.lookup_iri(&format!("{}indexedParent", super::NS)) else {
        return Ok(RunsPage::default());
    };
    let prefix = format!("urn:x-sparkles:checks:run:{namespace}:{branch_id}:");
    let mut parents = Vec::new();
    let key = |n| [g.0, s.0, p.0, Id::from_i64(n).unwrap().0];
    snap.scan_between_checked(
        Perm::Gspo,
        key(first as i64),
        key((1 << 59) - 1),
        || stop.check(),
        |c| {
            let mut see = |k: Key| {
                parents.push(Id(k[3]).as_i64() as u64);
                parents.len() <= limit
            };
            match c {
                Chunk::Block(b, start, end) => Ok((start..end).all(|i| see(b.key(i)))),
                Chunk::Row(k) => Ok(see(k)),
            }
        },
    )?;
    let mut found = Vec::new();
    let mut more = false;
    for parent in parents {
        stop.check()?;
        if found.len() >= limit {
            more = true;
            break;
        }
        for i in 0..MAX_REQUIRED_SUITES {
            let Some(sid) = snap.lookup_iri(&format!("{prefix}{parent}:{i}")) else {
                break;
            };
            let mut exists = false;
            snap.scan_checked(
                Perm::Gspo,
                &[g.0, sid.0],
                || stop.check(),
                |_| {
                    exists = true;
                    Ok(false)
                },
            )?;
            if !exists {
                break;
            }
            found.push((parent, i, sid.0));
        }
    }
    let predicates = RunPredicates::of(snap);
    // whole merges: the page ends at a parent commit
    let mut end = found.len().min(limit);
    while end < found.len() && end > 0 && found[end].0 == found[end - 1].0 {
        end += 1;
    }
    let mut out = Vec::with_capacity(end);
    let mut page_bytes = 0usize;
    let mut i = 0;
    while i < end {
        let parent = found[i].0;
        let group_end = found[i..end]
            .iter()
            .position(|f| f.0 != parent)
            .map_or(end, |n| i + n);
        // a page past its budget ends before the next merge, after at least one
        if i > 0 && page_bytes >= budget.page_bytes {
            return Ok(RunsPage {
                runs: out,
                next: Some(found[i - 1].0),
            });
        }
        let mut merge_bytes = 0usize;
        let mut over = false;
        let start = out.len();
        for &(parent, index, sid) in &found[i..group_end] {
            stop.check()?;
            let left = budget.merge_bytes.saturating_sub(merge_bytes);
            let iri = format!("{prefix}{parent}:{index}");
            match decode_run(snap, g.0, sid, iri, &predicates, left, stop)? {
                Some((r, n)) => {
                    merge_bytes += n;
                    if r.target_branch == branch_id && r.parent_commit == parent {
                        out.push(r);
                    }
                }
                // a merge past its budget is passed over whole
                None => {
                    over = true;
                    break;
                }
            }
        }
        if over {
            out.truncate(start);
            merge_bytes = budget.merge_bytes;
        }
        page_bytes = page_bytes.saturating_add(merge_bytes);
        i = group_end;
    }
    let next = (end < found.len() || more).then(|| found[end - 1].0);
    Ok(RunsPage { runs: out, next })
}

/// The ids of the predicates a run record holds, which a page resolves once. A quad with
/// another predicate is passed over without its object being decoded.
struct RunPredicates(Vec<(u64, String)>);

impl RunPredicates {
    fn of(snap: &Snapshot) -> RunPredicates {
        let chk = [
            "suite",
            "revision",
            "passed",
            "sourceBranch",
            "sourceCommit",
            "targetBranch",
            "parentCommit",
            "report",
            "input",
            "overriddenBy",
            "overrideReason",
            "overriddenCheck",
        ]
        .map(|l| format!("{}{l}", super::NS));
        RunPredicates(
            [RDF_TYPE.to_string(), DCT_CREATED.to_string()]
                .into_iter()
                .chain(chk)
                .filter_map(|p| Some((snap.lookup_iri(&p)?.0, p)))
                .collect(),
        )
    }

    fn get(&self, id: u64) -> Option<&str> {
        self.0
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, p)| p.as_str())
    }
}

/// The bytes past twice what is left of a page's budget that one term's decoding may
/// reserve before the term is refused. Decoding reserves at most the term's own stored
/// key: a delta term reserves its key's length, and the vocabulary grows its scratch
/// exactly to the prefix and suffix of the wanted key, never to a neighbour's. The key
/// holds the value, the datatype and the language with a few bytes of tags, so the
/// bound never refuses a term that a page would keep.
const TERM_SCRATCH_SLACK: usize = 4096;

#[cfg(test)]
thread_local! {
    /// The terms this thread's history pages refused before decoding them.
    pub(super) static REFUSED_TERMS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn refused_term() {
    #[cfg(test)]
    REFUSED_TERMS.with(|c| c.set(c.get() + 1));
}

/// The run record of subject `sid` of graph `g`, named `iri`, and the bytes it was
/// charged, or `None` once it would be charged more than `left`. Only the quads of
/// `predicates` are decoded, and only their literal and IRI objects are kept, each
/// charged [`quad_bytes`]. A term is refused before its decoding reserves more than
/// twice `left`. A subject that holds no run record decodes to a default record, which
/// names no branch.
fn decode_run(
    snap: &Snapshot,
    g: u64,
    sid: u64,
    iri: String,
    predicates: &RunPredicates,
    left: usize,
    stop: Stop<'_>,
) -> sparkles_core::Result<Option<(RunRecord, usize)>> {
    let mut props: Vec<(String, Term)> = Vec::new();
    let mut charged = 0usize;
    let mut over = false;
    let scratch = left.saturating_mul(2).saturating_add(TERM_SCRATCH_SLACK);
    snap.scan_checked(
        Perm::Gspo,
        &[g, sid],
        || stop.check(),
        |c| {
            let mut add = |k: Key| -> sparkles_core::Result<bool> {
                let q = Perm::Gspo.to_quad(&k);
                let Some(p) = predicates.get(q[1].0) else {
                    return Ok(true);
                };
                if charged.saturating_add(RUN_QUAD_BYTES + p.len()) > left {
                    over = true;
                    return Ok(false);
                }
                let mut refused = false;
                let term = snap.term_controlled(
                    q[2],
                    &mut |n| {
                        if n > scratch {
                            refused = true;
                            return Err(sparkles_core::Error::invalid(
                                "a run record term past the page's budget",
                            ));
                        }
                        Ok(())
                    },
                    &mut || stop.check(),
                );
                let term = match term {
                    Ok(Some(t)) => t,
                    Ok(None) => return Ok(true),
                    Err(_) if refused => {
                        refused_term();
                        over = true;
                        return Ok(false);
                    }
                    Err(e) => return Err(e),
                };
                let Some(n) = quad_bytes(p, &term) else {
                    return Ok(true);
                };
                charged = charged.saturating_add(n);
                if charged > left {
                    over = true;
                    return Ok(false);
                }
                props.push((p.to_string(), term));
                Ok(true)
            };
            match c {
                Chunk::Block(b, s, e) => {
                    for i in s..e {
                        if !add(b.key(i))? {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                }
                Chunk::Row(k) => add(k),
            }
        },
    )?;
    if over {
        return Ok(None);
    }
    Ok(Some((
        decode_record(iri, &props).unwrap_or_default(),
        charged,
    )))
}

/// The inputs of `record` that `snap` holds differently: `suite` when the suite is
/// missing, invalid or at another revision, and each input graph whose digest changed.
/// Empty when the record is current. Stored queries are not checked (see
/// [`Staleness`]).
pub fn stale_inputs(record: &RunRecord, snap: &Snapshot) -> Vec<String> {
    Staleness::new(snap, None, None, None)
        .of(record)
        .unwrap_or_else(|_| vec![record.suite.clone()])
}

/// The most bytes of what a [`Staleness`] remembers of the suites and input graphs it
/// read, past which it forgets them and reads them again when a later record names them.
pub const MAX_STALENESS_MEMO_BYTES: usize = 16 << 20;

/// What the staleness of a record needs of its suite: its revision, the input graphs it
/// reads, and its checks' pinned stored queries, which are resolved for each record that
/// matches the revision and the inputs.
struct SuiteFacts {
    revision: String,
    inputs: Vec<String>,
    pins: Vec<StoredPin>,
}

/// A check's pinned stored query.
struct StoredPin {
    check: String,
    name: String,
    version: u64,
    digest: Option<String>,
    lint: bool,
}

impl SuiteFacts {
    /// The bytes the facts hold, by the capacities of their strings and vectors.
    fn bytes(&self) -> usize {
        let string = |s: &String| s.capacity() + std::mem::size_of::<String>();
        64 + string(&self.revision)
            + self.inputs.capacity() * std::mem::size_of::<String>()
            + self.inputs.iter().map(String::capacity).sum::<usize>()
            + self.pins.capacity() * std::mem::size_of::<StoredPin>()
            + self
                .pins
                .iter()
                .map(|p| {
                    p.check.capacity()
                        + p.name.capacity()
                        + p.digest.as_ref().map_or(0, String::capacity)
                })
                .sum::<usize>()
    }
}

/// The staleness of run records against one state, which reads each suite and digests
/// each input graph once however many records name it, within
/// [`MAX_STALENESS_MEMO_BYTES`] of what it remembers.
pub struct Staleness<'a> {
    snap: &'a Snapshot,
    stored: Option<&'a crate::stored::Catalog>,
    stop: Stop<'a>,
    suites: BTreeMap<String, Option<SuiteFacts>>,
    digests: BTreeMap<String, Option<String>>,
    memo_bytes: usize,
    memo_cap: usize,
}

impl<'a> Staleness<'a> {
    /// Staleness against `snap`. With `stored`, a check whose pinned stored query no
    /// longer resolves to its digest makes the record stale with the check's IRI. The
    /// reads stop at `deadline` or when `cancel` is set.
    pub fn new(
        snap: &'a Snapshot,
        stored: Option<&'a crate::stored::Catalog>,
        deadline: Option<Instant>,
        cancel: Option<&'a AtomicBool>,
    ) -> Staleness<'a> {
        Staleness {
            snap,
            stored,
            stop: Stop { deadline, cancel },
            suites: BTreeMap::new(),
            digests: BTreeMap::new(),
            memo_bytes: 0,
            memo_cap: MAX_STALENESS_MEMO_BYTES,
        }
    }

    /// The same staleness remembering at most `bytes` of what it read. What it already
    /// remembers past that bound is forgotten.
    pub fn with_memo_bytes(mut self, bytes: usize) -> Staleness<'a> {
        self.memo_cap = bytes;
        if self.memo_bytes > bytes {
            self.suites.clear();
            self.digests.clear();
            self.memo_bytes = 0;
        }
        self
    }

    /// The bytes of what it remembers now.
    pub fn memo_bytes(&self) -> usize {
        self.memo_bytes
    }

    /// Make room for an entry of `bytes`: `false` when it is larger than the whole memo
    /// and is not remembered, and otherwise the memo is forgotten when it would pass
    /// its bound.
    fn room(&mut self, bytes: usize) -> bool {
        if bytes > self.memo_cap {
            return false;
        }
        if self.memo_bytes.saturating_add(bytes) > self.memo_cap {
            self.suites.clear();
            self.digests.clear();
            self.memo_bytes = 0;
        }
        self.memo_bytes += bytes;
        true
    }

    /// The facts of the suite `iri`, or `None` when it is missing or invalid. `Err` when
    /// the reads were stopped.
    fn facts(&self, iri: &str) -> sparkles_core::Result<Option<SuiteFacts>> {
        let Ok(suite) = read_suite_until(self.snap, iri, self.stop) else {
            self.stop.check()?;
            return Ok(None);
        };
        let mut pins: Vec<StoredPin> = suite
            .checks()
            .iter()
            .filter_map(|c| match &c.kind {
                CheckKind::Query(super::Query::Stored {
                    name,
                    version,
                    digest,
                })
                | CheckKind::LintStored(super::Query::Stored {
                    name,
                    version,
                    digest,
                }) => Some(StoredPin {
                    lint: matches!(c.kind, CheckKind::LintStored(_)),
                    check: c.iri.as_str().to_string(),
                    name: name.clone(),
                    version: *version,
                    digest: digest.clone(),
                }),
                _ => None,
            })
            .collect();
        pins.shrink_to_fit();
        let facts = SuiteFacts {
            revision: suite.revision(),
            inputs: input_graphs(&suite),
            pins,
        };
        self.stop.check()?;
        Ok(Some(facts))
    }

    /// The checks of `pins` whose stored query no longer resolves to its pin. `Err` when
    /// a lookup was stopped, which is never a stale check.
    fn unresolved(&self, pins: &[StoredPin]) -> sparkles_core::Result<Vec<String>> {
        let mut out = Vec::new();
        let Some(catalog) = self.stored else {
            return Ok(out);
        };
        for p in pins {
            let mut stopped = None;
            let r = super::run::resolve_stored(
                Some(catalog),
                &p.name,
                p.version,
                p.digest.as_ref(),
                p.lint,
                &mut || {
                    self.stop.check().map_err(|e| {
                        stopped = Some(e);
                        ("stopped", String::new())
                    })
                },
            );
            if let Some(e) = stopped {
                return Err(e);
            }
            if r.is_err() {
                out.push(p.check.clone());
            }
        }
        Ok(out)
    }

    /// The inputs of `record` that the state holds differently, as [`stale_inputs`]
    /// gives them. `Err` when the reads were stopped, also when the stop came during the
    /// work of an answer. A record whose suite revision or inputs differ is answered
    /// before any stored query is looked up.
    pub fn of(&mut self, record: &RunRecord) -> sparkles_core::Result<Vec<String>> {
        self.stop.check()?;
        let mut out = Vec::new();
        // a suite too large to remember is used once
        let mut once = None;
        if !self.suites.contains_key(&record.suite) {
            let f = self.facts(&record.suite)?;
            let bytes = record.suite.len() + f.as_ref().map_or(64, SuiteFacts::bytes);
            if self.room(bytes) {
                self.suites.insert(record.suite.clone(), f);
            } else {
                once = Some(f);
            }
        }
        let facts = match &once {
            Some(f) => f.as_ref(),
            None => self.suites.get(&record.suite).and_then(Option::as_ref),
        };
        let matching = facts
            .filter(|f| f.revision == record.revision && f.inputs.iter().eq(record.inputs.keys()));
        let Some(f) = matching else {
            out.push(record.suite.clone());
            self.stop.check()?;
            return Ok(out);
        };
        out.extend(self.unresolved(&f.pins)?);
        for (g, d) in &record.inputs {
            let now = match self.digests.get(g) {
                Some(now) => now.clone(),
                None => {
                    let now = graph_digest_until(self.snap, g, self.stop).ok();
                    self.stop.check()?;
                    let bytes = g.len() + now.as_ref().map_or(0, String::len) + 64;
                    if self.room(bytes) {
                        self.digests.insert(g.clone(), now.clone());
                    }
                    now
                }
            };
            if now.as_ref() != Some(d) {
                out.push(g.clone());
            }
        }
        // an answer assembled after the stop is no answer
        self.stop.check()?;
        Ok(out)
    }
}

#[cfg(test)]
mod memo_tests {
    use super::*;

    /// The input graphs of a suite with many checks on one graph keep no room for the
    /// duplicates, and the staleness memo charges what its facts hold by capacity (C31).
    #[test]
    fn suite_facts_are_charged_what_they_hold() {
        let chk = |l: &str| NamedNode::new_unchecked(format!("{}{l}", super::super::NS));
        let suite = NamedNode::new_unchecked("urn:example:many");
        let graph = NamedNode::new_unchecked("urn:example:shapes");
        let mut triples = vec![Triple::new(suite.clone(), nn(RDF_TYPE), chk("Suite"))];
        for n in 0..256 {
            let c = NamedNode::new_unchecked(format!("urn:example:many#c{n}"));
            triples.push(Triple::new(suite.clone(), chk("check"), c.clone()));
            triples.push(Triple::new(c.clone(), nn(RDF_TYPE), chk("ShaclCheck")));
            triples.push(Triple::new(c, chk("shapesGraph"), graph.clone()));
        }
        let suite = Suite::from_triples(triples).unwrap();
        let inputs = input_graphs(&suite);
        assert_eq!(inputs, vec!["urn:example:shapes".to_string()]);
        assert_eq!(inputs.capacity(), 1, "the duplicates' room is kept");
        let facts = SuiteFacts {
            revision: suite.revision(),
            inputs,
            pins: Vec::new(),
        };
        let held = facts.inputs.capacity() * std::mem::size_of::<String>()
            + facts.inputs[0].capacity()
            + facts.revision.capacity();
        assert!(facts.bytes() >= held, "{} < {held}", facts.bytes());
    }
}

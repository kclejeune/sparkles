//! The runner: each check of a suite on a candidate state, with inputs from the state the
//! change starts from.

use super::{Check, CheckKind, DataGraph, Query, Severity, Shapes, Suite};
use crate::store::Snapshot;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The most messages one result keeps.
pub const MAX_MESSAGES: usize = 20;

/// The most bytes of one message a result keeps. A longer message is cut at a character
/// boundary and ends with `…`, so a result retains at most about 80 KiB of messages and a
/// suite of [`super::MAX_CHECKS`] checks about 21 MiB.
pub const MAX_MESSAGE_BYTES: usize = 4096;

/// What a check found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// it ran and found nothing
    Passed,
    /// it ran and found something
    Failed,
    /// it could not run: an input is missing or invalid, the build lacks the checker, or
    /// it timed out. An error never passes.
    Error,
}

impl Status {
    /// `passed`, `failed` or `error`.
    pub fn name(self) -> &'static str {
        match self {
            Status::Passed => "passed",
            Status::Failed => "failed",
            Status::Error => "error",
        }
    }
}

/// The result of one check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckResult {
    pub check: oxrdf::NamedNode,
    /// the check type's local name, such as `ShaclCheck`
    pub kind: &'static str,
    pub severity: Severity,
    pub status: Status,
    /// what it found: results, nonconformant nodes, findings or solutions
    pub findings: u64,
    /// why it could not run: `check-unavailable`, `input-missing`, `input-invalid`,
    /// `check-timeout` or `budget-exceeded`
    pub code: Option<&'static str>,
    /// at most [`MAX_MESSAGES`] messages
    pub messages: Vec<String>,
    /// what the check reports beside its findings, each with its own severity. A note
    /// never fails the suite. No check of this build reports one.
    pub notes: Vec<Note>,
    pub millis: u64,
}

/// Something a check reports beside its findings, with its own severity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub severity: Severity,
    /// a stable code
    pub code: &'static str,
    pub count: u64,
    pub message: String,
}

impl CheckResult {
    /// Whether the result fails its suite: a check of severity `sh:Violation` that did not
    /// pass.
    pub fn blocks(&self) -> bool {
        self.severity == Severity::Violation && self.status != Status::Passed
    }
}

/// The results of a suite on one candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuiteReport {
    pub suite: oxrdf::NamedNode,
    pub revision: String,
    pub results: Vec<CheckResult>,
}

impl SuiteReport {
    /// Whether no result blocks.
    pub fn passed(&self) -> bool {
        !self.results.iter().any(CheckResult::blocks)
    }

    /// The results that block.
    pub fn failed(&self) -> impl Iterator<Item = &CheckResult> {
        self.results.iter().filter(|r| r.blocks())
    }

    /// The report as JSON.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "suite": self.suite.as_str(),
            "revision": self.revision,
            "passed": self.passed(),
            "results": self.results.iter().map(CheckResult::to_json).collect::<Vec<_>>(),
        })
    }
}

impl CheckResult {
    /// The result as JSON, as a suite report lists it.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "check": self.check.as_str(),
            "type": self.kind,
            "severity": self.severity.name(),
            "status": self.status.name(),
            "blocks": self.blocks(),
            "findings": self.findings,
            "code": self.code,
            "messages": self.messages,
            "notes": self.notes.iter().map(|n| serde_json::json!({
                "severity": n.severity.name(),
                "code": n.code,
                "count": n.count,
                "message": n.message,
            })).collect::<Vec<_>>(),
            "millis": self.millis,
        })
    }
}

/// The bytes of `v` serialized as compact JSON, counted without building the text.
pub fn json_len(v: &serde_json::Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(b.len());
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count(0);
    // writing to a counter cannot fail
    serde_json::to_writer(&mut c, v).ok();
    c.0
}

/// What a suite runs against.
pub struct Inputs<'a> {
    /// the state the change starts from, which holds the shapes graphs
    pub before: &'a Arc<Snapshot>,
    /// the candidate state the checks judge
    pub after: &'a Arc<Snapshot>,
    /// the dataset's stored queries (`None`: a stored-query check cannot run)
    pub stored: Option<&'a crate::stored::Catalog>,
    /// the bound on each check, from its start (`None`: none). It is cooperative: a check
    /// that is still running when it passes ends at its next check of the deadline, and a
    /// check that ends after it never passes.
    pub timeout: Option<Duration>,
}

/// Resource bounds for each check of a suite. An unset field keeps the checker default.
#[derive(Clone, Debug, Default)]
pub struct GateControls {
    /// Timeout and query budgets. The produced-row allowance is shared across the
    /// queries of one check. Intermediate row and memory bounds apply to each query.
    /// ShEx also uses the memory bound for shared preparation, FOCUS scan workspace
    /// and retained selector output.
    pub budgets: crate::Budgets,
    /// An enclosing operation's deadline. Each check uses the earliest bound.
    pub deadline: Option<Instant>,
    /// An enclosing operation's cancel flag. A check that sees it set stops with
    /// `check-cancelled`, and the checks after it do not start.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Additional cancellation sources, intersected with `cancel`. A query and a SHACL or
    /// ShEx validation see them while they run. The linter follows `cancel` and the
    /// deadline while it runs, and sees these sources between its steps.
    pub cancellation: Option<crate::task::Cancellation>,
    /// Retained validation results in one check, including SHACL result details.
    /// ShEx counts its expanded associations. Diagnostics count findings across
    /// the selected diagnostics and may report a proven violation if the cap is hit.
    pub max_results: Option<usize>,
    /// Estimated bytes of retained validation results of one check, including
    /// result entries, terms, paths, labels, diagnostic evidence and messages.
    /// This allowance covers the report. Nested query work uses `budgets`.
    pub max_report_bytes: Option<u64>,
    /// A server-wide memory pool the checks' queries take their memory from.
    pub pool: Option<Arc<sparkles_core::sparql::pool::QueryPool>>,
    /// An enclosing operation's count of produced rows. Each check adds to it, and the
    /// allowance in `budgets` bounds the total. Without it each check counts from zero.
    pub work: Option<Arc<AtomicU64>>,
}

/// Run every check of `suite`, in its order. A check that cannot run is an
/// [`Status::Error`] result, never skipped.
pub fn run(suite: &Suite, inputs: &Inputs<'_>) -> SuiteReport {
    run_controlled(suite, inputs, &GateControls::default())
}

/// Run a suite within the given per-check resource bounds. Time bounds are
/// cooperative and include reading and compiling pinned inputs. A late check
/// keeps an already-proven violation. An incomplete check returns an error.
pub fn run_controlled(suite: &Suite, inputs: &Inputs<'_>, controls: &GateControls) -> SuiteReport {
    let mut unbounded = usize::MAX;
    match run_charged(suite, inputs, controls, &mut unbounded) {
        Ok(r) => r,
        Err(_) => unreachable!("an unbounded report budget is never exhausted"),
    }
}

/// [`run_controlled`] within a report budget shared with other suites: each result is
/// charged the bytes of its JSON as it is retained, and `budget` keeps what is left.
/// When the next result would pass it, no further check runs, and `Err` holds the number
/// of checks that ran.
pub fn run_charged(
    suite: &Suite,
    inputs: &Inputs<'_>,
    controls: &GateControls,
    budget: &mut usize,
) -> Result<SuiteReport, usize> {
    let mut results = Vec::with_capacity(suite.checks().len());
    for (ran, c) in suite.checks().iter().enumerate() {
        let r = run_check(c, inputs, controls);
        // the result's JSON and the comma that separates it from the next
        let cost = json_len(&r.to_json()).saturating_add(1);
        match budget.checked_sub(cost) {
            Some(left) => *budget = left,
            None => return Err(ran + 1),
        }
        results.push(r);
    }
    Ok(SuiteReport {
        suite: suite.iri().clone(),
        revision: suite.revision(),
        results,
    })
}

/// What a checker answers: the findings, their messages and its notes, or why it could
/// not run.
type Outcome = Result<(u64, Vec<String>, Vec<Note>), (&'static str, String)>;

/// One check's absolute deadline and query allowance.
struct Bound<'a> {
    deadline: Option<Instant>,
    controls: &'a GateControls,
    work: Option<Arc<AtomicU64>>,
}

impl Bound<'_> {
    fn check(&self) -> Result<(), (&'static str, String)> {
        if cancelled(self.controls) {
            return Err(cancelled_error());
        }
        if expired_at(self.deadline, Instant::now()) {
            return Err(timed_out());
        }
        Ok(())
    }

    /// Every cancellation source of the check, for a checker that takes one.
    #[cfg(any(feature = "shacl", feature = "shex"))]
    fn cancellation(&self) -> Option<crate::task::Cancellation> {
        let flag = self.controls.cancel.clone();
        flag.map(|flag| crate::task::Cancellation::from_flags([flag]))
            .into_iter()
            .chain(self.controls.cancellation.clone())
            .reduce(|a, b| a.combine(&b))
    }

    fn query_options(&self) -> crate::sparql::QueryOptions {
        let mut opts = crate::sparql::QueryOptions {
            deadline: self.deadline,
            cancel: self.controls.cancel.clone(),
            cancellation: self.controls.cancellation.clone(),
            no_cache: true,
            forbid_service: true,
            work: self.work.clone(),
            pool: self.controls.pool.clone(),
            ..Default::default()
        };
        self.controls.budgets.lower(&mut opts);
        opts
    }
}

fn timed_out() -> (&'static str, String) {
    (
        "check-timeout",
        "the check did not finish within its bound".to_string(),
    )
}

fn cancelled(controls: &GateControls) -> bool {
    controls
        .cancel
        .as_ref()
        .is_some_and(|c| c.load(Ordering::Relaxed))
        || controls
            .cancellation
            .as_ref()
            .is_some_and(|c| c.check().is_err())
}

fn cancelled_error() -> (&'static str, String) {
    (
        "check-cancelled",
        "the operation the check ran for was cancelled".to_string(),
    )
}

fn expired_at(deadline: Option<Instant>, now: Instant) -> bool {
    deadline.is_some_and(|deadline| now >= deadline)
}

pub(crate) fn run_check(c: &Check, inputs: &Inputs<'_>, controls: &GateControls) -> CheckResult {
    let t0 = Instant::now();
    if cancelled(controls) {
        return result(c, Err(cancelled_error()), t0);
    }
    let outcome = (|| {
        let mut deadline = controls.deadline;
        for timeout in [inputs.timeout, controls.budgets.timeout]
            .into_iter()
            .flatten()
        {
            let limit = t0.checked_add(timeout).ok_or_else(|| {
                (
                    "input-invalid",
                    "the check's bound is too large".to_string(),
                )
            })?;
            deadline = deadline.into_iter().chain([limit]).min();
        }
        let bound = Bound {
            deadline,
            controls,
            work: controls.work.clone().or_else(|| {
                controls
                    .budgets
                    .max_rows_produced
                    .map(|_| Arc::new(AtomicU64::new(0)))
            }),
        };
        let outcome = within_deadline(deadline, Instant::now, || dispatch(c, inputs, &bound));
        // a cancel that came while the check ran outweighs what the checker answered
        if cancelled(controls) {
            return Err(cancelled_error());
        }
        outcome
    })();
    result(c, outcome, t0)
}

/// Cut `m` to at most [`MAX_MESSAGE_BYTES`] at a character boundary, ending it with `…`.
/// The message keeps no allocation past its length.
pub(super) fn cut_message(m: &mut String) {
    if m.len() <= MAX_MESSAGE_BYTES {
        m.shrink_to_fit();
        return;
    }
    let mut end = MAX_MESSAGE_BYTES - '…'.len_utf8();
    while !m.is_char_boundary(end) {
        end -= 1;
    }
    let mut cut = String::with_capacity(end + '…'.len_utf8());
    cut.push_str(&m[..end]);
    cut.push('…');
    *m = cut;
}

fn within_deadline(
    deadline: Option<Instant>,
    now: impl Fn() -> Instant,
    check: impl FnOnce() -> Outcome,
) -> Outcome {
    if expired_at(deadline, now()) {
        return Err(timed_out());
    }
    let outcome = check();
    // Keep an already-proven violation even if the checker returns after the deadline.
    if expired_at(deadline, now()) && !matches!(outcome, Ok((n, _, _)) if n > 0) {
        return Err(timed_out());
    }
    outcome
}

fn dispatch(c: &Check, inputs: &Inputs<'_>, bound: &Bound<'_>) -> Outcome {
    match &c.kind {
        kind if !kind.available() => Err((
            "check-unavailable",
            format!(
                "this build cannot run chk:{}: its cargo feature is not compiled in",
                kind.type_name()
            ),
        )),
        CheckKind::Shacl {
            shapes,
            data_graph,
            inferences,
        } => shacl(shapes, data_graph, *inferences, inputs, bound),
        CheckKind::Shex { schema, shape_map } => shex(schema, shape_map, inputs, bound),
        CheckKind::Diagnostics {
            diagnostics,
            inferences,
        } => diagnostics_check(diagnostics.clone(), *inferences, inputs, bound),
        CheckKind::UnsatisfiableClasses {
            graphs,
            require_complete,
        } => {
            #[cfg(feature = "ontology")]
            {
                let answer = crate::handles::ontology::check_terminology(
                    inputs.after,
                    graphs,
                    &bound.query_options(),
                )
                .map_err(|e| failure(&e.into()))?;
                if !answer.consistent {
                    return Ok((
                        1,
                        vec!["the terminology is inconsistent".into()],
                        Vec::new(),
                    ));
                }
                if *require_complete && !answer.complete {
                    return Err((
                        "input-invalid",
                        "the terminology classification is incomplete".into(),
                    ));
                }
                let mut messages = Vec::new();
                let mut found = 0;
                for class in answer.taxonomy.unsatisfiable() {
                    bound.check()?;
                    found += 1;
                    if messages.len() < MAX_MESSAGES {
                        messages.push(format!("<{}> is unsatisfiable", class.as_str()));
                    }
                }
                if !answer.complete && messages.len() < MAX_MESSAGES {
                    messages.push("the terminology classification is incomplete".into());
                }
                Ok((found, messages, Vec::new()))
            }
            #[cfg(not(feature = "ontology"))]
            {
                let _ = (graphs, require_complete);
                unreachable!("an unavailable check does not run")
            }
        }
        CheckKind::Conservativity {
            graphs,
            assertions,
            require_complete,
        } => {
            #[cfg(feature = "ontology")]
            {
                conservativity(graphs, *assertions, *require_complete, inputs, bound)
            }
            #[cfg(not(feature = "ontology"))]
            {
                let _ = (graphs, assertions, require_complete);
                unreachable!("an unavailable check does not run")
            }
        }
        CheckKind::Query(q) => query(q, inputs, bound),
        CheckKind::LintShapes(_) | CheckKind::LintStored(_) => lint(&c.kind, inputs, bound),
    }
}

/// The consequences over the names of the state before the change that the change adds or
/// takes away. The first message counts them, the next list the first of them, and the last
/// says when a classification was incomplete.
#[cfg(feature = "ontology")]
fn conservativity(
    graphs: &[oxrdf::NamedNode],
    assertions: bool,
    require_complete: bool,
    inputs: &Inputs<'_>,
    bound: &Bound<'_>,
) -> Outcome {
    let request = crate::handles::ontology::classify::conservativity::ConservativityRequest {
        assertions,
        require_complete,
        list: MAX_MESSAGES - 2,
        text: MAX_MESSAGE_BYTES,
    };
    let answer = crate::handles::ontology::check_conservativity(
        inputs.before,
        inputs.after,
        graphs,
        &request,
        &bound.query_options(),
    )
    .map_err(|e| failure(&e.into()))?;
    let found = answer.added.saturating_add(answer.lost);
    let mut messages = Vec::new();
    if found > 0 {
        messages.push(format!(
            "the change adds {} and loses {} consequences over the {} names the ontology had",
            answer.added, answer.lost, answer.names
        ));
        messages.extend(answer.listed);
    }
    let incomplete = match (answer.complete_before, answer.complete_after) {
        (true, true) => None,
        (false, true) => Some("the state before the change"),
        (true, false) => Some("the state after the change"),
        (false, false) => Some("both states"),
    };
    if let Some(which) = incomplete {
        messages.push(format!(
            "the classification of {which} is incomplete, so a difference can be missing"
        ));
    }
    Ok((found, messages, Vec::new()))
}

fn result(c: &Check, outcome: Outcome, t0: Instant) -> CheckResult {
    let (status, findings, code, mut messages, mut notes) = match outcome {
        Ok((0, m, notes)) => (Status::Passed, 0, None, m, notes),
        Ok((n, m, notes)) => (Status::Failed, n, None, m, notes),
        Err((code, m)) => (Status::Error, 0, Some(code), vec![m], Vec::new()),
    };
    // the report keeps no capacity past what it is charged for
    messages.truncate(MAX_MESSAGES);
    messages.shrink_to_fit();
    for m in &mut messages {
        cut_message(m);
    }
    notes.shrink_to_fit();
    CheckResult {
        check: c.iri.clone(),
        kind: c.kind.type_name(),
        severity: c.severity,
        status,
        findings,
        code,
        messages,
        notes,
        millis: t0.elapsed().as_millis() as u64,
    }
}

/// A checker's error: a timeout, or an input it could not use.
fn failure(e: &anyhow::Error) -> (&'static str, String) {
    let timeout = e.chain().any(|c| {
        matches!(
            c.downcast_ref::<crate::error::Error>(),
            Some(crate::error::Error::Timeout)
        )
    });
    let budget = e.chain().any(|c| {
        matches!(
            c.downcast_ref::<crate::error::Error>(),
            Some(crate::error::Error::BudgetExceeded(_))
        )
    });
    let code = if timeout {
        "check-timeout"
    } else if budget {
        "budget-exceeded"
    } else {
        "input-invalid"
    };
    (code, format!("{e:#}"))
}

#[cfg(feature = "shacl")]
fn shacl(
    shapes: &Shapes,
    data_graph: &DataGraph,
    inferences: bool,
    inputs: &Inputs<'_>,
    bound: &Bound<'_>,
) -> Outcome {
    use sparkles_shacl::{ShapesSyntax, ValidateOptions};
    let mut exclude = vec![super::RUNS_GRAPH.to_string()];
    let shapes = match shapes {
        Shapes::Graph(g) => {
            let Some(shapes) = sparkles_shacl::with_gate_cancel(bound.cancellation(), || {
                sparkles_shacl::Shapes::from_store_for_gate(
                    inputs.before,
                    g.as_str(),
                    bound.deadline,
                )
            })
            .map_err(|e| failure(&e))?
            else {
                return Err((
                    "input-missing",
                    format!(
                        "the shapes graph <{}> is empty in the state the change starts from",
                        g.as_str()
                    ),
                ));
            };
            exclude.push(g.as_str().to_string());
            shapes
        }
        Shapes::Inline(text) => sparkles_shacl::with_gate_cancel(bound.cancellation(), || {
            sparkles_shacl::Shapes::parse_for_gate(
                text,
                ShapesSyntax::Rdf(oxrdfio::RdfFormat::Turtle),
                None,
                bound.deadline,
            )
        })
        .map_err(|e| failure(&e))?,
    };
    bound.check()?;
    // a shape that `sh:deactivated true` turns off selects no focus node
    if !shapes.targeted().any(|shape| !shape.deactivated) {
        return Err((
            "input-invalid",
            "the shapes have no active shape with a target, so the check would validate nothing"
                .to_string(),
        ));
    }
    if let DataGraph::Graphs(gs) = data_graph {
        for g in gs {
            bound.check()?;
            if !holds_data(inputs.after, g).map_err(|e| failure(&e.into()))? {
                return Err((
                    "input-missing",
                    format!("the data graph <{g}> holds no data in the candidate"),
                ));
            }
        }
    }
    let Some(graphs) = data_graph
        .selection()
        .graphs(inputs.after, inferences, &exclude)
    else {
        return Err((
            "input-missing",
            "no data graph of the check holds data in the candidate".to_string(),
        ));
    };
    bound.check()?;
    let opts = ValidateOptions {
        data_graph: graphs.data_graph,
        extra_graphs: graphs.extra_graphs,
        exclude_graphs: graphs.exclude_graphs,
        deadline: bound.deadline,
        cancellation: bound.cancellation(),
        max_results: bound.controls.max_results,
        ..Default::default()
    };
    let report = sparkles_shacl::validate_controlled(
        inputs.after,
        &shapes,
        &opts,
        &bound.query_options(),
        bound.controls.max_report_bytes,
    )
    .map_err(|e| {
        if e.downcast_ref::<sparkles_shacl::TooManyResults>().is_some() {
            ("budget-exceeded", e.to_string())
        } else {
            failure(&e)
        }
    })?;
    if report.conforms {
        return Ok((0, Vec::new(), Vec::new()));
    }
    let messages = report
        .results
        .iter()
        .take(MAX_MESSAGES)
        .map(|r| {
            let sev = r.severity.as_str().rsplit('#').next().unwrap_or_default();
            match r.message() {
                Some(m) => format!("{sev} at {}: {m}", r.focus_node),
                None => format!(
                    "{sev} at {}: {}",
                    r.focus_node,
                    r.source_constraint_component.as_str()
                ),
            }
        })
        .collect();
    Ok((report.results.len().max(1) as u64, messages, Vec::new()))
}

#[cfg(not(feature = "shacl"))]
fn shacl(_: &Shapes, _: &DataGraph, _: bool, _: &Inputs<'_>, _: &Bound<'_>) -> Outcome {
    unreachable!("an unavailable check does not run")
}

#[cfg(feature = "shex")]
fn shex(schema: &str, map: &str, inputs: &Inputs<'_>, bound: &Bound<'_>) -> Outcome {
    use sparkles_shex::NodeSelector;

    let invalid = |what: &str, e: &dyn std::fmt::Display| ("input-invalid", format!("{what}: {e}"));
    let parsed = sparkles_shex::shexc::parser::parse_until(schema, None, &|| {
        bound
            .check()
            .map_err(|(_, m)| sparkles_shex::ParseError::new(m, 1, 1))
    });
    bound.check()?;
    let parsed = parsed.map_err(|e| invalid("the schema", &e))?;
    let compiled = sparkles_shex::compile_until(&parsed, &sparkles_shex::NoImports, &|| {
        bound
            .check()
            .map_err(|(_, m)| sparkles_shex::SchemaError::new(m))
    });
    bound.check()?;
    let compiled = compiled.map_err(|e| invalid("the schema", &e))?;
    if compiled.has_semantic_actions() {
        return Err((
            "input-invalid",
            "the gate's ShEx profile does not support semantic actions".to_string(),
        ));
    }
    bound.check()?;
    let map = sparkles_shex::ShapeMap::parse(map, compiled.prefixes(), compiled.base())
        .map_err(|e| invalid("the shape map", &e))?;
    let is_blank = |term: &oxrdf::Term| matches!(term, oxrdf::Term::BlankNode(_));
    for association in &map.0 {
        let has_blank = match &association.node {
            NodeSelector::Term(term) => is_blank(term),
            NodeSelector::Focus {
                subject, object, ..
            } => subject.as_ref().is_some_and(is_blank) || object.as_ref().is_some_and(is_blank),
            NodeSelector::Sparql(_) => false,
        };
        if has_blank {
            return Err((
                "input-invalid",
                "the shape map names a blank node in a data selector, which requires a store-local identifier"
                    .to_string(),
            ));
        }
    }
    bound.check()?;
    let opts = sparkles_shex::ValidateOptions {
        deadline: bound.deadline,
        cancellation: bound.cancellation(),
        max_results: bound.controls.max_results,
        selector_query: Some(bound.query_options()),
        ..Default::default()
    };
    let results = sparkles_shex::validate_controlled(
        inputs.after,
        &compiled,
        &map,
        &opts,
        bound.controls.max_report_bytes,
    )
    .map_err(|e| {
        if e.downcast_ref::<sparkles_shex::TooManyResults>().is_some() {
            ("budget-exceeded", e.to_string())
        } else {
            failure(&e)
        }
    })?;
    if let Some(warning) = results.warnings.first() {
        return Err((
            "input-invalid",
            format!("the ShEx check skipped work: {warning}"),
        ));
    }
    if results.conforms {
        return Ok((0, Vec::new(), Vec::new()));
    }
    let messages = results
        .results
        .iter()
        .filter(|r| r.status == sparkles_shex::Status::Nonconformant)
        .take(MAX_MESSAGES)
        .map(|r| {
            format!(
                "{} does not conform to {}: {}",
                r.node,
                sparkles_shex::report::label_str(&r.shape),
                r.reason.as_deref().unwrap_or("nonconformant")
            )
        })
        .collect();
    Ok((results.nonconformant.max(1) as u64, messages, Vec::new()))
}

#[cfg(not(feature = "shex"))]
fn shex(_: &str, _: &str, _: &Inputs<'_>, _: &Bound<'_>) -> Outcome {
    unreachable!("an unavailable check does not run")
}

#[cfg(feature = "reasoning")]
fn diagnostics_check(
    checks: Vec<String>,
    inferences: bool,
    inputs: &Inputs<'_>,
    bound: &Bound<'_>,
) -> Outcome {
    use sparkles_reasoner::diagnostics::{CheckStatus, DiagnoseOptions, diagnose_for_gate};
    let opts = DiagnoseOptions {
        checks,
        inferences,
        ..Default::default()
    };
    let report = diagnose_for_gate(
        inputs.after.clone(),
        &opts,
        &bound.query_options(),
        bound.controls.max_results,
        bound.controls.max_report_bytes,
    )
    .map_err(|e| failure(&e))?;
    for o in &report.checks {
        match o.status {
            CheckStatus::Timeout => {
                return Err(("check-timeout", format!("diagnostic {} timed out", o.id)));
            }
            CheckStatus::Error => {
                return Err((
                    "input-invalid",
                    format!(
                        "diagnostic {}: {}",
                        o.id,
                        o.error.as_deref().unwrap_or("failed")
                    ),
                ));
            }
            CheckStatus::Violations | CheckStatus::None | CheckStatus::Truncated => {}
        }
    }
    let total: usize = report.checks.iter().map(|o| o.findings).sum();
    let truncated = report
        .checks
        .iter()
        .any(|o| o.status == CheckStatus::Truncated);
    if total == 0 && truncated {
        return Err((
            "budget-exceeded",
            "diagnostics stopped before they could report a finding".to_string(),
        ));
    }
    let messages = report
        .findings
        .iter()
        .take(MAX_MESSAGES)
        .map(|f| format!("{}: {}", f.check, f.message))
        .collect();
    Ok((total as u64, messages, Vec::new()))
}

#[cfg(not(feature = "reasoning"))]
fn diagnostics_check(_: Vec<String>, _: bool, _: &Inputs<'_>, _: &Bound<'_>) -> Outcome {
    unreachable!("an unavailable check does not run")
}

/// The text of version `version` of stored query `name`, checked as a gate check runs
/// it: the suite pins its digest, the catalog holds the version, it takes no parameters
/// and its text has the pinned digest.
///
/// The catalog lookup waits for a catalog write only while `stop` answers `Ok`, and
/// otherwise answers what `stop` answered.
pub(super) fn resolve_stored(
    stored: Option<&crate::stored::Catalog>,
    name: &str,
    version: u64,
    digest: Option<&String>,
    lint: bool,
    stop: &mut dyn FnMut() -> Result<(), (&'static str, String)>,
) -> Result<String, (&'static str, String)> {
    let Some(digest) = digest else {
        return Err((
            "input-invalid",
            format!(
                "the stored query {name:?} is not pinned by chk:storedQueryDigest, so its text could change under the same version"
            ),
        ));
    };
    let catalog = stored.ok_or_else(|| {
        (
            "input-missing",
            "the dataset's stored queries are not available".to_string(),
        )
    })?;
    let mut stopped = None;
    let found = catalog.get_until(name, Some(version), &mut || {
        stop().map_err(|e| {
            stopped = Some(e);
            sparkles_core::Error::Cancelled
        })
    });
    let s = match found {
        Ok(Some(s)) => s,
        Ok(None) => {
            return Err((
                "input-missing",
                format!("no version {version} of the stored query {name:?}"),
            ));
        }
        Err(e) => {
            return Err(stopped.unwrap_or_else(|| ("input-missing", e.to_string())));
        }
    };
    if s.definition.is_graphql() {
        return Err((
            "input-invalid",
            format!("the stored query {name:?} is a GraphQL query, which a check cannot run"),
        ));
    }
    if !lint && !s.definition.parameters.is_empty() {
        return Err((
            "input-invalid",
            format!("the stored query {name:?} takes parameters, which a check cannot give"),
        ));
    }
    let found = sparkles_core::managed::settings_digest(s.definition.query.as_bytes());
    if *digest != found {
        return Err((
            "input-invalid",
            format!(
                "version {version} of the stored query {name:?} is not the query the suite pinned"
            ),
        ));
    }
    Ok(s.definition.query)
}

#[cfg(feature = "fmt")]
fn lint(kind: &CheckKind, inputs: &Inputs<'_>, bound: &Bound<'_>) -> Outcome {
    use sparkles_fmt::lint::{self, Diagnostic, LintOptions};
    let opts = LintOptions {
        cancel: bound.controls.cancel.clone(),
        deadline: bound.deadline,
        ..Default::default()
    };
    let mut count = 0usize;
    let mut messages = Vec::new();
    let mut bytes = 0u64;
    let mut collect = |source: &str, diagnostics: &[Diagnostic]| {
        bound.check()?;
        for d in diagnostics {
            count += 1;
            if bound.controls.max_results.is_some_and(|n| count > n) {
                return Err(("budget-exceeded", "too many lint diagnostics".into()));
            }
            if messages.len() < MAX_MESSAGES {
                let mut message = format!(
                    "{source} {}:{} [{}] {}",
                    d.line, d.column, d.rule, d.message
                );
                cut_message(&mut message);
                bytes += message.len() as u64;
                if bound.controls.max_report_bytes.is_some_and(|n| bytes > n) {
                    return Err(("budget-exceeded", "lint report too large".into()));
                }
                messages.push(message);
            }
        }
        Ok(())
    };
    let failed = |e: lint::LintError| (e.code(), e.to_string());
    match kind {
        CheckKind::LintStored(Query::Stored {
            name,
            version,
            digest,
        }) => {
            let text = resolve_stored(
                inputs.stored,
                name,
                *version,
                digest.as_ref(),
                true,
                &mut || bound.check(),
            )?;
            let result =
                lint::lint(&text, sparkles_fmt::Language::Sparql, &opts).map_err(failed)?;
            collect(name, &result.diagnostics)?;
        }
        CheckKind::LintShapes(g) => {
            let triples = super::merge::lint_graph(
                inputs.before,
                g.as_str(),
                bound.deadline,
                bound.controls.cancel.as_deref(),
            )
            .map_err(|e| ("input-invalid", e))?;
            let mut quads = Vec::with_capacity(triples.len());
            for t in triples {
                bound.check()?;
                if matches!(
                    t.predicate.as_str().strip_prefix(super::SH),
                    Some("select" | "ask")
                ) && !matches!(&t.object,oxrdf::Term::Literal(l) if l.datatype().as_str() == super::XSD_STRING)
                {
                    return Err((
                        "input-invalid",
                        format!("{} requires a string", t.predicate),
                    ));
                }
                quads.push(t.in_graph(oxrdf::GraphName::DefaultGraph));
            }
            let mut result = Ok(());
            lint::lint_shapes(&quads, &opts, |q, ds| {
                result = collect(&format!("{} {}", q.subject, q.predicate), ds);
                result.is_ok()
            })
            .map_err(failed)?;
            result?;
        }
        _ => unreachable!("a parsed lint check"),
    }
    Ok((count as u64, messages, Vec::new()))
}

#[cfg(not(feature = "fmt"))]
fn lint(_: &CheckKind, _: &Inputs<'_>, _: &Bound<'_>) -> Outcome {
    unreachable!("an unavailable check does not run")
}

fn query(q: &Query, inputs: &Inputs<'_>, bound: &Bound<'_>) -> Outcome {
    let text = match q {
        Query::Inline(t) => t.clone(),
        Query::Stored {
            name,
            version,
            digest,
        } => resolve_stored(
            inputs.stored,
            name,
            *version,
            digest.as_ref(),
            false,
            &mut || bound.check(),
        )?,
    };
    bound.check()?;
    let opts = bound.query_options();
    let started = Instant::now();
    let parsed = crate::sparql::parse_query(&text, None, &[])
        .map_err(|e| failure(&anyhow::Error::new(e)))?;
    crate::sparql::check_no_service(&parsed).map_err(|e| failure(&anyhow::Error::new(e)))?;
    bound.check()?;
    let parse_ms = started.elapsed().as_secs_f64() * 1000.0;
    let r = crate::sparql::execute_query(inputs.after.clone(), &parsed, &opts, parse_ms)
        .map_err(|e| failure(&anyhow::Error::new(e)))?;
    use crate::sparql::QueryKind;
    let n = match r.kind {
        QueryKind::Ask => u64::from(r.boolean),
        _ => r.len() as u64,
    };
    let messages = match (n, r.kind) {
        (0, _) => Vec::new(),
        (_, QueryKind::Ask) => vec!["the query answered true".to_string()],
        (n, QueryKind::Select) => vec![format!("the query returned {n} solutions")],
        (n, _) => vec![format!("the query returned {n} triples")],
    };
    Ok((n, messages, Vec::new()))
}

/// Whether the graph `iri` holds a quad in `snap`: the named graph of that IRI, or the
/// default graph for `urn:x-arq:DefaultGraph`.
#[cfg(feature = "shacl")]
fn holds_data(snap: &Arc<Snapshot>, iri: &str) -> sparkles_core::Result<bool> {
    let id = if iri == sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI {
        crate::id::Id::DEFAULT_GRAPH
    } else {
        match snap.lookup_iri(iri) {
            Some(id) => id,
            None => return Ok(false),
        }
    };
    Ok(snap.count(crate::index::Perm::Gspo, &[id.0])? > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A message past MAX_MESSAGE_BYTES is cut at a character boundary.
    #[test]
    fn a_long_message_is_cut_at_a_character_boundary() {
        let check = Check {
            iri: oxrdf::NamedNode::new_unchecked("urn:check"),
            severity: Severity::Violation,
            label: None,
            kind: CheckKind::Query(Query::Inline("ASK {}".into())),
        };
        let long = "é".repeat(MAX_MESSAGE_BYTES);
        let r = result(
            &check,
            Ok((1, vec![long, "short".into()], Vec::new())),
            Instant::now(),
        );
        assert!(
            r.messages[0].len() <= MAX_MESSAGE_BYTES,
            "{}",
            r.messages[0].len()
        );
        assert!(r.messages[0].ends_with('…'));
        assert_eq!(r.messages[1], "short");
    }

    /// A message cut to its limit keeps no more than the limit allocated, and one within
    /// it keeps no spare capacity, so the report holds only what it is charged for.
    #[test]
    fn a_cut_message_keeps_no_allocation_past_its_limit() {
        let check = Check {
            iri: oxrdf::NamedNode::new_unchecked("urn:check"),
            severity: Severity::Violation,
            label: None,
            kind: CheckKind::Query(Query::Inline("ASK {}".into())),
        };
        let long = "x".repeat(1 << 20);
        let mut short = String::with_capacity(1 << 20);
        short.push_str("short");
        let r = result(
            &check,
            Ok((2, vec![long, short], Vec::new())),
            Instant::now(),
        );
        assert!(
            r.messages[0].capacity() <= MAX_MESSAGE_BYTES,
            "{}",
            r.messages[0].capacity()
        );
        assert!(
            r.messages[1].capacity() <= MAX_MESSAGE_BYTES,
            "{}",
            r.messages[1].capacity()
        );
    }

    #[test]
    fn gate_deadline_is_checked_after_dispatch() {
        let check = Check {
            iri: oxrdf::NamedNode::new_unchecked("urn:check"),
            severity: Severity::Violation,
            label: None,
            kind: CheckKind::Query(Query::Inline("ASK {}".into())),
        };
        let start = Instant::now();
        let deadline = start + Duration::from_secs(1);
        for findings in [0, 1] {
            let now = Cell::new(start);
            let calls = Cell::new(0);
            let outcome = within_deadline(
                Some(deadline),
                || now.get(),
                || {
                    calls.set(calls.get() + 1);
                    now.set(deadline);
                    Ok((findings, Vec::new(), Vec::new()))
                },
            );
            assert_eq!(calls.get(), 1);
            let result = result(&check, outcome, start);
            assert!(result.blocks());
            if findings == 0 {
                assert_eq!(result.status, Status::Error);
                assert_eq!(result.code, Some("check-timeout"));
            } else {
                assert_eq!(result.status, Status::Failed);
                assert_eq!(result.findings, findings);
            }
        }
    }
}

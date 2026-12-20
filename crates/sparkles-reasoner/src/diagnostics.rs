//! Inconsistency diagnostics: a fixed, sound subset of the OWL 2 RL rules whose
//! conclusion is `false` (OWL 2 Profiles §4.3), each checked by one SPARQL SELECT over
//! the query default graph, optionally extended by the materialized inferences. The
//! checks can also run over the merge of chosen graphs ([`DiagnoseOptions::graphs`]).
//!
//! A finding is a genuine inconsistency of the checked graph (the OWL 2 RL/RDF rules are
//! sound). The converse does not hold: finding nothing does **not** establish OWL
//! consistency, and the report never says so.
//!
//! With inferences included, every finding is re-checked with the same bindings over the
//! asserted data alone, so a finding that depends on (possibly outdated) inferences is
//! marked [`Basis::UsesInferences`].

use crate::INFERRED_GRAPH;
use oxrdf::vocab::{rdf, xsd};
use oxrdf::{BlankNode, Literal, NamedNode, Term, Triple};
use serde_json::{Value as J, json};
use sparkles_core::Error;
use sparkles_core::sparql::output::{OutputReservation, OwnedRow, OwnedRows, OwnedTerm};
use sparkles_core::sparql::results::term_json;
use sparkles_core::sparql::{
    CursorOptions, MemoryMeter, QueryBatch, QueryOptions, QueryResult, select_cursor,
};
use sparkles_core::store::{Generation, Snapshot};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

const OWL_NOTHING: &str = "http://www.w3.org/2002/07/owl#Nothing";
const OWL_THING: &str = "http://www.w3.org/2002/07/owl#Thing";
const OWL_MEMBERS: &str = "http://www.w3.org/2002/07/owl#members";
const OWL_MAX_QUALIFIED_CARDINALITY: &str = "http://www.w3.org/2002/07/owl#maxQualifiedCardinality";
const OWL_TARGET_INDIVIDUAL: &str = "http://www.w3.org/2002/07/owl#targetIndividual";

/// The note every report carries.
pub const NOTE: &str = "Checks a fixed subset of OWL 2 RL inconsistency rules; 'none-found' does not establish OWL consistency.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Inconsistency,
    Warning,
}

impl Severity {
    pub fn name(self) -> &'static str {
        match self {
            Severity::Inconsistency => "inconsistency",
            Severity::Warning => "warning",
        }
    }
}

/// How class membership `T(x, C)` is tested.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Closure {
    /// `?x rdf:type/rdfs:subClassOf* ?C` (sound under RDFS `rdfs9`/`rdfs11`, OWL 2 RL
    /// `cax-sco`)
    #[default]
    Subclass,
    /// only stated types: `?x rdf:type ?C`
    None,
}

impl Closure {
    pub fn name(self) -> &'static str {
        match self {
            Closure::Subclass => "subclass",
            Closure::None => "none",
        }
    }

    pub fn parse(s: &str) -> Option<Closure> {
        match s {
            "subclass" => Some(Closure::Subclass),
            "none" => Some(Closure::None),
            _ => None,
        }
    }

    fn type_path(self) -> &'static str {
        match self {
            Closure::Subclass => "rdf:type/rdfs:subClassOf*",
            Closure::None => "rdf:type",
        }
    }
}

/// One check: an id, the rules it implements, and its query (`diagnostics/{id}.rq`).
pub struct Check {
    pub id: &'static str,
    pub rules: &'static [&'static str],
    pub severity: Severity,
    pub query: &'static str,
}

/// The checks, in report order.
pub const CHECKS: &[Check] = &[
    Check {
        id: "nothing-member",
        rules: &["cls-nothing2", "cax-sco"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/nothing-member.rq"),
    },
    Check {
        id: "disjoint-classes",
        rules: &["cax-dw"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/disjoint-classes.rq"),
    },
    Check {
        id: "all-disjoint-classes",
        rules: &["cax-adc"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/all-disjoint-classes.rq"),
    },
    Check {
        id: "complement-classes",
        rules: &["cls-com", "cax-sco"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/complement-classes.rq"),
    },
    Check {
        id: "max-cardinality-zero",
        rules: &["cls-maxc1", "cax-sco"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/max-cardinality-zero.rq"),
    },
    Check {
        id: "max-qualified-cardinality-zero",
        rules: &["cls-maxqc1", "cls-maxqc2", "cax-sco"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/max-qualified-cardinality-zero.rq"),
    },
    Check {
        id: "same-different",
        rules: &["eq-diff1", "eq-ref", "eq-sym", "eq-trans", "dt-eq"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/same-different.rq"),
    },
    Check {
        id: "all-different",
        rules: &[
            "eq-diff2", "eq-diff3", "eq-ref", "eq-sym", "eq-trans", "dt-eq",
        ],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/all-different.rq"),
    },
    Check {
        id: "functional-literal-conflict",
        rules: &["prp-fp", "dt-diff", "eq-diff1"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/functional-literal-conflict.rq"),
    },
    Check {
        id: "max-cardinality-literal-conflict",
        rules: &["cls-maxc2", "cls-maxqc4", "dt-diff", "eq-diff1"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/max-cardinality-literal-conflict.rq"),
    },
    Check {
        id: "same-as-literal-conflict",
        rules: &["dt-diff", "eq-diff1", "eq-sym", "eq-trans"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/same-as-literal-conflict.rq"),
    },
    Check {
        id: "irreflexive-property",
        rules: &["prp-irp"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/irreflexive-property.rq"),
    },
    Check {
        id: "asymmetric-property",
        rules: &["prp-asyp"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/asymmetric-property.rq"),
    },
    Check {
        id: "disjoint-properties",
        rules: &["prp-pdw"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/disjoint-properties.rq"),
    },
    Check {
        id: "all-disjoint-properties",
        rules: &["prp-adp"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/all-disjoint-properties.rq"),
    },
    Check {
        id: "negative-property-assertion",
        rules: &["prp-npa1", "prp-npa2", "dt-eq"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/negative-property-assertion.rq"),
    },
    Check {
        id: "thing-empty",
        rules: &["thing-nonempty"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/thing-empty.rq"),
    },
    Check {
        id: LITERAL_NOT_IN_DATATYPE,
        rules: &["dt-not-type", "dt-type2", "prp-rng"],
        severity: Severity::Inconsistency,
        query: include_str!("../diagnostics/datatype-range.rq"),
    },
    Check {
        id: "unsatisfiable-class",
        rules: &["lint"],
        severity: Severity::Warning,
        query: include_str!("../diagnostics/unsatisfiable-class.rq"),
    },
];

/// The id of the check of literals outside the value space of their datatype.
pub const LITERAL_NOT_IN_DATATYPE: &str = "literal-not-in-datatype";

/// The checks named by `ids` (all of them when empty), in report order, or the first
/// unknown id.
pub fn select_checks(ids: &[String]) -> Result<Vec<&'static Check>, String> {
    if let Some(bad) = ids
        .iter()
        .find(|i| !CHECKS.iter().any(|c| c.id == i.as_str()))
    {
        return Err(bad.clone());
    }
    Ok(CHECKS
        .iter()
        .filter(|c| ids.is_empty() || ids.iter().any(|i| i == c.id))
        .collect())
}

/// Largest accepted `limit`.
pub const MAX_LIMIT: usize = 10_000;

#[derive(Clone, Debug)]
pub struct DiagnoseOptions {
    /// check ids; empty = all
    pub checks: Vec<String>,
    /// findings per check (at most [`MAX_LIMIT`])
    pub limit: usize,
    /// extend the checked graph by [`INFERRED_GRAPH`]
    pub inferences: bool,
    /// The graphs whose merge is checked: graph IRIs, or [`DEFAULT_GRAPH`] for the
    /// default graph. Empty checks the query default graph.
    pub graphs: Vec<String>,
    pub closure: Closure,
    /// for the whole report
    pub timeout: Option<Duration>,
    /// prefixes for the messages (rdf, rdfs, owl and xsd are always known)
    pub prefixes: Vec<(String, String)>,
    /// the query memory grant the checks' queries charge (`None`: they are not counted
    /// in a pool)
    pub grant: Option<Arc<sparkles_core::sparql::pool::PoolGrant>>,
}

impl Default for DiagnoseOptions {
    fn default() -> Self {
        DiagnoseOptions {
            checks: Vec::new(),
            limit: 100,
            inferences: false,
            graphs: Vec::new(),
            closure: Closure::Subclass,
            timeout: None,
            prefixes: Vec::new(),
            grant: None,
        }
    }
}

/// The name of the default graph among [`DiagnoseOptions::graphs`].
pub const DEFAULT_GRAPH: &str = "default";

/// Check the graph names of [`DiagnoseOptions::graphs`]: `default` or absolute IRIs,
/// without duplicates. Returns the bad name.
pub fn parse_graphs<S: AsRef<str>>(names: &[S]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for n in names {
        let n = n.as_ref().trim();
        if n != DEFAULT_GRAPH && NamedNode::new(n).is_err() {
            return Err(n.to_string());
        }
        if !out.iter().any(|g| g == n) {
            out.push(n.to_string());
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckStatus {
    Violations,
    None,
    Truncated,
    Timeout,
    Error,
}

impl CheckStatus {
    pub fn name(self) -> &'static str {
        match self {
            CheckStatus::Violations => "violations",
            CheckStatus::None => "none",
            CheckStatus::Truncated => "truncated",
            CheckStatus::Timeout => "timeout",
            CheckStatus::Error => "error",
        }
    }
}

#[derive(Clone, Debug)]
pub struct CheckOutcome {
    pub id: &'static str,
    pub rules: &'static [&'static str],
    pub severity: Severity,
    pub status: CheckStatus,
    /// findings reported (at most `limit`)
    pub findings: usize,
    pub millis: u64,
    pub error: Option<String>,
}

/// Whether a finding also holds over the asserted data alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    Asserted,
    UsesInferences,
}

impl Basis {
    pub fn name(self) -> &'static str {
        match self {
            Basis::Asserted => "asserted",
            Basis::UsesInferences => "uses-inferences",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Evidence {
    One(Term),
    Many(Vec<Term>),
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub check: &'static str,
    pub rule: &'static str,
    pub severity: Severity,
    pub focus: Term,
    pub evidence: Vec<(&'static str, Evidence)>,
    pub basis: Basis,
    pub message: String,
}

impl Finding {
    fn retained_bytes(&self) -> u64 {
        use sparkles_core::sparql::output::term_bytes;
        let payload = |term: &Term| term_bytes(term).unwrap_or(u64::MAX);
        let mut bytes = (std::mem::size_of::<Self>() as u64)
            .saturating_add(self.message.len() as u64)
            .saturating_add(payload(&self.focus));
        for (_, evidence) in &self.evidence {
            bytes = bytes.saturating_add(std::mem::size_of::<(&str, Evidence)>() as u64);
            match evidence {
                Evidence::One(term) => bytes = bytes.saturating_add(payload(term)),
                Evidence::Many(terms) => {
                    for term in terms {
                        bytes = bytes
                            .saturating_add(std::mem::size_of::<Term>() as u64)
                            .saturating_add(payload(term));
                    }
                }
            }
        }
        bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportStatus {
    ViolationsFound,
    NoneFound,
    Incomplete,
}

impl ReportStatus {
    pub fn name(self) -> &'static str {
        match self {
            ReportStatus::ViolationsFound => "violations-found",
            ReportStatus::NoneFound => "none-found",
            ReportStatus::Incomplete => "incomplete",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiagnosticsReport {
    /// the snapshot's commit (`seq`)
    pub commit: u64,
    pub computed_at: String,
    pub inferences: bool,
    /// the checked graphs ([`DiagnoseOptions::graphs`]); empty for the query default graph
    pub graphs: Vec<String>,
    pub closure: Closure,
    pub status: ReportStatus,
    pub checks: Vec<CheckOutcome>,
    pub findings: Vec<Finding>,
}

impl DiagnosticsReport {
    /// The JSON report (`diagnosticsFormat: 1`), without the `dataset` member and with
    /// only `included` in `scope.inferences`: the caller adds what it knows.
    pub fn to_json(&self) -> J {
        let checks: Vec<J> = self
            .checks
            .iter()
            .map(|c| {
                let mut o = json!({
                    "id": c.id,
                    "rules": c.rules,
                    "severity": c.severity.name(),
                    "status": c.status.name(),
                    "findings": c.findings,
                    "millis": c.millis,
                });
                if let Some(e) = &c.error {
                    o["error"] = e.clone().into();
                }
                o
            })
            .collect();
        let findings: Vec<J> = self
            .findings
            .iter()
            .map(|f| {
                let evidence: serde_json::Map<String, J> = f
                    .evidence
                    .iter()
                    .map(|(k, v)| {
                        let v = match v {
                            Evidence::One(t) => term_json(t),
                            Evidence::Many(ts) => J::Array(ts.iter().map(term_json).collect()),
                        };
                        (k.to_string(), v)
                    })
                    .collect();
                json!({
                    "check": f.check,
                    "rule": f.rule,
                    "severity": f.severity.name(),
                    "focus": term_json(&f.focus),
                    "evidence": evidence,
                    "basis": f.basis.name(),
                    "message": f.message,
                })
            })
            .collect();
        let mut scope = json!({
            "graph": "default",
            "inferences": { "included": self.inferences },
            "closure": self.closure.name(),
        });
        if !self.graphs.is_empty() {
            scope["graph"] = "graphs".into();
            scope["graphs"] = self.graphs.clone().into();
        }
        json!({
            "diagnosticsFormat": 1,
            "commit": self.commit,
            "computedAt": self.computed_at,
            "scope": scope,
            "status": self.status.name(),
            "note": NOTE,
            "checks": checks,
            "findings": findings,
        })
    }

    /// The report as RDF: one `spk:DiagnosticsReport` (`spk:` is `urn:x-sparkles:`)
    /// whose findings use the SHACL result properties (`sh:focusNode`,
    /// `sh:resultSeverity`, `sh:resultMessage`, `sh:sourceConstraintComponent`). There is
    /// no `sh:conforms`: finding nothing does not establish consistency.
    pub fn to_rdf(&self, ctx: &ReportContext<'_>) -> Vec<Triple> {
        let mut out = Vec::new();
        let mut add = |s: &BlankNode, p: NamedNode, o: Term| out.push(Triple::new(s.clone(), p, o));
        let report = BlankNode::default();
        let s = |v: &str| Term::Literal(Literal::new_simple_literal(v));
        let int = |v: u64| Term::Literal(Literal::new_typed_literal(v.to_string(), xsd::INTEGER));
        let bool_ = |v: bool| Term::Literal(Literal::from(v));
        add(
            &report,
            rdf::TYPE.into_owned(),
            spk("DiagnosticsReport").into(),
        );
        if let Some(d) = ctx.dataset {
            add(&report, spk("dataset"), s(d));
        }
        add(&report, spk("commit"), int(self.commit));
        add(
            &report,
            spk("computedAt"),
            Literal::new_typed_literal(&self.computed_at, xsd::DATE_TIME).into(),
        );
        add(&report, spk("status"), s(self.status.name()));
        add(&report, spk("note"), s(NOTE));
        add(&report, spk("closure"), s(self.closure.name()));
        for g in &self.graphs {
            let o = match NamedNode::new(g.as_str()) {
                Ok(n) if g != DEFAULT_GRAPH => n.into(),
                _ => s(g),
            };
            add(&report, spk("graph"), o);
        }
        add(&report, spk("inferencesIncluded"), bool_(self.inferences));
        if self.inferences {
            if let Some(p) = ctx.profile {
                add(&report, spk("inferencesProfile"), s(p));
            }
            if let Some(stale) = ctx.stale {
                add(&report, spk("inferencesStale"), bool_(stale));
            }
            if let Some(n) = ctx.commits_since {
                add(&report, spk("commitsSince"), int(n));
            }
        }
        for c in &self.checks {
            let node = BlankNode::default();
            add(&report, spk("check"), node.clone().into());
            add(&node, spk("id"), s(c.id));
            for r in c.rules {
                add(&node, spk("rule"), s(r));
            }
            add(&node, spk("severity"), s(c.severity.name()));
            add(&node, spk("status"), s(c.status.name()));
            add(&node, spk("findings"), int(c.findings as u64));
            add(&node, spk("millis"), int(c.millis));
            if let Some(e) = &c.error {
                add(&node, spk("error"), s(e));
            }
        }
        let mut lists = Vec::new();
        for f in &self.findings {
            let node = BlankNode::default();
            add(&report, sh("result"), node.clone().into());
            add(&node, rdf::TYPE.into_owned(), spk("Finding").into());
            add(&node, sh("focusNode"), f.focus.clone());
            let severity = match f.severity {
                Severity::Inconsistency => "Violation",
                Severity::Warning => "Warning",
            };
            add(&node, sh("resultSeverity"), sh(severity).into());
            add(&node, sh("resultMessage"), s(&f.message));
            add(
                &node,
                sh("sourceConstraintComponent"),
                spk(&format!("check:{}", f.check)).into(),
            );
            add(&node, spk("rule"), s(f.rule));
            add(&node, spk("basis"), s(f.basis.name()));
            for (k, v) in &f.evidence {
                let o = match v {
                    Evidence::One(t) => t.clone(),
                    Evidence::Many(ts) if ts.is_empty() => rdf::NIL.into_owned().into(),
                    Evidence::Many(ts) => {
                        let head = BlankNode::default();
                        lists.push((head.clone(), ts.clone()));
                        head.into()
                    }
                };
                add(&node, spk(k), o);
            }
        }
        // the evidence lists, as RDF collections
        for (head, items) in lists {
            let mut cur = head;
            for (i, t) in items.iter().enumerate() {
                add(&cur, rdf::FIRST.into_owned(), t.clone());
                if i + 1 == items.len() {
                    add(&cur, rdf::REST.into_owned(), rdf::NIL.into_owned().into());
                } else {
                    let next = BlankNode::default();
                    add(&cur, rdf::REST.into_owned(), next.clone().into());
                    cur = next;
                }
            }
        }
        out
    }

    /// Turtle serialization of [`to_rdf`](Self::to_rdf), with the `sh:`, `spk:`, `rdf:`
    /// and `xsd:` prefixes and the context's prefixes.
    pub fn to_turtle(&self, ctx: &ReportContext<'_>) -> String {
        let mut ser = oxttl::TurtleSerializer::new();
        let fixed = [
            ("sh", SH),
            ("spk", SPK),
            ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
            ("xsd", "http://www.w3.org/2001/XMLSchema#"),
        ];
        for (p, ns) in fixed {
            ser = ser.with_prefix(p, ns).expect("valid prefix");
        }
        for (p, ns) in ctx.prefixes {
            if fixed.iter().any(|(f, _)| f == p) {
                continue;
            }
            // a prefix the serializer rejects is left out
            if let Ok(s) = ser.clone().with_prefix(p, ns) {
                ser = s;
            }
        }
        let mut w = ser.for_writer(Vec::new());
        for t in self.to_rdf(ctx) {
            w.serialize_triple(&t)
                .expect("writing to a Vec cannot fail");
        }
        String::from_utf8(w.finish().expect("writing to a Vec cannot fail"))
            .expect("Turtle is UTF-8")
    }
}

/// What the caller knows beyond the report itself, for its RDF form.
#[derive(Clone, Debug, Default)]
pub struct ReportContext<'a> {
    pub dataset: Option<&'a str>,
    /// the profile of the included inferences
    pub profile: Option<&'a str>,
    /// their freshness (`None` when unknown)
    pub stale: Option<bool>,
    pub commits_since: Option<u64>,
    /// prefixes for the Turtle output
    pub prefixes: &'a [(String, String)],
}

/// Namespace of the report vocabulary.
pub const SPK: &str = "urn:x-sparkles:";
const SH: &str = "http://www.w3.org/ns/shacl#";

fn spk(local: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("{SPK}{local}"))
}

fn sh(local: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("{SH}{local}"))
}

/// Literals that a materialization's generalized facts type with a datatype outside of
/// whose value space they are: the facts `lit rdf:type DT`, with `DT` in the OWL 2 RL
/// datatype map, which RDF cannot state and the inferred graph therefore lacks. See
/// [`crate::literal_typings`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiteralTypings {
    /// the commit of the materialization
    pub commit: u64,
    /// the literal and the datatype, each literal outside the datatype's value space
    pub facts: Vec<(Literal, NamedNode)>,
}

/// [`LiteralTypings`] paired with an opaque budget guard that keeps pooled summary
/// credit alive until this wrapper drops. Declared with `typings` before `_held` so
/// `facts` drops before credit returns. Moving the wrapper transfers the facts and
/// their admission together.
#[derive(Debug, Default)]
pub struct GuardedLiteralTypings {
    typings: LiteralTypings,
    _held: Option<crate::budget::Held>,
}

impl PartialEq for GuardedLiteralTypings {
    fn eq(&self, other: &Self) -> bool {
        self.typings == other.typings
    }
}

impl Eq for GuardedLiteralTypings {}

impl std::ops::Deref for GuardedLiteralTypings {
    type Target = LiteralTypings;

    fn deref(&self) -> &Self::Target {
        &self.typings
    }
}

impl AsRef<LiteralTypings> for GuardedLiteralTypings {
    fn as_ref(&self) -> &LiteralTypings {
        &self.typings
    }
}

impl GuardedLiteralTypings {
    pub(crate) fn new(typings: LiteralTypings, held: Option<crate::budget::Held>) -> Self {
        Self {
            typings,
            _held: held,
        }
    }

    /// Borrow the inner [`LiteralTypings`].
    pub fn typings(&self) -> &LiteralTypings {
        &self.typings
    }

    /// Consume the wrapper and return the inner [`LiteralTypings`], releasing any
    /// attached summary credit.
    pub fn into_typings(self) -> LiteralTypings {
        self.typings
    }
}

impl LiteralTypings {
    /// The typings among `facts` that the check reports: a literal subject, `rdf:type`,
    /// and a datatype the literal's value is decided to be outside of.
    pub fn violation(s: &Term, p: &Term, o: &Term) -> Option<(Literal, NamedNode)> {
        match (s, p, o) {
            (Term::Literal(l), Term::NamedNode(p), Term::NamedNode(dt))
                if p.as_str() == rdf::TYPE.as_str()
                    && in_value_space(l, dt.as_str()) == Some(false) =>
            {
                Some((l.clone(), dt.clone()))
            }
            _ => None,
        }
    }
}

/// Run the checks on one snapshot. Unknown check ids are an error; a failing or timed
/// out check is reported in its outcome instead.
pub fn diagnose(snap: Arc<Snapshot>, opts: &DiagnoseOptions) -> anyhow::Result<DiagnosticsReport> {
    diagnose_with(snap, opts, None)
}

/// [`diagnose`], with the literal typings of a materialization's generalized facts for
/// `literal-not-in-datatype` when the checks read the inferences. Their findings are
/// marked [`Basis::UsesInferences`].
pub fn diagnose_with(
    snap: Arc<Snapshot>,
    opts: &DiagnoseOptions,
    typings: Option<&LiteralTypings>,
) -> anyhow::Result<DiagnosticsReport> {
    diagnose_controlled(snap, opts, typings, &DiagnosticControls::default())
}

/// Additional controls shared by entailment diffs and justification oracle calls.
#[derive(Clone, Debug, Default)]
pub struct DiagnosticControls {
    /// Visibility of every diagnostic query, including literal-typing evidence.
    pub access: Option<Arc<sparkles_core::access::GraphAccess>>,
    pub deadline: Option<Instant>,
    pub cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Each query and the decoded rows it retains are held to this estimate.
    pub max_memory: Option<u64>,
    /// Parent memory handle that controlled diagnostic reads reserve from (`None`: unpooled).
    pub memory_parent: Option<crate::ParentHandle>,
}

pub(crate) fn check_control(
    deadline: Option<Instant>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> sparkles_core::Result<()> {
    if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
        return Err(Error::Cancelled);
    }
    if deadline.is_some_and(|limit| Instant::now() >= limit) {
        return Err(Error::Timeout);
    }
    Ok(())
}

/// Run diagnostics within the parent analysis's absolute deadline and memory grant.
pub fn diagnose_controlled(
    snap: Arc<Snapshot>,
    opts: &DiagnoseOptions,
    typings: Option<&LiteralTypings>,
    controls: &DiagnosticControls,
) -> anyhow::Result<DiagnosticsReport> {
    Ok(diagnose_controlled_guarded(snap, opts, typings, controls)?.0)
}

/// Keeps a diagnostic report's allocation admitted across an enclosing analysis.
#[derive(Debug)]
pub struct DiagnosticMemory {
    _held: crate::budget::Held,
}

/// Diagnose and return the report's credit alongside it.
pub fn diagnose_controlled_guarded(
    snap: Arc<Snapshot>,
    opts: &DiagnoseOptions,
    typings: Option<&LiteralTypings>,
    controls: &DiagnosticControls,
) -> anyhow::Result<(DiagnosticsReport, DiagnosticMemory)> {
    let budget = crate::budget::Budget::with_parent(
        controls
            .max_memory
            .map(|m| m.min(usize::MAX as u64) as usize),
        controls.memory_parent.clone(),
    );
    let held = std::cell::RefCell::new(crate::budget::Held::new(&budget));
    let report = diagnose_impl(snap, opts, typings, controls, None, Some(&held), None)?;
    Ok((
        report,
        DiagnosticMemory {
            _held: held.into_inner(),
        },
    ))
}

/// Diagnose a gate candidate with native default graph semantics and a report-wide
/// retention limit. The query deadline, row and memory caps and work counter apply
/// to every diagnostic query, including asserted evidence rechecks.
pub fn diagnose_for_gate(
    snap: Arc<Snapshot>,
    opts: &DiagnoseOptions,
    query: &QueryOptions,
    max_results: Option<usize>,
    max_report_bytes: Option<u64>,
) -> anyhow::Result<DiagnosticsReport> {
    let timeout = query
        .timeout
        .map(|timeout| {
            Instant::now()
                .checked_add(timeout)
                .ok_or_else(|| Error::invalid("diagnostic query timeout overflow"))
        })
        .transpose()?;
    let controls = DiagnosticControls {
        access: query.graphs.clone(),
        deadline: query.deadline.into_iter().chain(timeout).min(),
        cancel: query.cancel.clone(),
        max_memory: query.max_memory_bytes,
        memory_parent: query
            .grant
            .as_ref()
            .map(|g| g.memory_parent())
            .or_else(|| query.pool.as_ref().map(|p| p.work_parent())),
    };
    let gate = Gate {
        query,
        max_results,
        max_report_bytes,
    };
    // The retained findings are held to `max_report_bytes`, and the scratch of the
    // literals that the checks compare to the gate's memory pool. The scratch and the
    // live page of candidates that holds the literals share the gate's one memory limit
    // (`Run::same_value`).
    let scratch = crate::budget::Budget::with_parent(
        controls
            .max_memory
            .map(|m| m.min(usize::MAX as u64) as usize),
        controls.memory_parent.clone(),
    );
    let scratch = std::cell::RefCell::new(crate::budget::Held::new(&scratch));
    diagnose_impl(
        snap,
        opts,
        None,
        &controls,
        Some(&gate),
        None,
        Some(&scratch),
    )
}

struct Gate<'a> {
    query: &'a QueryOptions,
    max_results: Option<usize>,
    max_report_bytes: Option<u64>,
}

fn diagnose_impl(
    snap: Arc<Snapshot>,
    opts: &DiagnoseOptions,
    typings: Option<&LiteralTypings>,
    controls: &DiagnosticControls,
    gate: Option<&Gate<'_>>,
    report_held: Option<&std::cell::RefCell<crate::budget::Held>>,
    scratch_held: Option<&std::cell::RefCell<crate::budget::Held>>,
) -> anyhow::Result<DiagnosticsReport> {
    check_control(controls.deadline, controls.cancel.as_deref())?;
    if let Some(cancellation) = gate.and_then(|gate| gate.query.cancellation.as_ref()) {
        cancellation.check()?;
    }
    let mut visible_options;
    let opts = if controls.access.as_ref().is_some_and(|access| {
        !access.readable(Some(&Term::NamedNode(NamedNode::new_unchecked(
            INFERRED_GRAPH,
        ))))
    }) {
        visible_options = opts.clone();
        visible_options.inferences = false;
        &visible_options
    } else {
        opts
    };
    let checks = select_checks(&opts.checks)
        .map_err(|bad| anyhow::anyhow!("unknown diagnostics check '{bad}'"))?;
    // The report's fixed part is charged like a finding. A refusal of the shared
    // server memory fails the report, and a refusal of its own limit leaves every
    // check with an error, so the report is incomplete rather than absent. The
    // incomplete report builds no prefix map and keeps the caller's graph list only
    // when a charge for that list alone is admitted, since the report's scope must
    // name the checked graphs. A refused scope charge fails the report.
    let mut scaffold_error = None;
    if let Some(held) = report_held {
        let scope = opts.graphs.iter().map(|g| g.len() * 2 + 32).sum::<usize>();
        let names = opts
            .prefixes
            .iter()
            .map(|(p, v)| p.len() + v.len() + 128)
            .sum::<usize>();
        let mut held = held.borrow_mut();
        if let Err(e) = held.try_grow(4096 + scope + names) {
            match (&e, e.core_error()) {
                (crate::budget::BudgetFailure::Local(_), _) => scaffold_error = Some(e.to_string()),
                (
                    _,
                    Some(
                        error @ Error::BudgetExceeded(sparkles_core::Budget {
                            kind: sparkles_core::BudgetKind::Memory,
                            ..
                        }),
                    ),
                ) => scaffold_error = Some(error.to_string()),
                _ => return Err(e.into()),
            }
            held.try_grow(scope)?;
        }
    }
    let limit = opts.limit.clamp(1, MAX_LIMIT);
    let relative = opts
        .timeout
        .and_then(|timeout| Instant::now().checked_add(timeout));
    let deadline = match (controls.deadline, relative) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    // every check of an incomplete scaffold stops before it names a term
    let prefixes: BTreeMap<String, String> = if scaffold_error.is_some() {
        BTreeMap::new()
    } else {
        let mut prefixes = sparkles_core::io::standard_prefixes();
        prefixes.extend(opts.prefixes.iter().cloned());
        prefixes
    };
    let names = Names::new(&prefixes);
    let mut outcomes = Vec::new();
    let mut findings = Vec::new();
    let report_bytes = gate
        .and_then(|gate| gate.max_report_bytes)
        .map(sparkles_core::validation::ReportBytes::new);
    for check in checks {
        if controls
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(Error::Cancelled.into());
        }
        let t0 = Instant::now();
        let mut out = CheckOutcome {
            id: check.id,
            rules: check.rules,
            severity: check.severity,
            status: CheckStatus::None,
            findings: 0,
            millis: 0,
            error: None,
        };
        if let Some(error) = &scaffold_error {
            out.status = CheckStatus::Error;
            out.error = Some(error.clone());
            outcomes.push(out);
            continue;
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            out.status = CheckStatus::Timeout;
            outcomes.push(out);
            continue;
        }
        let run = Run {
            snap: &snap,
            check,
            text: check.query.replace("{TYPE}", opts.closure.type_path()),
            deadline,
            inferences: opts.inferences,
            graphs: &opts.graphs,
            names: &names,
            typings: typings.filter(|_| opts.inferences),
            grant: opts.grant.as_ref(),
            access: controls.access.as_ref(),
            cancel: controls.cancel.as_ref(),
            max_memory: controls.max_memory,
            gate_query: gate.map(|gate| gate.query),
            report_bytes: report_bytes.as_ref(),
            report_held,
            scratch_held,
        };
        let limit = gate
            .and_then(|gate| gate.max_results)
            .map_or(limit, |max| limit.min(max.saturating_sub(findings.len())));
        let found = if check.id == LITERAL_NOT_IN_DATATYPE {
            run.paged_findings(limit)
        } else if let Some(order) = literal_conflict_order(check.id) {
            run.paged_conflicts(limit, &order)
        } else {
            run.findings(limit)
        };
        match found {
            Ok((found, truncated)) => {
                out.findings = found.len();
                out.status = if truncated {
                    CheckStatus::Truncated
                } else if found.is_empty() {
                    CheckStatus::None
                } else {
                    CheckStatus::Violations
                };
                findings.extend(found);
            }
            Err(Error::Timeout) => out.status = CheckStatus::Timeout,
            Err(
                error @ Error::BudgetExceeded(sparkles_core::Budget {
                    kind: sparkles_core::BudgetKind::ServerMemory,
                    ..
                }),
            ) => {
                return Err(error.into());
            }
            Err(error @ (Error::BudgetExceeded(_) | Error::Cancelled)) if gate.is_some() => {
                return Err(error.into());
            }
            Err(e) => {
                out.status = CheckStatus::Error;
                out.error = Some(e.to_string());
            }
        }
        out.millis = t0.elapsed().as_millis() as u64;
        outcomes.push(out);
    }
    if controls
        .cancel
        .as_ref()
        .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
    {
        return Err(Error::Cancelled.into());
    }
    let status = if outcomes
        .iter()
        .any(|c| c.severity == Severity::Inconsistency && c.findings > 0)
    {
        ReportStatus::ViolationsFound
    } else if outcomes.iter().any(|c| {
        matches!(c.status, CheckStatus::Timeout | CheckStatus::Error)
            // a check that stopped before it found anything did not finish
            || (c.status == CheckStatus::Truncated && c.findings == 0)
    }) {
        ReportStatus::Incomplete
    } else {
        ReportStatus::NoneFound
    };
    Ok(DiagnosticsReport {
        commit: snap.commit,
        computed_at: sparkles_core::builder::now_rfc3339(),
        inferences: opts.inferences,
        graphs: opts.graphs.clone(),
        closure: opts.closure,
        status,
        checks: outcomes,
        findings,
    })
}

/// One check being run.
struct Run<'a> {
    snap: &'a Arc<Snapshot>,
    check: &'static Check,
    text: String,
    deadline: Option<Instant>,
    inferences: bool,
    graphs: &'a [String],
    names: &'a Names,
    /// the literal typings of the inferences, when the check reads them
    typings: Option<&'a LiteralTypings>,
    grant: Option<&'a Arc<sparkles_core::sparql::pool::PoolGrant>>,
    access: Option<&'a Arc<sparkles_core::access::GraphAccess>>,
    cancel: Option<&'a Arc<std::sync::atomic::AtomicBool>>,
    max_memory: Option<u64>,
    gate_query: Option<&'a QueryOptions>,
    report_bytes: Option<&'a sparkles_core::validation::ReportBytes>,
    report_held: Option<&'a std::cell::RefCell<crate::budget::Held>>,
    /// Where the scratch of a comparison of literals is charged when there is no
    /// `report_held`: a gate's memory pool, apart from its report. Its local limit is
    /// shared with the page of candidates that holds the literals.
    scratch_held: Option<&'a std::cell::RefCell<crate::budget::Held>>,
}

/// The decoded rows retain their own credit. Keep a separate reservation
/// for the finding's copied evidence and message until report admission.
struct StagedFinding {
    finding: Finding,
    rows: Vec<Row>,
    _charge: OutputReservation,
}

enum RowSource {
    Result(QueryResult),
    Page(QueryBatch, Arc<MemoryMeter>),
}

impl RowSource {
    fn variables(&self) -> &[String] {
        match self {
            Self::Result(result) => result.variables(),
            Self::Page(batch, _) => batch.variables(),
        }
    }

    fn output_budget(&self) -> sparkles_core::sparql::output::OutputBudget {
        match self {
            Self::Result(result) => result.output_budget(),
            Self::Page(batch, _) => batch.output_budget(),
        }
    }

    fn live_memory_bytes(&self) -> u64 {
        match self {
            Self::Result(result) => result.live_memory_bytes(),
            Self::Page(_, meter) => meter.live_bytes(),
        }
    }
}

/// A diagnostic row keeps the genuine decoded payload and original names. Two
/// fixed synthetic columns are separately receiving-owned, without a new name map.
struct Row {
    result: RowSource,
    values: OwnedRow,
    extra: [Option<OwnedTerm>; 2],
}
impl Row {
    fn get(&self, name: &str) -> Option<&Term> {
        let extra = match name {
            "range" => self.extra[0].as_ref(),
            "via" => self.extra[1].as_ref(),
            _ => None,
        };
        if let Some(value) = extra {
            return Some(value.as_term());
        }
        let column = self.result.variables().iter().position(|v| v == name)?;
        self.values.values().get(column)?.as_ref()
    }
    fn iter(&self) -> impl Iterator<Item = (&str, &Term)> {
        self.result
            .variables()
            .iter()
            .zip(self.values.values())
            .filter(|(k, _)| {
                !((k.as_str() == "range" && self.extra[0].is_some())
                    || (k.as_str() == "via" && self.extra[1].is_some()))
            })
            .filter_map(|(k, v)| v.as_ref().map(|v| (k.as_str(), v)))
            .chain(
                [("range", &self.extra[0]), ("via", &self.extra[1])]
                    .into_iter()
                    .filter_map(|(k, v)| v.as_ref().map(|v| (k, v.as_term()))),
            )
    }
}
struct DecodedRows {
    result: QueryResult,
    values: OwnedRows,
}
impl DecodedRows {
    fn len(&self) -> usize {
        self.values.len()
    }
    fn terms<'a>(&'a self, name: &str) -> impl Iterator<Item = &'a Term> {
        let column = self.result.variables().iter().position(|v| v == name);
        (0..self.len())
            .filter_map(move |i| self.values.row(i).ok()?.values().get(column?)?.as_ref())
    }
}
struct DecodedRowIter {
    rows: DecodedRows,
    index: usize,
}
impl Iterator for DecodedRowIter {
    type Item = Row;
    fn next(&mut self) -> Option<Self::Item> {
        if self.index == self.rows.len() {
            return None;
        }
        let values = self
            .rows
            .values
            .row_handle(self.index)
            .expect("checked row");
        self.index += 1;
        Some(Row {
            result: RowSource::Result(self.rows.result.clone()),
            values,
            extra: [None, None],
        })
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.rows.len() - self.index;
        (n, Some(n))
    }
}
impl ExactSizeIterator for DecodedRowIter {}
impl IntoIterator for DecodedRows {
    type Item = Row;
    type IntoIter = DecodedRowIter;
    fn into_iter(self) -> Self::IntoIter {
        DecodedRowIter {
            rows: self,
            index: 0,
        }
    }
}

/// Bounds on the requested cursor batch size.
const PAGE_FIRST: usize = 256;
const PAGE_MAX: usize = 16_384;
/// The candidate rows [`Run::paged_findings`] reads at most before it stops and reports
/// the check truncated, and the ill-typed literals it looks up at most.
const CANDIDATES_MAX: usize = 1 << 18;
/// The rows of a finding that the checker probes at most against the
/// asserted data. A finding whose first rows hold only with the inferences is reported as
/// using them, which can only understate what the asserted data show.
const BASIS_PROBES: usize = 8;
/// Keep the assertion query and its binding table bounded independently of the page size.
const PROBE_BATCH: usize = 32;
/// The ill-typed literals [`Run::ill_typed_into`] looks up with one query.
const ILL_TYPED_BATCH: usize = 256;
/// The positions of the delta vocabulary [`ill_typed`] reads under one hold of its lock.
const DELTA_CHUNK: u64 = 4_096;

/// The literal of a vocabulary key when the table decides it is ill-typed for its own
/// datatype: a typed literal of an XSD datatype the check implements, outside that
/// datatype's value space. Simple and language-tagged literals are well typed, and so are
/// the literals inlined in their ids, which take only canonical, valid lexical forms.
fn ill_typed_key(key: &[u8]) -> Option<Literal> {
    if key.first() != Some(&b'"') {
        return None;
    }
    let sep = key.iter().rposition(|&b| b == sparkles_core::id::KEY_SEP)?;
    let dt = key[sep + 1..].strip_prefix(b"^")?;
    let local = std::str::from_utf8(dt.strip_prefix(XSD.as_bytes())?).ok()?;
    family(local)?;
    let lex = std::str::from_utf8(&key[1..sep]).ok()?;
    let dt = std::str::from_utf8(dt).ok()?;
    let lit = Literal::new_typed_literal(lex, NamedNode::new_unchecked(dt));
    (in_value_space(&lit, dt) == Some(false)).then_some(lit)
}

/// The ids of the literals of a snapshot's vocabulary that are ill-typed for their own
/// datatype (see [`ill_typed_key`]).
struct IllTyped {
    /// those of the base vocabulary, in id order, as the generation remembers them
    base: Arc<[sparkles_core::id::Id]>,
    /// the positions of those of the delta vocabulary
    delta: Vec<u64>,
}

impl IllTyped {
    /// The ids, those of the base vocabulary first.
    fn ids(&self) -> impl Iterator<Item = sparkles_core::id::Id> + '_ {
        let base = self.base.iter().copied();
        base.chain(self.delta.iter().map(|&i| sparkles_core::id::Id::delta(i)))
    }
    fn len(&self) -> usize {
        self.base.len() + self.delta.len()
    }
}

/// The ids of the literals of `snap`'s vocabulary that are ill-typed for their own
/// datatype, at most `max`, and a `max`th one more when there are more. The base
/// vocabulary of a generation is read once and its ids are remembered with the generation
/// ([`Generation::ill_typed_literals`]), so they are freed with it. The read holds the
/// generation's lock, so a call that comes meanwhile waits for it, until its deadline,
/// instead of reading the vocabulary again. The delta vocabulary, which grows with each
/// commit, is read each time up to the snapshot's end, a chunk of positions to a hold of
/// its lock, so a writer that adds terms waits for one chunk at most. A deadline that
/// passes during a read is a timeout, and nothing is remembered.
fn ill_typed(
    snap: &Snapshot,
    max: usize,
    deadline: Option<Instant>,
) -> sparkles_core::Result<IllTyped> {
    ill_typed_controlled(snap, max, deadline, None)
}

fn ill_typed_controlled(
    snap: &Snapshot,
    max: usize,
    deadline: Option<Instant>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> sparkles_core::Result<IllTyped> {
    check_control(deadline, cancel)?;
    let generation = &snap.generation;
    let base = {
        let mut slot = if deadline.is_none() && cancel.is_none() {
            generation.ill_typed_literals.lock()
        } else {
            loop {
                check_control(deadline, cancel)?;
                let slice = deadline.map_or(Duration::from_millis(5), |limit| {
                    limit
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(5))
                });
                if let Some(locked) = generation.ill_typed_literals.try_lock_for(slice) {
                    break locked;
                }
            }
        };
        match &*slot {
            // a list that stopped early serves only a cap below its end
            Some((ids, complete)) if *complete || ids.len() > max => ids.clone(),
            _ => {
                let (ids, complete) = scan_base(generation, max + 1, deadline, cancel)?;
                let ids: Arc<[sparkles_core::id::Id]> = ids.into();
                *slot = Some((ids.clone(), complete));
                ids
            }
        }
    };
    let room = (max + 1).saturating_sub(base.len());
    let mut delta = Vec::new();
    let mut at = 0;
    while at < snap.dvocab_len && delta.len() < room {
        check_control(deadline, cancel)?;
        let end = snap.dvocab_len.min(at + DELTA_CHUNK);
        generation.dvocab.with(|v| {
            for i in at..end {
                let key = v.get(i).ok_or_else(missing_diagnostic_key)?;
                if delta.len() < room && ill_typed_key(key).is_some() {
                    delta.push(i);
                }
            }
            Ok::<_, Error>(())
        })?;
        #[cfg(test)]
        DELTA_CHUNK_HOOK.with(|h| {
            if let Some(f) = h.borrow_mut().as_mut() {
                f(generation);
            }
        });
        at = end;
    }
    Ok(IllTyped { base, delta })
}

/// The ids of the literals of `generation`'s base vocabulary that are ill-typed for their
/// own datatype, in id order, at most `max`, and whether they are all of them.
fn scan_base(
    generation: &Generation,
    max: usize,
    deadline: Option<Instant>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> sparkles_core::Result<(Vec<sparkles_core::id::Id>, bool)> {
    #[cfg(test)]
    scan_seam(generation);
    let vocab = &generation.vocab;
    let (lo, hi) = vocab.prefix_range(b"\"");
    let mut found = Vec::new();
    let mut ids: Vec<u64> = Vec::new();
    let mut at = lo;
    while at < hi {
        check_control(deadline, cancel)?;
        let end = hi.min(at + (1 << 16));
        ids.clear();
        ids.extend(at..end);
        let mut decoded = 0;
        vocab.get_sorted(&ids, |id, key| {
            decoded += 1;
            if found.len() < max && ill_typed_key(key).is_some() {
                found.push(vocab.id_for_rank(sparkles_core::vocab::VocabRank(id)));
            }
        });
        if decoded != ids.len() {
            return Err(missing_diagnostic_key());
        }
        if found.len() >= max {
            return Ok((found, false));
        }
        at = end;
    }
    Ok((found, true))
}

fn missing_diagnostic_key() -> Error {
    Error::invalid("missing OWL RL diagnostic vocabulary key")
}

/// The ill-typed literals of `ids`, a batch of [`IllTyped::ids`], in its order. Each is
/// judged again, so an id whose key is not an ill-typed literal is left out.
fn ill_typed_literals(
    snap: &Snapshot,
    ids: &[sparkles_core::id::Id],
) -> sparkles_core::Result<Vec<Literal>> {
    use sparkles_core::id::Tag;
    let mut out = Vec::with_capacity(ids.len());
    let base: Vec<u64> = ids
        .iter()
        .filter(|i| i.tag() == Tag::Vocab)
        .map(|i| snap.generation.vocab.rank_or_end(*i).0)
        .collect();
    let mut decoded = 0;
    snap.generation.vocab.get_sorted(&base, |_, key| {
        decoded += 1;
        out.extend(ill_typed_key(key));
    });
    for i in ids.iter().filter(|i| i.tag() == Tag::Delta) {
        let key = snap.key(*i).ok_or_else(missing_diagnostic_key)?;
        decoded += 1;
        out.extend(ill_typed_key(&key));
    }
    if decoded != ids.len() {
        return Err(missing_diagnostic_key());
    }
    Ok(out)
}

/// Tests only: what [`ill_typed`] calls after each chunk of the delta vocabulary.
#[cfg(test)]
type ChunkHook = Box<dyn FnMut(&Generation)>;

/// Tests only: what [`Run::paged_into`] calls after each page it reads.
#[cfg(test)]
type PageHook = Box<dyn FnMut(Option<Instant>)>;

#[cfg(test)]
thread_local! {
    static CURSORS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ASSERTION_BATCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Simulate a timeout before reading this zero-based page.
    static PAGE_TIMEOUT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// Tests only: called by [`Run::paged_into`] with its deadline after each page of
    /// candidates is read and before they are compared.
    static AFTER_PAGE_HOOK: std::cell::RefCell<Option<PageHook>> =
        const { std::cell::RefCell::new(None) };
    /// Tests only: replaces [`CANDIDATES_MAX`].
    static CANDIDATES_CAP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// Tests only: cancel an asserted-only union query after its setup check.
    static ASSERTED_QUERY_CANCEL: std::cell::Cell<Option<Arc<std::sync::atomic::AtomicBool>>> =
        const { std::cell::Cell::new(None) };
    /// Tests only: called after each chunk of the delta vocabulary that [`ill_typed`]
    /// reads, with the lock of the delta vocabulary released.
    static DELTA_CHUNK_HOOK: std::cell::RefCell<Option<ChunkHook>> =
        const { std::cell::RefCell::new(None) };
}

/// Tests only: the generations whose base vocabulary [`scan_base`] read, once per read,
/// and the generation whose read sleeps first.
#[cfg(test)]
static SCANNED: std::sync::Mutex<(Vec<u64>, Option<u64>)> =
    std::sync::Mutex::new((Vec::new(), None));

#[cfg(test)]
fn scan_seam(generation: &Generation) {
    let slow = {
        let mut s = SCANNED.lock().unwrap();
        s.0.push(generation.uid);
        s.1 == Some(generation.uid)
    };
    if slow {
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Tests only: the reads of `generation`'s base vocabulary.
#[cfg(test)]
fn scans_of(generation: &Generation) -> usize {
    let s = SCANNED.lock().unwrap();
    s.0.iter().filter(|&&u| u == generation.uid).count()
}

/// [`CANDIDATES_MAX`], or the cap a test set.
fn candidates_max() -> usize {
    #[cfg(test)]
    if let Some(n) = CANDIDATES_CAP.with(std::cell::Cell::get) {
        return n;
    }
    CANDIDATES_MAX
}
/// A total order of the rows of `datatype-range.rq`. Every key is an IRI, a blank node
/// or a simple literal, which compare by their strings, and together the keys identify a
/// row of the DISTINCT projection. Pages of this order therefore neither skip nor repeat
/// a row, and the rows of one finding are adjacent.
const CANDIDATE_ORDER: &str = "ORDER BY ?x ?p ?range STR(?lit) DATATYPE(?lit) LANG(?lit) ?via";

/// How deep [`term_key`] reads triple terms nested in the object of a triple term.
const TERM_KEY_TRIPLE_DEPTH: usize = 3;

/// An expression whose value is a string that identifies the RDF term of `e`: its kind,
/// then the label of a blank node, the IRI, the language tag, base direction, datatype,
/// length and lexical form of a literal, or the keys of the subject, predicate and
/// object of a triple term. Each key ends where its own text says it ends, since a
/// blank node label holds no space, an IRI holds no `>`, a language tag and a base
/// direction hold no `@`, a datatype IRI holds no `"` and the lexical form is as long as
/// its stated length, so the keys of the parts of a triple term never run together and
/// no two terms share a key. These are the terms that the N-Triples form of
/// [`Run::key`] distinguishes. A triple term nested more than
/// [`TERM_KEY_TRIPLE_DEPTH`] deep in the object of another has no key, and such rows
/// fall back to the order of the other keys.
fn term_key(e: &str) -> String {
    term_key_at(e, TERM_KEY_TRIPLE_DEPTH)
}

fn term_key_at(e: &str, depth: usize) -> String {
    let node = |e: &str| {
        format!(
            "IF(isBlank({e}), CONCAT(\"_\", <http://jena.apache.org/ARQ/function#bnode>({e}), \" \"), \
             CONCAT(\"<\", STR({e}), \">\"))"
        )
    };
    let literal = format!(
        "CONCAT(\"\\\"\", LANG({e}), \"@\", LANGDIR({e}), \"@\", STR(DATATYPE({e})), \"\\\"\", \
         STR(STRLEN(STR({e}))), \":\", STR({e}))"
    );
    let rest = if depth == 0 {
        literal
    } else {
        format!(
            "IF(isTRIPLE({e}), CONCAT(\"~\", {}, {}, {}), {literal})",
            node(&format!("SUBJECT({e})")),
            node(&format!("PREDICATE({e})")),
            term_key_at(&format!("OBJECT({e})"), depth - 1)
        )
    };
    format!("IF(isBlank({e}) || isIRI({e}), {}, {rest})", node(e))
}

/// The keys of an order that puts the two orders of the pair of terms `?a` and `?b`
/// together: the lesser of their [`term_key`]s, the greater, then the rows that match
/// by term before those that match by value (`?bound` unbound first), then `?a`'s key.
fn unordered_pair_order(a: &str, b: &str, bound: &str) -> String {
    let (ka, kb) = (term_key(&format!("?{a}")), term_key(&format!("?{b}")));
    format!(
        "(IF({ka} <= {kb}, {ka}, {kb})) (IF({ka} <= {kb}, {kb}, {ka})) (BOUND(?{bound})) ({ka})"
    )
}

/// The total order in which [`Run::paged_conflicts`] reads the candidate rows of a check
/// that compares literal values, or `None` for the other checks. Such a check's query
/// finds pairs of distinct literal terms, and only the pairs that the data values of the
/// datatype map decide are findings, different values for the three literal checks and
/// one value for the checks that join by value, so a limit on rows could fill with pairs
/// that are not findings and hide a conflict. The rows of one finding are adjacent in
/// each order: `same-different` and `all-different` find a pair of individuals in either
/// order, which [`Run::key`] counts as one finding, so their orders begin with the
/// unordered pair ([`unordered_pair_order`]) and read its term matches first.
fn literal_conflict_order(check: &str) -> Option<String> {
    const VALUES: &str = "STR(?v1) DATATYPE(?v1) LANG(?v1) STR(?v2) DATATYPE(?v2) LANG(?v2)";
    let pair = || unordered_pair_order("x", "y", "v1");
    Some(match check {
        "functional-literal-conflict" => format!("ORDER BY ?x ?p {VALUES}"),
        "max-cardinality-literal-conflict" => format!("ORDER BY ?r ?x ?q ?p {VALUES}"),
        "same-as-literal-conflict" => format!("ORDER BY ?x {VALUES}"),
        "same-different" => format!("ORDER BY {} {VALUES}", pair()),
        "all-different" => format!("ORDER BY ?d {} ?m {VALUES}", pair()),
        "negative-property-assertion" => {
            "ORDER BY ?a ?x ?p ?t ?y STR(?y) DATATYPE(?y) LANG(?y) STR(?v) DATATYPE(?v) LANG(?v)"
                .to_string()
        }
        _ => return None,
    })
}

impl Run<'_> {
    fn check(&self) -> sparkles_core::Result<()> {
        check_control(self.deadline, self.cancel.map(Arc::as_ref))?;
        if let Some(cancellation) = self.gate_query.and_then(|gate| gate.cancellation.as_ref()) {
            cancellation.check()?;
        }
        Ok(())
    }

    fn native_union(&self) -> bool {
        self.gate_query.is_some() && self.snap.union_default_graph && self.graphs.is_empty()
    }

    fn options(
        &self,
        inferences: bool,
        bindings: Vec<(String, Term)>,
    ) -> sparkles_core::Result<QueryOptions> {
        self.check()?;
        let timeout = match self.deadline {
            Some(d) => Some(
                d.checked_duration_since(Instant::now())
                    .filter(|t| !t.is_zero())
                    .ok_or(Error::Timeout)?,
            ),
            None => None,
        };
        // chosen graphs replace the default graph, as a protocol dataset does
        let mut chosen: Vec<String> = self
            .graphs
            .iter()
            .map(|g| match g.as_str() {
                DEFAULT_GRAPH => "urn:x-arq:DefaultGraph".to_string(),
                g => g.to_string(),
            })
            .collect();
        let mut extra = Vec::new();
        let mut access = self.access.cloned();
        if self.native_union() {
            if !inferences {
                use sparkles_core::access::GraphAccess;
                let mut allowed = access.as_deref().cloned().unwrap_or_else(GraphAccess::all);
                allowed.read = allowed.read.without_iri(INFERRED_GRAPH);
                access = Some(Arc::new(allowed));
            }
        } else if inferences {
            if chosen.is_empty() {
                extra.push(INFERRED_GRAPH.to_string());
            } else {
                chosen.push(INFERRED_GRAPH.to_string());
            }
        }
        let mut query = QueryOptions {
            timeout,
            no_cache: true,
            default_graph_uris: chosen,
            default_graph_extra: extra,
            initial_bindings: bindings,
            grant: self.grant.cloned(),
            graphs: access,
            deadline: self.deadline,
            cancel: self.cancel.cloned(),
            max_memory_bytes: self.max_memory,
            ..Default::default()
        };
        if let Some(gate) = self.gate_query {
            query.timeout = None;
            query.cancellation = gate.cancellation.clone();
            query.grant = gate.grant.clone().or(query.grant);
            query.pool = gate.pool.clone();
            query.max_rows = gate.max_rows;
            query.max_rows_produced = gate.max_rows_produced;
            query.work = gate.work.clone();
            query.spill = gate.spill.clone();
            query.max_spill_bytes = gate.max_spill_bytes;
            query.forbid_service = gate.forbid_service;
        }
        Ok(query)
    }

    fn select(
        &self,
        text: &str,
        inferences: bool,
        bindings: Vec<(String, Term)>,
    ) -> sparkles_core::Result<DecodedRows> {
        let opts = self.options(inferences, bindings)?;
        let result = if self.native_union() && !inferences {
            #[cfg(test)]
            if let Some(flag) = ASSERTED_QUERY_CANCEL.take() {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            sparkles_core::sparql::query_snapshot_prepared(self.snap.clone(), text, opts)?
        } else {
            sparkles_core::sparql::query(self.snap.clone(), text, &opts)?
        };
        self.check()?;
        let values = result.rows()?;
        self.check()?;
        Ok(DecodedRows { result, values })
    }

    fn push_finding(&self, out: &mut Vec<Finding>, finding: Finding) -> sparkles_core::Result<()> {
        if let Some(report) = self.report_bytes {
            report.admit(finding.retained_bytes())?;
        }
        if let Some(held) = self.report_held {
            held.borrow_mut()
                .try_grow(finding.retained_bytes() as usize * 2)
                .map_err(|e| {
                    e.core_error().unwrap_or_else(|| {
                        let limit = self.max_memory.unwrap_or(u64::MAX);
                        Error::BudgetExceeded(sparkles_core::Budget {
                            kind: sparkles_core::BudgetKind::Memory,
                            limit,
                            requested: limit.saturating_add(1),
                        })
                    })
                })?;
        }
        out.push(finding);
        Ok(())
    }

    /// The deduplicated findings (at most `limit`) and whether more remain.
    fn findings(&self, limit: usize) -> sparkles_core::Result<(Vec<Finding>, bool)> {
        let text = format!("{}\nLIMIT {}", self.text, 2 * limit + 2);
        let rows = self.select(&text, self.inferences, Vec::new())?;
        let full = rows.len() >= 2 * limit + 2;
        // group rows by the finding they belong to, in first-seen order
        let mut keys: Vec<String> = Vec::new();
        let mut groups: std::collections::HashMap<String, Vec<Row>> = Default::default();
        for row in rows {
            let Some(key) = self.key(&row) else { continue };
            groups
                .entry(key.clone())
                .or_insert_with(|| {
                    keys.push(key);
                    Vec::new()
                })
                .push(row);
        }
        // a full answer may hide more findings
        let truncated = keys.len() > limit || full;
        keys.truncate(limit);
        let mut out = Vec::with_capacity(keys.len());
        for chunk in keys.chunks(PROBE_BATCH) {
            let rows = chunk.iter().map(|k| &groups[k][0]).collect::<Vec<_>>();
            let asserted = self.assertions(&self.text, &rows)?;
            for (key, held) in chunk.iter().zip(asserted) {
                let basis = if held {
                    Basis::Asserted
                } else {
                    Basis::UsesInferences
                };
                if let Some(f) = self.finding(&groups[key], basis)? {
                    self.push_finding(&mut out, f)?;
                }
            }
        }
        Ok((out, truncated))
    }

    /// The findings of `literal-not-in-datatype`, at most `limit`, and whether more may
    /// exist. They come from three sources, in this order, and a finding of a later one
    /// that an earlier one reported is left out:
    ///
    /// 1. the literals that are ill-typed for their own datatype, found by a scan of the
    ///    vocabulary ([`ill_typed`]) and then looked up in the checked graphs;
    /// 2. the candidates of the range query, judged one by one ([`Run::paged_into`]);
    /// 3. the literal typings of the inferences' generalized facts, when the check reads
    ///    the inferences and the caller has them.
    ///
    /// A deadline after at least one finding returns the findings found, truncated.
    fn paged_findings(&self, limit: usize) -> sparkles_core::Result<(Vec<Finding>, bool)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let r = (|| {
            if self.ill_typed_into(limit, &mut out, &mut seen)? {
                return Ok(true);
            }
            if self.paged_into(limit, &mut out, &mut seen, CANDIDATE_ORDER)? {
                return Ok(true);
            }
            self.typings_into(limit, &mut out)
        })();
        match r {
            Ok(truncated) => Ok((out, truncated)),
            Err(Error::Timeout) if !out.is_empty() => Ok((out, true)),
            Err(e) => Err(e),
        }
    }

    /// The findings of a check that compares literal values, at most `limit`, and whether
    /// more may exist. The candidate pairs are read in pages in the total order `order`
    /// ([`Run::paged_into`]) and judged one by one, so the limit counts findings and not
    /// the pairs whose values are the same. A deadline after at least one finding returns
    /// the findings found, truncated.
    fn paged_conflicts(
        &self,
        limit: usize,
        order: &str,
    ) -> sparkles_core::Result<(Vec<Finding>, bool)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        match self.paged_into(limit, &mut out, &mut seen, order) {
            Ok(truncated) => Ok((out, truncated)),
            Err(Error::Timeout) if !out.is_empty() => Ok((out, true)),
            Err(e) => Err(e),
        }
    }

    /// The findings of the literals that are ill-typed for their own datatype
    /// (`dt-type2`): the literals of the vocabulary that the table decides are outside
    /// their datatype's value space, each with the subjects and properties that have it as
    /// a value in the checked graphs. The literals are decoded and looked up in batches, in
    /// the order of their ids, those of the base vocabulary first, at most
    /// [`CANDIDATES_MAX`] of them. Returns whether the check is truncated.
    fn ill_typed_into(
        &self,
        limit: usize,
        out: &mut Vec<Finding>,
        seen: &mut HashSet<String>,
    ) -> sparkles_core::Result<bool> {
        let max = candidates_max();
        let found = match self.cancel {
            Some(cancel) => {
                ill_typed_controlled(self.snap, max, self.deadline, Some(cancel.as_ref()))?
            }
            None => ill_typed(self.snap, max, self.deadline)?,
        };
        let truncated = found.len() > max;
        let ids: Vec<sparkles_core::id::Id> = found.ids().take(max).collect();
        let via = oxrdf::TermRef::Literal(oxrdf::LiteralRef::new_simple_literal("datatype"));
        for batch in ids.chunks(ILL_TYPED_BATCH) {
            let values: Vec<String> = ill_typed_literals(self.snap, batch)?
                .iter()
                .map(Literal::to_string)
                .collect();
            if values.is_empty() {
                continue;
            }
            let text = format!(
                "SELECT DISTINCT ?x ?p ?lit WHERE {{ VALUES ?lit {{ {} }} ?x ?p ?lit . }}\n\
                 ORDER BY ?x ?p STR(?lit) DATATYPE(?lit) LANG(?lit)\nLIMIT {}",
                values.join(" "),
                limit - out.len() + 1
            );
            let mut rows = self.select(&text, self.inferences, Vec::new())?.into_iter();
            loop {
                let chunk: Vec<_> = rows.by_ref().take(PROBE_BATCH).collect();
                if chunk.is_empty() {
                    break;
                }
                let asserted = self.assertions(
                    "SELECT ?x ?p ?lit WHERE { ?x ?p ?lit }",
                    &chunk.iter().collect::<Vec<_>>(),
                )?;
                for (mut row, held) in chunk.into_iter().zip(asserted) {
                    let Some(Term::Literal(l)) = row.get("lit") else {
                        continue;
                    };
                    let budget = row.result.output_budget();
                    let range = budget.copy_term(oxrdf::TermRef::NamedNode(l.datatype()))?;
                    let via = budget.copy_term(via)?;
                    row.extra = [Some(range), Some(via)];
                    let Some(key) = self.key(&row) else { continue };
                    if seen.contains(&key) {
                        continue;
                    }
                    let Some(mut f) = self.finding(std::slice::from_ref(&row), Basis::Asserted)?
                    else {
                        continue;
                    };
                    if out.len() == limit {
                        return Ok(true);
                    }
                    if !held {
                        f.basis = Basis::UsesInferences;
                    }
                    seen.insert(key);
                    self.push_finding(out, f)?;
                }
            }
        }
        Ok(truncated)
    }

    /// The findings of the literal typings of the inferences that no finding before
    /// names with the same literal and range: each literal with the datatype that types it
    /// and whose value space it is outside of, marked as using the inferences. Only the
    /// literals that the checked graphs hold are reported, looked up
    /// [`ILL_TYPED_BATCH`] at a time, so a typing of a literal in a graph the options leave
    /// out, or deleted since the materialization, is not. Returns whether the check is
    /// truncated.
    fn typings_into(&self, limit: usize, out: &mut Vec<Finding>) -> sparkles_core::Result<bool> {
        let Some(typings) = self.typings else {
            return Ok(false);
        };
        let one = |f: &Finding, name: &str| {
            f.evidence.iter().find_map(|(n, e)| match e {
                Evidence::One(t) if *n == name => Some(t.to_string()),
                _ => None,
            })
        };
        let named: HashSet<(String, String)> = out
            .iter()
            .filter_map(|f| Some((one(f, "literal")?, one(f, "range")?)))
            .collect();
        let mut facts: Vec<(String, &Literal, &NamedNode)> = typings
            .facts
            .iter()
            .map(|(l, dt)| (l.to_string(), l, dt))
            .collect();
        facts.sort_by(|a, b| (&a.0, a.2.as_str()).cmp(&(&b.0, b.2.as_str())));
        facts.dedup_by(|a, b| a.0 == b.0 && a.2 == b.2);
        facts.retain(|(text, lit, dt)| {
            !named.contains(&(text.clone(), Term::NamedNode((*dt).clone()).to_string()))
                && in_value_space(lit, dt.as_str()) == Some(false)
        });
        // only the literals that the checked graphs hold, as for the other sources
        for batch in facts.chunks(ILL_TYPED_BATCH) {
            let mut values: Vec<&str> = batch.iter().map(|f| f.0.as_str()).collect();
            values.dedup();
            let text = format!(
                "SELECT DISTINCT ?lit WHERE {{ VALUES ?lit {{ {} }} ?x ?p ?lit . }}",
                values.join(" ")
            );
            let present: HashSet<String> = self
                .select(&text, self.inferences, Vec::new())?
                .into_iter()
                .filter_map(|row| row.get("lit").map(Term::to_string))
                .collect();
            for (text, lit, dt) in batch {
                if !present.contains(text) {
                    continue;
                }
                if out.len() == limit {
                    return Ok(true);
                }
                let (l, d) = (
                    Term::Literal((*lit).clone()),
                    Term::NamedNode((*dt).clone()),
                );
                let n = |t: &Term| self.names.show(t);
                self.push_finding(out, Finding {
                    check: self.check.id,
                    rule: self.check.rules[0],
                    severity: self.check.severity,
                    message: format!(
                        "{}: the value is not in the value space of {}, which the inferences give as its type",
                        n(&l),
                        n(&d)
                    ),
                    focus: l.clone(),
                    evidence: vec![("range", Evidence::One(d)), ("literal", Evidence::One(l))],
                    basis: Basis::UsesInferences,
                })?;
            }
        }
        Ok(false)
    }

    /// One ordered cursor per check. Carry only the eligible evidence for
    /// the unfinished finding across batches. A group can be larger than a
    /// batch, and its first matching data values can occur on a later page.
    fn paged_into(
        &self,
        limit: usize,
        out: &mut Vec<Finding>,
        seen: &mut HashSet<String>,
        order: &str,
    ) -> sparkles_core::Result<bool> {
        let cap = candidates_max();
        let text = format!("{}\n{order}\nLIMIT {cap}", self.text);
        let opts = self.options(self.inferences, Vec::new())?;
        let mut cursor = select_cursor(
            self.snap.clone(),
            &text,
            &opts,
            &CursorOptions {
                batch_rows: (2 * limit + 2).clamp(PAGE_FIRST, PAGE_MAX),
                ..Default::default()
            },
        )?;
        let meter = Arc::new(cursor.memory_meter());
        let mut count = 0;
        let mut pending: Option<(String, Vec<Row>)> = None;
        let mut ready = Vec::new();
        #[cfg(test)]
        CURSORS.set(CURSORS.get() + 1);
        #[cfg(test)]
        let mut pages = 0usize;
        loop {
            self.check()?;
            #[cfg(test)]
            {
                if PAGE_TIMEOUT.get() == Some(pages) {
                    return Err(Error::Timeout);
                }
                pages += 1;
            }
            let batch = cursor.next_batch()?;
            #[cfg(test)]
            AFTER_PAGE_HOOK.with(|h| {
                if let Some(h) = h.borrow_mut().as_mut() {
                    h(self.deadline);
                }
            });
            self.check()?;
            if let Some(batch) = &batch {
                count += batch.len();
                for i in 0..batch.len() {
                    self.check()?;
                    let row = Row {
                        result: RowSource::Page(batch.clone(), meter.clone()),
                        values: batch.row(i)?,
                        extra: [None, None],
                    };
                    let Some(key) = self.key(&row) else { continue };
                    if pending.as_ref().is_some_and(|(k, _)| *k != key) {
                        self.finish_group(pending.take().unwrap(), seen, &mut ready)?;
                    }
                    if (ready.len() == PROBE_BATCH || out.len() + ready.len() > limit)
                        && self.flush_groups(limit, out, &mut ready)?
                    {
                        return Ok(true);
                    }
                    if seen.contains(&key) || !self.joins_by_value(&row)? {
                        continue;
                    }
                    let (_, rows) = pending.get_or_insert_with(|| (key, Vec::new()));
                    // Other checks name the rule of the first row only.
                    let keep = match self.check.id {
                        "negative-property-assertion" => {
                            rows.first().is_none_or(|r| r.get("t") == row.get("t"))
                        }
                        "same-different" | "all-different" => true,
                        _ => rows.is_empty(),
                    };
                    if keep && rows.len() < BASIS_PROBES {
                        rows.push(row);
                    }
                }
            }
            let done = batch.is_none() || count >= cap;
            if done && let Some(group) = pending.take() {
                self.finish_group(group, seen, &mut ready)?;
            }
            if self.flush_groups(limit, out, &mut ready)? {
                return Ok(true);
            }
            self.check()?;
            if done {
                return Ok(count >= cap);
            }
        }
    }

    // Batch actual findings, not candidates. Even a page of mostly valid
    // literals should require only one asserted-graph lookup.
    fn finish_group(
        &self,
        (key, rows): (String, Vec<Row>),
        seen: &mut HashSet<String>,
        ready: &mut Vec<StagedFinding>,
    ) -> sparkles_core::Result<()> {
        if let Some(finding) = self.finding(&rows, Basis::Asserted)? {
            let charge = rows[0]
                .result
                .output_budget()
                .reserve(finding.retained_bytes())?;
            seen.insert(key);
            ready.push(StagedFinding {
                finding,
                rows,
                _charge: charge,
            });
        }
        Ok(())
    }

    fn flush_groups(
        &self,
        limit: usize,
        out: &mut Vec<Finding>,
        findings: &mut Vec<StagedFinding>,
    ) -> sparkles_core::Result<bool> {
        let remaining = limit - out.len();
        let truncated = findings.len() > remaining;
        findings.truncate(remaining);
        let probes: Vec<_> = findings.iter().flat_map(|item| &item.rows).collect();
        let asserted = self.assertions(&self.text, &probes)?;
        let mut start = 0;
        for StagedFinding {
            mut finding,
            mut rows,
            _charge,
        } in findings.drain(..)
        {
            let end = start + rows.len();
            match asserted[start..end].iter().position(|&held| held) {
                None => finding.basis = Basis::UsesInferences,
                Some(0) => {}
                Some(i) => {
                    rows.swap(0, i);
                    if let Some(f) = self.finding(&rows, Basis::Asserted)? {
                        finding = f;
                    }
                }
            }
            start = end;
            self.push_finding(out, finding)?;
        }
        Ok(truncated)
    }

    /// Give each row its own bound pattern. Initial bindings reach the
    /// triple scans before planning, including inside subqueries. Each arm
    /// returns at most one index and never serializes a blank node as text.
    fn assertions(&self, query: &str, rows: &[&Row]) -> sparkles_core::Result<Vec<bool>> {
        use std::fmt::Write;
        if !self.inferences || rows.is_empty() {
            return Ok(vec![true; rows.len()]);
        }
        // These are fixed diagnostic templates. Only variables use '?' in
        // their WHERE bodies. Prefixes and comments stay outside the arms.
        let (prefix, select) = query
            .split_once("SELECT ")
            .expect("fixed diagnostic SELECT");
        let (_, body) = select
            .split_once("WHERE {")
            .expect("fixed diagnostic WHERE");
        let body = body
            .trim_end()
            .strip_suffix('}')
            .expect("fixed diagnostic body");
        // In these three templates the outer UNION separates the term
        // match from the data-value match. A bound value variable alone
        // would not prevent the term arm from accepting a different proof.
        let value_column = match self.check.id {
            "negative-property-assertion" => Some("v"),
            "same-different" | "all-different" => Some("v1"),
            _ => None,
        };
        let mut hits = vec![false; rows.len()];
        for (chunk, hits) in rows.chunks(PROBE_BATCH).zip(hits.chunks_mut(PROBE_BATCH)) {
            self.check()?;
            // Account for the generated text, including the per-arm variable
            // prefixes, and the copies owned by the initial binding table.
            let arm_bytes = body.len() + 6 * body.matches('?').count() + 80;
            let text_bytes = prefix.len() + 64 + arm_bytes * chunk.len();
            let bytes = chunk
                .iter()
                .flat_map(|r| r.iter())
                .try_fold(text_bytes as u64, |total, (_, term)| {
                    total.checked_add(
                        sparkles_core::sparql::output::term_bytes(term)?.checked_add(256)?,
                    )
                })
                .unwrap_or(u64::MAX);
            let _scratch = chunk[0].result.output_budget().reserve(bytes)?;
            let mut text = String::with_capacity(text_bytes);
            write!(text, "{prefix}SELECT ?__probe WHERE {{ ").unwrap();
            let mut bindings = Vec::new();
            for (index, row) in chunk.iter().enumerate() {
                if index > 0 {
                    text.push_str(" UNION ");
                }
                let pattern = if let Some(column) = value_column {
                    let (term, value) = body.split_once("UNION").expect("fixed value alternatives");
                    if row.get(column).is_some() {
                        value
                    } else {
                        term
                    }
                } else {
                    body
                };
                write!(text, "{{ SELECT ({index} AS ?__probe) WHERE {{ ").unwrap();
                let mut parts = pattern.split('?');
                text.push_str(parts.next().unwrap());
                for part in parts {
                    write!(text, "?__{index}_{part}").unwrap();
                }
                text.push_str(" } LIMIT 1 }");
                for (name, term) in row.iter() {
                    bindings.push((format!("__{index}_{name}"), term.clone()));
                }
            }
            text.push('}');
            #[cfg(test)]
            ASSERTION_BATCHES.set(ASSERTION_BATCHES.get() + 1);
            let result = self.select(&text, false, bindings)?;
            for term in result.terms("__probe") {
                let Term::Literal(id) = term else {
                    return Err(Error::invalid("invalid assertion probe"));
                };
                let slot = id
                    .value()
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| hits.get_mut(i))
                    .ok_or_else(|| Error::invalid("invalid assertion probe index"))?;
                *slot = true;
            }
        }
        Ok(hits)
    }

    /// Whether a candidate row of a check that joins literals by value is a conflict:
    /// a row that matched by term, with its value variables unbound, or one whose two
    /// literals the datatype map decides are one value (`dt-eq`). The rows of the other
    /// checks are judged by [`Run::finding`].
    fn joins_by_value(&self, row: &Row) -> sparkles_core::Result<bool> {
        let (a, b) = match self.check.id {
            "negative-property-assertion" => ("y", "v"),
            "same-different" | "all-different" => ("v1", "v2"),
            _ => return Ok(true),
        };
        match (row.get(a), row.get(b)) {
            (_, None) => Ok(true),
            (Some(x), Some(y)) => Ok(self.same_value(row, x, y)? == Some(true)),
            (None, Some(_)) => Ok(false),
        }
    }

    /// `dt-eq` and `dt-diff` for two terms: whether they are literals of one data value
    /// (see [`crate::datavalue::same_value`]), or `None` when either is not a literal or
    /// has no value in the datatype map. One term is its own value without a decode
    /// when it is not a literal. The scratch of the two canonical literals is admitted to
    /// the report's memory, or to a gate's scratch budget, before it is allocated and
    /// released after, so that a large literal is refused within `max_memory` and the
    /// memory pool. In a gate the scratch also shares `max_memory` with the live bytes of
    /// the query account of `row`, the page of candidates that holds the literals, so
    /// the two together never pass the one limit.
    fn same_value(&self, row: &Row, a: &Term, b: &Term) -> sparkles_core::Result<Option<bool>> {
        let (Term::Literal(a), Term::Literal(b)) = (a, b) else {
            return Ok(None);
        };
        let Some(held) = self.report_held.or(self.scratch_held) else {
            return Ok(crate::datavalue::same_value(a, b));
        };
        let scratch = crate::datavalue::canonical_scratch(a)
            .saturating_add(crate::datavalue::canonical_scratch(b));
        let refused = |requested: u64| {
            let limit = self.max_memory.unwrap_or(u64::MAX);
            Error::BudgetExceeded(sparkles_core::Budget {
                kind: sparkles_core::BudgetKind::Memory,
                limit,
                requested,
            })
        };
        if self.report_held.is_none()
            && let Some(limit) = self.max_memory
        {
            let together = row
                .result
                .live_memory_bytes()
                .saturating_add(scratch as u64);
            if together > limit {
                return Err(refused(together));
            }
        }
        held.borrow_mut().try_grow(scratch).map_err(|e| {
            e.core_error()
                .unwrap_or_else(|| refused(self.max_memory.unwrap_or(u64::MAX).saturating_add(1)))
        })?;
        let same = crate::datavalue::same_value(a, b);
        held.borrow_mut().shrink(scratch);
        Ok(same)
    }

    /// Whether two terms are literals whose data values differ (OWL 2 RL `dt-diff`), as
    /// the OWL 2 datatype map decides it, with the scratch admitted as for
    /// [`Run::same_value`].
    fn different_values(&self, row: &Row, a: &Term, b: &Term) -> sparkles_core::Result<bool> {
        Ok(self.same_value(row, a, b)? == Some(false))
    }

    /// Identity of the finding a row belongs to (unordered pairs are one finding).
    fn key(&self, row: &Row) -> Option<String> {
        let t = |v: &str| row.get(v).map(Term::to_string);
        let pair = |a: &str, b: &str| {
            let (a, b) = (t(a)?, t(b)?);
            Some(if a <= b {
                format!("{a} {b}")
            } else {
                format!("{b} {a}")
            })
        };
        Some(match self.check.id {
            "nothing-member" => t("x")?,
            "disjoint-classes" => format!("{} {}", t("x")?, pair("c1", "c2")?),
            "all-disjoint-classes" => format!("{} {} {}", t("d")?, t("x")?, pair("c1", "c2")?),
            "same-different" => pair("x", "y")?,
            "functional-literal-conflict" => {
                format!("{} {} {}", t("x")?, t("p")?, pair("v1", "v2")?)
            }
            "max-cardinality-literal-conflict" => {
                format!("{} {} {}", t("r")?, t("x")?, pair("v1", "v2")?)
            }
            "same-as-literal-conflict" => format!("{} {}", t("x")?, pair("v1", "v2")?),
            "thing-empty" => format!("{} {} {}", t("s")?, t("p")?, t("o")?),
            "unsatisfiable-class" => t("c")?,
            "complement-classes" => format!("{} {}", t("x")?, pair("c1", "c2")?),
            "max-cardinality-zero" | "max-qualified-cardinality-zero" => {
                format!("{} {}", t("r")?, t("x")?)
            }
            "all-different" => format!("{} {}", t("d")?, pair("x", "y")?),
            "irreflexive-property" => format!("{} {}", t("x")?, t("p")?),
            "asymmetric-property" => format!("{} {}", t("p")?, pair("x", "y")?),
            "disjoint-properties" => {
                format!("{} {} {}", t("x")?, t("y")?, pair("p1", "p2")?)
            }
            "all-disjoint-properties" => {
                format!("{} {} {} {}", t("d")?, t("x")?, t("y")?, pair("p1", "p2")?)
            }
            "negative-property-assertion" => t("a")?,
            LITERAL_NOT_IN_DATATYPE => {
                format!("{} {} {} {}", t("x")?, t("p")?, t("lit")?, t("range")?)
            }
            _ => return None,
        })
    }

    fn finding(&self, rows: &[Row], basis: Basis) -> sparkles_core::Result<Option<Finding>> {
        let row = &rows[0];
        let get = |v: &str| row.get(v).cloned();
        let sorted = |a: Term, b: Term| {
            if a.to_string() <= b.to_string() {
                vec![a, b]
            } else {
                vec![b, a]
            }
        };
        let n = |t: &Term| self.names.show(t);
        let is = |t: &Term, iri: &str| matches!(t, Term::NamedNode(x) if x.as_str() == iri);
        let mut rule = self.check.rules[0];
        let (focus, evidence, message) = match self.check.id {
            "nothing-member" => {
                let (Some(x), Some(_)) = (get("x"), get("type")) else {
                    return Ok(None);
                };
                let mut types: Vec<Term> = Vec::new();
                for r in rows {
                    if let Some(t) = r.get("type")
                        && !types.contains(t)
                    {
                        types.push(t.clone());
                    }
                }
                // the most specific stated type first: owl:Nothing itself last
                types.sort_by_key(|t| matches!(t, Term::NamedNode(n) if n.as_str() == OWL_NOTHING));
                let msg = match &types[0] {
                    Term::NamedNode(t) if t.as_str() == OWL_NOTHING => {
                        format!("{} is an instance of owl:Nothing", n(&x))
                    }
                    t => format!(
                        "{} is an instance of {}, a subclass of owl:Nothing",
                        n(&x),
                        n(t)
                    ),
                };
                let ev = if types.len() == 1 {
                    Evidence::One(types.remove(0))
                } else {
                    Evidence::Many(types)
                };
                (x, vec![("type", ev)], msg)
            }
            "disjoint-classes" => {
                let (Some(x), Some(c1), Some(c2)) = (get("x"), get("c1"), get("c2")) else {
                    return Ok(None);
                };
                let msg = if c1 == c2 {
                    format!(
                        "{} is an instance of {}, which is declared disjoint with itself",
                        n(&x),
                        n(&c1)
                    )
                } else {
                    let c = sorted(c1.clone(), c2.clone());
                    format!(
                        "{} is an instance of the disjoint classes {} and {}",
                        n(&x),
                        n(&c[0]),
                        n(&c[1])
                    )
                };
                (x, vec![("classes", Evidence::Many(sorted(c1, c2)))], msg)
            }
            "all-disjoint-classes" => {
                let (Some(d), Some(x), Some(c1), Some(c2)) =
                    (get("d"), get("x"), get("c1"), get("c2"))
                else {
                    return Ok(None);
                };
                let c = sorted(c1, c2);
                let msg = format!(
                    "{} is an instance of {} and {}, which {} declares pairwise disjoint",
                    n(&x),
                    n(&c[0]),
                    n(&c[1]),
                    n(&d)
                );
                (
                    x,
                    vec![("axiom", Evidence::One(d)), ("classes", Evidence::Many(c))],
                    msg,
                )
            }
            "same-different" => {
                let (Some(x), Some(y)) = (get("x"), get("y")) else {
                    return Ok(None);
                };
                let values = get("v1").zip(get("v2"));
                let msg = if let Some((v1, v2)) = &values {
                    format!(
                        "{} and {} are declared different but are the same individual: they are the same as {} and {} (owl:sameAs), which are one value",
                        n(&x),
                        n(&y),
                        n(v1),
                        n(v2)
                    )
                } else if x == y {
                    format!("{} is declared different from itself", n(&x))
                } else {
                    format!(
                        "{} and {} are declared different but are the same individual (owl:sameAs)",
                        n(&x),
                        n(&y)
                    )
                };
                let mut evidence = vec![("other", Evidence::One(y))];
                if let Some((v1, v2)) = values {
                    evidence.push(("values", Evidence::Many(sorted(v1, v2))));
                }
                (x, evidence, msg)
            }
            "functional-literal-conflict" => {
                let (Some(x), Some(p), Some(v1), Some(v2)) =
                    (get("x"), get("p"), get("v1"), get("v2"))
                else {
                    return Ok(None);
                };
                if !self.different_values(row, &v1, &v2)? {
                    return Ok(None);
                }
                let v = sorted(v1, v2);
                let msg = format!(
                    "{} has two different values for the functional property {}: {} and {}",
                    n(&x),
                    n(&p),
                    n(&v[0]),
                    n(&v[1])
                );
                (
                    x,
                    vec![
                        ("property", Evidence::One(p)),
                        ("values", Evidence::Many(v)),
                    ],
                    msg,
                )
            }
            "max-cardinality-literal-conflict" => {
                let (Some(r), Some(x), Some(p), Some(v1), Some(v2)) =
                    (get("r"), get("x"), get("p"), get("v1"), get("v2"))
                else {
                    return Ok(None);
                };
                if !self.different_values(row, &v1, &v2)? {
                    return Ok(None);
                }
                if get("q").is_some_and(|q| is(&q, OWL_MAX_QUALIFIED_CARDINALITY)) {
                    rule = "cls-maxqc4";
                }
                let v = sorted(v1, v2);
                let msg = format!(
                    "{} has two different values for {}, but its type {} allows one: {} and {}",
                    n(&x),
                    n(&p),
                    n(&r),
                    n(&v[0]),
                    n(&v[1])
                );
                (
                    x,
                    vec![
                        ("restriction", Evidence::One(r)),
                        ("property", Evidence::One(p)),
                        ("values", Evidence::Many(v)),
                    ],
                    msg,
                )
            }
            "same-as-literal-conflict" => {
                let (Some(x), Some(v1), Some(v2)) = (get("x"), get("v1"), get("v2")) else {
                    return Ok(None);
                };
                if !self.different_values(row, &v1, &v2)? {
                    return Ok(None);
                }
                let v = sorted(v1, v2);
                let msg = format!(
                    "{} is the same as {} and {} (owl:sameAs), which are different values",
                    n(&x),
                    n(&v[0]),
                    n(&v[1])
                );
                (x, vec![("values", Evidence::Many(v))], msg)
            }
            "thing-empty" => {
                let (Some(Term::NamedNode(s)), Some(Term::NamedNode(p)), Some(o)) =
                    (get("s"), get("p"), get("o"))
                else {
                    return Ok(None);
                };
                let axiom = Term::Triple(Box::new(Triple::new(s.clone(), p.clone(), o.clone())));
                let msg = format!(
                    "the axiom {} {} {} makes owl:Thing empty",
                    n(&s.into()),
                    n(&p.into()),
                    n(&o)
                );
                (
                    Term::NamedNode(NamedNode::new_unchecked(OWL_THING)),
                    vec![("axiom", Evidence::One(axiom))],
                    msg,
                )
            }
            "unsatisfiable-class" => {
                let Some(c) = get("c") else { return Ok(None) };
                let path = self.path_to_nothing(&c)?;
                let msg = format!(
                    "{} is a subclass of owl:Nothing, so it can have no members",
                    n(&c)
                );
                (c, vec![("path", Evidence::Many(path))], msg)
            }
            "complement-classes" => {
                let (Some(x), Some(c1), Some(c2)) = (get("x"), get("c1"), get("c2")) else {
                    return Ok(None);
                };
                let msg = if c1 == c2 {
                    format!(
                        "{} is an instance of {}, which is declared the complement of itself",
                        n(&x),
                        n(&c1)
                    )
                } else {
                    format!(
                        "{} is an instance of both {} and its complement {}",
                        n(&x),
                        n(&c1),
                        n(&c2)
                    )
                };
                (x, vec![("classes", Evidence::Many(sorted(c1, c2)))], msg)
            }
            "max-cardinality-zero" | "max-qualified-cardinality-zero" => {
                let (Some(r), Some(x), Some(p), Some(y)) = (get("r"), get("x"), get("p"), get("y"))
                else {
                    return Ok(None);
                };
                let mut evidence = vec![
                    ("restriction", Evidence::One(r.clone())),
                    ("property", Evidence::One(p.clone())),
                ];
                let msg = match get("c") {
                    Some(c) => {
                        let thing = is(&c, OWL_THING);
                        if thing {
                            rule = "cls-maxqc2";
                        }
                        let what = if thing {
                            String::new()
                        } else {
                            format!(" of class {}", n(&c))
                        };
                        evidence.push(("class", Evidence::One(c)));
                        format!(
                            "{} has the value {}{what} for {}, but its type {} allows none (owl:maxQualifiedCardinality 0)",
                            n(&x),
                            n(&y),
                            n(&p),
                            n(&r)
                        )
                    }
                    None => format!(
                        "{} has the value {} for {}, but its type {} allows none (owl:maxCardinality 0)",
                        n(&x),
                        n(&y),
                        n(&p),
                        n(&r)
                    ),
                };
                evidence.push(("value", Evidence::One(y)));
                (x, evidence, msg)
            }
            "all-different" => {
                let (Some(d), Some(m), Some(x), Some(y)) = (get("d"), get("m"), get("x"), get("y"))
                else {
                    return Ok(None);
                };
                if !is(&m, OWL_MEMBERS) {
                    rule = "eq-diff3";
                }
                let values = get("v1").zip(get("v2"));
                let msg = if let Some((v1, v2)) = &values {
                    format!(
                        "{} and {} are declared different by {} but are the same individual: they are the same as {} and {}, which are one value",
                        n(&x),
                        n(&y),
                        n(&d),
                        n(v1),
                        n(v2)
                    )
                } else if x == y {
                    format!(
                        "{} is listed twice in the owl:AllDifferent axiom {}",
                        n(&x),
                        n(&d)
                    )
                } else {
                    format!(
                        "{} and {} are declared different by {} but are the same individual (owl:sameAs)",
                        n(&x),
                        n(&y),
                        n(&d)
                    )
                };
                let both = sorted(x, y);
                let mut evidence = vec![
                    ("axiom", Evidence::One(d)),
                    ("individuals", Evidence::Many(both.clone())),
                ];
                if let Some((v1, v2)) = values {
                    evidence.push(("values", Evidence::Many(sorted(v1, v2))));
                }
                (both[0].clone(), evidence, msg)
            }
            "irreflexive-property" => {
                let (Some(x), Some(p)) = (get("x"), get("p")) else {
                    return Ok(None);
                };
                let msg = format!(
                    "{} is related to itself by the irreflexive property {}",
                    n(&x),
                    n(&p)
                );
                (x, vec![("property", Evidence::One(p))], msg)
            }
            "asymmetric-property" => {
                let (Some(x), Some(p), Some(y)) = (get("x"), get("p"), get("y")) else {
                    return Ok(None);
                };
                let both = sorted(x, y);
                let (x, y) = (both[0].clone(), both[1].clone());
                let msg = if x == y {
                    format!(
                        "{} is related to itself by the asymmetric property {}",
                        n(&x),
                        n(&p)
                    )
                } else {
                    format!(
                        "{} and {} are related in both directions by the asymmetric property {}",
                        n(&x),
                        n(&y),
                        n(&p)
                    )
                };
                (
                    x,
                    vec![("property", Evidence::One(p)), ("other", Evidence::One(y))],
                    msg,
                )
            }
            "disjoint-properties" | "all-disjoint-properties" => {
                let (Some(x), Some(y), Some(p1), Some(p2)) =
                    (get("x"), get("y"), get("p1"), get("p2"))
                else {
                    return Ok(None);
                };
                let axiom = get("d");
                let declared = match &axiom {
                    Some(d) => format!("{} declares pairwise disjoint", n(d)),
                    None => "are declared disjoint".to_string(),
                };
                let msg = if p1 == p2 {
                    let why = match &axiom {
                        Some(d) => format!("{} lists twice as pairwise disjoint", n(d)),
                        None => "is declared disjoint with itself".to_string(),
                    };
                    format!(
                        "{} is related to {} by {}, which {why}",
                        n(&x),
                        n(&y),
                        n(&p1)
                    )
                } else {
                    let p = sorted(p1.clone(), p2.clone());
                    format!(
                        "{} is related to {} by both {} and {}, which {declared}",
                        n(&x),
                        n(&y),
                        n(&p[0]),
                        n(&p[1])
                    )
                };
                let mut evidence = Vec::new();
                if let Some(d) = axiom {
                    evidence.push(("axiom", Evidence::One(d)));
                }
                evidence.push(("properties", Evidence::Many(sorted(p1, p2))));
                evidence.push(("value", Evidence::One(y)));
                (x, evidence, msg)
            }
            "negative-property-assertion" => {
                let (Some(a), Some(x), Some(p), Some(t), Some(y)) =
                    (get("a"), get("x"), get("p"), get("t"), get("y"))
                else {
                    return Ok(None);
                };
                if !is(&t, OWL_TARGET_INDIVIDUAL) {
                    rule = "prp-npa2";
                }
                let value = get("v");
                let msg = match &value {
                    Some(v) => format!(
                        "{} {} {} is stated, which is the value {} that the negative property assertion {} denies",
                        n(&x),
                        n(&p),
                        n(v),
                        n(&y),
                        n(&a)
                    ),
                    None => format!(
                        "{} {} {} is stated, but the negative property assertion {} denies it",
                        n(&x),
                        n(&p),
                        n(&y),
                        n(&a)
                    ),
                };
                let mut evidence = vec![
                    ("axiom", Evidence::One(a)),
                    ("property", Evidence::One(p)),
                    ("target", Evidence::One(y)),
                ];
                if let Some(v) = value {
                    evidence.push(("value", Evidence::One(v)));
                }
                (x, evidence, msg)
            }
            LITERAL_NOT_IN_DATATYPE => {
                let (Some(x), Some(p), Some(range), Some(Term::Literal(lit))) =
                    (get("x"), get("p"), get("range"), get("lit"))
                else {
                    return Ok(None);
                };
                let Term::NamedNode(r) = &range else {
                    return Ok(None);
                };
                // only a literal the table decides is outside is reported
                if in_value_space(&lit, r.as_str()) != Some(false) {
                    return Ok(None);
                }
                let by_range = matches!(get("via"), Some(Term::Literal(v)) if v.value() == "range");
                let l = Term::Literal(lit);
                let msg = if by_range {
                    format!(
                        "{} {} {}: the value is not in the value space of {}, a range of {}",
                        n(&x),
                        n(&p),
                        n(&l),
                        n(&range),
                        n(&p)
                    )
                } else {
                    format!(
                        "{} {} {}: the literal is ill-typed for its datatype {}",
                        n(&x),
                        n(&p),
                        n(&l),
                        n(&range)
                    )
                };
                (
                    x,
                    vec![
                        ("property", Evidence::One(p)),
                        ("range", Evidence::One(range)),
                        ("literal", Evidence::One(l)),
                    ],
                    msg,
                )
            }
            _ => return Ok(None),
        };
        Ok(Some(Finding {
            check: self.check.id,
            rule,
            severity: self.check.severity,
            focus,
            evidence,
            basis,
            message,
        }))
    }

    /// A chain of `rdfs:subClassOf` steps from `c` to owl:Nothing (at most 32 steps).
    fn path_to_nothing(&self, c: &Term) -> sparkles_core::Result<Vec<Term>> {
        const STEP: &str = "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
SELECT ?m WHERE { ?c rdfs:subClassOf ?m . ?m rdfs:subClassOf* owl:Nothing . FILTER(?m != ?c) }";
        let nothing = Term::NamedNode(NamedNode::new_unchecked(OWL_NOTHING));
        let mut path = vec![c.clone()];
        let mut seen: HashSet<Term> = HashSet::from([c.clone()]);
        let mut cur = c.clone();
        while cur != nothing && path.len() <= 32 {
            let rows = self.select(STEP, self.inferences, vec![("c".into(), cur.clone())])?;
            // a direct step to owl:Nothing if there is one, else any unvisited step
            let next = rows
                .terms("m")
                .filter(|m| !seen.contains(*m))
                .min_by_key(|m| **m != nothing)
                .cloned();
            let Some(next) = next else { break };
            seen.insert(next.clone());
            path.push(next.clone());
            cur = next;
        }
        Ok(path)
    }
}

/// Short names for messages: prefixed names where the local part is simple.
struct Names(Vec<(String, String)>);

impl Names {
    fn new(prefixes: &BTreeMap<String, String>) -> Names {
        let mut v: Vec<(String, String)> = prefixes
            .iter()
            .filter(|(_, ns)| !ns.is_empty())
            .map(|(p, ns)| (p.clone(), ns.clone()))
            .collect();
        // longest namespace first
        v.sort_by_key(|(_, ns)| std::cmp::Reverse(ns.len()));
        Names(v)
    }

    fn iri(&self, iri: &str) -> String {
        for (p, ns) in &self.0 {
            if let Some(l) = iri.strip_prefix(ns.as_str())
                && !l.is_empty()
                && l.chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
            {
                return format!("{p}:{l}");
            }
        }
        format!("<{iri}>")
    }

    fn show(&self, t: &Term) -> String {
        match t {
            Term::NamedNode(n) => self.iri(n.as_str()),
            Term::Literal(l) => {
                let dt = l.datatype().as_str();
                const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
                match dt.strip_prefix(XSD) {
                    Some("integer" | "decimal" | "double" | "boolean") => l.value().to_string(),
                    Some("string") => format!("{:?}", l.value()),
                    _ if l.language().is_some() => t.to_string(),
                    _ => format!("{:?}^^{}", l.value(), self.iri(dt)),
                }
            }
            t => t.to_string(),
        }
    }
}

pub(crate) const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
const RDF_LANG_STRING: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString";
const RDF_PLAIN_LITERAL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#PlainLiteral";

/// The bounds of xsd:integer and its derived types, `None` for no bound.
fn integer_bounds(local: &str) -> Option<(Option<i128>, Option<i128>)> {
    Some(match local {
        "integer" => (None, None),
        "long" => (Some(i64::MIN as i128), Some(i64::MAX as i128)),
        "int" => (Some(i32::MIN as i128), Some(i32::MAX as i128)),
        "short" => (Some(i16::MIN as i128), Some(i16::MAX as i128)),
        "byte" => (Some(i8::MIN as i128), Some(i8::MAX as i128)),
        "nonNegativeInteger" => (Some(0), None),
        "nonPositiveInteger" => (None, Some(0)),
        "positiveInteger" => (Some(1), None),
        "negativeInteger" => (None, Some(-1)),
        "unsignedLong" => (Some(0), Some(u64::MAX as i128)),
        "unsignedInt" => (Some(0), Some(u32::MAX as i128)),
        "unsignedShort" => (Some(0), Some(u16::MAX as i128)),
        "unsignedByte" => (Some(0), Some(u8::MAX as i128)),
        _ => return None,
    })
}

/// Whether `local` is xsd:integer or a type derived from it.
pub(crate) fn integer_type(local: &str) -> bool {
    integer_bounds(local).is_some()
}

pub(crate) const STRING_TYPES: &[&str] = &[
    "string",
    "normalizedString",
    "token",
    "language",
    "Name",
    "NCName",
    "NMTOKEN",
];

/// An exact number of the xsd:decimal value space, read from a lexical form: its sign,
/// the digits of its integer part without leading zeros (empty for zero), and whether
/// its fractional part is nonzero. Zero is never negative.
pub(crate) struct Exact<'a> {
    neg: bool,
    int: &'a str,
    frac: bool,
}

impl Exact<'_> {
    /// The XSD 1.1 lexical space of xsd:decimal, `(\+|-)?([0-9]+(\.[0-9]*)?|\.[0-9]+)`, or
    /// with `integer` that of xsd:integer, `[\-+]?[0-9]+`. Any number of digits is read
    /// exactly.
    pub(crate) fn parse(lex: &str, integer: bool) -> Option<Exact<'_>> {
        let (neg, body) = match lex.as_bytes().first() {
            Some(b'-') => (true, &lex[1..]),
            Some(b'+') => (false, &lex[1..]),
            _ => (false, lex),
        };
        let (int, frac) = match body.split_once('.') {
            Some(_) if integer => return None,
            Some((i, f)) => (i, f),
            None => (body, ""),
        };
        if (int.is_empty() && frac.is_empty())
            || !int.bytes().all(|b| b.is_ascii_digit())
            || !frac.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let int = int.trim_start_matches('0');
        let frac = frac.bytes().any(|b| b != b'0');
        Some(Exact {
            neg: neg && (!int.is_empty() || frac),
            int,
            frac,
        })
    }

    /// The order of an integral number and an integer bound, compared by sign and then
    /// by the length and the digits of the magnitudes.
    /// The digits of the bound are written to the stack, so a comparison allocates
    /// nothing.
    fn cmp_bound(&self, bound: i128) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        // u128::MAX has 39 digits
        let mut buf = [0u8; 40];
        let mut start = buf.len();
        let mut m = bound.unsigned_abs();
        while m > 0 {
            start -= 1;
            buf[start] = b'0' + (m % 10) as u8;
            m /= 10;
        }
        // without leading zeros, so zero has no digits, as `int` has none
        let mag = &buf[start..];
        let int = self.int.as_bytes();
        let by_mag = |a: &[u8], b: &[u8]| a.len().cmp(&b.len()).then_with(|| a.cmp(b));
        match (self.neg, bound < 0) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => by_mag(int, mag),
            (true, true) => by_mag(mag, int),
        }
    }

    /// Whether the number is an integer within the bounds of an xsd:integer type.
    pub(crate) fn in_integer_type(&self, local: &str) -> bool {
        let Some((lo, hi)) = integer_bounds(local) else {
            return false;
        };
        !self.frac
            && lo.is_none_or(|lo| self.cmp_bound(lo).is_ge())
            && hi.is_none_or(|hi| self.cmp_bound(hi).is_le())
    }
}

/// Whether `c` matches the XML 1.0 (fifth edition) production NameStartChar.
fn name_start_char(c: char) -> bool {
    matches!(c,
        ':' | 'A'..='Z' | '_' | 'a'..='z'
        | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}'
        | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}'
        | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

/// Whether `c` matches the XML 1.0 (fifth edition) production NameChar.
fn name_char(c: char) -> bool {
    name_start_char(c)
        || matches!(c,
            '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

/// Whether a string lies in the value space of a string type: xsd:string or one derived
/// from it by facets. The lexical form is used as it is, without the XML whitespace
/// processing, since RDF maps lexical forms directly.
pub(crate) fn string_in(v: &str, local: &str) -> bool {
    let normalized = !v.contains(['\r', '\n', '\t']);
    let token = normalized && !v.starts_with(' ') && !v.ends_with(' ') && !v.contains("  ");
    match local {
        "string" => true,
        "normalizedString" => normalized,
        "token" => token,
        "language" => {
            let mut parts = v.split('-');
            let first = parts.next().unwrap_or("");
            (1..=8).contains(&first.len())
                && first.bytes().all(|b| b.is_ascii_alphabetic())
                && parts.all(|p| {
                    (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric())
                })
        }
        "NMTOKEN" => !v.is_empty() && v.chars().all(name_char),
        "Name" | "NCName" => {
            let mut cs = v.chars();
            cs.next().is_some_and(name_start_char)
                && cs.all(name_char)
                && (local == "Name" || !v.contains(':'))
        }
        _ => false,
    }
}

/// Whether an xsd:dateTime lexical form ends with a timezone, `Z` or `±hh:mm`.
pub(crate) fn has_timezone(lex: &str) -> bool {
    let b = lex.as_bytes();
    lex.ends_with('Z')
        || (b.len() > 6 && matches!(b[b.len() - 6], b'+' | b'-') && b[b.len() - 3] == b':')
}

/// Whether a literal of `local` (an XSD local name) is well typed, for the datatypes of
/// the last row of the check's table, or `None` for the others and for a date-time whose
/// year the reasoner does not read (see [`crate::datavalue::date_time_lexical`]).
pub(crate) fn well_typed_other(lex: &str, local: &str) -> Option<bool> {
    let lex_t = lex.trim();
    Some(match local {
        "boolean" => matches!(lex_t, "true" | "false" | "1" | "0"),
        // read as the reasoner reads it, with every digit of its fraction of a second, so
        // that a date-time the reasoner reads is never ill-typed here; a year beyond what
        // it reads leaves the answer open
        "dateTime" => crate::datavalue::date_time_lexical(lex_t)?,
        "dateTimeStamp" => well_typed_other(lex_t, "dateTime")? && has_timezone(lex_t),
        "anyURI" => true,
        "hexBinary" => {
            lex_t.len().is_multiple_of(2) && lex_t.bytes().all(|b| b.is_ascii_hexdigit())
        }
        "base64Binary" => {
            let s: Vec<u8> = lex_t.bytes().filter(|b| *b != b' ').collect();
            let body = s.iter().take_while(|b| **b != b'=').count();
            s.len().is_multiple_of(4)
                && s.len() - body <= 2
                && s[..body]
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
                && s[body..].iter().all(|b| *b == b'=')
        }
        _ => return None,
    })
}

/// The families of value spaces the check implements. Under the OWL 2 datatype map the
/// value spaces of different families are disjoint: owl:real (holding xsd:decimal and
/// the integer types), xsd:double and xsd:float are pairwise disjoint, strings are
/// neither IRIs nor language-tagged strings, and booleans, date-times, xsd:hexBinary
/// values and xsd:base64Binary values are values of their own (OWL 2 section 4.5 makes
/// the two binary value spaces disjoint). Within a family the value spaces overlap, and
/// [`in_value_space`] decides membership from the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    /// language-tagged strings (rdf:langString)
    Lang,
    /// xsd:decimal, xsd:integer and the types derived from xsd:integer
    Exact,
    /// xsd:double and xsd:float, which the check treats as one family
    Float,
    /// xsd:string and the types derived from it
    Str,
    Boolean,
    /// xsd:dateTime and xsd:dateTimeStamp
    DateTime,
    AnyUri,
    /// xsd:hexBinary
    Hex,
    /// xsd:base64Binary
    Base64,
}

/// The family of an XSD datatype whose value space the check implements.
fn family(local: &str) -> Option<Family> {
    Some(match local {
        "decimal" => Family::Exact,
        l if integer_bounds(l).is_some() => Family::Exact,
        "double" | "float" => Family::Float,
        l if STRING_TYPES.contains(&l) => Family::Str,
        "boolean" => Family::Boolean,
        "dateTime" | "dateTimeStamp" => Family::DateTime,
        "anyURI" => Family::AnyUri,
        "hexBinary" => Family::Hex,
        "base64Binary" => Family::Base64,
        _ => return None,
    })
}

/// Whether [`in_value_space`] can decide some literal for the datatype `range`: the
/// ranges of the table.
pub(crate) fn decidable_range(range: &str) -> bool {
    matches!(range, RDF_LANG_STRING | RDF_PLAIN_LITERAL)
        || range.strip_prefix(XSD).is_some_and(|l| family(l).is_some())
}

/// Screen a borrowed IRI key before copying it from the materialization cache.
pub(crate) fn decidable_range_key(key: &[u8]) -> bool {
    // rdf:PlainLiteral is the longest IRI in the range table. Bound UTF-8
    // validation by its length so unsupported keys can be rejected under the lock.
    key.strip_prefix(b"<")
        .filter(|iri| iri.len() <= RDF_PLAIN_LITERAL.len())
        .and_then(|iri| std::str::from_utf8(iri).ok())
        .is_some_and(decidable_range)
}

/// Whether `lit` is in the value space of the datatype `range` (OWL 2 RL `dt-not-type`),
/// or `None` when the check does not decide it. It is undecided for a range outside the
/// table and for a literal whose own datatype is outside it, such as xsd:date or a
/// datatype outside the XSD namespace. A supported literal that is ill-typed for its
/// own datatype denotes no value and is outside every supported range.
pub fn in_value_space(lit: &Literal, range: &str) -> Option<bool> {
    let lex = lit.value();
    let dt = lit.datatype();
    let dt = dt.as_str();
    // the literal's own datatype and family; any other datatype leaves the answer open
    let (local, src) = if lit.language().is_some() {
        ("", Family::Lang)
    } else {
        let local = dt.strip_prefix(XSD)?;
        (local, family(local)?)
    };
    // the range's family
    enum Target<'r> {
        LangString,
        PlainLiteral,
        Xsd(&'r str, Family),
    }
    let target = match range {
        RDF_LANG_STRING => Target::LangString,
        RDF_PLAIN_LITERAL => Target::PlainLiteral,
        r => {
            let r = r.strip_prefix(XSD)?;
            Target::Xsd(r, family(r)?)
        }
    };
    // the literal's own well-typedness
    let exact = match src {
        Family::Exact => match Exact::parse(lex.trim(), local != "decimal") {
            Some(v) if local == "decimal" || v.in_integer_type(local) => Some(v),
            _ => return Some(false),
        },
        _ => None,
    };
    let well_typed = match src {
        Family::Lang | Family::Exact => true,
        Family::Float => sparkles_core::sparql::value::Value::from_typed(lex, dt).is_numeric(),
        Family::Str => string_in(lex, local),
        _ => well_typed_other(lex, local)?,
    };
    if !well_typed {
        return Some(false);
    }
    // membership of the value in the range
    Some(match target {
        Target::LangString => src == Family::Lang,
        Target::PlainLiteral => matches!(src, Family::Lang | Family::Str),
        Target::Xsd(_, f) if f != src => false,
        Target::Xsd(r, Family::Exact) => {
            r == "decimal" || exact.is_some_and(|v| v.in_integer_type(r))
        }
        Target::Xsd(r, Family::Str) => string_in(lex, r),
        Target::Xsd("dateTimeStamp", _) => local == "dateTimeStamp" || has_timezone(lex.trim()),
        // the other families hold every well-typed value of every datatype in them
        Target::Xsd(..) => true,
    })
}

#[cfg(test)]
#[path = "diagnostics_value_space_tests.rs"]
mod value_space_tests;

#[cfg(test)]
#[path = "diagnostics_paging_tests.rs"]
mod paging_tests;

#[cfg(test)]
mod retained_diagnostic_rows_tests {
    use super::*;
    use sparkles_core::store::{Store, StoreOptions};
    #[test]
    fn rows_keep_real_names_cells_and_pool_after_source_and_other_rows_drop() {
        let pool = sparkles_core::sparql::pool::QueryPool::new(16 << 20);
        let store = Store::in_memory(StoreOptions::default());
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            max_memory_bytes: Some(4 << 20),
            no_cache: true,
            ..Default::default()
        };
        let text = format!(
            "SELECT ?x ?v WHERE {{ VALUES (?x ?v) {{ (<urn:a> \"{}\") (<urn:b> \"y\") }} }}",
            "x".repeat(32 << 10)
        );
        let result = sparkles_core::sparql::query(store.snapshot(), &text, &opts).unwrap();
        let names = result.variables().as_ptr();
        let values = result.rows().unwrap();
        let mut iter = DecodedRows { result, values }.into_iter();
        let first = iter.next().unwrap();
        let other = iter.next().unwrap();
        assert_eq!(first.result.variables().as_ptr(), names);
        assert_eq!(other.result.variables().as_ptr(), names);
        drop(other);
        drop(iter);
        drop(store);
        assert!(matches!(first.get("v"),Some(Term::Literal(l)) if l.value().len()==32 << 10));
        assert_eq!(first.get("x").unwrap().to_string(), "<urn:a>");
        assert!(pool.granted() >= 32 << 10);
        drop(first);
        assert_eq!(pool.granted(), 0);
    }
}

//! The approved OWL 2 RL cases of the W3C OWL 2 test cases, run against the `owl-rl`
//! profile (spec F23, OWL 2 RL rules). The cases come from the approved export of the OWL
//! Working Group's test repository (<https://www.w3.org/2009/11/owl-test/approved/all.rdf>,
//! W3C Test Suite Licence), which `scripts/fetch-test-suites.sh` downloads at a pinned
//! SHA-256. `SPARKLES_OWL2_TESTS` names that `all.rdf`, and without it the test reads the
//! script's default location, `.artifacts/test-suites/w3c/owl2-tests/all.rdf`. The test is
//! skipped when neither exists.
//!
//! A case takes part when it is approved and lists the RL profile. Each of its test types
//! is one verdict, which runs twice: with the default closure operators and `owl:sameAs`
//! compression, and with both turned off so that every rule runs as written (spec F16
//! §12).
//!
//! * A consistency test passes when the materialized premise has no finding of
//!   inconsistency severity, and an inconsistency test when it has one. Every check of
//!   inconsistency severity must finish: a check that fails, times out or stops before
//!   it finds anything makes the verdict an error.
//! * A positive entailment test passes when the premise entails the conclusion, and a
//!   negative entailment test when it does not entail the non-conclusion. A premise that
//!   is inconsistent entails every conclusion.
//! * A conclusion that leaves nothing to check, such as a class expression that occurs in
//!   no axiom, gives neither a pass nor a failure, and `KNOWN` must list it.
//!
//! The premise is the RDF/XML ontology, or the functional-style one when the case has no
//! RDF/XML form, read together with the ontologies it imports. A conclusion is checked in
//! five parts.
//!
//! * The ontology header and declarations are dropped, since they state no axiom. A case
//!   that lists only the Direct Semantics also drops annotation assertions, which that
//!   semantics ignores in an entailed ontology, and a case under the RDF-Based Semantics
//!   keeps them.
//! * A blank node that a class, property or data range expression or a list describes is
//!   replaced by a fresh IRI, and the triples that describe it are added to the premise.
//!   They define a fresh name for the expression and state nothing about any individual,
//!   so the extension is conservative and the rules can then derive memberships and
//!   subclass axioms of the name.
//! * `owl:differentFrom`, `owl:AllDifferent`, a membership in the complement of a class and
//!   a negative property assertion are entailed exactly when the premise with the opposite
//!   assertion is inconsistent. The OWL 2 RL/RDF rules read these forms and derive none of
//!   them, so each one is checked through the inconsistency of that extension.
//! * A transitive, symmetric, functional or inverse-functional property is entailed
//!   exactly when assertions of the property about fresh individuals entail what the
//!   characteristic requires of them, such as `a p c` from `a p b` and `b p c`. No rule
//!   concludes a property characteristic, so each one is checked in this frozen form. When
//!   the assertions make the premise inconsistent, the property is empty and has every
//!   characteristic.
//! * Every other triple becomes a pattern of one ASK query over the asserted and inferred
//!   triples, in which the remaining blank nodes are variables.
//!
//! `KNOWN` lists every verdict that differs from the suite or that the test cannot check,
//! with the reason and the roadmap item that covers it. A listed verdict that starts to
//! pass, or that differs in another way, fails the test, so the list stays exact. An error
//! of the test itself, such as a document it cannot read, fails the test whether or not
//! `KNOWN` lists the verdict. `ROSTER` pins the number of verdicts of each kind, which
//! both modes must reach.

use oxrdf::Term;
use sparkles_core::io::{RdfFormat, RdfSyntax, Source};
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::diagnostics::{CheckStatus, DiagnoseOptions, Severity, diagnose};
use sparkles_reasoner::{INFERRED_GRAPH, Profile, ReasonOptions, materialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;

const TEST: &str = "http://www.w3.org/2007/OWL/testOntology#";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const OWL: &str = "http://www.w3.org/2002/07/owl#";
const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// The kinds of verdict a case can carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Consistency,
    Inconsistency,
    Positive,
    Negative,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Consistency => "consistency",
            Kind::Inconsistency => "inconsistency",
            Kind::Positive => "positive entailment",
            Kind::Negative => "negative entailment",
        }
    }
}

/// How a verdict departs from the suite.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Gap {
    /// The verdict completes and disagrees with the suite.
    Fails,
    /// The conclusion leaves nothing to check, so the verdict neither passes nor fails.
    Unchecked,
}

impl Gap {
    fn name(self) -> &'static str {
        match self {
            Gap::Fails => "known",
            Gap::Unchecked => "unchecked",
        }
    }
}

/// The number of verdicts of each kind that the 70 approved RL cases carry, which each
/// mode must reach.
const ROSTER: &[(Kind, usize)] = &[
    (Kind::Consistency, 56),
    (Kind::Inconsistency, 14),
    (Kind::Positive, 28),
    (Kind::Negative, 4),
];

/// The number of approved cases that list the RL profile.
const RL_CASES: usize = 70;

/// An RDF-Based conclusion that asserts only that a class expression exists.
const EXISTENCE_ONLY: &str = "The conclusion is a class expression that occurs in no \
    axiom, together with declarations. Under the Direct Semantics it states nothing and is \
    entailed trivially. Under the RDF-Based Semantics it states that the expression exists, \
    which the comprehension principles of OWL 2 Full entail and which no OWL 2 RL/RDF rule \
    derives, so the test names the expression in the premise and leaves nothing to check. \
    No roadmap item applies, since OWL 2 RL has no comprehension principles.";

/// A Direct Semantics conclusion that holds only declarations and annotations.
const ANNOTATIONS_ONLY: &str = "The case lists only the Direct Semantics, which ignores \
    annotations in an entailed ontology, and its conclusion holds only declarations and \
    annotations. The conclusion therefore states no axiom and is entailed trivially, which \
    is the point of the case, and the engine has nothing to derive. No roadmap item \
    applies.";

/// The verdicts that differ from the suite or cannot be checked: (case, kind, gap,
/// reason). Each reason names the roadmap item that covers the difference, or why none
/// applies.
const KNOWN: &[(&str, Kind, Gap, &str)] = &[
    (
        "WebOnt-I5.5-005",
        Kind::Positive,
        Gap::Unchecked,
        EXISTENCE_ONLY,
    ),
    (
        "WebOnt-I5.26-010",
        Kind::Positive,
        Gap::Unchecked,
        EXISTENCE_ONLY,
    ),
    (
        "WebOnt-I4.6-005-Direct",
        Kind::Positive,
        Gap::Unchecked,
        ANNOTATIONS_ONLY,
    ),
    (
        "WebOnt-equivalentClass-008-Direct",
        Kind::Positive,
        Gap::Unchecked,
        ANNOTATIONS_ONLY,
    ),
    (
        "New-Feature-ReflexiveProperty-001",
        Kind::Positive,
        Gap::Fails,
        "OWL 2 Profiles §4.2 excludes ReflexiveObjectProperty from OWL 2 RL, so the \
         OWL 2 RL/RDF rules have no rule for it and the case's RL label is an error of the \
         suite. crates/sparkles-owl/tests/w3c_owl_known.txt lists the same case, and no \
         roadmap item applies.",
    ),
    (
        "WebOnt-I5.8-006",
        Kind::Positive,
        Gap::Fails,
        "A range of xsd:byte entails a range of xsd:short only through the subsumption of \
         the two datatypes, and the OWL 2 RL/RDF rules relate no two datatypes. Roadmap \
         item 1740.",
    ),
    (
        "WebOnt-I5.8-008",
        Kind::Positive,
        Gap::Fails,
        "Ranges of xsd:short and xsd:unsignedInt entail a range of xsd:unsignedShort only \
         through the intersection of the two value spaces, which no OWL 2 RL/RDF rule \
         computes. Roadmap item 1740.",
    ),
    (
        "WebOnt-I5.8-009",
        Kind::Positive,
        Gap::Fails,
        "Ranges of xsd:nonNegativeInteger and xsd:nonPositiveInteger entail a range of \
         xsd:short only through the intersection of the two value spaces, which no OWL 2 \
         RL/RDF rule computes. Roadmap item 1740.",
    ),
];

/// The predicates that describe a class, property or data range expression, a facet
/// restriction or a list, so that their subject is the expression's node.
fn describes_expression(p: &str) -> bool {
    if let Some(l) = p.strip_prefix(OWL) {
        matches!(
            l,
            "onProperty"
                | "onProperties"
                | "someValuesFrom"
                | "allValuesFrom"
                | "hasValue"
                | "hasSelf"
                | "minCardinality"
                | "maxCardinality"
                | "cardinality"
                | "minQualifiedCardinality"
                | "maxQualifiedCardinality"
                | "qualifiedCardinality"
                | "onClass"
                | "onDataRange"
                | "intersectionOf"
                | "unionOf"
                | "complementOf"
                | "oneOf"
                | "inverseOf"
                | "onDatatype"
                | "withRestrictions"
                | "datatypeComplementOf"
        )
    } else if let Some(l) = p.strip_prefix(RDF) {
        matches!(l, "first" | "rest")
    } else {
        // the facets of a datatype restriction
        p.starts_with(XSD)
    }
}

/// The types that only say what kind of expression a node is.
fn expression_type(o: &str) -> bool {
    [
        "http://www.w3.org/2002/07/owl#Restriction",
        "http://www.w3.org/2002/07/owl#Class",
        "http://www.w3.org/2000/01/rdf-schema#Datatype",
        "http://www.w3.org/1999/02/22-rdf-syntax-ns#List",
        "http://www.w3.org/2002/07/owl#ObjectProperty",
    ]
    .contains(&o)
}

/// The types of a declaration. `rdfs:Datatype` is not among them: the `dt-type1` axioms
/// entail it for the datatypes of OWL 2 RL, and a conclusion may ask for exactly that.
fn declaration_type(o: &str) -> bool {
    o.strip_prefix(OWL).is_some_and(|l| {
        matches!(
            l,
            "Class"
                | "ObjectProperty"
                | "DatatypeProperty"
                | "AnnotationProperty"
                | "NamedIndividual"
                | "Thing"
                | "Ontology"
        )
    })
}

const BUILTIN_ANNOTATIONS: &[&str] = &[
    "http://www.w3.org/2000/01/rdf-schema#label",
    "http://www.w3.org/2000/01/rdf-schema#comment",
    "http://www.w3.org/2000/01/rdf-schema#seeAlso",
    "http://www.w3.org/2000/01/rdf-schema#isDefinedBy",
    "http://www.w3.org/2002/07/owl#deprecated",
    "http://www.w3.org/2002/07/owl#versionInfo",
    "http://www.w3.org/2002/07/owl#priorVersion",
    "http://www.w3.org/2002/07/owl#backwardCompatibleWith",
    "http://www.w3.org/2002/07/owl#incompatibleWith",
];

/// The RDF/XML parser reads entity declarations with double quotes only, and the suite
/// writes some with single quotes.
fn fix_entities(data: &str) -> String {
    data.lines()
        .map(|l| {
            if l.trim_start().starts_with("<!ENTITY") {
                l.replace('\'', "\"")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One ontology document of a case.
#[derive(Clone)]
enum Doc {
    RdfXml(String),
    Functional(String),
    NTriples(String),
}

impl Doc {
    fn source(&self) -> Source {
        match self {
            Doc::RdfXml(x) => {
                Source::from_bytes(fix_entities(x).into_bytes(), RdfFormat::RdfXml, None)
            }
            Doc::Functional(x) => {
                Source::from_bytes(x.clone().into_bytes(), RdfSyntax::OwlFunctional, None)
            }
            Doc::NTriples(x) => {
                Source::from_bytes(x.clone().into_bytes(), RdfFormat::NTriples, None)
            }
        }
    }
}

fn load(docs: &[Doc]) -> Result<Store, String> {
    let s = Store::in_memory(StoreOptions::default());
    let sources: Vec<Source> = docs.iter().map(Doc::source).collect();
    s.load(&sources).map_err(|e| format!("{e:#}"))?;
    Ok(s)
}

fn triples(store: &Store) -> Result<Vec<[Term; 3]>, String> {
    let r = query(
        store.snapshot(),
        "SELECT ?s ?p ?o { ?s ?p ?o }",
        &QueryOptions::default(),
    )
    .map_err(|e| e.to_string())?;
    Ok(r.rows()
        .map_err(|e| e.to_string())?
        .iter()
        .filter_map(|row| match row.values() {
            [Some(s), Some(p), Some(o)] => Some([s.clone(), p.clone(), o.clone()]),
            _ => None,
        })
        .collect())
}

/// The premise, materialized under `owl-rl`, and whether it is inconsistent, with the
/// checks that report it. A check of inconsistency severity that does not finish is an
/// error, since its silence would otherwise read as consistency.
fn reason(docs: &[Doc], opts: &ReasonOptions) -> Result<(Store, Vec<&'static str>), String> {
    let s = load(docs)?;
    materialize(&s, &Profile::OwlRl, opts).map_err(|e| format!("{e:#}"))?;
    let report = diagnose(
        s.snapshot(),
        &DiagnoseOptions {
            inferences: true,
            ..Default::default()
        },
    )
    .map_err(|e| format!("{e:#}"))?;
    unfinished(&report.checks)?;
    let found = report
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Inconsistency)
        .map(|f| f.check)
        .collect();
    Ok((s, found))
}

/// An error naming the checks of inconsistency severity that failed, timed out or stopped
/// before they found anything.
fn unfinished(checks: &[sparkles_reasoner::diagnostics::CheckOutcome]) -> Result<(), String> {
    let names: Vec<String> = checks
        .iter()
        .filter(|c| c.severity == Severity::Inconsistency)
        .filter(|c| {
            matches!(c.status, CheckStatus::Error | CheckStatus::Timeout)
                || (c.status == CheckStatus::Truncated && c.findings == 0)
        })
        .map(|c| match &c.error {
            Some(e) => format!("{} {}: {e}", c.id, c.status.name()),
            None => format!("{} {}", c.id, c.status.name()),
        })
        .collect();
    if names.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "inconsistency checks did not finish: {}",
            names.join("; ")
        ))
    }
}

fn iri(t: &Term) -> Option<&str> {
    match t {
        Term::NamedNode(n) => Some(n.as_str()),
        _ => None,
    }
}

/// What a conclusion asks for, after its expressions have been named.
#[derive(Default)]
struct Plan {
    /// the triples that define the named expressions, added to the premise
    definitions: String,
    /// the patterns of the ASK query
    patterns: Vec<String>,
    /// for each assertion checked by refutation, the opposite assertion in N-Triples
    refutations: Vec<String>,
    /// for each property characteristic, the assertions about fresh individuals added to
    /// the premise and the ASK pattern they must entail
    frozen: Vec<(String, String)>,
}

/// The fresh individuals of a frozen property characteristic.
fn fresh(n: usize) -> String {
    format!("<urn:sparkles:w3c-owl2-rl:fresh:{n}>")
}

/// A property characteristic as assertions about fresh individuals and what they entail:
/// the premise entails the characteristic exactly when the premise with the assertions
/// entails the conclusion, since the individuals occur nowhere else.
fn freeze(p: &Term, characteristic: &str) -> Option<(String, String)> {
    let (a, b, c) = (fresh(1), fresh(2), fresh(3));
    let same = format!("<{OWL}sameAs>");
    Some(match characteristic {
        "TransitiveProperty" => (
            format!("{a} {p} {b} .\n{b} {p} {c} .\n"),
            format!("{a} {p} {c} ."),
        ),
        "SymmetricProperty" => (format!("{a} {p} {b} .\n"), format!("{b} {p} {a} .")),
        "FunctionalProperty" => (
            format!("{a} {p} {b} .\n{a} {p} {c} .\n"),
            format!("{b} {same} {c} ."),
        ),
        "InverseFunctionalProperty" => (
            format!("{a} {p} {c} .\n{b} {p} {c} .\n"),
            format!("{a} {same} {b} ."),
        ),
        _ => return None,
    })
}

/// Whether the materialized store, with its inferences, matches the ASK patterns.
fn ask(store: &Store, patterns: &str) -> Result<bool, String> {
    let opts = QueryOptions {
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    let q = format!("ASK {{ {patterns} }}");
    Ok(query(store.snapshot(), &q, &opts)
        .map_err(|e| e.to_string())?
        .boolean)
}

fn plan(conclusion: &[[Term; 3]], direct_only: bool) -> Result<Plan, String> {
    let rdf_type = format!("{RDF}type");
    // the nodes of expressions and lists
    let expression: BTreeSet<String> = conclusion
        .iter()
        .filter(|[s, p, _]| {
            matches!(s, Term::BlankNode(_)) && iri(p).is_some_and(describes_expression)
        })
        .map(|[s, ..]| s.to_string())
        .collect();
    // the ontology headers
    let headers: BTreeSet<String> = conclusion
        .iter()
        .filter(|[_, p, o]| iri(p) == Some(&rdf_type) && iri(o) == Some(&format!("{OWL}Ontology")))
        .map(|[s, ..]| s.to_string())
        .collect();
    let mut annotations: BTreeSet<String> =
        BUILTIN_ANNOTATIONS.iter().map(|a| a.to_string()).collect();
    annotations.extend(
        conclusion
            .iter()
            .filter(|[_, p, o]| {
                iri(p) == Some(&rdf_type) && iri(o) == Some(&format!("{OWL}AnnotationProperty"))
            })
            .filter_map(|[s, ..]| iri(s).map(str::to_string)),
    );
    let skolem = |t: &Term| -> Term {
        match t {
            Term::BlankNode(b) if expression.contains(&t.to_string()) => {
                Term::NamedNode(oxrdf::NamedNode::new_unchecked(format!(
                    "urn:sparkles:w3c-owl2-rl:expression:{}",
                    b.as_str()
                )))
            }
            t => t.clone(),
        }
    };
    let pattern_term = |t: &Term| -> String {
        match skolem(t) {
            Term::BlankNode(b) => format!("?b{}", b.as_str().replace('-', "_")),
            t => t.to_string(),
        }
    };
    let by_subject = |s: &Term, p: &str| -> Vec<Term> {
        conclusion
            .iter()
            .filter(|[x, y, _]| x == s && iri(y) == Some(p))
            .map(|[_, _, o]| o.clone())
            .collect()
    };
    let list = |head: &Term| -> Result<Vec<Term>, String> {
        let mut out = Vec::new();
        let mut cur = head.clone();
        while iri(&cur) != Some(&format!("{RDF}nil")) {
            let first = by_subject(&cur, &format!("{RDF}first"));
            let rest = by_subject(&cur, &format!("{RDF}rest"));
            let ([f], [r]) = (first.as_slice(), rest.as_slice()) else {
                return Err(format!("{cur} is not a well-formed list"));
            };
            out.push(f.clone());
            cur = r.clone();
            if out.len() > 1000 {
                return Err("a list does not end".into());
            }
        }
        Ok(out)
    };
    let mut plan = Plan::default();
    // the axioms on blank nodes that are checked by refutation, by their node
    let mut consumed: BTreeSet<String> = BTreeSet::new();
    for [s, p, o] in conclusion {
        if iri(p) != Some(&rdf_type) || !matches!(s, Term::BlankNode(_)) {
            continue;
        }
        match iri(o).and_then(|o| o.strip_prefix(OWL)) {
            Some("AllDifferent") => {
                let mut members = by_subject(s, &format!("{OWL}members"));
                members.extend(by_subject(s, &format!("{OWL}distinctMembers")));
                let [head] = members.as_slice() else {
                    return Err("an owl:AllDifferent axiom without one list of members".into());
                };
                let members = list(head)?;
                for (i, a) in members.iter().enumerate() {
                    for b in &members[i + 1..] {
                        plan.refutations.push(format!("{a} <{OWL}sameAs> {b} .\n"));
                    }
                }
                consumed.insert(s.to_string());
            }
            Some("NegativePropertyAssertion") => {
                let get = |l: &str| by_subject(s, &format!("{OWL}{l}")).into_iter().next();
                let (Some(a), Some(prop), Some(b)) = (
                    get("sourceIndividual"),
                    get("assertionProperty"),
                    get("targetIndividual").or_else(|| get("targetValue")),
                ) else {
                    return Err("a negative property assertion lacks a part".into());
                };
                plan.refutations.push(format!("{a} {prop} {b} .\n"));
                consumed.insert(s.to_string());
            }
            _ => {}
        }
    }
    for [s, p, o] in conclusion {
        let (ss, pi) = (s.to_string(), iri(p).unwrap_or_default());
        if headers.contains(&ss) || consumed.contains(&ss) {
            continue;
        }
        if expression.contains(&ss)
            && (describes_expression(pi) || (pi == rdf_type && iri(o).is_some_and(expression_type)))
        {
            let _ = writeln!(plan.definitions, "{} {} {} .", skolem(s), p, skolem(o));
            continue;
        }
        if pi == rdf_type && iri(o).is_some_and(declaration_type) {
            continue;
        }
        if direct_only && annotations.contains(pi) {
            continue;
        }
        if pi == format!("{OWL}differentFrom") {
            if matches!(s, Term::BlankNode(_)) || matches!(o, Term::BlankNode(_)) {
                return Err("owl:differentFrom on an anonymous individual".into());
            }
            plan.refutations.push(format!("{s} <{OWL}sameAs> {o} .\n"));
            continue;
        }
        if pi == rdf_type
            && matches!(s, Term::NamedNode(_))
            && let Some(f) = iri(o)
                .and_then(|o| o.strip_prefix(OWL))
                .and_then(|c| freeze(s, c))
        {
            plan.frozen.push(f);
            continue;
        }
        if pi == rdf_type
            && expression.contains(&o.to_string())
            && let [c] = by_subject(o, &format!("{OWL}complementOf")).as_slice()
        {
            if matches!(s, Term::BlankNode(_)) {
                return Err("a complement membership of an anonymous individual".into());
            }
            plan.refutations
                .push(format!("{s} <{rdf_type}> {} .\n", skolem(c)));
            continue;
        }
        plan.patterns
            .push(format!("{} {} {} .", pattern_term(s), p, pattern_term(o)));
    }
    Ok(plan)
}

/// Whether the premise entails the conclusion, with a description of what was checked.
/// `None` when the conclusion leaves nothing to check.
fn entails(
    premise: &[Doc],
    conclusion: &str,
    direct_only: bool,
    opts: &ReasonOptions,
) -> Result<(Option<bool>, String), String> {
    let conclusion = triples(&load(&[Doc::RdfXml(conclusion.to_string())])?)?;
    let plan = plan(&conclusion, direct_only)?;
    let mut docs = premise.to_vec();
    docs.push(Doc::NTriples(plan.definitions.clone()));
    let mut what = Vec::new();
    let mut holds = true;
    if !plan.patterns.is_empty() {
        let (s, found) = reason(&docs, opts)?;
        let patterns = plan.patterns.join(" ");
        // an inconsistent premise entails every pattern
        let r = !found.is_empty() || ask(&s, &patterns)?;
        holds &= r;
        what.push(format!(
            "inconsistent: {found:?}, ASK {{ {patterns} }} -> {r}"
        ));
    }
    for (assertions, pattern) in &plan.frozen {
        let mut with = docs.clone();
        with.push(Doc::NTriples(assertions.clone()));
        let (s, found) = reason(&with, opts)?;
        // assertions that make the premise inconsistent show that the property is empty,
        // and an empty property has every characteristic
        let r = !found.is_empty() || ask(&s, pattern)?;
        holds &= r;
        what.push(format!(
            "with {} -> inconsistent: {found:?}, ASK {{ {pattern} }} -> {r}",
            assertions.trim_end().replace('\n', " ")
        ));
    }
    for opposite in &plan.refutations {
        let mut with = docs.clone();
        with.push(Doc::NTriples(opposite.clone()));
        let (_, found) = reason(&with, opts)?;
        holds &= !found.is_empty();
        what.push(format!(
            "with {} -> inconsistent: {found:?}",
            opposite.trim_end()
        ));
    }
    if what.is_empty() {
        return Ok((None, "no axiom to check".into()));
    }
    Ok((Some(holds), what.join("\n   ")))
}

struct Case {
    id: String,
    kinds: BTreeSet<Kind>,
    semantics: BTreeSet<String>,
    premise: Vec<Doc>,
    conclusion: Option<String>,
    nonconclusion: Option<String>,
}

fn suite() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("SPARKLES_OWL2_TESTS") {
        return Some(PathBuf::from(p));
    }
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.artifacts/test-suites/w3c/owl2-tests/all.rdf");
    p.exists().then_some(p)
}

fn cases(path: &PathBuf) -> Vec<Case> {
    let data = std::fs::read_to_string(path).expect("read the test cases");
    let manifest = load(&[Doc::RdfXml(data)]).expect("parse the test cases");
    let rows = query(
        manifest.snapshot(),
        &format!(
            "PREFIX test: <{TEST}>
             SELECT ?c ?p ?o WHERE {{
               ?c a test:TestCase ; test:profile test:RL ; test:status test:Approved ; ?p ?o
             }}"
        ),
        &QueryOptions::default(),
    )
    .unwrap();
    let imports = query(
        manifest.snapshot(),
        &format!(
            "PREFIX test: <{TEST}>
             SELECT ?c ?src WHERE {{
               ?c test:profile test:RL ; test:importedOntology ?i .
               ?i test:rdfXmlInputOntology ?src
             }}"
        ),
        &QueryOptions::default(),
    )
    .unwrap();
    let mut by_case: BTreeMap<String, Vec<(String, Term)>> = BTreeMap::new();
    for row in rows.rows().unwrap().iter() {
        if let [Some(c), Some(Term::NamedNode(p)), Some(o)] = row.values() {
            by_case
                .entry(c.to_string())
                .or_default()
                .push((p.as_str().to_string(), o.clone()));
        }
    }
    let mut imported: BTreeMap<String, Vec<Doc>> = BTreeMap::new();
    for row in imports.rows().unwrap().iter() {
        if let [Some(c), Some(Term::Literal(src))] = row.values() {
            imported
                .entry(c.to_string())
                .or_default()
                .push(Doc::RdfXml(src.value().to_string()));
        }
    }
    let mut out = Vec::new();
    for (c, props) in by_case {
        let lit = |name: &str| {
            props.iter().find_map(|(p, o)| match o {
                Term::Literal(l) if p.strip_prefix(TEST) == Some(name) => {
                    Some(l.value().to_string())
                }
                _ => None,
            })
        };
        let objects = |name: &str| -> BTreeSet<String> {
            props
                .iter()
                .filter(|(p, _)| p.strip_prefix(TEST) == Some(name) || p == name)
                .filter_map(|(_, o)| {
                    iri(o)
                        .and_then(|o| o.strip_prefix(TEST))
                        .map(str::to_string)
                })
                .collect()
        };
        let kinds = objects(&format!("{RDF}type"))
            .into_iter()
            .filter_map(|t| match t.as_str() {
                "ConsistencyTest" => Some(Kind::Consistency),
                "InconsistencyTest" => Some(Kind::Inconsistency),
                "PositiveEntailmentTest" => Some(Kind::Positive),
                "NegativeEntailmentTest" => Some(Kind::Negative),
                _ => None,
            })
            .collect();
        let mut premise = match (lit("rdfXmlPremiseOntology"), lit("fsPremiseOntology")) {
            (Some(x), _) => vec![Doc::RdfXml(x)],
            (None, Some(f)) => vec![Doc::Functional(f)],
            (None, None) => panic!("{c} has no premise ontology"),
        };
        premise.extend(imported.remove(&c).unwrap_or_default());
        out.push(Case {
            id: lit("identifier").unwrap_or(c),
            kinds,
            semantics: objects("semantics"),
            premise,
            conclusion: lit("rdfXmlConclusionOntology"),
            nonconclusion: lit("rdfXmlNonConclusionOntology"),
        });
    }
    out
}

/// One verdict: `None` when the case's expectation holds, or how it departs from the
/// suite, and what was checked.
fn verdict(case: &Case, kind: Kind, opts: &ReasonOptions) -> Result<(Option<Gap>, String), String> {
    let direct_only = !case.semantics.contains("RDF-BASED");
    let (holds, what) = match kind {
        Kind::Consistency | Kind::Inconsistency => {
            let (_, found) = reason(&case.premise, opts)?;
            let ok = found.is_empty() == (kind == Kind::Consistency);
            (Some(ok), format!("inconsistency findings: {found:?}"))
        }
        Kind::Positive => {
            let c = case.conclusion.as_deref().ok_or("no RDF/XML conclusion")?;
            entails(&case.premise, c, direct_only, opts)?
        }
        Kind::Negative => {
            let c = case
                .nonconclusion
                .as_deref()
                .ok_or("no RDF/XML non-conclusion")?;
            let (holds, what) = entails(&case.premise, c, direct_only, opts)?;
            (holds.map(|h| !h), what)
        }
    };
    let gap = match holds {
        Some(true) => None,
        Some(false) => Some(Gap::Fails),
        None => Some(Gap::Unchecked),
    };
    Ok((gap, what))
}

#[test]
fn owl2_rl_cases() {
    let Some(path) = suite() else {
        eprintln!(
            "SPARKLES_OWL2_TESTS is not set and scripts/fetch-test-suites.sh has not run: \
             skipping the OWL 2 RL test cases"
        );
        return;
    };
    let cases = cases(&path);
    // the default evaluation, and the explicit rules that differential tests compare it with
    let explicit = ReasonOptions {
        closure_operators: false,
        same_as_compression: false,
        ..Default::default()
    };
    let modes = [
        ("closure operators", ReasonOptions::default()),
        ("explicit rules", explicit),
    ];
    let mut counts: BTreeMap<(&str, Kind, &str), usize> = BTreeMap::new();
    let mut ran: BTreeMap<(&str, Kind), usize> = BTreeMap::new();
    let mut reached = BTreeSet::new();
    let mut failed = Vec::new();
    for (mode, opts) in &modes {
        for case in &cases {
            for &kind in &case.kinds {
                *ran.entry((mode, kind)).or_default() += 1;
                reached.insert((case.id.as_str(), kind, *mode));
                let known = KNOWN
                    .iter()
                    .find(|(id, k, ..)| *id == case.id && *k == kind)
                    .map(|&(_, _, gap, reason)| (gap, reason));
                let name = format!("{} ({}, {mode})", case.id, kind.name());
                // an error of the test is never a known gap
                let (gap, what) = match verdict(case, kind, opts) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("ERROR {name}: {e}");
                        failed.push(format!("{name}: {e}"));
                        continue;
                    }
                };
                match (gap, known) {
                    (None, None) => {
                        *counts.entry((mode, kind, "passed")).or_default() += 1;
                        eprintln!("ok {name}");
                    }
                    (Some(gap), Some((listed, reason))) if gap == listed => {
                        *counts.entry((mode, kind, gap.name())).or_default() += 1;
                        eprintln!("{} {name}: {reason}\n   {what}", gap.name());
                    }
                    (None, Some(_)) => {
                        eprintln!("FIXED {name}: remove it from KNOWN\n   {what}");
                        failed.push(format!("{name} now passes"));
                    }
                    (Some(gap), Some((listed, _))) => {
                        eprintln!(
                            "CHANGED {name}: {}, where KNOWN lists it as {}\n   {what}",
                            gap.name(),
                            listed.name()
                        );
                        failed.push(format!("{name} is {}", gap.name()));
                    }
                    (Some(gap), None) => {
                        eprintln!("FAILED {name} ({})\n   {what}", gap.name());
                        failed.push(format!("{name} is {}", gap.name()));
                    }
                }
            }
        }
    }
    for (id, kind, ..) in KNOWN {
        for (mode, _) in &modes {
            if !reached.contains(&(*id, *kind, *mode)) {
                failed.push(format!(
                    "KNOWN names {id} ({}), which is not an RL verdict",
                    kind.name()
                ));
            }
        }
    }
    for ((mode, kind, outcome), n) in &counts {
        eprintln!("{mode}, {}: {n} {outcome}", kind.name());
    }
    eprintln!("{} OWL 2 RL cases", cases.len());
    assert_eq!(cases.len(), RL_CASES, "the number of OWL 2 RL cases");
    for (mode, _) in &modes {
        let got: Vec<(Kind, usize)> = ROSTER
            .iter()
            .map(|&(kind, _)| (kind, ran.get(&(*mode, kind)).copied().unwrap_or(0)))
            .collect();
        assert_eq!(got, ROSTER, "the verdicts of each kind with {mode}");
    }
    assert!(failed.is_empty(), "failed: {failed:#?}");
}

/// A property whose domain is `owl:Nothing` is empty, so it has every characteristic: the
/// frozen assertions of each one make the premise inconsistent, and that contradiction
/// counts as the entailment. A property without that domain has none of them.
#[test]
fn characteristics_of_an_empty_property() {
    let premise = |domain: &str| {
        Doc::RdfXml(format!(
            r#"<rdf:RDF xmlns:rdf="{RDF}" xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#"
                xmlns:owl="{OWL}">
              <owl:ObjectProperty rdf:about="http://example.org/p">
                <rdfs:domain rdf:resource="{domain}"/>
              </owl:ObjectProperty>
            </rdf:RDF>"#
        ))
    };
    let explicit = ReasonOptions {
        closure_operators: false,
        same_as_compression: false,
        ..Default::default()
    };
    for characteristic in [
        "TransitiveProperty",
        "SymmetricProperty",
        "FunctionalProperty",
        "InverseFunctionalProperty",
    ] {
        let conclusion = format!(
            r#"<rdf:RDF xmlns:rdf="{RDF}" xmlns:owl="{OWL}">
              <owl:{characteristic} rdf:about="http://example.org/p"/>
            </rdf:RDF>"#
        );
        for opts in [&ReasonOptions::default(), &explicit] {
            let (holds, what) = entails(
                &[premise(&format!("{OWL}Nothing"))],
                &conclusion,
                false,
                opts,
            )
            .unwrap();
            assert_eq!(holds, Some(true), "{characteristic}: {what}");
            assert!(what.contains("nothing-member"), "{characteristic}: {what}");
            let (holds, what) =
                entails(&[premise("http://example.org/C")], &conclusion, false, opts).unwrap();
            assert_eq!(holds, Some(false), "{characteristic}: {what}");
        }
    }
}

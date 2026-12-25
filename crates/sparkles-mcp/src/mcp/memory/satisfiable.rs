//! The `unsatisfiable-pattern` issues of `check_query`: patterns that the classes and
//! properties declared in the caller's view leave without a match. The analysis is that
//! of `sparkles lint --ontology`, and one lookup for each finding asks whether the data
//! keeps to the declarations.

use super::Reader;
use super::check::{Issue, class, locate, over_budget, pattern, predicate};
use crate::mcp::render::Terms;
use oxrdf::NamedNode;
use spargebra::Query;
use sparkles::error::Error;
use sparkles::schema::SchemaReport;
use sparkles_fmt::terminology::{Because, Conflict, Need, Values, Vocabulary, conflicts};
use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

/// The most findings one call reports.
const MAX_FINDINGS: usize = 20;

const OBJECT_PROPERTY: &str = "http://www.w3.org/2002/07/owl#ObjectProperty";
const DATATYPE_PROPERTY: &str = "http://www.w3.org/2002/07/owl#DatatypeProperty";

/// The declarations of a schema report, with the symmetric relations readable from the
/// end that does not state them.
struct Declared<'r> {
    report: &'r SchemaReport,
    equivalents: HashMap<&'r str, Vec<&'r str>>,
    inverses: HashMap<&'r str, Vec<&'r str>>,
}

impl<'r> Declared<'r> {
    fn new(report: &'r SchemaReport) -> Declared<'r> {
        let mut equivalents: HashMap<&str, Vec<&str>> = HashMap::new();
        for c in &report.classes {
            for e in &c.declared.equivalent_classes {
                equivalents.entry(e.as_str()).or_default().push(&c.iri);
            }
        }
        let mut inverses: HashMap<&str, Vec<&str>> = HashMap::new();
        for p in &report.predicates {
            for i in &p.declared.inverse_of {
                inverses.entry(i.as_str()).or_default().push(&p.iri);
            }
        }
        Declared {
            report,
            equivalents,
            inverses,
        }
    }
}

/// Call `each` with every name of `names` until it answers `false`, and answer whether it
/// never did.
fn each_of<'n>(
    names: impl IntoIterator<Item = &'n String>,
    each: &mut dyn FnMut(&str) -> bool,
) -> bool {
    names.into_iter().all(|n| each(n))
}

impl Vocabulary for Declared<'_> {
    fn superclasses(&self, iri: &str, each: &mut dyn FnMut(&str) -> bool) {
        if let Some(c) = class(self.report, iri) {
            let d = &c.declared;
            if !each_of(d.super_classes.iter().chain(&d.equivalent_classes), each) {
                return;
            }
        }
        for s in self.equivalents.get(iri).into_iter().flatten() {
            if !each(s) {
                return;
            }
        }
    }

    fn disjoint(&self, iri: &str, each: &mut dyn FnMut(&str) -> bool) {
        if let Some(c) = class(self.report, iri) {
            each_of(&c.declared.disjoint_with, each);
        }
    }

    fn superproperties(&self, iri: &str, each: &mut dyn FnMut(&str) -> bool) {
        if let Some(p) = predicate(self.report, iri) {
            each_of(&p.declared.super_properties, each);
        }
    }

    fn inverses(&self, iri: &str, each: &mut dyn FnMut(&str) -> bool) {
        if let Some(p) = predicate(self.report, iri)
            && !each_of(&p.declared.inverse_of, each)
        {
            return;
        }
        for i in self.inverses.get(iri).into_iter().flatten() {
            if !each(i) {
                return;
            }
        }
    }

    fn domains(&self, iri: &str, each: &mut dyn FnMut(&str) -> bool) {
        if let Some(p) = predicate(self.report, iri) {
            each_of(&p.declared.domains, each);
        }
    }

    fn ranges(&self, iri: &str, each: &mut dyn FnMut(&str) -> bool) {
        if let Some(p) = predicate(self.report, iri) {
            each_of(&p.declared.ranges, each);
        }
    }

    fn values(&self, iri: &str) -> Option<Values> {
        let types = &predicate(self.report, iri)?.declared.types;
        let has = |t: &str| types.iter().any(|x| x == t);
        match (has(OBJECT_PROPERTY), has(DATATYPE_PROPERTY)) {
            (true, false) => Some(Values::Resources),
            (false, true) => Some(Values::Literals),
            _ => None,
        }
    }
}

/// The lookups of the call: how many it made, and how many it may make.
pub(super) struct Lookups<'a> {
    pub used: &'a mut usize,
    pub max: usize,
}

/// The patterns of `parsed` that nothing in data consistent with the report's
/// declarations matches. A finding about the whole pattern is an error when the data has
/// no node that meets both of its requirements. It is a warning when the data has one,
/// when the lookup was not made or passed its budget, when only a part of the query is
/// concerned, and in an `ASK` query, whose answer is then `false`.
pub(super) fn issues(
    r: &Reader,
    report: &SchemaReport,
    parsed: &Query,
    text: &str,
    prefixes: &BTreeMap<String, String>,
    lookups: Lookups<'_>,
    terms: &mut Terms,
) -> Result<Vec<Issue>, Error> {
    let declared = Declared::new(report);
    let found = conflicts(pattern(parsed), &declared, &|| Instant::now() >= r.deadline);
    let Ok(found) = found else {
        // the engine's own timeout error
        crate::mcp::tools::remaining(r.deadline)?;
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for c in found.into_iter().take(MAX_FINDINGS) {
        let mut message = c.message(&mut |iri| terms.iri(iri));
        let mut error = false;
        if *lookups.used < lookups.max
            && let Some(q) = evidence(r, &c)
        {
            *lookups.used += 1;
            match r.ask(&q, Vec::new()) {
                Ok(true) => message.push_str(". The dataset holds data that disagrees with it"),
                Ok(false) => error = c.whole && !matches!(parsed, Query::Ask { .. }),
                Err(e) if over_budget(&e) => {}
                Err(e) => return Err(e),
            }
        }
        out.push(Issue {
            code: "unsatisfiable-pattern",
            error,
            message,
            at: c.term().and_then(|iri| locate(text, iri, prefixes)),
            term: c.term().map(|iri| terms.iri(iri)),
            suggestions: Vec::new(),
        });
    }
    Ok(out)
}

/// An `ASK` for a node that meets what the conflict says of its node, or `None` when a
/// requirement is not one triple pattern or filter.
fn evidence(r: &Reader, c: &Conflict) -> Option<String> {
    let mut q = String::from("ASK {");
    // the filters come after the patterns that bind their variable
    let mut filters = String::new();
    let mut patterns = 0;
    for (need, graph) in [Some(&c.first), c.second.as_ref()]
        .into_iter()
        .flatten()
        .zip(["g", "h"])
    {
        match requirement(need, graph)? {
            Requirement::Pattern(p) => {
                patterns += 1;
                q.push_str(&format!(" {{ {} }}", r.quads_in(&p, &[], graph)));
            }
            Requirement::Filter(f) => filters.push_str(&format!(" FILTER({f}(?x))")),
        }
    }
    q.push_str(&filters);
    q.push_str(" }");
    (patterns > 0).then_some(q)
}

enum Requirement {
    Pattern(String),
    Filter(&'static str),
}

/// `need` as a condition on `?x`, with `n` in the names of its other variables.
fn requirement(need: &Need, n: &str) -> Option<Requirement> {
    let iri = |i: &str| NamedNode::new(i).ok();
    Some(match &need.because {
        Because::Type(c) => Requirement::Pattern(format!("?x a {}", iri(c)?)),
        Because::Domain(p) => Requirement::Pattern(format!("?x {} ?o{n}", iri(p)?)),
        Because::Range(p) => Requirement::Pattern(format!("?s{n} {} ?x", iri(p)?)),
        Because::Subject => Requirement::Pattern(format!("?x ?p{n} ?o{n}")),
        Because::Iri => Requirement::Filter("isIRI"),
        Because::Literal => Requirement::Filter("isLiteral"),
        // the class hierarchy is a path, which the lookups leave out
        Because::Subclass(_) => return None,
    })
}

//! The OWL 2 profile checks: the EL, QL and RL grammars of the OWL 2 Profiles
//! recommendation and the OWL 2 DL restrictions of the structural specification
//! (typing constraints §5.8.1, reserved vocabulary §5.1–§5.6 and the global
//! restrictions of §11).
//!
//! Every profile is a subset of OWL 2 DL, so the report of EL, QL or RL also lists the
//! DL violations. A violation names the axiom, when there is one, and the section of
//! the rule it breaks.

mod dl;
mod el;
mod ql;
mod rl;

use crate::model::*;
use crate::read::Ontology;
use sparkles_ontology::write_common::exceeds_reader_nesting;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Visit the reachable part of a sparse property hierarchy. A caller with
/// multiple roots can share the visited set without materializing a closure.
fn walk_roles<'a, P: Ord, E>(
    edges: &'a BTreeMap<P, BTreeSet<P>>,
    root: &'a P,
    seen: &mut BTreeSet<&'a P>,
    steps: &mut usize,
    stop: &mut impl FnMut() -> Result<(), E>,
    mut found: impl FnMut(&P) -> bool,
) -> Result<bool, E> {
    let mut stack = vec![root];
    while let Some(p) = stack.pop() {
        dl::tick(steps, stop)?;
        if !seen.insert(p) {
            continue;
        }
        if found(p) {
            return Ok(true);
        }
        if let Some(next) = edges.get(p) {
            for q in next {
                dl::tick(steps, stop)?;
                stack.push(q);
            }
        }
    }
    Ok(false)
}

fn axiom_exceeds_nesting(ax: &Axiom) -> bool {
    exceeds_reader_nesting(ax, || Ok::<_, std::convert::Infallible>(())).unwrap()
}

const NESTING: &str = "OWL structural nesting limit";

fn nesting_message() -> String {
    format!(
        "the axiom exceeds the nesting limit of {} levels",
        crate::read::MAX_NESTING
    )
}

/// An OWL 2 profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Profile {
    El,
    Ql,
    Rl,
    Dl,
}

impl Profile {
    pub const ALL: [Profile; 4] = [Profile::El, Profile::Ql, Profile::Rl, Profile::Dl];

    /// `el`, `ql`, `rl` or `dl`.
    pub fn parse(s: &str) -> Option<Profile> {
        match s.to_ascii_lowercase().as_str() {
            "el" => Some(Profile::El),
            "ql" => Some(Profile::Ql),
            "rl" => Some(Profile::Rl),
            "dl" => Some(Profile::Dl),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Profile::El => "el",
            Profile::Ql => "ql",
            Profile::Rl => "rl",
            Profile::Dl => "dl",
        }
    }

    /// `OWL 2 EL`, …
    pub fn title(self) -> &'static str {
        match self {
            Profile::El => "OWL 2 EL",
            Profile::Ql => "OWL 2 QL",
            Profile::Rl => "OWL 2 RL",
            Profile::Dl => "OWL 2 DL",
        }
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.title())
    }
}

/// One axiom outside a profile, or a restriction of the whole ontology it breaks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation<A = Option<Axiom>> {
    pub axiom: A,
    pub graph: Option<u32>,
    /// the document and section of the rule, such as `OWL 2 Profiles §2.2.3`
    pub rule: String,
    pub message: String,
}

/// The answer of a check for one profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub profile: Profile,
    pub conforms: bool,
    /// the axioms checked
    pub axioms: usize,
    pub checked: usize,
    pub violations: Vec<Violation>,
    /// the violations found, listed or not
    pub total: usize,
    pub truncated: bool,
}

/// The options of a check.
#[derive(Clone, Copy, Debug)]
pub struct CheckOptions {
    /// the most violations a report lists
    pub max_violations: usize,
}

impl Default for CheckOptions {
    fn default() -> CheckOptions {
        CheckOptions {
            max_violations: 1000,
        }
    }
}

/// A rule broken by part of an axiom: its section and message.
pub(crate) struct Broken {
    pub rule: &'static str,
    pub message: String,
}

/// Borrowed message representation for a single OWL 2 EL violation so callers can
/// compute exact byte lengths and check memory admission before allocating owned strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BrokenMsg<'a> {
    Static(&'static str),
    NotAllowed(&'static str),
    ForbiddenDatatype(&'a str),
}

/// Borrowed, allocation-free representation of a single OWL 2 EL violation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BrokenRef<'a> {
    pub rule: &'static str,
    pub msg: BrokenMsg<'a>,
}

impl BrokenRef<'_> {
    pub(crate) const fn static_msg(rule: &'static str, msg: &'static str) -> Self {
        Self {
            rule,
            msg: BrokenMsg::Static(msg),
        }
    }

    pub(crate) fn rule_len(self) -> usize {
        self.rule.len()
    }

    pub(crate) fn msg_len(self) -> usize {
        match self.msg {
            BrokenMsg::Static(s) => s.len(),
            BrokenMsg::NotAllowed(name) => name.len() + " is not allowed".len(),
            BrokenMsg::ForbiddenDatatype(iri) => {
                "the datatype <".len() + iri.len() + "> is not allowed".len()
            }
        }
    }

    pub(crate) fn message_to_owned_exact(self) -> String {
        let mut message = String::with_capacity(self.msg_len());
        match self.msg {
            BrokenMsg::Static(s) => message.push_str(s),
            BrokenMsg::NotAllowed(name) => {
                message.push_str(name);
                message.push_str(" is not allowed");
            }
            BrokenMsg::ForbiddenDatatype(iri) => {
                message.push_str("the datatype <");
                message.push_str(iri);
                message.push_str("> is not allowed");
            }
        }
        message
    }

    pub(crate) fn to_owned_exact(self) -> (String, String) {
        let mut rule = String::with_capacity(self.rule.len());
        rule.push_str(self.rule);
        (rule, self.message_to_owned_exact())
    }

    pub(crate) fn to_broken(self) -> Broken {
        Broken {
            rule: self.rule,
            message: self.message_to_owned_exact(),
        }
    }
}

pub(crate) fn broken(rule: &'static str, message: impl Into<String>) -> Broken {
    Broken {
        rule,
        message: message.into(),
    }
}

/// The rules of OWL 2 EL that one axiom breaks, without the global restriction on the
/// ranges of property chains and without the rule against anonymous individuals, which
/// the classifier takes as fresh individuals that no answer names (roadmap item 1281).
#[cfg(test)]
pub(crate) fn el_axiom_with_anonymous(ax: &AxiomKind) -> Vec<Broken> {
    el::axiom_kind_with(ax, true)
}

/// The first rule of [`el::axiom_kind_with`] (with `anonymous = true`) that one axiom
/// breaks, which allocates only for an axiom that the allocation-free check cannot pass,
/// so that a classification checks its axioms without copying their names. That check
/// passes no anonymous individual, so an axiom that holds one takes the full check.
pub(crate) fn el_first(ax: &AxiomKind) -> Option<Broken> {
    if el::certainly_el(ax) {
        None
    } else {
        el::first_with_anonymous(ax)
    }
}

/// The first rule of [`el::axiom_kind_with`] (with `anonymous = true`) that `ax` breaks,
/// decided without heap allocation in a single pass that polls `poll` every `poll_step`
/// AST nodes.
pub(crate) fn el_first_polled<'a, E>(
    ax: &'a AxiomKind,
    poll_step: usize,
    visited: &mut usize,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<Option<BrokenRef<'a>>, E> {
    el::first_with_anonymous_polled(ax, poll_step, visited, poll)
}

/// Whether `ax` breaks any rule of [`el::axiom_kind_with`] (with `anonymous = true`),
/// decided without allocating and polling `poll` every `poll_step` AST nodes.
pub(crate) fn el_breaks_with_anonymous_polled<E>(
    ax: &AxiomKind,
    poll_step: usize,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    el::breaks_with_anonymous_polled(ax, poll_step, poll)
}

pub(crate) use el::ElTopScan;

/// Fused allocation-free, cooperatively polled EL profile check and item 805 rewrite
/// trigger scan for one logical axiom (after excluding `top_inclusion`).
pub(crate) fn el_breaks_and_top_with_anonymous_polled<E>(
    ax: &AxiomKind,
    allow_data_keys: bool,
    poll_step: usize,
    visited: &mut usize,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<ElTopScan, E> {
    el::breaks_and_top_with_anonymous_polled(ax, allow_data_keys, poll_step, visited, poll)
}

/// Checks axioms one at a time against several profiles. The ontology given to
/// [`new`](Checker::new) supplies the typing, the property hierarchy and the datatype
/// definitions that the global restrictions need; the axioms passed to
/// [`axiom`](Checker::axiom) can come from it or be streamed from a store.
pub struct Checker {
    profiles: Vec<Profile>,
    opts: CheckOptions,
    dl: Option<dl::Dl>,
    el: Option<el::El>,
    reports: Vec<Report>,
    checked: usize,
}

impl Checker {
    pub fn new(ontology: &Ontology, profiles: &[Profile], opts: CheckOptions) -> Checker {
        let mut profiles: Vec<Profile> = profiles.to_vec();
        profiles.sort();
        profiles.dedup();
        let dl = (!profiles.is_empty()).then(|| dl::Dl::new(ontology));
        let el = profiles
            .contains(&Profile::El)
            .then(|| el::El::new(ontology.axiom_set()));
        let reports = profiles
            .iter()
            .map(|p| Report {
                profile: *p,
                conforms: true,
                axioms: 0,
                checked: 0,
                violations: Vec::new(),
                total: 0,
                truncated: false,
            })
            .collect();
        Checker {
            profiles,
            opts,
            dl,
            el,
            reports,
            checked: 0,
        }
    }

    fn push(&mut self, n: usize, v: Violation) {
        let max = self.opts.max_violations;
        let r = &mut self.reports[n];
        r.conforms = false;
        r.total += 1;
        if r.violations.len() < max {
            r.violations.push(v);
        } else {
            r.truncated = true;
        }
    }

    /// Check one axiom; `graph` is where it was read from.
    pub fn axiom(&mut self, ax: &Axiom, graph: Option<u32>) {
        let Some(dl) = self.dl.as_mut() else { return };
        self.checked += 1;
        if axiom_exceeds_nesting(ax) {
            for n in 0..self.profiles.len() {
                // An owned report cannot recursively clone an unbounded input.
                self.push(
                    n,
                    Violation {
                        graph,
                        axiom: None,
                        rule: NESTING.into(),
                        message: nesting_message(),
                    },
                );
            }
            return;
        }
        let dl = dl.axiom(ax);
        for n in 0..self.profiles.len() {
            let own = match self.profiles[n] {
                Profile::El => {
                    let mut b = el::axiom(ax);
                    b.extend(self.el.as_ref().expect("EL requested").chain_ranges(ax));
                    b
                }
                Profile::Ql => ql::axiom(ax),
                Profile::Rl => rl::axiom(ax),
                Profile::Dl => Vec::new(),
            };
            let title = self.profiles[n].title();
            for b in own.into_iter().chain(dl.iter().map(|b| Broken {
                rule: b.rule,
                message: b.message.clone(),
            })) {
                let message = if b.rule.starts_with("OWL 2 Profiles") {
                    format!("{} in {title}", b.message)
                } else {
                    b.message
                };
                self.push(
                    n,
                    Violation {
                        axiom: Some(ax.clone()),
                        graph,
                        rule: b.rule.to_string(),
                        message,
                    },
                );
            }
        }
    }

    /// Note a triple that maps to no axiom, such as an assertion triple streamed from a
    /// store: it keeps the ontology out of OWL 2 DL, and so out of every profile.
    pub fn unmapped(&mut self, t: &oxrdf::Triple, graph: Option<u32>) {
        let v = Violation {
            axiom: None,
            graph,
            rule: "OWL 2 Mapping to RDF Graphs §3".into(),
            message: format!("the triple {t} maps to no axiom"),
        };
        for n in 0..self.profiles.len() {
            self.push(n, v.clone());
        }
    }

    /// Finish the check: the restrictions of the whole ontology, and the reports.
    pub fn finish(mut self) -> Vec<Report> {
        let Some(mut dl) = self.dl.take() else {
            return self.reports;
        };
        let global = dl.finish();
        for n in 0..self.profiles.len() {
            for v in &global {
                self.push(n, v.clone());
            }
            self.reports[n].axioms = self.checked;
            self.reports[n].checked = self.checked;
        }
        self.reports
    }
}

/// The axioms of an ontology split by one profile's own grammar (§2 to §4 of OWL 2
/// Profiles), or for OWL 2 DL by the restrictions that apply to one axiom at a time:
/// those inside it and the violations of those outside, one per broken rule. The DL
/// restrictions over the whole ontology, such as the typing of entities, are left to a
/// check.
#[derive(Clone, Debug, Default)]
pub struct Partition<'a> {
    /// the axioms of the terminology the profile's grammar allows, in order
    pub inside: Vec<Axiom>,
    /// Each exclusion borrows its axiom, including expressions too deep to clone.
    pub outside: Vec<Violation<&'a Axiom>>,
}

impl Partition<'_> {
    /// The axioms outside the profile, each once.
    pub fn outside_axioms(&self) -> std::collections::BTreeSet<&Axiom> {
        self.outside.iter().map(|v| v.axiom).collect()
    }
}

/// Split the axioms of `ontology` by the grammar of `profile`. Unlike [`check`], an
/// EL, QL or RL partition applies the profile's own rules only, without the OWL 2 DL
/// global restrictions or the unmapped triples, since it serves a consumer that uses
/// the axioms a profile allows and sets the others aside: query rewriting under OWL 2
/// QL (spec F17 §7) reads `inside`, and a materialization under OWL 2 RL warns about
/// `outside` (spec F21 §7).
pub fn partition(ontology: &Ontology, profile: Profile) -> Partition<'_> {
    let el = (profile == Profile::El).then(|| el::El::new(ontology.axiom_set()));
    let mut dl = (profile == Profile::Dl).then(|| dl::Dl::new(ontology));
    let title = profile.title();
    let mut out = Partition::default();
    for (ax, origins) in &ontology.axioms {
        if axiom_exceeds_nesting(ax) {
            out.outside.push(Violation {
                axiom: ax,
                graph: origins.first().map(|o| o.graph),
                rule: NESTING.into(),
                message: nesting_message(),
            });
            continue;
        }
        let broken = match (profile, &el, &mut dl) {
            (Profile::El, Some(el), _) => {
                let mut b = el::axiom(ax);
                b.extend(el.chain_ranges(ax));
                b
            }
            (Profile::Ql, _, _) => ql::axiom(ax),
            (Profile::Rl, _, _) => rl::axiom(ax),
            (Profile::Dl, _, Some(dl)) => dl.axiom(ax),
            _ => Vec::new(),
        };
        if broken.is_empty() {
            out.inside.push(ax.clone());
            continue;
        }
        let graph = origins.first().map(|o| o.graph);
        for b in broken {
            let message = if b.rule.starts_with("OWL 2 Profiles") {
                format!("{} in {title}", b.message)
            } else {
                b.message
            };
            out.outside.push(Violation {
                axiom: ax,
                graph,
                rule: b.rule.to_string(),
                message,
            });
        }
    }
    out
}

/// A grammar step (`None`) or an allocation-free diagnostic. Callers add
/// the profile title when presenting a diagnostic, as in `axiom_violations`.
#[doc(hidden)]
pub type GrammarSink<'a, E> =
    dyn FnMut(Option<(&'static str, fmt::Arguments<'_>)>) -> Result<(), E> + 'a;

#[doc(hidden)]
pub use dl::{ql_global_violation, ql_global_violation_with_scratch};
#[doc(hidden)]
pub use ql::visit as visit_ql_axiom;
#[doc(hidden)]
pub use rl::visit as visit_rl_axiom;

/// Record forbidden terms in a fixed-size set. The old signature enumerated
/// unique terms in lexical order within each entity kind.
fn report_terms<E, const N: usize>(
    terms: [&'static str; N],
    found: [bool; N],
    rule: &'static str,
    kind: &str,
    out: &mut GrammarSink<'_, E>,
) -> Result<(), E> {
    let mut entries = std::array::from_fn::<_, N, _>(|i| (terms[i], found[i]));
    entries.sort_unstable();
    for (name, present) in entries {
        if present {
            out(Some((
                rule,
                format_args!("the {kind} <{name}> is not allowed"),
            )))?;
        }
    }
    Ok(())
}

/// The rules of the EL, QL or RL grammar that one axiom breaks, each as its rule and
/// message, as [`partition`] finds them. The global restrictions, such as the range
/// restriction on property chains in OWL 2 EL, are left out, and OWL 2 DL, whose
/// restrictions need the whole ontology, answers nothing.
pub fn axiom_violations(ax: &Axiom, profile: Profile) -> Vec<(String, String)> {
    if profile != Profile::Dl && axiom_exceeds_nesting(ax) {
        return vec![(NESTING.into(), nesting_message())];
    }
    let broken = match profile {
        Profile::El => el::axiom(ax),
        Profile::Ql => ql::axiom(ax),
        Profile::Rl => rl::axiom(ax),
        Profile::Dl => Vec::new(),
    };
    let title = profile.title();
    broken
        .into_iter()
        .map(|b| {
            let message = if b.rule.starts_with("OWL 2 Profiles") {
                format!("{} in {title}", b.message)
            } else {
                b.message
            };
            (b.rule.to_string(), message)
        })
        .collect()
}

/// Check every axiom of an ontology against `profiles`.
pub fn check(ontology: &Ontology, profiles: &[Profile], opts: CheckOptions) -> Vec<Report> {
    let mut c = Checker::new(ontology, profiles, opts);
    for (ax, origins) in &ontology.axioms {
        c.axiom(ax, origins.first().map(|o| o.graph));
    }
    c.finish()
}

/// Stream every violation of `ontology` against `profile` (including OWL 2 DL global
/// restrictions) without capping or cloning all violations up front, polling `stop` every
/// 32 steps. Stops early when `visit` returns `Ok(false)`.
pub fn visit_violations_polled<E>(
    ontology: &Ontology,
    profile: Profile,
    mut stop: impl FnMut() -> Result<(), E>,
    mut visit: impl FnMut(&str, Option<&Axiom>, &str) -> Result<bool, E>,
) -> Result<(), E> {
    let mut dl = dl::Dl::new_polled(ontology, &mut stop)?;
    let el = (profile == Profile::El)
        .then(|| el::El::new_polled(ontology.axiom_set(), &mut stop))
        .transpose()?;
    let title = profile.title();
    let mut steps: usize = 0;
    for ax in ontology.axioms.keys() {
        dl::tick(&mut steps, &mut stop)?;
        if exceeds_reader_nesting(ax, || dl::tick(&mut steps, &mut stop))? {
            if !visit(NESTING, Some(ax), &nesting_message())? {
                return Ok(());
            }
            continue;
        }
        let own = match (profile, &el) {
            (Profile::El, Some(el)) => {
                let mut b = el::axiom(ax);
                b.extend(el.chain_ranges_polled(ax, &mut stop)?);
                b
            }
            (Profile::Ql, _) => ql::axiom(ax),
            (Profile::Rl, _) => rl::axiom(ax),
            _ => Vec::new(),
        };
        let dl_broken = dl.axiom_polled(ax, &mut steps, &mut stop)?;
        for b in own.into_iter().chain(dl_broken) {
            let message = if b.rule.starts_with("OWL 2 Profiles") {
                format!("{} in {title}", b.message)
            } else {
                b.message
            };
            if !visit(b.rule, Some(ax), &message)? {
                return Ok(());
            }
        }
    }
    let global = dl.finish_polled(&mut stop)?;
    for v in &global {
        steps = steps.wrapping_add(1);
        if (steps & 31) == 0 {
            stop()?;
        }
        if !visit(&v.rule, v.axiom.as_ref(), &v.message)? {
            return Ok(());
        }
    }
    stop()
}

/// The datatypes that OWL 2 EL and OWL 2 QL forbid (Profiles §2.2.1 and §3.2.1).
pub(crate) const EL_QL_FORBIDDEN_DATATYPES: [&str; 15] = [
    "http://www.w3.org/2001/XMLSchema#double",
    "http://www.w3.org/2001/XMLSchema#float",
    "http://www.w3.org/2001/XMLSchema#nonPositiveInteger",
    "http://www.w3.org/2001/XMLSchema#positiveInteger",
    "http://www.w3.org/2001/XMLSchema#negativeInteger",
    "http://www.w3.org/2001/XMLSchema#long",
    "http://www.w3.org/2001/XMLSchema#int",
    "http://www.w3.org/2001/XMLSchema#short",
    "http://www.w3.org/2001/XMLSchema#byte",
    "http://www.w3.org/2001/XMLSchema#unsignedLong",
    "http://www.w3.org/2001/XMLSchema#unsignedInt",
    "http://www.w3.org/2001/XMLSchema#unsignedShort",
    "http://www.w3.org/2001/XMLSchema#unsignedByte",
    "http://www.w3.org/2001/XMLSchema#language",
    "http://www.w3.org/2001/XMLSchema#boolean",
];

/// The individuals of an axiom outside its annotations.
pub(crate) fn individuals(ax: &AxiomKind) -> Vec<&Individual> {
    fn ce<'a>(c: &'a ClassExpression, out: &mut Vec<&'a Individual>) {
        use ClassExpression as C;
        match c {
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                cs.iter().for_each(|c| ce(c, out))
            }
            C::ObjectComplementOf(c)
            | C::ObjectSomeValuesFrom(_, c)
            | C::ObjectAllValuesFrom(_, c) => ce(c, out),
            C::ObjectMinCardinality(_, _, Some(c))
            | C::ObjectMaxCardinality(_, _, Some(c))
            | C::ObjectExactCardinality(_, _, Some(c)) => ce(c, out),
            C::ObjectOneOf(is) => out.extend(is.iter()),
            C::ObjectHasValue(_, i) => out.push(i),
            _ => {}
        }
    }
    use AxiomKind as K;
    let mut out = Vec::new();
    match ax {
        K::SubClassOf(a, b) => {
            ce(a, &mut out);
            ce(b, &mut out);
        }
        K::EquivalentClasses(cs) => cs.iter().for_each(|c| ce(c, &mut out)),
        K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => cs.iter().for_each(|c| ce(c, &mut out)),
        K::ObjectPropertyDomain(_, c)
        | K::ObjectPropertyRange(_, c)
        | K::DataPropertyDomain(_, c)
        | K::HasKey(c, _, _) => ce(c, &mut out),
        K::ClassAssertion(c, i) => {
            ce(c, &mut out);
            out.push(i);
        }
        K::SameIndividual(is) => out.extend(is.iter()),
        K::DifferentIndividuals(is) => out.extend(is.iter()),
        K::ObjectPropertyAssertion(_, a, b) | K::NegativeObjectPropertyAssertion(_, a, b) => {
            out.push(a);
            out.push(b);
        }
        K::DataPropertyAssertion(_, a, _) | K::NegativeDataPropertyAssertion(_, a, _) => {
            out.push(a)
        }
        _ => {}
    }
    out
}

/// The datatypes of an axiom outside its annotations, from its data ranges and
/// literals.
pub(crate) fn datatypes(ax: &AxiomKind) -> Vec<String> {
    let mut s = crate::model::Signature::default();
    s.axiom(ax);
    let mut out: Vec<String> =
        s.0.into_iter()
            .filter_map(|e| match e {
                Entity::Datatype(d) => Some(d.as_str().to_string()),
                _ => None,
            })
            .collect();
    // declarations of datatypes name them but do not use them
    if matches!(ax, AxiomKind::Declaration(_)) {
        out.clear();
    }
    out
}

#[cfg(test)]
mod el_first_tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::BTreeSet;

    const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

    fn ind() -> impl Strategy<Value = Individual> {
        prop_oneof![
            4 => (0..3u8).prop_map(|i| Individual::Named(NamedIndividual::new(format!("urn:i{i}")))),
            1 => (0..2u8).prop_map(|i| Individual::anonymous(format!("b{i}"))),
        ]
    }

    fn ope() -> impl Strategy<Value = ObjectPropertyExpression> {
        prop_oneof![
            4 => (0..3u8).prop_map(|p| ObjectPropertyExpression::Property(ObjectProperty::new(format!("urn:p{p}")))),
            1 => (0..2u8).prop_map(|p| ObjectPropertyExpression::InverseOf(ObjectProperty::new(format!("urn:p{p}")))),
        ]
    }

    fn datatype() -> impl Strategy<Value = Datatype> {
        prop::sample::select(vec!["integer", "double", "string", "float", "dateTime"])
            .prop_map(|d| Datatype::new(format!("{XSD}{d}")))
    }

    fn literal() -> impl Strategy<Value = Literal> {
        prop_oneof![
            Just(Literal::simple("a")),
            Just(Literal::lang("a", "en").unwrap()),
            prop::sample::select(vec!["integer", "double", "string", "float"])
                .prop_map(|d| Literal::typed("1", &format!("{XSD}{d}"))),
        ]
    }

    fn data_range() -> impl Strategy<Value = DataRange> {
        let leaf = prop_oneof![
            datatype().prop_map(DataRange::Datatype),
            prop::collection::btree_set(literal(), 1..3).prop_map(DataRange::OneOf),
        ];
        leaf.prop_recursive(2, 6, 2, |inner| {
            prop_oneof![
                prop::collection::btree_set(inner.clone(), 1..3)
                    .prop_map(DataRange::IntersectionOf),
                prop::collection::btree_set(inner.clone(), 1..3).prop_map(DataRange::UnionOf),
                inner.prop_map(|r| DataRange::ComplementOf(Box::new(r))),
            ]
        })
    }

    fn dp() -> impl Strategy<Value = DataProperty> {
        (0..2u8).prop_map(|p| DataProperty::new(format!("urn:d{p}")))
    }

    fn class_expression() -> impl Strategy<Value = ClassExpression> {
        use ClassExpression as C;
        let leaf = prop_oneof![
            4 => (0..4u8).prop_map(|c| C::Class(Class::new(format!("urn:c{c}")))),
            1 => ope().prop_map(C::ObjectHasSelf),
            1 => (ope(), ind()).prop_map(|(p, i)| C::ObjectHasValue(p, i)),
            1 => prop::collection::btree_set(ind(), 1..3).prop_map(C::ObjectOneOf),
            1 => (dp(), literal()).prop_map(|(p, l)| C::DataHasValue(p, l)),
            1 => (dp(), data_range()).prop_map(|(p, r)| C::DataSomeValuesFrom(vec![p], r)),
            1 => (0..3u32, dp(), prop::option::of(data_range()))
                .prop_map(|(n, p, r)| C::DataMinCardinality(n, p, r)),
        ];
        leaf.prop_recursive(3, 16, 3, |inner| {
            prop_oneof![
                3 => prop::collection::btree_set(inner.clone(), 1..4).prop_map(C::ObjectIntersectionOf),
                3 => (ope(), inner.clone()).prop_map(|(p, c)| C::ObjectSomeValuesFrom(p, Box::new(c))),
                1 => prop::collection::btree_set(inner.clone(), 1..3).prop_map(C::ObjectUnionOf),
                1 => inner.clone().prop_map(|c| C::ObjectComplementOf(Box::new(c))),
                1 => (ope(), inner.clone()).prop_map(|(p, c)| C::ObjectAllValuesFrom(p, Box::new(c))),
                1 => (0..3u32, ope(), prop::option::of(inner))
                    .prop_map(|(n, p, c)| C::ObjectMinCardinality(n, p, c.map(Box::new))),
            ]
        })
    }

    fn axiom() -> impl Strategy<Value = AxiomKind> {
        use AxiomKind as K;
        let ces = || prop::collection::btree_set(class_expression(), 1..3);
        let inds = || prop::collection::btree_set(ind(), 1..3);
        prop_oneof![
            4 => (class_expression(), class_expression()).prop_map(|(a, b)| K::SubClassOf(a, b)),
            2 => ces().prop_map(K::EquivalentClasses),
            1 => prop::collection::vec(class_expression(), 1..3)
                .prop_map(|v| K::DisjointClasses(v.into())),
            2 => (class_expression(), ind()).prop_map(|(c, i)| K::ClassAssertion(c, i)),
            1 => (ope(), ind(), ind()).prop_map(|(p, a, b)| K::ObjectPropertyAssertion(p, a, b)),
            1 => (ope(), ind(), ind()).prop_map(|(p, a, b)| K::NegativeObjectPropertyAssertion(p, a, b)),
            1 => (ope(), ope()).prop_map(|(a, b)| K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(a), b)),
            1 => (prop::collection::vec(ope(), 1..3), ope())
                .prop_map(|(ps, b)| K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), b)),
            1 => prop::collection::btree_set(ope(), 1..3).prop_map(K::EquivalentObjectProperties),
            1 => prop::collection::vec(ope(), 1..3)
                .prop_map(|v| K::DisjointObjectProperties(v.into())),
            1 => (ope(), class_expression()).prop_map(|(p, c)| K::ObjectPropertyDomain(p, c)),
            1 => (ope(), class_expression()).prop_map(|(p, c)| K::ObjectPropertyRange(p, c)),
            1 => ope().prop_map(K::TransitiveObjectProperty),
            1 => ope().prop_map(K::ReflexiveObjectProperty),
            1 => ope().prop_map(K::FunctionalObjectProperty),
            1 => ope().prop_map(K::SymmetricObjectProperty),
            1 => inds().prop_map(K::SameIndividual),
            1 => prop::collection::vec(ind(), 1..3).prop_map(|v| K::DifferentIndividuals(v.into())),
            1 => datatype().prop_map(|d| K::Declaration(Entity::Datatype(d))),
            1 => (0..2u8).prop_map(|c| K::Declaration(Entity::Class(Class::new(format!("urn:c{c}"))))),
            1 => (dp(), data_range()).prop_map(|(p, r)| K::DataPropertyRange(p, r)),
            1 => (datatype(), data_range()).prop_map(|(d, r)| K::DatatypeDefinition(d, r)),
            1 => (dp(), class_expression()).prop_map(|(p, c)| K::DataPropertyDomain(p, c)),
            1 => (dp(), ind(), literal()).prop_map(|(p, a, l)| K::DataPropertyAssertion(p, a, l)),
            1 => (dp(), ind(), literal()).prop_map(|(p, a, l)| K::NegativeDataPropertyAssertion(p, a, l)),
            1 => literal().prop_map(|l| {
                K::AnnotationAssertion(
                    AnnotationProperty::new("urn:ap"),
                    AnnotationSubject::Iri(Iri::new("urn:s").unwrap()),
                    AnnotationValue::Literal(l),
                )
            }),
            1 => (class_expression(), prop::collection::btree_set(ope(), 0..2))
                .prop_map(|(c, ops)| K::HasKey(c, ops, BTreeSet::new())),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4096))]
        /// The allocation-free check passes only axioms that break no rule, even with
        /// the rule against anonymous individuals, and the first rule broken is the first
        /// of the full check without that rule, with its message.
        #[test]
        fn el_first_matches_el_axiom(k in axiom()) {
            let strict = el::axiom_kind(&k);
            if el::certainly_el(&k) {
                prop_assert!(strict.is_empty(), "{k:?} passed but breaks {:?}", strict[0].message);
            }
            let all = el_axiom_with_anonymous(&k);
            let first = el_first(&k);
            let mut visited_first = 0usize;
            let first_polled = el_first_polled(
                &k,
                1,
                &mut visited_first,
                &mut || Ok::<(), ()>(()),
            )
            .unwrap();
            let breaks = el_breaks_with_anonymous_polled(&k, 1, &mut || Ok::<(), ()>(())).unwrap();
            let mut visited = 0usize;
            let fused = el_breaks_and_top_with_anonymous_polled(
                &k,
                false,
                1,
                &mut visited,
                &mut || Ok::<(), ()>(()),
            )
            .unwrap();
            prop_assert!(visited_first > 0);
            prop_assert_eq!(breaks, !all.is_empty());
            if fused != ElTopScan::RewriteTrigger {
                prop_assert_eq!(fused == ElTopScan::OutsideEl, breaks);
            }
            let expected = all.into_iter().next().map(|b| (b.rule, b.message));
            prop_assert_eq!(
                first.map(|b| (b.rule, b.message)),
                expected.clone()
            );
            if let Some(bref) = first_polled {
                let (rule, msg) = bref.to_owned_exact();
                prop_assert_eq!(bref.rule_len(), rule.len());
                prop_assert_eq!(bref.msg_len(), msg.len());
                prop_assert_eq!(Some((bref.rule, msg)), expected);
            } else {
                prop_assert_eq!(None, expected);
            }
        }
    }

    /// The axioms of an ontology in OWL 2 EL pass the allocation-free check, so that a
    /// classification does not fall back to the full one for them.
    #[test]
    fn el_axioms_pass_without_allocating() {
        use ClassExpression as C;
        let c = |n: &str| C::Class(Class::new(format!("urn:{n}")));
        let p = ObjectPropertyExpression::Property(ObjectProperty::new("urn:p"));
        let a = Individual::Named(NamedIndividual::new("urn:a"));
        let ks = [
            AxiomKind::SubClassOf(
                c("a"),
                C::ObjectIntersectionOf(BTreeSet::from([
                    c("b"),
                    C::ObjectSomeValuesFrom(p.clone(), Box::new(c("c"))),
                ])),
            ),
            AxiomKind::ClassAssertion(c("a"), a.clone()),
            AxiomKind::ObjectPropertyAssertion(p.clone(), a.clone(), a),
            AxiomKind::Declaration(Entity::Class(Class::new("urn:a"))),
            AxiomKind::TransitiveObjectProperty(p),
        ];
        for k in &ks {
            assert!(el::certainly_el(k), "{k:?}");
        }
    }
}

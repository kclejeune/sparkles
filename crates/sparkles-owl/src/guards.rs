//! OWL axioms as closed-world SHACL shapes (spec F21, roadmap item 1330).
//!
//! An OWL axiom such as `ObjectPropertyDomain(:teaches :Professor)` lets a reasoner infer
//! that a subject of `:teaches` is a professor and never rejects data. [`compile`] reads
//! the same axiom as a constraint on the data at hand and writes a SHACL Core shape in
//! Turtle that reports a subject of `:teaches` without the type. The shapes are ordinary
//! SHACL, so a write guard, a validation request or another SHACL processor can enforce
//! them.
//!
//! The reading is closed-world and names individuals uniquely. A missing value breaks a
//! minimum cardinality, and two different IRIs count as two values of a functional
//! property even when `owl:sameAs` could equate them.
//!
//! An axiom that only adds information, such as `SubClassOf` between two named classes or
//! a transitive property, has no closed-world reading here. It is listed in
//! [`Guards::left`] with the reason, as is every axiom that SHACL Core cannot express, so
//! that nothing is dropped silently.
//!
//! ```
//! use sparkles_owl::{guards::{self, GuardOptions}, model::*};
//! let domain = Axiom::from(AxiomKind::ObjectPropertyDomain(
//!     ObjectProperty::new("http://ex.org/teaches").into(),
//!     Class::new("http://ex.org/Professor").into(),
//! ));
//! let g = guards::compile(&[&domain], &GuardOptions::default(),
//!     &|_, i| Ok(format!("urn:x-guard:{i}")), &|| false, &|_| true).unwrap();
//! assert_eq!(g.shapes, 1);
//! assert!(g.turtle.contains("sh:targetSubjectsOf <http://ex.org/teaches>"));
//! assert!(g.turtle.contains("sh:class <http://ex.org/Professor>"));
//! ```

use crate::model::*;
use crate::{ofn, vocab};
use std::collections::BTreeSet;

/// How deeply a class expression or data range nests at most.
pub const MAX_DEPTH: usize = 32;
/// The bytes of an axiom's text that a shape's message quotes at most.
pub const MAX_MESSAGE: usize = 1024;

/// How severe a violation of the compiled shapes is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GuardSeverity {
    #[default]
    Violation,
    Warning,
    Info,
}

impl GuardSeverity {
    pub const ALL: [GuardSeverity; 3] = [
        GuardSeverity::Violation,
        GuardSeverity::Warning,
        GuardSeverity::Info,
    ];

    /// `violation`, `warning` or `info`.
    pub fn name(self) -> &'static str {
        match self {
            GuardSeverity::Violation => "violation",
            GuardSeverity::Warning => "warning",
            GuardSeverity::Info => "info",
        }
    }

    pub fn parse(s: &str) -> Option<GuardSeverity> {
        GuardSeverity::ALL
            .into_iter()
            .find(|v| v.name().eq_ignore_ascii_case(s))
    }

    fn term(self) -> &'static str {
        match self {
            GuardSeverity::Violation => "sh:Violation",
            GuardSeverity::Warning => "sh:Warning",
            GuardSeverity::Info => "sh:Info",
        }
    }
}

/// The severity and the bounds of a compilation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuardOptions {
    pub severity: GuardSeverity,
    /// refuse to write more shapes
    pub max_shapes: usize,
    /// refuse to write more bytes of Turtle
    pub max_bytes: usize,
}

impl Default for GuardOptions {
    fn default() -> Self {
        GuardOptions {
            severity: GuardSeverity::Violation,
            max_shapes: 10_000,
            max_bytes: 16 << 20,
        }
    }
}

/// Why a compilation answered no shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardError {
    /// the caller's `stop` said so
    Stopped,
    /// the caller's `admit` refused a growth of the compilation's state
    Memory,
    /// the shapes are more than the options take
    Shapes(usize),
    /// the Turtle is longer than the options take
    Bytes(usize),
}

impl std::fmt::Display for GuardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GuardError::Stopped => f.write_str("the compilation of the guards was stopped"),
            GuardError::Memory => {
                f.write_str("the compilation of the guards passed its memory budget")
            }
            GuardError::Shapes(n) => write!(f, "the ontology compiles to more than {n} shapes"),
            GuardError::Bytes(n) => write!(f, "the shapes are longer than {n} bytes"),
        }
    }
}

impl std::error::Error for GuardError {}

/// An axiom that the shapes enforce in part or not at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Left {
    /// its position among the axioms given
    pub axiom: usize,
    pub reason: &'static str,
    /// whether the shapes enforce another part of the axiom
    pub partial: bool,
}

/// The shapes of an ontology.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Guards {
    /// the shapes graph, which is the prefix declaration alone when nothing compiles
    pub turtle: String,
    /// how many top-level shapes [`turtle`](Self::turtle) holds
    pub shapes: usize,
    /// how many axioms have at least one shape
    pub enforced: usize,
    /// the axioms without a shape and those a shape enforces in part, in the order given.
    /// Declarations, annotations and assertions state no constraint and are not listed.
    pub left: Vec<Left>,
    /// the bytes the value holds
    pub bytes: usize,
}

const HIERARCHY: &str =
    "a named superclass is inferred, and validation follows rdfs:subClassOf in the data";
const CONVERSE: &str = "the other direction of a definition is inferred and not enforced";
const INFERS: &str = "the axiom infers property values and constrains none";
const TRIVIAL: &str = "the axiom holds of every graph";
const UNTARGETED: &str = "no class or property selects the nodes the axiom is about";
const KEY: &str = "a key compares two nodes, which SHACL Core cannot";
const SELF: &str = "the axiom compares a node with itself, which SHACL Core cannot";
const DATATYPE: &str = "a datatype definition constrains no node";
const DEFINED: &str = "the axiom uses a datatype that the ontology defines";
const RULE: &str = "a rule infers and constrains nothing";
const ANONYMOUS: &str = "the axiom names an anonymous individual";
const BUILTIN: &str = "the axiom uses a top or bottom property";
const ARITY: &str = "a data range over several properties has no SHACL Core counterpart";
const FACET: &str = "a facet of the data range has no SHACL Core counterpart";
const DEEP: &str = "the expression nests too deeply";
const IRI: &str = "the axiom names an IRI that Turtle cannot write";

/// Compile `axioms` into closed-world shapes. `name` answers the IRI of the `i`th shape
/// of an axiom, which it is given without its annotations. An axiom that follows one of
/// the same kind and operands is passed over.
///
/// `stop` is asked at each axiom and at intervals inside large ones, and a true answer
/// ends the compilation. `admit` is asked with the estimated bytes the compilation would
/// hold before each growth past its peak, and a false answer ends it.
pub fn compile(
    axioms: &[&Axiom],
    options: &GuardOptions,
    name: &dyn Fn(&Axiom, usize) -> Result<String, GuardError>,
    stop: &dyn Fn() -> bool,
    admit: &dyn Fn(usize) -> bool,
) -> Result<Guards, GuardError> {
    let mut c = Compiler {
        stop,
        admit,
        max_bytes: options.max_bytes,
        defined: BTreeSet::new(),
        out: String::new(),
        held: 0,
        nodes: 0,
        admitted: 0,
        unpolled: 0,
    };
    for (i, a) in axioms.iter().enumerate() {
        if i & 255 == 0 {
            c.poll()?;
        }
        if let AxiomKind::DatatypeDefinition(d, _) = &a.kind {
            c.hold(4 * size_of::<&str>())?;
            c.defined.insert(d.as_str());
        }
    }
    c.push("@prefix sh: <http://www.w3.org/ns/shacl#> .\n")?;
    let mut left: Vec<Left> = Vec::new();
    let (mut shapes, mut enforced) = (0usize, 0usize);
    for (i, a) in axioms.iter().enumerate() {
        c.poll()?;
        // an axiom read twice with other annotations is next to its copy
        if i > 0 && axioms[i - 1].kind == a.kind {
            continue;
        }
        c.nodes = 0;
        let (written, unenforced) = match c.axiom(&a.kind) {
            Ok(None) => continue,
            Ok(Some(x)) => (x.shapes, x.partial),
            Err(Halt::Skip(reason)) => (Vec::new(), Some(reason)),
            Err(Halt::Stop(e)) => return Err(e),
        };
        // a shape that holds of every node would only cost time
        let written: Vec<Shape<'_>> = written
            .into_iter()
            .filter(|s| !s.targets.is_empty() && !matches!(s.test, Test::True))
            .collect();
        let reason = unenforced.or_else(|| written.is_empty().then_some(TRIVIAL));
        if let Some(reason) = reason {
            c.hold(2 * size_of::<Left>())?;
            left.push(Left {
                axiom: i,
                reason,
                partial: !written.is_empty(),
            });
        }
        if written.is_empty() {
            continue;
        }
        enforced += 1;
        if shapes + written.len() > options.max_shapes {
            return Err(GuardError::Shapes(options.max_shapes));
        }
        shapes += written.len();
        // the message and the name are the axiom's own, whatever is said about it
        let bare = if a.annotations.is_empty() {
            None
        } else {
            c.admit(2 * crate::classify::axiom_copy_bytes(&a.kind))?;
            Some(Axiom::from(a.kind.clone()))
        };
        let a = bare.as_ref().unwrap_or(a);
        let note = note(a, options.severity);
        for (n, s) in written.iter().enumerate() {
            let iri = name(a, n)?;
            c.shape(&iri, s, &note)?;
        }
    }
    let bytes = c.out.capacity() + left.capacity() * size_of::<Left>();
    Ok(Guards {
        turtle: c.out,
        shapes,
        enforced,
        left,
        bytes,
    })
}

/// The message and the severity of a shape, as predicates and objects.
fn note(a: &Axiom, severity: GuardSeverity) -> String {
    let text = ofn::Renderer::default()
        .axiom_bounded(a, MAX_MESSAGE)
        .unwrap_or_else(|| format!("{} of many operands", a.kind.axiom_type().name()));
    let message = oxrdf::Literal::new_simple_literal(format!("The data breaks the axiom {text}"));
    match severity {
        GuardSeverity::Violation => format!("sh:message {message} ; "),
        s => format!("sh:message {message} ; sh:severity {} ; ", s.term()),
    }
}

/// Why the compilation of one axiom ended early.
enum Halt {
    /// the axiom has no closed-world reading in SHACL Core
    Skip(&'static str),
    /// the compilation ends
    Stop(GuardError),
}

impl From<GuardError> for Halt {
    fn from(e: GuardError) -> Halt {
        Halt::Stop(e)
    }
}

#[derive(Clone, Copy)]
enum Path<'a> {
    Direct(&'a str),
    Inverse(&'a str),
}

impl<'a> Path<'a> {
    /// The nodes that have a value of the path.
    fn target(self) -> Target<'a> {
        match self {
            Path::Direct(p) => Target::SubjectsOf(p),
            Path::Inverse(p) => Target::ObjectsOf(p),
        }
    }

    fn inverse(self) -> Path<'a> {
        match self {
            Path::Direct(p) => Path::Inverse(p),
            Path::Inverse(p) => Path::Direct(p),
        }
    }
}

enum Target<'a> {
    Class(&'a str),
    SubjectsOf(&'a str),
    ObjectsOf(&'a str),
    Node(&'a str),
}

enum Value<'a> {
    Iri(&'a str),
    Literal(&'a oxrdf::Literal),
}

/// A condition on a node.
enum Test<'a> {
    True,
    False,
    Class(&'a str),
    In(Vec<Value<'a>>),
    And(Vec<Test<'a>>),
    Or(Vec<Test<'a>>),
    Xone(Vec<Test<'a>>),
    Not(Box<Test<'a>>),
    Prop(Box<Prop<'a>>),
    Datatype(&'a str),
    Literal,
    /// an IRI or a blank node, which an individual is
    Resource,
    /// a predicate of SHACL that a shape takes once, and its object
    Facet(&'static str, String),
}

/// A condition on the values of a path.
struct Prop<'a> {
    path: Path<'a>,
    /// the counts are of the values that pass [`qualified`](Self::qualified), or of all
    min: Option<u32>,
    max: Option<u32>,
    qualified: Option<Test<'a>>,
    each: Option<Test<'a>>,
    has: Option<Value<'a>>,
    disjoint: Vec<&'a str>,
}

impl<'a> Prop<'a> {
    fn on(path: Path<'a>) -> Prop<'a> {
        Prop {
            path,
            min: None,
            max: None,
            qualified: None,
            each: None,
            has: None,
            disjoint: Vec::new(),
        }
    }

    /// Whether the condition is that the path has a value.
    fn is_some(&self) -> bool {
        self.min == Some(1)
            && self.max.is_none()
            && self.qualified.is_none()
            && self.each.is_none()
            && self.has.is_none()
            && self.disjoint.is_empty()
    }

    fn test(self) -> Test<'a> {
        Test::Prop(Box::new(self))
    }
}

fn and(tests: Vec<Test<'_>>) -> Test<'_> {
    if tests.iter().any(|t| matches!(t, Test::False)) {
        return Test::False;
    }
    let mut kept: Vec<_> = tests
        .into_iter()
        .filter(|t| !matches!(t, Test::True))
        .collect();
    match kept.len() {
        0 => Test::True,
        1 => kept.remove(0),
        _ => Test::And(kept),
    }
}

fn or(tests: Vec<Test<'_>>) -> Test<'_> {
    if tests.iter().any(|t| matches!(t, Test::True)) {
        return Test::True;
    }
    let mut kept: Vec<_> = tests
        .into_iter()
        .filter(|t| !matches!(t, Test::False))
        .collect();
    match kept.len() {
        0 => Test::False,
        1 => kept.remove(0),
        _ => Test::Or(kept),
    }
}

fn not(test: Test<'_>) -> Test<'_> {
    match test {
        Test::True => Test::False,
        Test::False => Test::True,
        Test::Not(t) => *t,
        t => Test::Not(Box::new(t)),
    }
}

/// Between `min` and `max` values of `path` pass `filler`.
fn count<'a>(path: Path<'a>, min: Option<u32>, max: Option<u32>, filler: Test<'a>) -> Test<'a> {
    let min = min.filter(|n| *n > 0);
    if min.is_none() && max.is_none() {
        return Test::True;
    }
    let qualified = match filler {
        Test::True => None,
        Test::False if min.is_some() => return Test::False,
        Test::False => return Test::True,
        t => Some(t),
    };
    let mut p = Prop::on(path);
    p.min = min;
    p.max = max;
    p.qualified = qualified;
    p.test()
}

/// Whether every node that passes `t` is an IRI or a blank node.
fn is_resource(t: &Test<'_>) -> bool {
    match t {
        Test::False | Test::Class(_) | Test::Resource => true,
        Test::In(vs) => vs.iter().all(|v| matches!(v, Value::Iri(_))),
        Test::And(ts) => ts.iter().any(is_resource),
        Test::Or(ts) | Test::Xone(ts) => ts.iter().all(is_resource),
        // a literal is the subject of no triple
        Test::Prop(p) => matches!(p.path, Path::Direct(_)) && (p.min.is_some() || p.has.is_some()),
        Test::True | Test::Not(_) | Test::Datatype(_) | Test::Literal | Test::Facet(..) => false,
    }
}

/// Between `min` and `max` individuals that pass `filler` are values of the object property
/// of `path`. A literal is no individual, so it is not counted, even where it would pass
/// `filler`, as it passes the complement of a class. The values of an inverse path are
/// subjects, which no literal is.
fn individuals<'a>(
    path: Path<'a>,
    min: Option<u32>,
    max: Option<u32>,
    filler: Test<'a>,
) -> Test<'a> {
    let filler = match path {
        Path::Direct(_) if !is_resource(&filler) => and(vec![Test::Resource, filler]),
        _ => filler,
    };
    count(path, min, max, filler)
}

/// Between `min` and `max` literals that pass `filler`, a condition of a data range, are
/// values of the data property of `path`.
fn literals<'a>(path: Path<'a>, min: Option<u32>, max: Option<u32>, filler: Test<'a>) -> Test<'a> {
    let filler = match filler {
        Test::True => Test::Literal,
        t => t,
    };
    count(path, min, max, filler)
}

/// Every value of `path` passes `filler`.
fn all<'a>(path: Path<'a>, filler: Test<'a>) -> Test<'a> {
    match filler {
        Test::True => Test::True,
        Test::False => count(path, None, Some(0), Test::True),
        t => {
            let mut p = Prop::on(path);
            p.each = Some(t);
            p.test()
        }
    }
}

fn has<'a>(path: Path<'a>, value: Value<'a>) -> Test<'a> {
    let mut p = Prop::on(path);
    p.has = Some(value);
    p.test()
}

struct Shape<'a> {
    targets: Vec<Target<'a>>,
    test: Test<'a>,
}

/// Nodes among which every node an expression describes is, with the rest of the
/// expression when the target alone selects too many.
struct Site<'a> {
    target: Target<'a>,
    rest: Option<Test<'a>>,
}

struct Compiled<'a> {
    shapes: Vec<Shape<'a>>,
    partial: Option<&'static str>,
}

/// The datatypes of the XML Schema hierarchy, each with the one it derives from. A
/// literal of a derived datatype has a value of its base, and `sh:datatype` compares the
/// datatype's IRI alone.
const DERIVED: &[(&str, &str)] = &[
    ("integer", "decimal"),
    ("nonPositiveInteger", "integer"),
    ("negativeInteger", "nonPositiveInteger"),
    ("long", "integer"),
    ("int", "long"),
    ("short", "int"),
    ("byte", "short"),
    ("nonNegativeInteger", "integer"),
    ("unsignedLong", "nonNegativeInteger"),
    ("unsignedInt", "unsignedLong"),
    ("unsignedShort", "unsignedInt"),
    ("unsignedByte", "unsignedShort"),
    ("positiveInteger", "nonNegativeInteger"),
    ("normalizedString", "string"),
    ("token", "normalizedString"),
    ("language", "token"),
    ("NMTOKEN", "token"),
    ("Name", "token"),
    ("NCName", "Name"),
    ("dateTimeStamp", "dateTime"),
];

const OWL_RATIONAL: &str = "http://www.w3.org/2002/07/owl#rational";

struct Compiler<'c, 'a> {
    stop: &'c dyn Fn() -> bool,
    admit: &'c dyn Fn(usize) -> bool,
    max_bytes: usize,
    /// the datatypes that a definition names
    defined: BTreeSet<&'a str>,
    out: String,
    /// bytes held beside [`out`](Self::out) for the whole compilation
    held: usize,
    /// the conditions built for the axiom at hand
    nodes: usize,
    admitted: usize,
    /// bytes written since the last poll
    unpolled: usize,
}

impl<'a> Compiler<'_, 'a> {
    fn poll(&mut self) -> Result<(), GuardError> {
        self.unpolled = 0;
        if (self.stop)() {
            return Err(GuardError::Stopped);
        }
        Ok(())
    }

    /// Ask for `growth` more bytes than the compilation holds.
    fn admit(&mut self, growth: usize) -> Result<(), GuardError> {
        let want = self
            .out
            .capacity()
            .saturating_add(self.held)
            .saturating_add(self.nodes.saturating_mul(2 * size_of::<Prop<'_>>()))
            .saturating_add(growth);
        if want > self.admitted {
            if !(self.admit)(want) {
                return Err(GuardError::Memory);
            }
            self.admitted = want;
        }
        Ok(())
    }

    fn hold(&mut self, bytes: usize) -> Result<(), GuardError> {
        self.held += bytes;
        self.admit(0)
    }

    /// Count one more condition, or a value of one, of the axiom at hand.
    fn node(&mut self) -> Result<(), GuardError> {
        self.nodes += 1;
        if self.nodes & 63 == 0 {
            self.poll()?;
        }
        self.admit(0)
    }

    fn push(&mut self, s: &str) -> Result<(), GuardError> {
        let len = self.out.len() + s.len();
        if len > self.max_bytes {
            return Err(GuardError::Bytes(self.max_bytes));
        }
        self.unpolled += s.len();
        if self.unpolled >= 4096 {
            self.poll()?;
        }
        if len > self.out.capacity() {
            // the old text stays until it is copied
            let want = len.max(2 * self.out.capacity()).max(4096);
            self.admit(want)?;
            self.out.reserve_exact(want - self.out.len());
        }
        self.out.push_str(s);
        Ok(())
    }

    // ------------------------------------------------------------- reading axioms ------

    fn iri(&self, iri: &'a str) -> Result<&'a str, Halt> {
        match oxiri::Iri::parse(iri) {
            Ok(_) => Ok(iri),
            Err(_) => Err(Halt::Skip(IRI)),
        }
    }

    fn object(&self, p: &'a ObjectPropertyExpression) -> Result<Path<'a>, Halt> {
        let iri = p.named().as_str();
        if iri == vocab::OWL_TOP_OBJECT_PROPERTY || iri == vocab::OWL_BOTTOM_OBJECT_PROPERTY {
            return Err(Halt::Skip(BUILTIN));
        }
        let iri = self.iri(iri)?;
        Ok(match p {
            ObjectPropertyExpression::Property(_) => Path::Direct(iri),
            ObjectPropertyExpression::InverseOf(_) => Path::Inverse(iri),
        })
    }

    fn data(&self, p: &'a DataProperty) -> Result<Path<'a>, Halt> {
        let iri = p.as_str();
        if iri == vocab::OWL_TOP_DATA_PROPERTY || iri == vocab::OWL_BOTTOM_DATA_PROPERTY {
            return Err(Halt::Skip(BUILTIN));
        }
        self.iri(iri).map(Path::Direct)
    }

    fn one(&self, ps: &'a [DataProperty]) -> Result<Path<'a>, Halt> {
        match ps {
            [p] => self.data(p),
            _ => Err(Halt::Skip(ARITY)),
        }
    }

    fn individual(&self, i: &'a Individual) -> Result<&'a str, Halt> {
        match i {
            Individual::Named(i) => self.iri(i.as_str()),
            Individual::Anonymous(_) => Err(Halt::Skip(ANONYMOUS)),
        }
    }

    fn literal(&self, l: &'a Literal) -> Result<Value<'a>, Halt> {
        // a language-tagged string has no datatype to write
        if l.0.language().is_none() && oxiri::Iri::parse(l.0.datatype().as_str()).is_err() {
            return Err(Halt::Skip(IRI));
        }
        Ok(Value::Literal(&l.0))
    }

    fn filler(
        &mut self,
        c: &'a Option<Box<ClassExpression>>,
        depth: usize,
    ) -> Result<Test<'a>, Halt> {
        match c {
            None => Ok(Test::True),
            Some(c) => self.class(c, depth + 1),
        }
    }

    fn data_filler(&mut self, r: &'a Option<DataRange>, depth: usize) -> Result<Test<'a>, Halt> {
        match r {
            None => Ok(Test::True),
            Some(r) => self.range(r, depth + 1),
        }
    }

    fn classes(
        &mut self,
        cs: impl IntoIterator<Item = &'a ClassExpression>,
        depth: usize,
    ) -> Result<Vec<Test<'a>>, Halt> {
        cs.into_iter().map(|c| self.class(c, depth + 1)).collect()
    }

    /// The condition that a node is an instance of `c`.
    fn class(&mut self, c: &'a ClassExpression, depth: usize) -> Result<Test<'a>, Halt> {
        use ClassExpression as C;
        if depth > MAX_DEPTH {
            return Err(Halt::Skip(DEEP));
        }
        self.node()?;
        Ok(match c {
            C::Class(c) => match c.as_str() {
                vocab::OWL_THING => Test::True,
                vocab::OWL_NOTHING => Test::False,
                iri => Test::Class(self.iri(iri)?),
            },
            C::ObjectIntersectionOf(cs) => and(self.classes(cs, depth)?),
            C::ObjectUnionOf(cs) => or(self.classes(cs, depth)?),
            C::ObjectComplementOf(c) => not(self.class(c, depth + 1)?),
            C::ObjectOneOf(is) => {
                let mut values = Vec::new();
                for i in is {
                    self.node()?;
                    values.push(Value::Iri(self.individual(i)?));
                }
                Test::In(values)
            }
            C::ObjectSomeValuesFrom(p, c) => {
                let p = self.object(p)?;
                individuals(p, Some(1), None, self.class(c, depth + 1)?)
            }
            C::ObjectAllValuesFrom(p, c) => {
                let p = self.object(p)?;
                all(p, self.class(c, depth + 1)?)
            }
            C::ObjectHasValue(p, i) => has(self.object(p)?, Value::Iri(self.individual(i)?)),
            C::ObjectHasSelf(_) => return Err(Halt::Skip(SELF)),
            C::ObjectMinCardinality(n, p, c) => {
                let p = self.object(p)?;
                individuals(p, Some(*n), None, self.filler(c, depth)?)
            }
            C::ObjectMaxCardinality(n, p, c) => {
                let p = self.object(p)?;
                individuals(p, None, Some(*n), self.filler(c, depth)?)
            }
            C::ObjectExactCardinality(n, p, c) => {
                let p = self.object(p)?;
                individuals(p, Some(*n), Some(*n), self.filler(c, depth)?)
            }
            C::DataSomeValuesFrom(ps, r) => {
                let p = self.one(ps)?;
                literals(p, Some(1), None, self.range(r, depth + 1)?)
            }
            C::DataAllValuesFrom(ps, r) => {
                let p = self.one(ps)?;
                all(p, self.range(r, depth + 1)?)
            }
            C::DataHasValue(p, l) => has(self.data(p)?, self.literal(l)?),
            C::DataMinCardinality(n, p, r) => {
                let p = self.data(p)?;
                literals(p, Some(*n), None, self.data_filler(r, depth)?)
            }
            C::DataMaxCardinality(n, p, r) => {
                let p = self.data(p)?;
                literals(p, None, Some(*n), self.data_filler(r, depth)?)
            }
            C::DataExactCardinality(n, p, r) => {
                let p = self.data(p)?;
                literals(p, Some(*n), Some(*n), self.data_filler(r, depth)?)
            }
        })
    }

    /// The condition that a node is a literal of `r`.
    fn range(&mut self, r: &'a DataRange, depth: usize) -> Result<Test<'a>, Halt> {
        if depth > MAX_DEPTH {
            return Err(Halt::Skip(DEEP));
        }
        self.node()?;
        Ok(match r {
            DataRange::Datatype(d) => self.datatype(d)?,
            DataRange::IntersectionOf(rs) => {
                let rs: Result<Vec<_>, _> = rs.iter().map(|r| self.range(r, depth + 1)).collect();
                and(rs?)
            }
            DataRange::UnionOf(rs) => {
                let rs: Result<Vec<_>, _> = rs.iter().map(|r| self.range(r, depth + 1)).collect();
                or(rs?)
            }
            DataRange::ComplementOf(r) => and(vec![Test::Literal, not(self.range(r, depth + 1)?)]),
            DataRange::OneOf(ls) => {
                let mut values = Vec::new();
                for l in ls {
                    self.node()?;
                    values.push(self.literal(l)?);
                }
                Test::In(values)
            }
            DataRange::DatatypeRestriction(d, facets) => {
                let mut tests = vec![self.datatype(d)?];
                for f in facets {
                    self.node()?;
                    self.facet(f, &mut tests)?;
                }
                and(tests)
            }
        })
    }

    fn datatype(&mut self, d: &'a Datatype) -> Result<Test<'a>, Halt> {
        let iri = self.iri(d.as_str())?;
        if self.defined.contains(iri) {
            return Err(Halt::Skip(DEFINED));
        }
        if iri == vocab::RDFS_LITERAL {
            return Ok(Test::Literal);
        }
        if iri == vocab::RDF_PLAIN_LITERAL {
            return Ok(Test::Or(vec![
                Test::Datatype(vocab::XSD_STRING),
                Test::Datatype(vocab::RDF_LANG_STRING),
            ]));
        }
        let mut tests = vec![Test::Datatype(iri)];
        let local = match iri.strip_prefix(vocab::OWL) {
            // every decimal is a rational number and a real one
            Some(number @ ("real" | "rational")) => {
                if number == "real" {
                    tests.push(Test::Datatype(OWL_RATIONAL));
                }
                tests.push(Test::Datatype(vocab::XSD_DECIMAL));
                Some("decimal")
            }
            _ => iri.strip_prefix(vocab::XSD),
        };
        let mut found: Vec<&str> = local.into_iter().collect();
        let mut at = 0;
        while at < found.len() {
            let base = found[at];
            found.extend(DERIVED.iter().filter(|(_, b)| *b == base).map(|(d, _)| *d));
            at += 1;
        }
        for d in found.iter().skip(1) {
            self.node()?;
            tests.push(Test::Facet("sh:datatype", format!("<{}{d}>", vocab::XSD)));
        }
        Ok(or(tests))
    }

    fn facet(&self, f: &'a FacetRestriction, out: &mut Vec<Test<'a>>) -> Result<(), Halt> {
        let Some(facet) = f.facet.as_str().strip_prefix(vocab::XSD) else {
            return Err(Halt::Skip(FACET));
        };
        self.literal(&f.value)?;
        let value = &f.value.0;
        let bound = |p: &'static str| Test::Facet(p, value.to_string());
        let length = || match value.value().parse::<u64>() {
            Ok(n) => Ok(n.to_string()),
            Err(_) => Err(Halt::Skip(FACET)),
        };
        match facet {
            "minInclusive" => out.push(bound("sh:minInclusive")),
            "maxInclusive" => out.push(bound("sh:maxInclusive")),
            "minExclusive" => out.push(bound("sh:minExclusive")),
            "maxExclusive" => out.push(bound("sh:maxExclusive")),
            "minLength" => out.push(Test::Facet("sh:minLength", length()?)),
            "maxLength" => out.push(Test::Facet("sh:maxLength", length()?)),
            "length" => {
                out.push(Test::Facet("sh:minLength", length()?));
                out.push(Test::Facet("sh:maxLength", length()?));
            }
            // a pattern of XML Schema matches the whole text, and `^` and `$` are
            // characters in it
            "pattern" if !value.value().contains(['^', '$']) => {
                let p = oxrdf::Literal::new_simple_literal(format!("^({})$", value.value()));
                out.push(Test::Facet("sh:pattern", p.to_string()));
            }
            _ => return Err(Halt::Skip(FACET)),
        }
        Ok(())
    }

    /// The targets that select every instance of `c`.
    fn sites(&mut self, c: &'a ClassExpression, depth: usize) -> Result<Vec<Site<'a>>, Halt> {
        use ClassExpression as C;
        if depth > MAX_DEPTH {
            return Err(Halt::Skip(DEEP));
        }
        self.node()?;
        let whole = |target| Site { target, rest: None };
        match c {
            C::Class(c) => match c.as_str() {
                vocab::OWL_THING => Err(Halt::Skip(UNTARGETED)),
                vocab::OWL_NOTHING => Ok(Vec::new()),
                iri => Ok(vec![whole(Target::Class(self.iri(iri)?))]),
            },
            C::ObjectOneOf(is) => {
                let mut out = Vec::new();
                for i in is {
                    self.node()?;
                    out.push(whole(Target::Node(self.individual(i)?)));
                }
                Ok(out)
            }
            C::ObjectUnionOf(cs) => {
                let mut out = Vec::new();
                for c in cs {
                    out.extend(self.sites(c, depth + 1)?);
                }
                Ok(out)
            }
            C::ObjectIntersectionOf(cs) => {
                let named = |c: &ClassExpression| {
                    c.as_class().is_some_and(|c| c.as_str() != vocab::OWL_THING)
                };
                // a named class selects fewest nodes, so it is tried first
                let order = cs
                    .iter()
                    .filter(|c| named(c))
                    .chain(cs.iter().filter(|c| !named(c)));
                for by in order {
                    let found = match self.sites(by, depth + 1) {
                        Ok(found) => found,
                        Err(Halt::Skip(_)) => continue,
                        Err(e) => return Err(e),
                    };
                    let mut out = Vec::new();
                    for s in found {
                        let mut rest =
                            self.classes(cs.iter().filter(|c| !std::ptr::eq(*c, by)), depth)?;
                        rest.extend(s.rest);
                        out.push(Site {
                            target: s.target,
                            rest: Some(and(rest)).filter(|t| !matches!(t, Test::True)),
                        });
                    }
                    return Ok(out);
                }
                Err(Halt::Skip(UNTARGETED))
            }
            C::ObjectAllValuesFrom(..)
            | C::ObjectMaxCardinality(..)
            | C::ObjectComplementOf(_)
            | C::DataAllValuesFrom(..)
            | C::DataMaxCardinality(..) => Err(Halt::Skip(UNTARGETED)),
            // what is left needs a value of its property
            _ => match self.class(c, depth + 1)? {
                Test::False => Ok(Vec::new()),
                Test::Prop(p) if p.has.is_some() || p.min.is_some() => Ok(vec![Site {
                    target: p.path.target(),
                    rest: (!p.is_some()).then_some(Test::Prop(p)),
                }]),
                _ => Err(Halt::Skip(UNTARGETED)),
            },
        }
    }

    /// The condition of `c` as the right side of an axiom, and why a conjunct is missing
    /// from it. With `inferred`, a named class is a superclass to infer.
    fn consequent(
        &mut self,
        c: &'a ClassExpression,
        inferred: bool,
    ) -> Result<(Test<'a>, Option<&'static str>), Halt> {
        let conjuncts: Vec<&'a ClassExpression> = match c {
            ClassExpression::ObjectIntersectionOf(cs) => cs.iter().collect(),
            c => vec![c],
        };
        let mut tests = Vec::new();
        let mut partial = None;
        for c in conjuncts {
            let superclass = c.as_class().is_some_and(|c| {
                c.as_str() != vocab::OWL_NOTHING && c.as_str() != vocab::OWL_THING
            });
            if inferred && superclass {
                partial = partial.or(Some(HIERARCHY));
                continue;
            }
            match self.class(c, 1) {
                Ok(t) => tests.push(t),
                Err(Halt::Skip(reason)) => partial = Some(reason),
                Err(e) => return Err(e),
            }
        }
        match (and(tests), partial) {
            (Test::True, Some(reason)) => Err(Halt::Skip(reason)),
            found => Ok(found),
        }
    }

    /// The shapes that every node of `sites` passes the condition of `c`.
    fn imply(
        &mut self,
        sites: Vec<Site<'a>>,
        c: &'a ClassExpression,
        inferred: bool,
    ) -> Result<Compiled<'a>, Halt> {
        let (test, partial) = self.consequent(c, inferred)?;
        let mut whole = Shape {
            targets: Vec::new(),
            test,
        };
        let mut shapes = Vec::new();
        for s in sites {
            match s.rest {
                None => whole.targets.push(s.target),
                Some(rest) => {
                    let (test, _) = self.consequent(c, inferred)?;
                    shapes.push(Shape {
                        targets: vec![s.target],
                        test: or(vec![not(rest), test]),
                    });
                }
            }
        }
        shapes.insert(0, whole);
        Ok(Compiled { shapes, partial })
    }

    fn disjoint(&mut self, ops: &'a [ClassExpression]) -> Result<Compiled<'a>, Halt> {
        let mut shapes = Vec::new();
        let mut partial = None;
        // an operand that is repeated is disjoint with itself, so it has no instances
        for (i, w) in ops.windows(2).enumerate() {
            if w[0] != w[1] || (i > 0 && ops[i - 1] == w[0]) {
                continue;
            }
            match self.sites(&w[0], 1) {
                Ok(sites) => shapes.extend(sites.into_iter().map(|s| Shape {
                    targets: vec![s.target],
                    test: s.rest.map_or(Test::False, not),
                })),
                Err(Halt::Skip(reason)) => partial = Some(reason),
                Err(e) => return Err(e),
            }
        }
        let mut tests = Vec::new();
        let mut kept: Vec<&'a ClassExpression> = Vec::new();
        for (i, c) in ops.iter().enumerate() {
            if i > 0 && ops[i - 1] == *c {
                continue;
            }
            match self.class(c, 1) {
                Ok(Test::False) => {}
                Ok(t) => {
                    tests.push(t);
                    kept.push(c);
                }
                Err(Halt::Skip(reason)) => partial = Some(reason),
                Err(e) => return Err(e),
            }
        }
        if kept.len() > 1 {
            let (mut targets, mut exact, mut untargeted) = (Vec::new(), true, 0);
            for c in &kept {
                match self.sites(c, 1) {
                    Ok(sites) => {
                        for s in sites {
                            exact &= s.rest.is_none();
                            targets.push(s.target);
                        }
                    }
                    Err(Halt::Skip(_)) => untargeted += 1,
                    Err(e) => return Err(e),
                }
            }
            // two operands without a target could share a node that no shape looks at
            if untargeted > 1 {
                partial = partial.or(Some(UNTARGETED));
            }
            // a target that selects only instances of the operands passes exactly one of
            // them, which stays linear in their number
            let one = Test::Xone(tests);
            let test = if exact {
                one
            } else {
                let any = self.classes(kept.iter().copied(), 0)?;
                or(vec![one, not(or(any))])
            };
            shapes.push(Shape { targets, test });
        }
        match partial {
            Some(reason) if shapes.iter().all(|s| s.targets.is_empty()) => Err(Halt::Skip(reason)),
            partial => Ok(Compiled { shapes, partial }),
        }
    }

    /// No node has one value under two of `paths`.
    fn disjoint_paths(&mut self, paths: &[Path<'a>]) -> Result<Compiled<'a>, Halt> {
        let mut shapes = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            // `sh:disjoint` takes a property, so a pair with one inverse is read from the
            // end where the other is a property, and a pair of inverses as its properties
            let (Path::Direct(a) | Path::Inverse(a)) = *p;
            let direct = matches!(p, Path::Direct(_));
            let (mut same, mut across) = (Vec::new(), Vec::new());
            for q in &paths[i + 1..] {
                self.node()?;
                let (Path::Direct(b) | Path::Inverse(b)) = *q;
                if direct == matches!(q, Path::Direct(_)) {
                    same.push(b);
                } else {
                    across.push(b);
                }
            }
            for (path, disjoint) in [(Path::Direct(a), same), (Path::Inverse(a), across)] {
                if disjoint.is_empty() {
                    continue;
                }
                let mut prop = Prop::on(path);
                prop.disjoint = disjoint;
                shapes.push(Shape {
                    targets: vec![path.target()],
                    test: prop.test(),
                });
            }
        }
        Ok(Compiled {
            shapes,
            partial: None,
        })
    }

    /// The shapes of an axiom, or `None` for one that states no constraint.
    fn axiom(&mut self, kind: &'a AxiomKind) -> Result<Option<Compiled<'a>>, Halt> {
        use AxiomKind as A;
        let on = |p: Path<'a>| Site {
            target: p.target(),
            rest: None,
        };
        let once = |p: Path<'a>, test: Test<'a>| Compiled {
            shapes: vec![Shape {
                targets: vec![p.target()],
                test,
            }],
            partial: None,
        };
        Ok(Some(match kind {
            A::SubClassOf(sub, sup) => {
                let sites = self.sites(sub, 0)?;
                self.imply(sites, sup, sub.as_class().is_some())?
            }
            A::EquivalentClasses(cs) => self.equivalent(cs)?,
            A::DisjointClasses(cs) => self.disjoint(cs.as_slice())?,
            A::DisjointUnion(c, cs) => {
                let class = self.iri(c.as_str())?;
                let mut out = match self.disjoint(cs.as_slice()) {
                    Ok(out) => out,
                    Err(Halt::Skip(reason)) => Compiled {
                        shapes: Vec::new(),
                        partial: Some(reason),
                    },
                    Err(e) => return Err(e),
                };
                match self.classes(cs.iter(), 0) {
                    Ok(tests) => out.shapes.push(Shape {
                        targets: vec![Target::Class(class)],
                        test: or(tests),
                    }),
                    Err(Halt::Skip(reason)) => out.partial = Some(reason),
                    Err(e) => return Err(e),
                }
                if cs.iter().any(|c| c.as_class().is_none()) {
                    out.partial = out.partial.or(Some(CONVERSE));
                }
                out
            }
            A::ObjectPropertyDomain(p, c) => {
                let site = on(self.object(p)?);
                self.imply(vec![site], c, false)?
            }
            A::ObjectPropertyRange(p, c) => {
                let site = on(self.object(p)?.inverse());
                self.imply(vec![site], c, false)?
            }
            A::DataPropertyDomain(p, c) => {
                let site = on(self.data(p)?);
                self.imply(vec![site], c, false)?
            }
            A::DataPropertyRange(p, r) => {
                let path = self.data(p)?;
                Compiled {
                    shapes: vec![Shape {
                        targets: vec![path.inverse().target()],
                        test: self.range(r, 1)?,
                    }],
                    partial: None,
                }
            }
            A::FunctionalObjectProperty(p) => {
                let p = self.object(p)?;
                once(p, individuals(p, None, Some(1), Test::True))
            }
            A::InverseFunctionalObjectProperty(p) => {
                let p = self.object(p)?.inverse();
                once(p, individuals(p, None, Some(1), Test::True))
            }
            A::FunctionalDataProperty(p) => {
                let p = self.data(p)?;
                once(p, literals(p, None, Some(1), Test::True))
            }
            A::DisjointObjectProperties(ps) => {
                let ps: Result<Vec<_>, _> = ps.iter().map(|p| self.object(p)).collect();
                self.disjoint_paths(&ps?)?
            }
            A::DisjointDataProperties(ps) => {
                let ps: Result<Vec<_>, _> = ps.iter().map(|p| self.data(p)).collect();
                self.disjoint_paths(&ps?)?
            }
            A::AsymmetricObjectProperty(p) => {
                let p = self.object(p)?;
                self.disjoint_paths(&[p, p.inverse()])?
            }
            A::IrreflexiveObjectProperty(_) => return Err(Halt::Skip(SELF)),
            A::SubObjectPropertyOf(..)
            | A::EquivalentObjectProperties(_)
            | A::InverseObjectProperties(..)
            | A::ReflexiveObjectProperty(_)
            | A::SymmetricObjectProperty(_)
            | A::TransitiveObjectProperty(_)
            | A::SubDataPropertyOf(..)
            | A::EquivalentDataProperties(_) => return Err(Halt::Skip(INFERS)),
            A::DatatypeDefinition(..) => return Err(Halt::Skip(DATATYPE)),
            A::HasKey(..) => return Err(Halt::Skip(KEY)),
            A::DlSafeRule(_) => return Err(Halt::Skip(RULE)),
            A::Declaration(_)
            | A::SameIndividual(_)
            | A::DifferentIndividuals(_)
            | A::ClassAssertion(..)
            | A::ObjectPropertyAssertion(..)
            | A::NegativeObjectPropertyAssertion(..)
            | A::DataPropertyAssertion(..)
            | A::NegativeDataPropertyAssertion(..)
            | A::AnnotationAssertion(..)
            | A::SubAnnotationPropertyOf(..)
            | A::AnnotationPropertyDomain(..)
            | A::AnnotationPropertyRange(..) => return Ok(None),
        }))
    }

    /// Each named class implies each expression it is equivalent to. The converse
    /// classifies nodes, which is a reasoner's work.
    fn equivalent(&mut self, cs: &'a BTreeSet<ClassExpression>) -> Result<Compiled<'a>, Halt> {
        let named = |c: &'a ClassExpression| {
            c.as_class()
                .map(Class::as_str)
                .filter(|c| *c != vocab::OWL_THING && *c != vocab::OWL_NOTHING)
        };
        let mut names = Vec::new();
        for c in cs.iter().filter_map(named) {
            self.node()?;
            names.push(self.iri(c)?);
        }
        if names.is_empty() {
            return Err(Halt::Skip(UNTARGETED));
        }
        let mut tests = Vec::new();
        let mut partial = HIERARCHY;
        for c in cs.iter().filter(|c| named(c).is_none()) {
            match self.consequent(c, true) {
                Ok((t, left)) => {
                    tests.push(t);
                    partial = left.unwrap_or(CONVERSE);
                }
                Err(Halt::Skip(reason)) => partial = reason,
                Err(e) => return Err(e),
            }
        }
        match and(tests) {
            Test::True => Err(Halt::Skip(partial)),
            test => Ok(Compiled {
                shapes: vec![Shape {
                    targets: names.into_iter().map(Target::Class).collect(),
                    test,
                }],
                partial: Some(partial),
            }),
        }
    }

    // -------------------------------------------------------------- writing Turtle ------

    fn pointed(&mut self, before: &str, iri: &str, after: &str) -> Result<(), GuardError> {
        self.push(before)?;
        self.push("<")?;
        self.push(iri)?;
        self.push(">")?;
        self.push(after)
    }

    fn shape(&mut self, iri: &str, s: &Shape<'_>, note: &str) -> Result<(), GuardError> {
        self.pointed("\n", iri, " a sh:NodeShape ;\n")?;
        for t in &s.targets {
            let (predicate, iri) = match t {
                Target::Class(c) => ("  sh:targetClass ", c),
                Target::SubjectsOf(p) => ("  sh:targetSubjectsOf ", p),
                Target::ObjectsOf(p) => ("  sh:targetObjectsOf ", p),
                Target::Node(i) => ("  sh:targetNode ", i),
            };
            self.pointed(predicate, iri, " ;\n")?;
        }
        self.push("  ")?;
        self.push(note)?;
        self.push("\n  ")?;
        self.test(&s.test, Some(note), &mut Vec::new())?;
        self.push(".\n")
    }

    /// `predicate object ;`, inside a shape of its own when the shape at hand already has
    /// a value of a predicate that takes one.
    fn single(
        &mut self,
        predicate: &'static str,
        used: &mut Vec<&'static str>,
        object: impl FnOnce(&mut Self) -> Result<(), GuardError>,
    ) -> Result<(), GuardError> {
        let again = used.contains(&predicate);
        if again {
            self.push("sh:node [ ")?;
        } else {
            used.push(predicate);
        }
        self.push(predicate)?;
        self.push(" ")?;
        object(self)?;
        self.push(if again { " ; ] ; " } else { " ; " })
    }

    fn value(&mut self, v: &Value<'_>) -> Result<(), GuardError> {
        match v {
            Value::Iri(i) => self.pointed("", i, ""),
            Value::Literal(l) => {
                // the text and its escapes, before the copy is made
                self.admit(l.value().len().saturating_mul(2) + l.datatype().as_str().len() + 64)?;
                self.push(&l.to_string())
            }
        }
    }

    fn values(&mut self, vs: &[Value<'_>]) -> Result<(), GuardError> {
        self.push("(")?;
        for v in vs {
            self.push(" ")?;
            self.value(v)?;
        }
        self.push(" )")
    }

    fn list(&mut self, predicate: &str, tests: &[Test<'_>]) -> Result<(), GuardError> {
        self.push(predicate)?;
        self.push(" (")?;
        for t in tests {
            self.push(" ")?;
            self.nested(t)?;
        }
        self.push(" ) ; ")
    }

    fn nested(&mut self, t: &Test<'_>) -> Result<(), GuardError> {
        self.push("[ ")?;
        self.test(t, None, &mut Vec::new())?;
        self.push("]")
    }

    /// The constraints of `t` on the shape being written. A validator reports a nested
    /// property shape on its own, so those of the outermost shape carry `note` too.
    fn test(
        &mut self,
        t: &Test<'_>,
        note: Option<&str>,
        used: &mut Vec<&'static str>,
    ) -> Result<(), GuardError> {
        match t {
            Test::True => Ok(()),
            Test::False => self.single("sh:in", used, |c| c.push("()")),
            Test::Class(c) => self.pointed("sh:class ", c, " ; "),
            Test::In(vs) => self.single("sh:in", used, |c| c.values(vs)),
            Test::And(ts) => {
                for t in ts {
                    self.test(t, note, used)?;
                }
                Ok(())
            }
            Test::Or(ts) => self.list("sh:or", ts),
            Test::Xone(ts) => self.list("sh:xone", ts),
            Test::Not(t) => {
                self.push("sh:not ")?;
                self.nested(t)?;
                self.push(" ; ")
            }
            Test::Datatype(d) => self.single("sh:datatype", used, |c| c.pointed("", d, "")),
            Test::Literal => self.single("sh:nodeKind", used, |c| c.push("sh:Literal")),
            Test::Resource => self.single("sh:nodeKind", used, |c| c.push("sh:BlankNodeOrIRI")),
            Test::Facet(p, v) => self.single(p, used, |c| c.push(v)),
            Test::Prop(p) => self.property(p, note),
        }
    }

    fn property(&mut self, p: &Prop<'_>, note: Option<&str>) -> Result<(), GuardError> {
        self.push("sh:property [ sh:path ")?;
        match p.path {
            Path::Direct(i) => self.pointed("", i, " ; ")?,
            Path::Inverse(i) => self.pointed("[ sh:inversePath ", i, " ] ; ")?,
        }
        if let Some(note) = note {
            self.push(note)?;
        }
        let (min, max) = match &p.qualified {
            None => ("sh:minCount", "sh:maxCount"),
            Some(q) => {
                self.push("sh:qualifiedValueShape ")?;
                self.nested(q)?;
                self.push(" ; ")?;
                ("sh:qualifiedMinCount", "sh:qualifiedMaxCount")
            }
        };
        for (predicate, n) in [(min, p.min), (max, p.max)] {
            if let Some(n) = n {
                self.push(&format!("{predicate} {n} ; "))?;
            }
        }
        if let Some(v) = &p.has {
            self.push("sh:hasValue ")?;
            self.value(v)?;
            self.push(" ; ")?;
        }
        for d in &p.disjoint {
            self.pointed("sh:disjoint ", d, " ; ")?;
        }
        if let Some(t) = &p.each {
            // a property nested here is reported on its own as well
            self.test(t, note, &mut Vec::new())?;
        }
        self.push("] ; ")
    }
}

#[cfg(test)]
mod tests;

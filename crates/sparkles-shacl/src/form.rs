//! The fields of an editing form generated from shapes (spec U02 §2.2, §4.1, §4.2): the
//! property shapes that apply to a focus node, merged by path, with the constraints a
//! browser can check, the non-validating characteristics that lay the form out, and the
//! widget each field gets.
//!
//! The property shapes of a node shape are those of its `sh:property` and those reached
//! through `sh:node` and `sh:and`, which apply to the same focus node. A property shape
//! reached through `sh:node` that names no `sh:group` of its own is placed in a group
//! named after the node shape it was reached through. Node-level alternatives retain separate branch constraints.
//! The union of their paths supplies the fields for one atomic edit. Two property shapes with the same path make one field that applies both, with
//! the stricter value of each count, length and range.

use crate::path::PropertyPath;
use crate::shapes::{Constraint, NodeKind, ShapeId, Shapes};
use oxrdf::{Literal, NamedNode, Term};
use rustc_hash::FxHashSet;
use sparkles_core::sparql::value::Value;
use std::cmp::Ordering;
use std::collections::BTreeSet;

mod controlled;
pub use controlled::form_layout_with;

/// The path of a field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldPath {
    /// a predicate path: the values are objects of the focus node
    Predicate(NamedNode),
    /// `sh:inversePath` of a predicate: the values are subjects with the focus as object
    Inverse(NamedNode),
    /// any other path, whose values can be changed where the path names one triple for them
    Complex(PropertyPath),
}

impl FieldPath {
    fn of(p: &PropertyPath) -> FieldPath {
        match p {
            PropertyPath::Predicate(n) => FieldPath::Predicate(n.clone()),
            PropertyPath::Inverse(x) => match x.as_ref() {
                PropertyPath::Predicate(n) => FieldPath::Inverse(n.clone()),
                _ => FieldPath::Complex(p.clone()),
            },
            p => FieldPath::Complex(p.clone()),
        }
    }

    /// The path in SPARQL syntax (`<p>`, `^<p>`, or a complex path), which is the id of
    /// its field.
    pub fn sparql(&self) -> String {
        match self {
            FieldPath::Predicate(n) => format!("<{}>", n.as_str()),
            FieldPath::Inverse(n) => format!("^<{}>", n.as_str()),
            FieldPath::Complex(p) => p.to_sparql(),
        }
    }

    /// The predicate of a predicate or inverse path.
    pub fn predicate(&self) -> Option<&NamedNode> {
        match self {
            FieldPath::Predicate(n) | FieldPath::Inverse(n) => Some(n),
            FieldPath::Complex(_) => None,
        }
    }

    /// Whether a result path names this field's path.
    pub fn matches(&self, p: &PropertyPath) -> bool {
        FieldPath::of(p) == *self
    }
}

/// The group a field is placed in.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FieldGroup {
    /// a `sh:PropertyGroup` the property shape names with `sh:group`
    Group(Term),
    /// the node shape the property shape was reached through with `sh:node`
    Shape(Term),
}

impl FieldGroup {
    pub fn node(&self) -> &Term {
        match self {
            FieldGroup::Group(t) | FieldGroup::Shape(t) => t,
        }
    }
}

/// A bound of a range constraint: the term, and its value for comparisons.
#[derive(Clone, Debug)]
pub struct Bound {
    pub term: Term,
    value: Value,
}

/// The constraints of a field, merged over its property shapes.
#[derive(Clone, Debug, Default)]
pub struct FieldConstraints {
    pub min_count: Option<u64>,
    pub max_count: Option<u64>,
    /// `sh:datatype` (the first, when shapes disagree; the server checks them all)
    pub datatype: Option<NamedNode>,
    pub node_kind: Option<NodeKind>,
    /// `sh:class`, every class
    pub classes: Vec<NamedNode>,
    /// `sh:in`: the values allowed by every shape that has one
    pub allowed: Option<Vec<Term>>,
    /// `sh:hasValue`
    pub has_value: Vec<Term>,
    pub min_inclusive: Option<Bound>,
    pub min_exclusive: Option<Bound>,
    pub max_inclusive: Option<Bound>,
    pub max_exclusive: Option<Bound>,
    pub min_length: Option<u64>,
    pub max_length: Option<u64>,
    /// `sh:pattern` with `sh:flags`, every pattern
    pub patterns: Vec<(String, Option<String>)>,
    /// `sh:languageIn`: the tags every shape that has one allows
    pub language_in: Option<Vec<String>>,
    pub unique_lang: bool,
    /// `sh:node` on the values
    pub node: Vec<Term>,
    /// the components only the server checks (`sh:sparql`, `sh:qualifiedValueShape`, …)
    pub server: BTreeSet<String>,
    /// SHACL 1.2 list constraints: each value is an `rdf:List`
    pub list: Option<ListConstraints>,
    /// `sh:or` or `sh:xone` over value shapes: each value takes one of the options
    pub alternatives: Option<Alternatives>,
}

/// The SHACL 1.2 list constraints of a field (`sh:memberShape`, `sh:minListLength`,
/// `sh:maxListLength`, `sh:uniqueMembers`), whose values are `rdf:List`s.
#[derive(Clone, Debug, Default)]
pub struct ListConstraints {
    /// the member shapes' nodes
    pub member_shapes: Vec<Term>,
    /// the value constraints of the member shapes, which a browser checks on each member
    pub member: Box<FieldConstraints>,
    pub min_length: Option<u64>,
    pub max_length: Option<u64>,
    pub unique: bool,
}

/// Whether one option (`sh:or`) or exactly one (`sh:xone`) must hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlternativeKind {
    Or,
    Xone,
}

impl AlternativeKind {
    pub fn name(self) -> &'static str {
        match self {
            AlternativeKind::Or => "or",
            AlternativeKind::Xone => "xone",
        }
    }
}

/// The options of a field's `sh:or` or `sh:xone` whose members constrain values only,
/// with no path and no property shapes of their own.
#[derive(Clone, Debug)]
pub struct Alternatives {
    pub kind: AlternativeKind,
    pub options: Vec<Alternative>,
}

/// One option of [`Alternatives`].
#[derive(Clone, Debug)]
pub struct Alternative {
    /// the member shape's node
    pub shape: Term,
    /// its `sh:name`s
    pub names: Vec<Literal>,
    pub constraints: FieldConstraints,
}

/// One field: the property shapes of one path.
#[derive(Clone, Debug)]
pub struct FormField {
    pub path: FieldPath,
    /// the property shapes, in the order they were reached
    pub sources: Vec<ShapeId>,
    pub names: Vec<Literal>,
    pub descriptions: Vec<Literal>,
    pub group: Option<FieldGroup>,
    pub order: Option<f64>,
    pub read_only: bool,
    pub editor: Option<NamedNode>,
    pub viewer: Option<NamedNode>,
    pub single_line: Option<bool>,
    pub default_value: Option<Term>,
    pub constraints: FieldConstraints,
}

impl FormField {
    /// The field's id: its path in SPARQL syntax.
    pub fn id(&self) -> String {
        self.path.sparql()
    }

    /// The widget the constraints choose (§2.3), before a `dash:editor` overrides it.
    pub fn widget(&self) -> &'static str {
        if self.constraints.list.is_some() {
            return "list";
        }
        widget_of(&self.constraints, self.single_line)
    }
}

/// The widget value constraints choose (§2.3): that of a field, of a list member or of
/// one option of an alternative.
pub fn widget_of(c: &FieldConstraints, single_line: Option<bool>) -> &'static str {
    if let Some(values) = &c.allowed {
        return if values.len() <= 6 { "radio" } else { "select" };
    }
    let dt = c.datatype.as_ref().map(|d| d.as_str());
    let xsd = |local: &str| dt == Some(&*format!("{XSD}{local}"));
    if xsd("boolean") {
        return if c.min_count.unwrap_or(0) >= 1 {
            "checkbox"
        } else {
            "boolean-select"
        };
    }
    if xsd("date") {
        return "date";
    }
    if xsd("dateTime") || xsd("dateTimeStamp") {
        return "datetime";
    }
    if dt.is_some_and(is_numeric) {
        return "number";
    }
    if dt == Some(RDF_LANG_STRING) || c.language_in.is_some() {
        return "text-lang";
    }
    let string = dt.is_none_or(|d| d == format!("{XSD}string"));
    if string
        && (single_line == Some(false) || c.max_length.is_some_and(|m| m > 200))
        && (dt.is_some() || c.node_kind == Some(NodeKind::Literal))
    {
        return "textarea";
    }
    if dt.is_some() {
        return "text";
    }
    if !c.classes.is_empty() || matches!(c.node_kind, Some(NodeKind::Iri)) {
        return "entity";
    }
    if !c.node.is_empty() && matches!(c.node_kind, Some(NodeKind::BlankNode)) {
        return "nested";
    }
    // string constraints on values of no stated kind: plain text, a simple literal
    let texty = !c.patterns.is_empty() || c.min_length.is_some() || c.max_length.is_some();
    if matches!(c.node_kind, Some(NodeKind::Literal)) || (c.node_kind.is_none() && texty) {
        return "text";
    }
    "term"
}

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
const RDF_LANG_STRING: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString";

/// Whether a datatype IRI is a numeric XSD type.
pub fn is_numeric(dt: &str) -> bool {
    matches!(
        dt.strip_prefix(XSD),
        Some(
            "integer"
                | "decimal"
                | "float"
                | "double"
                | "long"
                | "int"
                | "short"
                | "byte"
                | "nonNegativeInteger"
                | "nonPositiveInteger"
                | "positiveInteger"
                | "negativeInteger"
                | "unsignedLong"
                | "unsignedInt"
                | "unsignedShort"
                | "unsignedByte"
        )
    )
}

/// An alternative has its own field constraints, even when sibling options
/// use the same predicate with different datatypes or cardinalities.
#[derive(Clone, Debug)]
pub struct NodeOption {
    pub shape: ShapeId,
    pub fields: Vec<FormField>,
}

#[derive(Clone, Debug)]
pub struct NodeChoice {
    pub kind: AlternativeKind,
    pub options: Vec<NodeOption>,
}

/// The fields of a form for the focus nodes of `node_shapes`.
#[derive(Clone, Debug, Default)]
pub struct FormLayout {
    /// the fields, in the order their property shapes were reached
    pub fields: Vec<FormField>,
    /// Fields before this offset also apply independently of any branch.
    pub common_fields: usize,
    pub choices: Vec<NodeChoice>,
    /// some node shape is `sh:closed true`
    pub closed: bool,
    /// the predicates a closed shape allows besides its property shapes'
    /// (`sh:ignoredProperties`)
    pub ignored: Vec<Term>,
}

/// Cumulative work bound for choice expansion in the infallible layout API.
pub const MAX_FORM_PREPARATION: usize = 65_536;
/// Repeated references consume one option each, including shared branches.
pub const MAX_FORM_OPTIONS: usize = 64;
/// Maximum number of field views retained across alternatives.
pub const MAX_FORM_OPTION_FIELDS: usize = 512;

/// The fields of the property shapes that apply to the focus nodes of `node_shapes`.
pub fn form_layout(shapes: &Shapes, node_shapes: &[ShapeId]) -> FormLayout {
    let mut walk = Walk {
        shapes,
        visited: FxHashSet::default(),
        out: FormLayout::default(),
        choices: Vec::new(),
    };
    for &si in node_shapes {
        walk.shape(si, None);
    }
    // This infallible API can only offer the unconditional fields if the
    // choices are too large. Request handlers use the fallible builder.
    let mut left = MAX_FORM_PREPARATION;
    if walk
        .finish(&mut || {
            anyhow::ensure!(left > 0, "form preparation allowance exceeded");
            left -= 1;
            Ok(())
        })
        .is_err()
    {
        walk.out.fields.truncate(walk.out.common_fields);
        walk.out.choices.clear();
    }
    walk.out
}

struct Walk<'s> {
    shapes: &'s Shapes,
    visited: FxHashSet<ShapeId>,
    out: FormLayout,
    choices: Vec<(AlternativeKind, &'s [ShapeId])>,
}

impl<'s> Walk<'s> {
    fn choice(&mut self, constraint: &'s Constraint) {
        let (kind, nodes) = match constraint {
            Constraint::Or(nodes) => (AlternativeKind::Or, nodes),
            Constraint::Xone(nodes) => (AlternativeKind::Xone, nodes),
            _ => return,
        };
        self.choices.push((kind, nodes));
    }

    fn finish(&mut self, check: &mut dyn FnMut() -> anyhow::Result<()>) -> anyhow::Result<()> {
        self.out.common_fields = self.out.fields.len();
        let mut options_left = MAX_FORM_OPTIONS;
        let mut fields_left = MAX_FORM_OPTION_FIELDS;
        for (kind, nodes) in self.choices.drain(..) {
            let mut options = Vec::new();
            for &shape in nodes {
                // A separate visited set per option preserves common references.
                // Do not recursively expand choices (which can refer to the parent).
                anyhow::ensure!(options_left > 0, "form alternative node allowance exceeded");
                options_left -= 1;
                let branch = Walk {
                    shapes: self.shapes,
                    visited: FxHashSet::default(),
                    out: FormLayout::default(),
                    choices: Vec::new(),
                };
                let branch = controlled::branch(branch, shape, check, &mut fields_left)?;
                if branch.out.fields.is_empty() || !branch.choices.is_empty() {
                    options.clear();
                    break;
                }
                options.push(NodeOption {
                    shape,
                    fields: branch.out.fields,
                });
            }
            if options.is_empty() {
                continue;
            }
            for option in &options {
                for field in &option.fields {
                    let mut found = false;
                    for existing in &mut self.out.fields {
                        check()?;
                        if existing.path == field.path {
                            // A branch may never weaken another field's write protection.
                            existing.read_only |= field.read_only
                                || existing.constraints.list.is_some()
                                    != field.constraints.list.is_some()
                                || existing.constraints.node != field.constraints.node;
                            found = true;
                            break;
                        }
                    }
                    if !found {
                        controlled::admit_copy(self.shapes, field, check)?;
                        self.out.fields.push(field.clone());
                    }
                }
            }
            self.out.choices.push(NodeChoice { kind, options });
        }
        Ok(())
    }

    fn shape(&mut self, si: ShapeId, via: Option<&Term>) {
        let shape = &self.shapes.shapes()[si];
        if shape.deactivated || !self.visited.insert(si) {
            return;
        }
        if shape.is_property_shape() {
            self.property(si, via);
            return;
        }
        for c in &shape.constraints {
            match c {
                Constraint::Property(ps) => {
                    if self.visited.insert(*ps) && !self.shapes.shapes()[*ps].deactivated {
                        self.property(*ps, via);
                    }
                }
                Constraint::Node(n) => {
                    let node = self.shapes.shapes()[*n].node.clone();
                    // a property shape reached through two node shapes keeps the first
                    self.shape(*n, Some(via.unwrap_or(&node)));
                }
                Constraint::Or(_) | Constraint::Xone(_) => self.choice(c),
                Constraint::And(list) => {
                    for n in list {
                        self.shape(*n, via);
                    }
                }
                Constraint::Closed { ignored, .. } => {
                    self.out.closed = true;
                    for t in ignored {
                        if !self.out.ignored.contains(t) {
                            self.out.ignored.push(t.clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn property(&mut self, ps: ShapeId, via: Option<&Term>) {
        let shape = &self.shapes.shapes()[ps];
        let Some(p) = &shape.path else { return };
        let path = FieldPath::of(p);
        let info = shape.info();
        let i = match self.out.fields.iter().position(|f| f.path == path) {
            Some(i) => i,
            None => {
                self.out.fields.push(FormField {
                    path,
                    sources: Vec::new(),
                    names: Vec::new(),
                    descriptions: Vec::new(),
                    group: None,
                    order: None,
                    read_only: false,
                    editor: None,
                    viewer: None,
                    single_line: None,
                    default_value: None,
                    constraints: FieldConstraints::default(),
                });
                self.out.fields.len() - 1
            }
        };
        let f = &mut self.out.fields[i];
        f.sources.push(ps);
        f.names.extend(info.names.iter().cloned());
        f.descriptions.extend(info.descriptions.iter().cloned());
        if f.group.is_none() {
            f.group = match (&info.group, via) {
                (Some(g), _) => Some(FieldGroup::Group(g.clone())),
                (None, Some(n)) => Some(FieldGroup::Shape(n.clone())),
                (None, None) => None,
            };
        }
        f.order = match (f.order, info.order) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        f.read_only |= info.read_only;
        f.editor = f.editor.take().or_else(|| info.editor.clone());
        f.viewer = f.viewer.take().or_else(|| info.viewer.clone());
        f.single_line = f.single_line.or(info.single_line);
        f.default_value = f
            .default_value
            .take()
            .or_else(|| info.default_value.clone());
        let shapes = self.shapes;
        merge(&mut f.constraints, shapes, &shape.constraints);
    }
}

fn merge(c: &mut FieldConstraints, shapes: &Shapes, list: &[Constraint]) {
    let min = |a: Option<u64>, b: u64| Some(a.map_or(b, |a| a.min(b)));
    let max = |a: Option<u64>, b: u64| Some(a.map_or(b, |a| a.max(b)));
    for k in list {
        match k {
            Constraint::MinCount(n) => c.min_count = max(c.min_count, *n),
            Constraint::MaxCount(n) => c.max_count = min(c.max_count, *n),
            Constraint::MinLength(n) => c.min_length = max(c.min_length, *n),
            Constraint::MaxLength(n) => c.max_length = min(c.max_length, *n),
            Constraint::Datatype(d) => {
                if c.datatype.is_none() {
                    c.datatype = Some(d.clone());
                } else if c.datatype.as_ref() != Some(d) {
                    c.server.insert(k.component().into_string());
                }
            }
            Constraint::NodeKind(n) => {
                if c.node_kind.is_none() {
                    c.node_kind = Some(*n);
                }
            }
            Constraint::Class(t) => match shapes.term(*t) {
                Term::NamedNode(n) if !c.classes.contains(n) => c.classes.push(n.clone()),
                Term::NamedNode(_) => {}
                _ => {
                    c.server.insert(k.component().into_string());
                }
            },
            Constraint::In(ts) => {
                let values: Vec<Term> = ts.iter().map(|t| shapes.term(*t).clone()).collect();
                c.allowed = Some(match c.allowed.take() {
                    None => values,
                    Some(old) => old.into_iter().filter(|v| values.contains(v)).collect(),
                });
            }
            Constraint::HasValue(t) => {
                let t = shapes.term(*t).clone();
                if !c.has_value.contains(&t) {
                    c.has_value.push(t);
                }
            }
            Constraint::MinInclusive(t, v) => {
                tighter(&mut c.min_inclusive, t, v, Ordering::Greater)
            }
            Constraint::MinExclusive(t, v) => {
                tighter(&mut c.min_exclusive, t, v, Ordering::Greater)
            }
            Constraint::MaxInclusive(t, v) => tighter(&mut c.max_inclusive, t, v, Ordering::Less),
            Constraint::MaxExclusive(t, v) => tighter(&mut c.max_exclusive, t, v, Ordering::Less),
            Constraint::Pattern(p) => {
                let pf = (p.pattern.clone(), p.flags.clone());
                if !c.patterns.contains(&pf) {
                    c.patterns.push(pf);
                }
            }
            Constraint::LanguageIn(tags) => {
                c.language_in = Some(match c.language_in.take() {
                    None => tags.clone(),
                    Some(old) => old
                        .into_iter()
                        .filter(|t| tags.iter().any(|x| x.eq_ignore_ascii_case(t)))
                        .collect(),
                });
            }
            Constraint::UniqueLang => c.unique_lang = true,
            Constraint::Node(n) => {
                let t = shapes.shapes()[*n].node.clone();
                if !c.node.contains(&t) {
                    c.node.push(t);
                }
                c.server.insert(k.component().into_string());
            }
            Constraint::MemberShape(n) => {
                let l = c.list.get_or_insert_with(Default::default);
                let t = shapes.shapes()[*n].node.clone();
                if !l.member_shapes.contains(&t) {
                    l.member_shapes.push(t);
                    // a member's own list constraints stay with the server, so a list of
                    // lists, or a member shape that names itself, ends at one level
                    for mc in &shapes.shapes()[*n].constraints {
                        if matches!(
                            mc,
                            Constraint::MemberShape(_)
                                | Constraint::MinListLength(_)
                                | Constraint::MaxListLength(_)
                                | Constraint::UniqueMembers(_)
                        ) {
                            l.member.server.insert(mc.component().into_string());
                        } else {
                            merge(&mut l.member, shapes, std::slice::from_ref(mc));
                        }
                    }
                }
                c.server.insert(k.component().into_string());
            }
            Constraint::MinListLength(n) => {
                let l = c.list.get_or_insert_with(Default::default);
                l.min_length = max(l.min_length, *n);
            }
            Constraint::MaxListLength(n) => {
                let l = c.list.get_or_insert_with(Default::default);
                l.max_length = min(l.max_length, *n);
            }
            Constraint::UniqueMembers(u) => {
                let l = c.list.get_or_insert_with(Default::default);
                l.unique |= *u;
            }
            Constraint::Or(list) | Constraint::Xone(list)
                if c.alternatives.is_none() && value_shapes(shapes, list) =>
            {
                let kind = if matches!(k, Constraint::Or(_)) {
                    AlternativeKind::Or
                } else {
                    AlternativeKind::Xone
                };
                let mut options = Vec::new();
                for &n in list {
                    let shape = &shapes.shapes()[n];
                    let mut oc = FieldConstraints::default();
                    merge(&mut oc, shapes, &shape.constraints);
                    // what an option leaves to the server, the field leaves to it too
                    c.server.extend(oc.server.iter().cloned());
                    options.push(Alternative {
                        shape: shape.node.clone(),
                        names: shape.info().names.clone(),
                        constraints: oc,
                    });
                }
                c.alternatives = Some(Alternatives { kind, options });
            }
            _ => {
                c.server.insert(k.component().into_string());
            }
        }
    }
}

/// Whether every member of an `sh:or` or `sh:xone` constrains values only: no path, no
/// property shapes, no nested logical constraints and no node shapes, so that a browser
/// can offer them as options of one value.
fn value_shapes(shapes: &Shapes, list: &[ShapeId]) -> bool {
    !list.is_empty()
        && list.iter().all(|&n| {
            let s = &shapes.shapes()[n];
            !s.deactivated
                && s.path.is_none()
                && s.constraints.iter().all(|c| {
                    !matches!(
                        c,
                        Constraint::Property(_)
                            | Constraint::Or(_)
                            | Constraint::Xone(_)
                            | Constraint::And(_)
                            | Constraint::Not(_)
                            | Constraint::Node(_)
                            | Constraint::Closed { .. }
                            | Constraint::MemberShape(_)
                            | Constraint::MinListLength(_)
                            | Constraint::MaxListLength(_)
                            | Constraint::UniqueMembers(_)
                    )
                })
        })
}

/// Keep the stricter of two bounds: the one `want` of the other (a greater lower bound,
/// a smaller upper bound). Bounds that do not compare keep the first.
fn tighter(slot: &mut Option<Bound>, t: &Term, v: &Value, want: Ordering) {
    match slot {
        Some(b) => {
            if matches!(sparkles_core::sparql::value::compare(v, &b.value), Ok(Some(o)) if o == want)
            {
                *b = Bound {
                    term: t.clone(),
                    value: v.clone(),
                };
            }
        }
        None => {
            *slot = Some(Bound {
                term: t.clone(),
                value: v.clone(),
            })
        }
    }
}

/// Pick a literal of `list` for the language `lang`: that language, then English, then
/// an untagged literal, then any.
pub fn pick_lang<'a>(list: &'a [Literal], lang: Option<&str>) -> Option<&'a Literal> {
    let tagged = |want: &str| {
        list.iter().find(|l| {
            l.language()
                .is_some_and(|t| t.eq_ignore_ascii_case(want) || t.split('-').next() == Some(want))
        })
    };
    lang.and_then(tagged)
        .or_else(|| tagged("en"))
        .or_else(|| list.iter().find(|l| l.language().is_none()))
        .or_else(|| list.first())
}

//! The schema AST. It mirrors ShExJ (the JSON-LD form of ShEx 2.2), so ShExC → AST →
//! ShExJ → AST → ShExC round trips keep everything but comments: annotations and
//! semantic actions included.
//!
//! Fields that ShExJ may leave out are `Option`s, so a schema read from ShExJ writes
//! back the same keys. Lists that ShExJ may leave out are empty `Vec`s when absent;
//! [`NodeConstraint::values`] is the exception, because an empty value set (`[]`)
//! matches nothing while an absent one matches anything. IRIs are absolute strings
//! (ShExC prefixed names and relative IRIs are resolved by the parser); literals keep
//! their lexical forms.

/// A schema (ShExJ `Schema`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Schema {
    /// the base IRI the schema was read with (`BASE`, or the location of the text)
    pub base: Option<String>,
    /// `PREFIX` declarations, in order; kept for writing ShExC and for shape maps
    pub prefixes: crate::PrefixMap,
    /// `IMPORT` IRIs, in order
    pub imports: Vec<String>,
    /// `start = …`
    pub start: Option<ShapeExpr>,
    /// semantic actions run once per validation (`%iri{ … %}` before the shapes)
    pub start_acts: Vec<SemAct>,
    /// shape declarations, in order
    pub shapes: Vec<ShapeDecl>,
}

/// The label of a shape or triple-expression declaration.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Label {
    Iri(String),
    /// a blank-node label, without `_:`
    BNode(String),
}

impl Label {
    /// The ShExJ form: the IRI, or `_:label`.
    pub fn to_shexj(&self) -> String {
        match self {
            Label::Iri(i) => i.clone(),
            Label::BNode(b) => format!("_:{b}"),
        }
    }

    /// From the ShExJ form (`_:label` is a blank node, anything else an IRI).
    pub fn from_shexj(s: &str) -> Label {
        match s.strip_prefix("_:") {
            Some(b) => Label::BNode(b.to_string()),
            None => Label::Iri(s.to_string()),
        }
    }
}

impl std::fmt::Display for Label {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Label::Iri(i) => write!(f, "<{i}>"),
            Label::BNode(b) => write!(f, "_:{b}"),
        }
    }
}

/// A labelled shape expression (an element of ShExJ `shapes`, with its `id`).
#[derive(Clone, Debug, PartialEq)]
pub struct ShapeDecl {
    pub label: Label,
    pub expr: ShapeExpr,
    /// `ABSTRACT`: no node conforms to the shape itself, only through a shape that
    /// extends it (ShEx 2.2)
    pub is_abstract: bool,
}

impl ShapeDecl {
    /// A declaration that is not abstract.
    pub fn new(label: Label, expr: ShapeExpr) -> ShapeDecl {
        ShapeDecl {
            label,
            expr,
            is_abstract: false,
        }
    }
}

/// A shape expression (ShExJ `shapeExpr`).
#[derive(Clone, Debug, PartialEq)]
pub enum ShapeExpr {
    /// `ShapeOr`
    Or(Vec<ShapeExpr>),
    /// `ShapeAnd`
    And(Vec<ShapeExpr>),
    /// `ShapeNot`
    Not(Box<ShapeExpr>),
    /// `NodeConstraint`
    Nc(Box<NodeConstraint>),
    /// `Shape`
    Shape(Box<Shape>),
    /// `ShapeExternal`: defined outside the schema (see [`crate::Resolver::external`])
    External,
    /// a reference to a declared shape (`@<label>`, or a label string in ShExJ)
    Ref(Label),
}

/// `nodeKind` of a node constraint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeKind {
    Iri,
    BNode,
    NonLiteral,
    Literal,
}

impl NodeKind {
    /// The ShExJ value (`iri`, `bnode`, `nonliteral`, `literal`).
    pub fn as_str(self) -> &'static str {
        match self {
            NodeKind::Iri => "iri",
            NodeKind::BNode => "bnode",
            NodeKind::NonLiteral => "nonliteral",
            NodeKind::Literal => "literal",
        }
    }
}

/// A numeric facet bound, with its lexical form as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NumericLiteral {
    Integer(String),
    Decimal(String),
    Double(String),
}

impl NumericLiteral {
    /// The lexical form as written.
    pub fn lexical(&self) -> &str {
        match self {
            NumericLiteral::Integer(s) | NumericLiteral::Decimal(s) | NumericLiteral::Double(s) => {
                s
            }
        }
    }

    /// Whether the two bounds compare alike with every node. An integer and a decimal of
    /// one value do, since the promotion of an integer is exact. A double does with an
    /// equal double only, because a comparison with one rounds the node to a double.
    pub(crate) fn same_bound(&self, other: &NumericLiteral) -> bool {
        use NumericLiteral::Double;
        match (self, other) {
            (Double(a), Double(b)) => {
                matches!((a.parse::<f64>(), b.parse::<f64>()), (Ok(a), Ok(b)) if a == b)
            }
            (Double(_), _) | (_, Double(_)) => false,
            (a, b) => {
                let a = ExactDecimal::parse(a.lexical());
                a.is_some() && a == ExactDecimal::parse(b.lexical())
            }
        }
    }
}

/// The exact value of a decimal numeral with an optional exponent:
/// `digits × 10^exponent`, without leading or trailing zeros in `digits`. Zero has no
/// digits.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ExactDecimal {
    negative: bool,
    digits: String,
    exponent: i64,
}

impl ExactDecimal {
    pub(crate) fn parse(lexical: &str) -> Option<ExactDecimal> {
        let (negative, s) = match lexical.as_bytes().first()? {
            b'-' => (true, &lexical[1..]),
            b'+' => (false, &lexical[1..]),
            _ => (false, lexical),
        };
        let (mantissa, exponent) = match s.split_once(['e', 'E']) {
            Some((m, e)) => (m, e.parse::<i64>().ok()?),
            None => (s, 0),
        };
        let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let mut digits = format!("{int}{frac}");
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let kept = digits.trim_end_matches('0').len();
        let zeros = digits.len() - kept;
        digits.truncate(kept);
        let digits = digits.trim_start_matches('0').to_string();
        if digits.is_empty() {
            return Some(ExactDecimal {
                negative: false,
                digits,
                exponent: 0,
            });
        }
        Some(ExactDecimal {
            negative,
            digits,
            exponent: exponent
                .checked_sub(i64::try_from(frac.len()).ok()?)?
                .checked_add(i64::try_from(zeros).ok()?)?,
        })
    }

    /// The canonical `xsd:integer` of a whole value. A malformed decimal of an RDF schema
    /// can have an exponent, so a value with very many zeros has none here and keeps its
    /// lexical form.
    pub(crate) fn whole(&self) -> Option<String> {
        if self.digits.is_empty() {
            return Some("0".into());
        }
        let zeros = usize::try_from(self.exponent)
            .ok()
            .filter(|z| *z <= 1 << 16)?;
        let sign = if self.negative { "-" } else { "" };
        Some(format!("{sign}{}{}", self.digits, "0".repeat(zeros)))
    }
}

impl Schema {
    /// The numeric facet bounds of every node constraint, in schema order, each with its
    /// ShExJ member name.
    pub(crate) fn numeric_bounds(&self) -> Vec<(&'static str, &NumericLiteral)> {
        fn shape_expr<'a>(e: &'a ShapeExpr, out: &mut Vec<(&'static str, &'a NumericLiteral)>) {
            match e {
                ShapeExpr::Or(v) | ShapeExpr::And(v) => v.iter().for_each(|x| shape_expr(x, out)),
                ShapeExpr::Not(x) => shape_expr(x, out),
                ShapeExpr::Nc(nc) => out.extend(
                    [
                        ("mininclusive", &nc.min_inclusive),
                        ("minexclusive", &nc.min_exclusive),
                        ("maxinclusive", &nc.max_inclusive),
                        ("maxexclusive", &nc.max_exclusive),
                    ]
                    .into_iter()
                    .filter_map(|(name, bound)| Some((name, bound.as_ref()?))),
                ),
                ShapeExpr::Shape(s) => {
                    if let Some(t) = &s.expression {
                        triple_expr(t, out);
                    }
                }
                ShapeExpr::Ref(_) | ShapeExpr::External => {}
            }
        }
        fn triple_expr<'a>(t: &'a TripleExpr, out: &mut Vec<(&'static str, &'a NumericLiteral)>) {
            match t {
                TripleExpr::EachOf(g) | TripleExpr::OneOf(g) => {
                    g.exprs.iter().for_each(|x| triple_expr(x, out));
                }
                TripleExpr::Tc(tc) => {
                    if let Some(v) = &tc.value_expr {
                        shape_expr(v, out);
                    }
                }
                TripleExpr::Include(_) => {}
            }
        }
        let mut out = Vec::new();
        for e in self.start.iter().chain(self.shapes.iter().map(|d| &d.expr)) {
            shape_expr(e, &mut out);
        }
        out
    }
}

/// A node constraint (ShExJ `NodeConstraint`): kind, datatype, facets and value set.
/// Every part that is present must hold.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeConstraint {
    pub node_kind: Option<NodeKind>,
    /// datatype IRI
    pub datatype: Option<String>,
    pub length: Option<u64>,
    pub min_length: Option<u64>,
    pub max_length: Option<u64>,
    /// the regular expression, with the ShExC escapes (`\/`, `\uXXXX`) undone
    pub pattern: Option<String>,
    /// flags of `pattern` (`s m i x q`)
    pub flags: Option<String>,
    pub min_inclusive: Option<NumericLiteral>,
    pub min_exclusive: Option<NumericLiteral>,
    pub max_inclusive: Option<NumericLiteral>,
    pub max_exclusive: Option<NumericLiteral>,
    pub total_digits: Option<u64>,
    pub fraction_digits: Option<u64>,
    /// `[ … ]`; `Some(vec![])` is the empty value set
    pub values: Option<Vec<ValueSetValue>>,
}

/// A literal in a value set or an annotation (ShExJ `ObjectLiteral`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjectLiteral {
    pub value: String,
    pub language: Option<String>,
    /// datatype IRI (`None`: a simple literal, or a language-tagged one)
    pub datatype: Option<String>,
}

/// An IRI or a literal (ShExJ `objectValue`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ObjectValue {
    Iri(String),
    Literal(ObjectLiteral),
}

/// The stem of a stem range: a value, or the wildcard `.`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stem {
    Value(String),
    Wildcard,
}

/// An exclusion of a stem range: a value or a stem (an IRI, a literal's lexical form or
/// a language tag, by the kind of the range).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exclusion {
    Value(String),
    Stem(String),
}

/// A value-set value (ShExJ `valueSetValue`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValueSetValue {
    /// an IRI or a literal, matched by RDF term equality
    Object(ObjectValue),
    /// `<iri>~`
    IriStem(String),
    /// `<iri>~ - …` or `. - <iri> …`
    IriStemRange {
        stem: Stem,
        exclusions: Vec<Exclusion>,
    },
    /// `"lex"~`
    LiteralStem(String),
    /// `"lex"~ - …` or `. - "lex" …`
    LiteralStemRange {
        stem: Stem,
        exclusions: Vec<Exclusion>,
    },
    /// `@en`
    Language(String),
    /// `@en~`; the empty stem (`@~`) matches every language-tagged literal
    LanguageStem(String),
    /// `@en~ - …` or `. - @en …`
    LanguageStemRange {
        stem: Stem,
        exclusions: Vec<Exclusion>,
    },
}

/// A shape (ShExJ `Shape`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shape {
    /// `EXTENDS @label`, in order (ShEx 2.2)
    pub extends: Vec<Label>,
    pub closed: Option<bool>,
    /// `EXTRA` predicates
    pub extra: Vec<String>,
    pub expression: Option<TripleExpr>,
    pub sem_acts: Vec<SemAct>,
    pub annotations: Vec<Annotation>,
}

impl Shape {
    pub fn is_closed(&self) -> bool {
        self.closed == Some(true)
    }
}

/// A triple expression (ShExJ `tripleExpr`).
#[derive(Clone, Debug, PartialEq)]
pub enum TripleExpr {
    /// `;`-separated
    EachOf(Group),
    /// `|`-separated
    OneOf(Group),
    Tc(TripleConstraint),
    /// `&label`: the labelled triple expression, in place
    Include(Label),
}

/// The body of an `EachOf` or a `OneOf`.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    /// `$label`
    pub id: Option<Label>,
    pub exprs: Vec<TripleExpr>,
    pub min: Option<u32>,
    /// `-1`: unbounded
    pub max: Option<i64>,
    pub sem_acts: Vec<SemAct>,
    pub annotations: Vec<Annotation>,
}

/// A triple constraint (ShExJ `TripleConstraint`).
#[derive(Clone, Debug, PartialEq)]
pub struct TripleConstraint {
    /// `$label`
    pub id: Option<Label>,
    /// `^p`
    pub inverse: Option<bool>,
    /// predicate IRI
    pub predicate: String,
    /// `None`: any value (`.`)
    pub value_expr: Option<Box<ShapeExpr>>,
    pub min: Option<u32>,
    /// `-1`: unbounded
    pub max: Option<i64>,
    pub sem_acts: Vec<SemAct>,
    pub annotations: Vec<Annotation>,
}

impl TripleConstraint {
    pub fn is_inverse(&self) -> bool {
        self.inverse == Some(true)
    }
}

/// The cardinality of a triple expression with ShEx's defaults (`{1,1}`): `(min,
/// max)`, `None` for an unbounded maximum.
pub fn cardinality(min: Option<u32>, max: Option<i64>) -> (u32, Option<u32>) {
    let min = min.unwrap_or(1);
    let max = match max {
        None => Some(1),
        Some(m) if m < 0 => None,
        Some(m) => Some(u32::try_from(m).unwrap_or(u32::MAX)),
    };
    (min, max)
}

/// A semantic action (`%<extension>{ code %}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemAct {
    /// extension IRI
    pub name: String,
    /// `None` for `%<iri>%`
    pub code: Option<String>,
}

/// An annotation (`// <p> object`); it never affects validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Annotation {
    pub predicate: String,
    pub object: ObjectValue,
}

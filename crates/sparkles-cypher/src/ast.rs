//! The syntax tree of a query. Every node that an error can name holds its position,
//! which equality ignores, so that two spellings of one expression compare equal.

use crate::error::Pos;

/// A label, a relationship type, a property key or an alias as it was written.
#[derive(Clone, Debug)]
pub struct Name {
    pub text: String,
    pub form: Form,
    pub pos: Pos,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Bare,
    /// in backticks, so it may hold `<iri>` or `prefix:local`
    Quoted,
    /// `prefix::local`, kept as `prefix:local`
    Prefixed,
}

impl PartialEq for Name {
    fn eq(&self, other: &Name) -> bool {
        self.text == other.text && self.form == other.form
    }
}

#[derive(Clone, Debug)]
pub struct Var {
    pub name: String,
    pub pos: Pos,
}

impl PartialEq for Var {
    fn eq(&self, other: &Var) -> bool {
        self.name == other.name
    }
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: Kind,
    pub pos: Pos,
    /// the height of the tree, which the parser bounds
    pub depth: u32,
}

impl PartialEq for Expr {
    fn eq(&self, other: &Expr) -> bool {
        self.kind == other.kind
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Or,
    Xor,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    In,
    StartsWith,
    EndsWith,
    Contains,
    Matches,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Null,
    Bool(bool),
    /// decimal digits, with a sign only after folding
    Int(String),
    Float(f64),
    Str(String),
    Param(String),
    Var(String),
    List(Vec<Expr>),
    Map(Vec<(Name, Expr)>),
    Prop(Box<Expr>, Name),
    /// `n:A:B` as a predicate
    HasLabels(Box<Expr>, Vec<Name>),
    Not(Box<Expr>),
    Neg(Box<Expr>),
    Pos(Box<Expr>),
    Binary(Op, Box<Expr>, Box<Expr>),
    IsNull(Box<Expr>, bool),
    Case {
        operand: Option<Box<Expr>>,
        arms: Vec<(Expr, Expr)>,
        otherwise: Option<Box<Expr>>,
    },
    Call {
        /// the name in lower case
        name: String,
        distinct: bool,
        args: Vec<Expr>,
    },
    CountStar,
    /// a pattern predicate
    Pattern(Box<Part>),
    /// `n {.name, .*, key: expr, var}`
    Projection(Var, Vec<Projected>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Projected {
    Property(Name),
    All,
    Entry(Name, Expr),
    Variable(Var),
}

impl Expr {
    /// Visit this expression and every expression inside it, but not those of a pattern.
    pub fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Expr)) {
        f(self);
        for c in self.children() {
            c.walk(f);
        }
    }

    pub fn children(&self) -> Vec<&Expr> {
        match &self.kind {
            Kind::Null
            | Kind::Bool(_)
            | Kind::Int(_)
            | Kind::Float(_)
            | Kind::Str(_)
            | Kind::Param(_)
            | Kind::Var(_)
            | Kind::CountStar
            | Kind::Pattern(_) => Vec::new(),
            Kind::List(l) => l.iter().collect(),
            Kind::Map(m) => m.iter().map(|(_, e)| e).collect(),
            Kind::Prop(e, _)
            | Kind::HasLabels(e, _)
            | Kind::Not(e)
            | Kind::Neg(e)
            | Kind::Pos(e)
            | Kind::IsNull(e, _) => vec![&**e],
            Kind::Binary(_, a, b) => vec![&**a, &**b],
            Kind::Case {
                operand,
                arms,
                otherwise,
            } => operand
                .iter()
                .map(|e| &**e)
                .chain(arms.iter().flat_map(|(a, b)| [a, b]))
                .chain(otherwise.iter().map(|e| &**e))
                .collect(),
            Kind::Call { args, .. } => args.iter().collect(),
            Kind::Projection(_, items) => items
                .iter()
                .filter_map(|p| match p {
                    Projected::Entry(_, e) => Some(e),
                    _ => None,
                })
                .collect(),
        }
    }

    /// Whether an aggregate occurs in the expression.
    pub fn aggregates(&self) -> bool {
        let mut found = false;
        self.walk(&mut |e| found |= e.is_aggregate());
        found
    }

    /// Whether two evaluations of the expression can differ, which `rand()` causes, also
    /// in the property map of a pattern.
    pub fn volatile(&self) -> bool {
        let mut found = false;
        self.walk(&mut |e| {
            found |= match &e.kind {
                Kind::Call { name, .. } => name == "rand",
                Kind::Pattern(p) => p.properties().any(Expr::volatile),
                _ => false,
            }
        });
        found
    }

    pub fn is_aggregate(&self) -> bool {
        match &self.kind {
            Kind::CountStar => true,
            Kind::Call { name, .. } => is_aggregate(name),
            _ => false,
        }
    }

    /// The conjuncts of a condition.
    pub fn conjuncts(&self) -> Vec<&Expr> {
        let mut out = Vec::new();
        let mut stack = vec![self];
        while let Some(e) = stack.pop() {
            match &e.kind {
                Kind::Binary(Op::And, a, b) => {
                    stack.push(b);
                    stack.push(a);
                }
                _ => out.push(e),
            }
        }
        out
    }
}

/// Whether a function of this lower-case name aggregates.
pub fn is_aggregate(name: &str) -> bool {
    matches!(
        name,
        "count"
            | "sum"
            | "avg"
            | "min"
            | "max"
            | "collect"
            | "stdev"
            | "stdevp"
            | "percentilecont"
            | "percentiledisc"
    )
}

/// One comma-separated part of a pattern: a node and its chain of relationships.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub path: Option<Var>,
    pub start: NodePattern,
    pub chain: Vec<(RelPattern, NodePattern)>,
}

impl Part {
    /// The property maps of its nodes and relationships.
    fn properties(&self) -> impl Iterator<Item = &Expr> {
        self.start.props.iter().chain(
            self.chain
                .iter()
                .flat_map(|(r, n)| r.props.iter().chain(&n.props)),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodePattern {
    pub var: Option<Var>,
    pub labels: Vec<Name>,
    pub props: Option<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Right,
    Left,
    Both,
}

#[derive(Clone, Debug)]
pub struct RelPattern {
    pub var: Option<Var>,
    pub types: Vec<Name>,
    pub direction: Direction,
    /// `*min..max`
    pub length: Option<(Option<u64>, Option<u64>)>,
    pub props: Option<Expr>,
    pub pos: Pos,
}

impl PartialEq for RelPattern {
    fn eq(&self, o: &RelPattern) -> bool {
        self.var == o.var
            && self.types == o.types
            && self.direction == o.direction
            && self.length == o.length
            && self.props == o.props
    }
}

#[derive(Clone, Debug)]
pub enum Clause {
    Match {
        optional: bool,
        parts: Vec<Part>,
        filter: Option<Expr>,
    },
    Unwind {
        list: Expr,
        var: Var,
    },
    /// `CALL db.labels() YIELD label` and its kin
    Schema {
        schema: Schema,
        var: Var,
    },
    With {
        body: Projection,
        filter: Option<Expr>,
    },
    Return(Projection),
}

/// A procedure that lists names of the caller's view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schema {
    Labels,
    RelationshipTypes,
    PropertyKeys,
}

impl Schema {
    pub fn named(name: &str) -> Option<Schema> {
        Some(match name {
            "db.labels" => Schema::Labels,
            "db.relationshipTypes" => Schema::RelationshipTypes,
            "db.propertyKeys" => Schema::PropertyKeys,
            _ => return None,
        })
    }

    /// The column it yields.
    pub fn column(self) -> &'static str {
        match self {
            Schema::Labels => "label",
            Schema::RelationshipTypes => "relationshipType",
            Schema::PropertyKeys => "propertyKey",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Projection {
    pub distinct: bool,
    pub star: bool,
    pub items: Vec<Item>,
    pub order: Vec<(Expr, bool)>,
    pub skip: Option<Expr>,
    pub limit: Option<Expr>,
    pub pos: Pos,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub expr: Expr,
    pub alias: Option<Var>,
    /// the text of the expression, which names a column without an alias
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Run,
    Explain,
    Profile,
}

#[derive(Clone, Debug)]
pub struct Query {
    pub mode: Mode,
    pub prefixes: Vec<(String, String)>,
    pub parts: Vec<Vec<Clause>>,
    /// `UNION ALL` between the parts
    pub all: bool,
    /// the places of ignored `USING` hints
    pub hints: Vec<Pos>,
}

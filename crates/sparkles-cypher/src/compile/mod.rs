//! The compiler: from the syntax tree to SPARQL algebra and the shape of the result
//! (spec F01 §6).
//!
//! A part of the query is compiled clause by clause into one [`Table`], a graph pattern
//! and the scope that names its variables. Every variable of the algebra is new, so a
//! `WITH` that only renames or restricts columns costs nothing: it changes the scope and
//! leaves the pattern alone. A `WITH` with DISTINCT, an aggregate or a slice becomes a
//! sub-select.

pub(crate) mod alg;
mod expr;
mod pattern;

use crate::ast::*;
use crate::error::{Code, Diagnostic, Notification, Pos, Result, later, semantic};
use crate::meter::Meter;
use crate::names::{Names, Role};
use crate::read::Reader;
use crate::settings::MultiValued;
use crate::value::{Const, MAX_LEVELS, Parameters, Same, Seen, Size, TEXT, bounded, too_deep};
use alg::{E, P};
use oxrdf::{NamedNode, Term, Variable};
use spargebra::Query as Algebra;
use spargebra::algebra::{AggregateExpression, AggregateFunction, OrderExpression};
use spargebra::term::GroundTerm;
use sparkles_core::sparql::cypher;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// The most `UNION` branches that variable-length patterns may add to one query.
pub const MAX_BRANCHES: u64 = 256;

/// What a value is known to be before the query runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ty {
    Null,
    Bool,
    Int,
    Float,
    /// a string without a language tag
    Plain,
    /// a string that may have a language tag
    Str,
    List,
    Node,
    Rel,
    /// a literal of the data, of any type but a list
    Stored,
    Any,
}

impl Ty {
    fn is_number(self) -> bool {
        matches!(self, Ty::Int | Ty::Float)
    }

    fn is_string(self) -> bool {
        matches!(self, Ty::Plain | Ty::Str)
    }

    /// Whether the type of a value is known only when the query runs.
    fn is_open(self) -> bool {
        matches!(self, Ty::Stored | Ty::Any)
    }

    fn may_be_list(self) -> bool {
        matches!(self, Ty::List | Ty::Any)
    }

    /// Whether SPARQL's `=` of the two types is never an error.
    fn comparable(self, other: Ty) -> bool {
        self.is_number() && other.is_number()
            || self.is_string() && other.is_string()
            || self == Ty::Bool && other == Ty::Bool
    }

    /// The type of a value that is one of the two.
    fn or(self, other: Ty) -> Ty {
        match (self, other) {
            (a, b) if a == b => a,
            (Ty::Null, t) | (t, Ty::Null) => t,
            (Ty::Plain, Ty::Str) | (Ty::Str, Ty::Plain) => Ty::Str,
            _ => Ty::Any,
        }
    }

    fn of(c: &Const) -> Ty {
        match c {
            Const::Null => Ty::Null,
            Const::Bool(_) => Ty::Bool,
            Const::Int(_) => Ty::Int,
            Const::Float(_) => Ty::Float,
            Const::Str(_) => Ty::Plain,
            Const::List(_) => Ty::List,
            Const::Map(_) => Ty::Any,
            Const::Typed(_) => Ty::Stored,
        }
    }
}

/// A compiled expression.
#[derive(Clone, Debug)]
pub(crate) struct Ex {
    e: E,
    ty: Ty,
    /// proven never to be null
    some: bool,
}

impl Ex {
    fn new(e: E, ty: Ty, some: bool) -> Ex {
        Ex { e, ty, some }
    }

    fn null() -> Ex {
        Ex::new(alg::null(), Ty::Null, false)
    }
}

/// The predicate of a relationship.
#[derive(Clone, Debug)]
pub(crate) enum Type {
    Const(NamedNode),
    Var(Variable),
}

impl Type {
    fn expr(&self) -> E {
        match self {
            Type::Const(p) => alg::iri(p),
            Type::Var(v) => alg::var(v),
        }
    }
}

/// The variables that hold a relationship: its triple and, when the view has reifiers,
/// its reifier. Its identity (spec F01 §2.4) is built from them on demand.
#[derive(Clone, Debug)]
pub(crate) struct Rel {
    s: Variable,
    t: Type,
    o: Variable,
    r: Option<Variable>,
}

impl Rel {
    fn vars(&self) -> Vec<Variable> {
        let mut out = vec![self.s.clone(), self.o.clone()];
        if let Type::Var(t) = &self.t {
            out.push(t.clone());
        }
        out.extend(self.r.clone());
        out
    }

    /// The identity term.
    fn identity(&self) -> E {
        let bare = || alg::triple_term(alg::var(&self.s), self.t.expr(), alg::var(&self.o));
        match &self.r {
            None => bare(),
            Some(r) => alg::iff(
                E::Bound(r.clone()),
                alg::triple_term(alg::var(r), alg::iri(&crate::names::reifies()), bare()),
                bare(),
            ),
        }
    }
}

/// A piece of a path pattern.
#[derive(Clone, Debug)]
pub(crate) enum Segment {
    Node(Variable),
    Rel(Rel),
    /// a list of the relationships and nodes of a variable-length pattern, with the
    /// pattern's last node
    Steps(Variable),
}

/// The rows of an `UNWIND` of maps.
#[derive(Debug)]
pub struct Rows {
    pub(crate) values: Arc<[Const]>,
    columns: Vec<(String, Variable, Ty, bool)>,
}

/// What a name in scope stands for.
#[derive(Clone, Debug)]
pub(crate) enum Binding {
    Node(Variable),
    Rel(Rel),
    Path(Vec<Segment>),
    Cell(Variable, Ty),
    Const(Const),
    Row(Variable, Arc<Rows>),
    Map(Vec<(String, Binding)>),
}

impl Binding {
    fn vars(&self) -> Vec<Variable> {
        match self {
            Binding::Node(v) | Binding::Cell(v, _) => vec![v.clone()],
            Binding::Rel(r) => r.vars(),
            Binding::Path(p) => p
                .iter()
                .flat_map(|s| match s {
                    Segment::Node(v) | Segment::Steps(v) => vec![v.clone()],
                    Segment::Rel(r) => r.vars(),
                })
                .collect(),
            Binding::Const(_) => Vec::new(),
            Binding::Row(v, rows) => std::iter::once(v)
                .chain(rows.columns.iter().map(|(_, v, ..)| v))
                .cloned()
                .collect(),
            Binding::Map(m) => m.iter().flat_map(|(_, b)| b.vars()).collect(),
        }
    }
}

type Scope = Vec<(String, Binding)>;

fn find<'a>(scope: &'a Scope, name: &str) -> Option<&'a Binding> {
    scope.iter().rev().find(|(n, _)| n == name).map(|(_, b)| b)
}

fn overlay(scope: &Scope, over: &Scope) -> Scope {
    let mut out: Scope = scope
        .iter()
        .filter(|(n, _)| find(over, n).is_none())
        .cloned()
        .collect();
    out.extend(over.iter().cloned());
    out
}

fn distinct_vars(vars: impl IntoIterator<Item = Variable>) -> Vec<Variable> {
    let mut seen = HashSet::new();
    vars.into_iter()
        .filter(|v| seen.insert(v.clone()))
        .collect()
}

/// The rows so far: a pattern, the filters that wait on top of it, and what its
/// variables mean.
#[derive(Default)]
pub(crate) struct Table {
    pattern: P,
    filters: Vec<E>,
    bound: HashSet<Variable>,
    nullable: HashSet<Variable>,
    scope: Scope,
    /// the order of a preceding `WITH … ORDER BY`, which `collect()` keeps
    order: Vec<OrderExpression>,
    /// the properties already read, by subject and predicate
    props: Vec<((Variable, NamedNode), Ex)>,
    /// the end nodes of relationships that may be null, by the variable that is unbound
    /// with the relationship and the variable of the node
    ends: Vec<((Variable, Variable), Variable)>,
    /// the names of relationship types already looked up, by the type's variable
    types: Vec<(Variable, Ex)>,
    /// for a node that may be null, the variable that is safe to join on
    keys: HashMap<Variable, Variable>,
    /// expressions that an aggregation or DISTINCT has already computed
    subst: Vec<(Expr, Binding)>,
    /// names that an aggregation or DISTINCT took out of scope
    dropped: HashSet<String>,
    /// the rows that this table is matched against: the left side of an OPTIONAL MATCH
    /// or the row that a pattern predicate tests
    outer: Option<Box<Table>>,
}

impl Table {
    fn join(&mut self, p: P) {
        let left = std::mem::take(&mut self.pattern);
        self.pattern = alg::join(left, p);
        self.rebind();
    }

    fn rebind(&mut self) {
        let mut bound = HashSet::new();
        self.pattern.on_in_scope_variable(|v| {
            if !bound.contains(v) {
                bound.insert(v.clone());
            }
        });
        self.bound = bound;
    }

    fn left_join(&mut self, p: P, on: Option<E>) {
        let left = std::mem::take(&mut self.pattern);
        self.pattern = alg::left_join(left, p, on);
    }

    fn extend(&mut self, v: &Variable, e: E) {
        let inner = std::mem::take(&mut self.pattern);
        self.pattern = alg::extend(inner, v, e);
        self.bound.insert(v.clone());
    }

    /// Put the waiting filters on the pattern.
    fn flush(&mut self) {
        let f = alg::all(std::mem::take(&mut self.filters));
        let inner = std::mem::take(&mut self.pattern);
        self.pattern = alg::filter(inner, f);
    }

    /// The table that binds `v`: this one, or one it is matched against.
    fn home(&mut self, v: &Variable) -> &mut Table {
        let here = self.outer.is_none() || self.bound.contains(v);
        if here {
            return self;
        }
        match self.outer {
            Some(ref mut o) => o.home(v),
            None => unreachable!("checked above"),
        }
    }

    fn is_nullable(&self, v: &Variable) -> bool {
        if self.bound.contains(v) {
            return self.nullable.contains(v);
        }
        self.outer.as_ref().is_some_and(|o| o.is_nullable(v))
    }

    /// Forget what was read, after a sub-select has dropped the variables.
    fn restart(&mut self, pattern: P, keep: &[Variable]) {
        self.pattern = pattern;
        self.bound = keep.iter().cloned().collect();
        self.nullable.retain(|v| keep.contains(v));
        self.props.clear();
        self.ends.clear();
        self.types.clear();
        self.keys.clear();
    }
}

fn order_vars(order: &[OrderExpression]) -> Vec<Variable> {
    fn walk(e: &E, out: &mut Vec<Variable>) {
        match e {
            E::Variable(v) | E::Bound(v) => out.push(v.clone()),
            E::Not(e) => walk(e, out),
            E::Coalesce(l) | E::FunctionCall(_, l) => l.iter().for_each(|e| walk(e, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for o in order {
        let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = o;
        walk(e, &mut out);
    }
    out
}

/// How a column of the result is made from the variables of a row.
#[derive(Clone, Debug)]
pub enum Shape {
    Const(Const),
    /// a node, a relationship, a scalar or a list, told apart by its term
    Cell(Variable),
    /// a path, whose cell is a list of its nodes and relationships in turn
    Path(Variable),
    /// a property that is read for the returned rows only
    Late {
        subject: Variable,
        key: NamedNode,
        pos: Pos,
        text: String,
    },
    /// the property map of the subject; null when the owner is
    Properties {
        subject: Variable,
        owner: Variable,
    },
    Keys {
        subject: Variable,
        owner: Variable,
    },
    Labels(Variable),
    Split(Box<Shape>, Box<Shape>),
    List(Vec<Shape>),
    /// a map, null when the guard is unbound
    Map(Option<Variable>, Vec<Entry>),
    /// a whole row of an `UNWIND` of maps, by its number
    Row(Variable, Arc<Rows>),
}

#[derive(Clone, Debug)]
pub enum Entry {
    Key(String, Shape),
    /// every property of a node or relationship
    All(Variable),
}

impl Shape {
    fn vars(&self) -> Vec<Variable> {
        match self {
            Shape::Const(_) => Vec::new(),
            Shape::Cell(v) | Shape::Path(v) | Shape::Labels(v) | Shape::Row(v, _) => {
                vec![v.clone()]
            }
            Shape::Late { subject, .. } => vec![subject.clone()],
            Shape::Properties { subject, owner } | Shape::Keys { subject, owner } => {
                vec![subject.clone(), owner.clone()]
            }
            Shape::Split(a, b) => a.vars().into_iter().chain(b.vars()).collect(),
            Shape::List(l) => l.iter().flat_map(Shape::vars).collect(),
            Shape::Map(g, m) => g
                .iter()
                .cloned()
                .chain(m.iter().flat_map(|e| match e {
                    Entry::Key(_, s) => s.vars(),
                    Entry::All(v) => vec![v.clone()],
                }))
                .collect(),
        }
    }
}

/// A read of a property that must not meet a node with several values, or that says so.
pub struct Check {
    /// a node whose property has several values, if there is one
    pub query: Algebra,
    pub key: NamedNode,
    pub pos: Pos,
    pub text: String,
}

/// The compiled query.
pub struct Plan {
    pub fields: Vec<String>,
    /// the shapes of the fields for each part of a `UNION`
    pub shapes: Vec<Vec<Shape>>,
    /// the column that holds the part's number, when the parts have different shapes
    pub part: Option<Variable>,
    pub query: Algebra,
    /// stored blank nodes that the query names
    pub seeds: Vec<(String, Term)>,
    pub checks: Vec<Check>,
    pub notifications: Vec<Notification>,
    /// the account of the constants in the query and the shapes
    pub(crate) _held: Meter,
}

/// The settings a compilation depends on.
pub struct Config {
    pub languages: Vec<String>,
    pub multi_valued: MultiValued,
    pub strict: bool,
    pub max_path_length: u32,
}

pub(crate) struct Compiler<'a> {
    names: &'a Names,
    params: Parameters<'a>,
    config: &'a Config,
    /// reads what the names do not say about the data
    reader: &'a Reader,
    meter: Meter,
    /// the bytes of the constants in the algebra so far, which a copy of it repeats
    embedded: u64,
    /// the parameters already converted, and the lists of `range()` already built
    converted: HashMap<String, Const>,
    ranges: Vec<((i128, i128, usize), Const)>,
    /// the milliseconds that every `timestamp()` of the query returns
    now: i64,
    used: HashSet<String>,
    anonymous: usize,
    branches: u64,
    seeds: Vec<(String, Term)>,
    checks: Vec<Check>,
    notes: Vec<Notification>,
    /// the value of a multi-valued property that a condition is choosing
    choices: Vec<((Variable, NamedNode), Variable)>,
    /// the multi-valued properties that several conditions of the clause in hand read
    shared: HashSet<(Variable, NamedNode)>,
    /// property reads whose null makes the condition in hand false or null
    strict_reads: Vec<Expr>,
    /// whether the next projection hides how often a row occurs
    dedup: bool,
    /// a pattern that Sparkles cannot run, reported when the rest of the query is sound
    refused: Option<Diagnostic>,
}

/// Compile a parsed query. The meter pays for the constants of the plan, which keeps it.
pub fn compile(
    query: &Query,
    names: &Names,
    params: Parameters<'_>,
    config: &Config,
    reader: &Reader,
    meter: Meter,
) -> Result<Plan> {
    let mut c = Compiler {
        names,
        params,
        config,
        reader,
        meter,
        embedded: 0,
        converted: HashMap::new(),
        ranges: Vec::new(),
        now: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX)),
        used: HashSet::new(),
        anonymous: 0,
        branches: 1,
        seeds: Vec::new(),
        checks: Vec::new(),
        notes: Vec::new(),
        choices: Vec::new(),
        shared: HashSet::new(),
        strict_reads: Vec::new(),
        dedup: false,
        refused: None,
    };
    for pos in &query.hints {
        c.note(
            "hint-ignored",
            "INFORMATION",
            "USING hints are ignored. The planner chooses the join order.".into(),
            *pos,
        );
    }
    let mut parts = Vec::new();
    for clauses in &query.parts {
        parts.push(c.part(clauses, query.parts.len() > 1 && !query.all)?);
    }
    c.finish(parts, query)
}

/// One part of a `UNION`, ready to return.
struct Branch {
    fields: Vec<(String, Pos)>,
    shapes: Vec<Shape>,
    table: Table,
}

impl Compiler<'_> {
    /// Admit constants of `bytes` bytes that go into the algebra.
    fn embed(&mut self, bytes: u64) -> Result<()> {
        self.embedded = self.embedded.saturating_add(bytes);
        self.meter.add(bytes)
    }

    /// Admit the literal of a constant before it is built.
    fn embed_constant(&mut self, c: &Const) -> Result<()> {
        let bytes = bounded(c.weight(&mut self.meter)?)?;
        self.embed(bytes)
    }

    /// The least size of a returned value. One whose constants alone are too large to
    /// write, or that nests too deep, is refused before the query runs, and the rest when
    /// its rows are built. A list or map that the value holds in several places is written
    /// in each of them. The formats that write a list as an RDF term, whose escapes take
    /// more, bound that text themselves.
    fn returned(&mut self, s: &Shape, seen: &mut Seen, level: u32) -> Result<Size> {
        self.meter.tick()?;
        if level > MAX_LEVELS {
            return Err(too_deep());
        }
        let size = match s {
            Shape::Const(c) => c.measure(&mut self.meter, seen, level)?,
            Shape::List(items) => {
                let mut size = Size::list();
                for s in items {
                    size.push(self.returned(s, seen, level + 1)?);
                    bounded(size.json())?;
                }
                size
            }
            Shape::Map(_, entries) => {
                let mut size = Size::object();
                for e in entries {
                    if let Entry::Key(k, s) = e {
                        size.entry(k, self.returned(s, seen, level + 1)?);
                        bounded(size.json())?;
                    }
                }
                size
            }
            // only a row says what these are
            Shape::Row(..)
            | Shape::Cell(_)
            | Shape::Path(_)
            | Shape::Late { .. }
            | Shape::Properties { .. }
            | Shape::Keys { .. }
            | Shape::Labels(_)
            | Shape::Split(..) => Size::default(),
        };
        bounded(size.json())?;
        size.nested()
    }

    /// Admit a copy of a map of the scope. A map that holds one map twice copies it
    /// twice, so a chain of projections can double it at every step.
    fn copied(&mut self, b: &Binding, bytes: &mut u64, level: u32) -> Result<()> {
        let Binding::Map(m) = b else { return Ok(()) };
        if level >= MAX_LEVELS {
            return Err(too_deep());
        }
        for (k, b) in m {
            let own = size_of::<(String, Binding)>() + k.len();
            self.meter.many(1, own)?;
            *bytes = bounded(bytes.saturating_add(own as u64))?;
            self.copied(b, bytes, level + 1)?;
        }
        Ok(())
    }

    /// A cell of a `VALUES` block, admitted before its term is built.
    fn cell(&mut self, c: &Const, pos: Pos) -> Result<Option<GroundTerm>> {
        self.embed(size_of::<Option<GroundTerm>>() as u64)?;
        self.embed_constant(c)?;
        ground(c, pos)
    }

    fn note(&mut self, code: &'static str, severity: &'static str, message: String, pos: Pos) {
        self.note_on(code, severity, message, pos, None);
    }

    fn note_on(
        &mut self,
        code: &'static str,
        severity: &'static str,
        message: String,
        pos: Pos,
        role: Option<Role>,
    ) {
        let n = Notification {
            code,
            severity,
            message,
            position: Some(pos),
            role,
        };
        if !self
            .notes
            .iter()
            .any(|m| m.code == n.code && m.message == n.message)
        {
            self.notes.push(n);
        }
    }

    /// A variable no other part of the query uses, named after `hint`.
    fn var(&mut self, hint: &str) -> Variable {
        let mut base: String = hint
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .take(40)
            .collect();
        if !base.starts_with(|c: char| c.is_ascii_alphabetic()) {
            base.insert(0, 'v');
        }
        let mut name = base.clone();
        let mut n = 1;
        while !self.used.insert(name.clone()) {
            n += 1;
            name = format!("{base}_{n}");
        }
        Variable::new_unchecked(name)
    }

    /// A name that no query can write.
    fn hidden(&mut self) -> String {
        self.anonymous += 1;
        format!("\0{}", self.anonymous)
    }

    /// The IRI of a name, or `None` with a notification when the view has nothing for it.
    fn resolve(&mut self, role: Role, name: &Name) -> Result<Option<NamedNode>> {
        use oxrdf::vocab::{rdf, rdfs};
        let found = self.names.resolve(role, name)?.filter(|i| match role {
            Role::Label => i.as_ref() != rdfs::RESOURCE,
            Role::Type | Role::Key => {
                i.as_ref() != rdf::TYPE && i.as_str() != crate::names::RDF_REIFIES
            }
        });
        let known = found.filter(|i| !self.names.unused(role, i));
        if known.is_none() {
            self.note_on(
                "unknown-name",
                "WARNING",
                format!("no {} '{}' is in the data", role.noun(), name.text),
                name.pos,
                Some(role),
            );
        }
        Ok(known)
    }

    /// The null-safe variable of a node of `table`: a pattern on it matches nothing for
    /// a null node, where a pattern on the unbound variable would match every node.
    fn key(&mut self, table: &mut Table, v: &Variable) -> Variable {
        let home = table.home(v);
        if !home.nullable.contains(v) {
            return v.clone();
        }
        if let Some(k) = home.keys.get(v) {
            return k.clone();
        }
        let k = self.var(&format!("{}_key", v.as_str()));
        home.extend(
            &k,
            E::Coalesce(vec![
                alg::var(v),
                E::NamedNode(NamedNode::new_unchecked(alg::NULL_NODE)),
            ]),
        );
        home.keys.insert(v.clone(), k.clone());
        k
    }

    // --------------------------------------------------------------- clauses ------

    fn part(&mut self, clauses: &[Clause], dedupe: bool) -> Result<Branch> {
        let mut t = Table::default();
        for (i, clause) in clauses.iter().enumerate() {
            match clause {
                Clause::Match {
                    optional,
                    parts,
                    filter,
                } => {
                    self.dedup = clauses[i + 1..]
                        .iter()
                        .find_map(|c| match c {
                            Clause::With { body, .. } => Some(hides_multiplicity(body)),
                            Clause::Return(body) => Some(dedupe || hides_multiplicity(body)),
                            _ => None,
                        })
                        .unwrap_or(false);
                    self.matching(&mut t, *optional, parts, filter.as_ref())?;
                }
                Clause::Unwind { list, var } => self.unwind(&mut t, list, var)?,
                Clause::Schema { schema, var } => self.schema(&mut t, *schema, var)?,
                Clause::With { body, filter } => self.with(&mut t, body, filter.as_ref())?,
                Clause::Return(body) => {
                    let (fields, shapes) = self.returning(&mut t, body, dedupe)?;
                    return Ok(Branch {
                        fields,
                        shapes,
                        table: t,
                    });
                }
            }
        }
        Err(semantic(
            Pos::default(),
            "InvalidClauseComposition",
            "a read-only query must end with RETURN",
        ))
    }

    /// The names of the caller's view, one row for each (spec F29 §8.2).
    fn schema(&mut self, t: &mut Table, schema: Schema, name: &Var) -> Result<()> {
        if find(&t.scope, &name.name).is_some() {
            return Err(semantic(
                name.pos,
                "VariableAlreadyBound",
                format!("the variable '{}' is already in scope", name.name),
            ));
        }
        let facts = self.names.facts.clone();
        let (role, found) = match schema {
            Schema::Labels => (Role::Label, facts.classes().cloned().collect()),
            Schema::RelationshipTypes => (Role::Type, facts.linking(self.reader)?),
            Schema::PropertyKeys => (Role::Key, facts.keys(self.reader)?),
        };
        self.meter.many(found.len(), 2 * size_of::<String>())?;
        let mut shown = Vec::with_capacity(found.len());
        for iri in &found {
            let text = self.names.show(role, iri);
            self.meter.many(1, text.len() + TEXT)?;
            shown.push(text);
        }
        shown.sort_unstable();
        self.meter.rows(shown.len())?;
        self.meter
            .many(shown.len(), 2 * size_of::<Vec<Option<GroundTerm>>>())?;
        let mut rows = Vec::with_capacity(shown.len());
        for text in shown {
            rows.push(vec![self.cell(&Const::Str(text.into()), name.pos)?]);
        }
        let v = self.var(&name.name);
        t.join(alg::values(vec![v.clone()], rows));
        t.scope
            .push((name.name.clone(), Binding::Cell(v, Ty::Plain)));
        Ok(())
    }

    fn unwind(&mut self, t: &mut Table, list: &Expr, name: &Var) -> Result<()> {
        if find(&t.scope, &name.name).is_some() {
            return Err(semantic(
                name.pos,
                "VariableAlreadyBound",
                format!("the variable '{}' is already in scope", name.name),
            ));
        }
        if list.aggregates() {
            return Err(semantic(
                list.pos,
                "InvalidAggregation",
                "UNWIND cannot hold an aggregate. Compute it in a WITH before.",
            ));
        }
        if let Kind::Call { name, args, .. } = &list.kind
            && name == "range"
        {
            // the row limit refuses a long range before it is built
            let (.., count) = self.range_bounds(t, list.pos, args)?;
            self.meter.rows(count)?;
        }
        let Some(value) = self.constant(t, list)? else {
            // report a wrong name before the missing feature
            self.expr(t, list)?;
            return Err(later(list.pos, "UNWIND of a computed list"));
        };
        let items = match value {
            Const::Null => Arc::default(),
            Const::List(items) => items,
            _ => {
                let d = Diagnostic::new(
                    if matches!(list.kind, Kind::Param(_)) {
                        Code::Parameter
                    } else {
                        Code::Semantic
                    },
                    "InvalidArgumentType",
                    "UNWIND needs a list",
                );
                return Err(d.kind("SyntaxError").at(list.pos).into());
            }
        };
        self.meter.rows(items.len())?;
        // a row's vector, and its place in the vector of rows
        const ROW: usize = 2 * size_of::<Vec<Option<GroundTerm>>>();
        let maps = items.iter().filter(|c| matches!(c, Const::Map(_))).count();
        let binding = if maps == 0 {
            let v = self.var(&name.name);
            let mut ty = Ty::Null;
            self.meter.many(items.len(), ROW)?;
            let mut rows = Vec::with_capacity(items.len());
            for c in &*items {
                ty = ty.or(Ty::of(c));
                rows.push(vec![self.cell(c, list.pos)?]);
            }
            let nullable = items.contains(&Const::Null);
            t.join(alg::values(vec![v.clone()], rows));
            if nullable {
                t.nullable.insert(v.clone());
            }
            Binding::Cell(v, if items.is_empty() { Ty::Any } else { ty })
        } else if maps == items.iter().filter(|c| **c != Const::Null).count() {
            let row = self.var(&name.name);
            let mut keys: Vec<Arc<str>> = Vec::new();
            let mut seen: HashSet<Arc<str>> = HashSet::new();
            for c in &*items {
                if let Const::Map(m) = c {
                    for (k, _) in &**m {
                        self.meter.tick()?;
                        if !seen.contains(k) {
                            self.meter.many(1, 4 * size_of::<Arc<str>>())?;
                            seen.insert(k.clone());
                            keys.push(k.clone());
                        }
                    }
                }
            }
            let mut columns = Vec::new();
            for k in keys {
                self.meter.many(items.len(), size_of::<Const>())?;
                let mut cells: Vec<Const> = Vec::with_capacity(items.len());
                for c in &*items {
                    self.meter.tick()?;
                    cells.push(c.get(&k).unwrap_or(Const::Null));
                }
                // a nested map has no term, and reading its column is refused
                let mut nested = false;
                for c in &cells {
                    nested |= c.size(&mut self.meter)?.map;
                }
                if nested {
                    continue;
                }
                let ty = cells.iter().fold(Ty::Null, |t, c| t.or(Ty::of(c)));
                let nullable = cells.contains(&Const::Null);
                let v = self.var(&format!("{}_{k}", name.name));
                columns.push((k.to_string(), v, ty, nullable, cells));
            }
            self.meter.many(
                items.len(),
                ROW + columns.len() * size_of::<Option<GroundTerm>>()
                    + 2 * size_of::<(Same<'_>, usize)>(),
            )?;
            let mut rows = Vec::with_capacity(items.len());
            let mut first: HashMap<Same<'_>, usize> = HashMap::with_capacity(items.len());
            for (i, c) in items.iter().enumerate() {
                self.embed(Const::Null.scalar_weight())?;
                // the hash below reads the whole map
                bounded(c.weight(&mut self.meter)?)?;
                // equal maps are one value, so they share the number of the first
                let id = *first.entry(Same(c)).or_insert(i);
                let mut line = vec![
                    (*c != Const::Null)
                        .then(|| GroundTerm::Literal(oxrdf::Literal::from(id as u64))),
                ];
                for (.., cells) in &columns {
                    line.push(self.cell(&cells[i], list.pos)?);
                }
                rows.push(line);
            }
            drop(first);
            let vars = std::iter::once(row.clone())
                .chain(columns.iter().map(|(_, v, ..)| v.clone()))
                .collect();
            t.join(alg::values(vars, rows));
            if maps < items.len() {
                t.nullable.insert(row.clone());
            }
            let columns: Vec<_> = columns
                .into_iter()
                .map(|(k, v, ty, nullable, _)| (k, v, ty, nullable))
                .collect();
            for (_, v, _, nullable) in &columns {
                if *nullable {
                    t.nullable.insert(v.clone());
                }
            }
            Binding::Row(
                row,
                Arc::new(Rows {
                    values: items,
                    columns,
                }),
            )
        } else {
            return Err(later(list.pos, "UNWIND of maps and other values together"));
        };
        t.scope.push((name.name.clone(), binding));
        Ok(())
    }

    // ----------------------------------------------------------- projections ------

    /// The columns of a projection: `*` first, then the written items.
    fn items(
        &mut self,
        t: &Table,
        body: &Projection,
        with: bool,
    ) -> Result<Vec<(String, Expr, Pos)>> {
        let mut out: Vec<(String, Expr, Pos)> = Vec::new();
        if body.star {
            for (name, _) in t.scope.iter().filter(|(n, _)| !n.starts_with('\0')) {
                out.push((
                    name.clone(),
                    Expr {
                        kind: Kind::Var(name.clone()),
                        pos: body.pos,
                        depth: 1,
                    },
                    body.pos,
                ));
            }
            if out.is_empty() && !with {
                return Err(semantic(
                    body.pos,
                    "NoVariablesInScope",
                    "RETURN * needs a variable in scope",
                ));
            }
        }
        for item in &body.items {
            let name = match (&item.alias, &item.expr.kind) {
                (Some(a), _) => a.name.clone(),
                (None, Kind::Var(v)) => v.clone(),
                (None, _) if with => {
                    return Err(semantic(
                        item.expr.pos,
                        "NoExpressionAlias",
                        "an expression in WITH needs a name. Add AS and a name.",
                    ));
                }
                (None, _) => item.text.clone(),
            };
            if out.iter().any(|(n, ..)| *n == name) {
                return Err(semantic(
                    item.expr.pos,
                    "ColumnNameConflict",
                    format!("two columns have the name '{name}'"),
                ));
            }
            out.push((name, item.expr.clone(), item.expr.pos));
        }
        Ok(out)
    }

    /// Check the grouping of a projection with an aggregate. Beside an aggregate, an
    /// expression can read the grouping keys that are variables or properties, and an
    /// ORDER BY can read the columns too.
    fn grouping(&mut self, t: &Table, body: &Projection) -> Result<()> {
        let items: Vec<&Expr> = body.items.iter().map(|i| &i.expr).collect();
        if !items.iter().any(|e| e.aggregates()) {
            return Ok(());
        }
        let star: Vec<Expr> = if body.star {
            t.scope
                .iter()
                .map(|(n, _)| Expr {
                    kind: Kind::Var(n.clone()),
                    pos: body.pos,
                    depth: 1,
                })
                .collect()
        } else {
            Vec::new()
        };
        let (grouped, mut keys): (Vec<&Expr>, Vec<&Expr>) =
            items.iter().copied().partition(|e| e.aggregates());
        keys.extend(&star);
        let ambiguous = |name: &str, pos: Pos| {
            semantic(
                pos,
                "AmbiguousAggregationExpression",
                format!(
                    "'{name}' stands beside an aggregate, and neither it nor its property is a grouping key of its own"
                ),
            )
        };
        // ORDER BY comes first, since a name in it can be wrong whatever the columns are
        let mut names: HashSet<&str> = HashSet::new();
        for i in &body.items {
            match (&i.alias, &i.expr.kind) {
                (Some(a), _) => names.insert(&a.name),
                (None, Kind::Var(v)) => names.insert(v),
                _ => false,
            };
        }
        let mut calls = Vec::new();
        for e in &grouped {
            outermost_aggregates(e, &mut calls);
        }
        for (e, _) in &body.order {
            if items.contains(&e) || !e.aggregates() {
                continue;
            }
            let mut own = Vec::new();
            outermost_aggregates(e, &mut own);
            for call in own {
                if calls.contains(&call) {
                    continue;
                }
                // an aggregate that is no column sees the columns alone
                for arg in call.children() {
                    if let Some((name, pos)) = self.ungrouped(arg, &keys, &names)? {
                        self.lookup(t, name, pos)?;
                        return Err(expr::out_of_scope(pos, name));
                    }
                }
            }
            let Some((name, pos)) = self.ungrouped(e, &keys, &names)? else {
                continue;
            };
            self.lookup(t, name, pos)?;
            // whether the name stands inside a larger expression that is a key
            let mut whole = false;
            e.walk(&mut |x| {
                if !matches!(x.kind, Kind::Var(_) | Kind::Prop(..)) && keys.contains(&x) {
                    x.walk(&mut |y| {
                        whole |= y.pos == pos
                            && matches!(&y.kind, Kind::Var(v) | Kind::Projection(Var { name: v, .. }, _) if v == name);
                    });
                }
            });
            return Err(if whole {
                ambiguous(name, pos)
            } else {
                expr::out_of_scope(pos, name)
            });
        }
        for e in grouped {
            if let Some((name, pos)) = self.ungrouped(e, &keys, &HashSet::new())? {
                self.lookup(t, name, pos)?;
                return Err(ambiguous(name, pos));
            }
        }
        Ok(())
    }

    fn with(&mut self, t: &mut Table, body: &Projection, filter: Option<&Expr>) -> Result<()> {
        self.grouping(t, body)?;
        let items = self.items(t, body, true)?;
        let skip = self.count(t, body.skip.as_ref(), "SKIP")?.unwrap_or(0);
        let limit = self.count(t, body.limit.as_ref(), "LIMIT")?;
        let grouped = items.iter().any(|(_, e, _)| e.aggregates());
        let mut columns = Scope::new();
        if grouped {
            columns = self.aggregate(t, &items, &body.order)?;
        } else {
            for (name, e, _) in &items {
                let b = self.bind(t, e, name)?;
                columns.push((name.clone(), b));
            }
        }
        if body.distinct {
            self.dedupe(t, &items, &columns);
        }
        // ORDER BY and WHERE see the columns, and the names before the WITH unless a
        // group or DISTINCT has replaced the rows
        t.scope = if grouped || body.distinct {
            columns.clone()
        } else {
            overlay(&t.scope, &columns)
        };
        let order = self.order(t, &body.order, grouped)?;
        if !order.is_empty() {
            t.order = order;
        } else if grouped {
            t.order = Vec::new();
        }
        t.flush();
        if skip > 0 || limit.is_some() {
            self.slice(t, skip as usize, limit.map(|n| n as usize));
        }
        if let Some(f) = filter {
            self.refuse_aggregate(f)?;
            let list: Vec<Expr> = f.conjuncts().into_iter().cloned().collect();
            self.conditions(t, &list)?;
            t.flush();
        }
        t.scope = columns;
        t.subst.clear();
        t.dropped.clear();
        Ok(())
    }

    fn refuse_aggregate(&self, e: &Expr) -> Result<()> {
        if e.aggregates() {
            return Err(semantic(
                e.pos,
                "InvalidAggregation",
                "an aggregate cannot stand in WHERE. Compute it in a WITH before.",
            ));
        }
        Ok(())
    }

    /// Keep the rows `skip..skip + limit` of the table's order, as a sub-select of what
    /// the rest of the query can still name.
    fn slice(&mut self, t: &mut Table, skip: usize, limit: Option<usize>) {
        let keep = distinct_vars(
            t.scope
                .iter()
                .flat_map(|(_, b)| b.vars())
                .chain(t.subst.iter().flat_map(|(_, b)| b.vars()))
                .chain(order_vars(&t.order)),
        );
        let mut inner = std::mem::take(&mut t.pattern);
        if !t.order.is_empty() {
            inner = P::OrderBy {
                inner: Box::new(inner),
                expression: t.order.clone(),
            };
        }
        let keep = if keep.is_empty() {
            // a sub-select has at least one column
            let v = self.var("row");
            inner = alg::extend(inner, &v, alg::boolean(true));
            vec![v]
        } else {
            keep
        };
        let pattern = P::Slice {
            inner: Box::new(alg::project(inner, keep.clone())),
            start: skip,
            length: limit,
        };
        t.restart(pattern, &keep);
    }

    /// DISTINCT over the variables of the columns.
    fn dedupe(&mut self, t: &mut Table, items: &[(String, Expr, Pos)], columns: &Scope) {
        t.flush();
        let mut keep = distinct_vars(columns.iter().flat_map(|(_, b)| b.vars()));
        if keep.is_empty() {
            let v = self.var("row");
            t.extend(&v, alg::boolean(true));
            keep.push(v);
        }
        let inner = std::mem::take(&mut t.pattern);
        t.restart(alg::distinct(alg::project(inner, keep.clone())), &keep);
        t.order = Vec::new();
        t.dropped = t
            .scope
            .iter()
            .map(|(n, _)| n.clone())
            .filter(|n| find(columns, n).is_none())
            .collect();
        t.subst = items
            .iter()
            .zip(columns)
            .map(|((_, e, _), (_, b))| (e.clone(), b.clone()))
            .collect();
    }

    /// The sort keys of `ORDER BY`, null last when ascending and first when descending,
    /// and values of different types in Cypher's order of types (spec F01 §4.3).
    fn order(
        &mut self,
        t: &mut Table,
        keys: &[(Expr, bool)],
        grouped: bool,
    ) -> Result<Vec<OrderExpression>> {
        let mut out = Vec::new();
        for (e, desc) in keys {
            if !grouped {
                self.refuse_order_aggregate(e)?;
            }
            if self.constant(t, e)?.is_some() {
                continue;
            }
            let x = self.expr(t, e)?;
            let v = match x.e {
                E::Variable(v) => v,
                e => {
                    let v = self.var("order");
                    t.extend(&v, e);
                    v
                }
            };
            let direction = |e: E| {
                if *desc {
                    OrderExpression::Desc(e)
                } else {
                    OrderExpression::Asc(e)
                }
            };
            if x.ty.is_open() {
                out.push(direction(E::Coalesce(vec![
                    alg::spk("cypherRank", vec![alg::var(&v)]),
                    alg::integer(9),
                ])));
            } else if !x.some {
                out.push(direction(alg::not(E::Bound(v.clone()))));
            }
            // a list sorts by its elements and not by its text
            out.push(direction(if x.ty.may_be_list() {
                alg::spk("cypherOrder", vec![alg::var(&v)])
            } else {
                alg::var(&v)
            }));
        }
        Ok(out)
    }

    fn refuse_order_aggregate(&self, e: &Expr) -> Result<()> {
        if e.aggregates() {
            return Err(semantic(
                e.pos,
                "InvalidAggregation",
                "ORDER BY can hold an aggregate only after a projection with one",
            ));
        }
        Ok(())
    }

    /// Give an expression a binding, computing it into a variable where it has none.
    fn bind(&mut self, t: &mut Table, e: &Expr, name: &str) -> Result<Binding> {
        if let Some((_, b)) = t.subst.iter().find(|(x, _)| x == e) {
            return Ok(b.clone());
        }
        if let Some(c) = self.constant(t, e)? {
            // each projection can nest the last one's value once more
            c.size(&mut self.meter)?;
            return Ok(Binding::Const(c));
        }
        match &e.kind {
            Kind::Var(v) => {
                let b = self.lookup(t, v, e.pos)?;
                self.copied(b, &mut 0, 0)?;
                return Ok(b.clone());
            }
            Kind::Map(m) => {
                let mut out = Vec::new();
                for (k, e) in m {
                    let b = self.bind(t, e, &k.text)?;
                    out.push((k.text.clone(), b));
                }
                return Ok(Binding::Map(out));
            }
            _ => {}
        }
        let x = self.expr(t, e)?;
        let v = match x.e {
            E::Variable(v) => v,
            e => {
                let v = self.var(name);
                t.extend(&v, e);
                if !x.some {
                    t.nullable.insert(v.clone());
                }
                v
            }
        };
        Ok(match x.ty {
            Ty::Node => Binding::Node(v),
            ty => Binding::Cell(v, ty),
        })
    }

    /// Group the table and compute the aggregates of the items and the sort keys.
    /// Returns the columns; the table's scope keeps the names that are grouping keys.
    fn aggregate(
        &mut self,
        t: &mut Table,
        items: &[(String, Expr, Pos)],
        order: &[(Expr, bool)],
    ) -> Result<Scope> {
        let mut keys: Vec<(Expr, Binding)> = Vec::new();
        let mut eval = Scope::new();
        for (name, e, _) in items.iter().filter(|(_, e, _)| !e.aggregates()) {
            let b = self.bind(t, e, name)?;
            if let Kind::Var(v) = &e.kind {
                eval.push((v.clone(), b.clone()));
            }
            keys.push((e.clone(), b));
        }
        let mut calls: Vec<&Expr> = Vec::new();
        for e in items
            .iter()
            .map(|(_, e, _)| e)
            .chain(order.iter().map(|(e, _)| e))
        {
            outermost_aggregates(e, &mut calls);
        }
        let mut aggregates = Vec::new();
        let mut results = Vec::new();
        let mut ordered = false;
        for call in calls {
            if results.iter().any(|(e, _): &(Expr, Ex)| e == call) {
                continue;
            }
            let x = self.aggregate_call(t, call, &mut aggregates)?;
            ordered |= matches!(&call.kind, Kind::Call { name, .. } if name == "collect");
            results.push((call.clone(), x));
        }
        t.flush();
        let mut inner = std::mem::take(&mut t.pattern);
        if ordered && !t.order.is_empty() {
            inner = P::OrderBy {
                inner: Box::new(inner),
                expression: std::mem::take(&mut t.order),
            };
        }
        let group: Vec<Variable> = distinct_vars(keys.iter().flat_map(|(_, b)| b.vars()));
        let keep: Vec<Variable> = group
            .iter()
            .cloned()
            .chain(aggregates.iter().map(|(v, _)| v.clone()))
            .collect();
        t.restart(
            P::Group {
                inner: Box::new(inner),
                variables: group,
                aggregates,
            },
            &keep,
        );
        t.order = Vec::new();
        t.dropped = t
            .scope
            .iter()
            .map(|(n, _)| n.clone())
            .filter(|n| find(&eval, n).is_none())
            .collect();
        t.scope = eval;
        t.subst = keys;
        for (e, x) in results {
            let v = match x.e {
                E::Variable(v) => v,
                e => {
                    let v = self.var("agg");
                    t.extend(&v, e);
                    v
                }
            };
            if !x.some {
                t.nullable.insert(v.clone());
            }
            t.subst.push((e, Binding::Cell(v, x.ty)));
        }
        let mut columns = Scope::new();
        for (name, e, _) in items {
            let b = self.bind(t, e, name)?;
            columns.push((name.clone(), b));
        }
        Ok(columns)
    }

    /// The aggregates of the algebra that one Cypher aggregate needs, and its value over
    /// their results.
    fn aggregate_call(
        &mut self,
        t: &mut Table,
        call: &Expr,
        out: &mut Vec<(Variable, AggregateExpression)>,
    ) -> Result<Ex> {
        let (name, distinct, args) = match &call.kind {
            Kind::CountStar => {
                let v = self.var("count");
                out.push((
                    v.clone(),
                    AggregateExpression::CountSolutions { distinct: false },
                ));
                return Ok(Ex::new(alg::var(&v), Ty::Int, true));
            }
            Kind::Call {
                name,
                distinct,
                args,
            } => (name.as_str(), *distinct, args),
            _ => unreachable!("only aggregates are collected"),
        };
        if name.starts_with("percentile") {
            return Err(later(call.pos, "percentileCont and percentileDisc"));
        }
        let [arg] = args.as_slice() else {
            return Err(semantic(
                call.pos,
                "InvalidNumberOfArguments",
                format!("{name}() takes one argument"),
            ));
        };
        if arg.aggregates() {
            return Err(semantic(
                arg.pos,
                "NestedAggregation",
                "an aggregate cannot hold another aggregate",
            ));
        }
        if arg.volatile() {
            return Err(semantic(
                arg.pos,
                "NonConstantExpression",
                "an aggregate cannot hold rand()",
            ));
        }
        let x = self.expr(t, arg)?;
        let mut add = |c: &mut Self, f: AggregateFunction, e: E| {
            let v = c.var(name);
            out.push((v.clone(), alg::aggregate(f, e, distinct)));
            alg::var(&v)
        };
        let numbers = |x: &Ex| {
            if x.ty.is_number() || x.ty.is_open() || x.ty == Ty::Null {
                return Ok(());
            }
            Err(semantic(
                arg.pos,
                "InvalidArgumentType",
                format!("{name}() needs numbers"),
            ))
        };
        Ok(match name {
            "count" => Ex::new(add(self, AggregateFunction::Count, x.e), Ty::Int, true),
            "sum" => {
                numbers(&x)?;
                let ty = if x.ty == Ty::Int { Ty::Int } else { Ty::Any };
                let e = E::Coalesce(vec![x.e, alg::integer(0)]);
                Ex::new(add(self, AggregateFunction::Sum, e), ty, false)
            }
            "avg" => {
                numbers(&x)?;
                let zero = E::Coalesce(vec![x.e.clone(), alg::integer(0)]);
                let sum = add(self, AggregateFunction::Sum, zero);
                let count = add(self, AggregateFunction::Count, x.e);
                let mean = E::Divide(Box::new(sum), Box::new(count.clone()));
                Ex::new(
                    alg::iff(alg::equal(count, alg::integer(0)), alg::null(), mean),
                    Ty::Float,
                    false,
                )
            }
            "min" | "max" => {
                let one_type = x.ty.is_number() || x.ty.is_string() || x.ty == Ty::Bool;
                let f = match (name, one_type) {
                    ("min", true) => AggregateFunction::Min,
                    ("max", true) => AggregateFunction::Max,
                    ("min", false) => alg::engine_aggregate(cypher::MIN),
                    _ => alg::engine_aggregate(cypher::MAX),
                };
                let ty = if x.ty == Ty::Null { Ty::Any } else { x.ty };
                Ex::new(add(self, f, x.e), ty, false)
            }
            "stdev" | "stdevp" => {
                numbers(&x)?;
                let iri = if name == "stdev" {
                    cypher::STDEV
                } else {
                    cypher::STDEVP
                };
                Ex::new(add(self, alg::engine_aggregate(iri), x.e), Ty::Float, false)
            }
            _ => Ex::new(
                add(self, alg::engine_aggregate(cypher::COLLECT), x.e),
                Ty::List,
                true,
            ),
        })
    }

    #[allow(clippy::type_complexity)]
    fn returning(
        &mut self,
        t: &mut Table,
        body: &Projection,
        dedupe: bool,
    ) -> Result<(Vec<(String, Pos)>, Vec<Shape>)> {
        self.grouping(t, body)?;
        let items = self.items(t, body, false)?;
        let skip = self.count(t, body.skip.as_ref(), "SKIP")?.unwrap_or(0) as usize;
        let limit = self
            .count(t, body.limit.as_ref(), "LIMIT")?
            .map(|n| n as usize);
        let grouped = items.iter().any(|(_, e, _)| e.aggregates());
        // the variables that the returned rows compute after ORDER BY and LIMIT
        let mut post: Vec<(Variable, E)> = Vec::new();
        let mut shapes = Vec::new();
        if grouped || body.distinct {
            let columns = if grouped {
                self.aggregate(t, &items, &body.order)?
            } else {
                let mut columns = Scope::new();
                for (name, e, _) in &items {
                    let b = self.bind(t, e, name)?;
                    columns.push((name.clone(), b));
                }
                columns
            };
            if body.distinct {
                self.dedupe(t, &items, &columns);
            }
            t.scope = columns.clone();
            t.order = self.order(t, &body.order, grouped)?;
            for (name, b) in &columns {
                shapes.push(self.shape_binding(b, name, &mut post));
            }
        } else {
            let mut columns = Scope::new();
            for (name, e, _) in &items {
                let sorted = body.order.iter().any(|(o, _)| {
                    let mut hit = false;
                    o.walk(&mut |x| hit |= x == e || matches!(&x.kind, Kind::Var(v) if v == name));
                    hit
                });
                if sorted || matches!(e.kind, Kind::Var(_)) {
                    let b = self.bind(t, e, name)?;
                    shapes.push(self.shape_binding(&b, name, &mut post));
                    columns.push((name.clone(), b));
                } else {
                    let s = self.shape(t, e, name, dedupe, &mut post)?;
                    shapes.push(s);
                }
            }
            t.scope = overlay(&t.scope, &columns);
            t.subst = items
                .iter()
                .filter_map(|(n, e, _)| find(&columns, n).map(|b| (e.clone(), b.clone())))
                .collect();
            let order = self.order(t, &body.order, false)?;
            if !order.is_empty() {
                t.order = order;
            }
        }
        t.flush();
        let sliced = skip > 0 || limit.is_some();
        if !sliced {
            for (v, e) in std::mem::take(&mut post) {
                t.extend(&v, e);
            }
        }
        if !t.order.is_empty() {
            let inner = std::mem::take(&mut t.pattern);
            t.pattern = P::OrderBy {
                inner: Box::new(inner),
                expression: std::mem::take(&mut t.order),
            };
        }
        if sliced {
            let inner = std::mem::take(&mut t.pattern);
            // the slice of a sub-select, so that what follows is computed for its rows
            let made: HashSet<&Variable> = post.iter().map(|(v, _)| v).collect();
            let mut keep: Vec<Variable> = shapes
                .iter()
                .flat_map(Shape::vars)
                .filter(|v| !made.contains(v))
                .collect();
            for (_, e) in &post {
                expression_vars(e, &mut keep);
            }
            let mut keep = distinct_vars(keep);
            let inner = if keep.is_empty() {
                let v = self.var("row");
                keep.push(v.clone());
                alg::extend(inner, &v, alg::boolean(true))
            } else {
                inner
            };
            t.pattern = P::Slice {
                inner: Box::new(alg::project(inner, keep)),
                start: skip,
                length: limit,
            };
        }
        for (v, e) in post {
            t.extend(&v, e);
        }
        let fields = items.into_iter().map(|(n, _, p)| (n, p)).collect();
        Ok((fields, shapes))
    }

    /// `SKIP` or `LIMIT`.
    fn count(&mut self, t: &Table, e: Option<&Expr>, clause: &str) -> Result<Option<u64>> {
        let Some(e) = e else { return Ok(None) };
        let mut variable = false;
        e.walk(&mut |x| {
            variable |= matches!(
                x.kind,
                Kind::Var(_) | Kind::Pattern(_) | Kind::Projection(..)
            )
        });
        if variable || e.aggregates() {
            return Err(semantic(
                e.pos,
                "NonConstantExpression",
                format!("{clause} needs a constant or a parameter"),
            ));
        }
        let fail = |detail: &'static str, message: String| -> Result<Option<u64>> {
            let mut d = Diagnostic::new(
                if matches!(e.kind, Kind::Param(_)) {
                    Code::Parameter
                } else {
                    Code::Semantic
                },
                detail,
                message,
            )
            .at(e.pos);
            d.kind = "SyntaxError";
            Err(d.into())
        };
        match self.number(t, e)? {
            Some((n, true)) if n >= 0.0 => Ok(Some(n as u64)),
            Some((_, true)) => fail(
                "NegativeIntegerArgument",
                format!("{clause} cannot be negative"),
            ),
            _ => fail("InvalidArgumentType", format!("{clause} needs an integer")),
        }
    }

    /// Evaluate a constant number, and say whether it is an integer.
    fn number(&mut self, t: &Table, e: &Expr) -> Result<Option<(f64, bool)>> {
        if let Some(c) = self.constant(t, e)? {
            return Ok(match c {
                Const::Int(n) => n.parse::<f64>().ok().map(|n| (n, true)),
                Const::Float(x) => Some((x, false)),
                _ => None,
            });
        }
        Ok(match &e.kind {
            Kind::Neg(a) => self.number(t, a)?.map(|(x, i)| (-x, i)),
            Kind::Binary(op, a, b) => {
                let (Some((x, i)), Some((y, j))) = (self.number(t, a)?, self.number(t, b)?) else {
                    return Ok(None);
                };
                let int = i && j;
                match op {
                    Op::Add => Some((x + y, int)),
                    Op::Sub => Some((x - y, int)),
                    Op::Mul => Some((x * y, int)),
                    Op::Div if int && y == 0.0 => None,
                    Op::Div if int => Some(((x / y).trunc(), true)),
                    Op::Div => Some((x / y, false)),
                    Op::Mod if int && y == 0.0 => None,
                    Op::Mod => Some((x % y, int)),
                    Op::Pow => Some((x.powf(y), false)),
                    _ => None,
                }
            }
            Kind::Call { name, args, .. } => {
                let arg = |c: &mut Self| match args.as_slice() {
                    [a] => c.number(t, a),
                    _ => Ok(None),
                };
                match name.as_str() {
                    "tointeger" => arg(self)?.map(|(x, _)| (x.trunc(), true)),
                    "tofloat" => arg(self)?.map(|(x, _)| (x, false)),
                    "ceil" => arg(self)?.map(|(x, _)| (x.ceil(), false)),
                    "floor" => arg(self)?.map(|(x, _)| (x.floor(), false)),
                    "round" => arg(self)?.map(|(x, _)| ((x + 0.5).floor(), false)),
                    "abs" => arg(self)?.map(|(x, i)| (x.abs(), i)),
                    // a fresh number each time the query runs
                    "rand" if args.is_empty() => {
                        let nanos = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.subsec_nanos());
                        Some((f64::from(nanos) / 1e9, false))
                    }
                    _ => None,
                }
            }
            _ => None,
        })
    }

    // ---------------------------------------------------------------- shapes ------

    fn shape_binding(&mut self, b: &Binding, name: &str, post: &mut Vec<(Variable, E)>) -> Shape {
        match b {
            Binding::Node(v) | Binding::Cell(v, _) => Shape::Cell(v.clone()),
            Binding::Const(c) => Shape::Const(c.clone()),
            Binding::Row(v, rows) => Shape::Row(v.clone(), rows.clone()),
            Binding::Map(m) => Shape::Map(
                None,
                m.iter()
                    .map(|(k, b)| Entry::Key(k.clone(), self.shape_binding(b, k, post)))
                    .collect(),
            ),
            Binding::Rel(r) => {
                let v = self.var(name);
                post.push((v.clone(), r.identity()));
                Shape::Cell(v)
            }
            Binding::Path(p) => {
                let v = self.var(name);
                post.push((v.clone(), path(p)));
                Shape::Path(v)
            }
        }
    }

    /// The shape of an expression of the final `RETURN`. With `flat`, the part of a
    /// distinct `UNION`, every value must be in the row.
    fn shape(
        &mut self,
        t: &mut Table,
        e: &Expr,
        name: &str,
        flat: bool,
        post: &mut Vec<(Variable, E)>,
    ) -> Result<Shape> {
        if let Some(c) = self.constant(t, e)? {
            return Ok(Shape::Const(c));
        }
        match &e.kind {
            Kind::Var(v) => {
                let b = self.lookup(t, v, e.pos)?;
                self.copied(b, &mut 0, 0)?;
                let b = b.clone();
                return Ok(self.shape_binding(&b, name, post));
            }
            Kind::Prop(base, key) if !flat => {
                if let Some(owner) = self.entity(t, base)? {
                    let Some(subject) = owner.subject() else {
                        return Ok(Shape::Const(Const::Null));
                    };
                    let subject = subject.clone();
                    let Some(iri) = self.resolve(Role::Key, key)? else {
                        return Ok(Shape::Const(Const::Null));
                    };
                    let read = t.props.iter().any(|((v, p), _)| *v == subject && *p == iri);
                    if !read {
                        return Ok(Shape::Late {
                            subject,
                            key: iri,
                            pos: e.pos,
                            text: owner_text(base, key),
                        });
                    }
                }
            }
            Kind::List(items) => {
                let mut out = Vec::new();
                for i in items {
                    out.push(self.shape(t, i, name, flat, post)?);
                }
                return Ok(Shape::List(out));
            }
            Kind::Map(m) => {
                let mut out = Vec::new();
                for (k, e) in m {
                    let s = self.shape(t, e, &k.text, flat, post)?;
                    out.push(Entry::Key(k.text.clone(), s));
                }
                return Ok(Shape::Map(None, out));
            }
            Kind::Projection(base, entries) => {
                return self.map_projection(t, e, base, entries, flat, post);
            }
            Kind::Call { name: f, args, .. } => match (f.as_str(), args.as_slice()) {
                ("labels" | "keys" | "properties", [arg]) if !flat || f == "properties" => {
                    match self.entity(t, arg)? {
                        // without reifiers the keys are the empty list, an expression
                        Some(Entity::Rel(r)) if f == "keys" && r.r.is_none() => {}
                        Some(owner) => return self.whole(f, &owner, e.pos, flat),
                        None => {}
                    }
                    // the properties of a map are its entries
                    if f == "properties" && matches!(arg.kind, Kind::Map(_) | Kind::Projection(..))
                    {
                        return self.shape(t, arg, name, flat, post);
                    }
                }
                ("split", [a, b]) => {
                    if flat {
                        return Err(later(e.pos, "split() in a part of a distinct UNION"));
                    }
                    let a = self.shape_text(t, a, name, post)?;
                    let b = self.shape_text(t, b, name, post)?;
                    return Ok(Shape::Split(Box::new(a), Box::new(b)));
                }
                _ => {}
            },
            _ => {}
        }
        let x = self.expr(t, e)?;
        Ok(match x.e {
            E::Variable(v) => Shape::Cell(v),
            e => {
                let v = self.var(name);
                post.push((v.clone(), e));
                Shape::Cell(v)
            }
        })
    }

    /// An argument of `split()`, which must be a string.
    fn shape_text(
        &mut self,
        t: &mut Table,
        e: &Expr,
        name: &str,
        post: &mut Vec<(Variable, E)>,
    ) -> Result<Shape> {
        let x = self.expr(t, e)?;
        let x = self.text(x, e.pos)?;
        let v = self.var(name);
        post.push((v.clone(), x));
        Ok(Shape::Cell(v))
    }

    fn whole(&mut self, f: &str, owner: &Entity, pos: Pos, flat: bool) -> Result<Shape> {
        if flat {
            return Err(later(pos, "properties() in a part of a distinct UNION"));
        }
        Ok(match (f, owner) {
            ("labels", Entity::Node(v)) => Shape::Labels(v.clone()),
            ("labels", Entity::Rel(_)) => {
                return Err(semantic(
                    pos,
                    "InvalidArgumentType",
                    "labels() needs a node",
                ));
            }
            (_, Entity::Node(v)) => {
                let (subject, owner) = (v.clone(), v.clone());
                if f == "keys" {
                    Shape::Keys { subject, owner }
                } else {
                    Shape::Properties { subject, owner }
                }
            }
            (_, Entity::Rel(r)) => {
                let owner = r.presence();
                // without reifiers in the view, no relationship has properties
                let subject = r.r.clone();
                match (subject, f) {
                    (Some(subject), "keys") => Shape::Keys { subject, owner },
                    (Some(subject), _) => Shape::Properties { subject, owner },
                    (None, _) => Shape::Map(Some(owner), Vec::new()),
                }
            }
        })
    }

    fn map_projection(
        &mut self,
        t: &mut Table,
        e: &Expr,
        base: &Var,
        entries: &[Projected],
        flat: bool,
        post: &mut Vec<(Variable, E)>,
    ) -> Result<Shape> {
        let owner = Expr {
            kind: Kind::Var(base.name.clone()),
            pos: base.pos,
            depth: 1,
        };
        let entity = self.entity(t, &owner)?;
        let mut out = Vec::new();
        for p in entries {
            match p {
                Projected::Property(name) => {
                    let read = Expr {
                        kind: Kind::Prop(Box::new(owner.clone()), name.clone()),
                        pos: name.pos,
                        depth: 2,
                    };
                    let s = self.shape(t, &read, &name.text, flat, post)?;
                    out.push(Entry::Key(name.text.clone(), s));
                }
                Projected::All => match &entity {
                    Some(_) if flat => {
                        return Err(later(e.pos, "`.*` in a part of a distinct UNION"));
                    }
                    Some(x) => {
                        if let Some(v) = x.subject() {
                            out.push(Entry::All(v.clone()));
                        }
                    }
                    None => return Err(later(e.pos, "`.*` of a map")),
                },
                Projected::Entry(k, e) => {
                    let s = self.shape(t, e, &k.text, flat, post)?;
                    out.push(Entry::Key(k.text.clone(), s));
                }
                Projected::Variable(v) => {
                    let b = self.lookup(t, &v.name, v.pos)?;
                    self.copied(b, &mut 0, 0)?;
                    let b = b.clone();
                    let s = self.shape_binding(&b, &v.name, post);
                    out.push(Entry::Key(v.name.clone(), s));
                }
            }
        }
        let guard = match (&entity, self.lookup(t, &base.name, base.pos)?) {
            (Some(Entity::Node(v)), _) => Some(v.clone()),
            (Some(Entity::Rel(r)), _) => Some(r.presence()),
            (None, Binding::Map(_) | Binding::Const(Const::Map(_))) => None,
            (None, Binding::Row(v, _)) => Some(v.clone()),
            (None, Binding::Const(Const::Null)) => return Ok(Shape::Const(Const::Null)),
            _ => {
                return Err(semantic(
                    base.pos,
                    "InvalidArgumentType",
                    "a map projection needs a node, a relationship or a map",
                ));
            }
        };
        Ok(Shape::Map(guard, out))
    }

    // ---------------------------------------------------------------- finish ------

    fn finish(mut self, parts: Vec<Branch>, query: &Query) -> Result<Plan> {
        let fields: Vec<String> = parts
            .first()
            .map(|p| p.fields.iter().map(|(n, _)| n.clone()).collect())
            .unwrap_or_default();
        for p in &parts {
            if p.fields.len() != fields.len()
                || p.fields.iter().zip(&fields).any(|((a, _), b)| a != b)
            {
                let pos = p.fields.first().map_or(Pos::default(), |(_, p)| *p);
                return Err(semantic(
                    pos,
                    "DifferentColumnsInUnion",
                    "the parts of a UNION must return the same column names in one order",
                ));
            }
        }
        if let Some(d) = self.refused.take() {
            return Err(d.into());
        }
        let mut seen = Seen::default();
        for p in &parts {
            for s in &p.shapes {
                self.returned(s, &mut seen, 0)?;
            }
        }
        let distinct = parts.len() > 1 && !query.all;
        let mut shapes: Vec<Vec<Shape>> = Vec::new();
        let mut pattern: Option<P> = None;
        let mut columns: Vec<Variable> = Vec::new();
        let mut part = None;
        let aligned = parts.len() < 2 || parts[1..].iter().all(|p| alike(&parts[0], p));
        if distinct && !aligned {
            // one cell per column makes rows of different shapes comparable
            let flat = parts.iter().all(|p| {
                p.shapes
                    .iter()
                    .all(|s| matches!(s, Shape::Cell(_) | Shape::Path(_) | Shape::Const(_)))
            });
            if !flat {
                let pos = parts[0].fields.first().map_or(Pos::default(), |(_, p)| *p);
                return Err(later(
                    pos,
                    "a distinct UNION of maps or lists with different structures",
                ));
            }
        }
        if parts.len() == 1 {
            for mut p in parts {
                columns = distinct_vars(p.shapes.iter().flat_map(Shape::vars));
                if columns.is_empty() {
                    let v = self.var("row");
                    p.table.extend(&v, alg::boolean(true));
                    columns.push(v);
                }
                pattern = Some(p.table.pattern);
                shapes.push(p.shapes);
            }
        } else if aligned || distinct {
            // the parts share their columns
            let cells = !aligned;
            // a column is one of paths only when every part returns a path there
            let paths: Vec<bool> = (0..fields.len())
                .map(|i| {
                    parts
                        .iter()
                        .all(|p| matches!(p.shapes.get(i), Some(Shape::Path(_))))
                })
                .collect();
            for mut p in parts {
                if cells {
                    for ((s, name), path) in p.shapes.iter_mut().zip(&fields).zip(&paths) {
                        if let (Shape::Path(v), false) = (&*s, *path) {
                            *s = Shape::Cell(v.clone());
                        }
                        if let Shape::Const(c) = s {
                            self.embed_constant(c)?;
                            let e = match c {
                                Const::Null => alg::null(),
                                c => match c.literal() {
                                    Some(l) => E::Literal(l),
                                    None => {
                                        return Err(later(
                                            Pos::default(),
                                            "a map in a distinct UNION",
                                        ));
                                    }
                                },
                            };
                            let v = self.var(name);
                            p.table.extend(&v, e);
                            *s = Shape::Cell(v);
                        }
                    }
                }
                let own: Vec<Variable> = p.shapes.iter().flat_map(Shape::vars).collect();
                let first = shapes.is_empty();
                if first {
                    for v in &own {
                        let c = self.var(&format!("{}_u", v.as_str()));
                        columns.push(c);
                    }
                    if own.is_empty() {
                        columns.push(self.var("row"));
                    }
                }
                let mut table = p.table;
                for (c, v) in columns.iter().zip(&own) {
                    table.extend(c, alg::var(v));
                }
                if own.is_empty() {
                    table.extend(&columns[0], alg::boolean(true));
                }
                if first {
                    let mut names = columns.iter();
                    let renamed = p
                        .shapes
                        .iter()
                        .map(|s| rename(s, &mut || names.next().cloned()))
                        .collect();
                    shapes.push(renamed);
                }
                let one = alg::project(table.pattern, columns.clone());
                pattern = Some(match pattern.take() {
                    None => one,
                    Some(p) => alg::union(p, one),
                });
            }
        } else {
            // each part keeps its own columns, and its number says which to read
            let number = self.var("part");
            columns.push(number.clone());
            for (i, p) in parts.into_iter().enumerate() {
                let mut table = p.table;
                table.extend(&number, alg::integer(i as i64));
                let mut own = vec![number.clone()];
                own.extend(p.shapes.iter().flat_map(Shape::vars));
                let own = distinct_vars(own);
                columns.extend(own.iter().skip(1).cloned());
                let one = alg::project(table.pattern, own);
                pattern = Some(match pattern.take() {
                    None => one,
                    Some(p) => alg::union(p, one),
                });
                shapes.push(p.shapes);
            }
            part = Some(number);
        }
        let mut pattern = alg::project(pattern.unwrap_or_default(), columns);
        if distinct {
            pattern = alg::distinct(pattern);
        }
        Ok(Plan {
            fields,
            shapes,
            part,
            query: select(pattern),
            seeds: self.seeds,
            checks: self.checks,
            notifications: self.notes,
            _held: self.meter,
        })
    }
}

pub(crate) fn select(pattern: P) -> Algebra {
    Algebra::Select {
        dataset: None,
        pattern,
        base_iri: None,
    }
}

/// `n.key` as the query writes it, for messages.
fn owner_text(base: &Expr, key: &Name) -> String {
    match &base.kind {
        Kind::Var(v) => format!("{v}.{}", key.text),
        _ => format!("the property {}", key.text),
    }
}

/// The term of a value in a `VALUES` block, or `None` for null.
fn ground(c: &Const, pos: Pos) -> Result<Option<GroundTerm>> {
    match c {
        Const::Null => Ok(None),
        c => match c.literal() {
            Some(l) => Ok(Some(GroundTerm::Literal(l))),
            None => Err(later(pos, "a map inside a list value")),
        },
    }
}

/// The list value of a path.
fn path(segments: &[Segment]) -> E {
    alg::spk(
        "cypherPath",
        segments
            .iter()
            .map(|s| match s {
                Segment::Node(v) | Segment::Steps(v) => alg::var(v),
                Segment::Rel(r) => r.identity(),
            })
            .collect(),
    )
}

/// Whether a projection gives the same answer however often a row occurs.
fn hides_multiplicity(p: &Projection) -> bool {
    if p.distinct && !p.items.iter().any(|i| i.expr.aggregates()) {
        return true;
    }
    let mut calls = Vec::new();
    for i in &p.items {
        outermost_aggregates(&i.expr, &mut calls);
    }
    !calls.is_empty()
        && calls.iter().all(|c| {
            matches!(&c.kind, Kind::Call { name, distinct, .. }
                if *distinct || matches!(name.as_str(), "min" | "max"))
        })
}

fn outermost_aggregates<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
    if e.is_aggregate() {
        out.push(e);
        return;
    }
    for c in e.children() {
        outermost_aggregates(c, out);
    }
}

/// The variables an expression of the compiler reads, outside of patterns.
fn expression_vars(e: &E, out: &mut Vec<Variable>) {
    match e {
        E::NamedNode(_) | E::Literal(_) => {}
        E::Variable(v) | E::Bound(v) => out.push(v.clone()),
        E::Or(a, b)
        | E::And(a, b)
        | E::Equal(a, b)
        | E::SameTerm(a, b)
        | E::Greater(a, b)
        | E::GreaterOrEqual(a, b)
        | E::Less(a, b)
        | E::LessOrEqual(a, b)
        | E::Add(a, b)
        | E::Subtract(a, b)
        | E::Multiply(a, b)
        | E::Divide(a, b) => {
            expression_vars(a, out);
            expression_vars(b, out);
        }
        E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => expression_vars(a, out),
        E::In(a, l) => {
            expression_vars(a, out);
            l.iter().for_each(|e| expression_vars(e, out));
        }
        E::Coalesce(l) | E::FunctionCall(_, l) => l.iter().for_each(|e| expression_vars(e, out)),
        E::If(a, b, c) => {
            expression_vars(a, out);
            expression_vars(b, out);
            expression_vars(c, out);
        }
        // the row's variables that a pattern names are the correlated ones
        E::Exists(p) => pattern_vars(p, out),
    }
}

/// Every variable of a pattern predicate, its filters included.
fn pattern_vars(p: &P, out: &mut Vec<Variable>) {
    p.on_in_scope_variable(|v| out.push(v.clone()));
    match p {
        P::Filter { expr, inner } => {
            expression_vars(expr, out);
            pattern_vars(inner, out);
        }
        P::Join { left, right } | P::Union { left, right } => {
            pattern_vars(left, out);
            pattern_vars(right, out);
        }
        P::LeftJoin {
            left,
            right,
            expression,
        } => {
            pattern_vars(left, out);
            pattern_vars(right, out);
            if let Some(e) = expression {
                expression_vars(e, out);
            }
        }
        P::Extend {
            inner, expression, ..
        } => {
            expression_vars(expression, out);
            pattern_vars(inner, out);
        }
        _ => {}
    }
}

/// Whether two parts have the same shapes, apart from their variables.
fn alike(a: &Branch, b: &Branch) -> bool {
    fn same(a: &Shape, b: &Shape) -> bool {
        match (a, b) {
            (Shape::Const(x), Shape::Const(y)) => x == y,
            (Shape::Cell(_), Shape::Cell(_))
            | (Shape::Path(_), Shape::Path(_))
            | (Shape::Labels(_), Shape::Labels(_)) => true,
            (Shape::Keys { .. }, Shape::Keys { .. })
            | (Shape::Properties { .. }, Shape::Properties { .. }) => true,
            (Shape::Late { key: x, .. }, Shape::Late { key: y, .. }) => x == y,
            (Shape::Split(a, b), Shape::Split(c, d)) => same(a, c) && same(b, d),
            (Shape::List(x), Shape::List(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b))
            }
            (Shape::Map(g, x), Shape::Map(h, y)) => {
                g.is_some() == h.is_some()
                    && x.len() == y.len()
                    && x.iter().zip(y).all(|(a, b)| match (a, b) {
                        (Entry::Key(k, a), Entry::Key(l, b)) => k == l && same(a, b),
                        (Entry::All(_), Entry::All(_)) => true,
                        _ => false,
                    })
            }
            _ => false,
        }
    }
    a.shapes.iter().zip(&b.shapes).all(|(a, b)| same(a, b))
}

/// The shape with each variable replaced by the next one, in the order of
/// [`Shape::vars`].
fn rename(s: &Shape, next: &mut dyn FnMut() -> Option<Variable>) -> Shape {
    let mut take = |v: &Variable| next().unwrap_or_else(|| v.clone());
    match s {
        Shape::Const(c) => Shape::Const(c.clone()),
        Shape::Cell(v) => Shape::Cell(take(v)),
        Shape::Path(v) => Shape::Path(take(v)),
        Shape::Labels(v) => Shape::Labels(take(v)),
        Shape::Row(v, r) => Shape::Row(take(v), r.clone()),
        Shape::Late {
            subject,
            key,
            pos,
            text,
        } => Shape::Late {
            subject: take(subject),
            key: key.clone(),
            pos: *pos,
            text: text.clone(),
        },
        Shape::Properties { subject, owner } => Shape::Properties {
            subject: take(subject),
            owner: take(owner),
        },
        Shape::Keys { subject, owner } => Shape::Keys {
            subject: take(subject),
            owner: take(owner),
        },
        Shape::Split(a, b) => {
            let a = rename(a, next);
            Shape::Split(Box::new(a), Box::new(rename(b, next)))
        }
        Shape::List(l) => Shape::List(l.iter().map(|s| rename(s, next)).collect()),
        Shape::Map(g, m) => {
            let guard = g.as_ref().map(&mut take);
            let entries = m
                .iter()
                .map(|e| match e {
                    Entry::Key(k, s) => Entry::Key(k.clone(), rename(s, next)),
                    Entry::All(v) => Entry::All(next().unwrap_or_else(|| v.clone())),
                })
                .collect();
            Shape::Map(guard, entries)
        }
    }
}

/// A node or a relationship that an expression names.
pub(crate) enum Entity {
    Node(Variable),
    Rel(Rel),
}

impl Entity {
    /// The resource that holds the properties.
    fn subject(&self) -> Option<&Variable> {
        match self {
            Entity::Node(v) => Some(v),
            Entity::Rel(r) => r.r.as_ref(),
        }
    }
}

impl Rel {
    /// A variable that is unbound exactly when the relationship is null. A relationship
    /// of an OPTIONAL MATCH to a node bound before has its type in a variable.
    fn presence(&self) -> Variable {
        match &self.t {
            Type::Var(t) => t.clone(),
            Type::Const(_) => self.o.clone(),
        }
    }
}

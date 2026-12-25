//! Mutations: `createT`, `updateT` and `deleteT` of each mapped object type, on the graph
//! that [`Config::write_graph`](crate::Config::write_graph) names.
//!
//! A request is parsed, validated and planned before anything is locked. Its root fields
//! then run in order in one write transaction. Each one reads the state the fields before
//! it left, with the caller's view, so what it checks holds when it commits. The
//! transaction commits once, through the store's write guards, or not at all. The
//! selections are answered from the snapshot of that commit.

use crate::algebra;
use crate::config::WriteGraph;
use crate::error::{Code, GqlError};
use crate::mapping::{FieldMap, Mapping, Target};
use crate::plan::{self, Plan, Planner};
use crate::scalars::{Scalar, id_growth, id_of, input_term, parse_id};
use crate::{Compiled, Options, Outcome, Request, Response};
use apollo_compiler::collections::{HashSet, IndexSet};
use apollo_compiler::executable::Operation;
use apollo_compiler::response::JsonMap;
use apollo_compiler::validation::Valid;
use apollo_compiler::{ExecutableDocument, Name};
use oxrdf::{GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term};
use serde_json::{Map, Value as J, json};
use sparkles_core::access::GraphAccess;
use sparkles_core::commit::{CommitKind, Receipt};
use sparkles_core::guard::WriteOptions;
use sparkles_core::guard::config::INFERRED_GRAPH;
use sparkles_core::id::{self, Id};
use sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI;
use sparkles_core::sparql::output::term_bytes;
use sparkles_core::sparql::pool::PoolGrant;
use sparkles_core::sparql::{QueryOptions, QueryResult};
use sparkles_core::store::{Snapshot, Store, WriteTxn, parse_bnode_label};
use sparkles_core::{Budget, BudgetKind, Error};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Instant;

/// The items a loop handles between two looks at the request's deadline and cancellation.
const POLL: usize = 256;

/// Why a mutation did not commit.
enum Failure {
    /// the request is at fault, and the response says how
    Request(GqlError),
    /// the store refused the write, or ended a dry run
    Engine(Error),
}

impl From<GqlError> for Failure {
    fn from(e: GqlError) -> Self {
        Failure::Request(e)
    }
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Failure::Engine(e)
    }
}

fn poll(i: usize, w: &WriteOptions) -> sparkles_core::Result<()> {
    if i.is_multiple_of(POLL) {
        w.check()
    } else {
        Ok(())
    }
}

/// The memory a request holds outside its queries, which have accounts of their own. It
/// counts against the same limit and the same grant.
struct Memory {
    grant: Option<Arc<PoolGrant>>,
    limit: Option<u64>,
    held: Cell<u64>,
}

impl Memory {
    fn new(o: &QueryOptions) -> Memory {
        Memory {
            grant: o.grant.clone(),
            limit: o.max_memory_bytes,
            held: Cell::new(0),
        }
    }

    fn hold(&self) -> Held<'_> {
        Held {
            memory: self,
            bytes: Cell::new(0),
        }
    }
}

/// A part of a request's memory, given back on drop.
struct Held<'a> {
    memory: &'a Memory,
    bytes: Cell<u64>,
}

impl Held<'_> {
    /// Charge `bytes` before they are allocated.
    fn add(&self, bytes: u64) -> sparkles_core::Result<()> {
        let m = self.memory;
        let requested = m.held.get().saturating_add(bytes);
        if let Some(limit) = m.limit
            && requested > limit
        {
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::Memory,
                limit,
                requested,
            }));
        }
        if let Some(g) = &m.grant {
            g.charge(bytes)?;
        }
        m.held.set(requested);
        self.bytes.set(self.bytes.get() + bytes);
        Ok(())
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let bytes = self.bytes.get();
        self.memory.held.set(self.memory.held.get() - bytes);
        if let Some(g) = &self.memory.grant {
            g.release(bytes);
        }
    }
}

/// The charge of a term in a set or a quad: its text, and its slot with room to grow.
fn size(t: &Term) -> u64 {
    term_bytes(t)
        .unwrap_or(u64::MAX)
        .saturating_add(2 * size_of::<Term>() as u64)
}

/// Distinct values in the order of the input.
type Values = IndexSet<Term>;

/// The position of a stored value among the values of an input, none of which is a
/// triple term. A triple term is not hashed, since it can nest deeply.
fn position(values: &Values, t: &Term) -> Option<usize> {
    if matches!(t, Term::Triple(_)) {
        return None;
    }
    values.get_index_of(t)
}

/// What an input asks of one field.
enum Op {
    /// The field's values become these (none: they are removed).
    Set(Values),
    /// No value is in both.
    Edit { add: Values, remove: Values },
}

struct Change {
    field: FieldMap,
    op: Op,
}

impl Change {
    fn added(&self) -> &Values {
        match &self.op {
            Op::Set(v) => v,
            Op::Edit { add, .. } => add,
        }
    }

    /// Whether the change can remove a value.
    fn may_remove(&self) -> bool {
        match &self.op {
            Op::Set(_) => true,
            Op::Edit { remove, .. } => !remove.is_empty(),
        }
    }

    /// Whether the change removes the stored value `t`.
    fn removes(&self, t: &Term) -> bool {
        match &self.op {
            Op::Edit { remove, .. } => position(remove, t).is_some(),
            Op::Set(v) if position(v, t).is_some() => false,
            // one value per language: the others stay
            Op::Set(v) if self.field.target == Target::Scalar(Scalar::LangString) => {
                match (v.first(), self.field.list) {
                    (Some(new), false) => match (language(new), language(t)) {
                        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                        (a, b) => a == b,
                    },
                    _ => true,
                }
            }
            Op::Set(_) => true,
        }
    }
}

enum Action {
    Create(Vec<Change>),
    Update(Vec<Change>),
    Delete,
}

/// One root field.
struct Step {
    /// the response key
    path: String,
    location: Option<(usize, usize)>,
    ty: String,
    id: Term,
    action: Action,
}

impl Step {
    fn fail(&self, e: GqlError) -> GqlError {
        let mut e = e.at(self.location);
        e.path = vec![self.path.clone().into()];
        e
    }
}

/// Add what `f` knows about the request to an error it is at fault for.
fn blame(e: Failure, f: impl FnOnce(GqlError) -> GqlError) -> Failure {
    match e {
        Failure::Request(e) => Failure::Request(f(e)),
        e => e,
    }
}

fn bad(m: impl Into<String>) -> GqlError {
    GqlError::new(Code::BadUserInput, m)
}

fn text<'j>(o: &'j Map<String, J>, k: &str) -> Option<&'j str> {
    o.get(k).and_then(J::as_str)
}

/// A literal with a language tag, and a base direction when one is given.
fn tagged(value: &str, language: &str, direction: Option<&str>) -> Result<Term, String> {
    let l = match direction {
        None => Literal::new_language_tagged_literal(value, language),
        Some(d) => {
            let d = match d {
                "ltr" => oxrdf::BaseDirection::Ltr,
                "rtl" => oxrdf::BaseDirection::Rtl,
                _ => return Err(format!("direction is ltr or rtl, not '{d}'")),
            };
            Literal::new_directional_language_tagged_literal(value, language, d)
        }
    };
    l.map(Term::Literal)
        .map_err(|e| format!("'{language}' is not a language tag: {e}"))
}

/// The term of a `LangStringInput` or of a literal `RDFTermInput`.
fn literal(o: &Map<String, J>) -> Result<Term, String> {
    let value = text(o, "value").unwrap_or_default();
    let (language, direction) = (text(o, "language"), text(o, "direction"));
    let datatype = text(o, "datatype");
    if let Some(l) = language {
        if datatype.is_some_and(|d| {
            let local = d.strip_prefix(crate::scalars::RDF);
            local
                != Some(if direction.is_some() {
                    "dirLangString"
                } else {
                    "langString"
                })
        }) {
            return Err("a literal with a language takes no other datatype".into());
        }
        return tagged(value, l, direction);
    }
    if direction.is_some() {
        return Err("a direction needs a language".into());
    }
    let Some(d) = datatype else {
        return Ok(Literal::new_simple_literal(value).into());
    };
    let d = NamedNode::new(d).map_err(|e| format!("datatype '{d}' is not an IRI: {e}"))?;
    if matches!(
        d.as_str().strip_prefix(crate::scalars::RDF),
        Some("langString" | "dirLangString")
    ) {
        return Err(format!("a literal of {d} needs a language"));
    }
    let l = Literal::new_typed_literal(value, d);
    if sparkles_core::xsd::is_valid(&l) {
        Ok(l.into())
    } else {
        Err(format!("{l} is ill-formed for its datatype"))
    }
}

/// The term an input value stands for in a field.
fn term(m: &Mapping, f: &FieldMap, v: &J) -> Result<Term, String> {
    let string = || v.as_str().ok_or_else(|| format!("{v} is not a string"));
    let object = || {
        v.as_object()
            .ok_or_else(|| format!("{v} is not an input object"))
    };
    match &f.target {
        Target::Enum(e) => {
            let name = string()?;
            m.enum_(e)
                .and_then(|e| e.iri(name))
                .map(|i| i.clone().into())
                .ok_or_else(|| format!("{name} is not a value of {e}"))
        }
        Target::Object(_) => parse_id(string()?, &m.prefixes),
        Target::Scalar(Scalar::LangString) => literal(object()?),
        Target::Scalar(Scalar::RdfTerm) => {
            let o = object()?;
            let value = text(o, "value").unwrap_or_default();
            match text(o, "kind").unwrap_or_default() {
                "LITERAL" => literal(o),
                kind @ ("IRI" | "BLANK_NODE") => match parse_id(value, &m.prefixes)? {
                    t if t.is_named_node() == (kind == "IRI") => Ok(t),
                    t => Err(format!("{t} is not of kind {kind}")),
                },
                k => Err(format!("kind is IRI, BLANK_NODE or LITERAL, not '{k}'")),
            }
        }
        Target::Scalar(s) => match input_term(v, *s, &m.prefixes)? {
            Term::BlankNode(b) if *s == Scalar::Iri => Err(format!("{b} is not an IRI")),
            t => Ok(t),
        },
    }
}

/// The changes an input object asks for, charged to `held`.
fn changes(
    m: &Mapping,
    ty: &str,
    input: &Map<String, J>,
    create: bool,
    w: &WriteOptions,
    held: &Held<'_>,
) -> Result<Vec<Change>, Failure> {
    let mut out: Vec<Change> = Vec::new();
    let fields: HashMap<&str, &FieldMap> = m
        .ty(ty)
        .map(|t| t.fields.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|f| (f.name.as_str(), f))
        .collect();
    // the field that changes a predicate in a direction
    let mut changed: HashMap<(&NamedNode, bool), &str> = HashMap::new();
    for (name, v) in input {
        // `id` of a create is the node itself
        let Some(&f) = fields.get(name.as_str()) else {
            continue;
        };
        if v.is_null() && create {
            continue;
        }
        let terms = |v: &J| -> Result<Values, Failure> {
            let mut out = Values::default();
            for (i, v) in algebra::items(v).iter().enumerate() {
                poll(i, w)?;
                // the term exists before it is known to be a new one
                let room = held.memory.hold();
                let text = plan::json_size(v) + algebra::term_growth(m, &f.target, v);
                room.add(text + 2 * size_of::<Term>() as u64)?;
                let t = term(m, f, v).map_err(|e| bad(format!("{ty}.{name}: {e}")))?;
                if !out.contains(&t) {
                    held.add(size(&t))?;
                    out.insert(t);
                }
            }
            Ok(out)
        };
        let op = if v.is_null() {
            if f.non_null && !f.list {
                return Err(bad(format!(
                    "{ty}.{name} is non-null, so its value cannot be removed"
                ))
                .into());
            }
            Op::Set(Values::default())
        } else if f.list && !create {
            let part = |k: &str| v.get(k).filter(|p| !p.is_null()).map(terms).transpose();
            match (part("set")?, part("add")?, part("remove")?) {
                (Some(set), None, None) => Op::Set(set),
                (Some(_), ..) => {
                    return Err(bad(format!(
                        "{ty}.{name}: set replaces every value, so it takes no add or remove"
                    ))
                    .into());
                }
                (None, add, remove) => {
                    let (add, remove) = (add.unwrap_or_default(), remove.unwrap_or_default());
                    for (i, t) in add.iter().enumerate() {
                        poll(i, w)?;
                        if remove.contains(t) {
                            return Err(
                                bad(format!("{ty}.{name}: {t} is both added and removed")).into()
                            );
                        }
                    }
                    Op::Edit { add, remove }
                }
            }
        } else if !f.list && v.is_array() {
            // a custom scalar passes validation with a value of any shape
            return Err(bad(format!("{ty}.{name} takes one value, not a list")).into());
        } else {
            Op::Set(terms(v)?)
        };
        if let Some(other) = changed.insert((&f.predicate, f.inverse), &f.name) {
            return Err(bad(format!(
                "{ty}.{name} and {ty}.{other} map the same predicate, so one request field can change only one of them"
            ))
            .into());
        }
        out.push(Change {
            field: f.clone(),
            op,
        });
    }
    Ok(out)
}

/// The steps of a mutation and the plan of their selections, with their charges.
struct Prepared<'a> {
    steps: Vec<Step>,
    steps_held: Held<'a>,
    plan: Plan,
    plan_held: Held<'a>,
}

/// Prepare a mutation. Nothing has run yet.
fn prepare<'a>(
    c: &Compiled,
    doc: &Valid<ExecutableDocument>,
    op: &Operation,
    vars: &Valid<JsonMap>,
    limits: plan::Limits,
    w: &WriteOptions,
    memory: &'a Memory,
) -> Result<Prepared<'a>, Failure> {
    let m = &c.mapping;
    let steps_held = memory.hold();
    let plan_held = memory.hold();
    // copies are charged one by one, so the charges also mark the time to poll
    let asked = Cell::new(0);
    let admit = |held: &Held<'_>, bytes: u64| -> sparkles_core::Result<()> {
        let i = asked.get();
        asked.set(i + 1);
        poll(i, w)?;
        held.add(bytes)
    };
    // the planner reports GraphQL errors, so the engine's own error is kept beside them
    let stopped: Cell<Option<Error>> = Cell::new(None);
    let plan_charge = |bytes: u64| {
        admit(&plan_held, bytes).map_err(|e| {
            stopped.set(Some(e));
            Error::Cancelled
        })
    };
    let mut planner = Planner::new(c, doc, vars, limits);
    planner.charge = &plan_charge;
    let mut steps: Vec<Step> = Vec::new();
    for (rkey, fields) in planner.root_fields("Mutation", op) {
        let rkey: &Name = rkey;
        let f = fields[0];
        let name = f.name.as_str();
        if name.starts_with("__") {
            continue;
        }
        let object = |verb: &str| {
            name.strip_prefix(verb)
                .and_then(|t| m.ty(t))
                .filter(|t| !t.interface)
        };
        let location = plan::location(f, doc);
        let fail = |e: GqlError| {
            let mut e = e.at(location);
            e.path = vec![rkey.as_str().into()];
            e
        };
        if steps.len() >= limits.max_groups {
            return Err(fail(
                GqlError::new(
                    Code::TooComplex,
                    format!("a request makes at most {} mutations", limits.max_groups),
                )
                .with("limit", limits.max_groups),
            )
            .into());
        }
        let args_held = memory.hold();
        let args = plan::arguments(f, vars, &|bytes| admit(&args_held, bytes))?;
        let input = || {
            args.get("input")
                .and_then(J::as_object)
                .ok_or_else(|| fail(bad("input is missing")))
        };
        // an `ID` may also be an integer, which names no node
        let id = |v: Option<&J>| -> Result<Option<Term>, Failure> {
            match v {
                None | Some(J::Null) => Ok(None),
                Some(J::String(s)) => {
                    // the step, the plan and the answer to a delete each have a copy
                    let text = s.len() as u64 + id_growth(s, &m.prefixes);
                    steps_held.add(4 * (text + 2 * size_of::<Term>() as u64))?;
                    Ok(Some(parse_id(s, &m.prefixes).map_err(|e| fail(bad(e)))?))
                }
                Some(v) => Err(fail(bad(format!("{v} is not an id, which is a string"))).into()),
            }
        };
        let (ty, id, action) = if let Some(t) = object("create") {
            let input = input()?;
            let id = match id(input.get("id"))? {
                Some(Term::BlankNode(_)) => {
                    return Err(fail(bad(
                        "a new node's id is an IRI, since the server labels blank nodes",
                    ))
                    .into());
                }
                Some(t) => t,
                None => {
                    NamedNode::new_unchecked(format!("urn:uuid:{}", uuid::Uuid::new_v4())).into()
                }
            };
            let changes =
                changes(m, &t.name, input, true, w, &steps_held).map_err(|e| blame(e, fail))?;
            let action = Action::Create(changes);
            (t, id, action)
        } else if let Some(t) = object("update") {
            let id = id(args.get("id"))?.ok_or_else(|| fail(bad("id is missing")))?;
            let changes =
                changes(m, &t.name, input()?, false, w, &steps_held).map_err(|e| blame(e, fail))?;
            let action = Action::Update(changes);
            (t, id, action)
        } else if let Some(t) = object("delete") {
            let id = id(args.get("id"))?.ok_or_else(|| fail(bad("id is missing")))?;
            (t, id, Action::Delete)
        } else {
            return Err(fail(GqlError::new(Code::Internal, format!("no mutation {name}"))).into());
        };
        match action {
            Action::Delete => planner.deleted(f, id_of(&id).unwrap_or_default()),
            _ => planner
                .lookup(rkey, &fields, &ty.name, id.clone())
                .map_err(|e| match stopped.take() {
                    Some(stop) => Failure::Engine(stop),
                    None => e.into(),
                })?,
        }
        steps.push(Step {
            path: rkey.to_string(),
            location,
            ty: ty.name.clone(),
            id,
            action,
        });
    }
    let plan = planner.finish();
    if plan.commit.is_some() {
        return Err(GqlError::new(
            Code::CursorInvalid,
            "a mutation's selections are answered from the commit it makes, so they take no after or before",
        )
        .into());
    }
    Ok(Prepared {
        steps,
        steps_held,
        plan,
        plan_held,
    })
}

/// The quads a step removes and adds, with their charge.
struct Edits<'a> {
    delete: Vec<[Id; 4]>,
    insert: Vec<Quad>,
    held: Held<'a>,
}

impl Edits<'_> {
    fn delete(&mut self, q: [Id; 4]) -> sparkles_core::Result<()> {
        // twice its size, since the list grows by doubling
        self.held.add(2 * size_of::<[Id; 4]>() as u64)?;
        self.delete.push(q);
        Ok(())
    }
}

/// What the steps read and write with.
struct Writer<'a> {
    c: &'a Compiled,
    graph: WriteGraph,
    /// the write graph's name in a query
    graph_iri: NamedNode,
    /// reads the data graph
    data: QueryOptions,
    /// reads the asserted graphs of the data graph
    asserted: QueryOptions,
    /// reads named graphs
    named: QueryOptions,
    w: &'a WriteOptions,
    memory: &'a Memory,
}

fn read(
    snap: &Arc<Snapshot>,
    q: &algebra::NodeRead,
    opts: &QueryOptions,
) -> sparkles_core::Result<QueryResult> {
    let mut o = opts.clone();
    o.initial_bindings = q.bindings.clone();
    sparkles_core::sparql::execute_query(snap.clone(), &q.query, &o, 0.0)
}

/// Decode the values of a result with one column, one at a time. Each decoding looks at
/// the query's deadline and cancellation.
fn each_value(
    r: &QueryResult,
    mut each: impl FnMut(Id, &Term) -> sparkles_core::Result<()>,
) -> sparkles_core::Result<()> {
    for i in 0..r.table().len() {
        let id = r.table().get(i, 0)?;
        if let Some(t) = r.term(id)? {
            each(id, t.as_term())?;
        }
    }
    Ok(())
}

fn node(t: &Term) -> Result<NamedOrBlankNode, GqlError> {
    match t {
        Term::NamedNode(n) => Ok(n.clone().into()),
        Term::BlankNode(b) => Ok(b.clone().into()),
        t => Err(bad(format!("{t} is not a node"))),
    }
}

fn language(t: &Term) -> Option<&str> {
    match t {
        Term::Literal(l) => l.language(),
        _ => None,
    }
}

fn lookup(txn: &WriteTxn<'_>, t: &Term) -> Option<Id> {
    match t {
        Term::BlankNode(b) => parse_bnode_label(b.as_str()),
        t => id::inline_id(t).or_else(|| txn.lookup_key(&id::term_key(t))),
    }
}

impl<'a> Writer<'a> {
    /// The first of `ids` that the caller does not see as a node of type `ty` (a mapped
    /// type, an interface, a union or `Node`).
    fn missing<'t>(
        &self,
        snap: &Arc<Snapshot>,
        ty: &str,
        ids: &[&'t Term],
    ) -> sparkles_core::Result<Option<&'t Term>> {
        let m = &self.c.mapping;
        let types = m.possible_types(ty);
        // the query has a copy of each id
        let held = self.memory.hold();
        for (i, t) in ids.iter().enumerate() {
            poll(i, self.w)?;
            held.add(size(t))?;
        }
        let q = algebra::nodes_of(m, &types, ty == "Node", ids);
        let r = read(snap, &q, &self.data)?;
        let mut left: HashSet<&Term> = ids.iter().copied().collect();
        each_value(&r, |_, t| {
            // a triple term is no node
            if !matches!(t, Term::Triple(_)) {
                left.remove(t);
            }
            Ok(())
        })?;
        Ok(ids.iter().copied().find(|t| left.contains(*t)))
    }

    /// Refuse links to nodes that are not of the field's type. A missing node and a hidden
    /// one give the same error.
    fn check_links(
        &self,
        snap: &Arc<Snapshot>,
        step: &Step,
        changes: &[Change],
    ) -> Result<(), Failure> {
        for ch in changes {
            let added = ch.added();
            let (target, wanted): (&str, Vec<&Term>) = match &ch.field.target {
                Target::Object(t) => {
                    // a node may link to itself while it is created
                    let own = matches!(step.action, Action::Create(_))
                        && (t == "Node" || self.c.mapping.possible_types(t).contains(&step.ty));
                    (t, added.iter().filter(|a| !own || **a != step.id).collect())
                }
                // a blank node is written only when the caller sees it
                _ => ("Node", added.iter().filter(|a| a.is_blank_node()).collect()),
            };
            if wanted.is_empty() {
                continue;
            }
            if let Some(t) = self.missing(snap, target, &wanted)? {
                let id = id_of(t).unwrap_or_default();
                return Err(step
                    .fail(
                        GqlError::new(
                            Code::NotFound,
                            format!("{}.{}: there is no {target} {id}", step.ty, ch.field.name),
                        )
                        .with("node", id),
                    )
                    .into());
            }
        }
        Ok(())
    }

    /// Add the quad of a value to what a step inserts.
    fn insert(
        &self,
        edits: &mut Edits<'_>,
        step: &Step,
        f: &FieldMap,
        value: &Term,
    ) -> Result<(), Failure> {
        let ends = size(&step.id).saturating_add(size(value));
        edits.held.add(self.quad_size(ends, f.predicate.as_str()))?;
        edits.insert.push(self.quad(step, f, value)?);
        Ok(())
    }

    fn graph_name(&self) -> GraphName {
        match &self.graph {
            WriteGraph::Default => GraphName::DefaultGraph,
            WriteGraph::Named(n) => GraphName::NamedNode(n.clone()),
        }
    }

    /// The charge of a quad of the write graph whose subject and object take `ends`.
    fn quad_size(&self, ends: u64, predicate: &str) -> u64 {
        let graph = match &self.graph {
            WriteGraph::Default => 0,
            WriteGraph::Named(n) => n.as_str().len(),
        };
        // twice its slot, since the list grows by doubling
        let rest = predicate.len() + graph + 2 * size_of::<Quad>();
        ends.saturating_add(rest as u64)
    }

    fn quad(&self, step: &Step, f: &FieldMap, value: &Term) -> Result<Quad, GqlError> {
        let graph = self.graph_name();
        Ok(if f.inverse {
            Quad::new(node(value)?, f.predicate.clone(), step.id.clone(), graph)
        } else {
            Quad::new(node(&step.id)?, f.predicate.clone(), value.clone(), graph)
        })
    }

    fn graph_id(&self, txn: &WriteTxn<'_>) -> Option<Id> {
        match &self.graph {
            WriteGraph::Default => Some(Id::DEFAULT_GRAPH),
            WriteGraph::Named(n) => txn.lookup_key(&id::iri_key(n.as_str())),
        }
    }

    /// The edits of one field of a node that exists.
    fn change(
        &self,
        txn: &WriteTxn<'_>,
        snap: &Arc<Snapshot>,
        step: &Step,
        ch: &Change,
        edits: &mut Edits<'_>,
    ) -> Result<(), Failure> {
        let f = &ch.field;
        let add = ch.added();
        let replaces_text = f.target == Target::Scalar(Scalar::String)
            && matches!(&ch.op, Op::Set(v) if !v.is_empty());
        let held = self.memory.hold();
        held.add(add.len() as u64)?;
        // the added values that are there already
        let mut present = vec![false; add.len()];
        let mut gone: Vec<Id> = Vec::new();
        let mut has_language = false;
        let q = algebra::field_of(Some(&self.graph_iri), &step.id, f);
        let r = read(snap, &q, &self.named)?;
        each_value(&r, |id, t| {
            has_language |= language(t).is_some();
            if let Some(i) = position(add, t) {
                present[i] = true;
            }
            if ch.removes(t) {
                held.add(2 * size_of::<Id>() as u64)?;
                gone.push(id);
            }
            Ok(())
        })?;
        drop(r);
        if replaces_text && has_language {
            return Err(step
                .fail(bad(format!(
                    "{}.{}: the field has values with a language tag, which a String would replace; map the field as LangString, or remove its values with null first",
                    step.ty, f.name
                )))
                .into());
        }
        if !gone.is_empty() {
            let ids = (
                lookup(txn, &step.id),
                txn.lookup_key(&id::iri_key(f.predicate.as_str())),
                self.graph_id(txn),
            );
            let (Some(n), Some(p), Some(g)) = ids else {
                return Err(Error::Corrupt("a stored quad has no term ids".into()).into());
            };
            for (i, v) in gone.into_iter().enumerate() {
                poll(i, self.w)?;
                edits.delete(if f.inverse {
                    [v, p, n, g]
                } else {
                    [n, p, v, g]
                })?;
            }
        }
        for (i, t) in add.iter().enumerate() {
            poll(i, self.w)?;
            if !present[i] {
                self.insert(edits, step, f, t)?;
            }
        }
        Ok(())
    }

    /// Refuse a step whose removed values the data graph still has. Its graphs are read
    /// merged, so a value of the write graph can also be in another one, which only the
    /// state after the removal shows.
    fn check_removed(
        &self,
        txn: &WriteTxn<'_>,
        step: &Step,
        changes: &[Change],
    ) -> Result<(), Failure> {
        let snap = Arc::new(txn.view());
        for ch in changes.iter().filter(|ch| ch.may_remove()) {
            let q = algebra::field_of(None, &step.id, &ch.field);
            let r = read(&snap, &q, &self.asserted)?;
            let mut left = false;
            each_value(&r, |_, t| {
                left |= ch.removes(t);
                Ok(())
            })?;
            if left {
                return Err(step
                    .fail(GqlError::new(
                        Code::Conflict,
                        format!(
                            "{}.{}: a value to remove is in a graph that mutations do not change",
                            step.ty, ch.field.name
                        ),
                    ))
                    .into());
            }
        }
        Ok(())
    }

    /// What a step changes in the state `txn` holds. No snapshot of that state outlives
    /// the call.
    fn edits(&self, txn: &WriteTxn<'_>, step: &Step) -> Result<Edits<'a>, Failure> {
        let snap = Arc::new(txn.view());
        let mut edits = Edits {
            delete: Vec::new(),
            insert: Vec::new(),
            held: self.memory.hold(),
        };
        let not_found = || {
            let id = id_of(&step.id).unwrap_or_default();
            step.fail(
                GqlError::new(Code::NotFound, format!("there is no {} {id}", step.ty))
                    .with("node", id),
            )
        };
        let exists = || -> Result<(), Failure> {
            match self.missing(&snap, &step.ty, &[&step.id])? {
                Some(_) => Err(not_found().into()),
                None => Ok(()),
            }
        };
        match &step.action {
            Action::Create(changes) => {
                let q = algebra::has_triples(&step.id);
                if !read(&snap, &q, &self.data)?.table().is_empty() {
                    let id = id_of(&step.id).unwrap_or_default();
                    return Err(step
                        .fail(
                            GqlError::new(
                                Code::AlreadyExists,
                                format!("{id} already has triples; change it with an update"),
                            )
                            .with("node", id),
                        )
                        .into());
                }
                self.check_links(&snap, step, changes)?;
                if let Some(t) = self.c.mapping.ty(&step.ty) {
                    let ends = size(&step.id).saturating_add(t.class.as_str().len() as u64);
                    edits
                        .held
                        .add(self.quad_size(ends, crate::scalars::RDF_TYPE))?;
                    edits.insert.push(Quad::new(
                        node(&step.id)?,
                        NamedNode::new_unchecked(crate::scalars::RDF_TYPE),
                        t.class.clone(),
                        self.graph_name(),
                    ));
                }
                for ch in changes {
                    for (i, t) in ch.added().iter().enumerate() {
                        poll(i, self.w)?;
                        self.insert(&mut edits, step, &ch.field, t)?;
                    }
                }
            }
            Action::Update(changes) => {
                exists()?;
                self.check_links(&snap, step, changes)?;
                for ch in changes {
                    self.change(txn, &snap, step, ch, &mut edits)?;
                }
            }
            Action::Delete => {
                exists()?;
                for incoming in [false, true] {
                    let q = algebra::triples_of(&self.graph_iri, &step.id, incoming);
                    let found = read(&snap, &q, &self.named)?;
                    let found = found.table();
                    if found.is_empty() {
                        continue;
                    }
                    let (Some(n), Some(g)) = (lookup(txn, &step.id), self.graph_id(txn)) else {
                        return Err(Error::Corrupt("a stored quad has no term ids".into()).into());
                    };
                    // the ids are enough, so no value is decoded
                    for i in 0..found.len() {
                        poll(i, self.w)?;
                        let (p, v) = (found.get(i, 0)?, found.get(i, 1)?);
                        edits.delete(if incoming { [v, p, n, g] } else { [n, p, v, g] })?;
                    }
                }
            }
        }
        Ok(edits)
    }

    fn step(&self, txn: &mut WriteTxn<'_>, step: &Step) -> Result<(), Failure> {
        let edits = self.edits(txn, step)?;
        for (i, q) in edits.delete.iter().enumerate() {
            poll(i, self.w)?;
            txn.delete(*q)?;
        }
        let mut labels = HashMap::new();
        for (i, q) in edits.insert.iter().enumerate() {
            poll(i, self.w)?;
            // a blank node is one the store has, never a new one
            let subject = match &q.subject {
                NamedOrBlankNode::BlankNode(b) => Some(b),
                NamedOrBlankNode::NamedNode(_) => None,
            };
            let object = match &q.object {
                Term::BlankNode(b) => Some(b),
                _ => None,
            };
            for b in subject.into_iter().chain(object) {
                let id = parse_bnode_label(b.as_str())
                    .filter(|id| txn.bnode_allocated(*id))
                    .ok_or_else(|| step.fail(bad(format!("{b} is not a stored blank node"))))?;
                labels.insert(b.as_str().to_string(), id);
            }
            let ids = txn.encode_quad(q, &mut labels)?;
            txn.insert(ids)?;
        }
        drop(edits);
        if !self.c.config.reads_other_graphs() {
            return Ok(());
        }
        if let Action::Update(changes) = &step.action {
            self.check_removed(txn, step, changes)?;
        }
        if matches!(step.action, Action::Delete) {
            let snap = Arc::new(txn.view());
            if self.missing(&snap, &step.ty, &[&step.id])?.is_none() {
                return Err(step
                    .fail(GqlError::new(
                        Code::Conflict,
                        format!(
                            "{} is also a member of {} in a graph that mutations do not change",
                            id_of(&step.id).unwrap_or_default(),
                            step.ty
                        ),
                    ))
                    .into());
            }
        }
        Ok(())
    }
}

/// The options of the reads inside the transaction: the request's, with the view its
/// writes have and without the providers that need a published state.
fn txn_options(base: &QueryOptions, w: &WriteOptions, work: &Arc<AtomicU64>) -> QueryOptions {
    QueryOptions {
        graphs: w.graphs.clone(),
        timeout: None,
        deadline: w.deadline,
        cancel: w.cancel.clone(),
        cancellation: w.cancellation.clone(),
        reasoning: None,
        views: None,
        rdfs: None,
        no_cache: true,
        work: Some(work.clone()),
        ..base.clone()
    }
}

fn write(
    c: &Compiled,
    store: &Store,
    graph: WriteGraph,
    steps: &[Step],
    reads: &QueryOptions,
    w: &WriteOptions,
    memory: &Memory,
) -> Result<(Receipt, Arc<Snapshot>), Failure> {
    let data = c.data_options(reads);
    let mut asserted = data.clone();
    asserted.default_graph_extra.clear();
    asserted.default_graph_uris.retain(|g| g != INFERRED_GRAPH);
    let mut named = asserted.clone();
    named.default_graph_uris.clear();
    let graph_iri = match &graph {
        WriteGraph::Default => NamedNode::new_unchecked(DEFAULT_GRAPH_IRI),
        WriteGraph::Named(n) => n.clone(),
    };
    // decided before the writer lock, as for the graphs an update names
    if let Some(access) = &w.graphs {
        // a change is computed from the values the caller sees
        if !access.read.allows_iri(graph_iri.as_str()) {
            return Err(Error::NotPermitted(
                "read access to the graph that mutations change required".into(),
            )
            .into());
        }
        if !access.writable_iri(graph_iri.as_str()) {
            return Err(GraphAccess::refused_iri(graph_iri.as_str()).into());
        }
    }
    let writer = Writer {
        c,
        graph,
        graph_iri,
        data,
        asserted,
        named,
        w,
        memory,
    };
    let mut txn = store.pattern_writer(CommitKind::Update, w.clone())?;
    let run = steps
        .iter()
        .try_for_each(|s| {
            w.check()?;
            writer.step(&mut txn, s)
        })
        .and_then(|()| Ok(w.check()?));
    if let Err(e) = run {
        let discard = txn.discard_terms();
        drop(txn);
        discard?;
        // a refusal that rests on data waits until the state it saw is durable
        return Err(match e {
            Failure::Engine(e) => Failure::Engine(store.after_refusal(e, Some(w))),
            Failure::Request(e) => {
                match store.after_refusal(Error::Conflict(String::new()), Some(w)) {
                    Error::Conflict(_) => Failure::Request(e),
                    e => Failure::Engine(e),
                }
            }
        });
    }
    Ok(txn.commit_with_snapshot()?)
}

/// Run a mutation as one write of `store`, with the caller's options of the write and,
/// in `opts`, of the reads. Its selections are answered from the commit it makes.
///
/// A request at fault gives a response with its errors. `Err` is the store's refusal of
/// the write, such as [`Error::Rejected`] or [`Error::PreconditionFailed`], and
/// [`Error::DryRun`] ends a dry run. Nothing is committed in either case. An error in a
/// selection comes after the commit, so its response still has the receipt.
///
/// The reads that decide the changes and those of the selections share one count of rows
/// and one deadline, which also limits the write: that of `write_opts`, or without it the
/// timeout of `opts.query`, and in either case no later than the deadline of `opts.query`.
pub fn mutate(
    c: &Compiled,
    store: &Store,
    req: &Request,
    opts: &Options,
    mut write_opts: WriteOptions,
) -> sparkles_core::Result<Response> {
    let mut resp = Response::new(req);
    let refuse = |mut resp: Response, e: GqlError| {
        resp.outcome = Outcome::of(e.code);
        resp.body = json!({ "errors": [e.to_json()] });
        Ok(resp)
    };
    let started = Instant::now();
    write_opts.deadline = write_opts
        .deadline
        .or_else(|| opts.query.timeout.and_then(|t| started.checked_add(t)))
        .into_iter()
        .chain(opts.query.deadline)
        .min();
    let work = Arc::new(AtomicU64::new(0));
    let memory = Memory::new(&opts.query);
    // the variables are converted from a copy, and the converted ones are kept
    let vars_held = memory.hold();
    let limits = opts.limits.with(&c.config.limits);
    let graph = c.config.write_graph()?;
    let checked = (|| -> Result<_, Failure> {
        crate::admit_document(c, opts)?;
        let doc = c.parse_document(&req.query, req.operation_name.as_deref(), opts.get)?;
        let op = crate::operation(&doc, req)?;
        let Some(graph) = graph.filter(|_| op.is_mutation()) else {
            return Err(
                GqlError::new(Code::ValidationFailed, "the operation is not a mutation").into(),
            );
        };
        if graph == WriteGraph::Default
            && opts
                .query
                .union_default_graph
                .unwrap_or_else(|| store.snapshot().union_default_graph)
        {
            return Err(bad(
                "queries of this dataset read the union of its named graphs as the default graph, which mutations cannot change; set dataGraph to \"union\" and mutations.graph to a named graph",
            )
            .into());
        }
        if opts.at.is_some() {
            return Err(bad("a mutation changes the head, so it takes no at").into());
        }
        let size = plan::object_size(&req.variables);
        vars_held.add(size)?;
        let copy = memory.hold();
        copy.add(size)?;
        let vars = crate::variables(c, &doc, op, req, opts)?;
        drop(copy);
        let parsed = started.elapsed();
        plan::check_arguments(c, &doc, op, &vars)?;
        let prepared = prepare(c, &doc, op, &vars, limits, &write_opts, &memory)?;
        Ok((doc.clone(), graph, vars, prepared, parsed))
    })();
    let (doc, graph, vars, prepared, parsed) = match checked {
        Ok(p) => p,
        Err(Failure::Request(e)) => return refuse(resp, e),
        Err(Failure::Engine(e)) => return Err(e),
    };
    let Prepared {
        steps,
        steps_held,
        plan,
        plan_held: _plan_held,
    } = prepared;
    let planned = started.elapsed();
    let reads = txn_options(&opts.query, &write_opts, &work);
    let (receipt, snap) = match write(c, store, graph, &steps, &reads, &write_opts, &memory) {
        Ok(done) => done,
        Err(Failure::Request(e)) => return refuse(resp, e),
        Err(Failure::Engine(e)) => return Err(e),
    };
    drop(steps);
    drop(steps_held);
    resp.commit = Some(receipt.commit.seq);
    let ext = json!({ "receipt": serde_json::to_value(&receipt).unwrap_or(J::Null) });
    resp.receipt = Some(receipt);
    let read = crate::operation(&doc, req).and_then(|op| {
        let times = crate::Times {
            parsed,
            planned,
            deadline: write_opts.deadline,
            work,
        };
        crate::answer(
            c, &doc, op, &vars, &plan, snap, opts, times, &ext, &mut resp,
        )
    });
    if let Err(e) = read {
        let mut ext = ext;
        ext["commit"] = resp.commit.into();
        resp.outcome = Outcome::Executed;
        resp.body = json!({
            "errors": [e.to_json()],
            "data": null,
            "extensions": { "sparkles": ext },
        });
    }
    Ok(resp)
}

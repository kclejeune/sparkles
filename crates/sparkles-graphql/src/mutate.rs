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
use crate::scalars::{Scalar, id_of, input_term, parse_id};
use crate::{Compiled, Options, Outcome, Request, Response};
use apollo_compiler::executable::Operation;
use apollo_compiler::response::JsonMap;
use apollo_compiler::validation::Valid;
use apollo_compiler::{ExecutableDocument, Name};
use oxrdf::{GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term};
use serde_json::{Map, Value as J, json};
use sparkles_core::Error;
use sparkles_core::commit::{CommitKind, Receipt};
use sparkles_core::guard::WriteOptions;
use sparkles_core::guard::config::INFERRED_GRAPH;
use sparkles_core::id::{self, Id};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI;
use sparkles_core::store::{Snapshot, Store, WriteTxn, parse_bnode_label};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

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

/// What an input asks of one field.
enum Op {
    /// The field's values become these (none: they are removed).
    Set(Vec<Term>),
    Edit {
        add: Vec<Term>,
        remove: Vec<Term>,
    },
}

struct Change {
    field: FieldMap,
    op: Op,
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
    let object = || {
        v.as_object()
            .ok_or_else(|| format!("{v} is not an input object"))
    };
    match &f.target {
        Target::Enum(e) => {
            let name = v.as_str().unwrap_or_default();
            m.enum_(e)
                .and_then(|e| e.iri(name))
                .map(|i| i.clone().into())
                .ok_or_else(|| format!("{name} is not a value of {e}"))
        }
        Target::Object(_) => parse_id(v.as_str().unwrap_or_default(), &m.prefixes),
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

/// The changes an input object asks for.
fn changes(
    m: &Mapping,
    ty: &str,
    input: &Map<String, J>,
    create: bool,
) -> Result<Vec<Change>, GqlError> {
    let mut out: Vec<Change> = Vec::new();
    let fields = m.ty(ty).map(|t| t.fields.as_slice()).unwrap_or_default();
    for (name, v) in input {
        // `id` of a create is the node itself
        let Some(f) = fields.iter().find(|f| f.name == *name) else {
            continue;
        };
        if v.is_null() && create {
            continue;
        }
        let terms = |v: &J| -> Result<Vec<Term>, GqlError> {
            let mut out: Vec<Term> = Vec::new();
            // GraphQL takes a single value where a list is expected
            for v in v.as_array().map_or(std::slice::from_ref(v), Vec::as_slice) {
                let t = term(m, f, v).map_err(|e| bad(format!("{ty}.{name}: {e}")))?;
                if !out.contains(&t) {
                    out.push(t);
                }
            }
            Ok(out)
        };
        let op = if v.is_null() {
            if f.non_null && !f.list {
                return Err(bad(format!(
                    "{ty}.{name} is non-null, so its value cannot be removed"
                )));
            }
            Op::Set(Vec::new())
        } else if f.list && !create {
            let part = |k: &str| v.get(k).filter(|p| !p.is_null()).map(terms).transpose();
            match (part("set")?, part("add")?, part("remove")?) {
                (Some(set), None, None) => Op::Set(set),
                (Some(_), ..) => {
                    return Err(bad(format!(
                        "{ty}.{name}: set replaces every value, so it takes no add or remove"
                    )));
                }
                (None, add, remove) => {
                    let (add, remove) = (add.unwrap_or_default(), remove.unwrap_or_default());
                    if let Some(t) = add.iter().find(|t| remove.contains(t)) {
                        return Err(bad(format!("{ty}.{name}: {t} is both added and removed")));
                    }
                    Op::Edit { add, remove }
                }
            }
        } else {
            Op::Set(terms(v)?)
        };
        if let Some(o) = out
            .iter()
            .find(|c| c.field.predicate == f.predicate && c.field.inverse == f.inverse)
        {
            return Err(bad(format!(
                "{ty}.{name} and {ty}.{} map the same predicate, so one request field can change only one of them",
                o.field.name
            )));
        }
        out.push(Change {
            field: f.clone(),
            op,
        });
    }
    Ok(out)
}

/// The steps of a mutation and the plan of their selections. Nothing has run yet.
fn prepare(
    c: &Compiled,
    doc: &Valid<ExecutableDocument>,
    op: &Operation,
    vars: &Valid<JsonMap>,
    limits: plan::Limits,
) -> Result<(Vec<Step>, Plan), GqlError> {
    let m = &c.mapping;
    let mut planner = Planner::new(c, doc, vars, limits);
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
            ));
        }
        let args = plan::arguments(f, vars);
        let empty = Map::new();
        let input = args.get("input").and_then(J::as_object).unwrap_or(&empty);
        let id = |v: Option<&J>| -> Result<Option<Term>, GqlError> {
            v.and_then(J::as_str)
                .map(|s| parse_id(s, &m.prefixes).map_err(|e| fail(bad(e))))
                .transpose()
        };
        let (ty, id, action) = if let Some(t) = object("create") {
            let id = match id(input.get("id"))? {
                Some(Term::BlankNode(_)) => {
                    return Err(fail(bad(
                        "a new node's id is an IRI, since the server labels blank nodes",
                    )));
                }
                Some(t) => t,
                None => {
                    NamedNode::new_unchecked(format!("urn:uuid:{}", uuid::Uuid::new_v4())).into()
                }
            };
            let action = Action::Create(changes(m, &t.name, input, true).map_err(fail)?);
            (t, id, action)
        } else if let Some(t) = object("update") {
            let id = id(args.get("id"))?.ok_or_else(|| fail(bad("id is missing")))?;
            let action = Action::Update(changes(m, &t.name, input, false).map_err(fail)?);
            (t, id, action)
        } else if let Some(t) = object("delete") {
            let id = id(args.get("id"))?.ok_or_else(|| fail(bad("id is missing")))?;
            (t, id, Action::Delete)
        } else {
            return Err(fail(GqlError::new(
                Code::Internal,
                format!("no mutation {name}"),
            )));
        };
        match action {
            Action::Delete => planner.deleted(f, id_of(&id).unwrap_or_default()),
            _ => planner.lookup(rkey, &fields, &ty.name, id.clone())?,
        }
        steps.push(Step {
            path: rkey.to_string(),
            location,
            ty: ty.name.clone(),
            id,
            action,
        });
    }
    Ok((steps, planner.finish()))
}

/// The quads a step removes and adds.
#[derive(Default)]
struct Edits {
    delete: Vec<[Id; 4]>,
    insert: Vec<Quad>,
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
}

/// Which of a field's values a change removes.
type Matches<'a> = Box<dyn Fn(&Term) -> bool + 'a>;

/// The rows of a query over a transaction's state: each cell's stored id and its term.
type Rows = Vec<Vec<(Id, Term)>>;

fn rows(
    snap: &Arc<Snapshot>,
    q: &algebra::NodeRead,
    opts: &QueryOptions,
) -> sparkles_core::Result<Rows> {
    let mut o = opts.clone();
    o.initial_bindings = q.bindings.clone();
    let r = sparkles_core::sparql::execute_query(snap.clone(), &q.query, &o, 0.0)?;
    let (n, width) = (r.table().len(), r.variables().len());
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let mut row = Vec::with_capacity(width);
        for column in 0..width {
            let id = r.table().get(i, column)?;
            let Some(t) = r.term(id)? else { break };
            row.push((id, t.as_term().clone()));
        }
        if row.len() == width {
            out.push(row);
        }
    }
    Ok(out)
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

impl Writer<'_> {
    /// Which of `ids` the caller sees as nodes of type `ty` (a mapped type, an interface,
    /// a union or `Node`).
    fn members(
        &self,
        snap: &Arc<Snapshot>,
        ty: &str,
        ids: &[Term],
    ) -> sparkles_core::Result<Vec<Term>> {
        let m = &self.c.mapping;
        let types = m.possible_types(ty);
        let q = algebra::nodes_of(m, &types, ty == "Node", ids);
        Ok(rows(snap, &q, &self.data)?
            .into_iter()
            .filter_map(|mut r| r.pop().map(|(_, t)| t))
            .collect())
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
            let added = match &ch.op {
                Op::Set(v) => v,
                Op::Edit { add, .. } => add,
            };
            let (target, wanted): (&str, Vec<Term>) = match &ch.field.target {
                Target::Object(t) => {
                    // a node may link to itself while it is created
                    let own = matches!(step.action, Action::Create(_))
                        && (t == "Node" || self.c.mapping.possible_types(t).contains(&step.ty));
                    let ids = added.iter().filter(|a| !own || **a != step.id);
                    (t, ids.cloned().collect())
                }
                // a blank node is written only when the caller sees it
                _ => {
                    let ids = added.iter().filter(|a| a.is_blank_node());
                    ("Node", ids.cloned().collect())
                }
            };
            if wanted.is_empty() {
                continue;
            }
            let found = self.members(snap, target, &wanted)?;
            if let Some(t) = wanted.iter().find(|t| !found.contains(t)) {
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

    fn quad(&self, step: &Step, f: &FieldMap, value: &Term) -> Result<Quad, GqlError> {
        let graph = match &self.graph {
            WriteGraph::Default => GraphName::DefaultGraph,
            WriteGraph::Named(n) => GraphName::NamedNode(n.clone()),
        };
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
        edits: &mut Edits,
    ) -> Result<(), Failure> {
        let f = &ch.field;
        let what = || format!("{}.{}", step.ty, f.name);
        let read = |graph| algebra::field_of(graph, &step.id, f);
        let have: Vec<(Id, Term)> = rows(snap, &read(Some(&self.graph_iri)), &self.named)?
            .into_iter()
            .filter_map(|mut r| r.pop())
            .collect();
        let none = Vec::new();
        let (add, remove): (&Vec<Term>, Matches<'_>) = match &ch.op {
            Op::Edit { add, remove } => (add, Box::new(|t| remove.contains(t))),
            Op::Set(v) if v.is_empty() => (&none, Box::new(|_| true)),
            Op::Set(v) => {
                if f.target == Target::Scalar(Scalar::String)
                    && have.iter().any(|(_, t)| language(t).is_some())
                {
                    return Err(step
                        .fail(bad(format!(
                            "{}: the field has values with a language tag, which a String would replace; map the field as LangString, or remove its values with null first",
                            what()
                        )))
                        .into());
                }
                // one value per language: the others stay
                if f.target == Target::Scalar(Scalar::LangString) && !f.list {
                    let tag = v.first().and_then(language).map(str::to_ascii_lowercase);
                    (
                        v,
                        Box::new(move |t| language(t).map(str::to_ascii_lowercase) == tag),
                    )
                } else {
                    (v, Box::new(|_| true))
                }
            }
        };
        // a replaced value in a graph the mutation does not change would stay
        if self.c.config.reads_other_graphs() && matches!(ch.op, Op::Set(_)) {
            for (_, t) in rows(snap, &read(None), &self.asserted)?
                .iter()
                .filter_map(|r| r.last())
            {
                if remove(t) && !add.contains(t) && !have.iter().any(|(_, h)| h == t) {
                    return Err(step
                        .fail(GqlError::new(
                            Code::Conflict,
                            format!(
                                "{}: a value to replace is in a graph that mutations do not change",
                                what()
                            ),
                        ))
                        .into());
                }
            }
        }
        let gone: Vec<Id> = have
            .iter()
            .filter(|(_, t)| remove(t) && !add.contains(t))
            .map(|(id, _)| *id)
            .collect();
        if !gone.is_empty() {
            let ids = (
                lookup(txn, &step.id),
                txn.lookup_key(&id::iri_key(f.predicate.as_str())),
                self.graph_id(txn),
            );
            let (Some(n), Some(p), Some(g)) = ids else {
                return Err(Error::Corrupt("a stored quad has no term ids".into()).into());
            };
            edits.delete.extend(gone.into_iter().map(|v| {
                if f.inverse {
                    [v, p, n, g]
                } else {
                    [n, p, v, g]
                }
            }));
        }
        for t in add {
            if !have.iter().any(|(_, h)| h == t) {
                edits.insert.push(self.quad(step, f, t)?);
            }
        }
        Ok(())
    }

    /// What a step changes in the state `txn` holds. No snapshot of that state outlives
    /// the call.
    fn edits(&self, txn: &WriteTxn<'_>, step: &Step) -> Result<Edits, Failure> {
        let snap = Arc::new(txn.view());
        let mut edits = Edits::default();
        let not_found = || {
            let id = id_of(&step.id).unwrap_or_default();
            step.fail(
                GqlError::new(Code::NotFound, format!("there is no {} {id}", step.ty))
                    .with("node", id),
            )
        };
        let exists = || -> Result<(), Failure> {
            let found = self.members(&snap, &step.ty, std::slice::from_ref(&step.id))?;
            if found.is_empty() {
                Err(not_found().into())
            } else {
                Ok(())
            }
        };
        match &step.action {
            Action::Create(changes) => {
                let q = algebra::has_triples(&step.id);
                if !rows(&snap, &q, &self.data)?.is_empty() {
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
                let class = self.c.mapping.ty(&step.ty).map(|t| t.class.clone());
                let graph = match &self.graph {
                    WriteGraph::Default => GraphName::DefaultGraph,
                    WriteGraph::Named(n) => GraphName::NamedNode(n.clone()),
                };
                edits.insert.extend(
                    class
                        .map(|class| {
                            Ok::<_, GqlError>(Quad::new(
                                node(&step.id)?,
                                NamedNode::new_unchecked(crate::scalars::RDF_TYPE),
                                class,
                                graph,
                            ))
                        })
                        .transpose()?,
                );
                for ch in changes {
                    if let Op::Set(v) = &ch.op {
                        for t in v {
                            edits.insert.push(self.quad(step, &ch.field, t)?);
                        }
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
                let mut quads: Vec<[Id; 4]> = Vec::new();
                for incoming in [false, true] {
                    let q = algebra::triples_of(&self.graph_iri, &step.id, incoming);
                    let found = rows(&snap, &q, &self.named)?;
                    if found.is_empty() {
                        continue;
                    }
                    let (Some(n), Some(g)) = (lookup(txn, &step.id), self.graph_id(txn)) else {
                        return Err(Error::Corrupt("a stored quad has no term ids".into()).into());
                    };
                    for r in found {
                        let (p, v) = (r[0].0, r[1].0);
                        quads.push(if incoming { [v, p, n, g] } else { [n, p, v, g] });
                    }
                }
                edits.delete = quads;
            }
        }
        Ok(edits)
    }

    fn step(&self, txn: &mut WriteTxn<'_>, step: &Step, w: &WriteOptions) -> Result<(), Failure> {
        let edits = self.edits(txn, step)?;
        for (i, q) in edits.delete.into_iter().enumerate() {
            if i % 256 == 0 {
                w.check()?;
            }
            txn.delete(q)?;
        }
        let mut labels = HashMap::new();
        for (i, q) in edits.insert.iter().enumerate() {
            if i % 256 == 0 {
                w.check()?;
            }
            // a blank node is one the store has, never a new one
            for t in [Term::from(q.subject.clone()), q.object.clone()] {
                if let Term::BlankNode(b) = t {
                    let id = parse_bnode_label(b.as_str())
                        .filter(|id| txn.bnode_allocated(*id))
                        .ok_or_else(|| step.fail(bad(format!("{b} is not a stored blank node"))))?;
                    labels.insert(b.as_str().to_string(), id);
                }
            }
            let ids = txn.encode_quad(q, &mut labels)?;
            txn.insert(ids)?;
        }
        if matches!(step.action, Action::Delete) && self.c.config.reads_other_graphs() {
            let snap = Arc::new(txn.view());
            let left = self.members(&snap, &step.ty, std::slice::from_ref(&step.id))?;
            if !left.is_empty() {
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
fn txn_options(base: &QueryOptions, w: &WriteOptions) -> QueryOptions {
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
        work: Some(Arc::new(std::sync::atomic::AtomicU64::new(0))),
        ..base.clone()
    }
}

fn write(
    c: &Compiled,
    store: &Store,
    graph: WriteGraph,
    steps: &[Step],
    opts: &Options,
    w: WriteOptions,
) -> Result<(Receipt, Arc<Snapshot>), Failure> {
    let data = c.data_options(&txn_options(&opts.query, &w));
    let mut asserted = data.clone();
    asserted.default_graph_extra.clear();
    asserted.default_graph_uris.retain(|g| g != INFERRED_GRAPH);
    let mut named = asserted.clone();
    named.default_graph_uris.clear();
    let graph_iri = match &graph {
        WriteGraph::Default => NamedNode::new_unchecked(DEFAULT_GRAPH_IRI),
        WriteGraph::Named(n) => n.clone(),
    };
    // a change is computed from the values the caller sees
    if let Some(access) = &w.graphs
        && !access.read.allows_iri(graph_iri.as_str())
    {
        return Err(Error::NotPermitted(
            "read access to the graph that mutations change required".into(),
        )
        .into());
    }
    let writer = Writer {
        c,
        graph,
        graph_iri,
        data,
        asserted,
        named,
    };
    let mut txn = store.pattern_writer(CommitKind::Update, w.clone())?;
    let run = steps
        .iter()
        .try_for_each(|s| {
            w.check()?;
            writer.step(&mut txn, s, &w)
        })
        .and_then(|()| Ok(w.check()?));
    if let Err(e) = run {
        let discard = txn.discard_terms();
        drop(txn);
        discard?;
        // a refusal that rests on data waits until the state it saw is durable
        return Err(match e {
            Failure::Engine(e) => Failure::Engine(store.after_refusal(e, Some(&w))),
            Failure::Request(e) => {
                match store.after_refusal(Error::Conflict(String::new()), Some(&w)) {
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
pub fn mutate(
    c: &Compiled,
    store: &Store,
    req: &Request,
    opts: &Options,
    write_opts: WriteOptions,
) -> sparkles_core::Result<Response> {
    let mut resp = Response::new(req);
    let refuse = |mut resp: Response, e: GqlError| {
        resp.outcome = Outcome::of(e.code);
        resp.body = json!({ "errors": [e.to_json()] });
        Ok(resp)
    };
    let started = Instant::now();
    let limits = opts.limits.with(&c.config.limits);
    let graph = c.config.write_graph()?;
    let checked = (|| {
        let doc = c.parse_document(&req.query, req.operation_name.as_deref(), opts.get)?;
        let op = crate::operation(&doc, req)?;
        let Some(graph) = graph.filter(|_| op.is_mutation()) else {
            return Err(GqlError::new(
                Code::ValidationFailed,
                "the operation is not a mutation",
            ));
        };
        if graph == WriteGraph::Default
            && opts
                .query
                .union_default_graph
                .unwrap_or_else(|| store.snapshot().union_default_graph)
        {
            return Err(bad(
                "queries of this dataset read the union of its named graphs as the default graph, which mutations cannot change; set dataGraph to \"union\" and mutations.graph to a named graph",
            ));
        }
        if opts.at.is_some() {
            return Err(bad("a mutation changes the head, so it takes no at"));
        }
        let vars = crate::variables(c, &doc, op, req, opts)?;
        let parsed = started.elapsed();
        let (steps, plan) = prepare(c, &doc, op, &vars, limits)?;
        Ok((doc.clone(), graph, vars, steps, plan, parsed))
    })();
    let (doc, graph, vars, steps, plan, parsed) = match checked {
        Ok(p) => p,
        Err(e) => return refuse(resp, e),
    };
    let planned = started.elapsed();
    let (receipt, snap) = match write(c, store, graph, &steps, opts, write_opts) {
        Ok(done) => done,
        Err(Failure::Request(e)) => return refuse(resp, e),
        Err(Failure::Engine(e)) => return Err(e),
    };
    resp.commit = Some(receipt.commit.seq);
    let ext = json!({ "receipt": serde_json::to_value(&receipt).unwrap_or(J::Null) });
    resp.receipt = Some(receipt);
    let read = crate::operation(&doc, req).and_then(|op| {
        let times = crate::Times {
            // the reads have the request's whole timeout, since the write is done
            started: Instant::now(),
            parsed,
            planned,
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

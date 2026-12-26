//! Execution (§6): the fetch groups run in order, parents before children, on one
//! snapshot with the caller's query options and one shared deadline and row count; then
//! the rows are assembled into the response by `apollo-compiler`'s executor, whose
//! resolvers read the rows and never query.

use crate::Compiled;
use crate::algebra::{self, Built, Mode, Parents};
use crate::cursor::{self, Cursor};
use crate::error::{Code, GqlError};
use crate::mapping::{FieldMap, OnMany, Target};
use crate::plan::{FieldPlan, GroupKind, Plan, RootPlan, Span, key};
use crate::scalars::{id_of, lang_matches, tag_of, term_cmp, to_json};
use apollo_compiler::ExecutableDocument;
use apollo_compiler::executable::Operation;
use apollo_compiler::resolvers::{Execution, FieldError, ObjectValue, ResolveInfo, ResolvedValue};
use apollo_compiler::response::JsonMap;
use apollo_compiler::validation::Valid;
use oxrdf::Term;
use serde_json::{Map, Value as J, json};
use sparkles_core::id::Id;
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::output::OwnedTerm;
use sparkles_core::sparql::seed::{Controls, Seed};
use sparkles_core::store::Snapshot;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

/// The nodes of a node group: one record per (parent, node).
#[derive(Clone, Debug)]
pub struct Rec {
    pub node: OwnedTerm,
    /// the node in the request's snapshot, which a later group is seeded with
    id: Id,
    /// distinct values per single column
    pub singles: Vec<Vec<OwnedTerm>>,
    pub flags: Vec<bool>,
    /// the position in the collection or in the parent's list (connections)
    pub pos: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub has_next: bool,
    pub has_prev: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Data {
    pub recs: Vec<Rec>,
    pub by_parent: HashMap<OwnedTerm, Vec<usize>>,
    /// values groups: per node, the values of each field number
    pub values: HashMap<OwnedTerm, Vec<Vec<OwnedTerm>>>,
    pub count: Option<u64>,
    /// nested counts, per parent; a parent without nodes has no entry
    pub counts: HashMap<OwnedTerm, u64>,
    pub page: Page,
    /// nested connections: the pages of the parents that have nodes
    pub pages: HashMap<OwnedTerm, Page>,
    pub rows: usize,
    pub ms: f64,
    pub sparql: Option<String>,
    /// the group did not run (no parent nodes)
    pub skipped: bool,
}

fn is_node(t: &Term) -> bool {
    matches!(t, Term::NamedNode(_) | Term::BlankNode(_))
}

/// The distinct node ids of a group's records, in order.
fn node_ids(d: &Data, controls: &Controls<'_>) -> Result<Vec<OwnedTerm>, GqlError> {
    #[allow(
        clippy::mutable_key_type,
        reason = "OwnedTerm hashes and compares its immutable term, not its owner"
    )]
    let mut seen = std::collections::HashSet::new();
    let mut nodes = Vec::new();
    for (i, r) in d.recs.iter().enumerate() {
        controls.poll(i).map_err(engine)?;
        if is_node(r.node.as_term()) && seen.insert(r.node.clone()) {
            nodes.push(r.node.clone());
        }
    }
    Ok(nodes)
}

fn engine(e: sparkles_core::Error) -> GqlError {
    GqlError::from_engine(e)
}

/// The parent nodes of a group: the seed of its query, or the terms when the ids of the
/// nodes mean nothing outside the query that read them.
struct Input {
    nodes: Vec<OwnedTerm>,
    seed: Option<Arc<Seed>>,
}

impl Input {
    fn new(
        snap: &Snapshot,
        parent: Option<&Data>,
        seeded: bool,
        controls: &Controls<'_>,
    ) -> Result<Input, GqlError> {
        let Some(d) = parent else {
            return Ok(Input {
                nodes: Vec::new(),
                seed: None,
            });
        };
        let ids = d.recs.iter().filter(|r| is_node(r.node.as_term()));
        let seed = if seeded {
            Seed::new(snap, "p", ids.map(|r| r.id), controls).map_err(engine)?
        } else {
            None
        };
        Ok(Input {
            nodes: node_ids(d, controls)?,
            seed: seed.map(Arc::new),
        })
    }

    fn parents(&self) -> Parents<'_> {
        match &self.seed {
            Some(_) => Parents::Seeded,
            None => Parents::Terms(&self.nodes),
        }
    }
}

struct Run<'a> {
    snap: Arc<Snapshot>,
    opts: &'a QueryOptions,
    deadline: Option<Instant>,
}

impl Run<'_> {
    fn run(
        &self,
        built_q: &spargebra::Query,
        bindings: Vec<(String, Term)>,
        seed: Option<Arc<Seed>>,
    ) -> Result<sparkles_core::sparql::QueryResult, GqlError> {
        let mut o = self.opts.clone();
        if let Some(d) = self.deadline {
            let left = d.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(GqlError::new(Code::Timeout, "the request timed out"));
            }
            o.timeout = Some(left);
        }
        o.initial_bindings = bindings;
        o.seed = seed;
        sparkles_core::sparql::execute_query(self.snap.clone(), built_q, &o, 0.0).map_err(engine)
    }
}

fn col(r: &sparkles_core::sparql::QueryResult, name: &str) -> Option<usize> {
    r.variables().iter().position(|v| v == name)
}

fn cell(
    r: &sparkles_core::sparql::QueryResult,
    c: Option<usize>,
    i: usize,
) -> Result<Option<OwnedTerm>, GqlError> {
    let Some(column) = c else {
        return Ok(None);
    };
    if i >= r.table().len() {
        return Ok(None);
    }
    r.term(r.table().get(i, column).map_err(engine)?)
        .map_err(engine)
}

fn decode_nodes(
    r: &sparkles_core::sparql::QueryResult,
    b: &Built,
    parent: bool,
    d: &mut Data,
    controls: &Controls<'_>,
) -> Result<(), GqlError> {
    let pc = if parent { col(r, "p") } else { None };
    let nc = col(r, "n");
    let sc: Vec<Option<usize>> = b.singles.iter().map(|v| col(r, v.as_str())).collect();
    let fc: Vec<Option<usize>> = b.flags.iter().map(|v| col(r, v.as_str())).collect();
    #[allow(
        clippy::mutable_key_type,
        reason = "OwnedTerm hashes and compares its immutable term, not its owner"
    )]
    let mut index: HashMap<(Option<OwnedTerm>, OwnedTerm), usize> = HashMap::new();
    for i in 0..r.table().len() {
        controls.poll(i).map_err(engine)?;
        let Some(node) = cell(r, nc, i)? else {
            continue;
        };
        let p = cell(r, pc, i)?;
        let idx = match index.get(&(p.clone(), node.clone())) {
            Some(&x) => x,
            None => {
                let id = match nc {
                    Some(nc) => r.table().get(i, nc).map_err(engine)?,
                    None => Id::UNDEF,
                };
                d.recs.push(Rec {
                    node: node.clone(),
                    id,
                    singles: vec![Vec::new(); sc.len()],
                    flags: fc
                        .iter()
                        .map(|c| {
                            Ok::<_,GqlError>(cell(r,*c,i)?.is_some_and(|value| matches!(value.as_term(),Term::Literal(l) if l.value()=="true")))
                        })
                        .collect::<Result<Vec<_>,_>>()?,
                    pos: 0,
                });
                let x = d.recs.len() - 1;
                index.insert((p.clone(), node), x);
                if let Some(p) = p {
                    d.by_parent.entry(p).or_default().push(x);
                }
                x
            }
        };
        for (k, c) in sc.iter().enumerate() {
            if let Some(v) = cell(r, *c, i)?
                && !d.recs[idx].singles[k].contains(&v)
            {
                d.recs[idx].singles[k].push(v);
            }
        }
    }
    Ok(())
}

fn count_of(t: &OwnedTerm) -> Option<u64> {
    match t.as_term() {
        Term::Literal(l) => l.value().parse().ok(),
        _ => None,
    }
}

/// Keep the page of each parent's list, with positions, and drop the other records, so
/// that no later group reads for them. `windowed` tells whether the query read the
/// window of `span` or the whole lists.
fn place_children(
    d: &mut Data,
    span: &Span,
    windowed: bool,
    counts: Option<&Data>,
    controls: &Controls<'_>,
) -> sparkles_core::Result<()> {
    let mut kept: Vec<Option<u64>> = vec![None; d.recs.len()];
    for (n, (parent, items)) in d.by_parent.iter_mut().enumerate() {
        controls.poll(n)?;
        if !windowed {
            let (skip, take) = span.slice();
            let n = items.len();
            let skip = if span.from_end {
                n.saturating_sub(take.unwrap_or(n))
            } else {
                skip.min(n)
            };
            items.drain(..skip);
            items.truncate(take.unwrap_or(n));
        }
        let total = counts.and_then(|c| c.counts.get(parent).copied());
        let placed = span.place(items.len(), total);
        *items = items[placed.items].to_vec();
        for (i, rec) in items.iter().enumerate() {
            controls.poll(i + 1)?;
            kept[*rec] = Some(placed.base + i as u64);
        }
        d.pages.insert(
            parent.clone(),
            Page {
                has_next: placed.has_next,
                has_prev: placed.has_prev,
            },
        );
    }
    let mut at = Vec::with_capacity(kept.len());
    let mut next = 0;
    for (i, k) in kept.iter().enumerate() {
        controls.poll(i)?;
        at.push(next);
        next += usize::from(k.is_some());
    }
    let mut end = 0;
    for (old, pos) in kept.iter().enumerate() {
        controls.poll(old)?;
        if let Some(pos) = pos {
            d.recs[old].pos = *pos;
            d.recs.swap(end, old);
            end += 1;
        }
    }
    d.recs.truncate(end);
    for (n, items) in d.by_parent.values_mut().enumerate() {
        controls.poll(n)?;
        for (i, rec) in items.iter_mut().enumerate() {
            controls.poll(i + 1)?;
            *rec = at[*rec];
        }
    }
    Ok(())
}

/// Run every group of a plan.
pub fn run_groups(
    c: &Compiled,
    plan: &Plan,
    snap: Arc<Snapshot>,
    opts: &QueryOptions,
    deadline: Option<Instant>,
    explain: bool,
) -> Result<Vec<Data>, GqlError> {
    let m = &c.mapping;
    let controls = Controls::new(opts, deadline);
    let run = Run {
        snap,
        opts,
        deadline,
    };
    // Query-time reasoning rewrites or derives per pattern, and RDFS on read repeats a
    // statement with two derivations. Neither reads the ids of a seed.
    let seeded = opts.reasoning.is_none() && opts.rdfs.is_none();
    let mode = Mode {
        windows: opts.reasoning.is_none(),
        repeats: opts.rdfs.is_some(),
    };
    let mut out: Vec<Data> = Vec::with_capacity(plan.groups.len());
    for g in &plan.groups {
        let t0 = Instant::now();
        let mut d = Data::default();
        let input = Input::new(&run.snap, g.parent.map(|p| &out[p]), seeded, &controls)?;
        // the text of the query, with the parent nodes as terms
        let mut text = None;
        match &g.kind {
            GroupKind::Count { ty, filter } => {
                let q = algebra::count_query(m, ty, filter.as_ref())?;
                let r = run.run(&q, Vec::new(), None)?;
                d.count = cell(&r, col(&r, "c"), 0)?.as_ref().and_then(count_of);
                d.rows = r.table().len();
                if explain {
                    text = Some(q.to_string());
                }
            }
            GroupKind::ChildCount {
                pred,
                inverse,
                filter,
            } => {
                let query = |ps| algebra::child_count_query(m, pred, *inverse, filter.as_ref(), ps);
                if explain {
                    text = Some(query(Parents::Terms(&input.nodes))?.0.to_string());
                }
                if input.nodes.is_empty() {
                    d.skipped = true;
                } else {
                    let (q, bindings) = query(input.parents())?;
                    let r = run.run(&q, bindings, input.seed.clone())?;
                    let (pc, cc) = (col(&r, "p"), col(&r, "c"));
                    for i in 0..r.table().len() {
                        controls.poll(i).map_err(engine)?;
                        if let (Some(p), Some(c)) = (cell(&r, pc, i)?, cell(&r, cc, i)?)
                            && let Some(c) = count_of(&c)
                        {
                            d.counts.insert(p, c);
                        }
                    }
                    d.rows = r.table().len();
                }
            }
            GroupKind::Values => {
                let query = |ps| algebra::values_query(&g.vfields, ps, mode);
                if explain {
                    text = Some(query(Parents::Terms(&input.nodes)).0.to_string());
                }
                if input.nodes.is_empty() {
                    d.skipped = true;
                } else {
                    let (q, bindings) = query(input.parents());
                    let r = run.run(&q, bindings, input.seed.clone())?;
                    let (pc, fc, vc) = (col(&r, "p"), col(&r, "f"), col(&r, "v"));
                    for i in 0..r.table().len() {
                        controls.poll(i).map_err(engine)?;
                        let (Some(p), Some(field), Some(v)) =
                            (cell(&r, pc, i)?, cell(&r, fc, i)?, cell(&r, vc, i)?)
                        else {
                            continue;
                        };
                        let Term::Literal(field) = field.as_term() else {
                            continue;
                        };
                        let Ok(f) = field.value().parse::<usize>() else {
                            continue;
                        };
                        let e = d
                            .values
                            .entry(p)
                            .or_insert_with(|| vec![Vec::new(); g.vfields.len()]);
                        if f < e.len() {
                            e[f].push(v);
                        }
                    }
                    d.rows = r.table().len();
                }
            }
            GroupKind::Collection { window, count, .. } => {
                let span = window.span();
                let b = algebra::node_query(m, g, Parents::Terms(&[]), Some(&span), mode)?;
                if explain {
                    text = Some(b.query.to_string());
                }
                let r = run.run(&b.query, b.bindings.clone(), None)?;
                decode_nodes(&r, &b, false, &mut d, &controls)?;
                d.rows = r.table().len();
                let placed = span.place(d.recs.len(), count.and_then(|i| out[i].count));
                d.recs.truncate(placed.items.end);
                d.recs.drain(..placed.items.start);
                for (i, rec) in d.recs.iter_mut().enumerate() {
                    rec.pos = placed.base + i as u64;
                }
                d.page = Page {
                    has_prev: placed.has_prev,
                    has_next: placed.has_next,
                };
            }
            GroupKind::Lookup { .. } | GroupKind::Node { .. } => {
                let b = algebra::node_query(m, g, Parents::Terms(&[]), None, mode)?;
                if explain {
                    text = Some(b.query.to_string());
                }
                let r = run.run(&b.query, b.bindings.clone(), None)?;
                decode_nodes(&r, &b, false, &mut d, &controls)?;
                d.rows = r.table().len();
            }
            // no parent of this mapping's type has the list that the cursor names
            GroupKind::Child {
                window: Some(w), ..
            } if w.foreign => d.skipped = true,
            GroupKind::Child { window, count, .. } => {
                let span = window.as_ref().map(|w| w.span());
                let query = |ps| algebra::node_query(m, g, ps, span.as_ref(), mode);
                if explain {
                    text = Some(query(Parents::Terms(&input.nodes))?.query.to_string());
                }
                // a cursor counts the list of the parent it was read under
                if let Some(p) = window.as_ref().and_then(|w| w.parent.as_ref())
                    && input
                        .nodes
                        .iter()
                        .any(|n| id_of(n.as_term()).as_ref() != Some(p))
                {
                    return Err(GqlError::new(
                        Code::CursorInvalid,
                        format!(
                            "{}: the cursor belongs to the list of another node than those the field is read on; select one node, such as with node(id:)",
                            g.path
                        ),
                    ));
                }
                if input.nodes.is_empty() {
                    d.skipped = true;
                } else {
                    let b = query(input.parents())?;
                    let r = run.run(&b.query, b.bindings.clone(), input.seed.clone())?;
                    decode_nodes(&r, &b, true, &mut d, &controls)?;
                    d.rows = r.table().len();
                    if let Some(span) = &span {
                        let counts = count.map(|i| &out[i]);
                        place_children(&mut d, span, mode.windows, counts, &controls)
                            .map_err(engine)?;
                    }
                }
            }
        }
        d.ms = t0.elapsed().as_secs_f64() * 1000.0;
        d.sparql = text;
        out.push(d);
    }
    Ok(out)
}

// ------------------------------------------------------------------ assembly ------

const MARK: char = '\u{1}';

pub struct Cx<'a> {
    pub c: &'a Compiled,
    pub plan: &'a Plan,
    pub data: &'a [Data],
    pub errors: RefCell<Vec<GqlError>>,
    pub nodes: Cell<u64>,
    pub max_nodes: u64,
    pub over: Cell<bool>,
    pub commit: u64,
    /// the root type of the operation
    root: &'static str,
}

impl<'a> Cx<'a> {
    fn fail(&self, e: GqlError) -> FieldError {
        let mut errs = self.errors.borrow_mut();
        errs.push(e);
        FieldError {
            message: format!("{MARK}{}", errs.len() - 1),
        }
    }

    fn count_node(&self) -> Result<(), FieldError> {
        let n = self.nodes.get() + 1;
        self.nodes.set(n);
        if n > self.max_nodes {
            self.over.set(true);
            return Err(self.fail(GqlError::new(
                Code::TooComplex,
                format!("the response holds more than {} nodes", self.max_nodes),
            )));
        }
        Ok(())
    }

    /// The object type of a record of group `g`.
    fn type_of(&self, g: usize, rec: &Rec) -> Result<&'a str, GqlError> {
        let grp: &'a crate::plan::Group = &self.plan.groups[g];
        if grp.concrete {
            return Ok(&grp.declared);
        }
        if let Some(i) = rec.flags.iter().position(|f| *f) {
            return Ok(&grp.flags[i]);
        }
        if grp.declared == "Node" {
            return Ok("Resource");
        }
        Err(GqlError::new(
            Code::UnresolvedType,
            format!(
                "{} belongs to none of the types of {}",
                rec.node, grp.declared
            ),
        )
        .with("node", id_of(rec.node.as_term()).unwrap_or_default()))
    }

    fn node<'b>(&'b self, g: usize, rec: usize) -> Result<ResolvedValue<'b>, FieldError> {
        let r = &self.data[g].recs[rec];
        if !is_node(r.node.as_term()) {
            return Err(self.fail(
                GqlError::new(
                    Code::InvalidValue,
                    format!("{} is a literal where a node is expected", r.node),
                )
                .with("value", r.node.to_string()),
            ));
        }
        self.count_node()?;
        let ty = self.type_of(g, r).map_err(|e| self.fail(e))?;
        Ok(ResolvedValue::object(NodeObj {
            cx: self,
            group: g,
            rec,
            ty,
        }))
    }
}

fn leaf<'b>(v: J) -> ResolvedValue<'b> {
    ResolvedValue::leaf(v)
}

/// A JSON object as a GraphQL object (`LangString`, `RDFTerm`, `PageInfo`).
struct JsonObj {
    ty: String,
    map: Map<String, J>,
}

impl ObjectValue for JsonObj {
    fn type_name(&self) -> &str {
        &self.ty
    }
    fn resolve_field<'a>(
        &'a self,
        info: &'a ResolveInfo<'a>,
    ) -> Result<ResolvedValue<'a>, FieldError> {
        Ok(leaf(
            self.map.get(info.field_name()).cloned().unwrap_or(J::Null),
        ))
    }
}

struct RootObj<'a> {
    cx: &'a Cx<'a>,
}

impl ObjectValue for RootObj<'_> {
    fn type_name(&self) -> &str {
        self.cx.root
    }
    fn resolve_field<'a>(
        &'a self,
        info: &'a ResolveInfo<'a>,
    ) -> Result<ResolvedValue<'a>, FieldError> {
        let cx = self.cx;
        let k = key(info.field_selections()[0]);
        let Some(rp) = cx.plan.roots.get(&k) else {
            return Ok(ResolvedValue::null());
        };
        match *rp {
            RootPlan::Deleted(ref id) => Ok(leaf(id.as_str().into())),
            RootPlan::Lookup { group } | RootPlan::Node { group } => {
                if cx.data[group].recs.is_empty() {
                    Ok(ResolvedValue::null())
                } else {
                    cx.node(group, 0)
                }
            }
            RootPlan::List { group } => {
                let items: Vec<_> = (0..cx.data[group].recs.len())
                    .map(|i| cx.node(group, i))
                    .collect();
                Ok(ResolvedValue::List(Box::new(items.into_iter())))
            }
            RootPlan::Connection { group, count } => Ok(ResolvedValue::object(ConnObj {
                cx,
                group,
                recs: (0..cx.data[group].recs.len()).collect::<Vec<_>>().into(),
                page: cx.data[group].page.clone(),
                total: count.and_then(|c| cx.data[c].count),
                parent: None,
                ty: format!("{}Connection", cx.plan.groups[group].declared),
            })),
        }
    }
}

/// A connection: the page of a root collection, or of one parent's list.
struct ConnObj<'a> {
    cx: &'a Cx<'a>,
    group: usize,
    /// the page's records
    recs: std::borrow::Cow<'a, [usize]>,
    page: Page,
    total: Option<u64>,
    /// the parent node of a nested connection
    parent: Option<String>,
    ty: String,
}

impl ConnObj<'_> {
    fn cursor(&self, rec: usize) -> String {
        let hash = match &self.cx.plan.groups[self.group].kind {
            GroupKind::Collection { window, .. }
            | GroupKind::Child {
                window: Some(window),
                ..
            } => window.hash.clone(),
            _ => String::new(),
        };
        cursor::encode(&Cursor {
            v: 1,
            c: self.cx.commit,
            h: hash,
            o: self.cx.data[self.group].recs[rec].pos + 1,
            p: self.parent.clone(),
        })
    }
}

impl ObjectValue for ConnObj<'_> {
    fn type_name(&self) -> &str {
        &self.ty
    }
    fn resolve_field<'a>(
        &'a self,
        info: &'a ResolveInfo<'a>,
    ) -> Result<ResolvedValue<'a>, FieldError> {
        let cx = self.cx;
        match info.field_name() {
            "nodes" => {
                let items: Vec<_> = self.recs.iter().map(|i| cx.node(self.group, *i)).collect();
                Ok(ResolvedValue::List(Box::new(items.into_iter())))
            }
            "edges" => {
                let edge_ty = format!("{}Edge", cx.plan.groups[self.group].declared);
                let items: Vec<Result<ResolvedValue<'a>, FieldError>> = self
                    .recs
                    .iter()
                    .map(|i| {
                        Ok(ResolvedValue::object(EdgeObj {
                            conn: self,
                            rec: *i,
                            ty: edge_ty.clone(),
                        }))
                    })
                    .collect();
                Ok(ResolvedValue::List(Box::new(items.into_iter())))
            }
            "totalCount" => Ok(leaf(J::from(self.total.unwrap_or(0)))),
            "pageInfo" => {
                let end = |r: Option<&usize>| r.map_or(J::Null, |r| self.cursor(*r).into());
                let mut map = Map::new();
                map.insert("hasNextPage".into(), self.page.has_next.into());
                map.insert("hasPreviousPage".into(), self.page.has_prev.into());
                map.insert("startCursor".into(), end(self.recs.first()));
                map.insert("endCursor".into(), end(self.recs.last()));
                Ok(ResolvedValue::object(JsonObj {
                    ty: "PageInfo".into(),
                    map,
                }))
            }
            _ => Err(self.unknown_field_error(info)),
        }
    }
}

struct EdgeObj<'a> {
    conn: &'a ConnObj<'a>,
    rec: usize,
    ty: String,
}

impl ObjectValue for EdgeObj<'_> {
    fn type_name(&self) -> &str {
        &self.ty
    }
    fn resolve_field<'a>(
        &'a self,
        info: &'a ResolveInfo<'a>,
    ) -> Result<ResolvedValue<'a>, FieldError> {
        match info.field_name() {
            "cursor" => Ok(leaf(self.conn.cursor(self.rec).into())),
            "node" => self.conn.cx.node(self.conn.group, self.rec),
            _ => Err(self.unknown_field_error(info)),
        }
    }
}

struct NodeObj<'a> {
    cx: &'a Cx<'a>,
    group: usize,
    rec: usize,
    ty: &'a str,
}

/// Whether a language preference accepts every value.
pub fn any_lang(ranges: &[String]) -> bool {
    ranges.is_empty() || ranges == ["*"]
}

/// Values in the first language range that has any (§4.5).
fn by_lang<'t>(values: &'t [OwnedTerm], ranges: &[String]) -> Vec<&'t Term> {
    if any_lang(ranges) {
        return values.iter().map(OwnedTerm::as_term).collect();
    }
    for r in ranges {
        let hit: Vec<&Term> = values
            .iter()
            .map(OwnedTerm::as_term)
            .filter(|v| match tag_of(v) {
                Some(tag) => r == "*" || lang_matches(tag, r),
                None => false,
            })
            .collect();
        if !hit.is_empty() {
            return hit;
        }
    }
    Vec::new()
}

impl NodeObj<'_> {
    fn rec(&self) -> &Rec {
        &self.cx.data[self.group].recs[self.rec]
    }

    fn err(&self, code: Code, msg: String, f: &FieldMap) -> FieldError {
        self.cx.fail(
            GqlError::new(code, msg)
                .with("node", id_of(self.rec().node.as_term()).unwrap_or_default())
                .with("predicate", f.predicate.as_str()),
        )
    }

    fn value<'b>(&'b self, t: &Term, f: &FieldMap) -> Result<ResolvedValue<'b>, FieldError> {
        let bad = |msg: String| {
            self.cx.fail(
                GqlError::new(Code::InvalidValue, msg)
                    .with("node", id_of(self.rec().node.as_term()).unwrap_or_default())
                    .with("predicate", f.predicate.as_str())
                    .with("value", t.to_string()),
            )
        };
        match &f.target {
            Target::Enum(e) => {
                let en = self.cx.c.mapping.enum_(e);
                match (t, en) {
                    (Term::NamedNode(n), Some(en)) => match en.value_of(n.as_str()) {
                        Some(v) => Ok(leaf(v.into())),
                        None => Err(bad(format!("{t} is no value of the enum {e}"))),
                    },
                    _ => Err(bad(format!("{t} is no value of the enum {e}"))),
                }
            }
            Target::Scalar(s) => match to_json(t, *s) {
                Ok(J::Object(map)) if s.is_object() => Ok(ResolvedValue::object(JsonObj {
                    ty: s.name().to_string(),
                    map,
                })),
                Ok(v) => Ok(leaf(v)),
                Err(e) => Err(bad(e.0)),
            },
            Target::Object(_) => Err(bad("not a value field".into())),
        }
    }

    fn single<'b>(
        &'b self,
        values: Vec<&Term>,
        f: &FieldMap,
    ) -> Result<ResolvedValue<'b>, FieldError> {
        match values.len() {
            0 if f.non_null => Err(self.err(
                Code::MissingValue,
                format!(
                    "{} has no value for the non-null field {}",
                    self.rec().node,
                    f.name
                ),
                f,
            )),
            0 => Ok(ResolvedValue::null()),
            1 => self.value(values[0], f),
            _ if f.on_many == OnMany::Min => {
                let min = values
                    .into_iter()
                    .min_by(|a, b| term_cmp(a, b))
                    .expect("n > 1");
                self.value(min, f)
            }
            n => Err(self.cx.fail(
                GqlError::new(
                    Code::MultipleValues,
                    format!(
                        "{} has {n} values for the single-valued field {}",
                        self.rec().node,
                        f.name
                    ),
                )
                .with("node", id_of(self.rec().node.as_term()).unwrap_or_default())
                .with("predicate", f.predicate.as_str())
                .with("values", n),
            )),
        }
    }

    fn values_of(&self, fno: usize) -> &[OwnedTerm] {
        let grp = &self.cx.plan.groups[self.group];
        grp.values
            .and_then(|vg| self.cx.data[vg].values.get(&self.rec().node))
            .and_then(|v| v.get(fno))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

fn slice<T>(v: Vec<T>, offset: u64, first: u64) -> Vec<T> {
    v.into_iter()
        .skip(offset as usize)
        .take(usize::try_from(first).unwrap_or(usize::MAX))
        .collect()
}

impl ObjectValue for NodeObj<'_> {
    fn type_name(&self) -> &str {
        self.ty
    }

    fn resolve_field<'a>(
        &'a self,
        info: &'a ResolveInfo<'a>,
    ) -> Result<ResolvedValue<'a>, FieldError> {
        let cx = self.cx;
        let k = key(info.field_selections()[0]);
        let Some(fp) = cx.plan.groups[self.group]
            .fields
            .get(self.ty)
            .and_then(|m| m.get(&k))
        else {
            if info.field_name() == "id" {
                return Ok(leaf(
                    id_of(self.rec().node.as_term()).unwrap_or_default().into(),
                ));
            }
            return Err(self.unknown_field_error(info));
        };
        match fp {
            FieldPlan::Id => Ok(leaf(
                id_of(self.rec().node.as_term()).unwrap_or_default().into(),
            )),
            FieldPlan::Single { col, field, lang } => {
                let vals = by_lang(&self.rec().singles[*col], lang);
                self.single(vals, field)
            }
            FieldPlan::Multi {
                fno,
                field,
                lang,
                first,
                offset,
                desc,
            } => {
                let mut vals = by_lang(self.values_of(*fno), lang);
                // the group reads the values in ascending order, which is total
                if *desc {
                    vals.reverse();
                }
                let items: Vec<_> = slice(vals, *offset, *first)
                    .into_iter()
                    .map(|t| self.value(t, field))
                    .collect();
                Ok(ResolvedValue::List(Box::new(items.into_iter())))
            }
            FieldPlan::Types { fno } => {
                let items: Vec<Result<ResolvedValue<'a>, FieldError>> = self
                    .values_of(*fno)
                    .iter()
                    .filter_map(|term| id_of(term.as_term()))
                    .map(|s| Ok(leaf(s.into())))
                    .collect();
                Ok(ResolvedValue::List(Box::new(items.into_iter())))
            }
            FieldPlan::Connection { group, .. } if matches!(&cx.plan.groups[*group].kind, GroupKind::Child { window: Some(w), .. } if w.foreign) => {
                Err(cx.fail(GqlError::new(
                    Code::CursorInvalid,
                    format!(
                        "{}: the cursor belongs to the list of another type than {}",
                        cx.plan.groups[*group].path, self.ty
                    ),
                )))
            }
            FieldPlan::Connection { group, count } => {
                let d = &cx.data[*group];
                let node = &self.rec().node;
                let total = count.map(|c| cx.data[c].counts.get(node).copied().unwrap_or(0));
                let recs = d.by_parent.get(node).map(Vec::as_slice).unwrap_or(&[]);
                let page = d.pages.get(node).cloned().unwrap_or_else(|| {
                    match &cx.plan.groups[*group].kind {
                        GroupKind::Child {
                            window: Some(w), ..
                        } => {
                            let placed = w.span().place(0, total);
                            Page {
                                has_next: placed.has_next,
                                has_prev: placed.has_prev,
                            }
                        }
                        _ => Page::default(),
                    }
                });
                Ok(ResolvedValue::object(ConnObj {
                    cx,
                    group: *group,
                    recs: recs.into(),
                    page,
                    total,
                    parent: id_of(node.as_term()),
                    ty: format!(
                        "{}{}",
                        cx.plan.groups[*group].declared,
                        crate::mapping::CONNECTION
                    ),
                }))
            }
            FieldPlan::Object { group, field } => {
                let d = &cx.data[*group];
                let recs: &[usize] = d
                    .by_parent
                    .get(&self.rec().node)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if field.list {
                    // the group kept the field's window of the list
                    let items: Vec<_> = recs.iter().map(|r| cx.node(*group, *r)).collect();
                    return Ok(ResolvedValue::List(Box::new(items.into_iter())));
                }
                match recs.len() {
                    0 if field.non_null => Err(self.err(
                        Code::MissingValue,
                        format!(
                            "{} has no value for the non-null field {}",
                            self.rec().node,
                            field.name
                        ),
                        field,
                    )),
                    0 => Ok(ResolvedValue::null()),
                    1 => cx.node(*group, recs[0]),
                    _ if field.on_many == OnMany::Min => cx.node(*group, recs[0]),
                    n => Err(cx.fail(
                        GqlError::new(
                            Code::MultipleValues,
                            format!(
                                "{} has {n} values for the single-valued field {}",
                                self.rec().node,
                                field.name
                            ),
                        )
                        .with("node", id_of(self.rec().node.as_term()).unwrap_or_default())
                        .with("predicate", field.predicate.as_str())
                        .with("values", n),
                    )),
                }
            }
        }
    }
}

/// Assemble the response data from the groups' rows. Returns the data (`None` when a
/// null reached the root) and the errors.
#[allow(clippy::too_many_arguments)]
pub fn assemble(
    c: &Compiled,
    plan: &Plan,
    data: &[Data],
    doc: &Valid<ExecutableDocument>,
    op: &Operation,
    vars: &Valid<JsonMap>,
    max_nodes: u64,
    commit: u64,
) -> Result<(Option<J>, Vec<GqlError>, u64), GqlError> {
    let cx = Cx {
        c,
        plan,
        data,
        errors: RefCell::new(Vec::new()),
        nodes: Cell::new(0),
        max_nodes,
        over: Cell::new(false),
        commit,
        root: if op.is_mutation() {
            "Mutation"
        } else {
            "Query"
        },
    };
    let root = RootObj { cx: &cx };
    let resp = Execution::new(&c.api, doc)
        .implementers_map(&c.implementers)
        .operation(op)
        .coerced_variable_values(vars)
        .enable_schema_introspection(true)
        .execute_sync(&root)
        .map_err(|e| GqlError::new(Code::BadUserInput, e.message().to_string()))?;
    if cx.over.get() {
        return Err(GqlError::new(
            Code::TooComplex,
            format!("the response holds more than {max_nodes} nodes"),
        )
        .with("limit", max_nodes));
    }
    let ours = cx.errors.into_inner();
    let mut errors = Vec::new();
    for e in resp.errors {
        let msg = e
            .message
            .strip_prefix("resolver error: ")
            .unwrap_or(&e.message);
        let mut g = match msg.strip_prefix(MARK).and_then(|i| i.parse::<usize>().ok()) {
            Some(i) if i < ours.len() => ours[i].clone(),
            _ => GqlError::new(Code::InvalidValue, msg.to_string()),
        };
        g.path = e
            .path
            .iter()
            .map(|s| serde_json::to_value(s).unwrap_or(J::Null))
            .collect();
        g.locations = e.locations.iter().map(|l| (l.line, l.column)).collect();
        errors.push(g);
    }
    let data = resp
        .data
        .map(|d| serde_json::to_value(d).unwrap_or(J::Null));
    Ok((data, errors, cx.nodes.get()))
}

/// `extensions.sparkles.plan` (§6.4).
pub fn explain(plan: &Plan, data: &[Data]) -> J {
    J::Array(
        plan.groups
            .iter()
            .zip(data)
            .enumerate()
            .map(|(i, (g, d))| {
                json!({
                    "group": i,
                    "path": g.path,
                    "parent": g.parent,
                    "kind": match g.kind {
                        GroupKind::Lookup { .. } => "lookup",
                        GroupKind::Node { .. } => "node",
                        GroupKind::Collection { .. } => "collection",
                        GroupKind::Count { .. } | GroupKind::ChildCount { .. } => "count",
                        GroupKind::Child { .. } => "child",
                        GroupKind::Values => "values",
                    },
                    "sparql": d.sparql,
                    "rows": d.rows,
                    "ms": (d.ms * 1000.0).round() / 1000.0,
                    "skipped": d.skipped,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod retained_input_tests {
    use super::*;
    use sparkles_core::sparql::{pool::QueryPool, query};
    use sparkles_core::store::{Store, StoreOptions};

    #[test]
    fn data_retains_genuine_parent_node_single_and_value_owners_after_query_drop() {
        let store = Store::in_memory(StoreOptions::default());
        let pool = QueryPool::new(16 << 20);
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            max_memory_bytes: Some(4 << 20),
            no_cache: true,
            ..Default::default()
        };
        let text = format!(
            "SELECT ?p ?n ?v WHERE {{ VALUES (?p ?n ?v) {{ (<urn:p> <urn:n> \"{}\") }} }}",
            "x".repeat(32 << 10)
        );
        let result = query(store.snapshot(), &text, &opts).unwrap();
        let parent = cell(&result, col(&result, "p"), 0).unwrap().unwrap();
        let node = cell(&result, col(&result, "n"), 0).unwrap().unwrap();
        let value = cell(&result, col(&result, "v"), 0).unwrap().unwrap();
        let mut data = Data::default();
        data.recs.push(Rec {
            node: node.clone(),
            id: Id::UNDEF,
            singles: vec![vec![value.clone()]],
            flags: vec![],
            pos: 0,
        });
        data.by_parent.insert(parent, vec![0]);
        data.values.insert(node, vec![vec![value]]);
        drop(result);
        drop(store);
        let last = data.clone();
        drop(data);
        assert_eq!(last.recs[0].node.as_term().to_string(), "<urn:n>");
        assert!(
            matches!(last.recs[0].singles[0][0].as_term(),Term::Literal(l) if l.value().len()==32 << 10)
        );
        assert_eq!(
            last.by_parent
                .get(&Term::NamedNode(oxrdf::NamedNode::new_unchecked("urn:p")))
                .unwrap(),
            &[0]
        );
        assert!(pool.granted() >= 32 << 10);
        drop(last);
        assert_eq!(pool.granted(), 0);
    }
    #[test]
    fn cell_preserves_real_decode_budget_and_late_cancellation_errors() {
        use sparkles_core::id::Id;
        use std::sync::atomic::{AtomicBool, Ordering};
        let store = Store::in_memory(StoreOptions::default());
        let mut write = store.write();
        let s = write
            .intern(&oxrdf::NamedNode::new_unchecked("urn:s").into())
            .unwrap();
        let p = write
            .intern(&oxrdf::NamedNode::new_unchecked("urn:p").into())
            .unwrap();
        let o = write
            .intern(&oxrdf::Literal::new_simple_literal("x".repeat(64 << 10)).into())
            .unwrap();
        write.insert([s, p, o, Id::DEFAULT_GRAPH]).unwrap();
        write.commit().unwrap();
        let result = query(
            store.snapshot(),
            "SELECT ?o WHERE { <urn:s> <urn:p> ?o }",
            &QueryOptions {
                max_memory_bytes: Some(16 << 10),
                no_cache: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            cell(&result, col(&result, "o"), 0).unwrap_err().code,
            Code::BudgetExceeded
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let result = query(
            store.snapshot(),
            "SELECT ?o WHERE { <urn:s> <urn:p> ?o }",
            &QueryOptions {
                cancel: Some(cancel.clone()),
                no_cache: true,
                ..Default::default()
            },
        )
        .unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(
            cell(&result, col(&result, "o"), 0).unwrap_err().code,
            Code::Cancelled
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Window;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// `parents` lists of `each` nodes, as a group without windows reads them.
    fn lists(parents: usize, each: usize) -> Data {
        let snap = sparkles_core::store::Store::in_memory(Default::default()).snapshot();
        let budget =
            sparkles_core::sparql::output::OutputBudget::for_request(snap, &Default::default())
                .unwrap();
        let term = |s: String| {
            let node = oxrdf::NamedNode::new_unchecked(s);
            budget.copy_term(node.as_ref().into()).unwrap()
        };
        let mut d = Data::default();
        for p in 0..parents {
            let items = (0..each)
                .map(|i| {
                    d.recs.push(Rec {
                        node: term(format!("urn:n:{p}:{i}")),
                        id: Id::UNDEF,
                        singles: Vec::new(),
                        flags: Vec::new(),
                        pos: 0,
                    });
                    d.recs.len() - 1
                })
                .collect();
            d.by_parent.insert(term(format!("urn:p:{p}")), items);
        }
        d
    }

    /// Run `f` with controls that cancel at check `stop_at`, and count the checks.
    fn checks<T>(stop_at: usize, f: impl FnOnce(&Controls<'_>) -> T) -> (T, usize) {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let opts = QueryOptions {
            cancellation: Some(sparkles_core::task::Cancellation::from_check(move || {
                count.fetch_add(1, Ordering::Relaxed) + 1 >= stop_at
            })),
            ..Default::default()
        };
        let r = f(&Controls::new(&opts, None));
        (r, asked.load(Ordering::Relaxed))
    }

    #[test]
    fn parents_and_pages_are_prepared_under_the_controls_of_the_request() {
        let d = lists(10, 2000);
        let (nodes, n) = checks(usize::MAX, |c| node_ids(&d, c));
        assert_eq!(nodes.unwrap().len(), 20_000);
        assert_eq!(n, 20_000_usize.div_ceil(1024));
        let (r, n) = checks(5, |c| node_ids(&d, c));
        assert_eq!((r.unwrap_err().code, n), (Code::Cancelled, 5));

        let window = Window {
            first: Some(1500),
            offset: 100,
            ..Default::default()
        };
        // ten lists in one pass, 1,500 items of each, and three passes over every record
        // or list that was read
        let place = |stop_at| {
            let mut d = lists(10, 2000);
            let r = checks(stop_at, |c| {
                place_children(&mut d, &window.span(), false, None, c)
            });
            (r, d)
        };
        let ((r, all), d) = place(usize::MAX);
        r.unwrap();
        assert!(all >= 2 * (1 + 10 + 20), "{all}");
        assert_eq!(d.recs.len(), 15_000);
        for (parent, items) in &d.by_parent {
            let p = parent.to_string().replace("urn:p:", "urn:n:");
            for (i, rec) in items.iter().enumerate() {
                let rec = &d.recs[*rec];
                assert_eq!(rec.pos, 100 + i as u64);
                assert_eq!(
                    rec.node.to_string(),
                    p.replace('>', &format!(":{}>", 100 + i))
                );
            }
        }
        for at in [1, 8, 20, 40, all] {
            let ((r, n), _) = place(at);
            assert!(matches!(r, Err(sparkles_core::Error::Cancelled)), "{at}");
            assert_eq!(n, at);
        }
        let opts = QueryOptions::default();
        let late = Controls::new(&opts, Some(Instant::now()));
        assert_eq!(node_ids(&d, &late).unwrap_err().code, Code::Timeout);
    }
}

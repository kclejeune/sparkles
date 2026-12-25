//! Quad-level plans of form changes (spec U02 §3.2): the values of flat fields, atomic
//! changes of nested blank-node children (§2.3.1) and `rdf:List` values.
//!
//! A stored blank label names data, never authority. A change touches a stored blank
//! node only when it is a visible value of a field that declares `sh:node`, on a chain of
//! such anchors from the root, and a save checks those anchors again under the writer
//! lock. New children take labels that no stored node has, so a client's label can never
//! alias a stored node.
//!
//! A field with a complex path writes the last triple of the path ([`paths`]).

use super::*;
use crate::store::WriteTxn;
use oxrdf::{BlankNode, NamedOrBlankNode};
use std::collections::HashMap;

pub(super) const RDF_FIRST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#first";
pub(super) const RDF_REST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest";
pub(super) const RDF_NIL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#nil";
/// The most members a list field lists, and a list change writes.
pub const MAX_LIST_ITEMS: usize = MAX_FIELD_VALUES;
/// The most quads that removing nested values deletes with them, over one change.
pub const MAX_SUBTREE_QUADS: usize = MAX_CHANGED_TERMS;
/// Labels of the blank nodes a change creates start with this, which no stored label does.
const FRESH: &str = "new";

/// A change to a nested blank-node child of a form (spec U02 §2.3.1), committed
/// atomically with the root's changes.
#[derive(Clone, Debug)]
pub struct NodeChange {
    /// The child: the stored label of a value of `field` on `parent`, as the nested model
    /// gives it, or a new label that the `add` of that field's change names. A label
    /// that the field's `add` names is always a new child, whatever it spells.
    pub node: BlankNode,
    /// the node the child hangs from: `None` for the root, else another entry's `node`
    pub parent: Option<BlankNode>,
    /// the id of the parent's field whose value the child is
    pub field: String,
    pub changes: Vec<FieldChange>,
    /// the values the form loaded, by changed field (an existing child only)
    pub expect: BTreeMap<String, Vec<Term>>,
}

/// Where the values of a changed field are stored, which a save compares with its plan.
type Signature = Vec<(String, Option<String>)>;

/// One quad a change deletes or inserts.
#[derive(Clone, Debug)]
pub(super) struct Op {
    insert: bool,
    quad: Quad,
}

/// A changed field, the node whose field it is and how its values compare.
#[derive(Clone)]
struct Changed {
    focus: Term,
    node: Option<Term>,
    id: String,
    path: FieldPath,
    list: bool,
    /// the graph new values of the node go to, as planned
    target: Option<String>,
}

/// A visible edge from a parent to an existing nested node that a change relies on.
#[derive(Clone)]
struct Anchor {
    parent: Term,
    parent_node: Option<Term>,
    field: String,
    path: FieldPath,
    child: Term,
    /// the child's target graph as planned, which its type or its edge can move
    target: Option<String>,
}

/// The quads a change deletes and inserts, and what its save checks under the writer.
pub(super) struct Plan {
    /// deletions first, then insertions
    ops: Vec<Op>,
    changed: Vec<Changed>,
    anchors: Vec<Anchor>,
    /// the stored blank nodes whose values the change removes
    removed: Vec<Term>,
    /// the deletions other than the removed children's own quads
    edges: Vec<Quad>,
    /// the removed children's quads, as planned
    subtree: BTreeSet<String>,
    /// the nodes whose validation the change can affect (new nodes by their plan labels)
    pub(super) touched: Vec<Term>,
    /// distinct changed triples in graphs of the validation data graph
    pub(super) quads: Vec<Quad>,
    /// the nested nodes of the change, with the term the request names them by and their
    /// fields, for mapping check results
    pub(super) nodes: Vec<(Term, Term, FormLayout)>,
    /// nested entries whose node no longer hangs from its parent: answered as conflicts
    pub(super) lost: Vec<FieldConflict>,
}

impl Plan {
    /// The change as SPARQL Update text, for previews. Without nested values it is a
    /// `DELETE DATA` and `INSERT DATA` request; stored blank nodes appear by their labels
    /// and new ones by their plan labels, which `DELETE DATA` cannot run.
    pub(super) fn update(&self) -> String {
        let block = |insert: bool| {
            let mut by: BTreeMap<Option<String>, Vec<String>> = BTreeMap::new();
            for op in self.ops.iter().filter(|o| o.insert == insert) {
                let g = match &op.quad.graph_name {
                    GraphName::NamedNode(n) => Some(n.as_str().to_string()),
                    _ => None,
                };
                by.entry(g).or_default().push(format!(
                    "{} {} {}",
                    op.quad.subject, op.quad.predicate, op.quad.object
                ));
            }
            let mut s = String::new();
            for (g, lines) in &by {
                match g {
                    None => {
                        for l in lines {
                            s.push_str(&format!("  {l} .\n"));
                        }
                    }
                    Some(g) => {
                        s.push_str(&format!("  GRAPH <{g}> {{\n"));
                        for l in lines {
                            s.push_str(&format!("    {l} .\n"));
                        }
                        s.push_str("  }\n");
                    }
                }
            }
            s
        };
        let mut update = String::new();
        if self.ops.iter().any(|o| !o.insert) {
            update.push_str(&format!("DELETE DATA {{\n{}}}", block(false)));
        }
        if self.ops.iter().any(|o| o.insert) {
            if !update.is_empty() {
                update.push_str(" ;\n");
            }
            update.push_str(&format!("INSERT DATA {{\n{}}}", block(true)));
        }
        update
    }
}

/// Apply a plan to a write transaction: delete by the ids of stored terms, insert with
/// new ids for the plan's new blank nodes. The transaction checks the caller's graph
/// grants on each quad and its triple protections at the commit. Answers the ids the new
/// blank nodes took.
pub(super) fn apply(
    txn: &mut WriteTxn<'_>,
    plan: &Plan,
    limits: &Limits,
) -> Result<HashMap<String, Id>> {
    let mut labels: HashMap<String, Id> = HashMap::new();
    let lookup = |txn: &WriteTxn<'_>, t: &Term| -> Option<Id> {
        match t {
            Term::BlankNode(b) => crate::store::parse_bnode_label(b.as_str()),
            t => crate::id::inline_id(t).or_else(|| txn.lookup_key(&crate::id::term_key(t))),
        }
    };
    for (i, op) in plan.ops.iter().enumerate() {
        if i % 256 == 0 {
            limits.check()?;
        }
        let subject: Term = op.quad.subject.clone().into();
        let graph = match &op.quad.graph_name {
            GraphName::DefaultGraph => None,
            GraphName::NamedNode(n) => Some(Term::NamedNode(n.clone())),
            GraphName::BlankNode(b) => Some(Term::BlankNode(b.clone())),
        };
        if op.insert {
            for t in [&subject, &op.quad.object] {
                if let Term::BlankNode(b) = t
                    && !b.as_str().starts_with(FRESH)
                    && !labels.contains_key(b.as_str())
                {
                    let id = crate::store::parse_bnode_label(b.as_str()).ok_or_else(|| {
                        Error::invalid(format!("_:{} is not a stored blank node", b.as_str()))
                    })?;
                    labels.insert(b.as_str().to_string(), id);
                }
            }
            let ids = txn.encode_quad(&op.quad, &mut labels)?;
            txn.insert(ids)?;
        } else {
            let ids = (
                lookup(txn, &subject),
                txn.lookup_key(&crate::id::iri_key(op.quad.predicate.as_str())),
                lookup(txn, &op.quad.object),
                match &graph {
                    None => Some(Id::DEFAULT_GRAPH),
                    Some(g) => lookup(txn, g),
                },
            );
            if let (Some(s), Some(p), Some(o), Some(g)) = ids {
                txn.delete([s, p, o, g])?;
            }
        }
    }
    labels.retain(|k, _| k.starts_with(FRESH));
    Ok(labels)
}

/// A term with a plan's new blank node replaced by the stored node it became.
pub(super) fn stored(t: &Term, fresh: &HashMap<String, Id>) -> Term {
    match t {
        Term::BlankNode(b) => match fresh.get(b.as_str()) {
            Some(id) => Term::BlankNode(BlankNode::new_unchecked(crate::id::bnode_label(
                id.payload(),
            ))),
            None => t.clone(),
        },
        t => t.clone(),
    }
}

/// A quad with a plan's new blank nodes replaced by the stored nodes they became.
pub(super) fn stored_quad(q: &Quad, fresh: &HashMap<String, Id>) -> Quad {
    let subject = match stored(&q.subject.clone().into(), fresh) {
        Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
        Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
        _ => q.subject.clone(),
    };
    Quad::new(
        subject,
        q.predicate.clone(),
        stored(&q.object, fresh),
        q.graph_name.clone(),
    )
}

fn subject_of(t: &Term) -> Result<NamedOrBlankNode> {
    match t {
        Term::NamedNode(n) => Ok(NamedOrBlankNode::NamedNode(n.clone())),
        Term::BlankNode(b) => Ok(NamedOrBlankNode::BlankNode(b.clone())),
        t => Err(Error::invalid(format!(
            "{t} cannot be the subject of a value"
        ))),
    }
}

fn graph_name(g: Option<&str>) -> GraphName {
    g.map_or(GraphName::DefaultGraph, |g| {
        GraphName::NamedNode(NamedNode::new_unchecked(g))
    })
}

/// An unknown term is distinct from a refused read, including when checking
/// incoming references on the original, unmasked state.
pub(super) fn quad_of(read: &Reader<'_>, q: [Id; 4]) -> Result<Option<Quad>> {
    let subject = match read.term(q[0])? {
        Some(Term::NamedNode(n)) => NamedOrBlankNode::NamedNode(n),
        Some(Term::BlankNode(b)) => NamedOrBlankNode::BlankNode(b),
        _ => return Ok(None),
    };
    let Some(predicate) = read.iri(q[1])? else {
        return Ok(None);
    };
    let graph = if q[3] == Id::DEFAULT_GRAPH {
        GraphName::DefaultGraph
    } else if q[3].tag() == crate::id::Tag::BNode {
        let Some(Term::BlankNode(b)) = read.term(q[3])? else {
            return Ok(None);
        };
        GraphName::BlankNode(b)
    } else {
        let Some(name) = read.iri(q[3])? else {
            return Ok(None);
        };
        GraphName::NamedNode(NamedNode::new_unchecked(name))
    };
    Ok(read
        .term(q[2])?
        .map(|object| Quad::new(subject, NamedNode::new_unchecked(predicate), object, graph)))
}

/// The quads that removing the stored blank nodes `roots` deletes with them: for each
/// node that no quad refers to once `deleted` are gone, in the state without the view's
/// mask, its outgoing quads the view sees, and so on through their blank objects. A node
/// that another quad still refers to is looked at again when a later deletion removes
/// one of its references. A seen quad in a graph the caller cannot write refuses the
/// change; hidden quads stay. A node with more references or quads than one scan reads
/// refuses the change, since its references cannot be ruled out.
fn subtree_at(
    raw: &Arc<Snapshot>,
    view: &Reader<'_>,
    write: Option<&GraphAccess>,
    roots: &[Term],
    deleted: &[Quad],
) -> Result<Vec<Quad>> {
    let prep = &view.limits.read;
    let mut scratch = prep.reserve(0)?;
    let mut gone = quad_keys(deleted, prep, &mut scratch)?;
    let mut out = Vec::new();
    let mut done = BTreeSet::new();
    let mut work = Vec::new();
    Buffer::reserve_in(&mut work, roots.len(), &mut scratch)?;
    for root in roots {
        work.push(copy_term(root, &mut scratch)?);
    }
    let everything = Reader {
        scope: None,
        snap: raw.clone(),
        access: None,
        masked: false,
        limits: view.limits.clone(),
    };
    let too_many = || {
        Error::invalid(format!(
            "removing nested values would read more than {MAX_SUBTREE_QUADS} quads of one node"
        ))
    };
    let mut next = 0;
    while next < work.len() {
        let current = next;
        next += 1;
        let node = &work[current];
        view.limits.unit()?;
        let key = render(node, prep, &mut scratch)?;
        if done.contains(&key) {
            continue;
        }
        let Some(id) = everything.lookup_term(node)? else {
            continue;
        };
        // another quad still refers to the node: only the removed edges go, and the
        // node is looked at again if a later deletion removes that reference
        let mut referenced = false;
        let refs = everything.scan(Perm::Osp, &[id.0], MAX_SUBTREE_QUADS + 1)?;
        for q in refs.iter() {
            let mut row = prep.reserve(0)?;
            match quad_of(&everything, *q)? {
                Some(quad) if gone.contains(&render(&quad, prep, &mut row)?) => {}
                _ => {
                    referenced = true;
                    break;
                }
            }
        }
        if referenced {
            continue;
        }
        if refs.len() > MAX_SUBTREE_QUADS {
            return Err(too_many());
        }
        scratch.grow_by(BTREE_NODE_BYTES)?;
        done.insert(key);
        let Some(vid) = view.lookup_term(node)? else {
            continue;
        };
        let own = view.scan(Perm::Spo, &[vid.0], MAX_SUBTREE_QUADS + 1)?;
        if own.len() > MAX_SUBTREE_QUADS {
            return Err(too_many());
        }
        for &q in own.iter() {
            let mut graph_held = view.limits.read.reserve(0)?;
            let Some(graph) = view.graph(q[3], &mut graph_held)? else {
                continue;
            };
            if !writable_in(write, graph.as_deref()) {
                return Err(Error::NotPermitted(format!(
                    "removing the nested value {} would delete a quad in {}, which you \
                     cannot write",
                    work[current],
                    graph.map_or("the default graph".into(), |g| format!("<{g}>"))
                )));
            }
            let Some(quad) = quad_of(view, q)? else {
                continue;
            };
            scratch.grow_by(BTREE_NODE_BYTES)?;
            if gone.insert(render(&quad, prep, &mut scratch)?) {
                if let Term::BlankNode(_) = &quad.object {
                    Buffer::reserve_in(&mut work, 1, &mut scratch)?;
                    work.push(copy_term(&quad.object, &mut scratch)?);
                }
                Buffer::reserve_in(&mut out, 1, &mut view.limits.held.borrow_mut())?;
                out.push(quad);
                if out.len() > MAX_SUBTREE_QUADS {
                    return Err(Error::invalid(format!(
                        "removing nested values would delete more than {MAX_SUBTREE_QUADS} quads"
                    )));
                }
            }
        }
    }
    Ok(out)
}

/// A node of a change: the root, or a nested entry resolved against the planned state.
struct Node<'b> {
    term: Term,
    built: Owner<'b>,
    new: bool,
    /// the entry's label (`None`: the root)
    label: Option<BlankNode>,
    /// the entry's index in `FormChange::nested`
    entry: Option<usize>,
}

enum Owner<'b> {
    Root(&'b Built),
    Child(Box<Built>),
}

impl std::ops::Deref for Owner<'_> {
    type Target = Built;
    fn deref(&self) -> &Built {
        match self {
            Owner::Root(b) => b,
            Owner::Child(b) => b,
        }
    }
}

/// What planning collects over the nodes of a change.
#[derive(Default)]
struct Acc {
    del: Vec<Quad>,
    ins: Vec<Quad>,
    quads: Vec<Quad>,
    touched: Vec<Term>,
    changed: Vec<Changed>,
    removed: Vec<Term>,
    fresh: usize,
    /// the changed fields with a complex path
    traced: Vec<Traced>,
}

/// What a changed field with a complex path read, and its own operations in [`Acc`].
struct Traced {
    name: String,
    slots: BTreeSet<String>,
    del: std::ops::Range<usize>,
    ins: std::ops::Range<usize>,
}

impl Acc {
    fn fresh(&mut self) -> Term {
        let t = Term::BlankNode(BlankNode::new_unchecked(format!("{FRESH}{}", self.fresh)));
        self.fresh += 1;
        t
    }

    /// Refuse a change that writes an edge the path of another of its fields follows.
    /// The values of that field would then come from a state its plan did not read.
    fn check_traced(&self, limits: &Limits) -> Result<()> {
        for field in &self.traced {
            let others = |own: &std::ops::Range<usize>, i: usize| !own.contains(&i);
            for quad in self
                .del
                .iter()
                .enumerate()
                .filter(|(i, _)| others(&field.del, *i))
                .chain(
                    self.ins
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| others(&field.ins, *i)),
                )
                .map(|(_, quad)| quad)
            {
                limits.unit()?;
                if paths::edge_keys(quad)
                    .iter()
                    .any(|key| field.slots.contains(key))
                {
                    return Err(Error::invalid(format!(
                        "field {} follows <{}> on {}, which the same change writes: save the \
                         two changes one after the other",
                        field.name,
                        quad.predicate.as_str(),
                        quad.subject
                    )));
                }
            }
        }
        Ok(())
    }
}

/// The number of terms a change names, over its fields, lists and nested entries.
fn change_terms(change: &FormChange) -> usize {
    let field =
        |c: &FieldChange| c.add.len() + c.remove.len() + c.list.as_ref().map_or(0, Vec::len);
    change.changes.iter().map(field).sum::<usize>()
        + change
            .nested
            .iter()
            .map(|n| 1 + n.changes.iter().map(field).sum::<usize>())
            .sum::<usize>()
}

impl Built {
    /// The plan of a change, after checking it against the fields of every node it names.
    pub(super) fn plan(&self, change: &FormChange, track: bool) -> Result<Plan> {
        let terms = change_terms(change);
        if terms > MAX_CHANGED_TERMS {
            return Err(Error::invalid(format!(
                "a change may remove and add at most {MAX_CHANGED_TERMS} terms, not {terms}"
            )));
        }
        let read = self.read()?;
        let mut acc = Acc::default();
        if let Some(c) = &self.new_class {
            // a new instance takes an IRI nothing describes yet
            if describes(&read, &self.focus)? {
                return Err(used_iri(&self.focus));
            }
            if !self.writable_graph(self.target.as_deref()) {
                return Err(Error::NotPermitted(format!(
                    "new values go to {}, which you cannot write",
                    self.target
                        .as_deref()
                        .map_or("the default graph".into(), |g| format!("<{g}>"))
                )));
            }
            let rdf_type = NamedNode::new_unchecked(RDF_TYPE);
            let ty = Term::NamedNode(c.clone());
            acc.ins.push(Quad::new(
                subject_of(&self.focus)?,
                rdf_type.clone(),
                ty.clone(),
                graph_name(self.target.as_deref()),
            ));
            if track {
                self.change_quad(
                    &mut acc.quads,
                    &self.focus,
                    &rdf_type,
                    &ty,
                    self.target.as_deref(),
                )?;
            }
        }
        drop(read);
        let (nodes, anchors, lost) = self.resolve(change)?;
        acc.touched.push(self.focus.clone());
        for i in 0..nodes.len() {
            let n = &nodes[i];
            if i > 0 {
                acc.touched.push(n.term.clone());
            }
            let changes = match n.entry {
                None => &change.changes,
                Some(e) => &change.nested[e].changes,
            };
            n.built
                .plan_fields(changes, i, &nodes, change, track, &mut acc)?;
        }
        // the removed children's own quads, when nothing else refers to them
        let mut edges = Vec::new();
        if !acc.removed.is_empty() {
            let mut held = self.limits.held.borrow_mut();
            Buffer::reserve_in(&mut edges, acc.del.len(), &mut held)?;
            for q in &acc.del {
                let subject = match &q.subject {
                    NamedOrBlankNode::NamedNode(n) => n.as_str(),
                    NamedOrBlankNode::BlankNode(b) => b.as_str(),
                };
                let graph = match &q.graph_name {
                    GraphName::NamedNode(n) => n.as_str(),
                    GraphName::BlankNode(b) => b.as_str(),
                    GraphName::DefaultGraph => "",
                };
                held.grow_by((subject.len() + q.predicate.as_str().len() + graph.len()) as u64)?;
                held.grow_by(term_heap_bytes(&q.object) as u64)?;
                edges.push(q.clone());
            }
        }
        let subtree = if acc.removed.is_empty() {
            Vec::new()
        } else {
            let view = self.read()?;
            subtree_at(
                &self.raw,
                &view,
                self.write_access.as_deref(),
                &acc.removed,
                &acc.del,
            )?
        };
        for q in &subtree {
            let subject: Term = q.subject.clone().into();
            if nodes.iter().skip(1).any(|n| !n.new && n.term == subject) {
                return Err(Error::invalid(format!(
                    "the change removes the nested node {subject} and also changes it"
                )));
            }
            if track {
                let g = match &q.graph_name {
                    GraphName::NamedNode(n) => Some(n.as_str()),
                    _ => None,
                };
                self.change_quad(&mut acc.quads, &subject, &q.predicate, &q.object, g)?;
            }
        }
        let subtree_keys = quad_keys(
            &subtree,
            &self.limits.read,
            &mut self.limits.held.borrow_mut(),
        )?;
        acc.del.extend(subtree);
        // the quads that go with a removed child count too
        acc.check_traced(&self.limits)?;
        // a change whose only nodes are lost answers their conflicts instead
        if acc.del.is_empty() && acc.ins.is_empty() && lost.is_empty() {
            return Err(Error::invalid("the change changes nothing"));
        }
        if acc.del.len() + acc.ins.len() > MAX_CHANGED_TERMS + MAX_SUBTREE_QUADS {
            return Err(Error::invalid("the change writes too many quads"));
        }
        let mut seen = BTreeSet::new();
        acc.touched.retain(|t| seen.insert(t.to_string()));
        edges.dedup_by(|a, b| a == b);
        Ok(Plan {
            ops: acc
                .del
                .into_iter()
                .map(|quad| Op {
                    insert: false,
                    quad,
                })
                .chain(acc.ins.into_iter().map(|quad| Op { insert: true, quad }))
                .collect(),
            changed: acc.changed,
            anchors,
            removed: acc.removed,
            edges,
            subtree: subtree_keys,
            touched: acc.touched,
            quads: acc.quads,
            nodes: nodes
                .iter()
                .skip(1)
                .map(|n| {
                    let named = n
                        .label
                        .clone()
                        .map_or_else(|| n.term.clone(), Term::BlankNode);
                    (n.term.clone(), named, n.built.layout.clone())
                })
                .collect(),
            lost,
        })
    }

    /// The nested entries of a change, resolved in parent order from the root: a new
    /// child that its parent field's `add` names, or a pooled child that is a visible
    /// value of that field now. An entry whose child no longer hangs from its parent is
    /// lost, with the entries below it, and answered as a conflict on the parent's field.
    #[allow(clippy::type_complexity)]
    fn resolve(
        &self,
        change: &FormChange,
    ) -> Result<(Vec<Node<'_>>, Vec<Anchor>, Vec<FieldConflict>)> {
        let mut nodes = vec![Node {
            term: self.focus.clone(),
            built: Owner::Root(self),
            new: false,
            label: None,
            entry: None,
        }];
        let mut anchors = Vec::new();
        let mut lost: Vec<FieldConflict> = Vec::new();
        let mut lost_labels = BTreeSet::new();
        if change.nested.is_empty() {
            return Ok((nodes, anchors, lost));
        }
        let mut labels = self.limits.read.reserve(0)?;
        let mut seen = BTreeSet::new();
        for e in &change.nested {
            // Both the seen and lost sets borrow their labels from the change.
            labels.grow_by(2 * BTREE_NODE_BYTES)?;
            if !seen.insert(e.node.as_str()) {
                return Err(Error::invalid(format!(
                    "nested: _:{} has two entries",
                    e.node.as_str()
                )));
            }
        }
        let mut pool: Option<nested::Pool> = None;
        let mut pending: Vec<usize> = (0..change.nested.len()).collect();
        while !pending.is_empty() {
            let mut next = Vec::new();
            let before = pending.len();
            for i in pending {
                self.limits.unit()?;
                let e = &change.nested[i];
                if let Some(p) = &e.parent
                    && lost_labels.contains(p.as_str())
                {
                    lost_labels.insert(e.node.as_str());
                    continue;
                }
                let Some(pi) = (match &e.parent {
                    None => Some(0),
                    Some(p) => nodes.iter().position(|n| n.label.as_ref() == Some(p)),
                }) else {
                    next.push(i);
                    continue;
                };
                let parent = &nodes[pi];
                let f = parent
                    .built
                    .layout
                    .fields
                    .iter()
                    .find(|f| f.id() == e.field)
                    .filter(|f| {
                        let t = parent.built.target.as_ref().map(|g| graph_term(g));
                        !parent.built.hidden(f, t.as_ref())
                    })
                    .ok_or_else(|| {
                        Error::invalid(format!("nested: no field {} on {}", e.field, parent.term))
                    })?;
                if f.constraints.node.is_empty() {
                    return Err(Error::invalid(format!(
                        "nested: field {} declares no sh:node, so its values are not nested \
                         forms",
                        e.field
                    )));
                }
                let child_term = Term::BlankNode(e.node.clone());
                let parent_changes = match parent.entry {
                    None => &change.changes,
                    Some(pe) => &change.nested[pe].changes,
                };
                let added = parent_changes
                    .iter()
                    .find(|c| c.field == e.field && c.add.contains(&child_term));
                if let Some(added) = added {
                    // the child's values go to the graph of the edge that reaches it
                    let target = match &f.path {
                        FieldPath::Complex(path) => {
                            let read = parent.built.read()?;
                            let found =
                                read.follow_all(&parent.term, path, parent.built.placement())?;
                            let k = added.add.iter().position(|v| *v == child_term);
                            let site = found.place(added, k.unwrap_or(0)).map_err(|why| {
                                Error::invalid(format!("field {}: {why}", e.field))
                            })?;
                            found.sites[site].target.clone()
                        }
                        _ => parent.built.target.clone(),
                    };
                    let shapes: Vec<usize> = f
                        .constraints
                        .node
                        .iter()
                        .filter_map(|t| self.shapes.shape_id(t))
                        .collect();
                    let term = Term::BlankNode(BlankNode::new_unchecked(format!(
                        "{FRESH}c{}",
                        nodes.len()
                    )));
                    let built = parent.built.fresh_child(&term, &shapes, target)?;
                    nodes.push(Node {
                        term,
                        built: Owner::Child(Box::new(built)),
                        new: true,
                        label: Some(e.node.clone()),
                        entry: Some(i),
                    });
                    continue;
                }
                if parent.new {
                    return Err(Error::invalid(format!(
                        "nested: _:{} hangs from a new node, so it must be new too: name it in \
                         the add of field {}",
                        e.node.as_str(),
                        e.field
                    )));
                }
                // the child must be a visible value of the parent's field now
                let values = parent.built.read()?.all_values(
                    &parent.term,
                    &f.path,
                    parent.built.placement(),
                )?;
                let anchor_graph = values
                    .iter()
                    .find(|v| v.term == child_term)
                    .map(|v| v.graph.as_deref());
                let Some(anchor_graph) = anchor_graph else {
                    lost_labels.insert(e.node.as_str());
                    if !lost.iter().any(|c| {
                        c.id == e.field
                            && match (&c.node, &parent.label) {
                                (None, None) => true,
                                (Some(Term::BlankNode(a)), Some(b)) => a == b,
                                _ => false,
                            }
                    }) {
                        let prep = &self.limits.read;
                        let mut held = self.limits.held.borrow_mut();
                        Buffer::reserve_in(&mut lost, 1, &mut held)?;
                        let mut now = Vec::new();
                        Buffer::reserve_in(&mut now, values.len(), &mut held)?;
                        now.extend(values.into_iter().map(|v| v.term));
                        lost.push(FieldConflict {
                            id: prep.copy_string(&e.field, &mut held)?,
                            node: copy_label(parent.label.as_ref(), &mut held)?,
                            now,
                        });
                    }
                    continue;
                };
                if pool.is_none() {
                    pool = Some(self.pool(true, "")?.1);
                }
                let pooled = pool
                    .as_ref()
                    .and_then(|p| p.get(&child_term))
                    .ok_or_else(|| {
                        Error::invalid(format!(
                            "nested: _:{} is not a nested node of this form",
                            e.node.as_str()
                        ))
                    })?;
                let shapes = pooled.shapes.to_vec();
                let prep = &self.limits.read;
                let anchor_graph = anchor_graph
                    .map(|g| prep.copy_string(g, &mut self.limits.held.borrow_mut()))
                    .transpose()?;
                let built = self.child(&child_term, &shapes, Some(anchor_graph))?;
                let mut held = self.limits.held.borrow_mut();
                Buffer::reserve_in(&mut anchors, 1, &mut held)?;
                anchors.push(Anchor {
                    parent: copy_term(&parent.term, &mut held)?,
                    parent_node: copy_label(parent.label.as_ref(), &mut held)?,
                    field: prep.copy_string(&e.field, &mut held)?,
                    path: copy_path(&f.path, &mut held)?,
                    child: copy_term(&child_term, &mut held)?,
                    target: built
                        .target
                        .as_deref()
                        .map(|g| prep.copy_string(g, &mut held))
                        .transpose()?,
                });
                drop(held);
                nodes.push(Node {
                    term: child_term,
                    built: Owner::Child(Box::new(built)),
                    new: false,
                    label: Some(e.node.clone()),
                    entry: Some(i),
                });
            }
            if next.len() == before {
                let e = &change.nested[next[0]];
                return Err(Error::invalid(format!(
                    "nested: the parent of _:{} is neither the root nor another entry",
                    e.node.as_str()
                )));
            }
            pending = next;
        }
        Ok((nodes, anchors, lost))
    }

    /// Plan the field changes of one node of a change into `acc`.
    fn plan_fields(
        &self,
        changes: &[FieldChange],
        me: usize,
        nodes: &[Node<'_>],
        change: &FormChange,
        track: bool,
        acc: &mut Acc,
    ) -> Result<()> {
        let read = self.read()?;
        let node = &nodes[me];
        let focus = &self.focus;
        let target = self.target.as_ref().map(|g| graph_term(g));
        let target_name = || {
            self.target
                .as_deref()
                .map_or("the default graph".into(), |g| format!("<{g}>"))
        };
        let on = match &node.label {
            None => String::new(),
            Some(l) => format!(" of _:{}", l.as_str()),
        };
        for c in changes {
            let f = self
                .layout
                .fields
                .iter()
                .find(|f| f.id() == c.field)
                .filter(|f| !self.hidden(f, target.as_ref()))
                .ok_or_else(|| Error::invalid(format!("no field {}{on} in this form", c.field)))?;
            if c.add.is_empty() && c.remove.is_empty() && c.list.is_none() {
                continue;
            }
            if f.read_only {
                return Err(Error::NotPermitted(format!(
                    "field {}{on} is read-only (dash:readOnly)",
                    c.field
                )));
            }
            if let FieldPath::Complex(path) = &f.path {
                self.plan_path(c, f, path, &read, me, nodes, change, track, acc)?;
                self.push_changed(c, f, node, acc)?;
                continue;
            }
            if self.protected(f, target.as_ref()) {
                return Err(Error::NotPermitted(format!(
                    "your access protects the predicate of field {}{on} from writes",
                    c.field
                )));
            }
            let p = f.path.predicate().expect("a predicate or inverse path");
            let inverse = matches!(f.path, FieldPath::Inverse(_));
            let nested_field = !f.constraints.node.is_empty();
            let is_list = f.constraints.list.is_some();
            if is_list != c.list.is_some() {
                return Err(Error::invalid(if is_list {
                    format!("field {}{on} is a list: change it with list", c.field)
                } else {
                    format!("field {}{on} is not a list field", c.field)
                }));
            }
            if is_list && (inverse || !c.add.is_empty() || !c.remove.is_empty()) {
                return Err(Error::invalid(format!(
                    "field {}{on}: a list change names its members in list alone",
                    c.field
                )));
            }
            // the quad of one value, with the value as object, or as subject on an inverse path
            let edge = |v: &Term, graph: Option<&str>| -> Result<Quad> {
                if inverse {
                    let Term::NamedNode(s) = v else {
                        return Err(Error::invalid(format!(
                            "field {}{on} has an inverse path: its values are IRIs",
                            c.field
                        )));
                    };
                    Ok(Quad::new(
                        s.clone(),
                        p.clone(),
                        focus.clone(),
                        graph_name(graph),
                    ))
                } else {
                    Ok(Quad::new(
                        subject_of(focus)?,
                        p.clone(),
                        v.clone(),
                        graph_name(graph),
                    ))
                }
            };
            let stored = read.values(focus, &f.path)?;
            editable_size(&format!("{}{on}", c.field), stored.len())?;
            let remove = |acc: &mut Acc, v: &Term| -> Result<()> {
                let mut found = false;
                for value in stored.iter().filter(|s| s.term == *v) {
                    found = true;
                    let g = &value.graph;
                    if !self.writable_graph(g.as_deref()) {
                        return Err(Error::NotPermitted(format!(
                            "field {}{on}: the value {v} is in a graph you cannot write",
                            c.field
                        )));
                    }
                    let q = edge(v, g.as_deref())?;
                    if track {
                        self.change_quad(
                            &mut acc.quads,
                            &q.subject.clone().into(),
                            p,
                            &q.object,
                            g.as_deref(),
                        )?;
                    }
                    acc.del.push(q);
                }
                match v {
                    Term::NamedNode(_) => acc.touched.push(v.clone()),
                    Term::BlankNode(_) if found => {
                        let mut held = self.limits.held.borrow_mut();
                        Buffer::reserve_in(&mut acc.removed, 1, &mut held)?;
                        acc.removed.push(copy_term(v, &mut held)?);
                    }
                    _ => {}
                }
                Ok(())
            };
            for v in &c.remove {
                if let Term::BlankNode(b) = v {
                    if !nested_field || inverse {
                        return Err(Error::invalid(format!(
                            "field {}{on}: a blank node cannot be named in a change",
                            c.field
                        )));
                    }
                    if nodes.iter().any(|n| !n.new && n.label.as_ref() == Some(b)) {
                        return Err(Error::invalid(format!(
                            "the change removes the nested node _:{} and also changes it",
                            b.as_str()
                        )));
                    }
                }
                remove(acc, v)?;
            }
            let adds = !c.add.is_empty() || c.list.is_some();
            if adds && !self.writable_graph(self.target.as_deref()) {
                return Err(Error::NotPermitted(format!(
                    "new values go to {}, which you cannot write",
                    target_name()
                )));
            }
            let insert = |acc: &mut Acc, s: &Term, pred: &NamedNode, o: &Term| -> Result<()> {
                let q = Quad::new(
                    subject_of(s)?,
                    pred.clone(),
                    o.clone(),
                    graph_name(self.target.as_deref()),
                );
                if track {
                    self.change_quad(&mut acc.quads, s, pred, o, self.target.as_deref())?;
                }
                acc.ins.push(q);
                Ok(())
            };
            if let Some(items) = &c.list {
                if items.len() > MAX_LIST_ITEMS {
                    return Err(Error::invalid(format!(
                        "field {}{on}: a list takes at most {MAX_LIST_ITEMS} members",
                        c.field
                    )));
                }
                // a field edits one well-formed list, as the model offers it
                if stored.len() > 1 || {
                    let mut bad = false;
                    for v in &stored {
                        bad |= read.list_items(&v.term)?.is_none();
                    }
                    bad
                } {
                    return Err(Error::NotPermitted(format!(
                        "field {}{on} does not hold one well-formed list, so it is read-only",
                        c.field
                    )));
                }
                // The single stored list goes, with its cells.
                if let Some(head) = stored.first() {
                    remove(acc, &head.term)?;
                }
                let first = NamedNode::new_unchecked(RDF_FIRST);
                let rest = NamedNode::new_unchecked(RDF_REST);
                let nil = Term::NamedNode(NamedNode::new_unchecked(RDF_NIL));
                let cells: Vec<Term> = items.iter().map(|_| acc.fresh()).collect();
                insert(acc, focus, p, cells.first().unwrap_or(&nil))?;
                for (k, item) in items.iter().enumerate() {
                    if !matches!(item, Term::NamedNode(_) | Term::Literal(_)) {
                        return Err(Error::invalid(format!(
                            "field {}{on}: list members are IRIs or literals",
                            c.field
                        )));
                    }
                    insert(acc, &cells[k], &first, item)?;
                    insert(acc, &cells[k], &rest, cells.get(k + 1).unwrap_or(&nil))?;
                    if let Term::NamedNode(_) = item {
                        acc.touched.push(item.clone());
                    }
                }
            }
            for v in &c.add {
                let value = match v {
                    Term::BlankNode(b) => {
                        new_child(b, c, node, nodes, change, nested_field && !inverse, &on)?
                    }
                    v => v.clone(),
                };
                let q = edge(&value, self.target.as_deref())?;
                if track {
                    self.change_quad(
                        &mut acc.quads,
                        &q.subject.clone().into(),
                        p,
                        &q.object,
                        self.target.as_deref(),
                    )?;
                }
                acc.ins.push(q);
                if let Term::NamedNode(_) = v {
                    acc.touched.push(v.clone());
                }
            }
            self.push_changed(c, f, node, acc)?;
        }
        Ok(())
    }

    /// Record a changed field of an existing node for the checks of a save.
    fn push_changed(
        &self,
        c: &FieldChange,
        f: &FormField,
        node: &Node<'_>,
        acc: &mut Acc,
    ) -> Result<()> {
        if node.new
            || acc
                .changed
                .iter()
                .any(|x| x.id == c.field && x.focus == self.focus)
        {
            return Ok(());
        }
        let prep = &self.limits.read;
        let mut held = self.limits.held.borrow_mut();
        Buffer::reserve_in(&mut acc.changed, 1, &mut held)?;
        let target = self
            .target
            .as_deref()
            .map(|g| prep.copy_string(g, &mut held))
            .transpose()?;
        acc.changed.push(Changed {
            focus: copy_term(&self.focus, &mut held)?,
            node: copy_label(node.label.as_ref(), &mut held)?,
            id: prep.copy_string(&c.field, &mut held)?,
            path: copy_path(&f.path, &mut held)?,
            list: f.constraints.list.is_some(),
            target,
        });
        Ok(())
    }

    /// Plan the change of a field with a complex path: each removed value loses the one
    /// triple the path names for it, and each new value gets a triple at the path's only
    /// site, or at the site of the value it takes the place of.
    #[allow(clippy::too_many_arguments)]
    fn plan_path(
        &self,
        c: &FieldChange,
        f: &FormField,
        path: &sparkles_shacl::PropertyPath,
        read: &Reader<'_>,
        me: usize,
        nodes: &[Node<'_>],
        change: &FormChange,
        track: bool,
        acc: &mut Acc,
    ) -> Result<()> {
        let node = &nodes[me];
        let on = match &node.label {
            None => String::new(),
            Some(l) => format!(" of _:{}", l.as_str()),
        };
        let name = format!("{}{on}", c.field);
        if c.list.is_some() || f.constraints.list.is_some() {
            return Err(Error::invalid(format!(
                "field {name} has a list at the end of a complex path, which a form cannot \
                 change"
            )));
        }
        if acc.traced.iter().any(|t| t.name == name) {
            return Err(Error::invalid(format!("field {name} is changed twice")));
        }
        let mut found = read.follow_all(&self.focus, path, self.placement())?;
        editable_size(&name, found.values.len())?;
        let slots = found.slots(read, &self.focus)?;
        let (del, ins) = (acc.del.len(), acc.ins.len());
        let permitted = |predicate: &NamedNode, graph: Option<&str>| match self
            .edge_blocked(predicate, graph)
        {
            None => Ok(()),
            Some("protected") => Err(Error::NotPermitted(format!(
                "your access protects <{}>, which field {name} writes",
                predicate.as_str()
            ))),
            Some(_) => Err(Error::NotPermitted(format!(
                "field {name} writes to {}, which you cannot write",
                graph.map_or("the default graph".into(), |g| format!("<{g}>"))
            ))),
        };
        let mut removed = Vec::new();
        for v in &c.remove {
            if let Term::BlankNode(b) = v {
                if f.constraints.node.is_empty() {
                    return Err(Error::invalid(format!(
                        "field {name}: a blank node cannot be named in a change"
                    )));
                }
                if nodes.iter().any(|n| !n.new && n.label.as_ref() == Some(b)) {
                    return Err(Error::invalid(format!(
                        "the change removes the nested node _:{} and also changes it",
                        b.as_str()
                    )));
                }
            }
            let rows: Vec<usize> = (0..found.values.len())
                .filter(|&i| found.values[i].value.term == *v)
                .collect();
            for &i in &rows {
                let row = &found.values[i];
                let Some(site) = row.site.map(|s| &found.sites[s]) else {
                    return Err(Error::invalid(format!(
                        "field {name}: the path does not name one triple for {v}, so a form \
                         cannot remove it"
                    )));
                };
                let graph = row.value.graph.as_deref();
                permitted(&site.predicate, graph)?;
                let q = site_quad(site, v, graph, &name)?;
                if track {
                    let subject = q.subject.clone().into();
                    self.change_quad(&mut acc.quads, &subject, &q.predicate, &q.object, graph)?;
                }
                acc.del.push(q);
                acc.touched.push(site.node.clone());
            }
            match v {
                Term::NamedNode(_) => acc.touched.push(v.clone()),
                Term::BlankNode(_) if !rows.is_empty() => {
                    let mut held = self.limits.held.borrow_mut();
                    Buffer::reserve_in(&mut acc.removed, 1, &mut held)?;
                    acc.removed.push(copy_term(v, &mut held)?);
                }
                _ => {}
            }
            removed.extend(rows);
        }
        let mut kept = Vec::new();
        for (k, v) in c.add.iter().enumerate() {
            let at = found
                .place(c, k)
                .map_err(|why| Error::invalid(format!("field {name}: {why}")))?;
            kept.push(at);
            let site = &found.sites[at];
            let target = site.target.as_deref();
            permitted(&site.predicate, target)?;
            let value = match v {
                Term::BlankNode(b) => {
                    let nested = !f.constraints.node.is_empty() && !site.inverse;
                    new_child(b, c, node, nodes, change, nested, &on)?
                }
                v => v.clone(),
            };
            let q = site_quad(site, &value, target, &name)?;
            if track {
                let subject = q.subject.clone().into();
                self.change_quad(&mut acc.quads, &subject, &q.predicate, &q.object, target)?;
            }
            acc.ins.push(q);
            acc.touched.push(site.node.clone());
            if let Term::NamedNode(_) = v {
                acc.touched.push(v.clone());
            }
        }
        if !found.without(&self.limits, &removed, &kept)? {
            return Err(Error::invalid(format!(
                "field {name}: removing these values together would change other values of \
                 the path, so remove them one after the other"
            )));
        }
        acc.traced.push(Traced {
            name,
            slots,
            del: del..acc.del.len(),
            ins: ins..acc.ins.len(),
        });
        Ok(())
    }

    /// Add a changed triple to the validation's change set when it lies in a graph of
    /// the validation's data graph.
    pub(super) fn change_quad(
        &self,
        out: &mut Vec<Quad>,
        subject: &Term,
        predicate: &NamedNode,
        object: &Term,
        graph: Option<&str>,
    ) -> Result<()> {
        let name = graph.unwrap_or(crate::sparql::ctx::DEFAULT_GRAPH_IRI);
        if self.vopts.exclude_graphs.iter().any(|x| x == name) {
            return Ok(());
        }
        let selected = match self.vopts.data_graph.as_deref() {
            None => self.snap.union_default_graph || graph.is_none(),
            Some("urn:x-arq:UnionGraph") => true,
            Some("urn:x-arq:DefaultGraph") => graph.is_none(),
            Some(g) => graph == Some(g),
        } || graph.is_some_and(|g| self.vopts.extra_graphs.iter().any(|x| x == g));
        if !selected {
            return Ok(());
        }
        let subject = subject_of(subject)?;
        // A triple present in several selected graphs is one validation dependency.
        // Compare before cloning values so graph multiplicity cannot multiply retained terms.
        if out
            .iter()
            .any(|q| q.subject == subject && q.predicate == *predicate && q.object == *object)
        {
            return Ok(());
        }
        if out.len() > MAX_CHANGED_TERMS + MAX_SUBTREE_QUADS {
            return Err(Error::invalid(
                "form validation change admission exceeded its bound",
            ));
        }
        out.push(Quad::new(
            subject,
            predicate.clone(),
            object.clone(),
            graph_name(graph),
        ));
        Ok(())
    }
}

/// Refuse a change to a field with more values than the model lists, which shows it
/// read-only.
fn editable_size(name: &str, values: usize) -> Result<()> {
    if values > MAX_FIELD_VALUES {
        return Err(Error::NotPermitted(format!(
            "field {name} holds more than {MAX_FIELD_VALUES} values, so it is read-only"
        )));
    }
    Ok(())
}

/// The new nested child that the blank node `b` in the `add` of `c` names.
fn new_child(
    b: &BlankNode,
    c: &FieldChange,
    parent: &Node<'_>,
    nodes: &[Node<'_>],
    change: &FormChange,
    allowed: bool,
    on: &str,
) -> Result<Term> {
    nodes
        .iter()
        .find(|n| {
            allowed
                && n.new
                && n.label.as_ref() == Some(b)
                && n.entry.is_some_and(|e| {
                    change.nested[e].field == c.field && change.nested[e].parent == parent.label
                })
        })
        .map(|n| n.term.clone())
        .ok_or_else(|| {
            Error::invalid(format!(
                "field {}{on}: the blank node _:{} in add must be a new nested node that \
                 nested describes under this field",
                c.field,
                b.as_str()
            ))
        })
}

/// The quad of one value of a complex path at a site.
fn site_quad(site: &paths::Site, v: &Term, graph: Option<&str>, name: &str) -> Result<Quad> {
    let (subject, object) = if site.inverse {
        let Term::NamedNode(s) = v else {
            return Err(Error::invalid(format!(
                "field {name} ends with an inverse step: its values are IRIs"
            )));
        };
        (s.clone().into(), site.node.clone())
    } else {
        (subject_of(&site.node)?, v.clone())
    };
    Ok(Quad::new(
        subject,
        site.predicate.clone(),
        object,
        graph_name(graph),
    ))
}

impl paths::PathValues {
    /// The site of the `k`th added value of a change: the only site of the path, or that
    /// of the value it takes the place of.
    fn place(&self, change: &FieldChange, k: usize) -> std::result::Result<usize, String> {
        if let Some(open) = self.open {
            return Ok(open);
        }
        let Some(old) = change.remove.get(k) else {
            return Err(
                "the path does not end at one node, so a new value has to take the place of a \
                 value that the change removes"
                    .into(),
            );
        };
        self.values
            .iter()
            .find(|v| v.value.term == *old)
            .and_then(|v| v.site)
            .ok_or_else(|| {
                format!("the path does not name one triple for {old}, so a form cannot replace it")
            })
    }
}

impl Reader<'_> {
    /// The values of any path at `focus`, with their graphs.
    fn all_values(
        &self,
        focus: &Term,
        path: &FieldPath,
        placement: Placement<'_>,
    ) -> Result<Vec<FormValue>> {
        match path {
            FieldPath::Complex(path) => Ok(self
                .follow_all(focus, path, placement)?
                .values
                .into_iter()
                .map(|v| v.value)
                .collect()),
            path => self.values(focus, path),
        }
    }

    /// The values of a changed field, and what its plan relies on besides them.
    fn placed_values(
        &self,
        c: &Changed,
        policy: &str,
        held: &mut Reservation,
    ) -> Result<(Vec<FormValue>, Signature)> {
        if let FieldPath::Complex(path) = &c.path {
            let placement = Placement {
                policy,
                target: c.target.as_deref(),
            };
            let found = self.follow_all(&c.focus, path, placement)?;
            let signature = found.signature(self, held)?;
            let values = found.values.into_iter().map(|v| v.value).collect();
            return Ok((values, signature));
        }
        let values = self.values(&c.focus, &c.path)?;
        let signature = placed(&values, &self.limits.read, held)?;
        Ok((values, signature))
    }
}

/// A changed field's values as the form loaded them, and their placement in the state
/// its plan was made on.
struct Check {
    changed: Changed,
    /// the loaded values' keys, sorted for a set and in order for a list
    want: Vec<String>,
    planned: Vec<(String, Option<String>)>,
}

fn placed(
    values: &[FormValue],
    read: &Preparation,
    held: &mut Reservation,
) -> Result<Vec<(String, Option<String>)>> {
    let mut out = Vec::new();
    Buffer::reserve_in(&mut out, values.len(), held)?;
    for value in values {
        let graph = value
            .graph
            .as_deref()
            .map(|g| read.copy_string(g, held))
            .transpose()?;
        out.push((render(&value.term, read, held)?, graph));
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Ordinary fields borrow the terms already admitted by the reader. Only
/// list expansion needs to retain newly read terms. Keys are comparison scratch.
struct Compared<'a> {
    rows: Vec<(String, std::borrow::Cow<'a, Term>)>,
    _scratch: Reservation,
}

fn keys<'a>(read: &Reader<'_>, values: &'a [FormValue], list: bool) -> Result<Compared<'a>> {
    use std::borrow::Cow;
    let prep = &read.limits.read;
    let mut scratch = prep.reserve(0)?;
    let mut rows = Vec::new();
    let mut heads = BTreeSet::new();
    for v in values {
        let key = render(&v.term, prep, &mut scratch)?;
        if list {
            if heads.contains(&key) {
                continue;
            }
            // A B-tree leaf and a branch cover a split, including the root.
            scratch.grow_by(BTREE_NODE_BYTES)?;
            heads.insert(key);
            if let Some(items) = read.list_items(&v.term)? {
                Buffer::reserve_in(&mut rows, items.len(), &mut scratch)?;
                for item in items {
                    rows.push((
                        render(&item.term, prep, &mut scratch)?,
                        Cow::Owned(item.term),
                    ));
                }
                continue;
            }
            // A formerly well-formed list is now compared by its head.
            Buffer::reserve_in(&mut rows, 1, &mut scratch)?;
            rows.push((render(&v.term, prep, &mut scratch)?, Cow::Borrowed(&v.term)));
        } else {
            Buffer::reserve_in(&mut rows, 1, &mut scratch)?;
            rows.push((key, Cow::Borrowed(&v.term)));
        }
    }
    if !list {
        rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        rows.dedup_by(|a, b| a.0 == b.0);
    }
    Ok(Compared {
        rows,
        _scratch: scratch,
    })
}

/// Conflict copies survive the comparison and may cross the writer callback.
fn push_conflict(
    out: &mut Buffer<FieldConflict>,
    id: &str,
    node: Option<&Term>,
    compared: &Compared<'_>,
    prep: &Preparation,
) -> Result<()> {
    let held = out.reservation();
    let mut now = Vec::new();
    Buffer::reserve_in(&mut now, compared.rows.len(), held)?;
    for (_, term) in &compared.rows {
        now.push(copy_term(term, held)?);
    }
    let conflict = FieldConflict {
        id: prep.copy_string(id, held)?,
        node: node.map(|t| copy_term(t, held)).transpose()?,
        now,
    };
    out.push(conflict)
}

fn copy_term(term: &Term, held: &mut Reservation) -> Result<Term> {
    held.grow_by(term_heap_bytes(term) as u64)?;
    Ok(term.clone())
}

fn copy_path(path: &FieldPath, held: &mut Reservation) -> Result<FieldPath> {
    match path {
        FieldPath::Predicate(p) | FieldPath::Inverse(p) => {
            held.grow_by(p.as_str().len() as u64)?;
        }
        FieldPath::Complex(path) => {
            let mut names = Vec::new();
            paths::predicates(path, &mut names);
            for name in names {
                // the predicate and the steps around it
                held.grow_by((name.as_str().len() + 128) as u64)?;
            }
        }
    }
    Ok(path.clone())
}

fn copy_label(label: Option<&BlankNode>, held: &mut Reservation) -> Result<Option<Term>> {
    if let Some(label) = label {
        held.grow_by(label.as_str().len() as u64)?;
    }
    Ok(label.cloned().map(Term::BlankNode))
}

fn quad_keys(
    quads: &[Quad],
    prep: &Preparation,
    held: &mut Reservation,
) -> Result<BTreeSet<String>> {
    let mut keys = BTreeSet::new();
    for quad in quads {
        held.grow_by(BTREE_NODE_BYTES)?;
        keys.insert(render(quad, prep, held)?);
    }
    Ok(keys)
}

/// What a save checks again under the writer lock.
pub(super) struct Guard {
    focus: Term,
    new_instance: bool,
    checks: Vec<Check>,
    anchors: Vec<Anchor>,
    removed: Vec<Term>,
    edges: Vec<Quad>,
    subtree: BTreeSet<String>,
    write: Option<Arc<GraphAccess>>,
    scope: Option<String>,
    policy: String,
    /// the root's target graph as planned
    target: Option<String>,
    _held: Reservation,
}

impl Guard {
    /// The checks of a plan: `change.expect` (or a nested entry's `expect`) must name
    /// every changed field of an existing node.
    pub(super) fn of(built: &Built, plan: &mut Plan, change: &FormChange) -> Result<Guard> {
        let read = built.read()?;
        let prep = &read.limits.read;
        let mut held = prep.reserve(0)?;
        let mut checks = Vec::new();
        Buffer::reserve_in(&mut checks, plan.changed.len(), &mut held)?;
        for c in plan.changed.drain(..) {
            let expect = match &c.node {
                None => &change.expect,
                Some(Term::BlankNode(b)) => change
                    .nested
                    .iter()
                    .find(|n| n.node == *b)
                    .map(|n| &n.expect)
                    .ok_or_else(|| Error::invalid("nested: an entry went missing"))?,
                Some(_) => unreachable!("nested nodes are blank"),
            };
            let Some(expected) = expect.get(&c.id) else {
                let on = c
                    .node
                    .as_ref()
                    .map(|n| format!(" of {n}"))
                    .unwrap_or_default();
                return Err(Error::invalid(format!(
                    "expect: give the values the form loaded for field {}{on}",
                    c.id
                )));
            };
            let mut want = Vec::new();
            Buffer::reserve_in(&mut want, expected.len(), &mut held)?;
            for value in expected {
                want.push(render(value, prep, &mut held)?);
            }
            if !c.list {
                want.sort_unstable();
                want.dedup();
            }
            let _inputs = read.comparison();
            let (_, planned) = read.placed_values(&c, &built.target_policy, &mut held)?;
            checks.push(Check {
                changed: c,
                want,
                planned,
            });
        }
        // Move the plan's guard-only state instead of cloning whole subtrees.
        Ok(Guard {
            focus: copy_term(&built.focus, &mut held)?,
            new_instance: built.new_class.is_some(),
            checks,
            anchors: std::mem::take(&mut plan.anchors),
            removed: std::mem::take(&mut plan.removed),
            edges: std::mem::take(&mut plan.edges),
            subtree: std::mem::take(&mut plan.subtree),
            write: built.write_access.clone(),
            scope: built
                .scope
                .as_deref()
                .map(|g| prep.copy_string(g, &mut held))
                .transpose()?,
            policy: prep.copy_string(&built.target_policy, &mut held)?,
            target: built
                .target
                .as_deref()
                .map(|g| prep.copy_string(g, &mut held))
                .transpose()?,
            _held: held,
        })
    }

    /// The changed fields whose values at `snap`, under the caller's view, are not those
    /// the form loaded (with the parent fields of nested nodes that no longer hang from
    /// them); and whether, with the same values, the plan no longer fits the state:
    /// values in other graphs, another target graph or other quads under a removed child.
    pub(super) fn differ(
        &self,
        snap: &Arc<Snapshot>,
        access: Option<&Arc<GraphAccess>>,
        limits: &Controls,
    ) -> Result<(Buffer<FieldConflict>, bool)> {
        let current = limits.for_state()?;
        let bound = access
            .map(|policy| current.bind(policy, snap))
            .transpose()?;
        let mut read = Reader::new(snap, bound.as_deref(), &current)?;
        read.select(self.scope.as_deref())?;
        // a new instance's IRI must still describe nothing when the write starts
        if self.new_instance && describes(&read, &self.focus)? {
            return Err(used_iri(&self.focus));
        }
        let prep = &current.read;
        let mut out = Buffer::<FieldConflict>::new(prep)?;
        let mut stale = false;
        for a in &self.anchors {
            let _inputs = read.comparison();
            // only the values matter here, so the graphs of the sites do not
            let values = read.all_values(
                &a.parent,
                &a.path,
                Placement {
                    policy: "default",
                    target: None,
                },
            )?;
            // a child's new values go to a graph that its type or its edge decides
            if let Some(edge) = values.iter().find(|v| v.term == a.child) {
                let (target, _) = super::nested::child_target(
                    &read,
                    &a.child,
                    &self.policy,
                    Some(
                        edge.graph
                            .as_deref()
                            .map(|g| prep.copy_string(g, &mut read.limits.held.borrow_mut()))
                            .transpose()?,
                    ),
                )?;
                stale |= target != a.target;
            }
            if !values.iter().any(|v| v.term == a.child)
                && !out
                    .iter()
                    .any(|c| c.id == a.field && c.node == a.parent_node)
            {
                push_conflict(
                    &mut out,
                    &a.field,
                    a.parent_node.as_ref(),
                    &keys(&read, &values, false)?,
                    prep,
                )?;
            }
        }
        for c in &self.checks {
            let _inputs = read.comparison();
            let mut scratch = prep.reserve(0)?;
            let (values, placed) = read.placed_values(&c.changed, &self.policy, &mut scratch)?;
            let now = keys(&read, &values, c.changed.list)?;
            if !now.rows.iter().map(|row| &row.0).eq(&c.want) {
                push_conflict(&mut out, &c.changed.id, c.changed.node.as_ref(), &now, prep)?;
            } else {
                stale |= placed != c.planned;
            }
        }
        if out.is_empty() && !stale {
            // new values go to a graph that depends on the state
            stale = target_graph(&read, &self.focus, &self.policy)? != self.target;
        }
        if out.is_empty() && !stale && !self.removed.is_empty() {
            let now = subtree_at(
                snap,
                &read,
                self.write.as_deref(),
                &self.removed,
                &self.edges,
            )?;
            let mut scratch = prep.reserve(0)?;
            stale = quad_keys(&now, prep, &mut scratch)? != self.subtree;
        }
        Ok((out, stale))
    }
}

#[cfg(test)]
#[test]
fn c29_conflict_keys_admit_clones_and_rendering_before_allocating() {
    let ds = Dataset::memory();
    let limits = Limits::of(&QueryOptions {
        max_memory_bytes: Some(4 << 20),
        ..Default::default()
    })
    .unwrap();
    let _other = limits.read.reserve((4 << 20) - 8192).unwrap();
    let read = Reader::new(&ds.store().snapshot(), None, &limits).unwrap();
    let values = [FormValue {
        term: Term::Literal(oxrdf::Literal::new_simple_literal("x".repeat(512 << 10))),
        graph: None,
        label: None,
        read_only: false,
        reason: None,
        items: None,
    }];
    let (result, largest, _) = super::model_allocations::measured(|| keys(&read, &values, false));
    assert!(
        largest < 8192,
        "unadmitted conflict copy of {largest} bytes"
    );
    assert!(matches!(result, Err(Error::BudgetExceeded(_))));
}

#[cfg(test)]
#[test]
fn c29_conflict_copy_outlives_the_comparison_reader() {
    let ds = Dataset::memory();
    ds.update(&format!(
        "INSERT DATA {{ <urn:focus> <urn:p> \"{}\" }}",
        "x".repeat(4096)
    ))
    .unwrap();
    let limits = Limits::of(&QueryOptions {
        max_memory_bytes: Some(4 << 20),
        ..Default::default()
    })
    .unwrap();
    let focus = Term::NamedNode(NamedNode::new_unchecked("urn:focus"));
    let guard = Guard {
        focus: focus.clone(),
        new_instance: false,
        checks: vec![Check {
            changed: Changed {
                focus,
                node: None,
                id: "p".into(),
                path: FieldPath::Predicate(NamedNode::new_unchecked("urn:p")),
                list: false,
                target: None,
            },
            want: vec![],
            planned: vec![],
        }],
        anchors: vec![],
        removed: vec![],
        edges: vec![],
        subtree: Default::default(),
        write: None,
        scope: None,
        policy: "default".into(),
        target: None,
        _held: limits.read.reserve(0).unwrap(),
    };
    let before = limits.read.used();
    let (conflicts, stale) = guard.differ(&ds.store().snapshot(), None, &limits).unwrap();
    assert!(!stale);
    assert_eq!(conflicts[0].now.len(), 1);
    assert!(limits.read.used() >= before + 4096);
    let (values, held) = conflicts.into_parts();
    assert_eq!(limits.read.used(), before + held.bytes());
    drop(values);
    drop(held);
    assert_eq!(limits.read.used(), before);
}

#[cfg(test)]
#[test]
fn c29_guard_releases_each_fields_comparison_inputs() {
    let ds = Dataset::memory();
    ds.update(
        r#"PREFIX sh: <http://www.w3.org/ns/shacl#>
        INSERT DATA {
          GRAPH <urn:shapes> { <urn:S> sh:targetNode <urn:focus> ;
            sh:property [ sh:path <urn:p> ], [ sh:path <urn:q> ] }
          GRAPH <urn:data> { <urn:focus> <urn:p> "first" ; <urn:q> "second" }
        }"#,
    )
    .unwrap();
    let mut change = FormChange {
        focus: "urn:focus".into(),
        settings: FormSettings {
            shapes: ShapesSource::Graphs,
            graphs: vec!["urn:shapes".into()],
            ..Default::default()
        },
        ..Default::default()
    };
    for field in ["<urn:p>", "<urn:q>"] {
        change.expect.insert(field.into(), vec![]);
        change.changes.push(FieldChange {
            field: field.into(),
            add: vec![Term::Literal(oxrdf::Literal::from(1))],
            ..Default::default()
        });
    }
    let opts = QueryOptions {
        max_memory_bytes: Some(8 << 20),
        ..Default::default()
    };
    let limits = Limits::of(&opts).unwrap();
    let built = ds
        .forms()
        .build_for(&ds.store().snapshot(), &change, &opts, &limits)
        .unwrap();
    let mut plan = built.plan(&change, false).unwrap();
    let before = limits.read.used();
    let guard = Guard::of(&built, &mut plan, &change).unwrap();
    assert_eq!(guard.checks.len(), 2);
    assert!(guard.checks.iter().all(|c| c.planned.len() == 1));
    assert_eq!(limits.read.used(), before + guard._held.bytes());
    drop(guard);
    assert_eq!(limits.read.used(), before);
}

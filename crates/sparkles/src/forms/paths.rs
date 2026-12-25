//! The values of a field with a sequence, alternative or repeated path, and the triples a
//! change to them writes (spec U02 §2.3.2).
//!
//! The path is followed over the index with an allowance of rows and steps, so a path that
//! reaches a large part of the data stops before it is followed further. The edges it reads
//! are kept, which lets every later question run in memory. The *sites* of a path are the
//! node, predicate and direction of its last steps. The values are what the edges of the
//! sites reach, with the focus node itself when the path can have no steps.
//!
//! A path names one triple for a value when a single edge of the sites reaches the value
//! and leaving out that edge loses this value and no other. That triple is what a change
//! deletes and what a replacement takes the place of. A new value has a triple to go to
//! when the path has one site.

use super::*;
use sparkles_shacl::PropertyPath;

/// The most index rows that following the path of one field may read.
pub const MAX_PATH_ROWS: usize = 2048;
/// The most steps over the edges it read that the questions about one path may take.
const MAX_PATH_STEPS: usize = 200_000;
const MAX_PATH_DEPTH: usize = 64;

/// A path with its inverses pushed down to the predicates, which are named by index.
enum Hop {
    Step(usize, bool),
    Sequence(Vec<Hop>),
    Alternative(Vec<Hop>),
    ZeroOrOne(Box<Hop>),
    ZeroOrMore(Box<Hop>),
    OneOrMore(Box<Hop>),
}

impl Hop {
    /// Whether the path can lead from a node to itself without a step.
    fn nullable(&self) -> bool {
        match self {
            Hop::Step(..) => false,
            Hop::Sequence(hops) => hops.iter().all(Hop::nullable),
            Hop::Alternative(hops) => hops.iter().any(Hop::nullable),
            Hop::ZeroOrOne(_) | Hop::ZeroOrMore(_) => true,
            Hop::OneOrMore(hop) => hop.nullable(),
        }
    }
}

/// Where a step reads: the edges of `node` with a predicate, in one direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Slot {
    node: Id,
    predicate: usize,
    inverse: bool,
}

/// A triple by its ids and the index of its predicate.
type Triple = (Id, usize, Id);

impl Slot {
    fn triple(self, other: Id) -> Triple {
        if self.inverse {
            (other, self.predicate, self.node)
        } else {
            (self.node, self.predicate, other)
        }
    }
}

/// Where a change to a value of the path writes.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Site {
    pub(super) node: Term,
    pub(super) predicate: NamedNode,
    /// the node is the object of the triple and the value its subject
    pub(super) inverse: bool,
    /// the graph new values at the node go to
    pub(super) target: Option<String>,
}

/// One value of the path.
pub(super) struct PathValue {
    pub(super) value: FormValue,
    /// the one triple the path names for it, as an index into [`PathValues::sites`]
    pub(super) site: Option<usize>,
    id: Id,
}

/// What a path reaches from a focus node.
pub(super) struct PathValues {
    /// one row for each value and graph, in a stable order
    pub(super) values: Vec<PathValue>,
    /// the sites of the values that one triple names, and the one new values go to
    pub(super) sites: Vec<Site>,
    slots: Vec<Slot>,
    /// the site of new values, when the path has exactly one
    pub(super) open: Option<usize>,
    path: Rc<Hop>,
    edges: Edges,
}

/// The edges a path read.
struct Edges {
    predicates: Vec<(NamedNode, Option<Id>)>,
    focus: Id,
    rows: BTreeMap<Slot, Vec<(Id, Id)>>,
    rows_left: usize,
    steps_left: usize,
}

/// `None`: the path read more than its allowance.
type Bounded<T> = Result<Option<T>>;

macro_rules! bounded {
    ($e:expr) => {
        match $e? {
            Some(v) => v,
            None => return Ok(None),
        }
    };
}

impl Edges {
    fn lower(
        &mut self,
        read: &Reader<'_>,
        path: &PropertyPath,
        inverse: bool,
        depth: usize,
    ) -> Bounded<Hop> {
        read.limits.unit()?;
        if depth > MAX_PATH_DEPTH || self.steps_left == 0 {
            return Ok(None);
        }
        self.steps_left -= 1;
        let mut boxed = |path: &PropertyPath| -> Bounded<Box<Hop>> {
            Ok(self.lower(read, path, inverse, depth + 1)?.map(Box::new))
        };
        Ok(Some(match path {
            PropertyPath::Predicate(name) => {
                let known = self.predicates.iter().position(|(n, _)| n == name);
                let index = match known {
                    Some(index) => index,
                    None => {
                        read.limits.lexical(name.as_str())?;
                        let id = read.lookup_iri(name.as_str())?;
                        self.predicates.push((name.clone(), id));
                        self.predicates.len() - 1
                    }
                };
                Hop::Step(index, inverse)
            }
            PropertyPath::Inverse(path) => {
                return self.lower(read, path, !inverse, depth + 1);
            }
            PropertyPath::ZeroOrOne(path) => Hop::ZeroOrOne(bounded!(boxed(path))),
            PropertyPath::ZeroOrMore(path) => Hop::ZeroOrMore(bounded!(boxed(path))),
            PropertyPath::OneOrMore(path) => Hop::OneOrMore(bounded!(boxed(path))),
            PropertyPath::Sequence(paths) | PropertyPath::Alternative(paths) => {
                let mut hops = Vec::new();
                for path in paths {
                    hops.push(bounded!(self.lower(read, path, inverse, depth + 1)));
                }
                if matches!(path, PropertyPath::Alternative(_)) {
                    Hop::Alternative(hops)
                } else {
                    if inverse {
                        hops.reverse();
                    }
                    Hop::Sequence(hops)
                }
            }
        }))
    }

    /// The edges of a slot in the graphs the reader sees. They are read once, and only
    /// while `read` is given: a question about an evaluated path finds them all here.
    fn at(&mut self, read: Option<&Reader<'_>>, slot: Slot) -> Bounded<&[(Id, Id)]> {
        if let Some(read) = read
            && !self.rows.contains_key(&slot)
        {
            let mut rows = Vec::new();
            if let Some(p) = self.predicates[slot.predicate].1
                && slot.node != Id::UNDEF
            {
                let limit = self.rows_left + 1;
                let quads = if slot.inverse {
                    read.scan(Perm::Pos, &[p.0, slot.node.0], limit)?
                } else {
                    read.scan(Perm::Spo, &[slot.node.0, p.0], limit)?
                };
                if quads.len() > self.rows_left {
                    return Ok(None);
                }
                self.rows_left -= quads.len();
                read.limits
                    .held
                    .borrow_mut()
                    .grow_by((quads.len() * size_of::<(Id, Id)>()) as u64)?;
                for q in quads.iter() {
                    // a graph the view does not read holds no edge of the path
                    if read
                        .graph(q[3], &mut read.limits.read.reserve(0)?)?
                        .is_some()
                    {
                        rows.push((if slot.inverse { q[0] } else { q[2] }, q[3]));
                    }
                }
            }
            read.limits.held.borrow_mut().grow_by(BTREE_NODE_BYTES)?;
            self.rows.insert(slot, rows);
        }
        Ok(Some(self.rows.get(&slot).map_or(&[], Vec::as_slice)))
    }

    /// The nodes a path reaches from `starts` without the triples `skip`.
    fn reach(
        &mut self,
        read: Option<&Reader<'_>>,
        hop: &Hop,
        starts: &BTreeSet<Id>,
        skip: &BTreeSet<Triple>,
    ) -> Bounded<BTreeSet<Id>> {
        let mut out = BTreeSet::new();
        match hop {
            Hop::Step(predicate, inverse) => {
                for &node in starts {
                    let slot = Slot {
                        node,
                        predicate: *predicate,
                        inverse: *inverse,
                    };
                    let taken = {
                        let rows = bounded!(self.at(read, slot));
                        out.extend(
                            rows.iter()
                                .map(|(other, _)| *other)
                                .filter(|other| !skip.contains(&slot.triple(*other))),
                        );
                        rows.len() + 1
                    };
                    match self.steps_left.checked_sub(taken) {
                        Some(left) => self.steps_left = left,
                        None => return Ok(None),
                    }
                }
            }
            Hop::Sequence(hops) => {
                out.clone_from(starts);
                for hop in hops {
                    out = bounded!(self.reach(read, hop, &out, skip));
                }
            }
            Hop::Alternative(hops) => {
                for hop in hops {
                    out.extend(bounded!(self.reach(read, hop, starts, skip)));
                }
            }
            Hop::ZeroOrOne(hop) => {
                out = bounded!(self.reach(read, hop, starts, skip));
                out.extend(starts);
            }
            Hop::ZeroOrMore(hop) => out = bounded!(self.closure(read, hop, starts, skip)),
            Hop::OneOrMore(hop) => {
                let all = bounded!(self.closure(read, hop, starts, skip));
                out = bounded!(self.reach(read, hop, &all, skip));
            }
        }
        Ok(Some(out))
    }

    /// The nodes that any number of steps of `hop` reach, `starts` included.
    fn closure(
        &mut self,
        read: Option<&Reader<'_>>,
        hop: &Hop,
        starts: &BTreeSet<Id>,
        skip: &BTreeSet<Triple>,
    ) -> Bounded<BTreeSet<Id>> {
        let mut out = starts.clone();
        let mut frontier = starts.clone();
        while !frontier.is_empty() {
            let next = bounded!(self.reach(read, hop, &frontier, skip));
            frontier = next.difference(&out).copied().collect();
            out.extend(&frontier);
        }
        Ok(Some(out))
    }

    /// The slots of the last steps of a path, which its values are the edges of.
    fn last(
        &mut self,
        hop: &Hop,
        starts: &BTreeSet<Id>,
        skip: &BTreeSet<Triple>,
        out: &mut BTreeSet<Slot>,
    ) -> Bounded<()> {
        match hop {
            Hop::Step(predicate, inverse) => out.extend(starts.iter().map(|&node| Slot {
                node,
                predicate: *predicate,
                inverse: *inverse,
            })),
            Hop::Sequence(hops) => {
                // the steps before a part that can be empty can also be the last ones
                for i in (0..hops.len()).rev() {
                    let mut at = starts.clone();
                    for hop in &hops[..i] {
                        at = bounded!(self.reach(None, hop, &at, skip));
                    }
                    bounded!(self.last(&hops[i], &at, skip, out));
                    if !hops[i].nullable() {
                        break;
                    }
                }
            }
            Hop::Alternative(hops) => {
                for hop in hops {
                    bounded!(self.last(hop, starts, skip, out));
                }
            }
            Hop::ZeroOrOne(hop) => bounded!(self.last(hop, starts, skip, out)),
            Hop::ZeroOrMore(hop) | Hop::OneOrMore(hop) => {
                let all = bounded!(self.closure(None, hop, starts, skip));
                bounded!(self.last(hop, &all, skip, out));
            }
        }
        Ok(Some(()))
    }
}

/// Whether a path can end with a step from a subject to an object, so that a new nested
/// child can be its value.
pub(super) fn ends_forward(path: &PropertyPath, inverse: bool) -> bool {
    match path {
        PropertyPath::Predicate(_) => !inverse,
        PropertyPath::Inverse(path) => ends_forward(path, !inverse),
        PropertyPath::Alternative(paths) => paths.iter().any(|p| ends_forward(p, inverse)),
        PropertyPath::Sequence(paths) => {
            // the steps before a part that can be empty can also be the last ones
            let mut from_end: Vec<_> = paths.iter().collect();
            if !inverse {
                from_end.reverse();
            }
            for path in from_end {
                if ends_forward(path, inverse) {
                    return true;
                }
                if !matches!(
                    path,
                    PropertyPath::ZeroOrOne(_) | PropertyPath::ZeroOrMore(_)
                ) {
                    return false;
                }
            }
            false
        }
        PropertyPath::ZeroOrMore(path)
        | PropertyPath::OneOrMore(path)
        | PropertyPath::ZeroOrOne(path) => ends_forward(path, inverse),
    }
}

/// The predicates a path names.
pub(super) fn predicates<'p>(path: &'p PropertyPath, out: &mut Vec<&'p NamedNode>) {
    match path {
        PropertyPath::Predicate(name) => out.push(name),
        PropertyPath::Sequence(paths) | PropertyPath::Alternative(paths) => {
            for path in paths {
                predicates(path, out);
            }
        }
        PropertyPath::Inverse(path)
        | PropertyPath::ZeroOrMore(path)
        | PropertyPath::OneOrMore(path)
        | PropertyPath::ZeroOrOne(path) => predicates(path, out),
    }
}

/// How new values find their graph: the policy of the settings, and the graph it gives the
/// focus node.
#[derive(Clone, Copy)]
pub(super) struct Placement<'p> {
    pub(super) policy: &'p str,
    pub(super) target: Option<&'p str>,
}

impl Reader<'_> {
    /// Follow `path` from `focus`, or answer `None` when it reads more than
    /// [`MAX_PATH_ROWS`] rows.
    pub(super) fn follow(
        &self,
        focus: &Term,
        path: &PropertyPath,
        placement: Placement<'_>,
    ) -> Bounded<PathValues> {
        // a new node has no edges
        let start = self.lookup_term(focus)?.unwrap_or(Id::UNDEF);
        let mut edges = Edges {
            predicates: Vec::new(),
            focus: start,
            rows: BTreeMap::new(),
            rows_left: MAX_PATH_ROWS,
            steps_left: MAX_PATH_STEPS,
        };
        let path = Rc::new(bounded!(edges.lower(self, path, false, 0)));
        let starts = BTreeSet::from([start]);
        let none = BTreeSet::new();
        let all = bounded!(edges.reach(Some(self), &path, &starts, &none));
        let mut last = BTreeSet::new();
        bounded!(edges.last(&path, &starts, &none, &mut last));

        // the edges that reach each value
        let mut found: BTreeMap<Id, Vec<(Slot, Id)>> = BTreeMap::new();
        let mut usable = Vec::new();
        for &slot in &last {
            let rows = bounded!(edges.at(None, slot));
            for &(other, graph) in rows {
                found.entry(other).or_default().push((slot, graph));
            }
            // a literal is not the subject of a triple
            if !rows.is_empty()
                || slot.inverse
                || slot.node == start
                || matches!(
                    self.term(slot.node)?,
                    Some(Term::NamedNode(_) | Term::BlankNode(_))
                )
            {
                usable.push(slot);
            }
        }
        let zero = path.nullable();
        let mut out = PathValues {
            values: Vec::new(),
            sites: Vec::new(),
            slots: Vec::new(),
            open: None,
            path: path.clone(),
            edges,
        };
        if let [slot] = usable[..] {
            out.open = Some(bounded!(out.site(self, focus, slot, placement)));
        }
        for &id in &all {
            let Some(term) = self.term(id)? else {
                // a new node is its own value and has no term yet
                if id == start {
                    out.values.push(PathValue {
                        value: path_value(focus.clone(), None),
                        site: None,
                        id,
                    });
                }
                continue;
            };
            let rows = found.get(&id).map_or(&[][..], Vec::as_slice);
            let triples: BTreeSet<Triple> = rows.iter().map(|(slot, _)| slot.triple(id)).collect();
            let mut site = None;
            // the focus node stays a value of a path that can be empty
            if triples.len() == 1 && !(zero && id == start) && all.len() <= MAX_FIELD_VALUES {
                self.limits.check()?;
                let left = bounded!(out.edges.reach(None, &path, &starts, &triples));
                if left.len() + 1 == all.len() && !left.contains(&id) {
                    site = Some(bounded!(out.site(self, focus, rows[0].0, placement)));
                }
            }
            let mut graphs = BTreeSet::new();
            for (_, graph) in rows {
                if let Some(graph) = self.graph(*graph, &mut self.limits.held.borrow_mut())? {
                    graphs.insert(graph);
                }
            }
            if graphs.is_empty() {
                graphs.insert(None);
            }
            for graph in graphs {
                self.limits.unit()?;
                out.values.push(PathValue {
                    value: path_value(term.clone(), graph),
                    site,
                    id,
                });
            }
        }
        let mut keyed = Vec::with_capacity(out.values.len());
        let mut scratch = self.limits.read.reserve(0)?;
        for value in out.values.drain(..) {
            keyed.push((
                render(&value.value.term, &self.limits.read, &mut scratch)?,
                value,
            ));
        }
        keyed.sort_by(|a, b| (&a.0, &a.1.value.graph).cmp(&(&b.0, &b.1.value.graph)));
        out.values = keyed.into_iter().map(|(_, value)| value).collect();
        Ok(Some(out))
    }

    /// [`follow`](Self::follow), with a path past its allowance refused.
    pub(super) fn follow_all(
        &self,
        focus: &Term,
        path: &PropertyPath,
        placement: Placement<'_>,
    ) -> Result<PathValues> {
        self.follow(focus, path, placement)?.ok_or_else(|| {
            Error::invalid(format!(
                "the path of a field reads more than {MAX_PATH_ROWS} index rows, so a form \
                 cannot change it"
            ))
        })
    }
}

fn path_value(term: Term, graph: Option<String>) -> FormValue {
    FormValue {
        term,
        graph,
        label: None,
        read_only: false,
        reason: None,
        items: None,
    }
}

impl PathValues {
    /// The index of a site, with the graph new values at its node go to: that of the
    /// focus node, or the policy resolved against the node. With `targetGraph: "type"`,
    /// a node without a type takes the graph of the edge that reaches it.
    fn site(
        &mut self,
        read: &Reader<'_>,
        focus: &Term,
        slot: Slot,
        placement: Placement<'_>,
    ) -> Bounded<usize> {
        if let Some(index) = self.slots.iter().position(|s| *s == slot) {
            return Ok(Some(index));
        }
        let (node, target) = if slot.node == self.edges.focus {
            (focus.clone(), placement.target.map(str::to_owned))
        } else {
            let node = read
                .term(slot.node)?
                .ok_or_else(|| Error::invalid("cannot decode a node of a form path"))?;
            let mut reached: Option<Option<String>> = None;
            if placement.policy == "type" {
                let graphs: BTreeSet<Id> = self
                    .edges
                    .rows
                    .values()
                    .flatten()
                    .filter(|(other, _)| *other == slot.node)
                    .map(|(_, graph)| *graph)
                    .collect();
                for graph in graphs {
                    if let Some(name) = read.graph(graph, &mut read.limits.held.borrow_mut())? {
                        reached = Some(reached.map_or(name.clone(), |r| r.min(name)));
                    }
                }
            }
            let (target, _) = nested::child_target(read, &node, placement.policy, reached)?;
            (node, target)
        };
        read.limits.lexical(&node.to_string())?;
        self.slots.push(slot);
        self.sites.push(Site {
            node,
            predicate: self.edges.predicates[slot.predicate].0.clone(),
            inverse: slot.inverse,
            target,
        });
        Ok(Some(self.slots.len() - 1))
    }

    /// Whether the path keeps every other value once the values at `removed` lose their
    /// triples, and still ends at the sites in `kept`.
    pub(super) fn without(
        &mut self,
        limits: &Limits,
        removed: &[usize],
        kept: &[usize],
    ) -> Result<bool> {
        limits.check()?;
        let mut skip = BTreeSet::new();
        let mut gone = BTreeSet::new();
        for &index in removed {
            let value = &self.values[index];
            let Some(site) = value.site else {
                return Ok(false);
            };
            skip.insert(self.slots[site].triple(value.id));
            gone.insert(value.id);
        }
        let starts = BTreeSet::from([self.edges.focus]);
        let path = self.path.clone();
        self.edges.steps_left = MAX_PATH_STEPS;
        let Some(left) = self.edges.reach(None, &path, &starts, &skip)? else {
            return Ok(false);
        };
        let all: BTreeSet<Id> = self.values.iter().map(|v| v.id).collect();
        if left != all.difference(&gone).copied().collect() {
            return Ok(false);
        }
        let mut last = BTreeSet::new();
        if self.edges.last(&path, &starts, &skip, &mut last)?.is_none() {
            return Ok(false);
        }
        Ok(kept.iter().all(|&site| last.contains(&self.slots[site])))
    }

    /// The nodes and predicates whose edges the path read, as [`edge_keys`] names them.
    pub(super) fn slots(&self, read: &Reader<'_>, focus: &Term) -> Result<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        for slot in self.edges.rows.keys() {
            read.limits.unit()?;
            let node = if slot.node == self.edges.focus {
                Some(focus.clone())
            } else {
                read.term(slot.node)?
            };
            if let Some(node) = node {
                read.limits.held.borrow_mut().grow_by(BTREE_NODE_BYTES)?;
                out.insert(slot_key(
                    &node,
                    &self.edges.predicates[slot.predicate].0,
                    slot.inverse,
                ));
            }
        }
        Ok(out)
    }

    /// Everything a plan relies on: the edges the path read with their graphs, and the
    /// graph new values at each site go to.
    pub(super) fn signature(
        &self,
        read: &Reader<'_>,
        held: &mut Reservation,
    ) -> Result<Vec<(String, Option<String>)>> {
        let prep = &read.limits.read;
        let mut out = Vec::new();
        let name = |id: Id| -> Result<String> {
            Ok(if id == self.edges.focus {
                String::new()
            } else {
                read.term(id)?.map_or_else(String::new, |t| t.to_string())
            })
        };
        for (slot, rows) in &self.edges.rows {
            let at = name(slot.node)?;
            for (other, graph) in rows {
                read.limits.unit()?;
                let line = format!(
                    "{at} {}{} {}",
                    if slot.inverse { "^" } else { "" },
                    self.edges.predicates[slot.predicate].0,
                    name(*other)?
                );
                held.grow_by(line.len() as u64)?;
                Buffer::reserve_in(&mut out, 1, held)?;
                let graph = read.graph(*graph, held)?.flatten();
                out.push((line, graph));
            }
        }
        for site in &self.sites {
            let line = format!(
                "site {} {}{}",
                site.node,
                if site.inverse { "^" } else { "" },
                site.predicate
            );
            held.grow_by(line.len() as u64)?;
            Buffer::reserve_in(&mut out, 1, held)?;
            let target = site
                .target
                .as_deref()
                .map(|g| prep.copy_string(g, held))
                .transpose()?;
            out.push((line, target));
        }
        out.sort_unstable();
        Ok(out)
    }
}

fn slot_key(node: &Term, predicate: &NamedNode, inverse: bool) -> String {
    format!("{} {predicate} {node}", if inverse { "in" } else { "out" })
}

/// The two slots a quad is an edge of.
pub(super) fn edge_keys(quad: &Quad) -> [String; 2] {
    [
        slot_key(&quad.subject.clone().into(), &quad.predicate, false),
        slot_key(&quad.object, &quad.predicate, true),
    ]
}

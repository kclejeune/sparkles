//! The check of a completion graph before a test answers that its query is satisfiable.
//!
//! A complete graph stands for the tree model that it unravels to. An element of that model
//! is a path of the graph, and a path that reaches a directly blocked node goes on from the
//! node's blocker. So the element at a blocked node `x` with the blocker `t` has the label,
//! the self-loops, the nominal edges and the children of `t`, and it has the parent and the
//! incoming edge of `x`. The check reads each such element: one for each unblocked node, and
//! one for each directly blocked node. Siblings with the same blocker stay two elements.
//!
//! For each element the check asks that every concept of the label holds between the element
//! and its neighbours, where the label of a blocked child is its blocker's. A class is true
//! exactly where its name is in a label, so the graph is then a model of the module's
//! axioms and of the query. The check does not consult the conditions that chose the
//! blockers, and a concept that it cannot decide counts as a failure.
//!
//! A refused completion is never a clash. The search narrows its blocking condition, reads
//! the skipped obligations again and goes on, and it gives up once no narrower condition is
//! left.
use super::*;

/// Why a completion graph is not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct Defect {
    /// the node that the element's path ends in
    pub(super) node: u32,
    /// the node that the element continues from, which is another one for a blocked node
    pub(super) body: u32,
    pub(super) concept: Option<u32>,
    pub(super) reason: &'static str,
}

/// How an element is joined to one of its neighbours.
#[derive(Clone, Copy)]
enum Join {
    Itself,
    Parent,
    Child(u32),
    /// entries of the body's nominal edges, which are sorted by their targets
    Links(u32, u32),
}

/// One neighbour of an element, or as many equal ones as a counted child stands for.
#[derive(Clone, Copy)]
struct Neighbour {
    join: Join,
    /// the node whose label the neighbour has
    label: u32,
    count: u128,
    /// a tree node at the other end of an edge into a nominal, of which the model has a
    /// copy for each path that ends in it
    copied: bool,
}

/// What stops the check of one element.
enum Halt {
    Defect(Option<u32>, &'static str),
    Stop(Stop),
}

impl From<Stop> for Halt {
    fn from(e: Stop) -> Self {
        Halt::Stop(e)
    }
}

impl From<Error> for Halt {
    fn from(e: Error) -> Self {
        Halt::Stop(Stop::Fail(e))
    }
}

type Checked = Result<(), Halt>;

fn ensure(holds: bool, reason: &'static str) -> Checked {
    if holds {
        Ok(())
    } else {
        Err(Halt::Defect(None, reason))
    }
}

/// Whether the sorted label holds `c`. The concepts asked for are mostly in the order of the
/// label, so the search goes on from `at`, the place after the last hit, and starts over for
/// one that is out of order.
pub(super) fn find_from(label: &[(u32, u32)], at: &mut usize, c: u32) -> bool {
    if *at > 0 && label[*at - 1].0 >= c {
        *at = 0;
    }
    let rest = &label[*at..];
    let mut end = 1;
    while end < rest.len() && rest[end - 1].0 < c {
        end *= 2;
    }
    let from = end / 2;
    match rest[from..end.min(rest.len())].binary_search_by_key(&c, |e| e.0) {
        Ok(i) => {
            *at += from + i + 1;
            true
        }
        Err(_) => false,
    }
}

struct Check<'x, 'm> {
    kb: &'x Kb,
    nodes: &'x [Rc<Node>],
    nom_node: &'x [u32],
    map: &'x [BlockState],
    /// the nodes and the blocks of a checked graph that the search started from
    checked: (&'x [Rc<Node>], &'x [BlockState]),
    s: &'x Scratch<'m>,
    /// the steps left to the call, of which 32 entries read take one
    work: Cell<usize>,
    read: Cell<usize>,
}

impl<'x, 'm> Check<'x, 'm> {
    fn step(&self) -> Result<(), Stop> {
        let read = self.read.get() + 1;
        self.read.set(read);
        if read.is_multiple_of(32) {
            poll(self.s.limits)?;
            let left = self.work.get().checked_sub(1).ok_or(Stop::Over)?;
            self.work.set(left);
        }
        Ok(())
    }

    fn node(&self, x: u32) -> &'x Node {
        &self.nodes[x as usize]
    }

    /// The node that `x` was merged into. Each merge on the way counts as an entry.
    fn rep(&self, mut x: u32) -> Result<u32, Stop> {
        while self.node(x).merged_into != u32::MAX {
            self.step()?;
            x = self.node(x).merged_into;
        }
        Ok(x)
    }

    fn has(&self, x: u32, c: u32) -> bool {
        let node = self.node(x);
        c == TOP
            || (node.label_bits & (1 << (c % 64)) != 0
                && node.label.binary_search_by_key(&c, |e| e.0).is_ok())
    }

    /// The first member of `cs` that the label lacks.
    fn missing(&self, x: u32, cs: impl Iterator<Item = u32>) -> Result<Option<u32>, Stop> {
        let node = self.node(x);
        let mut at = 0;
        for c in cs {
            self.step()?;
            if c == TOP {
                continue;
            }
            if node.label_bits & (1 << (c % 64)) == 0 || !find_from(&node.label, &mut at, c) {
                return Ok(Some(c));
            }
        }
        Ok(None)
    }

    fn has_con(&self, x: u32, c: &Con) -> bool {
        self.kb.cons.lookup(c).is_some_and(|&id| self.has(x, id))
    }

    /// Whether another class of the label shares a disjoint group with class `a`.
    fn apart_from_class(&self, x: u32, a: u32) -> Result<bool, Stop> {
        let hits = &self.node(x).disj_hit;
        for g in &self.kb.atom_disj_groups[a as usize] {
            self.step()?;
            if let Ok(at) = hits.binary_search_by_key(g, |e| e.0)
                && hits[at].1 != a
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the label names an individual that an axiom makes different from `i`.
    fn apart_from_individual(&self, x: u32, i: u32) -> Result<bool, Stop> {
        for &(j, _) in &self.node(x).noms {
            self.step()?;
            if j == i {
                continue;
            }
            let (a, b) = (
                &self.kb.ind_diff_groups[i as usize],
                &self.kb.ind_diff_groups[j as usize],
            );
            let (mut p, mut q) = (0, 0);
            while p < a.len() && q < b.len() {
                self.step()?;
                match a[p].cmp(&b[q]) {
                    std::cmp::Ordering::Equal => return Ok(true),
                    std::cmp::Ordering::Less => p += 1,
                    std::cmp::Ordering::Greater => q += 1,
                }
            }
        }
        Ok(false)
    }

    /// Whether the label has `c`, or a member that `c` follows from.
    fn forces(&self, x: u32, c: u32) -> Result<bool, Stop> {
        if self.has(x, c) {
            return Ok(true);
        }
        match self.kb.cons[c as usize] {
            Con::Not(a) => self.apart_from_class(x, a),
            Con::NotNom(i) => self.apart_from_individual(x, i),
            _ => Ok(false),
        }
    }

    /// Whether the label has the complement of `c`, or a member that rules `c` out.
    fn excludes(&self, x: u32, c: u32) -> Result<bool, Stop> {
        let not = self.kb.neg[c as usize];
        if c == BOT || (not != u32::MAX && not != NO_NEG && self.has(x, not)) {
            return Ok(true);
        }
        match self.kb.cons[c as usize] {
            Con::Atom(a) => self.apart_from_class(x, a),
            Con::Nom(i) => self.apart_from_individual(x, i),
            _ => Ok(false),
        }
    }

    /// Whether `x` is a node of the checked graph that no rule has changed since, with the
    /// same block. A change makes a new node, because the graph keeps its own.
    fn same(&self, x: u32) -> bool {
        let x = x as usize;
        let (nodes, map) = self.checked;
        map.get(x) == Some(&self.map[x]) && Rc::ptr_eq(&nodes[x], &self.nodes[x])
    }

    /// Whether `x`, its block and the node whose label it has are as they were in the
    /// checked graph.
    fn kept(&self, x: u32) -> bool {
        self.same(x)
            && match self.map[x as usize] {
                BlockState::Direct(t) => self.same(t),
                _ => true,
            }
    }

    /// Whether everything that the check of the element at `x` reads is as it was in the
    /// checked graph. The element goes on from `body`.
    fn kept_with_neighbours(&self, x: u32, body: u32) -> Result<bool, Stop> {
        let parent = self.node(x).parent;
        if !self.kept(x) || (parent != u32::MAX && !self.kept(parent)) {
            return Ok(false);
        }
        let node = self.node(body);
        let ends = node.children.iter().copied();
        for y in ends.chain(node.links.iter().map(|e| e.0)) {
            self.step()?;
            if !self.kept(y) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Reads the blocking map itself, without the conditions that made it.
    fn blocks(&self, x: u32) -> Result<(), Halt> {
        let node = self.node(x);
        let parent = node.parent;
        if parent != u32::MAX {
            ensure(!node.is_nominal, "a nominal node has a parent")?;
            ensure(!self.node(parent).pruned, "the parent was removed")?;
        }
        match self.map[x as usize] {
            BlockState::Unblocked => ensure(
                parent == u32::MAX || self.map[parent as usize] == BlockState::Unblocked,
                "an unblocked node is below a blocked one",
            ),
            BlockState::Indirect(b) => ensure(
                parent != u32::MAX
                    && matches!(
                        self.map[parent as usize],
                        BlockState::Direct(t) | BlockState::Indirect(t) if t == b
                    ),
                "an indirect block is not inherited from the parent",
            ),
            BlockState::Direct(t) => {
                ensure(t < x, "the blocker is not an earlier node")?;
                let other = self.node(t);
                ensure(
                    !other.pruned && self.map[t as usize] == BlockState::Unblocked,
                    "the blocker is removed or blocked",
                )?;
                for n in [node, other] {
                    ensure(
                        !n.is_nominal && n.parent != u32::MAX,
                        "a root blocks or is blocked",
                    )?;
                    ensure(
                        !self.node(n.parent).is_nominal,
                        "a child of a nominal blocks or is blocked",
                    )?;
                }
                ensure(
                    self.map[parent as usize] == BlockState::Unblocked,
                    "a direct block is below another block",
                )?;
                if let Some(c) = self.missing(t, node.label.iter().map(|e| e.0))? {
                    return Err(Halt::Defect(Some(c), "the blocker lacks a concept"));
                }
                ensure(
                    node.self_roles.len() == other.self_roles.len(),
                    "the blocker has other self-loops",
                )?;
                for (a, b) in node.self_roles.iter().zip(&other.self_roles) {
                    self.step()?;
                    ensure(a.0 == b.0, "the blocker has other self-loops")?;
                }
                ensure(
                    node.links.len() == other.links.len(),
                    "the blocker has other nominal edges",
                )?;
                for (a, b) in node.links.iter().zip(&other.links) {
                    self.step()?;
                    ensure(
                        a.1 == b.1 && self.rep(a.0)? == self.rep(b.0)?,
                        "the blocker has other nominal edges",
                    )?;
                }
                match (&node.proxy, &other.proxy) {
                    (None, None) => Ok(()),
                    (Some(a), Some(b)) => {
                        ensure(
                            a.comp == b.comp
                                && self.equal(&a.region.roles, &b.region.roles)?
                                && self.equal(&a.region.pos, &b.region.pos)?
                                && self.equal(&a.region.neg, &b.region.neg)?,
                            "the blocker is a proxy of another region",
                        )?;
                        self.same_anchors(node.parent, other.parent, a.comp)
                    }
                    _ => ensure(false, "a proxy and another node block each other"),
                }
            }
        }
    }

    fn plan(&self, x: u32, comp: u32) -> Result<Option<&'x CountPlanState>, Stop> {
        for plan in &self.node(x).count_plans {
            self.step()?;
            if plan.comp == comp {
                return Ok(Some(plan));
            }
        }
        Ok(None)
    }

    /// Whether two lists hold the same entries.
    fn equal<T: PartialEq>(&self, a: &[T], b: &[T]) -> Result<bool, Stop> {
        if a.len() != b.len() {
            return Ok(false);
        }
        for (p, q) in a.iter().zip(b) {
            self.step()?;
            if p != q {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn same_anchors(&self, x: u32, y: u32, comp: u32) -> Checked {
        let (Some(a), Some(b)) = (self.plan(x, comp)?, self.plan(y, comp)?) else {
            return ensure(false, "the parent of a proxy has no plan");
        };
        ensure(
            a.anchor_slots.len() == b.anchor_slots.len(),
            "the blocker's parent has other anchors",
        )?;
        for (p, q) in a.anchor_slots.iter().zip(&b.anchor_slots) {
            self.step()?;
            ensure(
                self.rep(p.rep)? == self.rep(q.rep)?
                    && self.equal(&p.chosen_roles, &q.chosen_roles)?
                    && self.equal(&p.interface_type, &q.interface_type)?,
                "the blocker's parent has other anchors",
            )?;
        }
        Ok(())
    }

    /// The number that each counted child of `x` stands for is the one its plan solved, and
    /// the child is in the region that the number was solved for.
    fn plans(&self, x: u32) -> Checked {
        let node = self.node(x);
        for (at, plan) in node.count_plans.iter().enumerate() {
            for earlier in &node.count_plans[..at] {
                self.step()?;
                ensure(earlier.comp != plan.comp, "two plans count one component")?;
            }
            for &(column, child) in &plan.children {
                self.step()?;
                let c = self.node(child);
                ensure(!c.pruned && c.parent == x, "a plan counts a removed child")?;
                let Some(proxy) = &c.proxy else {
                    return ensure(false, "a plan counts a node that is no proxy");
                };
                ensure(
                    proxy.comp == plan.comp
                        && self.rep(proxy.owner)? == x
                        && proxy.multiplicity > 0
                        && proxy.multiplicity == plan.shared.counts[column],
                    "a proxy does not have the number of its plan",
                )?;
                for &r in &proxy.region.roles {
                    self.step()?;
                    ensure(
                        c.up.binary_search_by_key(&r, |e| e.0).is_ok(),
                        "a proxy lacks a property of its region",
                    )?;
                }
                for &p in &proxy.region.pos {
                    self.step()?;
                    if !self.forces(child, p)? {
                        return Err(Halt::Defect(Some(p), "a proxy lacks its region's concept"));
                    }
                }
                for &n in &proxy.region.neg {
                    self.step()?;
                    if !self.excludes(child, n)? {
                        return Err(Halt::Defect(Some(n), "a proxy may leave its region"));
                    }
                }
            }
            for slot in &plan.anchor_slots {
                self.step()?;
                let anchor = self.node(slot.rep);
                ensure(
                    !anchor.pruned && anchor.merged_into == u32::MAX,
                    "a plan's anchor was merged",
                )?;
                for &(c, holds) in &slot.interface_type {
                    self.step()?;
                    let same = if holds {
                        self.forces(slot.rep, c)?
                    } else {
                        self.excludes(slot.rep, c)?
                    };
                    if !same {
                        return Err(Halt::Defect(Some(c), "a plan's anchor has another type"));
                    }
                }
            }
        }
        Ok(())
    }

    /// The neighbours of the element at `at`, which goes on from `body`.
    fn collect(
        &self,
        at: u32,
        body: u32,
        out: &mut Vec<Neighbour>,
        held: &mut Held<'m>,
    ) -> Checked {
        out.clear();
        let node = self.node(body);
        held.push_vec(
            out,
            Neighbour {
                join: Join::Itself,
                label: body,
                count: 1,
                copied: false,
            },
            self.s,
        )?;
        let parent = self.node(at).parent;
        if parent != u32::MAX {
            held.push_vec(
                out,
                Neighbour {
                    join: Join::Parent,
                    label: parent,
                    count: 1,
                    copied: false,
                },
                self.s,
            )?;
        }
        for &c in &node.children {
            self.step()?;
            let child = self.node(c);
            ensure(!child.pruned, "a removed node is still a child")?;
            let label = match self.map[c as usize] {
                BlockState::Unblocked => c,
                BlockState::Direct(t) => t,
                BlockState::Indirect(_) => {
                    return ensure(false, "a child of an unblocked node is indirectly blocked");
                }
            };
            let count = match &child.proxy {
                None => 1,
                Some(proxy) => {
                    let mut planned = false;
                    for &(_, n) in self
                        .plan(body, proxy.comp)?
                        .iter()
                        .flat_map(|p| &p.children)
                    {
                        self.step()?;
                        planned |= n == c;
                        if planned {
                            break;
                        }
                    }
                    ensure(planned, "no plan counts a proxy")?;
                    proxy.multiplicity
                }
            };
            held.push_vec(
                out,
                Neighbour {
                    join: Join::Child(c),
                    label,
                    count,
                    copied: false,
                },
                self.s,
            )?;
        }
        let mut from = 0;
        while from < node.links.len() {
            let target = node.links[from].0;
            let mut to = from;
            while to < node.links.len() && node.links[to].0 == target {
                self.step()?;
                to += 1;
            }
            let other = self.node(target);
            ensure(!other.pruned, "an edge leads to a removed node")?;
            ensure(target != parent, "an edge repeats the edge to the parent")?;
            ensure(
                node.is_nominal || other.is_nominal,
                "an edge outside the tree joins no nominal",
            )?;
            // A path never ends in a blocked node. The blocker has the same nominal edges,
            // so the elements that continue from it are read at the blocker.
            if other.is_nominal || self.map[target as usize] == BlockState::Unblocked {
                held.push_vec(
                    out,
                    Neighbour {
                        join: Join::Links(from as u32, to as u32),
                        label: target,
                        count: 1,
                        copied: !other.is_nominal,
                    },
                    self.s,
                )?;
            }
            from = to;
        }
        Ok(())
    }

    /// Whether the element at `at` has the edge `r` to a neighbour.
    fn joins(&self, at: u32, body: u32, n: &Neighbour, r: u32) -> bool {
        let up = |x: u32, r: u32| self.node(x).up.binary_search_by_key(&r, |e| e.0).is_ok();
        let node = self.node(body);
        match n.join {
            Join::Itself => {
                self.kb.reflexive[r as usize]
                    || node.self_roles.binary_search_by_key(&r, |e| e.0).is_ok()
            }
            Join::Parent => up(at, inv(r)),
            Join::Child(c) => up(c, r),
            Join::Links(from, to) => node.links[from as usize..to as usize]
                .binary_search_by_key(&r, |e| e.1)
                .is_ok(),
        }
    }

    /// The axioms on properties for one edge, whose ends have the labels `from` and `to`.
    fn edge(&self, r: u32, has: &dyn Fn(u32) -> bool, from: u32, to: u32) -> Checked {
        for &t in &self.kb.sup[r as usize] {
            self.step()?;
            ensure(has(t), "an edge lacks a superproperty")?;
        }
        for &u in &self.kb.disjoint_roles[r as usize] {
            self.step()?;
            ensure(!has(u), "an edge has disjoint properties")?;
        }
        ensure(
            !self.kb.asymmetric[r as usize] || !has(inv(r)),
            "an edge of an asymmetric property goes both ways",
        )?;
        for (x, r) in [(to, r), (from, inv(r))] {
            if let Some(c) = self.missing(x, self.kb.range[r as usize].iter().copied())? {
                return Err(Halt::Defect(Some(c), "an edge's end is outside its range"));
            }
        }
        Ok(())
    }

    /// The axioms on properties at one element. A tree edge is read from the element that
    /// it leads to, a nominal edge and a self-loop from the element that has them.
    fn edges(&self, at: u32, body: u32, around: &[Neighbour]) -> Checked {
        let node = self.node(body);
        let parent = self.node(at).parent;
        let functional = |r: u32| -> Checked {
            if !self.kb.functional[r as usize] {
                return Ok(());
            }
            let mut total = 0u128;
            for n in around {
                self.step()?;
                if self.joins(at, body, n, r) {
                    ensure(!n.copied, "a functional property meets a copied node")?;
                    total = total.saturating_add(n.count);
                }
            }
            ensure(total <= 1, "a functional property has two values")
        };
        let observers = |r: u32, target: u32| -> Checked {
            if !self.kb.counted.is_counted_role(r) {
                return Ok(());
            }
            for &i in &self.kb.counted.observers_by_role[(r / 2) as usize] {
                self.step()?;
                let o = &self.kb.counted.observers[i as usize];
                if self.has(target, o.target) && !self.has(body, o.effect) {
                    return Err(Halt::Defect(Some(o.effect), "an edge's domain is missing"));
                }
            }
            Ok(())
        };
        for n in around {
            match n.join {
                Join::Itself => {
                    for &(r, _) in &node.self_roles {
                        self.step()?;
                        let has = |t: u32| {
                            self.kb.reflexive[t as usize]
                                || node.self_roles.binary_search_by_key(&t, |e| e.0).is_ok()
                        };
                        for &t in &self.kb.sup[r as usize] {
                            self.step()?;
                            ensure(has(t), "a self-loop lacks a superproperty")?;
                        }
                        for &u in &self.kb.disjoint_roles[r as usize] {
                            self.step()?;
                            ensure(!has(u), "a self-loop has disjoint properties")?;
                        }
                        for c in self.kb.range[r as usize]
                            .iter()
                            .chain(&self.kb.range[inv(r) as usize])
                        {
                            self.step()?;
                            if !self.has(body, *c) {
                                return Err(Halt::Defect(
                                    Some(*c),
                                    "a self-loop's node is outside its range",
                                ));
                            }
                        }
                        functional(r)?;
                        observers(r, body)?;
                    }
                }
                Join::Parent => {
                    let up = &self.node(at).up;
                    let has = |t: u32| up.binary_search_by_key(&t, |e| e.0).is_ok();
                    for &(r, _) in up {
                        self.step()?;
                        self.edge(r, &has, parent, body)?;
                        functional(inv(r))?;
                        observers(inv(r), parent)?;
                    }
                }
                Join::Child(c) => {
                    for &(r, _) in &self.node(c).up {
                        self.step()?;
                        functional(r)?;
                        observers(r, n.label)?;
                    }
                }
                Join::Links(from, to) => {
                    let links = &node.links[from as usize..to as usize];
                    let has = |t: u32| links.binary_search_by_key(&t, |e| e.1).is_ok();
                    for &(target, r, _) in links {
                        self.step()?;
                        self.edge(r, &has, body, target)?;
                        functional(r)?;
                        observers(r, target)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether concept `c` of the element's label holds between the element and `around`.
    fn concept(&self, at: u32, body: u32, around: &[Neighbour], c: u32) -> Checked {
        let kb = self.kb;
        let not = kb.neg[c as usize];
        ensure(
            not == u32::MAX || not == NO_NEG || !self.has(body, not),
            "a label has a concept and its complement",
        )?;
        match kb.cons[c as usize] {
            Con::Top => Ok(()),
            Con::Bot => ensure(false, "a label has the empty concept"),
            Con::Atom(a) => {
                let given = kb.unfold[a as usize].iter().copied();
                ensure(
                    self.missing(body, given)?.is_none(),
                    "a class lacks what its axioms give it",
                )?;
                for &g in &kb.atom_disj_groups[a as usize] {
                    self.step()?;
                    let hits = &self.node(body).disj_hit;
                    ensure(
                        hits.binary_search_by_key(&g, |e| e.0)
                            .is_ok_and(|p| hits[p].1 == a),
                        "a label has two disjoint classes",
                    )?;
                }
                Ok(())
            }
            Con::Not(a) => ensure(
                !self.has_con(body, &Con::Atom(a)),
                "a label has a class and its complement",
            ),
            Con::Nom(i) => {
                let own = self.nom_node.get(i as usize);
                ensure(
                    own.map(|&x| self.rep(x)).transpose()? == Some(body),
                    "a nominal is true away from its node",
                )?;
                ensure(
                    self.node(body)
                        .noms
                        .binary_search_by_key(&i, |e| e.0)
                        .is_ok()
                        && !self.apart_from_individual(body, i)?,
                    "a node stands for two different individuals",
                )
            }
            Con::NotNom(i) => ensure(
                !self.has_con(body, &Con::Nom(i)),
                "a label has a nominal and its complement",
            ),
            Con::And(ref cs) => {
                let missing = self.missing(body, cs.iter().copied())?;
                ensure(missing.is_none(), "a conjunct is missing")
            }
            Con::Or(ref cs) => {
                for &d in cs {
                    self.step()?;
                    if self.has(body, d) {
                        return Ok(());
                    }
                }
                ensure(false, "no disjunct holds")
            }
            Con::All(r, f) => {
                let start = kb.nfa_start[r as usize];
                if start != u32::MAX {
                    return ensure(
                        self.has_con(body, &Con::AllNfa(start, f)),
                        "a universal restriction did not enter its automaton",
                    );
                }
                for n in around {
                    self.step()?;
                    if !self.joins(at, body, n, r) {
                        continue;
                    }
                    ensure(
                        self.has(n.label, f),
                        "a neighbour lacks a universal's value",
                    )?;
                }
                for &t in &kb.trans_sub[r as usize] {
                    let mut next = None;
                    for n in around {
                        self.step()?;
                        if !self.joins(at, body, n, t) {
                            continue;
                        }
                        let next = *next.get_or_insert_with(|| kb.cons.lookup(&Con::All(t, f)));
                        ensure(
                            next.is_some_and(|&d| self.has(n.label, d)),
                            "a universal does not pass along a transitive property",
                        )?;
                    }
                }
                Ok(())
            }
            Con::AllNfa(q, f) => {
                ensure(
                    !kb.nfa_accept[q as usize] || self.has(body, f),
                    "an accepting state lacks its value",
                )?;
                for &(r, q2) in &kb.nfa_trans[q as usize] {
                    let mut next = None;
                    for n in around {
                        self.step()?;
                        if !self.joins(at, body, n, r) {
                            continue;
                        }
                        let next = *next.get_or_insert_with(|| kb.cons.lookup(&Con::AllNfa(q2, f)));
                        ensure(
                            next.is_some_and(|&d| self.has(n.label, d)),
                            "a neighbour lacks the next state of an automaton",
                        )?;
                    }
                }
                Ok(())
            }
            Con::IfAtom(a, rest) => ensure(
                self.has(body, rest) || !self.has_con(body, &Con::Atom(a)),
                "a guard on a class did not fire",
            ),
            Con::IfSome(r, target, rest) => {
                if self.has(body, rest) {
                    return Ok(());
                }
                for n in around {
                    self.step()?;
                    if !self.joins(at, body, n, r) {
                        continue;
                    }
                    ensure(
                        !self.has(n.label, target),
                        "a guard on a neighbour did not fire",
                    )?;
                }
                Ok(())
            }
            Con::Least(n, r, q) => {
                let mut total = 0u128;
                for w in around {
                    self.step()?;
                    if !self.joins(at, body, w, r) {
                        continue;
                    }
                    if self.forces(w.label, q)? {
                        total = total.saturating_add(w.count);
                        if total >= u128::from(n) {
                            return Ok(());
                        }
                    }
                }
                ensure(
                    total >= u128::from(n),
                    "an at-least restriction lacks a witness",
                )
            }
            Con::Most(n, r, q) => {
                let (mut holding, mut possible) = (0u128, 0u128);
                for w in around {
                    self.step()?;
                    if !self.joins(at, body, w, r) {
                        continue;
                    }
                    if self.excludes(w.label, q)? {
                        continue;
                    }
                    let forced = self.forces(w.label, q)?;
                    // A class that a label leaves out is false there, and so is a nominal.
                    let absent =
                        !forced && matches!(kb.cons[q as usize], Con::Atom(_) | Con::Nom(_));
                    ensure(
                        !w.copied || absent,
                        "a nominal's at-most restriction counts a copied node",
                    )?;
                    possible = possible.saturating_add(w.count);
                    if forced {
                        holding = holding.saturating_add(w.count);
                    }
                }
                ensure(
                    holding <= u128::from(n),
                    "an at-most restriction has too many witnesses",
                )?;
                ensure(
                    holding == possible || possible <= u128::from(n),
                    "an at-most restriction leaves a neighbour undecided",
                )
            }
            Con::SelfRole(r) => ensure(
                self.joins(at, body, &around[0], r),
                "a self restriction has no loop",
            ),
            Con::NotSelfRole(r) => ensure(
                !self.joins(at, body, &around[0], r),
                "a node has a forbidden loop",
            ),
            Con::Data(a) => {
                if let DataAtom::AtLeast(d, n, _) = kb.data_atoms[a as usize]
                    && n >= 1
                {
                    for &sup in &kb.data_sup[d] {
                        self.step()?;
                        for &c in &kb.data_domains[sup] {
                            self.step()?;
                            ensure(self.has(body, c), "a data property's domain is missing")?;
                        }
                    }
                }
                Ok(())
            }
        }
    }

    fn element(
        &self,
        at: u32,
        body: u32,
        around: &mut Vec<Neighbour>,
        held: &mut Held<'m>,
    ) -> Checked {
        self.collect(at, body, around, held)?;
        self.edges(at, body, around)?;
        if let Some(g) = self.missing(body, self.kb.global.iter().copied())? {
            return Err(Halt::Defect(Some(g), "a global axiom does not hold"));
        }
        for &(c, _) in &self.node(body).label {
            self.step()?;
            match self.concept(at, body, around, c) {
                Err(Halt::Defect(None, reason)) => return Err(Halt::Defect(Some(c), reason)),
                other => other?,
            }
        }
        Ok(())
    }

    /// The assertions about the individuals.
    fn assertions(&self) -> Result<(), (u32, Halt)> {
        let kb = self.kb;
        for (i, &x) in self.nom_node.iter().enumerate() {
            self.step().map_err(|e| (x, e.into()))?;
            let x = self.rep(x).map_err(|e| (x, e.into()))?;
            let node = self.node(x);
            let holds = || -> Checked {
                ensure(
                    node.is_nominal
                        && !node.pruned
                        && node.noms.binary_search_by_key(&(i as u32), |e| e.0).is_ok(),
                    "an individual has no node",
                )?;
                if self.kept(x) {
                    return Ok(());
                }
                for &c in &kb.ind_assertions[i] {
                    self.step()?;
                    if !self.has(x, c) {
                        return Err(Halt::Defect(Some(c), "a class assertion does not hold"));
                    }
                }
                Ok(())
            };
            holds().map_err(|e| (x, e))?;
        }
        if self.nom_node.is_empty() {
            return Ok(());
        }
        for &(a, b, r) in &kb.obj_assertions {
            let (x, y) = (self.nom_node[a as usize], self.nom_node[b as usize]);
            self.step().map_err(|e| (x, e.into()))?;
            let x = self.rep(x).map_err(|e| (x, e.into()))?;
            let y = self.rep(y).map_err(|e| (y, e.into()))?;
            let holds = || -> Checked {
                if self.kept(x) && self.kept(y) {
                    return Ok(());
                }
                let node = self.node(x);
                ensure(
                    if x == y {
                        kb.reflexive[r as usize]
                            || node.self_roles.binary_search_by_key(&r, |e| e.0).is_ok()
                    } else {
                        node.links
                            .binary_search_by_key(&(y, r), |e| (e.0, e.1))
                            .is_ok()
                    },
                    "a property assertion does not hold",
                )
            };
            holds().map_err(|e| (x, e))?;
        }
        for &(a, b) in &kb.same_ind {
            let (x, y) = (self.nom_node[a as usize], self.nom_node[b as usize]);
            self.step().map_err(|e| (x, e.into()))?;
            let x = self.rep(x).map_err(|e| (x, e.into()))?;
            if x != self.rep(y).map_err(|e| (y, e.into()))? {
                return Err((x, Halt::Defect(None, "equal individuals have two nodes")));
            }
        }
        Ok(())
    }
}

impl<'m> Search<'_, '_, 'm> {
    /// Checks the completed graph under the blocking map `map`. `None` when it is a model.
    pub(super) fn completion_defect(&mut self, map: &[BlockState]) -> Result<Option<Defect>, Stop> {
        #[cfg(test)]
        self.kb.controls.visit(controls::Site::Validation);
        // The solver of the datatypes answers for a label alone, which blocking leaves whole.
        if !self.kb.data_atoms.is_empty() {
            for (x, state) in map.iter().enumerate() {
                self.s.scan_step()?;
                let node = &self.st.nodes[x];
                if *state != BlockState::Unblocked
                    || node.pruned
                    || (self.checked.1.get(x) == Some(state)
                        && Rc::ptr_eq(&self.checked.0[x], node))
                {
                    continue;
                }
                match self.check_data(x as u32) {
                    Ok(()) => {}
                    Err(Stop::Clash(_)) => {
                        return Ok(Some(Defect {
                            node: x as u32,
                            body: x as u32,
                            concept: None,
                            reason: "the data restrictions do not hold together",
                        }));
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        let check = Check {
            kb: self.kb,
            nodes: &self.st.nodes,
            nom_node: &self.st.nom_node,
            map,
            checked: self.checked,
            s: self.s,
            work: Cell::new(*self.work),
            read: Cell::new(0),
        };
        let mut held = Held::new(self.s.meter);
        let mut around = Vec::new();
        let mut all = || -> Result<(), (u32, u32, Halt)> {
            for x in 0..map.len() as u32 {
                check.step().map_err(|e| (x, x, e.into()))?;
                let node = check.node(x);
                if node.pruned || node.merged_into != u32::MAX {
                    continue;
                }
                check.blocks(x).map_err(|e| (x, x, e))?;
                let body = match map[x as usize] {
                    BlockState::Unblocked => x,
                    BlockState::Direct(t) => t,
                    BlockState::Indirect(_) => continue,
                };
                if body == x {
                    check.plans(x).map_err(|e| (x, x, e))?;
                }
                let kept = check.kept_with_neighbours(x, body);
                let kept = kept.map_err(|e| (x, x, e.into()))?;
                if kept {
                    tally!(check.kb, elements_kept);
                    #[cfg(not(test))]
                    continue;
                }
                let element = check.element(x, body, &mut around, &mut held);
                #[cfg(test)]
                assert!(
                    !kept || !matches!(element, Err(Halt::Defect(..))),
                    "a kept element does not hold"
                );
                element.map_err(|e| (x, body, e))?;
            }
            check.assertions().map_err(|(x, e)| (x, x, e))
        };
        let result = all();
        drop((around, held));
        #[cfg(test)]
        self.kb.controls.tally.entries_checked.add(check.read.get());
        let left = check.work.get();
        *self.work = left;
        match result {
            Ok(()) => Ok(None),
            Err((_, _, Halt::Stop(e))) => Err(e),
            Err((node, body, Halt::Defect(concept, reason))) => Ok(Some(Defect {
                node,
                body,
                concept,
                reason,
            })),
        }
    }

    /// Ends a search whose rules have all run. `true` accepts the graph as a model. After a
    /// defect the search goes on under a narrower blocking condition, or ends undecided.
    pub(super) fn accept_completion(&mut self, map: &[BlockState]) -> Result<bool, Stop> {
        let blocked = self.s.scan_any(map, |b| Ok(*b != BlockState::Unblocked))?;
        #[cfg(test)]
        self.compare_lazy_blocking(map)?;
        let defect = self.completion_defect(map)?;
        #[cfg(test)]
        let defect = if blocked && self.kb.controls.fault == controls::Fault::RefuseBlocks {
            defect.or(Some(Defect {
                node: 0,
                body: 0,
                concept: None,
                reason: "refused by the test",
            }))
        } else {
            defect
        };
        let Some(_defect) = defect else {
            #[cfg(test)]
            self.count_blocks(map);
            return Ok(true);
        };
        #[cfg(test)]
        {
            tally!(self.kb, rejected);
            if self.kb.controls.refusal_is_failure {
                panic!("{}", self.describe_defect(&_defect));
            }
        }
        match self.blocking.narrower() {
            Some(narrower) if blocked => self.narrow_blocking(narrower, map)?,
            _ => {
                tally!(self.kb, refused);
                return Err(Stop::Over);
            }
        }
        Ok(false)
    }

    /// Forgets every block and queues again what the blocked nodes and the nominals ask for.
    /// The condition stays narrow after an undo, so no search refuses the same block twice.
    fn narrow_blocking(&mut self, to: Blocking, map: &[BlockState]) -> Result<(), Stop> {
        self.blocking = to;
        self.reset_blockers();
        self.blocked_dirty_from = 0;
        self.leasts_scan = self.st.leasts_head;
        self.first_blocked_least = usize::MAX;
        self.last_blocked_node = 0;
        for (x, state) in map.iter().enumerate() {
            self.s.scan_step()?;
            let node = &self.st.nodes[x];
            if node.pruned || (!node.is_nominal && *state == BlockState::Unblocked) {
                continue;
            }
            if self.kb.counted.active {
                self.requeue_node_counted(x as u32)?;
            }
            if self.kb.counted.has_non_counted_roles() {
                self.push_dirty(x as u32)?;
            }
        }
        Ok(())
    }

    /// The flags that the search kept while it ran agree with a map made from nothing.
    #[cfg(test)]
    fn compare_lazy_blocking(&mut self, map: &[BlockState]) -> Result<(), Stop> {
        self.ensure_blocking()?;
        for (x, state) in map.iter().enumerate() {
            assert_eq!(
                self.blocked_cache[x],
                *state != BlockState::Unblocked,
                "node {x} has a stale blocking flag, and the full map says {state:?}"
            );
        }
        Ok(())
    }

    #[cfg(test)]
    fn count_blocks(&self, map: &[BlockState]) {
        let tally = &self.kb.controls.tally;
        tally.accepted.add(1);
        for (x, state) in map.iter().enumerate() {
            let BlockState::Direct(t) = *state else {
                continue;
            };
            let (node, other) = (&self.st.nodes[x], &self.st.nodes[t as usize]);
            if !self.same(x as u32, t) {
                tally.subset_blocks.add(1);
            } else if self.same(node.parent, other.parent)
                && node.up.iter().map(|e| e.0).eq(other.up.iter().map(|e| e.0))
            {
                tally.pairwise_blocks.add(1);
            } else {
                tally.core_blocks.add(1);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn describe_defect(&self, d: &Defect) -> String {
        let label = |x: u32| {
            self.st.nodes[x as usize]
                .label
                .iter()
                .map(|e| e.0)
                .collect::<Vec<_>>()
        };
        format!(
            "the completion is not a model: {} (node {}, body {}, concept {:?}, parent {}, {:?} \
             blocking, counted {}, root {}, labels {:?} and {:?})",
            d.reason,
            d.node,
            d.body,
            d.concept,
            self.st.nodes[d.node as usize].parent,
            self.blocking,
            self.kb.counted.active,
            self.st.test_root,
            label(d.node),
            label(d.body),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `f` on a check with no steps left, over the completed graph of a module that
    /// `change` may alter first. The thirty-second entry read then ends the check.
    fn without_work(
        body: &str,
        mode: CountedMode,
        change: impl FnOnce(&mut Search<'_, '_, '_>),
        f: impl FnOnce(&Check<'_, '_>) -> bool,
    ) {
        let body = format!("Prefix(:=<urn:t:>) Ontology({body})");
        let axioms = crate::ofn_read::parse(&body).unwrap().axioms;
        let axioms: Vec<Axiom> = axioms.into_iter().collect();
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let admit = |n: usize| n <= 1 << 28;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let mut kb = Kb::read_with_mode(&rows, mode, &s).unwrap().unwrap();
        let mut work = WORK;
        let mut search = Search::new(&mut kb, &s, &mut work);
        assert_eq!(search.run(&[], false, None).unwrap(), Some(true));
        change(&mut search);
        let map = vec![BlockState::Unblocked; search.st.nodes.len()];
        let check = Check {
            kb: search.kb,
            nodes: &search.st.nodes,
            nom_node: &search.st.nom_node,
            map: &map,
            checked: (&[], &[]),
            s: &s,
            work: Cell::new(0),
            read: Cell::new(0),
        };
        assert!(f(&check));
        drop(search);
        kb.free(&s);
    }

    /// `n` individuals that no axiom but their declaration mentions.
    fn individuals(n: usize) -> String {
        (0..n)
            .map(|i| format!("Declaration(NamedIndividual(:i{i})) "))
            .collect()
    }

    #[test]
    fn individuals_without_assertions_count_as_entries() {
        let run = |n, f: fn(&Check<'_, '_>) -> bool| {
            without_work(&individuals(n), CountedMode::Auto, |_| {}, f);
        };
        run(31, |check| check.assertions().is_ok());
        run(32, |check| {
            matches!(check.assertions(), Err((_, Halt::Stop(Stop::Over))))
        });
    }

    #[test]
    fn each_merge_on_the_way_to_a_node_counts_as_an_entry() {
        let run = |n: usize, f: fn(&Check<'_, '_>) -> bool| {
            let chain = |search: &mut Search<'_, '_, '_>| {
                for x in 0..n - 1 {
                    Rc::make_mut(&mut search.st.nodes[x]).merged_into = x as u32 + 1;
                }
            };
            without_work(&individuals(n), CountedMode::Auto, chain, f);
        };
        run(32, |check| matches!(check.rep(0), Ok(31)));
        run(33, |check| matches!(check.rep(0), Err(Stop::Over)));
    }

    /// No property is functional or counted here, so only the reading of the list is left.
    #[test]
    fn each_property_to_a_child_counts_as_an_entry() {
        let run = |properties: usize, f: fn(&Check<'_, '_>, u32, &[Neighbour]) -> bool| {
            let mut body = String::from("ClassAssertion(ObjectSomeValuesFrom(:r0 :B) :a)");
            for i in 1..properties {
                body.push_str(&format!(" SubObjectPropertyOf(:r0 :r{i})"));
            }
            without_work(
                &body,
                CountedMode::ExplicitOnly,
                |_| {},
                |check| {
                    let a = check.nom_node[0];
                    let child = check.node(a).children[0];
                    assert_eq!(check.node(child).up.len(), properties);
                    let around = [Neighbour {
                        join: Join::Child(child),
                        label: child,
                        count: 1,
                        copied: false,
                    }];
                    f(check, a, &around)
                },
            );
        };
        run(31, |check, a, around| check.edges(a, a, around).is_ok());
        run(32, |check, a, around| {
            matches!(check.edges(a, a, around), Err(Halt::Stop(Stop::Over)))
        });
    }

    #[test]
    fn each_plan_that_a_lookup_passes_over_counts_as_an_entry() {
        let run = |plans: usize, f: fn(Result<Option<&CountPlanState>, Stop>) -> bool| {
            let repeat = |search: &mut Search<'_, '_, '_>| {
                let node = (search.st.nodes.iter_mut())
                    .find(|n| !n.count_plans.is_empty())
                    .unwrap();
                let plan = Rc::clone(&node.count_plans[0]);
                Rc::make_mut(node).count_plans = vec![plan; plans];
            };
            // A number this large is only read through a plan.
            let body = "ClassAssertion(:A :a) ClassAssertion(ObjectSomeValuesFrom(:s :A) :a)
                 SubClassOf(:A ObjectExactCardinality(1000 :r :F))";
            without_work(body, CountedMode::CountedOnly, repeat, |check| {
                let x = (check.nodes.iter())
                    .position(|n| n.count_plans.len() == plans)
                    .unwrap();
                let other = check.nodes[x].count_plans[0].comp + 1;
                f(check.plan(x as u32, other))
            });
        };
        run(31, |plan| matches!(plan, Ok(None)));
        run(32, |plan| matches!(plan, Err(Stop::Over)));
    }

    #[test]
    fn each_entry_of_two_compared_lists_counts() {
        without_work(
            &individuals(1),
            CountedMode::Auto,
            |_| {},
            |check| {
                matches!(check.equal(&[7; 31], &[7; 31]), Ok(true))
                    && matches!(check.equal(&[7; 2], &[7; 2]), Err(Stop::Over))
            },
        );
    }
}

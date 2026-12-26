//! The facts that a kept OWL 2 EL run loses with its removed axioms (roadmap item 1365).
//!
//! The coarse invalidation clears every context that holds any part of a changed left
//! side and every context that links into one, so removing the definition of a class
//! clears every context below its genus. [`retract`] follows derivations instead. It
//! starts from the conclusions that the removed inclusions and disjointness sets gave,
//! and takes away each fact that some rule derived from a fact taken away, whether or
//! not another derivation still holds. The facts left have derivations that use no
//! removed axiom, so a context that lost nothing keeps its state. A context that lost a
//! fact is cleared by the caller and derives again what the remaining axioms give.
//!
//! The rules followed are those of the saturation over an index without individuals,
//! data, Horn rules or Tier D ([`saturate::plain`]):
//!
//! - a subsumer gives its told subsumers, the operands of an intersection, each
//!   intersection it is an operand of, the link of an existential restriction, the loops
//!   of a self restriction, and through the kept propagations the restrictions that the
//!   sources of the context's links hold
//! - a link gives its source the restrictions its target propagates, `owl:Nothing` when
//!   the target holds it, and with a link before or after it the links that chains
//!   compose
//! - an unsatisfiable context does not record which subsumers made it so, and loses
//!   `owl:Nothing` with any other loss
//!
//! A fact that a context derives from its root by the told subsumptions and intersections
//! of the new index alone is never lost, whatever else derived it ([`Rooted`]). Most
//! removed axioms are one of several that give a class its ancestors, such as a told
//! superclass beside a definition with the same genus, and without this check the walk
//! would take the shared ancestors from every context below the class. The check leaves
//! out unsatisfiable contexts, which can lack the facts that such a derivation goes
//! through.
//!
//! A context can hold an intersection or restriction that an earlier edit took out of
//! the index. Such a fact is still entailed, and the walk finds it by its operands or in
//! the propagations of the context that gave it rather than in the index, so that it does
//! not outlive its support. A cleared context does not derive such a fact or propagation
//! again, and a later walk could then not find what other contexts took from it. So the
//! walk also takes these away from every context that is to be cleared, with all that
//! followed from them.
//!
//! A fact leaves its context when the walk reaches it and not when a rule names it, so a
//! conclusion with two premises is found from whichever of them goes first. This also
//! bounds the walk by the derivations of the contexts it changes, without a table of the
//! facts it has seen.

use super::index::{BOTTOM, CompScratch, Ex, Index, NO_ROLE, Node, Role, TOP};
use super::{Error, Marks, POLL_INVALIDATE, Scratch, poll, saturate};

/// A fact to take away: that `ctx` is subsumed by `to` when `role` is [`NO_ROLE`], and
/// otherwise that `ctx` links to the context `to` by `role`. With [`CLEARED`] it is what
/// `ctx` will not derive again once it is cleared.
#[derive(Clone, Copy)]
pub(super) struct Lost {
    ctx: Ex,
    role: Role,
    to: Ex,
}

/// Not the id of a role, which are dense from 0.
const CLEARED: Role = NO_ROLE - 1;

impl Lost {
    /// The facts and propagations of a context to be cleared that the index lacks.
    pub(super) fn cleared(ctx: Ex) -> Lost {
        Lost {
            ctx,
            role: CLEARED,
            to: ctx,
        }
    }

    pub(super) fn sub(ctx: Ex, to: Ex) -> Lost {
        Lost {
            ctx,
            role: NO_ROLE,
            to,
        }
    }

    fn link(ctx: Ex, role: Role, to: Ex) -> Lost {
        Lost { ctx, role, to }
    }
}

/// What [`retract`] did beside the contexts it marked.
pub(super) struct Retracted {
    /// the bytes of its lists
    pub lists: usize,
    /// the contexts whose tables it changed, a target that lost a link included, and
    /// the bytes of their states before that
    pub measured: Marks,
    pub bytes: usize,
}

/// Whether [`retract`] knows every rule that a saturation over `ix` applies.
pub(super) fn supported(ix: &Index) -> bool {
    saturate::plain(ix)
        && ix.horn.is_none()
        && ix.dl.is_none()
        && ix.top_chain.is_none()
        && ix.universal.is_empty()
        && ix.keys.is_empty()
}

/// Whether the index has the rule that derives `k`, an intersection from its operands or
/// an existential restriction from a link. Any other expression has no such rule.
fn indexed(k: Ex, nodes: &[Node], ix: &Index) -> bool {
    // the lists of a head are sorted, and that of a common genus holds thousands
    let has = |list: &[(Ex, Ex)], entry| {
        debug_assert!(list.is_sorted());
        list.binary_search(&entry).is_ok()
    };
    match nodes[k as usize] {
        Node::Conj(a, b) => has(ix.conj_of(ix.head(a)), (b, k)),
        Node::Exist(r, f) => has(ix.exist_of(ix.head(f)), (r, k)),
        _ => true,
    }
}

/// The subsumers that the contexts the walk visits derive from their roots without a
/// link, each context's computed at its first loss.
struct Rooted {
    /// the place in `held` of each context's, empty for one not visited
    spans: Vec<(u32, u32)>,
    /// each context's subsumers, sorted
    held: Vec<Ex>,
    seen: Marks,
    todo: Vec<Ex>,
}

impl Rooted {
    fn new(contexts: usize, nodes: usize, budget: &mut Scratch<'_>) -> Result<Rooted, Error> {
        budget.grow(contexts * size_of::<(u32, u32)>() + Marks::bytes_for(nodes))?;
        Ok(Rooted {
            spans: vec![(0, 0); contexts],
            held: Vec::new(),
            seen: Marks::new(nodes),
            todo: Vec::new(),
        })
    }

    /// Whether the context `me` derives `x` from its root by told subsumptions and
    /// intersections. Each fact found has a derivation from the root over the axioms
    /// left, so a cycle of subsumptions gives itself no support.
    fn derives(
        &mut self,
        me: Ex,
        x: Ex,
        nodes: &[Node],
        ix: &Index,
        budget: &mut Scratch<'_>,
    ) -> Result<bool, Error> {
        if self.spans[me as usize].1 == 0 {
            let from = self.held.len();
            for e in [me, TOP] {
                if self.seen.insert(e) {
                    budget.push(&mut self.todo, e)?;
                    budget.push(&mut self.held, e)?;
                }
            }
            while let Some(d) = self.todo.pop() {
                let head = ix.head(d);
                let operands = match nodes[d as usize] {
                    Node::Conj(a, b) => [a, b],
                    _ => [d, d],
                };
                let both = ix
                    .conj_of(head)
                    .iter()
                    .filter(|&&(p, _)| self.seen.has(p))
                    .map(|&(_, k)| k);
                // collected through `held`, so that `seen` is not borrowed as it grows
                let at = self.held.len();
                for k in both {
                    budget.push(&mut self.held, k)?;
                }
                for &t in ix.told_of(head).iter().chain(&operands) {
                    budget.push(&mut self.held, t)?;
                }
                let mut end = at;
                for i in at..self.held.len() {
                    let t = self.held[i];
                    if self.seen.insert(t) {
                        self.held[end] = t;
                        end += 1;
                        budget.push(&mut self.todo, t)?;
                    }
                }
                self.held.truncate(end);
            }
            for &e in &self.held[from..] {
                self.seen.remove(e);
            }
            self.held[from..].sort_unstable();
            let place = |n: usize| {
                u32::try_from(n).map_err(|_| Error::Memory {
                    limit: budget.limits.max_memory.unwrap_or(usize::MAX),
                    used: usize::MAX,
                })
            };
            self.spans[me as usize] = (place(from)?, place(self.held.len())?);
        }
        let (from, to) = self.spans[me as usize];
        Ok(self.held[from as usize..to as usize]
            .binary_search(&x)
            .is_ok())
    }

    fn bytes(&self) -> usize {
        (self.held.capacity() + self.todo.capacity()) * size_of::<Ex>()
    }
}

/// Takes away the facts in `queue` and every fact derived from one, and marks the
/// contexts that lost a fact. The marked contexts are left without what they lost and
/// must be cleared, also when the walk stops with an error.
pub(super) fn retract(
    ctx: &mut saturate::Contexts,
    nodes: &[Node],
    conj: &dyn Fn(Ex, Ex) -> Option<Ex>,
    ix: &Index,
    mut queue: Vec<Lost>,
    touched: &mut Marks,
    budget: &mut Scratch<'_>,
) -> Result<Retracted, Error> {
    let limits = budget.limits;
    let roles = &ix.roles;
    let mut comp = CompScratch::default();
    // the intersections among the subsumers of the context last read, since the facts of
    // one context mostly follow each other
    let mut conjs: Vec<(Ex, Ex, Ex)> = Vec::new();
    let mut conjs_of = Ex::MAX;
    let mut steps = 0usize;
    // a table's capacity can fall as entries leave it, so a state is measured first
    budget.grow(Marks::bytes_for(ctx.len()))?;
    let mut measured = Marks::new(ctx.len());
    let mut bytes = 0usize;
    let mut rooted = Rooted::new(ctx.len(), nodes.len(), budget)?;
    // the targets of one composition, copied out of the shared scratch
    let compose = |r1: Role, r2: Role, comp: &mut CompScratch, out: &mut Vec<Role>| {
        out.clear();
        roles
            .comp_with_fallible(
                r1,
                r2,
                comp,
                |_, _| Ok::<(), Error>(()),
                |_| Ok::<(), Error>(()),
            )
            .map(|ts| out.extend_from_slice(ts))
    };
    let mut targets: Vec<Role> = Vec::new();
    while let Some(Lost { ctx: me, role, to }) = queue.pop() {
        steps += 1;
        if steps.is_multiple_of(POLL_INVALIDATE) {
            poll(limits)?;
        }
        if role == CLEARED {
            let Some(c) = ctx.get_mut(me as usize).and_then(|c| c.get_mut()) else {
                continue;
            };
            let st = c.st.get_mut();
            for &(s, x) in &st.props {
                if !indexed(x, nodes, ix) {
                    for (r, srcs) in &st.back {
                        if roles.sub(*r, s) {
                            for e in srcs.members() {
                                budget.push(&mut queue, Lost::sub(e, x))?;
                            }
                        }
                    }
                }
            }
            for &k in &st.subs {
                if !indexed(k, nodes, ix) {
                    budget.push(&mut queue, Lost::sub(me, k))?;
                }
            }
            continue;
        }
        if role != NO_ROLE {
            let Some(target) = ctx.get_mut(to as usize).and_then(|c| c.get_mut()) else {
                continue;
            };
            let st = target.st.get_mut();
            let Some(at) = st.back.iter().position(|(r, _)| *r == role) else {
                continue;
            };
            if !st.back[at].1.contains(&me) {
                continue;
            }
            if measured.insert(to) {
                bytes += st.bytes();
            }
            st.back[at].1.forget(me);
            if touched.insert(me) {
                budget.push(&mut queue, Lost::cleared(me))?;
            }
            for &(s, x) in &st.props {
                if roles.sub(role, s) {
                    budget.push(&mut queue, Lost::sub(me, x))?;
                }
            }
            if st.bottom {
                budget.push(&mut queue, Lost::sub(me, BOTTOM))?;
            }
            // the link as the first of a chain's two
            for &(r2, f) in &st.fwd.list {
                compose(role, r2, &mut comp, &mut targets)?;
                for &t in &targets {
                    budget.push(&mut queue, Lost::link(me, t, f))?;
                    if roles.is_empty_role(t) {
                        budget.push(&mut queue, Lost::sub(me, BOTTOM))?;
                    }
                }
            }
            // and as the second, which a chain reads from the source's forward links
            if roles.keeps_forward(role)
                && let Some(source) = ctx.get_mut(me as usize).and_then(|c| c.get_mut())
            {
                let st = source.st.get_mut();
                if st.fwd.contains(&(role, to)) {
                    for (r1, srcs) in &st.back {
                        compose(*r1, role, &mut comp, &mut targets)?;
                        for &t in &targets {
                            for e in srcs.members() {
                                budget.push(&mut queue, Lost::link(e, t, to))?;
                                if roles.is_empty_role(t) {
                                    budget.push(&mut queue, Lost::sub(e, BOTTOM))?;
                                }
                            }
                        }
                    }
                }
            }
            continue;
        }
        let Some(c) = ctx.get_mut(me as usize).and_then(|c| c.get_mut()) else {
            continue;
        };
        let st = c.st.get_mut();
        if !st.subs.contains(&to) {
            continue;
        }
        // An unsatisfiable context stops deriving, so it can lack the facts between its
        // root and this one, by which a later walk would find that this one is lost.
        if !st.bottom && rooted.derives(me, to, nodes, ix, budget)? {
            continue;
        }
        if measured.insert(me) {
            bytes += st.bytes();
        }
        st.subs.remove(to);
        if touched.insert(me) {
            budget.push(&mut queue, Lost::cleared(me))?;
        }
        if to == BOTTOM {
            st.bottom = false;
            for (_, srcs) in &st.back {
                for e in srcs.members() {
                    budget.push(&mut queue, Lost::sub(e, BOTTOM))?;
                }
            }
            continue;
        }
        if st.bottom {
            budget.push(&mut queue, Lost::sub(me, BOTTOM))?;
        }
        // the restrictions its links' sources hold for it
        for &(s, x) in &st.props {
            if matches!(nodes[x as usize], Node::Exist(_, f) if f == to) {
                for (r, srcs) in &st.back {
                    if roles.sub(*r, s) {
                        for e in srcs.members() {
                            budget.push(&mut queue, Lost::sub(e, x))?;
                        }
                    }
                }
            }
        }
        match nodes[to as usize] {
            Node::Conj(a, b) => {
                for x in [a, b] {
                    if st.subs.contains(&x) {
                        budget.push(&mut queue, Lost::sub(me, x))?;
                    }
                }
            }
            Node::Exist(r, f) => {
                // the successor that the index gives the restriction, or gave it before
                // an edit took its last positive occurrence away
                budget.push(&mut queue, Lost::link(me, r, f))?;
                let succ = ix.head(to).succ;
                if succ != f {
                    budget.push(&mut queue, Lost::link(me, r, succ))?;
                }
                if let Some(range) = roles.range.get(r as usize).copied().flatten()
                    && let Some(both) = conj(f, range)
                    && both != succ
                {
                    budget.push(&mut queue, Lost::link(me, r, both))?;
                }
            }
            Node::SelfLoop(_) => {
                // which loops the restriction gave, alone or in a chain, is not recorded
                for &l in &st.loops {
                    budget.push(&mut queue, Lost::link(me, l, me))?;
                    if let Some(c) = roles.range.get(l as usize).copied().flatten() {
                        budget.push(&mut queue, Lost::sub(me, c))?;
                    }
                }
                for &x in &st.subs {
                    if matches!(nodes[x as usize], Node::SelfLoop(_)) {
                        budget.push(&mut queue, Lost::sub(me, x))?;
                    }
                }
            }
            _ => {}
        }
        for &t in ix.told_of(ix.head(to)) {
            if st.subs.contains(&t) {
                budget.push(&mut queue, Lost::sub(me, t))?;
            }
        }
        if conjs_of != me {
            conjs_of = me;
            conjs.clear();
            for &k in &st.subs {
                if let Node::Conj(a, b) = nodes[k as usize] {
                    budget.push(&mut conjs, (a, b, k))?;
                }
            }
        }
        for &(a, b, k) in &conjs {
            if a == to || b == to {
                budget.push(&mut queue, Lost::sub(me, k))?;
            }
        }
    }
    Ok(Retracted {
        lists: rooted.bytes()
            + queue.capacity() * size_of::<Lost>()
            + conjs.capacity() * size_of::<(Ex, Ex, Ex)>(),
        measured,
        bytes,
    })
}

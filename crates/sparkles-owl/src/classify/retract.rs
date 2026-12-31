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
//!
//! One fact can have as many consequences as its context has links, so the walk counts
//! each entry it reads ([`Work`]) and not each fact, and polls within the lists. One count
//! goes through the whole invalidation, of which the walk is a part.

use super::dl_rules::sort_polled_keys;
use super::index::{BOTTOM, CompScratch, Ex, Index, NO_ROLE, Node, Role, Roles, TOP};
use super::{Error, Limits, Marks, POLL_INVALIDATE, Scratch, poll, saturate};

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
pub(super) fn supported(ix: &Index, work: &mut Work<'_>) -> Result<bool, Error> {
    Ok(saturate::plain(ix)
        && ix.horn.is_none()
        && ix.dl.is_none()
        && ix.top_chain.is_none()
        && ix.universal.is_empty()
        && ix.keys.is_empty()
        && !has_data(ix, work)?)
}

/// Whether an axiom of the index names a data range. Data restrictions that the datatype
/// checker does not take stay on the lattice of the OWL 2 EL rules, which derive them
/// from each other by their ranges, and the walk has no rule for that.
fn has_data(ix: &Index, work: &mut Work<'_>) -> Result<bool, Error> {
    if ix.dt.is_some() || !ix.vals.is_empty() || !ix.neg_data.is_empty() {
        return Ok(true);
    }
    #[cfg(test)]
    let _at = probe::enter(probe::At::Ranges);
    // an entry for each role, object roles included
    for range in &ix.roles.data_range {
        work.tick(1)?;
        if range.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The entries that the invalidation has read since it last polled the run's deadline
/// and cancellation.
pub(super) struct Work<'l> {
    limits: &'l Limits,
    since: usize,
}

impl<'l> Work<'l> {
    pub(super) fn new(limits: &'l Limits) -> Work<'l> {
        Work { limits, since: 0 }
    }

    /// Counts `units` more entries, and polls once enough are read. The entries past the
    /// threshold count towards the next poll. A caller counts an entry as it reads it.
    /// Only a context's short list of subsumers and the rows of a role composition are
    /// counted as a whole.
    #[inline]
    pub(super) fn tick(&mut self, units: usize) -> Result<(), Error> {
        self.since = self.since.saturating_add(units);
        if self.since >= POLL_INVALIDATE {
            self.since %= POLL_INVALIDATE;
            poll(self.limits)?;
        }
        Ok(())
    }
}

/// Iterates a selection of context ids in the original table order. Empty words
/// also count toward the polling interval, even on a very sparse edit.
pub(super) struct Rows<I> {
    words: std::iter::Enumerate<I>,
    base: usize,
    bits: u64,
}

impl<I: Iterator<Item = u64>> Rows<I> {
    pub(super) fn new(words: I) -> Self {
        Self {
            words: words.enumerate(),
            base: 0,
            bits: 0,
        }
    }

    pub(super) fn next(&mut self, work: &mut Work<'_>) -> Result<Option<usize>, Error> {
        while self.bits == 0 {
            let Some((i, bits)) = self.words.next() else {
                return Ok(None);
            };
            work.tick(1)?;
            self.base = i * 64;
            self.bits = bits;
        }
        work.tick(1)?;
        let row = self.base + self.bits.trailing_zeros() as usize;
        self.bits &= self.bits - 1;
        Ok(Some(row))
    }
}

/// The roles that chains compose `(r1, r2)` into. What `comp` grows by is admitted on
/// the budget first and counts among its lists.
pub(super) fn compose<'a>(
    roles: &'a Roles,
    r1: Role,
    r2: Role,
    comp: &'a mut CompScratch,
    budget: &mut Scratch<'_>,
    work: &mut Work<'_>,
) -> Result<&'a [Role], Error> {
    #[cfg(test)]
    let _at = probe::enter(probe::At::Compose);
    roles.comp_with_fallible(
        r1,
        r2,
        comp,
        |bytes, grow| {
            if grow {
                budget.grow_list(bytes)
            } else {
                budget.release_list(bytes);
                Ok(())
            }
        },
        |units| work.tick(units),
    )
}

/// Whether the told subsumers `told` hold `x`.
pub(super) fn tells(told: &[Ex], x: Ex, work: &mut Work<'_>) -> Result<bool, Error> {
    #[cfg(test)]
    let _at = probe::enter(probe::At::Told);
    for &t in told {
        work.tick(1)?;
        if t == x {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Sorts the removed inclusions and drops the repeated ones.
pub(super) fn sort_removed(removed: &mut Vec<(Ex, Ex)>, work: &mut Work<'_>) -> Result<(), Error> {
    #[cfg(test)]
    let _at = probe::enter(probe::At::Removed);
    sort_polled_keys(removed, &mut |n| work.tick(n))?;
    let mut end = 0;
    for i in 0..removed.len() {
        work.tick(1)?;
        if end == 0 || removed[end - 1] != removed[i] {
            removed[end] = removed[i];
            end += 1;
        }
    }
    removed.truncate(end);
    Ok(())
}

/// Whether a context's subsumers hold one of `few`, the expressions that `marks` has.
pub(super) fn meets(
    subs: &saturate::Subs,
    few: &[Ex],
    marks: &Marks,
    work: &mut Work<'_>,
) -> Result<bool, Error> {
    subs.meets_poll(few, |e| marks.has(e), &mut |n| work.tick(n))
}

/// The place in `back` of the links by `role`.
fn bucket(
    back: &[(Role, saturate::Small<Ex>)],
    role: Role,
    work: &mut Work<'_>,
) -> Result<Option<usize>, Error> {
    #[cfg(test)]
    let _at = probe::enter(probe::At::Buckets);
    for (at, (r, _)) in back.iter().enumerate() {
        work.tick(1)?;
        if *r == role {
            return Ok(Some(at));
        }
    }
    Ok(None)
}

/// The sources of the links into `st` that keep their state.
pub(super) fn kept_sources(
    st: &saturate::State,
    gone: &Marks,
    work: &mut Work<'_>,
) -> Result<usize, Error> {
    #[cfg(test)]
    let _at = probe::enter(probe::At::Sources);
    let mut n = 0;
    for (_, srcs) in &st.back {
        work.tick(1)?;
        for s in srcs.scan() {
            work.tick(1)?;
            n += usize::from(s.is_some_and(|s| !gone.has(s)));
        }
    }
    Ok(n)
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
        work: &mut Work<'_>,
    ) -> Result<bool, Error> {
        if self.spans[me as usize].1 == 0 {
            #[cfg(test)]
            let _at = probe::enter(probe::At::Closure);
            let from = self.held.len();
            for e in [me, TOP] {
                if self.seen.insert(e) {
                    budget.push(&mut self.todo, e)?;
                    budget.push(&mut self.held, e)?;
                }
            }
            while let Some(d) = self.todo.pop() {
                work.tick(1)?;
                let head = ix.head(d);
                // At this point held[from..at] is exactly the set in seen. For a
                // common operand the index can have thousands of partners while the
                // context has only a handful. Probe the sorted rules for those partners
                // instead. Either direction reads the same snapshot, and a partner
                // derived later will visit the rule from its other end.
                let at = self.held.len();
                let rules = ix.conj_of(head);
                if rules.len() > (at - from).saturating_mul(32) {
                    // Charge the bounded search and the first nonmatching entry.
                    let probes = rules.len().ilog2() as usize + 3;
                    for i in from..at {
                        let p = self.held[i];
                        work.tick(probes)?;
                        let first = rules.partition_point(|&(other, _)| other < p);
                        for &(_, k) in rules[first..].iter().take_while(|&&(other, _)| other == p) {
                            work.tick(1)?;
                            budget.push(&mut self.held, k)?;
                        }
                    }
                } else {
                    for &(p, k) in rules {
                        work.tick(1)?;
                        if self.seen.has(p) {
                            budget.push(&mut self.held, k)?;
                        }
                    }
                }
                for &t in ix.told_of(head) {
                    work.tick(1)?;
                    budget.push(&mut self.held, t)?;
                }
                if let Node::Conj(a, b) = nodes[d as usize] {
                    for t in [a, b] {
                        work.tick(1)?;
                        budget.push(&mut self.held, t)?;
                    }
                }
                #[cfg(test)]
                let _at = probe::enter(probe::At::Candidates);
                let mut end = at;
                for i in at..self.held.len() {
                    work.tick(1)?;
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
                work.tick(1)?;
                self.seen.remove(e);
            }
            {
                #[cfg(test)]
                let _at = probe::enter(probe::At::Sorted);
                sort_polled_keys(&mut self.held[from..], &mut |n| work.tick(n))?;
            }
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
#[allow(clippy::too_many_arguments)]
pub(super) fn retract(
    ctx: &mut saturate::Contexts,
    nodes: &[Node],
    conj: &dyn Fn(Ex, Ex) -> Option<Ex>,
    ix: &Index,
    mut queue: Vec<Lost>,
    touched: &mut Marks,
    mut direct_targets: Option<&mut Marks>,
    budget: &mut Scratch<'_>,
    work: &mut Work<'_>,
) -> Result<Retracted, Error> {
    #[cfg(test)]
    let _at = probe::enter(probe::At::Walk);
    let roles = &ix.roles;
    let mut comp = CompScratch::default();
    // the intersections among the subsumers of the context last read, since the facts of
    // one context mostly follow each other
    let mut conjs: Vec<(Ex, Ex, Ex)> = Vec::new();
    let mut conjs_of = Ex::MAX;
    // a table's capacity can fall as entries leave it, so a state is measured first
    budget.grow(Marks::bytes_for(ctx.len()))?;
    let mut measured = Marks::new(ctx.len());
    let mut bytes = 0usize;
    let mut rooted = Rooted::new(ctx.len(), nodes.len(), budget)?;
    while let Some(Lost { ctx: me, role, to }) = queue.pop() {
        work.tick(1)?;
        if role == CLEARED {
            let Some(c) = ctx.get_mut(me as usize).and_then(|c| c.get_mut()) else {
                continue;
            };
            let st = c.st.get_mut();
            for &(s, x) in &st.props {
                work.tick(1)?;
                if !indexed(x, nodes, ix) {
                    for (r, srcs) in &st.back {
                        work.tick(1)?;
                        if roles.sub(*r, s) {
                            for e in srcs.scan() {
                                work.tick(1)?;
                                if let Some(e) = e {
                                    budget.push(&mut queue, Lost::sub(e, x))?;
                                }
                            }
                        }
                    }
                }
            }
            for &k in &st.subs {
                work.tick(1)?;
                // The caller must drop even links whose restriction survives
                // the walk, since the source will register them again.
                if let Some(targets) = &mut direct_targets
                    && let Node::Exist(_, f) = nodes[k as usize]
                {
                    targets.insert(f);
                }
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
            let Some(at) = bucket(&st.back, role, work)? else {
                continue;
            };
            if !st.back[at].1.contains(&me) {
                continue;
            }
            if measured.insert(to) {
                bytes += st.bytes_poll(&mut |n| work.tick(n))?;
            }
            // The restriction may have left the source before CLEARED ran.
            if let Some(targets) = &mut direct_targets {
                targets.insert(to);
            }
            st.back[at].1.forget(me);
            if touched.insert(me) {
                budget.push(&mut queue, Lost::cleared(me))?;
            }
            for &(s, x) in &st.props {
                work.tick(1)?;
                if roles.sub(role, s) {
                    budget.push(&mut queue, Lost::sub(me, x))?;
                }
            }
            if st.bottom {
                budget.push(&mut queue, Lost::sub(me, BOTTOM))?;
            }
            // the link as the first of a chain's two
            for &(r2, f) in &st.fwd.list {
                work.tick(1)?;
                for &t in compose(roles, role, r2, &mut comp, budget, work)? {
                    work.tick(1)?;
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
                        work.tick(1)?;
                        for &t in compose(roles, *r1, role, &mut comp, budget, work)? {
                            for e in srcs.scan() {
                                work.tick(1)?;
                                let Some(e) = e else { continue };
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
        if !st.bottom && rooted.derives(me, to, nodes, ix, budget, work)? {
            continue;
        }
        if measured.insert(me) {
            bytes += st.bytes_poll(&mut |n| work.tick(n))?;
        }
        st.subs.remove(to);
        if touched.insert(me) {
            budget.push(&mut queue, Lost::cleared(me))?;
        }
        if to == BOTTOM {
            st.bottom = false;
            for (_, srcs) in &st.back {
                work.tick(1)?;
                for e in srcs.scan() {
                    work.tick(1)?;
                    if let Some(e) = e {
                        budget.push(&mut queue, Lost::sub(e, BOTTOM))?;
                    }
                }
            }
            continue;
        }
        if st.bottom {
            budget.push(&mut queue, Lost::sub(me, BOTTOM))?;
        }
        // the restrictions its links' sources hold for it
        for &(s, x) in &st.props {
            work.tick(1)?;
            if matches!(nodes[x as usize], Node::Exist(_, f) if f == to) {
                for (r, srcs) in &st.back {
                    work.tick(1)?;
                    if roles.sub(*r, s) {
                        for e in srcs.scan() {
                            work.tick(1)?;
                            if let Some(e) = e {
                                budget.push(&mut queue, Lost::sub(e, x))?;
                            }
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
                    work.tick(1)?;
                    budget.push(&mut queue, Lost::link(me, l, me))?;
                    if let Some(c) = roles.range.get(l as usize).copied().flatten() {
                        budget.push(&mut queue, Lost::sub(me, c))?;
                    }
                }
                for &x in &st.subs {
                    work.tick(1)?;
                    if matches!(nodes[x as usize], Node::SelfLoop(_)) {
                        budget.push(&mut queue, Lost::sub(me, x))?;
                    }
                }
            }
            _ => {}
        }
        for &t in ix.told_of(ix.head(to)) {
            work.tick(1)?;
            if st.subs.contains(&t) {
                budget.push(&mut queue, Lost::sub(me, t))?;
            }
        }
        if conjs_of != me {
            conjs_of = me;
            conjs.clear();
            for &k in &st.subs {
                work.tick(1)?;
                if let Node::Conj(a, b) = nodes[k as usize] {
                    budget.push(&mut conjs, (a, b, k))?;
                }
            }
        }
        for &(a, b, k) in &conjs {
            work.tick(1)?;
            if a == to || b == to {
                budget.push(&mut queue, Lost::sub(me, k))?;
            }
        }
    }
    Ok(Retracted {
        lists: rooted.bytes()
            + queue.capacity() * size_of::<Lost>()
            + conjs.capacity() * size_of::<(Ex, Ex, Ex)>()
            + comp.bytes(),
        measured,
        bytes,
    })
}

/// Where in the invalidation the thread is, so that a test can stop a run or refuse its
/// memory at one place. A place that names a scan covers its entries alone, so that a poll
/// seen there comes from the scan and not from a loop around it.
#[cfg(test)]
pub(super) mod probe {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(in crate::classify) enum At {
        Idle,
        /// the search of the roles for a data range
        Ranges,
        /// the search of a left side's told subsumers for a removed one
        Told,
        /// the sort of the removed inclusions
        Removed,
        /// the read of all of a context's subsumers in a hash set for a changed left side,
        /// which the short lists and the probes for a few left sides are not part of
        Subsumers,
        /// the walk, outside the places below
        Walk,
        /// the derivation of a context's subsumers from its root, by the lists of the index
        Closure,
        /// what one subsumer gives there, of which the new ones are kept
        Candidates,
        /// the sort of what the root gives
        Sorted,
        /// the search of a context's links for those by one role
        Buckets,
        Compose,
        /// the pass that clears the contexts
        Reseed,
        /// the count of the sources that keep a link into a cleared context
        Sources,
    }

    thread_local! {
        static AT: Cell<At> = const { Cell::new(At::Idle) };
        static REFUSE: Cell<Option<At>> = const { Cell::new(None) };
    }

    /// Restores the place it was made at.
    pub(in crate::classify) struct Guard(At);

    impl Drop for Guard {
        fn drop(&mut self) {
            AT.set(self.0);
        }
    }

    pub(in crate::classify) fn enter(at: At) -> Guard {
        Guard(AT.replace(at))
    }

    pub(in crate::classify) fn at() -> At {
        AT.get()
    }

    /// Makes the next admission at `at` fail.
    pub(in crate::classify) fn refuse(at: At) {
        REFUSE.set(Some(at));
    }

    /// Whether no refusal waits.
    pub(in crate::classify) fn refused() -> bool {
        REFUSE.get().is_none()
    }

    pub(in crate::classify) fn refuses() -> bool {
        let now = REFUSE.get() == Some(AT.get());
        if now {
            REFUSE.set(None);
        }
        now
    }
}

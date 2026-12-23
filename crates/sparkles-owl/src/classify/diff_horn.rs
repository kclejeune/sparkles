//! Semi-naive continuation of a disposable, eager Horn lower bound.
//! The caller has already compared the unkeyed tables. Require every
//! old compiled rule to survive, including the negative existential
//! markers. A changed normal form is a reason to start cold.
use super::diff_el::{DiffBudget, diff_sorted_subset};
use super::horn::HornIx;
use super::index::Role;
use super::saturate::{Concl, Contexts, Dynamic};
use super::*;

#[cfg(test)]
thread_local! {
    pub(super) static DENY_BITMAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static REPLAY_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) struct HornSeedOutcome {
    pub seeds: Vec<Ex>,
    pub seed_count: usize,
    pub extra_bytes: usize,
}

#[derive(Clone, Copy)]
enum Rule {
    Told(Ex),
    And(Ex, Ex),
    Exists(Role, Ex),
    Positive(Role, Ex),
    Holder,
    All(Role, Ex),
    Back(Role, Ex),
    Disjoint(u32),
}

pub(super) fn supported(ix: &Index) -> bool {
    ix.vals.is_empty()
        && ix.keys.is_empty()
        && ix.universal.is_empty()
        && !ix.roles.any_functional
        && ix.tops == [None, None]
        && ix.dt.is_none()
        && ix.dl.is_none()
        && ix.neg_data.is_empty()
        && ix.top_chain.is_none()
        && ix.horn.as_ref().is_some_and(|h| h.defer.is_none())
}

fn rules(
    old: &Index,
    ix: &Index,
    renumbered: bool,
    budget: &mut DiffBudget<'_>,
    tick: &mut impl FnMut(usize) -> Result<(), Error>,
) -> Result<Option<Vec<(Ex, Rule)>>, Error> {
    let (a, b) = (old.horn.as_ref().unwrap(), ix.horn.as_ref().unwrap());
    if old.nominals != ix.nominals || old.anonymous != ix.anonymous {
        return Ok(None);
    }
    if a.share_successors != b.share_successors
        || a.recursive_existentials != b.recursive_existentials
    {
        return Ok(None);
    }
    let mut edits = Vec::new();
    for e in 0..old.head_len() as Ex {
        tick(1)?;
        let (x, y) = (old.head(e), ix.head(e));
        let flags = |h: &HornIx, d: Ex| h.flags.get(d as usize).copied().unwrap_or(0);
        let (f, g) = (flags(a, e), flags(b, e));
        if x.node != y.node
            || x.succ != y.succ
            || a.body_exist(e) != b.body_exist(e)
            || (f != g && f & !HornIx::ABSORBED != g)
        {
            return Ok(None);
        }
        let mut add = |r| budget.push_vec(&mut edits, (e, r));
        if let Node::Exist(r, _) = x.node
            && x.pos != y.pos
        {
            if x.pos {
                return Ok(None);
            }
            add(Rule::Positive(r, y.succ))?;
        }
        if let Node::Forall(r, d) = x.node
            && f & (HornIx::UNFOLDED | HornIx::GLOBAL) == 0
            && a.is(d, HornIx::ABSORBED)
            && !b.is(d, HornIx::ABSORBED)
        {
            add(Rule::All(r, d))?;
        }
        macro_rules! diff {
            ($left:expr,$right:expr,$make:expr) => {
                if !diff_sorted_subset($left, $right, |item| add(($make)(item)), tick)? {
                    return Ok(None);
                }
            };
        }
        diff!(old.told_of(x), ix.told_of(y), Rule::Told);
        diff!(old.conj_of(x), ix.conj_of(y), |(p, q)| Rule::And(p, q));
        diff!(old.exist_of(x), ix.exist_of(y), |(r, d)| Rule::Exists(r, d));
        diff!(
            if renumbered {
                &[][..]
            } else {
                old.disjoint_of(x)
            },
            ix.disjoint_of(y),
            Rule::Disjoint
        );
        let start = edits.len();
        let (l, r) = (&a.blocks, &b.blocks);
        if !diff_sorted_subset(
            l.r4_of(e),
            r.r4_of(e),
            |(s, d)| budget.push_vec(&mut edits, (e, Rule::Back(s, d))),
            tick,
        )? {
            return Ok(None);
        }
        let mut holder = start != edits.len();
        if !diff_sorted_subset(
            l.r3_of(e),
            r.r3_of(e),
            |_| {
                holder = true;
                Ok(())
            },
            tick,
        )? {
            return Ok(None);
        }
        // Absorbed suffixes are not necessarily sorted. Their only
        // active consumers are already represented by the R4 list.
        if l.all_of(e) != r.all_of(e) {
            for p in l.all_of(e) {
                tick(r.all_of(e).len())?;
                if !r.all_of(e).contains(p) {
                    return Ok(None);
                }
            }
        }
        if holder {
            budget.push_vec(&mut edits, (e, Rule::Holder))?;
        }
    }
    Ok(Some(edits))
}

fn append<T>(budget: &mut DiffBudget<'_>, v: &mut Vec<T>, item: T) -> Result<(), Error> {
    if v.len() == v.capacity() {
        budget.add_scratch(retained_norm::vec_growth(
            v.len(),
            v.capacity(),
            1,
            size_of::<T>(),
        ))?;
    }
    v.push(item);
    Ok(())
}

fn intersects(
    subs: &saturate::Subs,
    edits: &[(Ex, Rule)],
    watched: &Marks,
    limits: &Limits,
) -> Result<bool, Error> {
    if edits.len() <= subs.len() {
        for (i, (e, _)) in edits.iter().enumerate() {
            if i % 64 == 63 {
                poll(limits)?;
            }
            if subs.contains(e) {
                return Ok(true);
            }
        }
    } else {
        for (i, &e) in subs.iter().enumerate() {
            if i % 64 == 63 {
                poll(limits)?;
            }
            if watched.has(e) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// This state belongs exclusively to the attempt. A refused mutation
/// discards the entire attempt, never publishing a partial generation.
pub(super) fn seed(
    old: &Index,
    ix: &Index,
    ctx: &Contexts,
    dynamic: &Dynamic,
    renumbered: bool,
    limits: &Limits,
    budget: &mut DiffBudget<'_>,
) -> Result<Option<HornSeedOutcome>, Error> {
    let mut work = 0usize;
    let mut tick = |n: usize| {
        work = work.saturating_add(n);
        if work >= 64 {
            poll(limits)?;
            work = 0;
        }
        Ok(())
    };
    let Some(edits) = rules(old, ix, renumbered, budget, &mut tick)? else {
        return Ok(None);
    };
    let n = old.head_len();
    budget.add_scratch(n.div_ceil(64) * 8)?;
    let mut watched = Marks::new(n);
    for &(e, _) in &edits {
        tick(1)?;
        watched.insert(e);
    }
    let get = |e: Ex| {
        if e < dynamic.base() {
            ctx[e as usize].get().map(Box::as_ref)
        } else {
            dynamic.get_ctx(e)
        }
    };
    // Classify each block after rebasing, so the bitmap uses exactly
    // the new static and dynamic IDs. A shared row must be rebound even
    // without a trigger. Renumbering also needs every live disjoint map.
    // Probe large sets directly on a sparse edit instead of walking their
    // labels. The ordered replay below touches only selected contexts.
    let total = ctx
        .len()
        .checked_add(dynamic.len())
        .filter(|&n| n <= Ex::MAX as usize)
        .ok_or(Error::Memory {
            limit: Ex::MAX as usize,
            used: usize::MAX,
        })?;
    let mut blocks_to_visit = Vec::new();
    let words = total.div_ceil(64);
    let reserve_bitmap = |budget: &mut DiffBudget<'_>, bitmap: &mut Vec<u64>| {
        #[cfg(test)]
        if DENY_BITMAP.replace(false) {
            let tight = Limits {
                max_memory: Some(0),
                ..Limits::default()
            };
            return DiffBudget::new(&tight, 0, 0).reserve_vec(bitmap, words);
        }
        budget.reserve_vec(bitmap, words)
    };
    if !renumbered && total >= MIN_CLASSES && reserve_bitmap(budget, &mut blocks_to_visit).is_ok() {
        blocks_to_visit.resize(words, 0u64);
        fill_rows(
            &mut blocks_to_visit,
            limits,
            MIN_CLASSES / 64,
            |block, word| {
                poll(limits)?;
                let start = block * 64;
                for i in start..total.min(start.saturating_add(64)) {
                    let Some(c) = get(i as Ex) else { continue };
                    let st = c.st.lock();
                    let required = st.props.is_shared()
                        || (st.init
                            && !st.bottom
                            && (st.extra.as_ref().is_some_and(|x| {
                                !x.noms.is_empty() || !x.members.list.is_empty()
                            }) || intersects(&st.subs, &edits, &watched, limits)?));
                    if required {
                        *word |= 1u64 << (i - start);
                    }
                }
                Ok(())
            },
        )?;
    }
    let mut pending = Vec::new();
    let mut seeds = Vec::new();
    let blocks = &ix.horn.as_ref().unwrap().blocks;
    for block in 0..words {
        if block.is_multiple_of(64) {
            poll(limits)?;
        }
        let mut word = blocks_to_visit.get(block).copied().unwrap_or(u64::MAX);
        while word != 0 {
            let i = block * 64 + word.trailing_zeros() as usize;
            word &= word - 1;
            if i >= total {
                break;
            }
            tick(1)?;
            #[cfg(test)]
            REPLAY_ROWS.with(|v| v.set(v.get().saturating_add(1)));
            let me = i as Ex;
            let Some(c) = get(me) else { continue };
            let mut st = c.st.lock();
            if !st.init || st.bottom {
                // A closed row no longer propagates. Do not retain an Arc
                // whose storage is billed to the retiring dictionary.
                if st.props.is_shared() {
                    st.props = Default::default();
                }
                continue;
            }
            if st
                .extra
                .as_ref()
                .is_some_and(|x| !x.noms.is_empty() || !x.members.list.is_empty())
            {
                return Ok(None);
            }
            let st = &mut *st;
            let mut dirty = false;
            if renumbered {
                st.disj.clear();
            }
            let mut rebind = st.props.is_shared();
            for &e in &st.subs {
                tick(1)?;
                if rebind
                    && let Some(list) = old.shared_exist(e)
                    && st.props.reads(list)
                {
                    let Some(replacement) = ix.shared_exist(e) else {
                        return Ok(None);
                    };
                    st.props = Default::default();
                    st.props.share(replacement);
                    rebind = false;
                }
                if !watched.has(e) {
                    continue;
                }
                let at = edits.partition_point(|x| x.0 < e);
                for &(_, rule) in edits[at..].iter().take_while(|x| x.0 == e) {
                    tick(1)?;
                    match rule {
                        Rule::Told(x) => {
                            if !st.subs.contains(&x) {
                                budget.push_vec(&mut pending, (me, Concl::Sub(x)))?;
                            }
                        }
                        Rule::And(p, x) => {
                            if st.subs.contains(&p) && !st.subs.contains(&x) {
                                budget.push_vec(&mut pending, (me, Concl::Sub(x)))?;
                            }
                        }
                        Rule::Positive(r, x) => {
                            budget.push_vec(&mut pending, (me, Concl::Succ(r, x)))?
                        }
                        Rule::Disjoint(id) => {
                            if let Some(&d) = st.disj.get(&id) {
                                if d != e {
                                    budget
                                        .push_vec(&mut pending, (me, Concl::Sub(index::BOTTOM)))?;
                                }
                            } else {
                                if st.disj.len() == st.disj.capacity() {
                                    budget.add_scratch(
                                        dl_clause::hash_table_grow_bound(
                                            st.disj.len(),
                                            st.disj.capacity(),
                                            1,
                                            size_of::<(u32, Ex)>(),
                                        )
                                        .unwrap_or(usize::MAX),
                                    )?;
                                }
                                st.disj.insert(id, e);
                            }
                        }
                        Rule::Exists(r, x) | Rule::Back(r, x) => {
                            if matches!(rule, Rule::Exists(..)) {
                                if st.props.is_shared() {
                                    if !ix.shared_exist(e).is_some_and(|list| st.props.reads(list))
                                    {
                                        return Ok(None);
                                    }
                                } else {
                                    if st.props.capacity() == st.props.len() {
                                        budget.add_scratch(retained_norm::vec_growth(
                                            st.props.len(),
                                            st.props.capacity(),
                                            1,
                                            size_of::<(Role, Ex)>(),
                                        ))?;
                                    }
                                    st.props.push((r, x));
                                }
                            }
                            for (q, sources) in &st.back {
                                tick(1)?;
                                if ix.roles.sub(*q, r) {
                                    for &src in &sources.list {
                                        tick(1)?;
                                        budget.push_vec(&mut pending, (src, Concl::Sub(x)))?;
                                    }
                                }
                            }
                        }
                        Rule::Holder | Rule::All(..) => {
                            if st.extra.is_none() {
                                budget.add_scratch(size_of::<saturate::Extra>())?;
                            }
                            let h = &mut st.extra.get_or_insert_with(Box::default).horn;
                            let roles = if let Rule::All(ref r, x) = rule {
                                append(budget, &mut h.alls, (*r, x))?;
                                std::slice::from_ref(r)
                            } else {
                                if !h.holders.contains(&e) {
                                    append(budget, &mut h.holders, e)?;
                                }
                                blocks.r3_roles_by_id(blocks.id_of(e))
                            };
                            for &r in roles {
                                tick(1)?;
                                if !h.all_roles.contains(&r) {
                                    append(budget, &mut h.all_roles, r)?;
                                }
                            }
                            if !h.succ.list.is_empty() {
                                h.forget_dominance();
                                h.dirty = true;
                                dirty = true;
                            }
                        }
                    }
                }
            }
            if rebind {
                return Ok(None);
            }
            if dirty {
                budget.push_vec(&mut seeds, me)?;
            }
        }
    }
    budget.free_scratch(vec_bytes(&blocks_to_visit));
    drop(blocks_to_visit);
    let mut todo_cap_delta: usize = 0;
    for &(target, conclusion) in &pending {
        tick(1)?;
        let Some(c) = get(target) else {
            return Ok(None);
        };
        let mut todo = c.todo.lock();
        if todo.is_empty() {
            budget.push_vec(&mut seeds, target)?;
        }
        let before = todo.capacity();
        append(budget, &mut todo, conclusion)?;
        todo_cap_delta = todo_cap_delta.saturating_add(
            todo.capacity()
                .saturating_sub(before)
                .saturating_mul(size_of::<Concl>()),
        );
    }
    let pending_bytes = pending.len().saturating_mul(size_of::<Concl>());
    let queue_bytes = seeds
        .len()
        .next_power_of_two()
        .saturating_mul(size_of::<Ex>());
    let todo_spare_bytes = todo_cap_delta.saturating_sub(pending_bytes);
    budget.check_peak(todo_cap_delta.saturating_add(queue_bytes))?;

    Ok(Some(HornSeedOutcome {
        seeds,
        seed_count: pending.len(),
        extra_bytes: todo_spare_bytes.saturating_add(queue_bytes),
    }))
}

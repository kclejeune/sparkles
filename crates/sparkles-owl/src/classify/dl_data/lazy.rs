//! The datatype schemas enabled by the processed premises at one subject.
use super::*;
use crate::classify::dl_clause::{RTerm, XLit, set_insert_bound, set_insert_delta};
use crate::classify::dl_rules::{Found, dl, sel_partners_x};
use crate::classify::index::Index;
use crate::classify::saturate::{Guard, Sink, State};
use rustc_hash::FxHashSet;

/// Store the most recent small checker answer. Eviction only repeats a check.
/// Occurrence sides never enter this shared table.
pub(super) const MEMO_WORDS: usize = 256;

/// A lazy component uses expression ids in the object calculus and property-local
/// atoms in the checker. The range ids refer to the immutable snapshot in the theory.
pub(in crate::classify) struct LazyJob {
    pub(super) roles: Vec<Role>,
    pub(super) disjoint: Vec<(usize, usize)>,
    pub(super) heads: Vec<Atom>,
    pub(super) body: Vec<Atom>,
    pub(in crate::classify) premises: Vec<Ex>,
    pub(in crate::classify) conclusions: Vec<Ex>,
    pub(super) memo: parking_lot::RwLock<Vec<u32>>,
    pub(super) scalar: Option<Scalar>,
}

#[derive(Clone, Copy)]
pub(super) struct Scalar {
    pub(super) maximum: Option<Ex>,
    pub(super) string_only: bool,
}

/// Jobs and atom-to-job postings belong to one normalized data attempt.
pub(in crate::classify) struct Theory {
    pub(super) jobs: Vec<LazyJob>,
    pub(super) posting: Vec<(u32, u32)>,
    pub(super) ranges: Ranges,
    pub(super) bytes: usize,
}

impl Theory {
    #[cfg(test)]
    pub(in crate::classify) fn test_points(
        nodes: &[Node],
        points: [Ex; 2],
        maximum: Option<Ex>,
    ) -> Arc<Self> {
        use crate::classify::dtcheck::{range::Nf, value::DVal};
        let mut ranges = Ranges::new();
        let mut heads = ["p", "q"]
            .into_iter()
            .map(|v| Atom::AtLeast(0, 1, ranges.intern(Nf::point(&DVal::Str(v.into())))))
            .collect::<Vec<_>>();
        let mut premises = points.to_vec();
        if let Some(m) = maximum {
            heads.push(SCALAR_MAX);
            premises.push(m);
        }
        let mut posting = vec![(NO_KEY, NO_KEY); nodes.len()];
        for (i, &e) in premises.iter().enumerate() {
            posting[e as usize] = (0, i as u32);
        }
        Self::prefixes(nodes, &mut posting, || false);
        Arc::new(Self {
            jobs: vec![LazyJob {
                roles: vec![Role {
                    functional: maximum.is_none(),
                    ..Role::default()
                }],
                disjoint: vec![],
                heads,
                body: vec![],
                premises,
                conclusions: vec![],
                memo: Default::default(),
                scalar: Some(Scalar {
                    maximum,
                    string_only: false,
                }),
            }],
            posting,
            ranges,
            bytes: 0,
        })
    }

    pub(super) fn prefixes(
        nodes: &[Node],
        posting: &mut [(u32, u32)],
        mut stopped: impl FnMut() -> bool,
    ) -> bool {
        for (e, node) in nodes.iter().enumerate() {
            if stopped() {
                return false;
            }
            if let Node::Conj(a, b) = node {
                let owner = posting[*a as usize].0;
                if owner != NO_KEY && owner == posting[*b as usize].0 {
                    posting[e] = (owner, NO_KEY);
                }
            }
        }
        true
    }

    pub(in crate::classify) fn jobs(&self) -> &[LazyJob] {
        &self.jobs
    }

    pub(in crate::classify) fn premises(&self) -> impl Iterator<Item = Ex> + '_ {
        self.posting
            .iter()
            .enumerate()
            .filter(|(_, (job, _))| *job != NO_KEY)
            .map(|(e, _)| e as Ex)
    }

    pub(in crate::classify) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Collect from the same processed postings that Hyper joins. No signature or
    /// answer is shared between object terms, except for the pure theory lookup.
    fn signature<S: Sink>(
        &self,
        ix: &Index,
        st: &State,
        u: Option<u32>,
        job: u32,
        pivot: u32,
        scratch: &mut Guard<'_, S>,
    ) -> Option<Vec<u32>> {
        let mut held = FxHashSet::default();
        let mut reads = 0usize;
        let mut visit = |e: Option<Ex>, scratch: &mut Guard<'_, S>| {
            if reads.is_multiple_of(POLL) {
                scratch.worked(1);
                if !scratch.go_on() {
                    return false;
                }
            }
            reads += 1;
            let Some(e) = e else { return true };
            let Some(&(owner, _)) = self.posting.get(e as usize) else {
                return true;
            };
            if owner != job {
                return true;
            }
            let Some(n) = set_insert_bound(&held, &e) else {
                scratch.speculative_overflow();
                return false;
            };
            if !scratch.admit_add(n) {
                return false;
            }
            let delta = set_insert_delta(&mut held, e).unwrap_or(0);
            scratch.release_to(scratch.bytes() - (n - delta));
            true
        };
        if !visit(Some(pivot), scratch) {
            return None;
        }
        if let Some(u) = u {
            // The term index covers every maximal data atom at u, including
            // atoms introduced by rewriting a successor to that constant.
            if let Some(x) = dl(st)
                && let Some(ids) = x.store.terms.as_ref().and_then(|t| t.any.get(&RTerm::C(u)))
            {
                for &id in ids {
                    if !visit(None, scratch) {
                        return None;
                    }
                    if x.store.is_dead(id as usize) {
                        continue;
                    }
                    for &l in x.store.maxima(id) {
                        let e = match scratch
                            .dl()
                            .lits
                            .view(l, |r| ix.dl.as_ref().unwrap().inv(ix, r))
                        {
                            XLit::Atom(e, RTerm::C(v)) if v == u => Some(e),
                            _ => None,
                        };
                        if !visit(e, scratch) {
                            return None;
                        }
                    }
                }
            }
        } else {
            for &e in &st.subs {
                if !visit(Some(e), scratch) {
                    return None;
                }
            }
            if let Some(x) = dl(st) {
                for (&e, ids) in &x.store.by_x {
                    for &id in ids {
                        let c = &x.store.clauses[id as usize];
                        if !x.store.is_dead(id as usize) && (sel_partners_x() || !c.sel) {
                            if !visit(Some(e), scratch) {
                                return None;
                            }
                            break;
                        }
                        if !visit(None, scratch) {
                            return None;
                        }
                    }
                }
            }
        }
        if !scratch.admit_add(held.len() * size_of::<u32>()) {
            return None;
        }
        let mut ids: Vec<_> = held.into_iter().collect();
        ids.sort_unstable();
        Some(ids)
    }

    /// Flatten only the expressions offered at this subject. Keep the expression
    /// that supplied each leaf so a checker answer can resolve on its actual pivot.
    fn offers<S: Sink>(
        &self,
        ix: &Index,
        held: &[Ex],
        scratch: &mut Guard<'_, S>,
    ) -> Option<Vec<(Ex, Ex)>> {
        let mut stack = Vec::new();
        let mut offers = Vec::new();
        for &source in held {
            if !push(&mut stack, source, scratch) {
                return None;
            }
            while let Some(e) = stack.pop() {
                scratch.worked(1);
                if !scratch.go_on() {
                    return None;
                }
                if self.posting[e as usize].1 != NO_KEY {
                    if !push(&mut offers, (e, source), scratch) {
                        return None;
                    }
                } else if let Node::Conj(a, b) = ix.head(e).node {
                    if !push(&mut stack, a, scratch) || !push(&mut stack, b, scratch) {
                        return None;
                    }
                } else {
                    unreachable!("registered conjunction");
                }
            }
        }
        offers.sort_unstable();
        offers.dedup();
        Some(offers)
    }

    /// The caller applies each row with the ordinary Hyper partner and side rules.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::classify) fn with_rows<S: Sink>(
        &self,
        ix: &Index,
        d: Ex,
        u: Option<u32>,
        st: &mut State,
        out: &mut Guard<'_, S>,
        found: &mut Found,
        mut apply: impl FnMut(&mut State, &mut Guard<'_, S>, &mut Found, &[Ex], &[Ex]) -> bool,
    ) -> bool {
        let Some(&(owner, _)) = self.posting.get(d as usize) else {
            return true;
        };
        let Some(job) = self.jobs.get(owner as usize) else {
            return true;
        };
        let mut scratch = Guard::new(out);
        let Some(held) = self.signature(ix, st, u, owner, d, &mut scratch) else {
            return false;
        };
        let Some(offers) = self.offers(ix, &held, &mut scratch) else {
            return false;
        };
        if !scratch.admit_add(offers.len() * size_of::<u32>()) {
            return false;
        }
        let mut ids: Vec<_> = offers
            .iter()
            .map(|&(e, _)| self.posting[e as usize].1)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let flat = held.len() == ids.len() && offers.iter().all(|&(e, h)| e == h);
        let pivot = flat.then(|| ids.binary_search(&self.posting[d as usize].1).unwrap());
        let mut emit = |s: &[Ex], q: &[Ex], scratch: &mut Guard<'_, Guard<'_, S>>| {
            if flat {
                return !s.contains(&d) || apply(st, scratch.sink(), found, s, q);
            }
            // Each assignment of available (possibly compound) premises to the
            // checker atoms is a flat Hyper clause. A repeated premise resolves
            // only once. The ordinary join retains its entire side.
            expand(s, &offers, d, scratch, |body, g| {
                apply(st, g, found, body, q)
            })
        };
        if job.scalar.is_none() {
            let memo = job.memo.read();
            if let [work, n, rest @ ..] = &memo[..]
                && *n as usize == ids.len()
                && rest.starts_with(&ids)
            {
                // Replay checker polls and row translation before the first join,
                // including for empty answers and activations near their work bound.
                for _ in 0..*work {
                    scratch.worked(1);
                    if !scratch.go_on() {
                        return false;
                    }
                }
                let mut rows = &rest[ids.len()..];
                while let [ns, nq, rest @ ..] = rows {
                    let (s, rest) = rest.split_at(*ns as usize);
                    let (q, next) = rest.split_at(*nq as usize);
                    rows = next;
                    if !emit(s, q, &mut scratch) {
                        return false;
                    }
                }
                return true;
            }
        }
        if !scratch.admit_add(ids.len() * size_of::<Atom>()) {
            return false;
        }
        let atoms: Vec<_> = ids.iter().map(|&i| job.heads[i as usize]).collect();
        let c = Component {
            roles: &job.roles,
            disjoint: &job.disjoint,
            heads: &atoms,
            body: &job.body,
        };
        let checker_work = Cell::new(0usize);
        let result = {
            let scratch = std::cell::RefCell::new(&mut scratch);
            let grow = |n| scratch.borrow_mut().admit_add(n);
            let l = Limits {
                cap: usize::MAX,
                bounds: Bounds::default(),
                stop: &|| {
                    let mut sink = scratch.borrow_mut();
                    checker_work.set(checker_work.get().saturating_add(1));
                    sink.worked(1);
                    !sink.go_on()
                },
                mem: &|n| {
                    if n >= 0 {
                        return grow(n as usize);
                    }
                    let mut sink = scratch.borrow_mut();
                    let kept = sink.bytes() - n.unsigned_abs();
                    sink.release_to(kept);
                    true
                },
                admit_ranges: &grow,
                keep: &grow,
            };
            if let Some(scalar) = job.scalar {
                let mut builder = ClauseBuilder {
                    l: &l,
                    work: 0,
                    clauses: Vec::new(),
                };
                let maximum = scalar
                    .maximum
                    .and_then(|m| ids.iter().position(|&i| job.premises[i as usize] == m));
                let pairs = scalar.maximum.is_none() || maximum.is_some();
                let result = (|| {
                    for (i, &a) in atoms.iter().enumerate() {
                        builder.step()?;
                        let Atom::AtLeast(0, 1, v) = a else { continue };
                        if a == SCALAR_EXISTS {
                            continue;
                        }
                        let live = |v| {
                            !scalar.string_only
                                || self.ranges.nf(v).scalar_point_is_string() == Some(true)
                        };
                        if !live(v) {
                            if pivot.is_none_or(|p| p == i) {
                                builder.emit(&[i as u32], &[])?;
                            }
                            continue;
                        }
                        if pivot.is_none_or(|p| p == i) && !job.body.is_empty() {
                            builder.emit(&[i as u32], &[0])?;
                        }
                        if pairs && (pivot.is_none() || maximum == pivot || Some(i) == pivot) {
                            for (j, &b) in atoms.iter().enumerate() {
                                builder.step()?;
                                let Atom::AtLeast(0, 1, w) = b else { continue };
                                if b == SCALAR_EXISTS
                                    || v == w
                                    || !live(w)
                                    || ((pivot.is_none() || maximum == pivot) && j <= i)
                                {
                                    continue;
                                }
                                if let Some(m) = maximum {
                                    builder.emit(&[i as u32, j as u32, m as u32], &[])?;
                                } else {
                                    builder.emit(&[i as u32, j as u32], &[])?;
                                }
                            }
                        }
                    }
                    Ok(())
                })();
                match result {
                    Ok(()) => Outcome::Clauses(builder.clauses),
                    Err(End::Stopped) => Outcome::Stopped,
                    Err(End::Declined(d)) => Outcome::Declined(d),
                }
            } else {
                local_clauses(&self.ranges, &c, &l)
            }
        };
        let mut rows = match result {
            Outcome::Stopped => return false,
            Outcome::Declined(_) => {
                found.over = true;
                return true;
            }
            Outcome::Clauses(rows) => rows,
        };
        let mut words = 2 + ids.len();
        for row in &mut rows {
            scratch.worked(1);
            if !scratch.go_on() {
                return false;
            }
            for s in &mut row.s {
                *s = job.premises[ids[*s as usize] as usize];
            }
            for q in &mut row.q {
                *q = job.conclusions[*q as usize];
            }
            words = words.saturating_add(2 + row.s.len() + row.q.len());
        }
        if job.scalar.is_none()
            && words <= MEMO_WORDS
            && let Ok(work) = u32::try_from(checker_work.get().saturating_add(rows.len()))
            && let Some(mut memo) = job.memo.try_write()
            && words <= memo.capacity()
        {
            memo.clear();
            memo.extend([work, ids.len() as u32]);
            memo.extend_from_slice(&ids);
            for row in &rows {
                memo.extend([row.s.len() as u32, row.q.len() as u32]);
                memo.extend_from_slice(&row.s);
                memo.extend_from_slice(&row.q);
            }
        }
        for row in &rows {
            if !emit(&row.s, &row.q, &mut scratch) {
                return false;
            }
        }
        true
    }
}

/// Copy just the ranges read by this inference into the checker's private table.
/// Its new intersections and complements have no meaning outside this call.
pub(super) fn local_clauses(source: &Ranges, c: &Component<'_>, limits: &Limits<'_>) -> Outcome {
    let admit = limits.admit_ranges;
    if !admit(Ranges::default_bytes()) || !admit(std::mem::size_of_val(c.roles)) {
        return Outcome::Stopped;
    }
    let mut ranges = Ranges::new();
    let mut copy = |id: Rid| {
        if (limits.stop)() {
            return None;
        }
        if id == Ranges::EMPTY || id == Ranges::FULL {
            return Some(id);
        }
        let nf = source.nf(id);
        if !admit(nf.bytes()) {
            return None;
        }
        ranges.intern_bounded(nf.clone(), admit).ok()
    };
    let mut roles = Vec::with_capacity(c.roles.len());
    for r in c.roles {
        if (limits.stop)()
            || !admit(std::mem::size_of_val(r.supers.as_slice()))
            || !admit(std::mem::size_of_val(r.ranges.as_slice()))
        {
            return Outcome::Stopped;
        }
        let mut role = Role {
            functional: r.functional,
            supers: r.supers.clone(),
            ranges: Vec::with_capacity(r.ranges.len()),
        };
        for &id in &r.ranges {
            let Some(id) = copy(id) else {
                return Outcome::Stopped;
            };
            role.ranges.push(id);
        }
        roles.push(role);
    }
    let mut atoms = |original: &[Atom]| {
        if !admit(std::mem::size_of_val(original)) {
            return None;
        }
        let mut atoms = Vec::with_capacity(original.len());
        for &a in original {
            atoms.push(match a {
                Atom::AtLeast(p, n, r) => Atom::AtLeast(p, n, copy(r)?),
                Atom::AtMost(p, n, r) => Atom::AtMost(p, n, copy(r)?),
            });
        }
        Some(atoms)
    };
    let Some(heads) = atoms(c.heads) else {
        return Outcome::Stopped;
    };
    let Some(body) = atoms(c.body) else {
        return Outcome::Stopped;
    };
    clauses(
        &mut ranges,
        &Component {
            roles: &roles,
            heads: &heads,
            body: &body,
            disjoint: c.disjoint,
        },
        limits,
    )
}

/// Account for both buffers of a growing scratch vector.
fn push<T, S: Sink>(v: &mut Vec<T>, value: T, scratch: &mut Guard<'_, S>) -> bool {
    let Some(n) = crate::classify::dl_clause::vec_grow_bound(v) else {
        scratch.speculative_overflow();
        return false;
    };
    if !scratch.admit_add(n) {
        return false;
    }
    let delta = crate::classify::dl_clause::vec_push_delta(v, value);
    scratch.release_to(scratch.bytes() - (n - delta));
    true
}

fn expand<S: Sink>(
    s: &[Ex],
    offers: &[(Ex, Ex)],
    pivot: Ex,
    guard: &mut Guard<'_, Guard<'_, S>>,
    mut emit: impl FnMut(&[Ex], &mut Guard<'_, S>) -> bool,
) -> bool {
    let mut scratch = Guard::new(guard);
    if !scratch.admit_add(s.len() * (3 * size_of::<usize>() + size_of::<Ex>())) {
        return false;
    }
    let mut choices = Vec::with_capacity(s.len());
    for &a in s {
        let lo = offers.partition_point(|&(e, _)| e < a);
        let hi = offers.partition_point(|&(e, _)| e <= a);
        debug_assert!(lo < hi);
        choices.push((lo, lo, hi));
    }
    let mut body = Vec::with_capacity(s.len());
    loop {
        scratch.worked(1);
        if !scratch.go_on() {
            return false;
        }
        body.clear();
        body.extend(choices.iter().map(|&(_, at, _)| offers[at].1));
        if body.contains(&pivot) {
            body.sort_unstable();
            body.dedup();
            if !emit(&body, scratch.sink().sink()) {
                return false;
            }
        }
        let mut carry = true;
        for (lo, at, hi) in choices.iter_mut().rev() {
            *at += 1;
            if *at < *hi {
                carry = false;
                break;
            }
            *at = *lo;
        }
        if carry {
            return true;
        }
    }
}

/// Qualify the exact scalar grammar before the quadratic eager generator runs.
pub(super) fn lazy_scalar(
    c: &Component<'_>,
    r: &Ranges,
    m: &Meter<'_>,
    cap: usize,
) -> Option<(bool, Option<usize>)> {
    let [role] = c.roles else { return None };
    if !role.supers.is_empty()
        || !c.disjoint.is_empty()
        || !matches!(c.body, [] | [SCALAR_EXISTS])
        || connected_work(c.heads.len(), true, true, !c.body.is_empty()).is_some_and(|n| n <= cap)
    {
        return None;
    }
    let string_only = match role.ranges.as_slice() {
        [] | [Ranges::FULL] => false,
        [range] if r.nf(*range).is_string_space() => true,
        _ => return None,
    };
    let mut maximum = None;
    for (i, &a) in c.heads.iter().enumerate() {
        if m.tick() {
            return None;
        }
        match a {
            SCALAR_EXISTS => (),
            SCALAR_MAX => maximum = Some(i),
            Atom::AtLeast(0, 1, v) if r.nf(v).scalar_point_is_string().is_some() => (),
            _ => return None,
        }
    }
    (role.functional || maximum.is_some())
        .then_some((string_only, maximum.filter(|_| !role.functional)))
}

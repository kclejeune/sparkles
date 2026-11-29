//! Ground instances of the qualified-role and at-most clauses. Each premise is a
//! maximal literal in this context. Its body and its other head literals travel
//! together into the result, including when a query assumption conditions a merge.

use super::super::dl_rules::{
    AT_MOST_PAYLOAD, AT_MOST_SUBSETS, AT_MOST_WIDEST, RuleRows, choose, side_bytes,
};
use super::*;
use std::mem::size_of;
use std::ops::ControlFlow::{self, Break, Continue};
use std::sync::OnceLock;

pub(in crate::classify) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SPARKLES_ROOTED_ATMOST").is_none_or(|v| v != "0"))
}

fn ground(t: RTerm) -> bool {
    matches!(t, RTerm::C(_) | RTerm::Fc(..))
}

/// One direction of a role premise for each ground holder. Canonical storage can
/// give either direction and a loop can take two different roles.
fn directions(
    v: XLit,
    inv: impl Fn(Role) -> Option<Role>,
) -> impl Iterator<Item = (RTerm, Role, RTerm)> {
    let mut edges = [None; 2];
    if let XLit::Role(s, a, b) = v {
        if ground(a) {
            edges[0] = Some((a, s, b));
        }
        if ground(b)
            && let Some(i) = inv(s)
            && (a != b || i != s)
        {
            edges[1] = Some((b, i, a));
        }
    }
    edges.into_iter().flatten()
}

/// A rooted role atom that gives the local element a ground neighbour.
pub(in crate::classify) fn local_edge(
    v: XLit,
    inv: impl Fn(Role) -> Option<Role>,
) -> Option<(Role, RTerm)> {
    match v {
        XLit::Role(s, RTerm::X, t) if ground(t) => Some((s, t)),
        XLit::Role(s, t, RTerm::X) if ground(t) => inv(s).map(|r| (r, t)),
        _ => None,
    }
}

fn qualification_directions(
    v: XLit,
    inv: impl Fn(Role) -> Option<Role> + Copy,
) -> impl Iterator<Item = (RTerm, Role, RTerm)> {
    directions(v, inv).chain(local_edge(v, inv).map(|(s, t)| (RTerm::X, s, t)))
}

/// Visit processed maximal role atoms from x to constants or their successor terms.
pub(in crate::classify) fn local_edges<S: Sink>(
    ix: &Index,
    st: &State,
    q: Role,
    found: &mut Found,
    out: &mut Guard<'_, S>,
    mut visit: impl FnMut(RTerm, u32, Lit) -> bool,
) -> bool {
    let Some(d) = dl(st) else { return true };
    if d.store.by_xl.is_empty() {
        return true;
    }
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    for &i in with_term(d, RTerm::X) {
        if !scanning(found, out) {
            return false;
        }
        for &l in maxima(d, i) {
            if !scanning(found, out) {
                return false;
            }
            if l.kind() == XL
                && let Some((s, t)) = local_edge(out.dl().lits.view(l, inv), inv)
                && dx.sub(ix, s, q)
                && !visit(t, i, l)
            {
                return false;
            }
        }
    }
    true
}

type Pivot = (u32, Lit);

fn with_term(d: &DlSt, t: RTerm) -> &[u32] {
    d.store
        .terms
        .as_deref()
        .and_then(|ts| ts.any.get(&t))
        .map_or(&[], Vec::as_slice)
}

fn roles_at(d: &DlSt, t: RTerm) -> &[u32] {
    if let RTerm::C(u) = t {
        d.root
            .as_deref()
            .and_then(|r| r.roles_of.get(&u))
            .map_or(&[], Vec::as_slice)
    } else {
        with_term(d, t)
    }
}

/// The term index also lists literals mentioning the constant inside f(u). Test
/// the maximal literal itself in each caller before treating it as a premise.
fn maxima(d: &DlSt, i: u32) -> &[Lit] {
    let s = &d.store.clauses[i as usize];
    if s.dead { &[] } else { d.store.maxima(i) }
}

fn pivots(d: &DlSt, lit: Lit) -> &[u32] {
    d.store.by_xl.get(&lit).map_or(&[], Vec::as_slice)
}

fn has_unit<S: Sink>(d: &DlSt, l: Lit, found: &mut Found, out: &mut S) -> Option<bool> {
    for &i in pivots(d, l) {
        if !scanning(found, out) {
            return None;
        }
        let s = &d.store.clauses[i as usize];
        if !s.dead && s.c.body().is_empty() && s.c.head().len() == 1 {
            return Some(true);
        }
    }
    Some(false)
}

/// A unit equality in this context permits the same substitution in every head
/// alternative. A singleton in the input alone is insufficient evidence here.
fn reduced_value<S: Sink>(
    d: &DlSt,
    t: RTerm,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    found: &mut Found,
    out: &mut Guard<'_, S>,
) -> Option<RTerm> {
    if !matches!(t, RTerm::Fc(..)) {
        return Some(t);
    }
    let ids = d.store.terms.as_deref().and_then(|by| by.eqs.get(&t));
    let mut value = None;
    for &i in ids.into_iter().flatten() {
        if !scanning(found, out) {
            return None;
        }
        let s = &d.store.clauses[i as usize];
        if s.dead || !s.c.body().is_empty() || s.c.head().len() != 1 {
            continue;
        }
        if let XLit::Eq(a, b) = out.dl().lits.view(s.c.head()[0], inv) {
            let x = if a == t { b } else { a };
            if let RTerm::C(c) = x {
                value = Some(value.map_or(c, |known: u32| known.min(c)));
            }
        }
    }
    Some(value.map_or(t, RTerm::C))
}

/// Prepay a block on its first read. All scans for this given share the unused
/// reads, including partner lookups and successive subsets. The last partial
/// block is therefore charged even if the rule exits early.
fn scanning_n<S: Sink>(reads_left: &mut u8, mut n: usize, out: &mut S) -> bool {
    if out.stopped() {
        return false;
    }
    while n > 0 {
        if *reads_left == 0 {
            out.worked(1);
            *reads_left = WORK_READS as u8;
            if !out.go_on() {
                return false;
            }
        }
        let take = n.min(*reads_left as usize);
        *reads_left -= take as u8;
        n -= take;
    }
    true
}

fn scanning<S: Sink>(found: &mut Found, out: &mut S) -> bool {
    scanning_n(&mut found.count_reads_left, 1, out)
}

/// Charges `n` reads as `n` calls of [`scanning`] would. The same conclusions are
/// charged and the bounds are checked at the same reads, so a run stops where the
/// scan stops. A stop is tested before each charged block rather than before each
/// read, and the reads it no longer tests derive nothing.
fn skipping<S: Sink>(found: &mut Found, out: &mut S, mut n: usize) -> bool {
    while n != 0 {
        if out.stopped() {
            return false;
        }
        if found.count_reads_left == 0 {
            out.worked(1);
            found.count_reads_left = WORK_READS as u8;
            if !out.go_on() {
                return false;
            }
        }
        let take = n.min(usize::from(found.count_reads_left));
        found.count_reads_left -= take as u8;
        n -= take;
    }
    true
}

/// Visits the candidate rows of a rooted counting table in ascending order, once each,
/// and charges one read for every row of the table, as the full scan does. Rows that
/// are not candidates are charged in blocks before the next candidate, and the rows
/// after the last candidate when the loop runs to its end. Each candidate's own read
/// is charged separately, as the scan charges it. `visit` keeps the original
/// eligibility tests. A break answers its value without charging the rest.
fn billed_rows<'g, T, S: Sink>(
    rows: RuleRows<'_>,
    table: &[T],
    found: &mut Found,
    out: &mut Guard<'g, S>,
    mut visit: impl FnMut(usize, &T, &mut Found, &mut Guard<'g, S>) -> ControlFlow<bool>,
) -> bool {
    #[cfg(test)]
    dispatch_probe::lookup(rows.indexed());
    let mut next = 0;
    let mut exit = None;
    rows.all_rows(table, |row, rule| {
        if row < next {
            return true;
        }
        #[cfg(test)]
        dispatch_probe::skipped(row - next);
        #[cfg(test)]
        let latched = out.stopped();
        if !skipping(found, out, row - next) {
            #[cfg(test)]
            dispatch_probe::stopped_in_skip(latched);
            exit = Some(false);
            return false;
        }
        if !scanning(found, out) {
            exit = Some(false);
            return false;
        }
        next = row + 1;
        match visit(row, rule, found, out) {
            Continue(()) => true,
            Break(answer) => {
                exit = Some(answer);
                false
            }
        }
    });
    match exit {
        Some(answer) => answer,
        None => {
            #[cfg(test)]
            dispatch_probe::skipped(table.len() - next);
            #[cfg(test)]
            let latched = out.stopped();
            let charged = skipping(found, out, table.len() - next);
            #[cfg(test)]
            if !charged {
                dispatch_probe::stopped_in_skip(latched);
            }
            charged
        }
    }
}

/// What the rooted counting loops of the current thread did: the lookups that did not
/// fall back to the scan, the rows charged without a visit, and the stops on the read
/// of such a row. A stop on a candidate row's own read is not counted, and neither is
/// a traversal that starts after the run has already stopped.
#[cfg(test)]
pub(in crate::classify) mod dispatch_probe {
    use std::cell::Cell;
    std::thread_local! {
        static SEEN: Cell<[usize; 3]> = const { Cell::new([0; 3]) };
    }

    fn add(k: usize, n: usize) {
        SEEN.with(|c| {
            let mut seen = c.get();
            seen[k] += n;
            c.set(seen);
        });
    }

    pub(super) fn lookup(indexed: bool) {
        add(0, usize::from(indexed));
    }

    pub(super) fn skipped(rows: usize) {
        add(1, rows);
    }

    pub(super) fn stopped_in_skip(latched: bool) {
        add(2, usize::from(!latched));
    }

    pub(in crate::classify) fn take() -> [usize; 3] {
        SEEN.with(|c| c.replace([0; 3]))
    }
}

#[derive(Clone, Copy)]
struct Given<'a> {
    side: &'a Side,
    gbody: bool,
}

pub(super) fn on_max<S: Sink>(
    ix: &Index,
    st: &State,
    v: XLit,
    prem: &Side,
    gbody: bool,
    found: &mut Found,
    out: &mut Guard<'_, S>,
) -> bool {
    let Some(d) = dl(st) else { return true };
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    if found.over {
        return true;
    }
    if let XLit::Atom(a, t) = v {
        if !on_filler(ix, st, a, t, prem, gbody, found, out) {
            return false;
        }
        if matches!(t, RTerm::Fc(..)) && !on_self_filler(ix, st, a, t, prem, gbody, found, out) {
            return false;
        }
    } else if !matches!(v, XLit::Role(..)) {
        return true;
    }
    for (u, s, t) in qualification_directions(v, inv) {
        let pure = ground(u) && ground(t);
        if pure && gbody {
            continue;
        }
        let rows = dx.rooted_qualifiers_for_role(ix, s);
        let qualified = billed_rows(rows, &dx.quals, found, out, |k, &(r, b), found, out| {
            if !dx.sub(ix, s, r) {
                return Continue(());
            }
            let Some(a) = out.dl().lits.get(XLit::Atom(b, t), inv) else {
                return Continue(());
            };
            let q = dx.base + 2 * k as Role;
            let implicit = match t {
                RTerm::X => st.subs.contains(&b),
                RTerm::Fx(e) => st.subs.contains(&e) && dx.core(e).contains(&b),
                _ => false,
            };
            let Some(mut edge) = QualifiedEdge::lookup(ix, d, XLit::Role(q, u, t), found, out)
            else {
                return Break(false);
            };
            if edge.held {
                return Continue(());
            }
            if implicit {
                if !edge.qualify(ix, st, prem, None, found, out) {
                    return Break(false);
                }
            } else if ground(t) {
                for &i in pivots(d, a) {
                    if !scanning(found, out) {
                        return Break(false);
                    }
                    let s = &d.store.clauses[i as usize];
                    if s.dead || pure && s.gbody {
                        continue;
                    }
                    let p = (i, a);
                    if !edge.qualify(ix, st, prem, Some(p), found, out) {
                        return Break(false);
                    }
                }
            } else {
                for &i in with_term(d, t) {
                    if !scanning(found, out) {
                        return Break(false);
                    }
                    for &l in maxima(d, i) {
                        if !scanning(found, out) {
                            return Break(false);
                        }
                        if l == a {
                            if !edge.qualify(ix, st, prem, Some((i, a)), found, out) {
                                return Break(false);
                            }
                            break;
                        }
                    }
                }
            }
            Continue(())
        });
        if !qualified {
            return false;
        }
    }
    // An atom premise meets only the rows of its holder. A role premise meets only the
    // rows whose required role lies above one of its directions, since the original
    // test asks whether the premise's role lies below the row's role. Each candidate
    // keeps both original tests. A table shorter than the dispatch threshold is
    // scanned, and so is a premise whose atom is the self-count atom of a row.
    let rows = if !dx.rooted_dispatch(dx.atmosts.len()) {
        RuleRows::Scan
    } else {
        match v {
            // A self-count atom also meets the rows whose diagonal it is (item 1450),
            // which the holder postings do not list.
            XLit::Atom(a, t) if ground(t) && dx.self_atoms.binary_search(&a).is_ok() => {
                RuleRows::Scan
            }
            XLit::Atom(a, t) if ground(t) => dx.maxima_for_guard(a),
            _ => directions(v, inv)
                .map(|(_, s, _)| dx.rooted_maxima_for_role(ix, s))
                .reduce(RuleRows::union)
                .unwrap_or(RuleRows::Posting([].iter())),
        }
    };
    let given = Given { side: prem, gbody };
    billed_rows(
        rows,
        &dx.atmosts,
        found,
        out,
        |_, &(guard, n, q), found, out| {
            let rule = Maximum { guard, n, q };
            if let XLit::Atom(a, t) = v
                && ground(t)
                && a == guard
            {
                if !rule.apply(ix, st, t, None, given, found, out) {
                    return Break(false);
                }
                out.release_to(found.held_bytes());
                if found.over {
                    return Break(true);
                }
            }
            // item 1450: a ground holder that is its own neighbour by q, with that
            // diagonal as the fixed premise
            if let XLit::Atom(a, t) = v
                && ground(t)
                && dx.self_of.get(&q) == Some(&a)
            {
                if !rule.apply(ix, st, t, Some(t), given, found, out) {
                    return Break(false);
                }
                out.release_to(found.held_bytes());
                if found.over {
                    return Break(true);
                }
            }
            for (u, s, t) in directions(v, inv) {
                if dx.sub(ix, s, q) {
                    if !rule.apply(ix, st, u, Some(t), given, found, out) {
                        return Break(false);
                    }
                    out.release_to(found.held_bytes());
                    if found.over {
                        return Break(true);
                    }
                }
            }
            Continue(())
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub(in crate::classify) fn on_filler<S: Sink>(
    ix: &Index,
    st: &State,
    a: Ex,
    t: RTerm,
    prem: &Side,
    gbody: bool,
    found: &mut Found,
    out: &mut Guard<'_, S>,
) -> bool {
    let dx = dix(ix);
    let Some(qs) = dx.quals_of.get(&a) else {
        return true;
    };
    let Some(d) = dl(st) else { return true };
    let inv = inv_of(ix, dx);
    for &q in qs {
        if !scanning(found, out) {
            return false;
        }
        // t and q are fixed, but the role scan discovers the holder u. Reuse
        // its unit check when several premises give the same qualified edge.
        let mut previous: Option<QualifiedEdge> = None;
        let (r, _) = dx.quals[((q - dx.base) / 2) as usize];
        for &i in roles_at(d, t) {
            if !scanning(found, out) {
                return false;
            }
            for &l in maxima(d, i) {
                if !scanning(found, out) {
                    return false;
                }
                for (u, s, z) in qualification_directions(out.dl().lits.view(l, inv), inv) {
                    if z != t
                        || !dx.sub(ix, s, r)
                        || ground(u) && ground(t) && (gbody || d.store.clauses[i as usize].gbody)
                    {
                        continue;
                    }
                    let v = XLit::Role(q, u, t);
                    let edge = match &mut previous {
                        Some(edge) if edge.v == v => edge,
                        slot => {
                            let Some(edge) = QualifiedEdge::lookup(ix, d, v, found, out) else {
                                return false;
                            };
                            slot.insert(edge)
                        }
                    };
                    if !edge.held && !edge.qualify(ix, st, prem, Some((i, l)), found, out) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// Item 1450: the qualified diagonal `D_{S,B}(t)` from its two premises `D_S(t)` and `B(t)`
/// at a successor term t of a constant. The Horn rules of this store combine two atoms
/// only at a constant, so the maximum over t meets its own qualified diagonal only by
/// this rule. A premise of the pair is the given clause, and each live premise of the
/// other atom is its partner.
#[allow(clippy::too_many_arguments)]
fn on_self_filler<S: Sink>(
    ix: &Index,
    st: &State,
    a: Ex,
    t: RTerm,
    prem: &Side,
    gbody: bool,
    found: &mut Found,
    out: &mut Guard<'_, S>,
) -> bool {
    let dx = dix(ix);
    if dx.self_quals.is_empty() || gbody {
        return true;
    }
    let Some(d) = dl(st) else { return true };
    let inv = inv_of(ix, dx);
    for &(s, b, atom) in &dx.self_quals {
        if !scanning(found, out) {
            return false;
        }
        let Some(diag) = super::super::dl_rules::diagonal(ix, s) else {
            continue;
        };
        let other = if atom == a {
            continue;
        } else if a == diag {
            b
        } else if a == b {
            diag
        } else {
            continue;
        };
        let Some(p) = out.dl().lits.get(XLit::Atom(other, t), inv) else {
            continue;
        };
        let Some(mut edge) = QualifiedEdge::lookup(ix, d, XLit::Atom(atom, t), found, out) else {
            return false;
        };
        if edge.held {
            continue;
        }
        for &i in pivots(d, p) {
            if !scanning(found, out) {
                return false;
            }
            let s = &d.store.clauses[i as usize];
            if s.dead || s.gbody {
                continue;
            }
            if !edge.qualify(ix, st, prem, Some((i, p)), found, out) {
                return false;
            }
        }
    }
    true
}

struct QualifiedEdge {
    v: XLit,
    add: Option<Lit>,
    held: bool,
}

impl QualifiedEdge {
    fn lookup<S: Sink>(
        ix: &Index,
        d: &DlSt,
        v: XLit,
        found: &mut Found,
        out: &mut S,
    ) -> Option<Self> {
        let add = out.dl().lits.get(v, inv_of(ix, dix(ix)));
        let held = match add {
            Some(l) => has_unit(d, l, found, out)?,
            None => false,
        };
        Some(Self { v, add, held })
    }

    fn qualify<S: Sink>(
        &mut self,
        ix: &Index,
        st: &State,
        prem: &Side,
        partner: Option<Pivot>,
        found: &mut Found,
        out: &mut Guard<'_, S>,
    ) -> bool {
        let add = match self.add {
            Some(l) => l,
            None => {
                let Some(Made::Lit(l)) = lit_admitted(ix, out, self.v) else {
                    return false;
                };
                self.add = Some(l);
                l
            }
        };
        let d = dl(st).expect("a counting premise has a clause store");
        let (body, head, without, fact) = match partner {
            Some((i, l)) => {
                let s = &d.store.clauses[i as usize];
                (s.c.body(), s.c.head(), Some(l), s.fact)
            }
            None => (&[][..], &[][..], None, false),
        };
        found.rule = "qual-at";
        put_with_fact_parts_admitted(
            ix,
            st,
            out,
            found,
            no_xy(self.v),
            fact,
            prem,
            body,
            head,
            without,
            Some(add),
        )
    }
}

struct Maximum {
    guard: Ex,
    n: u32,
    q: Role,
}

impl Maximum {
    /// With a new holder the product chooses n+1 edges. With a new edge its
    /// neighbour and premise are fixed, so choose only n others and one holder.
    #[allow(clippy::too_many_arguments)]
    fn apply<S: Sink>(
        &self,
        ix: &Index,
        st: &State,
        u: RTerm,
        fixed: Option<RTerm>,
        given: Given,
        found: &mut Found,
        out: &mut Guard<'_, S>,
    ) -> bool {
        let dx = dix(ix);
        let inv = inv_of(ix, dx);
        let d = dl(st).expect("a counting premise has a clause store");
        let holder = if fixed.is_some() {
            let Some(l) = out.dl().lits.get(XLit::Atom(self.guard, u), inv) else {
                return true;
            };
            if pivots(d, l).is_empty() {
                return true;
            }
            Some(l)
        } else {
            None
        };
        let ids = roles_at(d, u);
        // item 1450: the holder is its own neighbour by the premises of its diagonal of
        // q, unless that diagonal is the fixed premise
        let self_lit = if fixed == Some(u) {
            None
        } else {
            dx.self_of
                .get(&self.q)
                .and_then(|&a| out.dl().lits.get(XLit::Atom(a, u), inv))
        };
        let k = (self.n as usize).saturating_add(usize::from(fixed.is_none()));
        let mut refs_count = 0usize;
        let mut gbody_count = 0;
        let mut local = fixed.is_some_and(|t| !ground(t));
        // Count the exact number of borrowed edge references before allocating.
        let scan =
            |found: &mut Found, out: &mut Guard<'_, S>, visit: &mut dyn FnMut(RTerm, Pivot)| {
                for &i in ids {
                    if !scanning(found, out) {
                        return false;
                    }
                    for &l in maxima(d, i) {
                        if !scanning(found, out) {
                            return false;
                        }
                        for (w, s, t) in directions(out.dl().lits.view(l, inv), inv) {
                            if w == u && Some(t) != fixed && dx.sub(ix, s, self.q) {
                                visit(t, (i, l));
                            }
                        }
                    }
                }
                if let Some(l) = self_lit {
                    for &i in pivots(d, l) {
                        if !scanning(found, out) {
                            return false;
                        }
                        if !d.store.clauses[i as usize].dead {
                            visit(u, (i, l));
                        }
                    }
                }
                true
            };
        if !scan(found, out, &mut |t, (i, _)| {
            refs_count += 1;
            gbody_count += usize::from(d.store.clauses[i as usize].gbody);
            local |= k != 0 && !ground(t);
        }) {
            return false;
        }
        // When every possible subset is ground, discard cut premises before
        // applying any memory or subset bound. Mixed pools need the per-subset cut.
        if !local {
            if given.gbody {
                return true;
            }
            refs_count -= gbody_count;
        }
        let eligible = |i: u32| {
            let s = &d.store.clauses[i as usize];
            !s.dead && (local || !s.gbody)
        };
        if refs_count < k {
            return true;
        }
        // Sorted references and the start of each group live through the products.
        let mut holder_count = 0;
        if let Some(l) = holder {
            for &i in pivots(d, l) {
                if !scanning(found, out) {
                    return false;
                }
                holder_count += usize::from(eligible(i));
            }
            if holder_count == 0 {
                return true;
            }
        }
        let total = refs_count.checked_add(holder_count);
        let Some(scratch) = total
            .and_then(|n| n.checked_mul(size_of::<(RTerm, Pivot)>()))
            .and_then(|b| {
                b.checked_add(refs_count.checked_add(1)?.checked_mul(size_of::<usize>())?)
            })
        else {
            out.speculative_overflow();
            return false;
        };
        let Some(need) = found.held_bytes().checked_add(scratch) else {
            out.speculative_overflow();
            return false;
        };
        if !out.ensure_admitted(need) {
            return false;
        }
        let mut refs = Vec::with_capacity(refs_count + holder_count);
        if !scan(found, out, &mut |t, p| {
            if eligible(p.0) {
                refs.push((t, p));
            }
        }) {
            return false;
        }
        refs.sort_unstable();
        refs.dedup();
        let mut starts = Vec::with_capacity(refs_count + 1);
        for (i, (t, _)) in refs.iter().enumerate() {
            if !scanning(found, out) {
                return false;
            }
            if i == 0 || refs[i - 1].0 != *t {
                starts.push(i);
            }
        }
        let groups = starts.len();
        starts.push(refs.len());
        let edge_count = refs.len();
        if let Some(l) = holder {
            for &i in pivots(d, l) {
                if !scanning(found, out) {
                    return false;
                }
                if eligible(i) {
                    refs.push((u, (i, l)));
                }
            }
        }
        let (refs, holders) = refs.split_at(edge_count);
        if groups < k {
            return true;
        }
        let width = (self.n as usize).saturating_add(1);
        let subsets = choose(groups, k);
        if width > AT_MOST_WIDEST
            || subsets > AT_MOST_SUBSETS
            || subsets.saturating_mul(width * (width - 1) / 2 + width + 1) > AT_MOST_PAYLOAD
        {
            found.over = true;
            return true;
        }
        let mut picks = [0usize; AT_MOST_WIDEST];
        let picks = &mut picks[..k];
        for (i, p) in picks.iter_mut().enumerate() {
            *p = i
        }
        found.rule = "atmost-at";
        loop {
            if !scanning(found, out) {
                return false;
            }
            let mut terms = [RTerm::X; AT_MOST_WIDEST];
            let mut lists = [&[][..]; AT_MOST_WIDEST];
            for (i, &p) in picks.iter().enumerate() {
                lists[i] = &refs[starts[p]..starts[p + 1]];
                terms[i] = lists[i][0].0;
            }
            if let Some(t) = fixed {
                terms[k] = t;
            }
            if !holders.is_empty() {
                lists[k] = holders;
            }
            if !self.product(
                ix,
                st,
                &terms[..width],
                &lists[..k + usize::from(!holders.is_empty())],
                given,
                scratch,
                found,
                out,
            ) {
                return false;
            }
            let Some(j) = (0..k).rev().find(|&j| picks[j] < groups - k + j) else {
                break;
            };
            picks[j] += 1;
            for i in j + 1..k {
                picks[i] = picks[i - 1] + 1;
            }
        }
        true
    }

    /// One representative of each selected term supplies a role premise. When
    /// the given clause is a role, the final list supplies the holder if needed.
    #[allow(clippy::too_many_arguments)]
    fn product<S: Sink>(
        &self,
        ix: &Index,
        st: &State,
        terms: &[RTerm],
        lists: &[&[(RTerm, Pivot)]],
        given: Given,
        scratch: usize,
        found: &mut Found,
        out: &mut Guard<'_, S>,
    ) -> bool {
        let inv = inv_of(ix, dix(ix));
        let d = dl(st).expect("a counting premise has a clause store");
        let pure = terms.iter().copied().all(ground);
        if pure && given.gbody {
            return true;
        }
        let prem = given.side;
        let eligible = |i: u32| !pure || !d.store.clauses[i as usize].gbody;
        let mut reduced = [RTerm::X; AT_MOST_WIDEST];
        let terms = if terms.len() > 2 {
            for (j, &term) in terms.iter().enumerate() {
                let Some(t) = reduced_value(d, term, inv, found, out) else {
                    return false;
                };
                if reduced[..j].contains(&t) {
                    return true;
                }
                reduced[j] = t;
            }
            &reduced[..terms.len()]
        } else {
            terms
        };
        let pairs = || {
            terms
                .iter()
                .enumerate()
                .flat_map(|(j, &a)| terms[..j].iter().map(move |&b| XLit::Eq(a, b)))
        };
        // A held unit equality satisfies the whole disjunctive conclusion.
        for v in pairs() {
            if !scanning(found, out) {
                return false;
            }
            if let Some(l) = out.dl().lits.get(v, inv) {
                match has_unit(d, l, found, out) {
                    Some(true) => return true,
                    Some(false) => {}
                    None => return false,
                }
            }
        }
        let head_len = terms.len() * (terms.len() - 1) / 2;
        let mut bytes = lists
            .len()
            .checked_mul(size_of::<Vec<Side>>())
            .and_then(|b| {
                b.checked_add(side_exact_bytes(
                    prem.0.len(),
                    prem.1.len().checked_add(head_len)?,
                )?)
            });
        let mut longest = 0usize;
        let mut root_facts = pure && terms.len() == 2 && d.given_fact;
        for list in lists {
            bytes = bytes.and_then(|b| b.checked_add(list.len().checked_mul(size_of::<Side>())?));
            let mut count = 0;
            let mut fact = false;
            for &(_, (i, l)) in *list {
                if !scanning(found, out) {
                    return false;
                }
                if !eligible(i) {
                    continue;
                }
                count += 1;
                fact |= d.store.clauses[i as usize].fact;
                bytes = bytes
                    .and_then(|b| b.checked_add(side_bytes(&d.store.clauses[i as usize].c, l)?));
            }
            if count == 0 {
                return true;
            }
            longest = longest.max(count);
            root_facts &= fact;
        }
        if root_facts {
            let Some(Made::Lit(l)) = lit_admitted(ix, out, XLit::Eq(terms[0], terms[1])) else {
                return false;
            };
            let lits = &out.dl().lits;
            if routable_unit_parts(ix, st, lits, &prem.0, &[], &prem.1, &[], None, Some(l)) {
                if super::super::dl_rules::tracing() {
                    trace_shared_parts(
                        ix,
                        st,
                        lits,
                        found.rule,
                        &prem.0,
                        &[],
                        &prem.1,
                        &[],
                        None,
                        Some(l),
                    );
                }
                return true;
            }
        }
        let Some(bytes) = bytes else {
            out.speculative_overflow();
            return false;
        };
        let pruning = if longest > 1 {
            let Some(pruning) = longest.checked_mul(PRUNE_SCRATCH_ELEM) else {
                out.speculative_overflow();
                return false;
            };
            pruning
        } else {
            0
        };
        if !found.reserve_prod_admitted(bytes, pruning, scratch, out) {
            return false;
        }
        let mut head = Vec::with_capacity(prem.1.len() + head_len);
        head.extend_from_slice(&prem.1);
        for v in pairs() {
            let Some(Made::Lit(l)) = lit_admitted(ix, out, v) else {
                return false;
            };
            head.push(l);
        }
        let mut product = Vec::with_capacity(lists.len());
        for list in lists {
            let mut sides = Vec::with_capacity(list.len());
            for &(_, (i, l)) in *list {
                if !scanning(found, out) {
                    return false;
                }
                if eligible(i) {
                    sides.push(side(&d.store.clauses[i as usize].c, l));
                }
            }
            product.push(sides);
        }
        let base = (prem.0.clone(), head);
        if pure {
            found.ground_products(product, base);
        } else {
            found.products(product, base);
        }
        out.release_to(found.held_bytes() + scratch);
        true
    }
}

/// The journal's rule Nom (roadmap item 1283): an at-most restriction
/// `B(x) ∧ ⋀ S(x, z_i) → ⋁ z_i ≈ z_j` with bound n, a premise with `B(u)` maximal and a
/// premise with `S(u, x)` maximal give `Γ₁ ∧ Γ₂ → Δ₁ ∨ Δ₂ ∨ x ≈ u_{S·1} ∨ … ∨ x ≈ u_{S·n}`
/// for a constant u whose depth is below Λ. Each auxiliary constant `u_{S·i}` stands for
/// the i-th S-successor of u, so that the local element, an S-successor of u, is one of
/// them. Only a context other than the root has an element x. A holder `owl:Thing`
/// needs no premise `B(u)`. At the depth bound the inference is left out and the run
/// passes its counting bound, since its answer may then be incomplete.
pub(in crate::classify) fn nom<S: Sink>(
    ix: &Index,
    st: &State,
    v: XLit,
    prem: &Side,
    found: &mut Found,
    out: &mut Guard<'_, S>,
) -> bool {
    let Some(d) = dl(st) else { return true };
    let dx = dix(ix);
    let Some(nom) = dx.nom.as_deref() else {
        return true;
    };
    let inv = inv_of(ix, dx);
    if found.over {
        return true;
    }
    match v {
        // the holder premise: pair it with every processed edge S(u, x)
        XLit::Atom(a, RTerm::C(u)) => {
            for &(guard, n, q) in &dx.atmosts {
                if !scanning(found, out) {
                    return false;
                }
                if guard != a {
                    continue;
                }
                let mut edges: Vec<Pivot> = Vec::new();
                for &i in roles_at(d, RTerm::C(u)) {
                    if !scanning(found, out) {
                        return false;
                    }
                    if d.store.clauses[i as usize].dead {
                        continue;
                    }
                    for &l in maxima(d, i) {
                        if !scanning(found, out) {
                            return false;
                        }
                        let w = out.dl().lits.view(l, inv);
                        if directions(w, inv)
                            .any(|(h, s, t)| h == RTerm::C(u) && t == RTerm::X && dx.sub(ix, s, q))
                        {
                            if edges.len() == edges.capacity() {
                                let old_cap = edges.capacity();
                                let grow = old_cap.max(4);
                                let Some(new_cap) = old_cap.checked_add(grow) else {
                                    out.speculative_overflow();
                                    return false;
                                };
                                let Some(peak) = old_cap
                                    .checked_add(new_cap)
                                    .and_then(|c| c.checked_mul(size_of::<Pivot>()))
                                    .and_then(|b| found.held_bytes().checked_add(b))
                                else {
                                    out.speculative_overflow();
                                    return false;
                                };
                                if !out.ensure_admitted(peak) {
                                    return false;
                                }
                                edges.reserve_exact(grow);
                                let after = found
                                    .held_bytes()
                                    .checked_add(edges.capacity() * size_of::<Pivot>())
                                    .expect("post-growth edges capacity admitted");
                                out.release_to(after);
                            }
                            edges.push((i, l));
                        }
                    }
                }
                if edges.is_empty() {
                    continue;
                }
                let scratch = edges.capacity() * size_of::<Pivot>();
                if !nom_emit(ix, st, nom, u, n, q, prem, &edges, scratch, found, out) {
                    return false;
                }
                drop(edges);
                out.release_to(found.held_bytes());
                if found.over {
                    return true;
                }
            }
            true
        }
        // the edge premise: pair it with every holder B(u)
        XLit::Role(..) => {
            for (h, s, t) in directions(v, inv) {
                let (RTerm::C(u), RTerm::X) = (h, t) else {
                    continue;
                };
                for &(guard, n, q) in &dx.atmosts {
                    if !scanning(found, out) {
                        return false;
                    }
                    if !dx.sub(ix, s, q) {
                        continue;
                    }
                    let ok = if guard == TOP {
                        nom_emit(ix, st, nom, u, n, q, prem, &[], 0, found, out)
                    } else {
                        let Some(l) = out.dl().lits.get(XLit::Atom(guard, RTerm::C(u)), inv) else {
                            continue;
                        };
                        let mut holders: Vec<Pivot> = Vec::new();
                        let ps = pivots(d, l);
                        let mut count = 0usize;
                        for &i in ps {
                            if !scanning(found, out) {
                                return false;
                            }
                            count += usize::from(!d.store.clauses[i as usize].dead);
                        }
                        if count == 0 {
                            continue;
                        }
                        let Some(need) = count
                            .checked_mul(size_of::<Pivot>())
                            .and_then(|b| found.held_bytes().checked_add(b))
                        else {
                            out.speculative_overflow();
                            return false;
                        };
                        if !out.ensure_admitted(need) {
                            return false;
                        }
                        holders.reserve_exact(count);
                        for &i in ps {
                            if !scanning(found, out) {
                                return false;
                            }
                            if !d.store.clauses[i as usize].dead {
                                holders.push((i, l));
                            }
                        }
                        let scratch = holders.capacity() * size_of::<Pivot>();
                        nom_emit(ix, st, nom, u, n, q, prem, &holders, scratch, found, out)
                    };
                    if !ok {
                        return false;
                    }
                    out.release_to(found.held_bytes());
                    if found.over {
                        return true;
                    }
                }
            }
            true
        }
        _ => true,
    }
}

/// One conclusion of Nom: the given premise's side with the equalities to the
/// auxiliary constants, merged with each partner's side if the rule has partners.
#[allow(clippy::too_many_arguments)]
fn nom_emit<S: Sink>(
    ix: &Index,
    st: &State,
    nom: &super::super::dl_rules::NomIx,
    u: u32,
    n: u32,
    q: Role,
    prem: &Side,
    partners: &[Pivot],
    scratch: usize,
    found: &mut Found,
    out: &mut Guard<'_, S>,
) -> bool {
    let d = dl(st).expect("a Nom premise has a clause store");
    let n = n as usize;
    let mut eqs = [None; AT_MOST_WIDEST];
    if n > AT_MOST_WIDEST {
        found.over = true;
        return true;
    }
    for (i, e) in eqs[..n].iter_mut().enumerate() {
        if !scanning(found, out) {
            return false;
        }
        let Some(c) = nom.child(u, q, i as u32 + 1) else {
            // the depth bound Λ leaves the inference out
            found.over = true;
            return true;
        };
        let Some(Made::Lit(l)) = lit_admitted(ix, out, XLit::Eq(RTerm::X, RTerm::C(c))) else {
            return false;
        };
        *e = Some(l);
    }
    let Some(h_len) = prem.1.len().checked_add(n) else {
        out.speculative_overflow();
        return false;
    };
    found.rule = "nom";
    let Some(base_bytes) = side_exact_bytes(prem.0.len(), h_len) else {
        out.speculative_overflow();
        return false;
    };
    if partners.is_empty() {
        if !found.reserve_one_admitted(1, base_bytes, out) {
            return false;
        }
        let mut reads_left = found.count_reads_left;
        let base = {
            let mut read = |k: usize| scanning_n(&mut reads_left, k, out);
            copy_nom_base(prem, &eqs[..n], h_len, &mut read)
        };
        found.count_reads_left = reads_left;
        let Some(base) = base else {
            out.release_to(found.held_bytes());
            return false;
        };
        debug_assert_eq!(super::super::dl_rules::side_cap_bytes(&base), base_bytes);
        found.push(base);
        out.release_to(found.held_bytes());
        return true;
    }
    let mut bytes = base_bytes
        .checked_add(size_of::<Vec<Side>>())
        .and_then(|b| b.checked_add(partners.len().checked_mul(size_of::<Side>())?));
    let mut reads_left = found.count_reads_left;
    for &(i, l) in partners {
        if !scanning_n(&mut reads_left, 1, out) {
            found.count_reads_left = reads_left;
            return false;
        }
        let c = &d.store.clauses[i as usize].c;
        let mut partner_h_len = 0usize;
        for &m in c.head() {
            if !scanning_n(&mut reads_left, 1, out) {
                found.count_reads_left = reads_left;
                return false;
            }
            partner_h_len += usize::from(m != l);
        }
        bytes = bytes.and_then(|b| b.checked_add(side_exact_bytes(c.body().len(), partner_h_len)?));
    }
    found.count_reads_left = reads_left;
    let Some(bytes) = bytes else {
        out.speculative_overflow();
        return false;
    };
    let pruning = if partners.len() > 1 {
        let Some(p) = partners.len().checked_mul(PRUNE_SCRATCH_ELEM) else {
            out.speculative_overflow();
            return false;
        };
        p
    } else {
        0
    };
    if !found.reserve_prod_admitted(bytes, pruning, scratch, out) {
        return false;
    }
    let mut reads_left = found.count_reads_left;
    let kept = {
        let mut read = |k: usize| scanning_n(&mut reads_left, k, out);
        let mut sides = Vec::with_capacity(partners.len());
        let mut built = true;
        for &(i, l) in partners {
            if !read(1) {
                built = false;
                break;
            }
            let c = &d.store.clauses[i as usize].c;
            let mut partner_h_len = 0usize;
            for &m in c.head() {
                if !read(1) {
                    built = false;
                    break;
                }
                partner_h_len += usize::from(m != l);
            }
            if !built {
                break;
            }
            let Some(p) = side_read(c, l, partner_h_len, &mut read) else {
                built = false;
                break;
            };
            sides.push(p);
        }
        if built {
            if let Some(base) = copy_nom_base(prem, &eqs[..n], h_len, &mut read) {
                let lists = vec![sides];
                debug_assert_eq!(
                    super::super::dl_rules::prod_inner_bytes(lists.capacity(), &lists, &base),
                    bytes
                );
                found.products_read(lists, base, &mut read)
            } else {
                false
            }
        } else {
            false
        }
    };
    found.count_reads_left = reads_left;
    let want = found
        .held_bytes()
        .checked_add(scratch)
        .expect("scratch admitted");
    out.release_to(want);
    kept
}

fn copy_nom_base(
    prem: &Side,
    eqs: &[Option<Lit>],
    h_len: usize,
    read: &mut dyn FnMut(usize) -> bool,
) -> Option<Side> {
    let b = copy_read(&prem.0, read)?;
    let mut h = Vec::with_capacity(h_len);
    for &m in &prem.1 {
        if !read(1) {
            return None;
        }
        h.push(m);
    }
    for l in eqs.iter().flatten().copied() {
        if !read(1) {
            return None;
        }
        h.push(l);
    }
    debug_assert_eq!(h.len(), h_len);
    Some((b, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// Records each charge and check of the bounds, and stops at the `stop`-th check.
    struct Tape {
        events: RefCell<Vec<&'static str>>,
        checks: Cell<usize>,
        stop: Option<usize>,
        stopped: Cell<bool>,
    }

    impl Tape {
        fn new(stop: Option<usize>) -> Self {
            Tape {
                events: RefCell::default(),
                checks: Cell::new(0),
                stop,
                stopped: Cell::new(false),
            }
        }
    }

    impl Sink for Tape {
        fn send(&mut self, _: Ex, _: Concl) {}
        fn me(&mut self, _: Concl) {}
        fn worked(&mut self, n: usize) {
            for _ in 0..n {
                self.events.borrow_mut().push("work");
            }
        }
        fn go_on(&self) -> bool {
            self.events.borrow_mut().push("check");
            self.checks.set(self.checks.get() + 1);
            if Some(self.checks.get()) == self.stop {
                self.stopped.set(true);
            }
            !self.stopped.get()
        }
        fn stopped(&self) -> bool {
            self.stopped.get()
        }
    }

    #[test]
    fn skipped_reads_charge_and_check_as_the_scan_does() {
        for left in 0..=WORK_READS as u8 {
            for n in 0..80 {
                for stop in [None, Some(1), Some(2), Some(4)] {
                    let mut scan = (Found::default(), Tape::new(stop));
                    scan.0.count_reads_left = left;
                    let scanned = (0..n).all(|_| scanning(&mut scan.0, &mut scan.1));
                    let mut skip = (Found::default(), Tape::new(stop));
                    skip.0.count_reads_left = left;
                    let skipped = skipping(&mut skip.0, &mut skip.1, n);
                    let case = format!("left {left}, reads {n}, stop {stop:?}");
                    assert_eq!(scanned, skipped, "{case}");
                    assert_eq!(scan.1.events, skip.1.events, "{case}");
                    assert_eq!(scan.0.count_reads_left, skip.0.count_reads_left, "{case}");
                }
            }
        }
    }

    /// The indexed traversal charges and checks every read as the scan of the whole
    /// table does, and the probe counts a stop inside skipped rows exactly when the
    /// scan stops on a row that is not a candidate. A gap of two rows with two
    /// prepaid reads left stops on the candidate, and that stop is not counted.
    #[test]
    fn indexed_rows_stop_where_the_scan_stops_and_tell_skipped_rows_apart() {
        let table = [(); 40];
        let postings: [&[u32]; 6] = [&[], &[0], &[2], &[1, 2, 17, 18], &[5, 21, 39], &[16, 33]];
        let mut cases = 0;
        for left in 0..=WORK_READS as u8 {
            for rows in postings {
                for stop in [None, Some(1), Some(2), Some(3)] {
                    let case = format!("left {left}, rows {rows:?}, stop {stop:?}");
                    let mut scan = (Found::default(), Tape::new(stop));
                    scan.0.count_reads_left = left;
                    let mut stopped_on = None;
                    for row in 0..table.len() {
                        if !scanning(&mut scan.0, &mut scan.1) {
                            stopped_on = Some(row);
                            break;
                        }
                    }
                    let mut bill = (Found::default(), Tape::new(stop));
                    bill.0.count_reads_left = left;
                    let mut visited = Vec::new();
                    dispatch_probe::take();
                    let billed = billed_rows(
                        RuleRows::Posting(rows.iter()),
                        &table,
                        &mut bill.0,
                        &mut Guard::new(&mut bill.1),
                        |row, _, _, _| {
                            visited.push(row);
                            Continue(())
                        },
                    );
                    let [_, _, stops] = dispatch_probe::take();
                    assert_eq!(stopped_on.is_none(), billed, "{case}");
                    assert_eq!(scan.1.events, bill.1.events, "{case}");
                    assert_eq!(scan.0.count_reads_left, bill.0.count_reads_left, "{case}");
                    let reached = |&&row: &&u32| stopped_on.is_none_or(|s| (row as usize) < s);
                    let want: Vec<usize> = rows
                        .iter()
                        .filter(reached)
                        .map(|&row| row as usize)
                        .collect();
                    assert_eq!(visited, want, "{case}");
                    let in_gap = stopped_on.is_some_and(|s| !rows.contains(&(s as u32)));
                    assert_eq!(stops, usize::from(in_gap), "{case}");
                    cases += usize::from(stopped_on.is_some());
                    if left == 2 && rows == [2] && stop == Some(1) {
                        assert_eq!((stopped_on, stops), (Some(2), 0), "{case}");
                    }
                }
                // A traversal that starts after the run stopped charges nothing and
                // counts no stop.
                let mut late = (Found::default(), Tape::new(None));
                late.0.count_reads_left = left;
                late.1.stopped.set(true);
                dispatch_probe::take();
                let billed = billed_rows(
                    RuleRows::Posting(rows.iter()),
                    &table,
                    &mut late.0,
                    &mut Guard::new(&mut late.1),
                    |_, _, _, _| Continue(()),
                );
                let case = format!("left {left}, rows {rows:?}, already stopped");
                assert!(!billed, "{case}");
                assert!(late.1.events.borrow().is_empty(), "{case}");
                assert_eq!(dispatch_probe::take()[2], 0, "{case}");
            }
        }
        assert!(cases > 0);
    }
}

//! Rewrite a ground guard along a decreasing constant equality. Keep the equality
//! as a condition unless it is already a unit of this holder. Preserve other
//! equality guards so an earlier rewrite step can still discharge them.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct Descent {
    equality: Lit,
    high: u32,
    low: u32,
}

impl Descent {
    pub(super) fn new(equality: Lit, value: XLit) -> Option<Self> {
        match value {
            XLit::Eq(RTerm::C(low), RTerm::C(high)) if low < high => Some(Self {
                equality,
                high,
                low,
            }),
            _ => None,
        }
    }

    fn product<S: Sink>(
        self,
        ix: &Index,
        st: &DlSt,
        c: &Clause,
        equality_guard: Option<Lit>,
        found: &mut Found,
        out: &mut Guard<'_, S>,
    ) -> bool {
        let inv = inv_of(ix, dix(ix));
        let unit = st.store.holds_unit(self.equality, false);
        let sub = |t| {
            if t == RTerm::C(self.high) {
                RTerm::C(self.low)
            } else {
                t
            }
        };
        let m = Meter::checks();
        let n = c.body().len() + usize::from(!unit);
        let Some(bytes) = side_exact_bytes(n, c.head().len()) else {
            out.speculative_overflow();
            return false;
        };
        found.rule = "body-eq";
        if !found.reserve_one_admitted(1, bytes, out) {
            return false;
        }
        let mut b = Vec::with_capacity(n);
        if !unit {
            b.push(self.equality);
        }
        for &l in c.body() {
            if !m.read(1, out) {
                return false;
            }
            let v = out.dl().lits.view(l, inv);
            let w = match v {
                XLit::Atom(p, t @ RTerm::C(_)) => XLit::Atom(p, sub(t)),
                XLit::Role(r, a @ RTerm::C(_), z @ RTerm::C(_)) => XLit::Role(r, sub(a), sub(z)),
                XLit::Eq(a @ RTerm::C(_), z @ RTerm::C(_)) if Some(l) == equality_guard => {
                    XLit::Eq(sub(a), sub(z))
                }
                _ => v,
            };
            if w == v {
                b.push(l);
            } else {
                match lit_admitted(ix, out, w) {
                    Some(Made::Lit(l)) => b.push(l),
                    Some(Made::True) => {}
                    _ => return false,
                }
            }
        }
        let mut head = Vec::with_capacity(c.head().len());
        if !m.extend(&mut head, c.head(), out) {
            return false;
        }
        found.push((b, head));
        out.release_to(found.held_bytes());
        true
    }

    /// All predicate guards are substituted together. Each eligible equality guard
    /// also has its own product, which preserves the other equality conditions.
    fn products<S: Sink>(
        self,
        ix: &Index,
        st: &DlSt,
        c: &Clause,
        found: &mut Found,
        out: &mut Guard<'_, S>,
    ) -> bool {
        let inv = inv_of(ix, dix(ix));
        let meter = Meter::checks();
        let mut predicates = false;
        for &l in c.body() {
            if !meter.read(1, out) {
                return false;
            }
            if l == self.equality || l.kind() != XL {
                continue;
            }
            let v = out.dl().lits.view(l, inv);
            if !v.guard_constants().contains(&Some(self.high)) {
                continue;
            }
            if matches!(v, XLit::Eq(..)) {
                if !self.product(ix, st, c, Some(l), found, out) {
                    return false;
                }
            } else {
                predicates = true;
            }
        }
        !predicates || self.product(ix, st, c, None, found, out)
    }

    /// Revisit guards on the higher endpoint at the first observation, and again
    /// when a unit permits dropping the equality condition.
    pub(super) fn on_equality<S: Sink>(
        self,
        ix: &Index,
        st: &State,
        unit: bool,
        found: &mut Found,
        out: &mut Guard<'_, S>,
    ) -> bool {
        let Some(d) = dl(st) else { return true };
        if !unit
            && !d
                .store
                .by_xl
                .get(&self.equality)
                .is_some_and(|v| v.len() == 1)
        {
            return true;
        }
        let m = Meter::checks();
        let Some(by) = &d.store.terms else {
            return true;
        };
        for posting in by.guards.get(&self.high).into_iter().flatten() {
            if !m.read(1, out) {
                return false;
            }
            let s = &d.store.clauses[posting.clause as usize];
            if !d.store.is_dead(posting.clause as usize) && !self.products(ix, d, &s.c, found, out)
            {
                return false;
            }
        }
        true
    }
}

/// A newly processed guard looks up previously observed equalities at its endpoints.
pub(super) fn on_guard<S: Sink>(
    ix: &Index,
    st: &State,
    c: &Clause,
    old: Lit,
    meter: &Meter,
    found: &mut Found,
    out: &mut Guard<'_, S>,
) -> bool {
    let Some(d) = dl(st) else { return true };
    let Some(by) = &d.store.terms else {
        return true;
    };
    let inv = inv_of(ix, dix(ix));
    let v = out.dl().lits.view(old, inv);
    for u in v.guard_constants().into_iter().flatten() {
        // The given clause was the last to be indexed. Its first guard at u
        // owns the lookup for all guards at that endpoint.
        let Some(posting) = by.guards.get(&u).and_then(|list| list.last()) else {
            continue;
        };
        if posting.first_xid != old.xid() {
            continue;
        }
        let term = RTerm::C(u);
        for &id in by.eqs.get(&term).into_iter().flatten() {
            if !meter.read(1, out) {
                return false;
            }
            if id == posting.clause {
                continue; // The head-side arrival handles this same-clause pair.
            }
            for &l in d.store.maxima(id) {
                if !meter.read(1, out) {
                    return false;
                }
                let Some(step) = Descent::new(l, out.dl().lits.view(l, inv)) else {
                    continue;
                };
                if step.high == u
                    && d.store.by_xl[&l].first() == Some(&id)
                    && !step.products(ix, d, c, found, out)
                {
                    return false;
                }
            }
        }
    }
    true
}

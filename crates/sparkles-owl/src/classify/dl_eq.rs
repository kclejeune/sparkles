//! The equality rules of a rooted run of roadmap item 603's Tier D: Eq, Ineq and Factor of
//! the journal's Table 2 (Tena Cucala, Cuenca Grau and Horrocks, AIJ 2021), over the
//! general form of literals, in every context of the run whether it counts or not.
//!
//! An equality `s₁ ≈ t₁` that is maximal in its clause, read in either direction for which
//! `t₁` is not above `s₁` and which is not `x ≈ y` or `y ≈ u`, rewrites an occurrence of
//! `s₁` in a maximal literal `s₂ ⋈ t₂` of another clause, where `t₂` is not above `s₂`. An
//! occurrence that is x must be in a side that holds no successor term and no y. A constant
//! is rewritten everywhere in the side, inside `f(u)` included, in every context, as Table 2
//! has the root do, so that `S(u, f(u))` rewritten by `u ≈ v` is `S(v, f(v))` (F24, item
//! 804's departures), and a successor term is rewritten one position at a time. The run's
//! literals hold no `t ≉ t`, since [`Lits::lit`] makes it
//! false, which is the Ineq rule. Factor takes two equalities with one left side in a head.
//!
//! The equality `x ≈ u` as the rewriting equality is blocked outside query contexts (F24,
//! item 804's third departure): it rewrites `x` to `u`
//! only in the unit of a core atom of the context of a named class, and `u` to `x` only
//! in a named-class atom over `u` in such a context or that of `owl:Thing` (item 1070), the two forms the journal's Lemmas 21
//! and 22 use. A diagonal role atom can also cross this equality. A mixed edge between
//! x and u can use it to yield the diagonal at either endpoint. The equality is still a
//! rewritten literal, so `u ≈ v` turns `x ≈ u` into `x ≈ v`, and Factor takes it as any equality.
//! When a role between x and u is irreflexive, the equality can instead remove
//! that role literal from the combined conclusion. The rule keeps the rest of
//! both clauses and does not derive a replacement role atom.
//!
//! With the blocking on, Eq finds the partners of `x ≈ u` from the shapes it admits before
//! it scans the stored clauses (item 1521). Outside a query context it rewrites nothing in
//! either direction. In a query context `x ↦ u` rewrites only the core atom's unit, which is
//! the context's subsumer or a processed unit clause of that atom. Its partners are looked
//! up directly, and `u ↦ x` keeps the full scan. In the other premise order, a new literal
//! over x skips the stored equalities over x when no live clause holds `x ≈ f(u)` and the
//! literal is not the query's core unit. The lookups hold only while the two query forms are the
//! whole test, which [`Eqs::query_forms_only`] decides.
//!
//! An Eq or Factor whose equality and rewritten literal hold neither `x` nor `y` is a ground
//! inference, and the restriction on ground inferences (F24, item 804's first departure)
//! leaves out its conclusion when the conclusion has a body and holds neither.
//!
//! The premises in place of a context other than the root are its units: the atoms `B(x)`
//! of its subsumers, and the role atom and core of a unit existential restriction over its
//! successor term.

use super::dl_clause::{Lit, Lits, Made, RTerm, Rooted, XLit, admit_lit, rank, terms_of};
use super::dl_root::{merge_parts_read, side_parts_bytes_read};
use super::dl_rules::{
    DlIx, Found, Meter, Side, dl, has_dominated_local_head, local_in, merge_parts, no_xy,
    rooted_subsumed_active, side_exact_bytes, side_parts_bytes, stably_subsumed_with, unit,
};
use super::index::{BOTTOM, Ex, Index, Node, Role, TOP};
use super::saturate::{Guard, Sink, State};

/// Whether Eq leaves out a rewriting whose rewritten literal the context holds as a unit,
/// item 1406. Every conclusion of such a rewriting holds the literal in its head, so the
/// unit subsumes it and the store would discard it.
pub(super) fn eq_units_switch() -> bool {
    true
}

/// Whether Eq looks up the partners of `x ≈ u` that the blocking admits instead of
/// scanning for them (item 1521).
pub(super) fn prescan_switch() -> bool {
    true
}

/// The partners of `s₁ ↦ t₁` in `Eqs::on_max`, decided from the orientation alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Partners {
    /// Scan the context's subsumers or units and the stored clauses over `s₁`.
    Scan,
    /// No literal is admissible, so neither scan can rewrite anything.
    None,
    /// `x ↦ u` in the query context of this class: only the class's unit `me(x)`.
    QueryUnit(Ex),
}

/// The rule's name in the derivation trace with the shape of its rewriting equality
/// `s₁ ↦ t₁`, by the kinds of terms: x, a constant, `f(x)` and `f(u)`.
fn shape(rule: &'static str, s1: RTerm, t1: RTerm) -> &'static str {
    use RTerm::*;
    let k = |t: RTerm| match t {
        X | Y => 0,
        C(_) => 1,
        Fx(_) => 2,
        Fc(..) => 3,
    };
    const EQ: [&str; 16] = [
        "eq:x>x", "eq:x>c", "eq:x>fx", "eq:x>fc", "eq:c>x", "eq:c>c", "eq:c>fx", "eq:c>fc",
        "eq:fx>x", "eq:fx>c", "eq:fx>fx", "eq:fx>fc", "eq:fc>x", "eq:fc>c", "eq:fc>fx", "eq:fc>fc",
    ];
    const INTO: [&str; 16] = [
        "eqinto:x>x",
        "eqinto:x>c",
        "eqinto:x>fx",
        "eqinto:x>fc",
        "eqinto:c>x",
        "eqinto:c>c",
        "eqinto:c>fx",
        "eqinto:c>fc",
        "eqinto:fx>x",
        "eqinto:fx>c",
        "eqinto:fx>fx",
        "eqinto:fx>fc",
        "eqinto:fc>x",
        "eqinto:fc>c",
        "eqinto:fc>fx",
        "eqinto:fc>fc",
    ];
    let i = k(s1) * 4 + k(t1);
    if rule == "eq" { EQ[i] } else { INTO[i] }
}

/// What the equality rules read beside a context's state: the index, whether the context
/// is the root, and the named class of a query context, which is its core atom.
pub(super) struct Eqs<'a> {
    pub ix: &'a Index,
    pub dx: &'a DlIx,
    pub root: bool,
    pub query: Option<Ex>,
}

fn side_eq(prem: &Side, body: &[Lit], head: &[Lit], without: Option<Lit>) -> bool {
    prem.0 == body
        && prem
            .1
            .iter()
            .copied()
            .eq(head.iter().copied().filter(|&l| Some(l) != without))
}

impl Eqs<'_> {
    fn inv(&self) -> impl Fn(Role) -> Option<Role> + Copy + '_ {
        move |r| self.dx.inv(self.ix, r)
    }

    fn view(&self, lits: &Lits, l: Lit) -> XLit {
        lits.view(l, self.inv())
    }

    /// Resolve the two exact opposites even when x-to-constant rewriting is blocked.
    /// The inequality stays in the non-query holder. Both pivots are active.
    fn resolve_opposite<S: Sink>(
        &self,
        st: &State,
        opposite: XLit,
        prem: &Side,
        found: &mut Found,
        guard: &mut Guard<'_, S>,
    ) -> bool {
        let Some(other) = guard.dl().lits.get(opposite, self.inv()) else {
            return true;
        };
        let Some(d) = dl(st) else { return true };
        let scan = Meter::checks();
        let mut sub_rem = 0;
        found.rule = "eq-clash";
        for &id in d.store.by_xl.get(&other).into_iter().flatten() {
            if !scan.read(1, guard) {
                return false;
            }
            let s = &d.store.clauses[id as usize];
            if !d.store.is_dead(id as usize)
                && !self.push_parts(
                    st,
                    found,
                    prem,
                    s.c.body(),
                    s.c.head(),
                    Some(other),
                    &[Made::False],
                    false,
                    s.fact,
                    &scan,
                    &mut sub_rem,
                    guard,
                )
            {
                return false;
            }
        }
        true
    }

    fn lit<S: Sink>(&self, out: &mut Guard<'_, S>, l: XLit) -> Option<Made> {
        admit_lit(
            super::dl_rules::diagonal_literal(self.ix, l),
            self.inv(),
            out,
        )
    }

    #[inline]
    fn is_local(&self, v: XLit) -> bool {
        local_in(self.ix, self.dx, v)
    }

    #[inline]
    fn has_dominated_local<S: Sink + ?Sized>(
        &self,
        meter: &Meter,
        out: &S,
        v_max: XLit,
        head: &[Lit],
        without: Option<Lit>,
    ) -> Option<bool> {
        has_dominated_local_head(
            meter,
            out,
            self.ix,
            self.dx,
            &out.dl().lits,
            v_max,
            head,
            without,
        )
    }

    /// Whether `s₁ ≈ t₁` may rewrite `s₁`: `t₁` is not above it, and it is not `x ≈ y` or
    /// `y ≈ u`.
    fn orients(s1: RTerm, t1: RTerm) -> bool {
        use RTerm::*;
        !Rooted::a_gt(t1, s1) && !matches!((s1, t1), (X, Y) | (Y, X) | (Y, C(_)) | (C(_), Y))
    }

    /// Whether the blocked equality and the role literal have the same two endpoints.
    /// In that case discard the contradicted role without publishing a rewritten role.
    fn irreflexive_pair(&self, s: RTerm, t: RTerm, v: XLit) -> bool {
        matches!(
            v,
            XLit::Role(r, a, b)
                if s == RTerm::X && matches!(t, RTerm::C(_))
                    && ((a, b) == (s, t) || (a, b) == (t, s))
                    && self.dx.is_irreflexive(r)
        )
    }

    /// Whether Eq with `s₁ ↦ t₁` may rewrite the literal `v` of the premise `(body, head)`
    /// (excluding `without`). An equality other than `x ≈ u` always may. `x ↦ u` rewrites
    /// the unit of a query context's core atom, and `u ↦ x` a named-class atom over u in a
    /// query context, and nothing else when the blocking is on.
    fn admits_parts(
        &self,
        s1: RTerm,
        t1: RTerm,
        v: XLit,
        body: &[Lit],
        head: &[Lit],
        without: Option<Lit>,
    ) -> bool {
        use RTerm::*;
        if matches!((s1, t1), (X, C(_)) | (C(_), X)) {
            // A mixed edge becomes a diagonal under this equality. Unary
            // diagonals can likewise be carried across the same equality.
            match v {
                XLit::Role(r, a, b)
                    if ((a, b) == (s1, t1) || (b, a) == (s1, t1))
                        && super::dl_rules::diagonal(self.ix, r).is_some() =>
                {
                    return true;
                }
                XLit::Atom(d, t)
                    if t == s1
                        && (matches!(self.ix.head(d).node, Node::SelfLoop(_))
                            || self.dx.self_atoms.binary_search(&d).is_ok()) =>
                {
                    return true;
                }
                _ => {}
            }
        }
        match (s1, t1) {
            (X, C(_)) => self.query.is_some_and(|me| {
                body.is_empty()
                    && !head.iter().any(|&l| Some(l) != without)
                    && v == XLit::Atom(me, X)
            }),
            (C(u), X) => {
                self.query.is_some()
                    && matches!(v, XLit::Atom(b, C(w)) if w == u && rank(self.ix, b).0 == 2)
            }
            _ => true,
        }
    }

    /// Whether the two query forms of [`Eqs::admits_parts`] are the only partners `x ≈ u`
    /// can rewrite in either direction, which item 1521's lookups need. The full-scan
    /// oracle disables the shortcut. A rule that admits another partner of `x ≈ u`, inside
    /// `admits_parts` or beside it, must make this false whenever it can apply. Item 1285's
    /// diagonal roles and self-restriction atoms are such partners, so an index with a self
    /// restriction in any position takes the full scans. Item 1326's irreflexive roles
    /// remove a role literal between x and u in any context, so an index with a declared
    /// irreflexive role takes them too.
    fn query_forms_only(&self, full_scan: bool) -> bool {
        !full_scan
            && !self.dx.self_loops
            && self.ix.selfs.is_empty()
            && self.dx.self_atoms.is_empty()
            && self.dx.irreflexive.is_empty()
    }

    /// Which partners Eq with `s₁ ↦ t₁` can have as a new premise's equality, as
    /// [`Eqs::admits_parts`] decides them under [`Eqs::query_forms_only`].
    fn partners(&self, full_scan: bool, s1: RTerm, t1: RTerm) -> Partners {
        use RTerm::*;
        if !self.query_forms_only(full_scan) {
            return Partners::Scan;
        }
        match (s1, t1, self.query) {
            (X, C(_), Some(me)) => Partners::QueryUnit(me),
            (X, C(_), None) | (C(_), X, None) => Partners::None,
            _ => Partners::Scan,
        }
    }

    /// Eq with `s₁ ↦ t₁`, which is `x ↦ u`, on the unit `me(x)` of the query context of
    /// `me`: the subsumer of a context other than the root unless `me` is `owl:Thing`, then
    /// each processed clause `→ me(x)` with its own fact flag, in the order the full scans
    /// take them.
    #[allow(clippy::too_many_arguments)]
    fn query_unit<S: Sink>(
        &self,
        st: &State,
        v: XLit,
        s1: RTerm,
        t1: RTerm,
        me: Ex,
        prem: &Side,
        found: &mut Found,
        guard: &mut Guard<'_, S>,
        sel: bool,
        gbody: bool,
    ) -> bool {
        let v2 = XLit::Atom(me, RTerm::X);
        let mut made = Vec::new();
        let scan = Meter::checks();
        let mut sub_rem = 0usize;
        if !self.root
            && me != TOP
            && st.subs.contains(&me)
            && !(sel && !(self.is_local(v) || self.is_local(v2)))
        {
            if !self.rewrites(v2, s1, t1, &mut made, guard) {
                return false;
            }
            found.rule = shape("eq", s1, t1);
            if !self.push_parts(
                st,
                found,
                prem,
                &[],
                &[],
                None,
                &made,
                no_xy(v) && no_xy(v2),
                false,
                &scan,
                &mut sub_rem,
                guard,
            ) {
                return false;
            }
        }
        let Some(d) = dl(st) else { return true };
        if d.store.terms.is_none() {
            return true;
        }
        let unit = Lit::x(me);
        for i in d.store.with_x(me) {
            let s = &d.store.clauses[i as usize];
            if !s.c.body().is_empty() || !s.c.head().iter().all(|&l| l == unit) {
                continue;
            }
            let pure = no_xy(v) && no_xy(v2);
            if (sel || s.sel || (pure && (gbody || s.gbody)))
                && !(self.is_local(v) || self.is_local(v2))
            {
                continue;
            }
            made.clear();
            if !self.rewrites(v2, s1, t1, &mut made, guard) {
                return false;
            }
            found.rule = shape("eq", s1, t1);
            if !self.push_parts(
                st,
                found,
                prem,
                s.c.body(),
                s.c.head(),
                Some(unit),
                &made,
                pure,
                s.fact,
                &scan,
                &mut sub_rem,
                guard,
            ) {
                return false;
            }
        }
        true
    }

    /// Debug builds check [`Eqs::partners`] against the full scans' admission test: every
    /// subsumer and stored maximal literal that `admits_parts` takes for `s₁ ↦ t₁` must be
    /// the query unit the lookup takes.
    #[cfg(debug_assertions)]
    fn debug_partners(
        &self,
        st: &State,
        v: XLit,
        s1: RTerm,
        t1: RTerm,
        partners: Partners,
        lits: &Lits,
    ) {
        let unit = |me: Ex, v2: XLit, body: &[Lit], head: &[Lit]| {
            v2 == XLit::Atom(me, RTerm::X)
                && body.is_empty()
                && head.iter().all(|&l| l == Lit::x(me))
        };
        let taken = |v2: XLit, body: &[Lit], head: &[Lit]| match partners {
            Partners::QueryUnit(me) => unit(me, v2, body, head),
            _ => false,
        };
        if !self.root && s1 == RTerm::X {
            for &a in &st.subs {
                let v2 = XLit::Atom(a, RTerm::X);
                assert!(
                    a == TOP
                        || !self.admits_parts(s1, t1, v2, &[], &[], None)
                        || taken(v2, &[], &[]),
                    "item 1521: {v:?} admits the subsumer {v2:?} outside the lookup"
                );
            }
        }
        let Some(d) = dl(st) else { return };
        let Some(by) = d.store.terms.as_deref() else {
            return;
        };
        for &i in by.any.get(&s1).into_iter().flatten() {
            let s = &d.store.clauses[i as usize];
            if d.store.is_dead(i as usize) {
                continue;
            }
            for &l2 in d.store.maxima(i) {
                let v2 = self.view(lits, l2);
                assert!(
                    !self.admits_parts(s1, t1, v2, s.c.body(), s.c.head(), Some(l2))
                        || taken(v2, s.c.body(), s.c.head()),
                    "item 1521: {v:?} admits the stored {v2:?} of clause {i} outside the lookup"
                );
            }
        }
    }

    /// Whether no stored equality with x on one side can rewrite the literal `v` of `prem`
    /// when no live clause holds `x ≈ f(u)`, as [`ByTerm::x_succ_eqs`] counts them. The
    /// others are `x ≈ u`, which then rewrites only the unit of a query context's core atom,
    /// and `x ≈ y` and `x ≈ f(x)`, which never rewrite x.
    ///
    /// [`ByTerm::x_succ_eqs`]: super::dl_clause::ByTerm::x_succ_eqs
    fn x_equalities_dead(&self, full_scan: bool, v: XLit, prem: &Side) -> bool {
        self.query_forms_only(full_scan)
            && !self.query.is_some_and(|me| {
                prem.0.is_empty() && prem.1.is_empty() && v == XLit::Atom(me, RTerm::X)
            })
    }

    /// For B(u), return u when rewriting it to x would put a known unit B(x)
    /// in the head. Derive removes a denied atom or bottom before it checks
    /// the units, so those atoms still take the ordinary path.
    fn known_atom_constant(st: &State, v: XLit) -> Option<RTerm> {
        let XLit::Atom(b, u @ RTerm::C(_)) = v else {
            return None;
        };
        (b != BOTTOM
            && st.subs.contains(&b)
            && dl(st).is_none_or(|x| x.neg.binary_search(&b).is_err()))
        .then_some(u)
    }

    /// The literals `v` rewrites to with `s₁ ↦ t₁`, one for each position the rule allows.
    /// Returns `false` if literal admission failed.
    fn rewrites<S: Sink>(
        &self,
        v: XLit,
        s1: RTerm,
        t1: RTerm,
        out: &mut Vec<Made>,
        guard: &mut Guard<'_, S>,
    ) -> bool {
        use RTerm::*;
        // a constant everywhere in the side, inside f(u) too, in every context
        let everywhere = matches!(s1, C(_));
        let sub = |t: RTerm| -> RTerm {
            match (t, s1, t1) {
                _ if t == s1 => t1,
                (Fc(e, u), C(w), C(z)) if everywhere && u == w => Fc(e, z),
                _ => t,
            }
        };
        let holds =
            |t: RTerm| t == s1 || everywhere && matches!((t, s1), (Fc(_, u), C(w)) if u == w);
        // an occurrence that is x needs a side without successor terms and y
        let plain = |ts: &[RTerm]| ts.iter().all(|t| matches!(t, X | C(_)));
        match v {
            XLit::Atom(b, a) => {
                if holds(a) && (s1 != X || plain(&[a])) {
                    let Some(m) = self.lit(guard, XLit::Atom(b, sub(a))) else {
                        return false;
                    };
                    out.push(m);
                }
            }
            XLit::Role(r, a, b) => {
                if s1 == X && !plain(&[a, b]) {
                    return true;
                }
                if everywhere {
                    if holds(a) || holds(b) {
                        let Some(m) = self.lit(guard, XLit::Role(r, sub(a), sub(b))) else {
                            return false;
                        };
                        out.push(m);
                    }
                    return true;
                }
                if a == s1 {
                    let Some(m) = self.lit(guard, XLit::Role(r, t1, b)) else {
                        return false;
                    };
                    out.push(m);
                }
                if b == s1 {
                    let Some(m) = self.lit(guard, XLit::Role(r, a, t1)) else {
                        return false;
                    };
                    out.push(m);
                }
            }
            XLit::Eq(a, b) | XLit::Ne(a, b) => {
                let make = |s: RTerm, t: RTerm| match v {
                    XLit::Eq(..) => XLit::Eq(s, t),
                    _ => XLit::Ne(s, t),
                };
                // the side s₂ with t₂ not above it
                for (s2, t2) in [(a, b), (b, a)] {
                    if Rooted::a_gt(t2, s2) || !holds(s2) {
                        continue;
                    }
                    if s1 == X && !plain(&[s2]) {
                        continue;
                    }
                    let Some(m) = self.lit(guard, make(sub(s2), t2)) else {
                        return false;
                    };
                    out.push(m);
                    if a == b {
                        break;
                    }
                }
            }
        }
        true
    }

    /// The rules on a new premise `prem` whose maximal literal is `l`: as an equality it
    /// rewrites the premises that mention its side and factors with its own head, and as
    /// any literal it is rewritten by the stored equalities of its terms. A fully selected
    /// premise (`sel`) takes only local inferences ([`super::dl_rules::local`]); a premise
    /// cut only by `gbody` (item 1250) is blocked from purely `no_xy` Eq and Factor pairs
    /// while remaining eligible for mixed non-local pairs.
    #[allow(clippy::too_many_arguments)]
    pub fn on_max<S: Sink>(
        &self,
        st: &State,
        l: Lit,
        prem: &Side,
        found: &mut Found,
        guard: &mut Guard<'_, S>,
        sel: bool,
        gbody: bool,
    ) -> bool {
        found.rule = "eqmax";
        let v = self.view(&guard.dl().lits, l);
        let opposite = match v {
            XLit::Eq(x @ RTerm::X, u @ RTerm::C(_)) => Some(XLit::Ne(x, u)),
            XLit::Ne(x @ RTerm::X, u @ RTerm::C(_)) => Some(XLit::Eq(x, u)),
            _ => None,
        };
        if let Some(opposite) = opposite
            && !self.root
            && self.dx.root.is_some()
            && self.query.is_none()
            && super::dl_rules::select_ground()
            && !self.resolve_opposite(st, opposite, prem, found, guard)
        {
            return false;
        }
        let diagonals = !self.ix.selfs.is_empty();
        let mut made = Vec::new();
        if let XLit::Eq(a, b) = v {
            for (s1, t1) in [(a, b), (b, a)] {
                if Rooted::a_gt(t1, s1) {
                    continue;
                }
                // Factor has no exclusions of x ≈ y and y ≈ u, which only Eq has.
                // Preserve full selection's asymmetry (testing locality on the maximal
                // equality `v` alone) while checking `gbody` per pair inside `factor`.
                if (!sel || self.is_local(v)) && !self.factor(prem, l, s1, t1, found, guard, gbody)
                {
                    return false;
                }
                found.rule = "eq";
                if !Eqs::orients(s1, t1) {
                    continue;
                }
                let partners = self.partners(guard.dl().full_eq_scan, s1, t1);
                #[cfg(debug_assertions)]
                if partners != Partners::Scan {
                    self.debug_partners(st, v, s1, t1, partners, &guard.dl().lits);
                }
                match partners {
                    Partners::Scan => {}
                    Partners::None => continue,
                    Partners::QueryUnit(me) => {
                        if !self.query_unit(st, v, s1, t1, me, prem, found, guard, sel, gbody) {
                            return false;
                        }
                        continue;
                    }
                }
                // Targets read `st` immutably while `guard` may admit literals and `Found::one`.
                let mut sub_rem = 0usize;
                let ok = if !self.root {
                    match s1 {
                        RTerm::X => {
                            let mut ok = true;
                            let scan = Meter::checks();
                            for &a in &st.subs {
                                if diagonals && !scan.read(1, guard) {
                                    ok = false;
                                    break;
                                }
                                if a != TOP {
                                    let v2 = XLit::Atom(a, RTerm::X);
                                    if (v2 == v && prem.0.is_empty() && prem.1.is_empty())
                                        || !self.admits_parts(s1, t1, v2, &[], &[], None)
                                        || (sel && !(self.is_local(v) || self.is_local(v2)))
                                    {
                                        continue;
                                    }
                                    made.clear();
                                    if !self.rewrites(v2, s1, t1, &mut made, guard) {
                                        ok = false;
                                        break;
                                    }
                                    found.rule = shape("eq", s1, t1);
                                    if !self.push_parts(
                                        st,
                                        found,
                                        prem,
                                        &[],
                                        &[],
                                        None,
                                        &made,
                                        no_xy(v) && no_xy(v2),
                                        false,
                                        &scan,
                                        &mut sub_rem,
                                        guard,
                                    ) {
                                        ok = false;
                                        break;
                                    }
                                }
                            }
                            ok
                        }
                        RTerm::Fx(e) => {
                            let mut us = Vec::new();
                            unit_lits(self, st, e, &mut us);
                            let mut ok = true;
                            let scan = Meter::checks();
                            for v2 in us {
                                if (v2 == v && prem.0.is_empty() && prem.1.is_empty())
                                    || !self.admits_parts(s1, t1, v2, &[], &[], None)
                                    || (sel && !(self.is_local(v) || self.is_local(v2)))
                                {
                                    continue;
                                }
                                made.clear();
                                if !self.rewrites(v2, s1, t1, &mut made, guard) {
                                    ok = false;
                                    break;
                                }
                                found.rule = shape("eq", s1, t1);
                                if !self.push_parts(
                                    st,
                                    found,
                                    prem,
                                    &[],
                                    &[],
                                    None,
                                    &made,
                                    no_xy(v) && no_xy(v2),
                                    false,
                                    &scan,
                                    &mut sub_rem,
                                    guard,
                                ) {
                                    ok = false;
                                    break;
                                }
                            }
                            ok
                        }
                        _ => true,
                    }
                } else {
                    true
                };
                if !ok {
                    return false;
                }
                if let Some(d) = dl(st)
                    && let Some(by) = d.store.terms.as_deref()
                {
                    let skip_known = guard.dl().skip_known_eq_atoms
                        && self.query.is_some()
                        && matches!((s1, t1), (RTerm::C(_), RTerm::X));
                    let poll_pairs = skip_known
                        || !self.dx.irreflexive.is_empty()
                            && matches!((s1, t1), (RTerm::X, RTerm::C(_)));
                    // These scans can skip every candidate without admitting a literal.
                    let scan = Meter::checks();
                    let poll_scan = poll_pairs || diagonals;
                    if poll_scan && guard.stopped() {
                        return false;
                    }
                    for &i in by.any.get(&s1).into_iter().flatten() {
                        if poll_scan && !scan.read(1, guard) {
                            return false;
                        }
                        let s = &d.store.clauses[i as usize];
                        if d.store.is_dead(i as usize) {
                            continue;
                        }
                        for &l2 in d.store.maxima(i) {
                            if poll_scan && !scan.read(1, guard) {
                                return false;
                            }
                            let v2 = self.view(&guard.dl().lits, l2);
                            let clash = self.irreflexive_pair(s1, t1, v2);
                            if (skip_known && Self::known_atom_constant(st, v2) == Some(s1))
                                || (v2 == v && side_eq(prem, s.c.body(), s.c.head(), Some(l2)))
                                || (!clash
                                    && !self.admits_parts(
                                        s1,
                                        t1,
                                        v2,
                                        s.c.body(),
                                        s.c.head(),
                                        Some(l2),
                                    ))
                            {
                                continue;
                            }
                            let pure = no_xy(v) && no_xy(v2);
                            if (sel || s.sel || (pure && (gbody || s.gbody)))
                                && !(self.is_local(v) || self.is_local(v2))
                            {
                                let Some(d1) =
                                    self.has_dominated_local(&scan, &*guard, v, &prem.1, None)
                                else {
                                    return false;
                                };
                                let dom = if d1 {
                                    true
                                } else {
                                    let Some(d2) = self.has_dominated_local(
                                        &scan,
                                        &*guard,
                                        v2,
                                        s.c.head(),
                                        Some(l2),
                                    ) else {
                                        return false;
                                    };
                                    d2
                                };
                                if !dom {
                                    continue;
                                }
                            }
                            let result = if clash {
                                found.rule = "irreflexive";
                                &[Made::False][..]
                            } else {
                                made.clear();
                                if !self.rewrites(v2, s1, t1, &mut made, guard) {
                                    return false;
                                }
                                found.rule = shape("eq", s1, t1);
                                &made
                            };
                            if !self.push_parts(
                                st,
                                found,
                                prem,
                                s.c.body(),
                                s.c.head(),
                                Some(l2),
                                result,
                                pure,
                                s.fact,
                                &scan,
                                &mut sub_rem,
                                guard,
                            ) {
                                return false;
                            }
                        }
                    }
                }
            }
        }
        self.into(st, v, prem, found, guard, sel, gbody)
    }

    /// A new premise in place `prem` of `v`, a unit of a context other than the root: the
    /// stored equalities of its terms rewrite it.
    pub fn on_unit<S: Sink>(
        &self,
        st: &State,
        v: XLit,
        found: &mut Found,
        guard: &mut Guard<'_, S>,
    ) -> bool {
        found.rule = "equnit";
        self.into(st, v, &unit(), found, guard, false, false)
    }

    /// The stored equalities whose side is a term of `v` rewrite `prem`'s `v`.
    #[allow(clippy::too_many_arguments)]
    fn into<S: Sink>(
        &self,
        st: &State,
        v: XLit,
        prem: &Side,
        found: &mut Found,
        guard: &mut Guard<'_, S>,
        sel: bool,
        gbody: bool,
    ) -> bool {
        found.rule = "eqinto";
        let Some(d) = dl(st) else { return true };
        let Some(by) = d.store.terms.as_deref() else {
            return true;
        };
        let known = if guard.dl().skip_known_eq_atoms && self.query.is_some() {
            Self::known_atom_constant(st, v)
        } else {
            None
        };
        let poll_pairs = known.is_some()
            || matches!(
                v,
                XLit::Role(r, RTerm::X, RTerm::C(_)) | XLit::Role(r, RTerm::C(_), RTerm::X)
                    if self.dx.is_irreflexive(r)
            );
        let scan = Meter::checks();
        let poll_scan = poll_pairs || !self.ix.selfs.is_empty();
        if poll_scan && guard.stopped() {
            return false;
        }
        let (ts, n) = terms_of(v);
        let mut seen = [RTerm::X; 4];
        let mut seen_len = 0usize;
        let mut made = Vec::new();
        let mut sub_rem = 0usize;
        for &t in &ts[..n] {
            let mut look = [t, RTerm::X];
            let mut look_len = 1usize;
            if let RTerm::Fc(_, u) = t {
                look[1] = RTerm::C(u);
                look_len = 2;
            }
            for &s1 in &look[..look_len] {
                if seen[..seen_len].contains(&s1) {
                    continue;
                }
                seen[seen_len] = s1;
                seen_len += 1;
                if s1 == RTerm::X
                    && known.is_none()
                    && by.x_succ_eqs == 0
                    && self.x_equalities_dead(guard.dl().full_eq_scan, v, prem)
                {
                    #[cfg(debug_assertions)]
                    for &i in by.eqs.get(&s1).into_iter().flatten() {
                        for &e in d
                            .store
                            .maxima(i)
                            .iter()
                            .filter(|_| !d.store.is_dead(i as usize))
                        {
                            if let XLit::Eq(a, b) = self.view(&guard.dl().lits, e)
                                && (a == s1 || b == s1)
                            {
                                let t1 = if a == s1 { b } else { a };
                                assert!(
                                    !Eqs::orients(s1, t1)
                                        || !self.admits_parts(s1, t1, v, &prem.0, &prem.1, None),
                                    "item 1521: the stored {a:?} ≈ {b:?} rewrites {v:?}"
                                );
                            }
                        }
                    }
                    continue;
                }
                let prune_subsumed = rooted_subsumed_active(self.ix, st, self.root, guard);
                let mut dead_t1 = [RTerm::X; 16];
                let mut dead_len = 0usize;
                for &i in by.eqs.get(&s1).into_iter().flatten() {
                    if poll_scan && !scan.read(1, guard) {
                        return false;
                    }
                    let s = &d.store.clauses[i as usize];
                    if d.store.is_dead(i as usize) {
                        continue;
                    }
                    for &e in d.store.maxima(i) {
                        if poll_scan && !scan.read(1, guard) {
                            return false;
                        }
                        let ve = self.view(&guard.dl().lits, e);
                        let XLit::Eq(a, b) = ve else {
                            continue;
                        };
                        let t1 = if a == s1 { b } else { a };
                        if (t1 == RTerm::X && known == Some(s1))
                            || (a != s1 && b != s1)
                            || !Eqs::orients(s1, t1)
                        {
                            continue;
                        }
                        if prune_subsumed && dead_t1[..dead_len].contains(&t1) {
                            if !scan.read(1, guard)
                                || !super::dl_rules::bill_subsumed_reads(
                                    self.root,
                                    1,
                                    guard,
                                    &mut sub_rem,
                                )
                            {
                                return false;
                            }
                            continue;
                        }
                        let clash = self.irreflexive_pair(s1, t1, v);
                        if !clash && !self.admits_parts(s1, t1, v, &prem.0, &prem.1, None) {
                            continue;
                        }
                        let pure = no_xy(ve) && no_xy(v);
                        if (sel || s.sel || (pure && (gbody || s.gbody)))
                            && !(self.is_local(v) || self.is_local(ve))
                        {
                            let Some(d1) =
                                self.has_dominated_local(&scan, &*guard, v, &prem.1, None)
                            else {
                                return false;
                            };
                            let dom = if d1 {
                                true
                            } else {
                                let Some(d2) = self.has_dominated_local(
                                    &scan,
                                    &*guard,
                                    ve,
                                    s.c.head(),
                                    Some(e),
                                ) else {
                                    return false;
                                };
                                d2
                            };
                            if !dom {
                                continue;
                            }
                        }
                        if ve == v && side_eq(prem, s.c.body(), s.c.head(), Some(e)) {
                            continue;
                        }
                        let result = if clash {
                            found.rule = "irreflexive";
                            &[Made::False][..]
                        } else {
                            made.clear();
                            if !self.rewrites(v, s1, t1, &mut made, guard) {
                                return false;
                            }
                            if prune_subsumed && !made.is_empty() {
                                let mut all_sub = true;
                                for &m in &made {
                                    let add = match m {
                                        Made::Lit(l) => Some(l),
                                        Made::False => None,
                                        Made::True => continue,
                                    };
                                    match self.parts_stably_subsumed(
                                        st,
                                        prem,
                                        &[],
                                        &[],
                                        None,
                                        add,
                                        guard,
                                        &scan,
                                        &mut sub_rem,
                                    ) {
                                        Some(true) => {}
                                        Some(false) => {
                                            all_sub = false;
                                            break;
                                        }
                                        None => return false,
                                    }
                                }
                                if all_sub {
                                    if dead_len < dead_t1.len() {
                                        dead_t1[dead_len] = t1;
                                        dead_len += 1;
                                    }
                                    continue;
                                }
                            }
                            found.rule = shape("eqinto", s1, t1);
                            &made
                        };
                        if !self.push_parts(
                            st,
                            found,
                            prem,
                            s.c.body(),
                            s.c.head(),
                            Some(e),
                            result,
                            pure,
                            s.fact,
                            &scan,
                            &mut sub_rem,
                            guard,
                        ) {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }

    /// A hidden stage pivot stays active for Eq. Delay further named Factor steps
    /// while a previous inequality remains in the head and can be discharged by Eq.
    fn defer_named_factor(&self, prem: &Side, l: Lit, s: RTerm, t: RTerm, lits: &Lits) -> bool {
        let RTerm::C(b) = t else { return false };
        if !(self.root || self.query.is_some())
            || !matches!(s, RTerm::X | RTerm::Fc(..))
            || !prem.0.is_empty()
            || prem.1.len() < 2
        {
            return false;
        }
        let inv = self.inv();
        let order = Rooted {
            ix: self.ix,
            lits,
            inv: &inv,
            ground_total: super::dl_clause::ground_total(),
            total_named: false,
        };
        let eq = order.view(l);
        order.factor_residue(&prem.1, b).is_some()
            && prem.1.iter().any(|&other| order.gt(order.view(other), eq))
    }

    /// Factor: `Γ → Δ ∨ s ≈ t₀ ∨ s ≈ t₁`, with `s ≈ t₁` maximal and read as `s ↦ t₁`,
    /// gives `Γ → Δ ∨ t₀ ≉ t₁ ∨ s ≈ t₁`.
    #[allow(clippy::too_many_arguments)]
    fn factor<S: Sink>(
        &self,
        prem: &Side,
        l: Lit,
        s: RTerm,
        t1: RTerm,
        found: &mut Found,
        guard: &mut Guard<'_, S>,
        gbody: bool,
    ) -> bool {
        found.rule = "factor";
        let deferred = self.defer_named_factor(prem, l, s, t1, &guard.dl().lits);
        for &o in &prem.1 {
            let XLit::Eq(a, b) = self.view(&guard.dl().lits, o) else {
                continue;
            };
            let t0 = if a == s {
                b
            } else if b == s {
                a
            } else {
                continue;
            };
            if deferred && matches!(t0, RTerm::C(_)) && t0 < t1 {
                continue;
            }
            let is_ground = no_xy(XLit::Eq(s, t1)) && no_xy(XLit::Eq(s, t0));
            if is_ground && gbody {
                continue;
            }
            let Some(ne_made) = self.lit(guard, XLit::Ne(t0, t1)) else {
                return false;
            };
            let ne_lit = match ne_made {
                Made::Lit(n) => Some(n),
                Made::False => None,
                Made::True => continue,
            };
            if is_ground
                && super::dl_root::restricted_parts(
                    &guard.dl().lits,
                    self.inv(),
                    &prem.0,
                    &[],
                    &[l],
                    &prem.1,
                    Some(o),
                    ne_lit,
                )
            {
                continue;
            }
            let h_len =
                prem.1.iter().filter(|&&m| m != o).count() + 1 + usize::from(ne_lit.is_some());
            let Some(bytes) = side_exact_bytes(prem.0.len(), h_len) else {
                guard.speculative_overflow();
                return false;
            };
            if !found.push_admitted(
                bytes,
                || {
                    let mut h = Vec::with_capacity(h_len);
                    h.extend(prem.1.iter().copied().filter(|&m| m != o));
                    h.push(l);
                    if let Some(n) = ne_lit {
                        h.push(n);
                    }
                    (prem.0.clone(), h)
                },
                guard,
            ) {
                return false;
            }
        }
        true
    }

    /// Whether the rewritings of this context leave out a rewritten literal that a live unit
    /// of its store holds, item 1406, and if so whether that unit must be one the root
    /// delivered. A context whose empty-body conclusions over constants go to the root as
    /// facts takes only such a unit, since the root then holds the unit and discards the
    /// fact. Counting runs keep every rewriting, since their derivation of an equality or
    /// inequality can strengthen a clause before the store reads it, and so does a context
    /// that is taking a root fact, whose unit may change the stored copy's provenance.
    fn held_units(&self, st: &State, on: bool) -> Option<bool> {
        if !on || self.dx.counting {
            return None;
        }
        let x = dl(st)?;
        if x.taking_fact || x.taking_root_id.is_some() {
            return None;
        }
        let promotes = !self.root && x.empty_core && x.neg.is_empty();
        Some(promotes)
    }

    /// Whether the store's derive keeps `l` in a conclusion's head unchanged: a literal other
    /// than an atom over x or y, and not an atom of owl:Nothing or owl:Thing, which derive
    /// removes or reads as true.
    fn unit_literal(&self, lits: &Lits, l: Lit) -> bool {
        use super::dl_clause::{X, XL, Y};
        if matches!(l.kind(), X | Y) {
            return false;
        }
        if l.kind() == XL {
            return !matches!(self.view(lits, l), XLit::Atom(a, _) if a == BOTTOM || a == TOP);
        }
        !matches!(l.kind(), super::dl_clause::F if l.atom() == BOTTOM || l.atom() == TOP)
    }

    /// Zero-allocation stack check of whether the merged conclusion of `prem`,
    /// `(part_body, part_head \ without)` and `add` is already stably subsumed by a live
    /// clause of `st`'s store (item 1435). Clauses wider than the stack buffer return
    /// `Some(false)` and are checked after admission in `drain`.
    #[allow(clippy::too_many_arguments)]
    fn parts_stably_subsumed<S: Sink>(
        &self,
        st: &State,
        prem: &Side,
        part_body: &[Lit],
        part_head: &[Lit],
        without: Option<Lit>,
        add: Option<Lit>,
        guard: &mut Guard<'_, S>,
        meter: &Meter,
        rem: &mut usize,
    ) -> Option<bool> {
        const MAX_B: usize = 16;
        const MAX_H: usize = 32;
        if !rooted_subsumed_active(self.ix, st, self.root, guard) {
            return Some(false);
        }
        let b_len = prem.0.len().saturating_add(part_body.len());
        let h_len = prem
            .1
            .len()
            .saturating_add(part_head.len())
            .saturating_add(usize::from(add.is_some()));
        if b_len > MAX_B || h_len > MAX_H {
            return Some(false);
        }
        let mut b = [Lit::x(0); MAX_B];
        let mut nb = 0usize;
        for &l in prem.0.iter().chain(part_body.iter()) {
            b[nb] = l;
            nb += 1;
        }
        let nb = sort_dedup_slice(&mut b[..nb]);
        let mut h = [Lit::x(0); MAX_H];
        let mut nh = 0usize;
        for &l in &prem.1 {
            h[nh] = l;
            nh += 1;
        }
        for &l in part_head {
            if Some(l) != without {
                h[nh] = l;
                nh += 1;
            }
        }
        if let Some(l) = add {
            h[nh] = l;
            nh += 1;
        }
        let nh = sort_dedup_slice(&mut h[..nh]);
        stably_subsumed_with(
            self.ix,
            st,
            self.root,
            &b[..nb],
            &h[..nh],
            guard,
            meter,
            rem,
        )
    }

    /// The conclusions of rewriting with `prem` and borrowed `(part_body, part_head, without)`,
    /// one for each literal made: a false literal leaves the clause without it, and a true
    /// one makes no conclusion. The restriction on ground inferences applies when `ground`,
    /// and unit-only root-fact suppression applies when both premises are certified root units.
    #[allow(clippy::too_many_arguments)]
    fn push_parts<S: Sink>(
        &self,
        st: &State,
        found: &mut Found,
        prem: &Side,
        part_body: &[Lit],
        part_head: &[Lit],
        without: Option<Lit>,
        made: &[Made],
        ground: bool,
        fact: bool,
        scan: &Meter,
        sub_rem: &mut usize,
        guard: &mut Guard<'_, S>,
    ) -> bool {
        let given_fact = !self.root && fact && dl(st).is_some_and(|x| x.given_fact);
        let units = self.held_units(st, guard.dl().eq_units);
        // a left-out rewriting reaches no admission, so its scan polls the bounds here
        for &m in made {
            let add = match m {
                Made::Lit(l) => Some(l),
                Made::False => None,
                Made::True => continue,
            };
            let lits = &guard.dl().lits;
            if ground
                && super::dl_root::restricted_parts(
                    lits,
                    self.inv(),
                    &prem.0,
                    part_body,
                    &prem.1,
                    part_head,
                    without,
                    add,
                )
            {
                continue;
            }
            if given_fact
                && super::dl_root::routable_unit_parts(
                    self.ix, st, lits, &prem.0, part_body, &prem.1, part_head, without, add,
                )
            {
                if super::dl_rules::tracing() {
                    super::dl_root::trace_shared_parts(
                        self.ix, st, lits, found.rule, &prem.0, part_body, &prem.1, part_head,
                        without, add,
                    );
                }
                continue;
            }
            if let (Some(need_fact), Some(l), Some(x)) = (units, add, dl(st))
                && self.unit_literal(&guard.dl().lits, l)
                && x.store.holds_unit(l, need_fact)
            {
                if !scan.read(1, guard) {
                    return false;
                }
                continue;
            }
            match self.parts_stably_subsumed(
                st, prem, part_body, part_head, without, add, guard, scan, sub_rem,
            ) {
                Some(true) => continue,
                Some(false) => {}
                None => return false,
            }
            if matches!(m, Made::False) {
                let meter = Meter::checks();
                let Some(bytes) =
                    side_parts_bytes_read(&meter, guard, prem, part_body, part_head, without, add)
                else {
                    return false;
                };
                let Some(bytes) = bytes else {
                    guard.speculative_overflow();
                    return false;
                };
                if !found.try_push_admitted(
                    bytes,
                    |out| merge_parts_read(&meter, out, prem, part_body, part_head, without, add),
                    guard,
                ) {
                    return false;
                }
                continue;
            }
            let Some(bytes) = side_parts_bytes(prem, part_body, part_head, without, add) else {
                guard.speculative_overflow();
                return false;
            };
            if !found.push_admitted(
                bytes,
                || merge_parts(prem, part_body, part_head, without, add),
                guard,
            ) {
                return false;
            }
        }
        true
    }
}

/// Sorts `buf` in place and compacts adjacent duplicates, returning the unique length.
fn sort_dedup_slice(buf: &mut [Lit]) -> usize {
    if buf.len() <= 1 {
        return buf.len();
    }
    buf.sort_unstable();
    let mut w = 1;
    for r in 1..buf.len() {
        if buf[r] != buf[w - 1] {
            buf[w] = buf[r];
            w += 1;
        }
    }
    w
}

/// The literals over `f_e(x)` that a unit existential restriction e holds, its role and its
/// successor's core, in general form.
fn unit_lits(q: &Eqs<'_>, st: &State, e: Ex, out: &mut Vec<XLit>) {
    out.clear();
    if !st.subs.contains(&e) {
        return;
    }
    let f = RTerm::Fx(e);
    if let super::index::Node::Exist(r, _) = q.ix.head(e).node {
        out.push(XLit::Role(r, RTerm::X, f).canon(q.inv()));
    }
    for &a in q.dx.core(e) {
        if a != TOP {
            out.push(XLit::Atom(a, f));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_denied_or_bottom_atom_cannot_discard_an_equality_conclusion() {
        let mut st = State::default();
        let b = 12;
        let u = RTerm::C(0);
        let target = XLit::Atom(b, u);
        assert_eq!(Eqs::known_atom_constant(&st, target), None);
        st.subs.insert(b);
        assert_eq!(Eqs::known_atom_constant(&st, target), Some(u));
        super::super::dl_rules::ds(&mut st).neg.push(b);
        assert_eq!(Eqs::known_atom_constant(&st, target), None);
        st.subs.insert(BOTTOM);
        assert_eq!(Eqs::known_atom_constant(&st, XLit::Atom(BOTTOM, u)), None);
    }
}

//! The demand transformation of a compiled rule program (spec F17 §3): magic sets over
//! triples, after Bancilhon, Maier, Sagiv and Ullman (1986) and Beeri and Ramakrishnan
//! (1991).
//!
//! Every atom is a pattern over the one ternary relation of triples. A demand on it is a
//! [`Key`]: which of subject and object are bound, and whether the predicate is a
//! constant, a value bound at run time, or free. A key with a constant predicate splits
//! the relation by that predicate, so `?x rdf:type ex:Person` is the predicate `rdf:type`
//! with the object bound, and its magic facts hold the classes asked for.
//!
//! For each key the transformation makes, from every rule whose head can give a fact of
//! that key, an adorned copy whose body starts with the key's magic atom over the head's
//! terms. Walking the copy's body in the order the rule planner would take with the head's
//! bound variables bound first (sideways information passing), it makes for each body atom
//! that some head can give a magic rule: the atom's demand follows from the copy's magic
//! atom and the atoms and builtins before it. The atom's key joins the work list.
//!
//! Magic facts are triples whose predicate is a blank node local to the run, so the
//! semi-naive engine evaluates the program unchanged and the facts never pass
//! [`Terms::valid`]. A magic fact holds at most two values: a key whose predicate is a
//! value bound at run time with subject and object bound too keeps the subject and the
//! predicate, which asks for more facts than needed and never fewer.
//!
//! A rule whose head has a variable predicate answers a key with a constant predicate
//! through a copy with that variable replaced by the constant.
//!
//! A key may also say that only facts whose subject and object differ are asked for: a
//! body atom whose rule has `notEqual` on its subject and object, or whose rule would
//! only restate one of its own body facts when the atom's fact is reflexive, as in a
//! transitivity rule. Rules whose head can only give reflexive facts, such as
//! `(?c rdfs:subClassOf ?c)`, do not answer such a key, which keeps the reflexive schema
//! rules of RDFS and OWL 2 RL from asking whether every class has an instance.
//!
//! Equality is a lower stage of its own (spec F17 §3.5). When rules derive `owl:sameAs`
//! and read it, the stage evaluates `owl:sameAs` with the free adornment to its fixpoint
//! first, and the stages above read its facts as stored ones: their `owl:sameAs` atoms ask
//! for nothing and the rules that derive `owl:sameAs` are left out of them. Without it,
//! every value a query touches would ask what it equals, and the `eq-rep-*` rules would
//! ask for every fact of every value.
//!
//! `noValue` reads facts that must be complete before the rule runs. The pattern it reads,
//! with its constants bound and its variables free, is a demand of a lower stage with
//! magic predicates of its own, evaluated to its fixpoint first. A program whose stages
//! do not end is not stratified and is refused.

use crate::budget::{Budget, BudgetFailure, Held};
use crate::builtins::{BuiltinKind, HeadAction};
use crate::engine::{Atom, CBuiltin, CHead, CRule, Slot, Step};
use crate::graph::Triple;
use crate::terms::Terms;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::id::Id;
use sparkles_incremental::footprint::Resolved as FootprintResolved;
use std::collections::VecDeque;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// The most rules a demand program may have, over all its stages. A program past it is
/// refused, since its evaluation would plan that many rules in every iteration.
pub(crate) const MAX_RULES: usize = 50_000;

/// How a key binds the predicate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum KeyP {
    Free,
    /// a value bound at run time, held in the magic fact
    Bound,
    /// a constant of the program or the query
    Const(u64),
}

/// A demand: which positions of the facts asked for are bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Key {
    pub s: bool,
    pub p: KeyP,
    pub o: bool,
    /// only facts whose subject and object differ are asked for
    pub neq: bool,
    /// the class of an `rdf:type` key whose object is a constant (spec F17 §3.2)
    pub class: Option<u64>,
    /// the constant subject and object of a `noValue` pattern a lower stage completes:
    /// a head with another constant there cannot give its facts
    pub fixed: [Option<u64>; 2],
    /// the bound columns of the tail of a relation of arity three or more (item 1102),
    /// bit `j` for column `j + 1`: the magic fact holds their values after the first
    /// column's
    pub tail: u32,
    /// constant columns of such a tail, `(j, c)` for column `j + 1`, which split the key
    /// as a class splits a type key: a head with another constant there cannot give its
    /// facts, and a head with a variable there is specialized to the constant
    pub tail_fixed: [Option<(u8, u64)>; 2],
}

impl Key {
    pub fn new(s: bool, p: KeyP, o: bool) -> Key {
        // a magic fact holds two values: subject and predicate, when it would need three
        let o = o && !(s && p == KeyP::Bound);
        Key {
            s,
            p,
            o,
            neq: false,
            class: None,
            fixed: [None; 2],
            tail: 0,
            tail_fixed: [None; 2],
        }
    }

    /// The key with the tail columns `vars` of bound variables bound too. A magic fact
    /// holds two values, so with the first column bound only the first of `vars` is
    /// kept, and without it the first two, which asks for more facts than needed and
    /// never fewer.
    fn with_tail(self, mut vars: u32) -> Key {
        let mut room = if self.s { 1 } else { 2 };
        let mut out = 0;
        while vars != 0 && room > 0 {
            let low = vars.isolate_lowest_one();
            out |= low;
            vars &= !low;
            room -= 1;
        }
        Key { tail: out, ..self }
    }

    fn with_neq(self, neq: bool) -> Key {
        Key { neq, ..self }
    }

    /// The key split by the class `c` it asks the instances of.
    pub fn with_class(self, c: u64) -> Key {
        Key {
            o: true,
            class: Some(c),
            ..self
        }
    }

    /// The adornment, `b` for a bound position and `f` for a free one, in the order
    /// subject, predicate, object (a constant predicate counts as bound).
    pub fn adornment(&self) -> String {
        let c = |b: bool| if b { 'b' } else { 'f' };
        let mut a: String = [c(self.s), c(self.p != KeyP::Free), c(self.o)]
            .into_iter()
            .collect();
        if self.tail != 0 || self.tail_fixed[0].is_some() {
            // the tail's columns, after the lowered atom's three positions: `c` for a
            // constant that splits the key
            a.push(':');
            let fixed = |j: u32| {
                self.tail_fixed
                    .iter()
                    .flatten()
                    .any(|&(f, _)| f as u32 == j)
            };
            let width = self
                .tail_fixed
                .iter()
                .flatten()
                .map(|&(j, _)| j as u32 + 1)
                .chain([32 - self.tail.leading_zeros()])
                .max()
                .unwrap_or(0);
            a.extend((0..width).map(|j| {
                if fixed(j) {
                    'c'
                } else {
                    c(self.tail >> j & 1 == 1)
                }
            }));
        }
        a
    }
}

/// The key of a pattern whose positions `bound` says are bound: constants, and variables
/// bound before it. An `rdf:type` pattern with a constant class is split by the class.
/// `tail` holds the tail's columns of a lowered relation atom of arity three or more,
/// whose bound columns the key binds too (item 1102).
fn key_of(a: &Atom, tail: &[Slot], bound: &[bool], rdf_type: u64) -> Key {
    let b = |s: Slot| match s {
        Slot::Const(_) => true,
        Slot::Var(v) => bound[v],
        Slot::Any => false,
    };
    let p = match a.p {
        Slot::Const(c) => KeyP::Const(c),
        Slot::Var(v) if bound[v] => KeyP::Bound,
        _ => KeyP::Free,
    };
    let k = Key::new(b(a.s), p, b(a.o));
    #[cfg(test)]
    let tail = if FIRST_COLUMN_ONLY.with(std::cell::Cell::get) {
        &[]
    } else {
        tail
    };
    if !tail.is_empty() {
        // the bound variables' columns go in the magic fact, and the first two constant
        // columns split the key, so neither takes the other's place
        let vars = tail
            .iter()
            .take(32)
            .enumerate()
            .filter(|(_, s)| matches!(s, Slot::Var(v) if bound[*v]))
            .fold(0u32, |m, (j, _)| m | 1 << j);
        let mut k = k.with_tail(vars);
        let consts = tail
            .iter()
            .take(255)
            .enumerate()
            .filter_map(|(j, s)| match s {
                Slot::Const(c) => Some((j as u8, *c)),
                _ => None,
            });
        for (slot, c) in k.tail_fixed.iter_mut().zip(consts) {
            *slot = Some(c);
        }
        return k;
    }
    match (a.p, a.o) {
        (Slot::Const(t), Slot::Const(c)) if t == rdf_type => k.with_class(c),
        _ => k,
    }
}

#[cfg(test)]
thread_local! {
    /// Demands bind only the first column of a relation of arity three or more, as before
    /// item 1102, so a test can compare the two.
    pub(crate) static FIRST_COLUMN_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The columns of the tail of the lowered relation atom whose tail handle is `h`, which a
/// builtin of `kind` of `r` decodes (`RelTail`, for a body atom) or interns (`RelTuple`,
/// for a head), or none when the atom has no tail.
fn tail_slots(r: &CRule, p: Slot, h: Slot, kind: BuiltinKind) -> &[Slot] {
    if !is_key(p) || !matches!(h, Slot::Var(_)) {
        return &[];
    }
    r.builtins
        .iter()
        .find(|b| b.kind == kind && b.args.len() > 2 && b.args[0] == h && b.args[1] == p)
        .map_or(&[], |b| &b.args[2..])
}

/// Whether body atom `i` of `body` needs only facts whose subject and object differ: the
/// rule tests `notEqual` on them, or with the object equal to the subject the head of the
/// copy (`heads`) is another body atom, so the instance restates a fact it matched.
fn irreflexive(body: &CRule, i: usize, heads: &[CHead]) -> bool {
    let a = &body.atoms[i];
    let (x, y) = (a.s, a.o);
    // the variable that equal subject and object would replace, and its replacement
    let (from, to) = match (x, y) {
        _ if x == y => return false,
        (_, Slot::Var(v)) if x != Slot::Any => (v, x),
        (Slot::Var(v), _) if y != Slot::Any => (v, y),
        (Slot::Const(_), Slot::Const(_)) => return false,
        _ => return false,
    };
    let pair = [x, y];
    if body.builtins.iter().any(|b| {
        b.kind == BuiltinKind::NotEqual
            && b.args.len() == 2
            && pair.contains(&b.args[0])
            && pair.contains(&b.args[1])
            && b.args[0] != b.args[1]
    }) {
        return true;
    }
    let [CHead::Triple(hs, hp, ho)] = heads else {
        return false;
    };
    let f = |s: Slot| if s == Slot::Var(from) { to } else { s };
    let head = (f(*hs), f(*hp), f(*ho));
    body.atoms
        .iter()
        .enumerate()
        .any(|(j, b)| j != i && (f(b.s), f(b.p), f(b.o)) == head)
}

/// Whether a head can only give facts whose subject and object are the same.
fn reflexive_head(hs: (Slot, Slot, Slot)) -> bool {
    match (hs.0, hs.2) {
        (Slot::Var(a), Slot::Var(b)) => a == b,
        (Slot::Const(a), Slot::Const(b)) => a == b,
        _ => false,
    }
}

/// The terms a rule head gives: a triple's, or for a head action the positions it fixes
/// (`Any` where it puts the members of a list).
pub(crate) fn head_slots(h: &CHead) -> (Slot, Slot, Slot) {
    match h {
        CHead::Triple(s, p, o) => (*s, *p, *o),
        CHead::Action(HeadAction::ListMapAsSubject, a) => (Slot::Any, a[1], a[2]),
        CHead::Action(HeadAction::ListMapAsObject, a) => (a[0], a[1], Slot::Any),
    }
}

/// Whether `s` is the key of a declared relation (item 839), the predicate of a lowered
/// relation atom.
fn is_key(s: Slot) -> bool {
    matches!(s, Slot::Const(c) if crate::ir::lower::is_key(c))
}

/// Whether a fact that the head gives can match the pattern. A relation's key never
/// unifies with a predicate that is not a constant, either way: an atom with a variable
/// predicate does not read relation facts ([`crate::graph::Graph::is_hidden`]), so a head
/// with a variable predicate, whose instances come from such atoms, never gives one.
fn unifies(a: (Slot, Slot, Slot), h: (Slot, Slot, Slot)) -> bool {
    let one = |x: Slot, y: Slot| !matches!((x, y), (Slot::Const(c), Slot::Const(d)) if c != d);
    let constant = |s: Slot| matches!(s, Slot::Const(_));
    if (is_key(a.1) && !constant(h.1)) || (is_key(h.1) && !constant(a.1)) {
        return false;
    }
    one(a.0, h.0) && one(a.1, h.1) && one(a.2, h.2)
}

/// Whether builtin `kind` is a negation that reads facts which must be complete before
/// its rule runs: `noValue`, and the negated atom of a lowered program (`RelAbsent`).
pub(crate) fn negates(kind: BuiltinKind) -> bool {
    matches!(kind, BuiltinKind::NoValue | BuiltinKind::RelAbsent)
}

/// The pattern a negation reads (see [`negates`]): a `noValue`'s first three arguments,
/// and for a `RelAbsent` its lowered atom, whose object is the handle of its tail when it
/// has more than three arguments, which no constant names.
pub(crate) fn negated_pattern(b: &CBuiltin) -> (Slot, Slot, Slot) {
    let arg = |k: usize| b.args.get(k).copied().unwrap_or(Slot::Any);
    match b.kind {
        BuiltinKind::RelAbsent if b.args.len() > 3 => (arg(0), arg(1), Slot::Any),
        _ => (arg(0), arg(1), arg(2)),
    }
}

/// Whether rules can give facts that match the pattern `a`.
pub(crate) fn intensional(rules: &[CRule], a: (Slot, Slot, Slot)) -> bool {
    rules
        .iter()
        .flat_map(|r| r.head.iter())
        .any(|h| unifies(a, head_slots(h)))
}

/// The rules whose facts a pattern may read, through the rules whose heads give facts of
/// what their bodies read: the dependency cone of a demand before its program is made, as
/// the indices of the rules in the order the walk found them. A body reads its atoms, the
/// pattern a `noValue` tests, the lists that list builtins and head actions walk, and the
/// facts a `listForAll` tests.
pub(crate) fn cone_indices(rules: &[CRule], terms: &Terms, a: (Slot, Slot, Slot)) -> Vec<usize> {
    let mut seen = vec![false; rules.len()];
    let mut todo = vec![a];
    let mut out = Vec::new();
    // `unifies` tells only constants apart, so a pattern asked before can match no rule
    // that is not already seen, and the rule set is not scanned for it again
    let wild = |s: Slot| {
        if matches!(s, Slot::Const(_)) {
            s
        } else {
            Slot::Any
        }
    };
    let mut asked: FxHashSet<(Slot, Slot, Slot)> = FxHashSet::default();
    while let Some(p) = todo.pop() {
        if out.len() == rules.len() || !asked.insert((wild(p.0), wild(p.1), wild(p.2))) {
            continue;
        }
        for (i, r) in rules.iter().enumerate() {
            if !seen[i] && r.head.iter().any(|h| unifies(p, head_slots(h))) {
                seen[i] = true;
                out.push(i);
                todo.extend(r.atoms.iter().map(|b| (b.s, b.p, b.o)));
                for b in &r.builtins {
                    if negates(b.kind) {
                        todo.push(negated_pattern(b));
                    }
                    for read in list_reads(b.kind, &b.args, None) {
                        if let Read::Facts(s, p) = read {
                            todo.push((s, p, Slot::Any));
                        }
                    }
                }
                if reads_lists(r) {
                    for p in [terms.rdf_first, terms.rdf_rest] {
                        todo.push((Slot::Any, Slot::Const(p), Slot::Any));
                    }
                }
            }
        }
    }
    out
}

/// The statistics of the input graphs that [`estimate_cone`] reads.
pub(crate) trait ConeStats {
    /// The facts of predicate `p` and their distinct subjects and objects.
    fn predicate(&self, p: u64) -> (f64, f64, f64);
    /// The facts of the input graphs, their distinct subjects and their distinct
    /// predicates.
    fn totals(&self) -> (f64, f64, f64);
}

/// How deep [`estimate_cone`] follows the atoms that rules give.
const ESTIMATE_DEPTH: usize = 6;
/// The largest estimate, so that products do not overflow to infinity.
const ESTIMATE_CAP: f64 = 1e15;

/// The facts a derivation for the pattern `a` is estimated to produce, with the
/// positions `bound` bound (a constant of the pattern, or a seed), before the program is
/// made (spec F17 §4.3). The estimate walks the dependency cone from the pattern. For
/// each rule whose head gives the pattern, the body is joined in a greedy order, bound
/// positions first, and each atom multiplies the join by the facts it matches per
/// binding, from the statistics. The join's size counts as the facts the rule gives.
/// A body atom that rules give is estimated in turn, with the positions the join has
/// bound so far, once per rule and adornment, so recursion is counted once and the
/// walk ends. The free-adornment strata (`noValue` patterns, equality) are among the
/// atoms the cone reaches with no position bound.
pub(crate) fn estimate_cone(
    rules: &[CRule],
    a: (Slot, Slot, Slot),
    bound: [bool; 3],
    stats: &dyn ConeStats,
) -> f64 {
    let mut seen: FxHashSet<(usize, u8)> = FxHashSet::default();
    let (_, total) = estimate_pattern(rules, a, bound, stats, &mut seen, 0);
    if total.is_finite() {
        total.min(ESTIMATE_CAP)
    } else {
        ESTIMATE_CAP
    }
}

/// The facts of the pattern itself that the rules give per binding of its bound
/// positions, and every fact derived in its cone for them.
fn estimate_pattern(
    rules: &[CRule],
    a: (Slot, Slot, Slot),
    bound: [bool; 3],
    stats: &dyn ConeStats,
    seen: &mut FxHashSet<(usize, u8)>,
    depth: usize,
) -> (f64, f64) {
    if depth > ESTIMATE_DEPTH {
        return (0.0, 0.0);
    }
    let is_bound = |s: Slot, pos: usize| matches!(s, Slot::Const(_)) || bound[pos];
    let adornment =
        (is_bound(a.0, 0) as u8) | (is_bound(a.1, 1) as u8) << 1 | (is_bound(a.2, 2) as u8) << 2;
    let mut own = 0.0;
    let mut total = 0.0;
    for (i, r) in rules.iter().enumerate() {
        let Some(h) = r.head.iter().map(head_slots).find(|h| unifies(a, *h)) else {
            continue;
        };
        if !seen.insert((i, adornment)) {
            continue;
        }
        // the variables the head binds from the pattern's bound positions, and the
        // constants the pattern fixes in the body
        let mut vars = vec![false; r.nvars];
        let mut consts: FxHashMap<usize, u64> = FxHashMap::default();
        for (pos, hs) in [h.0, h.1, h.2].into_iter().enumerate() {
            let Slot::Var(v) = hs else { continue };
            let pattern = [a.0, a.1, a.2][pos];
            if let Slot::Const(c) = pattern {
                consts.insert(v, c);
            }
            if is_bound(pattern, pos) {
                vars[v] = true;
            }
        }
        let sub = |s: Slot| match s {
            Slot::Var(v) => consts.get(&v).map_or(s, |c| Slot::Const(*c)),
            s => s,
        };
        let mut left: Vec<Atom> = r
            .atoms
            .iter()
            .map(|b| Atom {
                s: sub(b.s),
                p: sub(b.p),
                o: sub(b.o),
            })
            .collect();
        let mut size = 1.0f64;
        while !left.is_empty() {
            let score = |b: &Atom| {
                let n = [b.s, b.p, b.o]
                    .iter()
                    .filter(|s| match s {
                        Slot::Const(_) => true,
                        Slot::Var(v) => vars.get(*v).copied().unwrap_or(false),
                        Slot::Any => false,
                    })
                    .count();
                (n, std::cmp::Reverse(atom_estimate(b, &vars, stats) as u64))
            };
            let k = (0..left.len())
                .max_by_key(|&k| score(&left[k]))
                .expect("atoms left");
            let b = left.remove(k);
            let mut per = atom_estimate(&b, &vars, stats);
            // an atom that rules give derives its facts for the join's bindings, and
            // the join reads the stored facts or the derived ones, whichever are more
            let slots = (b.s, b.p, b.o);
            if intensional(rules, slots) {
                let bound_now = [b.s, b.p, b.o].map(|s| match s {
                    Slot::Var(v) => vars.get(v).copied().unwrap_or(false),
                    Slot::Const(_) => true,
                    Slot::Any => false,
                });
                let (atom_own, atom_total) =
                    estimate_pattern(rules, slots, bound_now, stats, seen, depth + 1);
                total += (atom_total * size).min(ESTIMATE_CAP);
                per = per.max(atom_own);
            }
            size = (size * per).min(ESTIMATE_CAP);
            for s in [b.s, b.p, b.o] {
                if let Slot::Var(v) = s
                    && v < vars.len()
                {
                    vars[v] = true;
                }
            }
        }
        own += size;
        total += size;
        if total >= ESTIMATE_CAP {
            return (own.min(ESTIMATE_CAP), ESTIMATE_CAP);
        }
    }
    (own, total)
}

/// The stored facts an atom matches per binding of the variables `bound`, from the
/// statistics, as the demand transformation's own estimate does: a constant predicate
/// from its statistics, another by the facts per subject or per predicate of the store.
fn atom_estimate(b: &Atom, bound: &[bool], stats: &dyn ConeStats) -> f64 {
    let is = |s: Slot| match s {
        Slot::Const(_) => true,
        Slot::Var(v) => bound.get(v).copied().unwrap_or(false),
        Slot::Any => false,
    };
    let (sb, pb, ob) = (is(b.s), is(b.p), is(b.o));
    let (n, subjects, predicates) = stats.totals();
    let n = n.max(1.0);
    let fan = (n / subjects.max(1.0)).max(1.0);
    let per_p = (n / predicates.max(1.0)).max(1.0);
    match b.p {
        Slot::Const(p) => {
            let (cnt, ds, dos) = stats.predicate(p);
            match (sb, ob) {
                (true, true) => cnt.min(1.0),
                (true, false) => (cnt / ds.max(1.0)).min(cnt),
                (false, true) => (cnt / dos.max(1.0)).min(cnt),
                (false, false) => cnt,
            }
        }
        _ => match (sb, ob) {
            (true, true) => 1.0,
            (true, false) | (false, true) => {
                if pb {
                    fan
                } else {
                    fan * 4.0
                }
            }
            (false, false) => {
                if pb {
                    per_p
                } else {
                    n * 2.0
                }
            }
        },
    }
}

pub(crate) fn clone_builtin(b: &CBuiltin) -> CBuiltin {
    CBuiltin {
        origin: b.origin,
        kind: b.kind,
        args: b.args.clone(),
        inputs: b.inputs.clone(),
        outputs: b.outputs.clone(),
        regex: b.regex.clone(),
    }
}

pub(crate) fn clone_head(h: &CHead) -> CHead {
    match h {
        CHead::Triple(s, p, o) => CHead::Triple(*s, *p, *o),
        CHead::Action(a, args) => CHead::Action(*a, args.clone()),
    }
}

/// `r` with variable `v` replaced by the constant `c` everywhere. A builtin that bound
/// `v` then compares its output with `c`.
fn specialize(r: &CRule, v: usize, c: u64) -> CRule {
    let sub = |s: Slot| if s == Slot::Var(v) { Slot::Const(c) } else { s };
    CRule {
        name: r.name.clone(),
        nvars: r.nvars,
        atoms: r
            .atoms
            .iter()
            .map(|a| Atom {
                s: sub(a.s),
                p: sub(a.p),
                o: sub(a.o),
            })
            .collect(),
        builtins: r
            .builtins
            .iter()
            .map(|b| CBuiltin {
                origin: b.origin,
                kind: b.kind,
                args: b.args.iter().map(|&s| sub(s)).collect(),
                inputs: b.inputs.iter().copied().filter(|&x| x != v).collect(),
                outputs: b.outputs.iter().copied().filter(|&x| x != v).collect(),
                regex: b.regex.clone(),
            })
            .collect(),
        head: r
            .head
            .iter()
            .map(|h| match h {
                CHead::Triple(s, p, o) => CHead::Triple(sub(*s), sub(*p), sub(*o)),
                CHead::Action(a, args) => CHead::Action(*a, args.iter().map(|&s| sub(s)).collect()),
            })
            .collect(),
    }
}

/// One stage of a demand program: its rules and the magic predicates of its keys.
pub(crate) struct Stage {
    pub rules: Vec<CRule>,
    magic: FxHashMap<Key, u64>,
    /// the magic facts the stage starts from (the lower stages': `noValue` patterns)
    pub seeds: Vec<Triple>,
    /// evaluate the stage only when a fact with this predicate holds
    pub only_if: Option<u64>,
    /// an equality stage (spec F17 §3.5), which derives `owl:sameAs` with the free
    /// adornment whatever the query asks
    pub equality: bool,
}

impl Stage {
    pub fn magic(&self, k: &Key) -> Option<u64> {
        self.magic.get(k).copied()
    }

    /// Each key with its magic predicate.
    pub fn keys(&self) -> impl Iterator<Item = (&Key, u64)> {
        self.magic.iter().map(|(k, m)| (k, *m))
    }
}

/// A demand program: the query's stage first, then the lower stages that its `noValue`
/// builtins need, each evaluated before the one above it.
pub(crate) struct Program {
    pub stages: Vec<Stage>,
    /// every magic predicate of every stage
    pub magic_preds: FxHashSet<u64>,
    /// the value of the positions a magic fact does not hold
    pub dummy: u64,
    _compact_allocation: Option<Held>,
}

/// Root labels for a compact evaluation of the original positive rules. The
/// labels remain hidden, but no adorned rule copies need to consume them.
pub(crate) fn compact_roots(terms: &Terms, roots: &[Key]) -> Result<Program, BudgetFailure> {
    let bytes = roots
        .len()
        .saturating_mul(4 * (std::mem::size_of::<Key>() + std::mem::size_of::<u64>() + 16))
        .saturating_add(512);
    let allocation = Held::try_new(&terms.budget(), bytes)?;
    let dummy = terms.try_fresh_bnode()?;
    let mut magic = FxHashMap::default();
    let mut magic_preds = FxHashSet::default();
    for root in roots {
        if let std::collections::hash_map::Entry::Vacant(entry) = magic.entry(*root) {
            let predicate = terms.try_fresh_bnode()?;
            entry.insert(predicate);
            magic_preds.insert(predicate);
        }
    }
    Ok(Program {
        stages: vec![Stage {
            rules: Vec::new(),
            magic,
            seeds: Vec::new(),
            only_if: None,
            equality: false,
        }],
        magic_preds,
        dummy,
        _compact_allocation: Some(allocation),
    })
}

/// The magic fact of key `k` in a stage whose magic predicate is `m`, for the values
/// `s`, `p` and `o` of the positions the key binds (the others are ignored).
pub(crate) fn magic_fact(k: &Key, m: u64, dummy: u64, s: u64, p: u64, o: u64) -> Triple {
    let vals: Vec<u64> = match k.p {
        KeyP::Bound => [k.s.then_some(s), Some(p), k.o.then_some(o)]
            .into_iter()
            .flatten()
            .collect(),
        _ => [k.s.then_some(s), k.o.then_some(o)]
            .into_iter()
            .flatten()
            .collect(),
    };
    match (k.p, k.s, k.o) {
        // subject and object keep their places, so a magic atom reads like its pattern
        (KeyP::Free | KeyP::Const(_), _, _) => {
            [if k.s { s } else { dummy }, m, if k.o { o } else { dummy }]
        }
        _ => [
            vals.first().copied().unwrap_or(dummy),
            m,
            vals.get(1).copied().unwrap_or(dummy),
        ],
    }
}

/// The magic atom of key `k` over the slots `(s, p, o)` and the tail's columns `tail`
/// of a relation atom, with the predicate `m`.
fn magic_atom(k: &Key, m: u64, dummy: u64, (s, p, o): (Slot, Slot, Slot), tail: &[Slot]) -> Atom {
    let d = Slot::Const(dummy);
    if k.tail != 0 {
        // the first column when bound, then the bound columns of the tail
        let mut vals = k.s.then_some(s).into_iter().chain(
            (0..tail.len().min(32))
                .filter(|j| k.tail >> j & 1 == 1)
                .map(|j| tail[j]),
        );
        let first = vals.next().unwrap_or(d);
        return Atom {
            s: first,
            p: Slot::Const(m),
            o: vals.next().unwrap_or(d),
        };
    }
    match k.p {
        KeyP::Bound => {
            let vals: Vec<Slot> = [k.s.then_some(s), Some(p), k.o.then_some(o)]
                .into_iter()
                .flatten()
                .collect();
            Atom {
                s: vals.first().copied().unwrap_or(d),
                p: Slot::Const(m),
                o: vals.get(1).copied().unwrap_or(d),
            }
        }
        _ => Atom {
            s: if k.s { s } else { d },
            p: Slot::Const(m),
            o: if k.o { o } else { d },
        },
    }
}

/// A `noValue` builtin's pattern as a demand of the stage below: its constants bound, its
/// variables free, with the constants' values. An `rdf:type` pattern with a constant
/// class is split by the class, as [`key_of`] splits a positive one (Codex review F17-P1
/// #7), so the stage below asks for that class alone.
fn no_value_demand(b: &CBuiltin, rdf_type: u64) -> (Key, [u64; 3]) {
    let c = |s: Slot| match s {
        Slot::Const(c) => Some(c),
        _ => None,
    };
    let (s, p, o) = negated_pattern(b);
    let (s, p, o) = (c(s), c(p), c(o));
    let mut key = Key::new(s.is_some(), p.map_or(KeyP::Free, KeyP::Const), o.is_some());
    if let (Some(t), Some(c)) = (p, o)
        && t == rdf_type
    {
        key = key.with_class(c);
    }
    key.fixed = [s, o];
    (key, [s.unwrap_or(0), p.unwrap_or(0), o.unwrap_or(0)])
}

/// What a builtin or head action reads outside the atoms of its rule.
pub(crate) enum Read {
    /// a list, whose head the builtin's first argument holds
    List,
    /// the facts with this subject and predicate (`listForAll`)
    Facts(Slot, Slot),
}

/// The reads of builtin `kind`, or of head action `action` when it is given, over `args`.
pub(crate) fn list_reads(
    kind: BuiltinKind,
    args: &[Slot],
    action: Option<HeadAction>,
) -> Vec<Read> {
    use BuiltinKind::*;
    match action {
        Some(HeadAction::ListMapAsSubject) => return vec![Read::List],
        Some(HeadAction::ListMapAsObject) => return vec![Read::List],
        None => {}
    }
    match kind {
        ListMember | ListContains | ListNotContains | ListLength | ListEntry => {
            vec![Read::List]
        }
        ListForAll => {
            let read =
                crate::engine::builtin_fact_read(kind, args).expect("listForAll reads facts");
            vec![Read::List, Read::Facts(read.s, read.p)]
        }
        _ => Vec::new(),
    }
}

/// Whether a rule of `rules` gives `rdf:first` or `rdf:rest` facts by a head with that
/// constant predicate. Heads with a variable predicate, such as those of the equality
/// rules, are left out: lists are read with the facts those give so far.
fn list_heads(rules: &[CRule], terms: &Terms) -> bool {
    rules.iter().any(|r| {
        r.head.iter().any(|h| {
            matches!(head_slots(h).1, Slot::Const(p) if p == terms.rdf_first || p == terms.rdf_rest)
        })
    })
}

/// Whether a rule reads lists through a builtin or a head action.
fn reads_lists(r: &CRule) -> bool {
    r.builtins
        .iter()
        .any(|b| !list_reads(b.kind, &b.args, None).is_empty())
        || r.head.iter().any(|h| matches!(h, CHead::Action(..)))
}

/// An estimate of the facts an atom matches with the variables `bound` bound: from the
/// stored facts, and for a pattern of unknown predicate (what rules may derive).
pub(crate) type Estimate<'a> = &'a dyn Fn(&Atom, &[bool]) -> (f64, f64);

/// The builtins `before` of `body` in a magic rule. A `RelTuple` is left out: its output
/// is the handle of a relation head's tail, which no magic head reads, and in a new
/// derivation it would intern a tail for every partial match. Leaving it out can only
/// widen a demand.
fn magic_builtins(body: &CRule, before: &[usize]) -> Vec<CBuiltin> {
    before
        .iter()
        .map(|&j| &body.builtins[j])
        .filter(|b| b.kind != BuiltinKind::RelTuple)
        .map(clone_builtin)
        .collect()
}

/// The order in which a rule copy's body is walked to pass bindings sideways: builtins as
/// soon as their inputs are bound, then the atom with the fewest estimated matches. An
/// atom that rules derive is estimated at least as a pattern of unknown predicate, since
/// its stored facts say nothing of its derived ones, and comes after every other when
/// its demand would be wide: a free predicate, or `rdf:type` with a free class. Such a
/// demand asks for every fact or every type of each value, which asks in turn for the
/// facts of their neighbours, so placing it after the atoms that bind its predicate or
/// class keeps the demand from spreading over the graph. `None` when a builtin's inputs
/// are never bound.
fn sip(
    rule: &CRule,
    prebound: &[usize],
    est: Estimate<'_>,
    derived: &dyn Fn(&Atom) -> bool,
    rdf_type: u64,
) -> Option<Vec<Step>> {
    let mut bound = vec![false; rule.nvars];
    for &v in prebound {
        bound[v] = true;
    }
    let mut steps = Vec::with_capacity(rule.atoms.len() + rule.builtins.len());
    let mut atoms_left: Vec<usize> = (0..rule.atoms.len()).collect();
    let mut bi_left: Vec<usize> = (0..rule.builtins.len()).collect();
    loop {
        let mut progress = true;
        while progress {
            progress = false;
            bi_left.retain(|&j| {
                let b = &rule.builtins[j];
                if b.inputs.iter().all(|&v| bound[v]) {
                    steps.push(Step::Builtin(j));
                    for &v in &b.outputs {
                        bound[v] = true;
                    }
                    progress = true;
                    false
                } else {
                    true
                }
            });
        }
        if atoms_left.is_empty() {
            break;
        }
        let cost = |i: usize| {
            let mut a = rule.atoms[i].clone();
            // a relation atom with a bound variable in its tail is asked for by its
            // value (item 1102), so it is estimated as with its object bound. A constant
            // of the tail is bound whatever the order, so it does not move the atom.
            // When the first column is already bound and another tail column is still
            // free, keep the object unbound so the estimator still sees a free column
            // instead of treating the atom as ground (`unknown = 1.0`).
            let tail = tail_slots(rule, a.p, a.o, BuiltinKind::RelTail);
            let s_bound = match a.s {
                Slot::Const(_) => true,
                Slot::Var(v) => bound[v],
                Slot::Any => false,
            };
            let tail_all_bound = tail.iter().all(|s| match s {
                Slot::Const(_) => true,
                Slot::Var(v) => bound[*v],
                Slot::Any => false,
            });
            if (!s_bound || tail_all_bound)
                && let Some(&c) = tail.iter().find(|s| matches!(s, Slot::Var(v) if bound[*v]))
            {
                a.o = c;
            }
            let a = &a;
            let (stored, unknown) = est(a, &bound);
            if !derived(a) {
                return stored;
            }
            let b = |s: Slot| match s {
                Slot::Const(_) => true,
                Slot::Var(v) => bound[v],
                Slot::Any => false,
            };
            let wide = !b(a.p) || (a.p == Slot::Const(rdf_type) && !b(a.o));
            let c = stored.max(unknown);
            if wide { c * 1e9 } else { c }
        };
        let best = (0..atoms_left.len())
            .min_by(|&x, &y| cost(atoms_left[x]).total_cmp(&cost(atoms_left[y])))
            .expect("atoms left");
        let i = atoms_left.remove(best);
        let a = &rule.atoms[i];
        for s in [a.s, a.p, a.o] {
            if let Slot::Var(v) = s {
                bound[v] = true;
            }
        }
        steps.push(Step::Atom {
            atom: i,
            lo: 0,
            hi: 0,
        });
    }
    bi_left.is_empty().then_some(steps)
}

/// The schema vocabulary of a program: the RDFS and OWL predicates its rules name, apart
/// from equality and annotations, and the RDF, RDFS and OWL classes of properties and
/// classes it names as types. The keys of the relations (item 839) that only the schema
/// gives count as schema predicates too: a relation whose every rule reads nothing but
/// schema facts, RDF lists, such relations and the builtins a schema join evaluates, as
/// the cells of OWL 2 RL's property chains and keys and its datatype tables are.
pub(crate) struct Vocab {
    pub schema: FxHashSet<u64>,
    pub meta: FxHashSet<u64>,
}

impl Vocab {
    /// The schema vocabulary as a shared incremental [`FootprintResolved`]: every
    /// schema predicate `(None, Some(p), None)` and every meta-class typing
    /// `(None, Some(rdf_type), Some(c))`.
    pub(crate) fn resolved_footprint(&self, rdf_type: u64) -> FootprintResolved {
        let mut fp = FootprintResolved::default();
        for &p in &self.schema {
            fp.add_triple_pattern(None, Some(Id(p)), None);
        }
        for &c in &self.meta {
            fp.add_triple_pattern(None, Some(Id(rdf_type)), Some(Id(c)));
        }
        fp
    }

    #[cfg(test)]
    pub(crate) fn of(rules: &[CRule], terms: &Terms) -> Vocab {
        Self::of_controlled(rules, terms, || Ok(())).expect("uncontrolled vocab classification")
    }

    pub(crate) fn of_controlled(
        rules: &[CRule],
        terms: &Terms,
        mut check: impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Vocab> {
        const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
        const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
        const OWL: &str = "http://www.w3.org/2002/07/owl#";
        const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
        const RDF_FIRST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#first";
        const RDF_REST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest";
        #[derive(Clone, Copy)]
        enum PredClass {
            Schema,
            RdfType,
            List,
            Other,
        }
        let is_schema = |i: &str| {
            matches!(
                i.strip_prefix(RDFS),
                Some("subClassOf" | "subPropertyOf" | "domain" | "range")
            ) || i.strip_prefix(OWL).is_some_and(|l| {
                !matches!(
                    l,
                    "sameAs"
                        | "differentFrom"
                        | "versionInfo"
                        | "priorVersion"
                        | "backwardCompatibleWith"
                        | "incompatibleWith"
                        | "deprecated"
                )
            })
        };
        let is_meta = |i: &str| {
            [RDF, RDFS, OWL].iter().any(|ns| {
                i.strip_prefix(ns).is_some_and(|l| {
                    l.ends_with("Property")
                        || matches!(l, "Class" | "Datatype" | "Restriction" | "Ontology")
                })
            })
        };
        let mut v = Vocab {
            schema: FxHashSet::default(),
            meta: FxHashSet::default(),
        };
        let mut lists: FxHashSet<u64> = FxHashSet::default();
        let mut rdf_type: Option<u64> = None;
        let mut see = |p: Slot, o: Slot| -> anyhow::Result<()> {
            check()?;
            let Slot::Const(p) = p else {
                return Ok(());
            };
            let Some(pred_class) = terms.with_iri_controlled(p, &mut check, |pi| {
                if is_schema(pi) {
                    PredClass::Schema
                } else if pi == RDF_TYPE {
                    PredClass::RdfType
                } else if pi == RDF_FIRST || pi == RDF_REST {
                    PredClass::List
                } else {
                    PredClass::Other
                }
            })?
            else {
                return Ok(());
            };
            match pred_class {
                PredClass::Schema => {
                    v.schema.insert(p);
                }
                PredClass::List => {
                    lists.insert(p);
                }
                PredClass::RdfType => {
                    rdf_type = Some(p);
                    if let Slot::Const(c) = o
                        && terms
                            .with_iri_controlled(c, &mut check, is_meta)?
                            .unwrap_or(false)
                    {
                        v.meta.insert(c);
                    }
                }
                PredClass::Other => {}
            }
            Ok(())
        };
        for r in rules {
            for a in &r.atoms {
                see(a.p, a.o)?;
            }
            for h in &r.head {
                let (_, p, o) = head_slots(h);
                see(p, o)?;
            }
        }
        v.schema_relations(rules, &lists, rdf_type, &mut check)?;
        Ok(v)
    }

    /// Add to the schema the keys of the relations only the schema gives: the greatest
    /// set of relations whose every rule reads only schema predicates, meta-class types,
    /// the list predicates `lists`, relations of the set, and builtins a schema join
    /// evaluates. A relation read through a variable predicate, or by a rule with an
    /// instance atom, stays out with every relation that reads it.
    fn schema_relations(
        &mut self,
        rules: &[CRule],
        lists: &FxHashSet<u64>,
        rdf_type: Option<u64>,
        check: &mut impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let head_key = |h: &CHead| match head_slots(h).1 {
            Slot::Const(p) if crate::ir::lower::is_key(p) => Some(p),
            _ => None,
        };
        let mut rels: FxHashSet<u64> = rules
            .iter()
            .flat_map(|r| r.head.iter().filter_map(head_key))
            .collect();
        if rels.is_empty() {
            return Ok(());
        }
        let mut grew = true;
        while grew {
            grew = false;
            for r in rules {
                check()?;
                let keys: Vec<u64> = r
                    .head
                    .iter()
                    .filter_map(head_key)
                    .filter(|k| rels.contains(k))
                    .collect();
                if keys.is_empty() {
                    continue;
                }
                let reads = |a: &Atom| match a.p {
                    Slot::Const(p) if p == rdf_type.unwrap_or(u64::MAX) => {
                        matches!(a.o, Slot::Const(c) if self.meta.contains(&c))
                    }
                    Slot::Const(p) => {
                        self.schema.contains(&p) || lists.contains(&p) || rels.contains(&p)
                    }
                    _ => false,
                };
                let schema = r.atoms.iter().all(reads)
                    && r.builtins.iter().all(|b| {
                        crate::specialize::schema_builtin(b.kind) || b.kind == BuiltinKind::RelTuple
                    });
                if !schema {
                    for k in keys {
                        rels.remove(&k);
                    }
                    grew = true;
                }
            }
        }
        self.schema.extend(rels);
        Ok(())
    }
}

/// Builds the demand program of one stage: its guarded rule copies, the keys still to
/// process and the demands it makes on lower stages.
struct StageBuilder<'a> {
    est: Estimate<'a>,
    rdf_type: u64,
    schema_fp: FootprintResolved,
    rules: &'a [CRule],
    heads: Vec<(Slot, Slot, Slot)>,
    /// the rules with a head of each constant predicate, and those with a head whose
    /// predicate is not a constant
    by_pred: FxHashMap<u64, Vec<usize>>,
    var_heads: Vec<usize>,
    /// a predicate a lower stage derives in full, whose atoms ask for nothing here
    complete: Option<u64>,
    /// the facts a pass before the program derived in full, whose atoms ask for nothing
    closed: Option<&'a Closed>,
    /// every copy gives schema facts (the schema pass)
    schema_only: bool,
    terms: &'a Terms,
    dummy: u64,
    stage: Stage,
    todo: VecDeque<Key>,
    magic_preds: &'a mut FxHashSet<u64>,
    below: Vec<(Key, Option<[u64; 3]>)>,
    below_seen: FxHashSet<(Key, [u64; 3])>,
    /// rules of the stage give `rdf:first` or `rdf:rest` facts, which builtins that
    /// read lists need complete
    derived_lists: bool,
    /// whether linear recursion is rewritten (see [`transform`])
    rewrite_linear: bool,
    /// the rules are a lowered program's with an IR feature (item 839), which runs as
    /// `engine::run_program` runs it and reads a list again when its cells arrive, so a
    /// stage whose lists are not completed below asks for the cells it reads
    replay: bool,
}

impl StageBuilder<'_> {
    fn fresh(&self) -> Result<u64, TransformError> {
        self.terms.try_fresh_bnode().map_err(TransformError::Memory)
    }

    /// Only the preliminary schema pass suppresses derived instance premises.
    /// Ordinary demand must follow them even when its head is a schema fact.
    fn asks(&self, a: &Atom, schema_copy: bool) -> bool {
        self.intensional(a) && (!schema_copy || schema_reads(a, &self.schema_fp, self.rdf_type))
    }

    fn intensional(&self, a: &Atom) -> bool {
        if self.complete.is_some_and(|c| a.p == Slot::Const(c))
            || self.closed.is_some_and(|c| c.closes(a))
        {
            return false;
        }
        self.heads.iter().any(|h| unifies((a.s, a.p, a.o), *h))
    }

    fn magic_of(&mut self, k: Key) -> Result<u64, TransformError> {
        if let Some(&m) = self.stage.magic.get(&k) {
            return Ok(m);
        }
        let m = self.fresh()?;
        self.stage.magic.insert(k, m);
        self.magic_preds.insert(m);
        self.todo.push_back(k);
        Ok(m)
    }

    /// Add the rule `r` for key `k` behind `guard`, whose variables `prebound` are bound,
    /// without the body atom `skip`, with `head` for its head and `nvars` variables, and
    /// the magic rules of its body atoms.
    #[allow(clippy::too_many_arguments)]
    fn emit(
        &mut self,
        k: Key,
        r: &CRule,
        guard: Atom,
        prebound: &[usize],
        skip: Option<usize>,
        head: Vec<CHead>,
        nvars: usize,
    ) -> Result<(), TransformError> {
        let mut body = r.clone_shallow();
        body.nvars = nvars;
        if let Some(i) = skip {
            body.atoms.remove(i);
        }
        let schema_copy = self.schema_only;
        let Some(steps) = sip(
            &body,
            prebound,
            self.est,
            &|a| self.asks(a, schema_copy),
            self.rdf_type,
        ) else {
            return Ok(());
        };
        let m = guard.p;
        let mut bound = vec![false; nvars];
        for &v in prebound {
            bound[v] = true;
        }
        let mut before_atoms: Vec<usize> = Vec::new();
        let mut before_builtins: Vec<usize> = Vec::new();
        let mut asks: Vec<Key> = Vec::new();
        for st in &steps {
            match *st {
                Step::Atom { atom, .. } => {
                    let a = body.atoms[atom].clone();
                    if self.asks(&a, schema_copy) {
                        let tail = tail_slots(&body, a.p, a.o, BuiltinKind::RelTail);
                        let ka = key_of(&a, tail, &bound, self.rdf_type)
                            .with_neq(irreflexive(&body, atom, &head));
                        let ma = self.magic_of(ka)?;
                        asks.push(ka);
                        let mh = magic_atom(&ka, ma, self.dummy, (a.s, a.p, a.o), tail);
                        // the demand the guard already is
                        let trivial = before_atoms.is_empty()
                            && before_builtins.is_empty()
                            && Slot::Const(ma) == m
                            && mh.s == guard.s
                            && mh.o == guard.o;
                        if !trivial {
                            let mut atoms = vec![guard.clone()];
                            atoms.extend(before_atoms.iter().map(|&i| body.atoms[i].clone()));
                            self.stage.rules.push(CRule {
                                name: format!("{} (demand)", r.name),
                                nvars,
                                atoms,
                                builtins: magic_builtins(&body, &before_builtins),
                                head: vec![CHead::Triple(mh.s, mh.p, mh.o)],
                            });
                        }
                    }
                    for s in [a.s, a.p, a.o] {
                        if let Slot::Var(v) = s {
                            bound[v] = true;
                        }
                    }
                    before_atoms.push(atom);
                }
                Step::Builtin(j) => {
                    let b = &body.builtins[j];
                    let mut reads = list_reads(b.kind, &b.args, None);
                    // an atom of the rule matches the facts a covered listForAll reads
                    if crate::engine::list_for_all_covered(&body, b) {
                        reads.retain(|r| matches!(r, Read::List));
                    }
                    self.ask_reads(
                        &reads,
                        &body,
                        &guard,
                        &before_atoms,
                        &before_builtins,
                        &bound,
                    )?;
                    for &v in &body.builtins[j].outputs {
                        bound[v] = true;
                    }
                    before_builtins.push(j);
                }
            }
        }
        for h in &head {
            if let CHead::Action(a, args) = h {
                let reads = list_reads(BuiltinKind::NoValue, args, Some(*a));
                self.ask_reads(
                    &reads,
                    &body,
                    &guard,
                    &before_atoms,
                    &before_builtins,
                    &bound,
                )?;
            }
        }
        if tracing::enabled!(target: "sparkles_reasoner::demand", tracing::Level::DEBUG) {
            let show = |k: &Key| {
                let p = match k.p {
                    KeyP::Const(c) => format!("#{c}"),
                    p => format!("{p:?}"),
                };
                format!("{p}^{}{}", k.adornment(), if k.neq { "!" } else { "" })
            };
            let order: Vec<String> = steps
                .iter()
                .filter_map(|st| match st {
                    Step::Atom { atom, .. } => Some(format!("{}", atom)),
                    Step::Builtin(_) => None,
                })
                .collect();
            tracing::debug!(
                target: "sparkles_reasoner::demand",
                "copy {} via {} order [{}] asks [{}]",
                show(&k),
                r.name,
                order.join(" "),
                asks.iter().map(show).collect::<Vec<_>>().join(", ")
            );
        }
        for b in &body.builtins {
            if negates(b.kind) {
                let (nk, vals) = no_value_demand(b, self.rdf_type);
                if self.below_seen.insert((nk, vals)) {
                    self.below.push((nk, Some(vals)));
                }
            }
        }
        let mut atoms = vec![guard];
        atoms.extend(body.atoms);
        self.stage.rules.push(CRule {
            name: r.name.clone(),
            nvars,
            atoms,
            builtins: body.builtins,
            head,
        });
        Ok(())
    }

    /// The demands of facts a copy reads through a builtin or head action rather than
    /// an atom (Codex review F17-P1 #6), behind the guard and the steps before it.
    fn ask_reads(
        &mut self,
        reads: &[Read],
        body: &CRule,
        guard: &Atom,
        before_atoms: &[usize],
        before_builtins: &[usize],
        bound: &[bool],
    ) -> Result<(), TransformError> {
        let mut asked: Vec<Atom> = Vec::new();
        for read in reads {
            match *read {
                Read::List => {
                    // a list read through a builtin is not read again when its facts
                    // grow, so the lists the rules give are complete in a stage below
                    // first, like the patterns of noValue
                    if self.derived_lists {
                        for p in [self.terms.rdf_first, self.terms.rdf_rest] {
                            let k = Key::new(false, KeyP::Const(p), false);
                            if self.below_seen.insert((k, [0; 3])) {
                                self.below.push((k, Some([0; 3])));
                            }
                        }
                    } else if self.replay {
                        // a lowered program's run reads a list again when its cells
                        // arrive (item 839), so the stage itself asks for the cells
                        for p in [self.terms.rdf_first, self.terms.rdf_rest] {
                            asked.push(Atom {
                                s: Slot::Any,
                                p: Slot::Const(p),
                                o: Slot::Any,
                            });
                        }
                    }
                }
                Read::Facts(s, p) => asked.push(Atom { s, p, o: Slot::Any }),
            }
        }
        for at in asked {
            if !self.intensional(&at) {
                continue;
            }
            let k = key_of(&at, &[], bound, self.rdf_type);
            let m = self.magic_of(k)?;
            let mh = magic_atom(&k, m, self.dummy, (at.s, at.p, at.o), &[]);
            let mut atoms = vec![guard.clone()];
            atoms.extend(before_atoms.iter().map(|&i| body.atoms[i].clone()));
            self.stage.rules.push(CRule {
                name: format!("{} (demand of lists)", body.name),
                nvars: body.nvars,
                atoms,
                builtins: magic_builtins(body, before_builtins),
                head: vec![CHead::Triple(mh.s, mh.p, mh.o)],
            });
        }
        Ok(())
    }

    /// The adorned copies of every rule that can give facts of key `k`.
    fn adorn(&mut self, k: Key) -> Result<(), TransformError> {
        let m = self.stage.magic[&k];
        if self.rewrite_linear && self.linear(k, m)? {
            return Ok(());
        }
        let rules = self.rules;
        let mut made: FxHashSet<(usize, usize)> = FxHashSet::default();
        // the rules whose heads can give the key's predicate
        let candidates: Vec<usize> = match k.p {
            // a head with a variable predicate gives no relation fact (see `unifies`)
            KeyP::Const(p) if crate::ir::lower::is_key(p) => {
                self.by_pred.get(&p).cloned().unwrap_or_default()
            }
            KeyP::Const(p) => {
                let mut c: Vec<usize> = self.by_pred.get(&p).cloned().unwrap_or_default();
                c.extend(self.var_heads.iter().copied());
                c.sort_unstable();
                c.dedup();
                c
            }
            _ => (0..rules.len()).collect(),
        };
        for ri in candidates {
            let r = &rules[ri];
            for (hi, h) in r.head.iter().enumerate() {
                let hs = head_slots(h);
                if k.neq && reflexive_head(hs) {
                    continue;
                }
                // a constant predicate asked for: the head must give it. A relation's key
                // and a predicate that is not a constant never meet (see `unifies`).
                if is_key(hs.1) != matches!(k.p, KeyP::Const(c) if crate::ir::lower::is_key(c)) {
                    continue;
                }
                let spec = match (k.p, hs.1) {
                    (KeyP::Const(c), Slot::Const(d)) if c != d => continue,
                    (KeyP::Const(c), Slot::Var(v)) => Some((v, c)),
                    _ => None,
                };
                if let (Some(c), Slot::Const(d)) = (k.class, hs.2)
                    && c != d
                {
                    continue;
                }
                let other =
                    |f: Option<u64>, h: Slot| matches!((f, h), (Some(c), Slot::Const(d)) if c != d);
                if other(k.fixed[0], hs.0) || other(k.fixed[1], hs.2) {
                    continue;
                }
                if !made.insert((ri, hi)) {
                    continue;
                }
                let mut owned = spec.map(|(v, c)| specialize(r, v, c));
                // and the class of a type key
                if let Some(c) = k.class {
                    let x = owned.as_ref().unwrap_or(r);
                    match head_slots(&x.head[hi]).2 {
                        Slot::Var(v) => owned = Some(specialize(x, v, c)),
                        // the predicate's variable was the class too, with another value
                        Slot::Const(d) if d != c => continue,
                        _ => {}
                    }
                }
                // and the constant columns of a tail key
                let mut other_constant = false;
                for (j, c) in k.tail_fixed.into_iter().flatten() {
                    let x = owned.as_ref().unwrap_or(r);
                    let hs = head_slots(&x.head[hi]);
                    match tail_slots(x, hs.1, hs.2, BuiltinKind::RelTuple).get(j as usize) {
                        Some(&Slot::Var(v)) => owned = Some(specialize(x, v, c)),
                        Some(&Slot::Const(d)) if d == c => {}
                        _ => other_constant = true,
                    }
                    if other_constant {
                        break;
                    }
                }
                if other_constant {
                    continue;
                }
                let r: &CRule = owned.as_ref().unwrap_or(r);
                let hs = head_slots(&r.head[hi]);
                // the columns of a relation head's tail, which its `RelTuple` interns
                let tail = tail_slots(r, hs.1, hs.2, BuiltinKind::RelTuple);
                if k.tail != 0 && tail.len() < 32 - k.tail.leading_zeros() as usize {
                    continue;
                }
                // the head's variables in the positions the key binds
                let mut prebound = Vec::new();
                let mut bind = |s: Slot, on: bool| {
                    if let (true, Slot::Var(v)) = (on, s) {
                        prebound.push(v);
                    }
                };
                bind(hs.0, k.s);
                bind(hs.1, k.p == KeyP::Bound);
                bind(hs.2, k.o);
                for (j, &c) in tail.iter().enumerate().take(32) {
                    bind(c, k.tail >> j & 1 == 1);
                }
                let guard = magic_atom(&k, m, self.dummy, hs, tail);
                let head = r.head.iter().map(clone_head).collect();
                self.emit(k, r, guard, &prebound, None, head, r.nvars)?;
            }
        }
        Ok(())
    }

    /// Linear recursion (Naughton, Ramakrishnan, Sagiv and Ullman, "Efficient evaluation
    /// of right-, left-, and multi-linear rules", SIGMOD 1989). For a key with a constant
    /// predicate `P` and one end bound, when every rule for `P` is an exit rule (no body
    /// atom can be a `P` fact) or linear in the bound end (one body atom is a `P` fact,
    /// whose free end is the head's free end and appears nowhere else), the facts asked
    /// for are those that exit rules give at the nodes the linear rules reach from each
    /// bound value. The rewriting keeps, for each value asked for, the nodes reached as
    /// facts `(value, L, node)` and gives the answers for the value itself, so a chain of
    /// `n` nodes derives `n` facts per value instead of the `n²` of the adorned copies.
    /// Returns whether it applied.
    fn linear(&mut self, k: Key, m: u64) -> Result<bool, TransformError> {
        let KeyP::Const(p) = k.p else {
            return Ok(false);
        };
        if k.class.is_some() || k.tail != 0 || k.tail_fixed[0].is_some() {
            return Ok(false);
        }
        // the bound end: the subject (right-linear rules) or the object (left-linear)
        let subject = match (k.s, k.o) {
            (true, false) => true,
            (false, true) => false,
            _ => return Ok(false),
        };
        let end = |a: &Atom| if subject { a.s } else { a.o };
        let other = |a: &Atom| if subject { a.o } else { a.s };
        struct Plan {
            rule: CRule,
            rec: Option<usize>,
        }
        let mut plans: Vec<Plan> = Vec::new();
        let rules = self.rules;
        for r in rules {
            for (hi, h) in r.head.iter().enumerate() {
                let hs = head_slots(h);
                let spec = match hs.1 {
                    Slot::Const(d) if d != p => continue,
                    // a head with a variable predicate gives no relation fact
                    Slot::Var(_) if crate::ir::lower::is_key(p) => continue,
                    Slot::Var(v) => Some(v),
                    Slot::Const(_) => None,
                    Slot::Any => return Ok(false),
                };
                if r.head.len() != 1 || !matches!(h, CHead::Triple(..)) {
                    return Ok(false);
                }
                let r = match spec {
                    Some(v) => specialize(r, v, p),
                    None => r.clone_shallow(),
                };
                let (hs, _, ho) = head_slots(&r.head[hi]);
                let head = Atom {
                    s: hs,
                    p: Slot::Const(p),
                    o: ho,
                };
                if k.neq && reflexive_head((head.s, head.p, head.o)) {
                    continue;
                }
                let (Slot::Var(he), Slot::Var(hf)) = (end(&head), other(&head)) else {
                    return Ok(false);
                };
                if he == hf {
                    return Ok(false);
                }
                let recs: Vec<usize> = (0..r.atoms.len())
                    .filter(|&i| {
                        let a = &r.atoms[i];
                        a.p == Slot::Const(p)
                            || (matches!(a.p, Slot::Var(_) | Slot::Any)
                                && !crate::ir::lower::is_key(p))
                    })
                    .collect();
                let rec =
                    match recs[..] {
                        [] => None,
                        [i] => {
                            let a = &r.atoms[i];
                            // the free end passes through unchanged and appears nowhere else
                            let passes = a.p == Slot::Const(p) && other(a) == Slot::Var(hf);
                            let elsewhere =
                                r.atoms.iter().enumerate().any(|(j, b)| {
                                    j != i && [b.s, b.p, b.o].contains(&Slot::Var(hf))
                                }) || r.builtins.iter().any(|b| b.args.contains(&Slot::Var(hf)))
                                    || end(a) == Slot::Var(hf)
                                    || a.p == Slot::Var(hf);
                            // the node it reaches must be bound without it
                            let reached = match end(a) {
                                Slot::Var(y) => {
                                    y == he
                                        || r.atoms.iter().enumerate().any(|(j, b)| {
                                            j != i && [b.s, b.p, b.o].contains(&Slot::Var(y))
                                        })
                                        || r.builtins.iter().any(|b| b.outputs.contains(&y))
                                }
                                Slot::Const(_) => true,
                                Slot::Any => false,
                            };
                            if !passes || elsewhere || !reached {
                                return Ok(false);
                            }
                            Some(i)
                        }
                        _ => return Ok(false),
                    };
                plans.push(Plan { rule: r, rec });
            }
        }
        if !plans.iter().any(|pl| pl.rec.is_some()) {
            return Ok(false);
        }
        let reach = self.fresh()?;
        self.magic_preds.insert(reach);
        let d = Slot::Const(self.dummy);
        // every value asked for reaches itself
        let start = if subject {
            Atom {
                s: Slot::Var(0),
                p: Slot::Const(m),
                o: d,
            }
        } else {
            Atom {
                s: d,
                p: Slot::Const(m),
                o: Slot::Var(0),
            }
        };
        self.stage.rules.push(CRule {
            name: "linear recursion (demand)".into(),
            nvars: 1,
            atoms: vec![start],
            builtins: Vec::new(),
            head: vec![CHead::Triple(
                Slot::Var(0),
                Slot::Const(reach),
                Slot::Var(0),
            )],
        });
        // the facts of `p` the graph holds at a reached node, stored or derived, hold at
        // the value asked for too (Codex review F17-P1 #2): `(c reach n), (n p o) ->
        // (c p o)`, or `(s p n) -> (s p c)` for the object. The atom reads the facts as
        // they are, without a demand of its own, since the rules below give its derived
        // facts at the value asked for.
        let (at, out) = if subject {
            (
                Atom {
                    s: Slot::Var(1),
                    p: Slot::Const(p),
                    o: Slot::Var(2),
                },
                CHead::Triple(Slot::Var(0), Slot::Const(p), Slot::Var(2)),
            )
        } else {
            (
                Atom {
                    s: Slot::Var(2),
                    p: Slot::Const(p),
                    o: Slot::Var(1),
                },
                CHead::Triple(Slot::Var(2), Slot::Const(p), Slot::Var(0)),
            )
        };
        self.stage.rules.push(CRule {
            name: "linear recursion, stored facts (demand)".into(),
            nvars: 3,
            atoms: vec![
                Atom {
                    s: Slot::Var(0),
                    p: Slot::Const(reach),
                    o: Slot::Var(1),
                },
                at,
            ],
            builtins: Vec::new(),
            head: vec![out],
        });
        for pl in plans {
            let r = &pl.rule;
            let (hs, _, ho) = head_slots(&r.head[0]);
            let head_end = if subject { hs } else { ho };
            let Slot::Var(he) = head_end else {
                unreachable!("checked above")
            };
            // the value asked for, as a new variable
            let c = r.nvars;
            let guard = Atom {
                s: Slot::Var(c),
                p: Slot::Const(reach),
                o: head_end,
            };
            let prebound = [c, he];
            match pl.rec {
                Some(i) => {
                    let next = end(&r.atoms[i]);
                    let head = vec![CHead::Triple(Slot::Var(c), Slot::Const(reach), next)];
                    self.emit(k, r, guard, &prebound, Some(i), head, c + 1)?;
                }
                None => {
                    let head = if subject {
                        CHead::Triple(Slot::Var(c), Slot::Const(p), ho)
                    } else {
                        CHead::Triple(hs, Slot::Const(p), Slot::Var(c))
                    };
                    self.emit(k, r, guard, &prebound, None, vec![head], c + 1)?;
                }
            }
        }
        Ok(true)
    }
}

impl CRule {
    /// A copy of the rule (its compiled regular expressions are shared).
    pub(crate) fn clone_shallow(&self) -> CRule {
        CRule {
            name: self.name.clone(),
            nvars: self.nvars,
            atoms: self.atoms.clone(),
            builtins: self.builtins.iter().map(clone_builtin).collect(),
            head: self.head.iter().map(clone_head).collect(),
        }
    }
}

/// Facts a pass before a demand program derived in full: the schema. Their atoms ask for nothing and the rules that only give them are left
/// out of the program.
#[derive(Clone)]
pub(crate) struct Closed {
    pub preds: FxHashSet<u64>,
    /// the classes whose `rdf:type` facts are complete
    pub classes: FxHashSet<u64>,
    pub rdf_type: u64,
}

impl Closed {
    /// The closed schema relations as a shared incremental [`FootprintResolved`].
    pub(crate) fn resolved_footprint(&self) -> FootprintResolved {
        let mut fp = FootprintResolved::default();
        for &p in &self.preds {
            fp.add_triple_pattern(None, Some(Id(p)), None);
        }
        for &c in &self.classes {
            fp.add_triple_pattern(None, Some(Id(self.rdf_type)), Some(Id(c)));
        }
        fp
    }

    pub(crate) fn closes(&self, a: &Atom) -> bool {
        match a.p {
            Slot::Const(p) if self.preds.contains(&p) => true,
            Slot::Const(p) if p == self.rdf_type => {
                matches!(a.o, Slot::Const(c) if self.classes.contains(&c))
            }
            _ => false,
        }
    }

    fn closes_head(&self, h: &CHead) -> bool {
        let (s, p, o) = head_slots(h);
        matches!(h, CHead::Triple(..)) && self.closes(&Atom { s, p, o })
    }
}

/// Body relations the preliminary schema pass follows beyond their stored facts, tested
/// through the shared incremental [`FootprintResolved`] of `vocab`.
fn schema_reads(a: &Atom, fp: &FootprintResolved, rdf_type: u64) -> bool {
    match a.p {
        Slot::Const(p) if fp.matches_predicate(Id(p)) => true,
        Slot::Const(p) if p == rdf_type => match a.o {
            Slot::Const(c) => fp.matches_triple(&[Id::UNDEF, Id(p), Id(c)]),
            Slot::Var(_) => true,
            Slot::Any => false,
        },
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Relation {
    Predicate(u64),
    Class(u64),
    Types,
    Any,
}
impl Relation {
    fn of(p: Slot, o: Slot, rdf_type: u64) -> Self {
        match p {
            Slot::Const(p) if p == rdf_type => match o {
                Slot::Const(c) => Self::Class(c),
                _ => Self::Types,
            },
            Slot::Const(p) => Self::Predicate(p),
            _ => Self::Any,
        }
    }
    fn overlaps(self, other: Self) -> bool {
        match (self, other) {
            (Self::Any, _) | (_, Self::Any) => true,
            (Self::Types, Self::Class(_) | Self::Types) | (Self::Class(_), Self::Types) => true,
            _ => self == other,
        }
    }
}

/// Completeness is distinct from valid cached schema seeds. Own the analysis's
/// admission until the returned closure sets have also finished being consumed.
pub(crate) struct CompleteSchema {
    pub closed: Closed,
    _held: Held,
}

/// Retain only schema relations whose preliminary pass cannot have missed a
/// derived premise. This analyzes the program, never the dataset or its closure.
/// A consumed waiter bucket cannot be visited again, even for wildcard heads.
/// None means the caller's watched cancellation flag stopped the analysis.
pub(crate) fn complete_schema(
    rules: &[CRule],
    vocab: &Vocab,
    rdf_type: u64,
    same_as: u64,
    budget: &Arc<Budget>,
    cancel: &AtomicBool,
) -> Result<Option<CompleteSchema>, BudgetFailure> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let heads = rules.iter().map(|r| r.head.len()).sum::<usize>();
    let atoms = rules.iter().map(|r| r.atoms.len()).sum::<usize>();
    // Bounds include hash-table spare capacity/growth, per-key Vec headers and
    // old/new Vec storage during growth. No analysis allocation precedes this.
    let bytes = heads
        .saturating_mul(512)
        .saturating_add(atoms.saturating_mul(256))
        .saturating_add(rules.len().saturating_mul(64))
        .saturating_add((vocab.schema.len() + vocab.meta.len()).saturating_mul(128))
        .saturating_add(4096);
    let held = Held::try_new(budget, bytes)?;
    let mut possible = FxHashSet::default();
    for r in rules {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        for h in &r.head {
            let (_, p, o) = head_slots(h);
            possible.insert(Relation::of(p, o, rdf_type));
        }
    }
    let any_head = possible.contains(&Relation::Any);
    let type_head = possible.contains(&Relation::Types)
        || possible.iter().any(|r| matches!(r, Relation::Class(_)));
    let can_derive = |a: &Atom| match Relation::of(a.p, a.o, rdf_type) {
        Relation::Any => !possible.is_empty(),
        Relation::Types => any_head || type_head,
        Relation::Class(c) => {
            any_head
                || possible.contains(&Relation::Types)
                || possible.contains(&Relation::Class(c))
        }
        relation => any_head || possible.contains(&relation),
    };
    let mut waiting: FxHashMap<Relation, Vec<usize>> = FxHashMap::default();
    let mut active = vec![false; rules.len()];
    let mut incomplete = FxHashSet::default();
    let mut queue = VecDeque::new();
    let activate = |ri: usize,
                    active: &mut [bool],
                    incomplete: &mut FxHashSet<Relation>,
                    queue: &mut VecDeque<Relation>| {
        if std::mem::replace(&mut active[ri], true) {
            return;
        }
        for h in &rules[ri].head {
            let (_, p, o) = head_slots(h);
            let relation = Relation::of(p, o, rdf_type);
            if incomplete.insert(relation) {
                queue.push_back(relation);
            }
        }
    };
    // The preliminary pass reads equality as stored and omits equality-only
    // producers. Its equality and every dependent relation must remain open.
    let schema_fp = vocab.resolved_footprint(rdf_type);
    let omitted_equality = equality(rules, same_as);
    for (ri, r) in rules.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let omitted = omitted_equality
            && r.head
                .iter()
                .any(|h| head_slots(h).1 == Slot::Const(same_as));
        let blocked = r
            .atoms
            .iter()
            .any(|a| !schema_reads(a, &schema_fp, rdf_type) && can_derive(a))
            // These positive reads are demanded, but their schema-pass copies
            // can still miss transitive instance premises. Decline a static
            // completeness proof; the bounded abstract model may prove coverage.
            || crate::engine::implicit_fact_reads(r).any(|a| can_derive(&a));
        if omitted || blocked {
            activate(ri, &mut active, &mut incomplete, &mut queue);
        } else {
            for a in &r.atoms {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                if schema_reads(a, &schema_fp, rdf_type) && can_derive(a) {
                    waiting
                        .entry(Relation::of(a.p, a.o, rdf_type))
                        .or_default()
                        .push(ri);
                }
            }
        }
    }
    while let Some(relation) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        // Wildcard events consume the matching buckets once. Constant events
        // need only their own bucket and the two possible wildcard buckets.
        let affected: Vec<Relation> = match relation {
            Relation::Any => waiting.keys().copied().collect(),
            Relation::Types => waiting
                .keys()
                .copied()
                .filter(|r| relation.overlaps(*r))
                .collect(),
            Relation::Class(_) => vec![relation, Relation::Types, Relation::Any],
            Relation::Predicate(_) => vec![relation, Relation::Any],
        };
        for key in affected {
            if let Some(users) = waiting.remove(&key) {
                for ri in users {
                    if cancel.load(Ordering::Relaxed) {
                        return Ok(None);
                    }
                    activate(ri, &mut active, &mut incomplete, &mut queue);
                }
            }
        }
    }
    let any = incomplete.contains(&Relation::Any);
    let types = incomplete.contains(&Relation::Types);
    let mut closed = Closed {
        preds: FxHashSet::default(),
        classes: FxHashSet::default(),
        rdf_type,
    };
    for &p in &vocab.schema {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if !any && !incomplete.contains(&Relation::Predicate(p)) {
            closed.preds.insert(p);
        }
    }
    for &c in &vocab.meta {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if !any && !types && !incomplete.contains(&Relation::Class(c)) {
            closed.classes.insert(c);
        }
    }
    Ok(Some(CompleteSchema {
        closed,
        _held: held,
    }))
}

/// The abstract facts of [`refine_schema`] by predicate, and its types by class. A fact
/// with a wildcard predicate is a candidate of every atom, and a type with a wildcard
/// class of every type atom. Those facts are listed once, beside the buckets, so that the
/// index stays linear in the facts, within the workspace the refinement admits.
#[cfg(test)]
struct AbstractIndex {
    by_pred: FxHashMap<u64, Vec<usize>>,
    by_class: FxHashMap<u64, Vec<usize>>,
    any_pred: Vec<usize>,
    any_class: Vec<usize>,
    all: Vec<usize>,
    rdf_type: u64,
}

#[cfg(test)]
impl AbstractIndex {
    fn new(facts: &[[Option<u64>; 3]], rdf_type: u64) -> Self {
        let mut ix = AbstractIndex {
            by_pred: FxHashMap::default(),
            by_class: FxHashMap::default(),
            any_pred: Vec::new(),
            any_class: Vec::new(),
            all: (0..facts.len()).collect(),
            rdf_type,
        };
        for (i, f) in facts.iter().enumerate() {
            match f[1] {
                None => ix.any_pred.push(i),
                Some(p) => {
                    ix.by_pred.entry(p).or_default().push(i);
                    if p == rdf_type {
                        match f[2] {
                            Some(c) => ix.by_class.entry(c).or_default().push(i),
                            None => ix.any_class.push(i),
                        }
                    }
                }
            }
        }
        // a wildcard predicate can be rdf:type with any class
        ix.any_class.extend_from_slice(&ix.any_pred);
        ix
    }

    /// The facts an atom of known predicate `p` and object `o` can match: those of its
    /// bucket and those with a wildcard in its place.
    fn candidates(&self, p: Option<u64>, o: Option<u64>) -> impl Iterator<Item = usize> + '_ {
        let (bucket, wild): (&[usize], &[usize]) = match (p, o) {
            (Some(p), Some(c)) if p == self.rdf_type => (
                self.by_class.get(&c).map_or(&[], |v| v.as_slice()),
                &self.any_class,
            ),
            (Some(p), _) => (
                self.by_pred.get(&p).map_or(&[], |v| v.as_slice()),
                &self.any_pred,
            ),
            (None, _) => (&self.all, &[]),
        };
        bucket.iter().chain(wild).copied()
    }

    /// The entries the index holds, which stay within a small multiple of the facts.
    #[cfg(test)]
    fn entries(&self) -> usize {
        self.by_pred.values().map(Vec::len).sum::<usize>()
            + self.by_class.values().map(Vec::len).sum::<usize>()
            + self.any_pred.len()
            + self.any_class.len()
            + self.all.len()
    }
}

/// Abstract term value used in [`refine_schema`]'s bounded fixpoint.
///
/// Concretization relative to `critical`:
/// - `Exact(x)` denotes `{x}`.
/// - `NonCritical` denotes `U \ critical` (disjoint from `Exact(c)` whenever `c ∈ critical`).
/// - `Any` denotes `U` (every term, including `critical` terms), used for unbound variables
///   and unmodeled builtin outputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Abs {
    Exact(u64),
    NonCritical,
    Any,
}

impl Abs {
    fn from_pass2(opt: Option<u64>) -> Self {
        match opt {
            Some(c) => Abs::Exact(c),
            None => Abs::NonCritical,
        }
    }

    fn exact(self) -> Option<u64> {
        match self {
            Abs::Exact(c) => Some(c),
            Abs::NonCritical | Abs::Any => None,
        }
    }
}

/// Exact greatest lower bound in `{Exact(x), NonCritical, Any}` relative to `critical`.
#[inline]
fn abs_meet(a: Abs, b: Abs, critical: &FxHashSet<u64>) -> Option<Abs> {
    match (a, b) {
        (Abs::Any, x) | (x, Abs::Any) => Some(x),
        (Abs::Exact(x), Abs::Exact(y)) => (x == y).then_some(Abs::Exact(x)),
        (Abs::NonCritical, Abs::NonCritical) => Some(Abs::NonCritical),
        (Abs::Exact(x), Abs::NonCritical) | (Abs::NonCritical, Abs::Exact(x)) => {
            (!critical.contains(&x)).then_some(Abs::Exact(x))
        }
    }
}

/// Index over [`refine_schema`]'s `[Abs; 3]` facts by predicate and `rdf:type` class.
struct AbsIndex {
    by_pred: FxHashMap<u64, Vec<usize>>,
    non_crit_exact_preds: Vec<usize>,
    non_crit_pred: Vec<usize>,
    any_pred: Vec<usize>,
    by_class: FxHashMap<u64, Vec<usize>>,
    non_crit_exact_classes: Vec<usize>,
    non_crit_class: Vec<usize>,
    any_class: Vec<usize>,
    all: Vec<usize>,
    rdf_type: u64,
}

impl AbsIndex {
    fn new(facts: &[[Abs; 3]], rdf_type: u64, critical: &FxHashSet<u64>) -> Self {
        let mut ix = AbsIndex {
            by_pred: FxHashMap::default(),
            non_crit_exact_preds: Vec::new(),
            non_crit_pred: Vec::new(),
            any_pred: Vec::new(),
            by_class: FxHashMap::default(),
            non_crit_exact_classes: Vec::new(),
            non_crit_class: Vec::new(),
            any_class: Vec::new(),
            all: (0..facts.len()).collect(),
            rdf_type,
        };
        for (i, f) in facts.iter().enumerate() {
            match f[1] {
                Abs::Any => ix.any_pred.push(i),
                Abs::NonCritical => ix.non_crit_pred.push(i),
                Abs::Exact(p) => {
                    ix.by_pred.entry(p).or_default().push(i);
                    if !critical.contains(&p) {
                        ix.non_crit_exact_preds.push(i);
                    }
                    if p == rdf_type {
                        match f[2] {
                            Abs::Exact(c) => {
                                ix.by_class.entry(c).or_default().push(i);
                                if !critical.contains(&c) {
                                    ix.non_crit_exact_classes.push(i);
                                }
                            }
                            Abs::NonCritical => ix.non_crit_class.push(i),
                            Abs::Any => ix.any_class.push(i),
                        }
                    }
                }
            }
        }
        ix.any_class.extend_from_slice(&ix.any_pred);
        ix
    }

    fn candidates(
        &self,
        p: Abs,
        o: Abs,
        critical: &FxHashSet<u64>,
    ) -> impl Iterator<Item = usize> + '_ {
        let (a, b, c): (&[usize], &[usize], &[usize]) = match (p, o) {
            (Abs::Exact(p), Abs::Exact(cls)) if p == self.rdf_type => (
                self.by_class.get(&cls).map_or(&[], Vec::as_slice),
                &self.any_class,
                if critical.contains(&cls) {
                    &[]
                } else {
                    &self.non_crit_class
                },
            ),
            (Abs::Exact(p), Abs::NonCritical) if p == self.rdf_type => (
                &self.non_crit_exact_classes,
                &self.non_crit_class,
                &self.any_class,
            ),
            (Abs::Exact(p), _) if crate::ir::lower::is_key(p) => {
                (self.by_pred.get(&p).map_or(&[], Vec::as_slice), &[], &[])
            }
            (Abs::Exact(p), _) => (
                self.by_pred.get(&p).map_or(&[], Vec::as_slice),
                &self.any_pred,
                if critical.contains(&p) {
                    &[]
                } else {
                    &self.non_crit_pred
                },
            ),
            (Abs::NonCritical, _) => (
                &self.non_crit_exact_preds,
                &self.non_crit_pred,
                &self.any_pred,
            ),
            (Abs::Any, _) => (&self.all, &[], &[]),
        };
        a.iter().chain(b).chain(c).copied()
    }
}

/// The members of the abstract list whose head is `head`, followed through its
/// `rdf:rest` links, or `None` when a link leads to a non-exact node, so that the caller
/// takes the members of every list instead.
fn abs_list_members(
    facts: &[[Abs; 3]],
    index: &AbsIndex,
    head: u64,
    terms: &Terms,
    critical: &FxHashSet<u64>,
) -> Option<Vec<Abs>> {
    let mut members = Vec::new();
    let mut seen = FxHashSet::default();
    let mut nodes = vec![head];
    while let Some(node) = nodes.pop() {
        if !seen.insert(node) {
            continue;
        }
        for p in [terms.rdf_first, terms.rdf_rest] {
            for i in index.candidates(Abs::Exact(p), Abs::Any, critical) {
                let f = facts[i];
                if f[0] != Abs::Exact(node) || f[1] != Abs::Exact(p) {
                    continue;
                }
                if p == terms.rdf_first {
                    members.push(f[2]);
                } else {
                    nodes.push(f[2].exact()?);
                }
            }
        }
    }
    Some(members)
}

/// Abstract triple used by [`refine_schema`].
type AbstractFact = [Option<u64>; 3];

/// Maximum live triples inspected per predicate/class/object-predicate pair while
/// searching for a non-critical witness before conservatively emitting the wildcard.
const WITNESS_SCAN_LIMIT: usize = 64;

/// Maximum raw store rows inspected by a single witness probe (before graph/tombstone
/// filtering) before stopping early so excluded-graph or all-deleted ranges cannot
/// trigger full-store scans.
const WITNESS_RAW_LIMIT: u64 = 4096;

/// Maximum distinct-key index skips in Pass 2 before falling back to a full base scan.
const MAX_INDEXED_PROBES: usize = 1 << 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PassOutcome {
    Complete,
    Aborted,
    FallbackScan,
}

#[derive(Debug)]
enum ProbeStop {
    Cancelled,
    ProbeRawLimit,
    TotalRawLimit,
}

impl std::fmt::Display for ProbeStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProbeStop::Cancelled => f.write_str("refine_schema probe cancelled"),
            ProbeStop::ProbeRawLimit => f.write_str("refine_schema per-probe raw row limit"),
            ProbeStop::TotalRawLimit => f.write_str("refine_schema total raw row limit"),
        }
    }
}

impl std::error::Error for ProbeStop {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeResult {
    Completed,
    Stopped,
    Cancelled,
    ProbeRawLimit,
    TotalRawLimit,
}

#[allow(clippy::too_many_arguments)]
fn probe_base_metered(
    base: &crate::facts::Base,
    memo: &mut crate::facts::Memo,
    s: Option<u64>,
    p: Option<u64>,
    o: Option<u64>,
    cancel: &AtomicBool,
    total_raw: &mut u64,
    total_raw_limit: Option<u64>,
    probe_raw_limit: Option<u64>,
    f: impl FnMut(Triple) -> bool,
) -> anyhow::Result<ProbeResult> {
    let mut probe_raw = 0u64;
    let mut meter = |n: u64| -> anyhow::Result<()> {
        if cancel.load(Ordering::Relaxed) {
            return Err(anyhow::Error::new(ProbeStop::Cancelled));
        }
        *total_raw = total_raw.saturating_add(n);
        probe_raw = probe_raw.saturating_add(n);
        if total_raw_limit.is_some_and(|lim| *total_raw >= lim) {
            return Err(anyhow::Error::new(ProbeStop::TotalRawLimit));
        }
        if probe_raw_limit.is_some_and(|lim| probe_raw >= lim) {
            return Err(anyhow::Error::new(ProbeStop::ProbeRawLimit));
        }
        Ok(())
    };
    match base.for_each_with_metered(memo, s, p, o, &mut meter, f) {
        Ok(true) => Ok(ProbeResult::Completed),
        Ok(false) => Ok(ProbeResult::Stopped),
        Err(e) => match e.downcast_ref::<ProbeStop>() {
            Some(ProbeStop::Cancelled) => Ok(ProbeResult::Cancelled),
            Some(ProbeStop::ProbeRawLimit) => Ok(ProbeResult::ProbeRawLimit),
            Some(ProbeStop::TotalRawLimit) => Ok(ProbeResult::TotalRawLimit),
            None => Err(e),
        },
    }
}

/// Smallest value `v >= from` appearing in column 0 of `perm` in `snap`'s base blocks
/// or `delta.ins` (a candidate that may still be deleted in `delta.del` or outside
/// `Base`'s input graphs; callers verify liveness via `Base`).
fn next_col0(
    snap: &sparkles_core::store::Snapshot,
    perm: sparkles_core::index::Perm,
    from: u64,
) -> anyhow::Result<Option<u64>> {
    use std::ops::Bound;
    let mut next: Option<u64> = None;
    let idx = snap.perm(perm);
    let b = idx.blocks.partition_point(|m| m.last[0] < from);
    if b < idx.blocks.len() {
        if idx.blocks[b].first[0] >= from {
            next = Some(idx.blocks[b].first[0]);
        } else {
            let blk = snap.cache.get_cols(idx, b, 1 << 0)?;
            let i = blk.cols[0].partition_point(|&v| v < from);
            if i < blk.len() {
                next = Some(blk.cols[0][i]);
            }
        }
    }
    let pi = perm.index();
    let ins_next = snap.delta.ins[pi]
        .range((Bound::Included([from, 0, 0, 0]), Bound::Unbounded))
        .next()
        .map(|k| k[0]);
    Ok(match (next, ins_next) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    })
}

/// Smallest value `v >= from` appearing in column 1 of `perm` with column 0 equal to `c0`
/// in `snap`'s base blocks or `delta.ins`.
fn next_col1(
    snap: &sparkles_core::store::Snapshot,
    perm: sparkles_core::index::Perm,
    c0: u64,
    from: u64,
) -> anyhow::Result<Option<u64>> {
    use std::ops::Bound;
    let lo = [c0, from, 0, 0];
    let hi = [c0, u64::MAX, u64::MAX, u64::MAX];
    let mut next: Option<u64> = None;
    let idx = snap.perm(perm);
    let b = idx.blocks.partition_point(|m| m.last < lo);
    if b < idx.blocks.len() && idx.blocks[b].first <= hi {
        if idx.blocks[b].first >= lo {
            next = Some(idx.blocks[b].first[1]);
        } else {
            let blk = snap.cache.get_cols(idx, b, (1 << 0) | (1 << 1))?;
            let (s, e) = blk.key_range(&lo, &hi);
            if s < e {
                next = Some(blk.cols[1][s]);
            }
        }
    }
    let pi = perm.index();
    let ins_next = snap.delta.ins[pi]
        .range((Bound::Included(lo), Bound::Included(hi)))
        .next()
        .map(|k| k[1]);
    Ok(match (next, ins_next) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    })
}

fn visit_visible_graph(
    graph: &crate::graph::Graph,
    cancel: &AtomicBool,
    mut f: impl FnMut(Triple) -> bool,
) -> anyhow::Result<bool> {
    if let Some(base) = graph.base() {
        let mut stopped = false;
        let check = || -> sparkles_core::Result<()> {
            if cancel.load(Ordering::Relaxed) {
                return Err(sparkles_core::Error::Cancelled);
            }
            Ok(())
        };
        for g in base.graph_ids() {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let lo = sparkles_core::index::pad(&[g.0], 0);
            let hi = sparkles_core::index::pad(&[g.0], u64::MAX);
            let res = base.snap.scan_between_checked(
                sparkles_core::index::Perm::Gspo,
                lo,
                hi,
                check,
                |chunk| {
                    match chunk {
                        sparkles_core::store::Chunk::Block(b, s, e) => {
                            let cols = &b.cols;
                            for ((&subj, &pred), &obj) in
                                cols[1][s..e].iter().zip(&cols[2][s..e]).zip(&cols[3][s..e])
                            {
                                let t = [subj, pred, obj];
                                if !graph.hides_pred(t[1]) && !f(t) {
                                    stopped = true;
                                    return Ok(false);
                                }
                            }
                        }
                        sparkles_core::store::Chunk::Row(k) => {
                            let t = [k[1], k[2], k[3]];
                            if !graph.hides_pred(t[1]) && !f(t) {
                                stopped = true;
                                return Ok(false);
                            }
                        }
                    }
                    Ok(true)
                },
            );
            match res {
                Ok(()) => {}
                Err(sparkles_core::Error::Cancelled) => return Ok(false),
                Err(e) => return Err(e.into()),
            }
            if stopped {
                return Ok(false);
            }
        }
    }
    for row in graph.offset()..graph.len() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let t = graph.triple(row);
        if graph.alive(row) && !graph.hides_pred(t[1]) && !f(t) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn collect_pass1_full_scan(
    graph: &crate::graph::Graph,
    full: &Closed,
    terms: &Terms,
    facts_cap: usize,
    cancel: &AtomicBool,
    critical: &mut FxHashSet<u64>,
    schema_seen: &mut FxHashSet<Triple>,
) -> anyhow::Result<bool> {
    visit_visible_graph(graph, cancel, |t| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        critical.insert(t[1]);
        if full.closes(&Atom {
            s: Slot::Const(t[0]),
            p: Slot::Const(t[1]),
            o: Slot::Const(t[2]),
        }) {
            schema_seen.insert(t);
            critical.extend(t);
        }
        if t[1] == terms.rdf_first || t[1] == terms.rdf_rest {
            critical.extend(t);
        }
        critical.len() <= facts_cap && schema_seen.len() <= facts_cap
    })
}

#[allow(clippy::too_many_arguments)]
fn record_pass1_triple(
    t: Triple,
    full: &Closed,
    terms: &Terms,
    facts_cap: usize,
    cancel: &AtomicBool,
    critical: &mut FxHashSet<u64>,
    schema_seen: &mut FxHashSet<Triple>,
) -> bool {
    if cancel.load(Ordering::Relaxed) {
        return false;
    }
    critical.insert(t[1]);
    if full.closes(&Atom {
        s: Slot::Const(t[0]),
        p: Slot::Const(t[1]),
        o: Slot::Const(t[2]),
    }) {
        schema_seen.insert(t);
        critical.extend(t);
    }
    if t[1] == terms.rdf_first || t[1] == terms.rdf_rest {
        critical.extend(t);
    }
    critical.len() <= facts_cap && schema_seen.len() <= facts_cap
}

#[allow(clippy::too_many_arguments)]
fn collect_pass1_indexed(
    graph: &crate::graph::Graph,
    vocab: &Vocab,
    full: &Closed,
    terms: &Terms,
    rdf_type: u64,
    facts_cap: usize,
    cancel: &AtomicBool,
    critical: &mut FxHashSet<u64>,
    schema_seen: &mut FxHashSet<Triple>,
) -> anyhow::Result<PassOutcome> {
    if let Some(base) = graph.base()
        && base.len() > 0
    {
        let mut memo = crate::facts::Memo::default();
        let mut total_raw = 0u64;
        let total_raw_limit = (base.one_graph() || base.snap.len() > base.len() as u64)
            .then_some((base.len() as u64).max(WITNESS_RAW_LIMIT));
        let mut preds: Vec<u64> = Vec::with_capacity(vocab.schema.len() + 2);
        preds.extend(vocab.schema.iter().copied());
        for p in [terms.rdf_first, terms.rdf_rest] {
            if !vocab.schema.contains(&p) && !preds.contains(&p) {
                preds.push(p);
            }
        }
        for p in preds {
            if cancel.load(Ordering::Relaxed) {
                base.add_scans(memo.scans);
                return Ok(PassOutcome::Aborted);
            }
            if graph.hides_pred(p) {
                continue;
            }
            match probe_base_metered(
                base,
                &mut memo,
                None,
                Some(p),
                None,
                cancel,
                &mut total_raw,
                total_raw_limit,
                None,
                |t| record_pass1_triple(t, full, terms, facts_cap, cancel, critical, schema_seen),
            )? {
                ProbeResult::Completed => {}
                ProbeResult::Stopped | ProbeResult::Cancelled => {
                    base.add_scans(memo.scans);
                    return Ok(PassOutcome::Aborted);
                }
                ProbeResult::TotalRawLimit | ProbeResult::ProbeRawLimit => {
                    base.add_scans(memo.scans);
                    return Ok(PassOutcome::FallbackScan);
                }
            }
        }
        let rdf_type_scanned = vocab.schema.contains(&rdf_type)
            || rdf_type == terms.rdf_first
            || rdf_type == terms.rdf_rest;
        if !graph.hides_pred(rdf_type) && !rdf_type_scanned {
            for &c in &vocab.meta {
                if cancel.load(Ordering::Relaxed) {
                    base.add_scans(memo.scans);
                    return Ok(PassOutcome::Aborted);
                }
                match probe_base_metered(
                    base,
                    &mut memo,
                    None,
                    Some(rdf_type),
                    Some(c),
                    cancel,
                    &mut total_raw,
                    total_raw_limit,
                    None,
                    |t| {
                        record_pass1_triple(
                            t,
                            full,
                            terms,
                            facts_cap,
                            cancel,
                            critical,
                            schema_seen,
                        )
                    },
                )? {
                    ProbeResult::Completed => {}
                    ProbeResult::Stopped | ProbeResult::Cancelled => {
                        base.add_scans(memo.scans);
                        return Ok(PassOutcome::Aborted);
                    }
                    ProbeResult::TotalRawLimit | ProbeResult::ProbeRawLimit => {
                        base.add_scans(memo.scans);
                        return Ok(PassOutcome::FallbackScan);
                    }
                }
            }
        }
        // Record every visible predicate occurring in the base so `NonCritical` in
        // `refine_schema` is disjoint from every predicate in the graph.
        let mut pred_probes = 0usize;
        let mut from_p = 0u64;
        while let Some(p) = next_col0(&base.snap, sparkles_core::index::Perm::Pso, from_p)? {
            if cancel.load(Ordering::Relaxed) {
                base.add_scans(memo.scans);
                return Ok(PassOutcome::Aborted);
            }
            pred_probes += 1;
            if pred_probes > MAX_INDEXED_PROBES {
                base.add_scans(memo.scans);
                return Ok(PassOutcome::FallbackScan);
            }
            if !graph.hides_pred(p) && !critical.contains(&p) {
                let mut found = false;
                let mut cancelled = false;
                let res = probe_base_metered(
                    base,
                    &mut memo,
                    None,
                    Some(p),
                    None,
                    cancel,
                    &mut total_raw,
                    total_raw_limit,
                    Some(WITNESS_RAW_LIMIT),
                    |_| {
                        if cancel.load(Ordering::Relaxed) {
                            cancelled = true;
                            return false;
                        }
                        found = true;
                        false
                    },
                )?;
                match res {
                    ProbeResult::Cancelled => {
                        base.add_scans(memo.scans);
                        return Ok(PassOutcome::Aborted);
                    }
                    ProbeResult::TotalRawLimit | ProbeResult::ProbeRawLimit => {
                        base.add_scans(memo.scans);
                        return Ok(PassOutcome::FallbackScan);
                    }
                    ProbeResult::Completed | ProbeResult::Stopped => {}
                }
                if cancelled {
                    base.add_scans(memo.scans);
                    return Ok(PassOutcome::Aborted);
                }
                if found {
                    critical.insert(p);
                    if critical.len() > facts_cap {
                        base.add_scans(memo.scans);
                        return Ok(PassOutcome::Aborted);
                    }
                }
            }
            let Some(next) = p.checked_add(1) else {
                break;
            };
            from_p = next;
        }
        base.add_scans(memo.scans);
    }

    for row in graph.offset()..graph.len() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(PassOutcome::Aborted);
        }
        let t = graph.triple(row);
        if graph.alive(row)
            && !graph.hides_pred(t[1])
            && !record_pass1_triple(t, full, terms, facts_cap, cancel, critical, schema_seen)
        {
            return Ok(PassOutcome::Aborted);
        }
    }
    Ok(PassOutcome::Complete)
}

#[allow(clippy::too_many_arguments)]
fn collect_pass2_full_scan(
    graph: &crate::graph::Graph,
    rdf_type: u64,
    facts_cap: usize,
    cancel: &AtomicBool,
    critical: &FxHashSet<u64>,
    facts: &mut Vec<AbstractFact>,
    seen: &mut FxHashSet<AbstractFact>,
) -> anyhow::Result<bool> {
    visit_visible_graph(graph, cancel, |t| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let a = [
            critical.contains(&t[0]).then_some(t[0]),
            Some(t[1]),
            (t[1] == rdf_type || critical.contains(&t[2])).then_some(t[2]),
        ];
        if seen.insert(a) {
            facts.push(a);
        }
        facts.len() < facts_cap
    })
}

#[allow(clippy::too_many_arguments)]
fn collect_pass2_indexed(
    graph: &crate::graph::Graph,
    vocab: &Vocab,
    terms: &Terms,
    rdf_type: u64,
    facts_cap: usize,
    max_probes: usize,
    cancel: &AtomicBool,
    critical: &FxHashSet<u64>,
    facts: &mut Vec<AbstractFact>,
    seen: &mut FxHashSet<AbstractFact>,
) -> anyhow::Result<PassOutcome> {
    let mut emit = |a: AbstractFact| -> bool {
        if seen.insert(a) {
            facts.push(a);
        }
        facts.len() < facts_cap
    };

    if let Some(base) = graph.base()
        && base.len() > 0
    {
        let mut memo = crate::facts::Memo::default();
        let mut probes = 0usize;
        let mut total_raw = 0u64;
        let total_raw_limit = (base.one_graph() || base.snap.len() > base.len() as u64)
            .then_some((base.len() as u64).max(WITNESS_RAW_LIMIT));
        let is_schema_or_list_pred =
            |p: u64| vocab.schema.contains(&p) || p == terms.rdf_first || p == terms.rdf_rest;

        // Subset 1: triples whose subject is in `critical`.
        for &s in critical {
            if cancel.load(Ordering::Relaxed) {
                base.add_scans(memo.scans);
                return Ok(PassOutcome::Aborted);
            }
            probes += 1;
            if probes > max_probes {
                base.add_scans(memo.scans);
                return Ok(PassOutcome::FallbackScan);
            }
            let mut aborted = false;
            let res = probe_base_metered(
                base,
                &mut memo,
                Some(s),
                None,
                None,
                cancel,
                &mut total_raw,
                total_raw_limit,
                None,
                |t| {
                    if cancel.load(Ordering::Relaxed) {
                        aborted = true;
                        return false;
                    }
                    if graph.hides_pred(t[1]) {
                        return true;
                    }
                    let a = [
                        Some(t[0]),
                        Some(t[1]),
                        (t[1] == rdf_type || critical.contains(&t[2])).then_some(t[2]),
                    ];
                    if !emit(a) {
                        aborted = true;
                        return false;
                    }
                    true
                },
            )?;
            match res {
                ProbeResult::Completed => {}
                ProbeResult::Stopped if !aborted => {}
                ProbeResult::Stopped | ProbeResult::Cancelled => {
                    base.add_scans(memo.scans);
                    return Ok(PassOutcome::Aborted);
                }
                ProbeResult::TotalRawLimit | ProbeResult::ProbeRawLimit => {
                    base.add_scans(memo.scans);
                    return Ok(PassOutcome::FallbackScan);
                }
            }
        }

        // Subset 2: s not in `critical`, p == rdf_type -> [None, Some(rdf_type), Some(o)].
        if !graph.hides_pred(rdf_type) && !is_schema_or_list_pred(rdf_type) {
            let mut from_o = 0u64;
            while let Some(o) = next_col1(
                &base.snap,
                sparkles_core::index::Perm::Pos,
                rdf_type,
                from_o,
            )? {
                if cancel.load(Ordering::Relaxed) {
                    base.add_scans(memo.scans);
                    return Ok(PassOutcome::Aborted);
                }
                probes += 1;
                if probes > max_probes {
                    base.add_scans(memo.scans);
                    return Ok(PassOutcome::FallbackScan);
                }
                if !vocab.meta.contains(&o) {
                    let mut checked = 0usize;
                    let mut has_non_critical = false;
                    let mut cancelled = false;
                    let res = probe_base_metered(
                        base,
                        &mut memo,
                        None,
                        Some(rdf_type),
                        Some(o),
                        cancel,
                        &mut total_raw,
                        total_raw_limit,
                        Some(WITNESS_RAW_LIMIT),
                        |t| {
                            if cancel.load(Ordering::Relaxed) {
                                cancelled = true;
                                return false;
                            }
                            if !critical.contains(&t[0]) {
                                has_non_critical = true;
                                return false;
                            }
                            checked += 1;
                            if checked >= WITNESS_SCAN_LIMIT {
                                has_non_critical = true;
                                return false;
                            }
                            true
                        },
                    )?;
                    match res {
                        ProbeResult::Cancelled => {
                            base.add_scans(memo.scans);
                            return Ok(PassOutcome::Aborted);
                        }
                        ProbeResult::TotalRawLimit => {
                            base.add_scans(memo.scans);
                            return Ok(PassOutcome::FallbackScan);
                        }
                        ProbeResult::ProbeRawLimit => {
                            has_non_critical = true;
                        }
                        ProbeResult::Completed | ProbeResult::Stopped => {}
                    }
                    if cancelled {
                        base.add_scans(memo.scans);
                        return Ok(PassOutcome::Aborted);
                    }
                    if has_non_critical && !emit([None, Some(rdf_type), Some(o)]) {
                        base.add_scans(memo.scans);
                        return Ok(PassOutcome::Aborted);
                    }
                }
                let Some(next) = o.checked_add(1) else {
                    break;
                };
                from_o = next;
            }
        }

        // Subset 3: s not in `critical`, p != rdf_type, o in `critical` -> [None, Some(p), Some(o)].
        for &o in critical {
            if cancel.load(Ordering::Relaxed) {
                base.add_scans(memo.scans);
                return Ok(PassOutcome::Aborted);
            }
            let mut from_p = 0u64;
            while let Some(p) = next_col1(&base.snap, sparkles_core::index::Perm::Ops, o, from_p)? {
                if cancel.load(Ordering::Relaxed) {
                    base.add_scans(memo.scans);
                    return Ok(PassOutcome::Aborted);
                }
                probes += 1;
                if probes > max_probes {
                    base.add_scans(memo.scans);
                    return Ok(PassOutcome::FallbackScan);
                }
                if p != rdf_type && !graph.hides_pred(p) && !is_schema_or_list_pred(p) {
                    let mut checked = 0usize;
                    let mut has_non_critical = false;
                    let mut cancelled = false;
                    let res = probe_base_metered(
                        base,
                        &mut memo,
                        None,
                        Some(p),
                        Some(o),
                        cancel,
                        &mut total_raw,
                        total_raw_limit,
                        Some(WITNESS_RAW_LIMIT),
                        |t| {
                            if cancel.load(Ordering::Relaxed) {
                                cancelled = true;
                                return false;
                            }
                            if !critical.contains(&t[0]) {
                                has_non_critical = true;
                                return false;
                            }
                            checked += 1;
                            if checked >= WITNESS_SCAN_LIMIT {
                                has_non_critical = true;
                                return false;
                            }
                            true
                        },
                    )?;
                    match res {
                        ProbeResult::Cancelled => {
                            base.add_scans(memo.scans);
                            return Ok(PassOutcome::Aborted);
                        }
                        ProbeResult::TotalRawLimit => {
                            base.add_scans(memo.scans);
                            return Ok(PassOutcome::FallbackScan);
                        }
                        ProbeResult::ProbeRawLimit => {
                            has_non_critical = true;
                        }
                        ProbeResult::Completed | ProbeResult::Stopped => {}
                    }
                    if cancelled {
                        base.add_scans(memo.scans);
                        return Ok(PassOutcome::Aborted);
                    }
                    if has_non_critical && !emit([None, Some(p), Some(o)]) {
                        base.add_scans(memo.scans);
                        return Ok(PassOutcome::Aborted);
                    }
                }
                let Some(next) = p.checked_add(1) else {
                    break;
                };
                from_p = next;
            }
        }

        // Subset 4: s not in `critical`, p != rdf_type, o not in `critical` -> [None, Some(p), None].
        let mut from_p = 0u64;
        while let Some(p) = next_col0(&base.snap, sparkles_core::index::Perm::Pso, from_p)? {
            if cancel.load(Ordering::Relaxed) {
                base.add_scans(memo.scans);
                return Ok(PassOutcome::Aborted);
            }
            probes += 1;
            if probes > max_probes {
                base.add_scans(memo.scans);
                return Ok(PassOutcome::FallbackScan);
            }
            if p != rdf_type && !graph.hides_pred(p) && !is_schema_or_list_pred(p) {
                let mut checked = 0usize;
                let mut has_non_critical = false;
                let mut cancelled = false;
                let res = probe_base_metered(
                    base,
                    &mut memo,
                    None,
                    Some(p),
                    None,
                    cancel,
                    &mut total_raw,
                    total_raw_limit,
                    Some(WITNESS_RAW_LIMIT),
                    |t| {
                        if cancel.load(Ordering::Relaxed) {
                            cancelled = true;
                            return false;
                        }
                        if !critical.contains(&t[0]) && !critical.contains(&t[2]) {
                            has_non_critical = true;
                            return false;
                        }
                        checked += 1;
                        if checked >= WITNESS_SCAN_LIMIT {
                            has_non_critical = true;
                            return false;
                        }
                        true
                    },
                )?;
                match res {
                    ProbeResult::Cancelled => {
                        base.add_scans(memo.scans);
                        return Ok(PassOutcome::Aborted);
                    }
                    ProbeResult::TotalRawLimit => {
                        base.add_scans(memo.scans);
                        return Ok(PassOutcome::FallbackScan);
                    }
                    ProbeResult::ProbeRawLimit => {
                        has_non_critical = true;
                    }
                    ProbeResult::Completed | ProbeResult::Stopped => {}
                }
                if cancelled {
                    base.add_scans(memo.scans);
                    return Ok(PassOutcome::Aborted);
                }
                if has_non_critical && !emit([None, Some(p), None]) {
                    base.add_scans(memo.scans);
                    return Ok(PassOutcome::Aborted);
                }
            }
            let Some(next) = p.checked_add(1) else {
                break;
            };
            from_p = next;
        }

        base.add_scans(memo.scans);
    }

    // Live derived tier.
    for row in graph.offset()..graph.len() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(PassOutcome::Aborted);
        }
        let t = graph.triple(row);
        if graph.alive(row) && !graph.hides_pred(t[1]) {
            let a = [
                critical.contains(&t[0]).then_some(t[0]),
                Some(t[1]),
                (t[1] == rdf_type || critical.contains(&t[2])).then_some(t[2]),
            ];
            if !emit(a) {
                return Ok(PassOutcome::Aborted);
            }
        }
    }

    Ok(PassOutcome::Complete)
}

/// The finite abstraction keeps every schema/program constant, every predicate and
/// every type class. Other instance positions become `None` (any term). Concrete
/// instance rows are never inferred here. `equal`, `notEqual` and a `regex` with a
/// constant pattern rule out bindings their known values fail. Other tests are ignored
/// and their outputs remain wildcards, and a list's members are followed from its head
/// only while every list link has a concrete node, so the model can only overestimate
/// rule consequences. If either workspace cap is reached, retain the conservative
/// dependency answer (spec F17, item 911).
pub(crate) fn refine_schema(
    rules: &[CRule],
    vocab: &Vocab,
    terms: &Terms,
    graph: &crate::graph::Graph,
    closed: &mut Closed,
    budget: &Arc<Budget>,
    cancel: &AtomicBool,
) -> anyhow::Result<()> {
    let rdf_type = closed.rdf_type;
    const FACTS: usize = 1 << 14;
    const BINDINGS: usize = 1 << 14;
    let max_vars = rules.iter().map(|r| r.nvars).max().unwrap_or(0);
    // Include hash-table growth, old/new join buffers, per-binding Vec headers,
    // critical constants and the eventual closure sets, before any allocation.
    let bytes = FACTS
        .saturating_mul(1024)
        .saturating_add(BINDINGS.saturating_mul(max_vars.saturating_mul(96) + 256))
        .saturating_add((vocab.schema.len() + vocab.meta.len()).saturating_mul(128));
    let _held = Held::try_new(budget, bytes)?;
    let full = crate::specialize::closed(vocab, rdf_type);
    let mut critical = FxHashSet::default();
    let mut schema_seen = FxHashSet::default();
    // Every schema predicate, meta-class, `rdf:type`, and list predicate is critical so
    // `Abs::NonCritical` (`U \ critical`) can never stand for any of them.
    critical.insert(rdf_type);
    critical.insert(terms.rdf_first);
    critical.insert(terms.rdf_rest);
    critical.extend(vocab.schema.iter().copied());
    critical.extend(vocab.meta.iter().copied());
    if critical.len() > FACTS {
        return Ok(());
    }
    for r in rules {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        for a in &r.atoms {
            for s in [a.s, a.p, a.o] {
                if let Slot::Const(c) = s {
                    critical.insert(c);
                    if critical.len() > FACTS {
                        return Ok(());
                    }
                }
            }
        }
        for h in &r.head {
            let (s, p, o) = head_slots(h);
            for s in [s, p, o] {
                if let Slot::Const(c) = s {
                    critical.insert(c);
                    if critical.len() > FACTS {
                        return Ok(());
                    }
                }
            }
        }
        if critical.len() > FACTS {
            return Ok(());
        }
    }
    let prefer_full_scan = graph.base().is_some_and(|base| {
        base.len() <= 4096 && base.snap.len() > (base.len() as u64).saturating_mul(2)
    });
    let pass1 = if prefer_full_scan {
        PassOutcome::FallbackScan
    } else {
        collect_pass1_indexed(
            graph,
            vocab,
            &full,
            terms,
            rdf_type,
            FACTS,
            cancel,
            &mut critical,
            &mut schema_seen,
        )?
    };
    match pass1 {
        PassOutcome::Complete => {}
        PassOutcome::Aborted => return Ok(()),
        PassOutcome::FallbackScan => {
            if !collect_pass1_full_scan(
                graph,
                &full,
                terms,
                FACTS,
                cancel,
                &mut critical,
                &mut schema_seen,
            )? {
                return Ok(());
            }
        }
    }
    let mut facts: Vec<AbstractFact> = Vec::new();
    let mut seen = FxHashSet::default();
    let pass2 = if prefer_full_scan {
        PassOutcome::FallbackScan
    } else {
        collect_pass2_indexed(
            graph,
            vocab,
            terms,
            rdf_type,
            FACTS,
            MAX_INDEXED_PROBES,
            cancel,
            &critical,
            &mut facts,
            &mut seen,
        )?
    };
    match pass2 {
        PassOutcome::Complete => {}
        PassOutcome::Aborted => return Ok(()),
        PassOutcome::FallbackScan => {
            facts.clear();
            seen.clear();
            if !collect_pass2_full_scan(
                graph, rdf_type, FACTS, cancel, &critical, &mut facts, &mut seen,
            )? {
                return Ok(());
            }
        }
    }
    let mut abs_facts: Vec<[Abs; 3]> = facts
        .into_iter()
        .map(|f| {
            [
                Abs::from_pass2(f[0]),
                Abs::from_pass2(f[1]),
                Abs::from_pass2(f[2]),
            ]
        })
        .collect();
    let base_lists: FxHashSet<[Abs; 3]> = abs_facts
        .iter()
        .copied()
        .filter(|f| matches!(f[1], Abs::Exact(p) if p == terms.rdf_first || p == terms.rdf_rest))
        .collect();
    let mut abs_seen: FxHashSet<[Abs; 3]> = abs_facts.iter().copied().collect();
    drop(seen);
    loop {
        let before = abs_facts.len();
        // The facts by predicate, and the types by class, so that an atom whose predicate
        // or class is known visits only the facts it can match.
        let index = AbsIndex::new(&abs_facts, rdf_type, &critical);
        // whether every list link has a known node, so that a list's members can be
        // followed from its head rather than taken from every list
        let concrete_lists = abs_facts.iter().all(|f| match f[1] {
            Abs::Any => false,
            Abs::NonCritical => true,
            Abs::Exact(p) if p == terms.rdf_first || p == terms.rdf_rest => {
                matches!(f[0], Abs::Exact(_))
            }
            Abs::Exact(_) => true,
        });
        for r in rules {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            let mut bindings = vec![vec![Abs::Any; r.nvars]];
            for a in &r.atoms {
                let mut next = Vec::new();
                let mut unique = FxHashSet::default();
                for binding in &bindings {
                    let known = |s: Slot| match s {
                        Slot::Const(c) => Abs::Exact(c),
                        Slot::Var(v) => binding[v],
                        Slot::Any => Abs::Any,
                    };
                    for i in index.candidates(known(a.p), known(a.o), &critical) {
                        let fact = &abs_facts[i];
                        if cancel.load(Ordering::Relaxed) {
                            return Ok(());
                        }
                        // an atom with a variable predicate reads no relation row, as
                        // in evaluation (item 839)
                        if matches!(a.p, Slot::Var(_))
                            && fact[1].exact().is_some_and(crate::ir::lower::is_key)
                        {
                            continue;
                        }
                        let mut candidate = binding.clone();
                        let mut matches = true;
                        for (slot, value) in [a.s, a.p, a.o].into_iter().zip(*fact) {
                            let cur = match slot {
                                Slot::Const(c) => Abs::Exact(c),
                                Slot::Var(v) => candidate[v],
                                Slot::Any => Abs::Any,
                            };
                            let Some(refined) = abs_meet(cur, value, &critical) else {
                                matches = false;
                                break;
                            };
                            if let Slot::Var(v) = slot {
                                candidate[v] = refined;
                            }
                        }
                        if matches && unique.insert(candidate.clone()) {
                            next.push(candidate);
                            if next.len() >= BINDINGS {
                                return Ok(());
                            }
                        }
                    }
                }
                bindings = next;
                if bindings.is_empty() {
                    break;
                }
            }
            // Every actual list member is the object of a first link. Reading
            // all such links is an overestimate even for derived/malformed lists;
            // retain their constants instead of inventing arbitrary class values.
            for builtin in &r.builtins {
                if !matches!(
                    builtin.kind,
                    BuiltinKind::ListMember | BuiltinKind::ListEntry
                ) {
                    continue;
                }
                let output = if builtin.kind == BuiltinKind::ListMember {
                    1
                } else {
                    2
                };
                let mut next = Vec::new();
                let mut unique = FxHashSet::default();
                for binding in &bindings {
                    let head = match builtin.args.first() {
                        Some(Slot::Const(c)) => Some(*c),
                        Some(Slot::Var(v)) => binding[*v].exact(),
                        _ => None,
                    };
                    let members = head
                        .filter(|_| concrete_lists)
                        .and_then(|h| abs_list_members(&abs_facts, &index, h, terms, &critical));
                    let candidates: Box<dyn Iterator<Item = Abs>> = match &members {
                        Some(m) => Box::new(m.iter().copied()),
                        None => Box::new(
                            abs_facts
                                .iter()
                                .filter(|f| match f[1] {
                                    Abs::Any => true,
                                    Abs::Exact(p) => p == terms.rdf_first,
                                    Abs::NonCritical => false,
                                })
                                .map(|f| f[2]),
                        ),
                    };
                    for member in candidates {
                        if cancel.load(Ordering::Relaxed) {
                            return Ok(());
                        }
                        let slot = builtin.args[output];
                        let known = match slot {
                            Slot::Const(c) => Abs::Exact(c),
                            Slot::Var(v) => binding[v],
                            Slot::Any => Abs::Any,
                        };
                        if let (Some(a), Some(b)) = (known.exact(), member.exact())
                            && !crate::builtins::same_value(terms, a, b)
                        {
                            continue;
                        }
                        let mut candidate = binding.clone();
                        if let Slot::Var(v) = slot
                            && candidate[v] == Abs::Any
                        {
                            candidate[v] = member;
                        }
                        if unique.insert(candidate.clone()) {
                            next.push(candidate);
                            if next.len() >= BINDINGS {
                                return Ok(());
                            }
                        }
                    }
                }
                bindings = next;
            }
            // A relation tail's columns are read from its handle, and a head's tail is
            // the interned handle of its columns. An unknown handle or column leaves the
            // outputs wildcards, and a tail no derivation interned yet is a wildcard too.
            for builtin in &r.builtins {
                if !matches!(builtin.kind, BuiltinKind::RelTail | BuiltinKind::RelTuple) {
                    continue;
                }
                for binding in &mut bindings {
                    let value = |s: Slot, binding: &[Abs]| match s {
                        Slot::Const(c) => Some(c),
                        Slot::Var(v) => binding[v].exact(),
                        Slot::Any => None,
                    };
                    let key = builtin.args.get(1).and_then(|&s| value(s, binding));
                    if builtin.kind == BuiltinKind::RelTail {
                        let cols: Option<Vec<u64>> = builtin
                            .args
                            .first()
                            .and_then(|&h| value(h, binding))
                            .and_then(|h| terms.tail(h))
                            .filter(|(k, _)| Some(*k) == key)
                            .map(|(_, cols)| cols.collect());
                        for (j, &slot) in builtin.args.iter().enumerate().skip(2) {
                            if let Slot::Var(v) = slot
                                && binding[v] == Abs::Any
                                && let Some(c) = cols.as_ref().and_then(|c| c.get(j - 2).copied())
                            {
                                binding[v] = Abs::Exact(c);
                            }
                        }
                    } else if let Some(Slot::Var(v)) = builtin.args.first().copied()
                        && binding[v] == Abs::Any
                    {
                        let cols: Option<Vec<u64>> = builtin.args[2..]
                            .iter()
                            .map(|&c| value(c, binding))
                            .collect();
                        if let Some(h) = key
                            .zip(cols)
                            .and_then(|(k, cols)| terms.find_tail(k, &cols))
                        {
                            binding[v] = Abs::Exact(h);
                        }
                    }
                }
            }
            for binding in bindings {
                let value = |s: Slot| match s {
                    Slot::Const(c) => Abs::Exact(c),
                    Slot::Var(v) => binding[v],
                    Slot::Any => Abs::Any,
                };
                let impossible = r
                    .builtins
                    .iter()
                    .any(|b| match (b.kind, b.args.as_slice()) {
                        (BuiltinKind::NotEqual, [a, b]) => value(*a)
                            .exact()
                            .zip(value(*b).exact())
                            .is_some_and(|(a, b)| crate::builtins::same_value(terms, a, b)),
                        (BuiltinKind::Equal, [a, b]) => value(*a)
                            .exact()
                            .zip(value(*b).exact())
                            .is_some_and(|(a, b)| !crate::builtins::same_value(terms, a, b)),
                        // a constant pattern that a known text does not match
                        (BuiltinKind::Regex, [x, ..]) => b.regex.as_ref().is_some_and(|re| {
                            value(*x)
                                .exact()
                                .and_then(|x| terms.lexical(x))
                                .is_some_and(|text| !re.is_match(&text))
                        }),
                        _ => false,
                    });
                if impossible {
                    continue;
                }
                for h in &r.head {
                    let (s, p, o) = head_slots(h);
                    let fact = [value(s), value(p), value(o)];
                    if abs_seen.insert(fact) {
                        abs_facts.push(fact);
                        if abs_facts.len() >= FACTS {
                            return Ok(());
                        }
                    }
                }
            }
        }
        if before == abs_facts.len() {
            break;
        }
    }
    // A wildcard cannot prove a schema seed present. Concrete schema facts are
    // checked against the same visible graph; missing facts keep the relation open.
    let mut preds = full.preds;
    let mut classes = full.classes;
    for fact in abs_facts {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let present = match fact {
            [Abs::Exact(s), Abs::Exact(p), Abs::Exact(o)] => schema_seen.contains(&[s, p, o]),
            _ => false,
        };
        if present {
            continue;
        }
        // If rules can derive new RDF list cells (`rdf:first`/`rdf:rest`), list-reading
        // schema rules must not freeze the stored list during specialization.
        if matches!(fact[1], Abs::Exact(p) if p == terms.rdf_first || p == terms.rdf_rest)
            && !base_lists.contains(&fact)
        {
            preds.clear();
            classes.clear();
            break;
        }
        match fact[1] {
            Abs::Exact(p) if p == rdf_type => match fact[2] {
                Abs::Exact(c) => {
                    classes.remove(&c);
                }
                Abs::NonCritical => {
                    classes.retain(|c| critical.contains(c));
                }
                Abs::Any => classes.clear(),
            },
            Abs::Exact(p) => {
                preds.remove(&p);
            }
            Abs::NonCritical | Abs::Any => {
                preds.clear();
                classes.clear();
            }
        }
    }
    closed.preds = preds;
    closed.classes = classes;
    Ok(())
}

/// Whether rules derive `owl:sameAs` (`same_as`) and read it, which makes equality a
/// stage of its own.
pub(crate) fn equality(rules: &[CRule], same_as: u64) -> bool {
    rules.iter().any(|r| {
        r.head
            .iter()
            .any(|h| head_slots(h).1 == Slot::Const(same_as))
    }) && rules
        .iter()
        .any(|r| r.atoms.iter().any(|a| a.p == Slot::Const(same_as)))
}

/// What a demand program is for.
#[derive(Clone, Copy)]
pub(crate) enum Pass<'a> {
    /// a query over the rules as they are
    Plain,
    /// the schema of the rules' vocabulary, before the query (see [`crate::specialize`]):
    /// every copy reads instance facts as they are
    Schema,
    /// a query over rules specialized to the schema, which the schema pass derived in
    /// full
    Closed(&'a Closed),
}

/// The root keys of the schema pass with the values of their magic facts: every fact of
/// each schema predicate, and the `rdf:type` facts of each RDF, RDFS and OWL class of
/// properties and classes.
pub(crate) fn schema_roots(vocab: &Vocab, rdf_type: u64) -> Vec<(Key, [u64; 3])> {
    let mut preds: Vec<u64> = vocab.schema.iter().copied().collect();
    preds.sort_unstable();
    let mut classes: Vec<u64> = vocab.meta.iter().copied().collect();
    classes.sort_unstable();
    let mut out: Vec<(Key, [u64; 3])> = preds
        .into_iter()
        .map(|p| (Key::new(false, KeyP::Const(p), false), [0, p, 0]))
        .collect();
    out.extend(classes.into_iter().map(|c| {
        (
            Key::new(false, KeyP::Const(rdf_type), true).with_class(c),
            [0, rdf_type, c],
        )
    }));
    out
}

/// Make the demand program of `rules` for the query's keys `roots`. Magic predicates and
/// the dummy value are fresh blank nodes of `terms`.
///
/// With `linear` unset, linear recursion is not rewritten. Then every fact the program derives for a key has, among the facts derived, the
/// premises of an instance of the original rule (spec F18 §3.1), since the rewriting
/// derives the answers for the value asked for and not for the nodes it passes.
///
/// With `replay` set, the rules are a lowered program's with an IR feature (item 839),
/// which runs as `engine::run_program` runs it and reads a list again when its cells
/// arrive: a stage whose lists are not completed below asks for the list cells it reads.
#[cfg(test)]
pub(crate) fn transform(
    rules: &[CRule],
    terms: &Terms,
    roots: &[Key],
    est: Estimate<'_>,
    pass: Pass<'_>,
    linear: bool,
    replay: bool,
) -> Result<Program, TransformError> {
    transform_controlled(rules, terms, roots, est, pass, linear, replay, &mut || {
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_controlled(
    rules: &[CRule],
    terms: &Terms,
    roots: &[Key],
    est: Estimate<'_>,
    pass: Pass<'_>,
    linear: bool,
    replay: bool,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> Result<Program, TransformError> {
    // A lower stage of every derived list can depend on itself when a rule reads one
    // list to build another, which the keys cannot tell apart. The program is then made
    // again with lists read as the stage holds them (Codex re-review F17-P1 #3).
    // A program whose noValue lies on a cycle stays refused (second Codex re-review of
    // F17-P1, #2).
    match transform_in(rules, terms, roots, est, pass, true, linear, replay, check) {
        Err(TransformError::NotStratified) => {
            if negation_on_a_cycle_controlled(rules, terms, check)? {
                Err(TransformError::NotStratified)
            } else {
                transform_in(rules, terms, roots, est, pass, false, linear, replay, check)
            }
        }
        r => r,
    }
}

fn map_control_err(err: anyhow::Error) -> TransformError {
    if let Some(m) = BudgetFailure::from_anyhow(&err) {
        TransformError::Memory(m)
    } else {
        TransformError::Control(err)
    }
}

/// Whether a `noValue` of `rules` reads a pattern that depends on the head of its own
/// rule, over the dependencies of predicates, with `rdf:type` split by its constant class:
/// those of body atoms, of `noValue` patterns, of the facts a `listForAll` tests, and the
/// `rdf:first` and `rdf:rest` of the lists that builtins and head actions read. A
/// variable predicate stands for every predicate, and a variable class for every class.
#[cfg(test)]
pub(crate) fn negation_on_a_cycle(rules: &[CRule], terms: &Terms) -> bool {
    negation_on_a_cycle_controlled(rules, terms, &mut || Ok(())).unwrap_or(false)
}

fn negation_on_a_cycle_controlled(
    rules: &[CRule],
    terms: &Terms,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> Result<bool, TransformError> {
    // the nodes that read or give every predicate, and every class; the others are
    // constant predicates and classes
    const READS_ALL: usize = 0;
    const GIVES_ALL: usize = 1;
    const READS_TYPES: usize = 2;
    const GIVES_TYPES: usize = 3;
    const SPECIAL: usize = 4;
    let rdf_type = Some(
        terms
            .try_id_for_controlled(
                &oxrdf::Term::NamedNode(oxrdf::vocab::rdf::TYPE.into_owned()),
                &mut *check,
            )
            .map_err(map_control_err)?,
    );
    let mut ids: FxHashMap<(u64, Option<u64>), usize> = FxHashMap::default();
    let mut classes: Vec<usize> = Vec::new();
    let mut node = |p: Slot, o: Slot, head: bool| -> usize {
        let (all, types) = if head {
            (GIVES_ALL, GIVES_TYPES)
        } else {
            (READS_ALL, READS_TYPES)
        };
        let key = match p {
            Slot::Const(t) if Some(t) == rdf_type => match o {
                Slot::Const(c) => (t, Some(c)),
                _ => return types,
            },
            Slot::Const(p) => (p, None),
            _ => return all,
        };
        let n = ids.len() + SPECIAL;
        let id = *ids.entry(key).or_insert(n);
        if id == n && key.1.is_some() {
            classes.push(id);
        }
        id
    };
    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut negative: Vec<(usize, usize)> = Vec::new();
    for r in rules {
        let heads: Vec<usize> = r
            .head
            .iter()
            .map(|h| {
                let (_, p, o) = head_slots(h);
                node(p, o, true)
            })
            .collect();
        let mut deps: Vec<(usize, bool)> = r
            .atoms
            .iter()
            .map(|a| (node(a.p, a.o, false), false))
            .collect();
        for b in &r.builtins {
            if negates(b.kind) {
                let (_, p, o) = negated_pattern(b);
                deps.push((node(p, o, false), true));
            }
        }
        if reads_lists(r) {
            for p in [terms.rdf_first, terms.rdf_rest] {
                deps.push((node(Slot::Const(p), Slot::Any, false), false));
            }
        }
        // the facts a listForAll tests (third Codex re-review of F17-P1)
        for b in &r.builtins {
            for read in list_reads(b.kind, &b.args, None) {
                if let Read::Facts(_, p) = read {
                    deps.push((node(p, Slot::Any, false), false));
                }
            }
        }
        for &h in &heads {
            for &(d, neg) in &deps {
                edges.push((h, d));
                if neg {
                    negative.push((h, d));
                }
            }
        }
    }
    let n = ids.len() + SPECIAL;
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (h, d) in edges {
        adj[h].push(d);
    }
    // every constant depends on what a head of a variable predicate reads, and an atom
    // of a variable predicate reads every constant; a class likewise for heads and atoms
    // of `rdf:type` with a variable class
    // relations take no part, since no pattern with a variable predicate reaches them
    // (see `unifies`), as in `ir::strata`
    let mut keys = vec![false; n];
    for (&(p, _), &id) in &ids {
        keys[id] = crate::ir::lower::is_key(p);
    }
    for (i, a) in adj.iter_mut().enumerate().skip(SPECIAL) {
        if !keys[i] {
            a.push(GIVES_ALL);
        }
    }
    adj[READS_ALL].extend((SPECIAL..n).filter(|&i| !keys[i]));
    adj[READS_ALL].push(READS_TYPES);
    for &c in &classes {
        adj[c].push(GIVES_TYPES);
    }
    adj[READS_TYPES].extend(classes.iter().copied());
    adj[READS_TYPES].push(GIVES_TYPES);
    adj[GIVES_TYPES].push(GIVES_ALL);
    let reaches = |from: usize, to: usize| {
        let mut seen = vec![false; n];
        let mut stack = vec![from];
        while let Some(x) = stack.pop() {
            if x == to {
                return true;
            }
            if !std::mem::replace(&mut seen[x], true) {
                stack.extend(adj[x].iter().copied());
            }
        }
        false
    };
    Ok(negative.iter().any(|&(h, d)| reaches(d, h)))
}

#[allow(clippy::too_many_arguments)]
fn transform_in(
    rules: &[CRule],
    terms: &Terms,
    roots: &[Key],
    est: Estimate<'_>,
    pass: Pass<'_>,
    list_stages: bool,
    linear: bool,
    replay: bool,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> Result<Program, TransformError> {
    check().map_err(map_control_err)?;
    let closed = match pass {
        Pass::Closed(c) => Some(c),
        _ => None,
    };
    let kept: Vec<CRule>;
    let rules: &[CRule] = match closed {
        Some(c) => {
            kept = rules
                .iter()
                .filter(|r| !r.head.iter().all(|h| c.closes_head(h)))
                .map(CRule::clone_shallow)
                .collect();
            &kept
        }
        None => rules,
    };
    let dummy = terms.try_fresh_bnode().map_err(TransformError::Memory)?;
    let rdf_type = terms
        .try_id_for_controlled(
            &oxrdf::Term::NamedNode(oxrdf::vocab::rdf::TYPE.into_owned()),
            &mut *check,
        )
        .map_err(map_control_err)?;
    let vocab = Vocab::of_controlled(rules, terms, &mut *check).map_err(map_control_err)?;
    // equality as a lower stage, when rules derive owl:sameAs and read it
    let same_as = terms
        .try_id_for_controlled(
            &oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "http://www.w3.org/2002/07/owl#sameAs",
            )),
            &mut *check,
        )
        .map_err(map_control_err)?;
    let derives = |r: &CRule| {
        r.head
            .iter()
            .any(|h| head_slots(h).1 == Slot::Const(same_as))
    };
    // the schema pass reads owl:sameAs as it is: equality is a stage of the query's
    // program over the specialized rules
    let reads_eq = equality(rules, same_as);
    let eq = reads_eq && !matches!(pass, Pass::Schema);
    // the rules of the stages above equality: without those that only derive owl:sameAs
    let upper: Vec<CRule> = if reads_eq {
        rules
            .iter()
            .filter(|r| {
                !r.head
                    .iter()
                    .all(|h| head_slots(h).1 == Slot::Const(same_as))
            })
            .map(CRule::clone_shallow)
            .collect()
    } else {
        Vec::new()
    };
    let heads_of = |rs: &[CRule]| -> Vec<(Slot, Slot, Slot)> {
        rs.iter()
            .flat_map(|r| r.head.iter().map(head_slots))
            .collect()
    };
    // the first pass of equality: without the rules that read owl:sameAs to derive other
    // facts (the eq-rep-* rules), which can only fire once owl:sameAs holds a fact
    let first: Vec<CRule> = if eq {
        rules
            .iter()
            .filter(|r| derives(r) || !r.atoms.iter().any(|a| a.p == Slot::Const(same_as)))
            .map(CRule::clone_shallow)
            .collect()
    } else {
        Vec::new()
    };
    let all_heads = heads_of(rules);
    let upper_heads = heads_of(&upper);
    let first_heads = heads_of(&first);
    // 0: the query's stages, 1: equality in full, 2: equality's first pass
    let mut phase = 0;
    // the noValue builtins of the program, for the stratification check
    let no_values: usize = rules
        .iter()
        .map(|r| r.builtins.iter().filter(|b| negates(b.kind)).count())
        .sum::<usize>()
        + if list_stages && list_heads(rules, terms) {
            rules.iter().filter(|r| reads_lists(r)).count()
        } else {
            0
        };
    let mut stages: Vec<Stage> = Vec::new();
    let mut magic_preds = FxHashSet::default();
    let mut total = 0usize;
    let mut level: Vec<(Key, Option<[u64; 3]>)> = roots.iter().map(|k| (*k, None)).collect();
    loop {
        let mut only_if = None;
        if level.is_empty() {
            if !eq || phase == 2 {
                break;
            }
            // the equality stages, below every other: the full one runs only when the
            // first pass, evaluated before it, found owl:sameAs facts
            phase += 1;
            if phase == 1 {
                only_if = Some(same_as);
            }
            level = vec![(Key::new(false, KeyP::Const(same_as), false), Some([0; 3]))];
        }
        if stages.len() > no_values + 2 * eq as usize {
            return Err(TransformError::NotStratified);
        }
        let (stage_rules, heads, complete): (&[CRule], &[(Slot, Slot, Slot)], _) = match phase {
            0 if reads_eq => (&upper, &upper_heads, Some(same_as)),
            0 | 1 => (rules, &all_heads, None),
            _ => (&first, &first_heads, None),
        };
        let mut by_pred: FxHashMap<u64, Vec<usize>> = FxHashMap::default();
        let mut var_heads = Vec::new();
        for (ri, r) in stage_rules.iter().enumerate() {
            for h in &r.head {
                match head_slots(h).1 {
                    Slot::Const(p) => by_pred.entry(p).or_default().push(ri),
                    _ => var_heads.push(ri),
                }
            }
        }
        let mut b = StageBuilder {
            est,
            rdf_type,
            schema_fp: vocab.resolved_footprint(rdf_type),
            rules: stage_rules,
            heads: heads.to_vec(),
            by_pred,
            var_heads,
            complete,
            closed,
            // the lower stages of the schema pass complete the patterns its noValue
            // builtins read, instance facts included, so only its first stage reads
            // instance facts as they are
            schema_only: phase == 0 && stages.is_empty() && matches!(pass, Pass::Schema),
            terms,
            dummy,
            stage: Stage {
                rules: Vec::new(),
                magic: FxHashMap::default(),
                seeds: Vec::new(),
                only_if,
                equality: phase > 0,
            },
            todo: VecDeque::new(),
            magic_preds: &mut magic_preds,
            below: Vec::new(),
            below_seen: FxHashSet::default(),
            derived_lists: list_stages && phase == 0 && list_heads(stage_rules, terms),
            rewrite_linear: linear,
            replay,
        };
        let mut seeds: Vec<(Key, [u64; 3])> = Vec::new();
        for (k, vals) in &level {
            b.magic_of(*k)?;
            if let Some(v) = vals {
                seeds.push((*k, *v));
            }
        }
        let mut done: FxHashSet<Key> = FxHashSet::default();
        while let Some(k) = b.todo.pop_front() {
            if !done.insert(k) {
                continue;
            }
            b.adorn(k)?;
            if total + b.stage.rules.len() > MAX_RULES {
                return Err(TransformError::TooLarge(total + b.stage.rules.len()));
            }
        }
        let StageBuilder {
            mut stage, below, ..
        } = b;
        for (k, v) in seeds {
            let m = stage.magic[&k];
            stage.seeds.push(magic_fact(&k, m, dummy, v[0], v[1], v[2]));
        }
        total += stage.rules.len();
        stages.push(stage);
        level = below;
    }
    Ok(Program {
        stages,
        magic_preds,
        dummy,
        _compact_allocation: None,
    })
}

/// Why a demand program could not be made.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TransformError {
    #[error(
        "the rules are not stratified: a noValue reads facts that depend on its own rule, \
         so evaluating them on demand would depend on the order of evaluation"
    )]
    NotStratified,
    #[error("the demand program has {0} rules, more than the {MAX_RULES} allowed")]
    TooLarge(usize),
    #[error("{0}")]
    Memory(BudgetFailure),
    #[error("{0}")]
    Control(anyhow::Error),
}

#[cfg(test)]
#[path = "demand_schema_completeness_tests.rs"]
mod schema_completeness_tests;

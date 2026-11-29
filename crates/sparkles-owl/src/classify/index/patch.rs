//! The in-place patch of a kept OWL 2 EL run's index (roadmap item 1365).
//!
//! A run kept by the EL rules whose edit holds only class axioms patches the normalized
//! axioms of the last run (roadmap item 1254). Its index changes only where an expression
//! starts or stops occurring negatively or positively, where an inclusion appears or
//! vanishes, and where a disjointness set comes or goes. [`Counts`] holds, beside the
//! index, how often each expression occurs in each polarity, counted by the inclusions,
//! sets and keys that name it at the top and by the expressions above it that occur in
//! that polarity, and the told pairs that come from elsewhere than an inclusion. An edit
//! moves the counts, and an expression whose count passes between zero and one registers
//! or drops the rules a build gives it, which then reach its operands. The heads whose
//! told subsumers, conjunctions or negative existential restrictions change write their
//! new lists in place when they fit and at the end of the array when they do not, and
//! the array is compacted at the start of a later patch once more than half of it is
//! out of use. The disjointness table is grouped again when the edit changes a set,
//! since every set after a removed one takes a lower number. The patched index reads
//! the same rules as a build over the same axioms and interner.

use super::{BOTTOM, Ex, Head, Index, Interner, NO_HEAD, Node, Role, Span, TOP, group};
use rustc_hash::FxHashMap;

/// The occurrence counts of an index that a kept OWL 2 EL run patches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// for each expression, its negative occurrences: the inclusions with it on the
    /// left, the disjointness sets and keys with it as a member, and the expressions
    /// with it as an operand that occur negatively
    pub(in crate::classify) neg: Vec<u32>,
    /// for each expression, its positive occurrences: the inclusions with it on the
    /// right, the role ranges and the ranges that hold everywhere, and the expressions
    /// with it as an operand that occur positively. The range of a role is always
    /// positive, so a positive existential restriction does not count its range.
    pub(in crate::classify) pos: Vec<u32>,
    /// the told pairs that come from elsewhere than an inclusion, by how many sources
    /// give each
    pub(in crate::classify) extra: FxHashMap<(Ex, Ex), u32>,
    /// the entries of the told, conjunction and existential arrays outside every head's
    /// span
    pub(in crate::classify) garbage: [usize; 3],
    /// the roles and the data values of the interner when the index was built, which a
    /// patch may not add to
    roles: usize,
    vals: usize,
}

impl Counts {
    /// The bytes the counts hold.
    pub fn bytes(&self) -> usize {
        self.neg
            .capacity()
            .saturating_add(self.pos.capacity())
            .saturating_mul(4)
            .saturating_add(super::super::dl_clause::hash_table_bytes(
                self.extra.capacity(),
                std::mem::size_of::<((Ex, Ex), u32)>(),
            ))
    }

    /// The counts of the index `ix` built over `ax`, with `extra` the told pairs the
    /// build gave from elsewhere than an inclusion. `None` when an expression has an
    /// operand above it, which no interner gives.
    pub(super) fn of(
        ax: &super::Axioms,
        ix: &Index,
        it: &Interner,
        extra: &[(Ex, Ex)],
        everywhere: &[Ex],
    ) -> Option<Counts> {
        let n = it.nodes.len();
        let mut neg = vec![0u32; n];
        let mut pos = vec![0u32; n];
        for &(a, c) in &ax.subs {
            neg[a as usize] += 1;
            pos[c as usize] += 1;
        }
        for set in &ax.disjoint {
            for &e in set {
                neg[e as usize] += 1;
            }
        }
        for k in &ax.keys {
            neg[k.class as usize] += 1;
        }
        for &c in ix.roles.range.iter().flatten() {
            pos[c as usize] += 1;
        }
        for &c in everywhere {
            pos[c as usize] += 1;
        }
        // an operand is interned before the expressions above it, so one pass from the
        // last expression counts every edge once its parent's count is final
        for e in (0..n).rev() {
            let (nn, pp) = (neg[e] > 0, pos[e] > 0);
            if !nn && !pp {
                continue;
            }
            match it.nodes[e] {
                Node::Conj(a, b) => {
                    if a as usize >= e || b as usize >= e {
                        return None;
                    }
                    if nn {
                        neg[a as usize] += 1;
                        neg[b as usize] += 1;
                    }
                    if pp {
                        pos[a as usize] += 1;
                        pos[b as usize] += 1;
                    }
                }
                Node::Exist(_, f) => {
                    if f as usize >= e {
                        return None;
                    }
                    if nn {
                        neg[f as usize] += 1;
                    }
                    if pp {
                        pos[f as usize] += 1;
                    }
                }
                Node::Forall(_, f) => {
                    if f as usize >= e {
                        return None;
                    }
                    if pp {
                        pos[f as usize] += 1;
                    }
                }
                _ => {}
            }
        }
        let mut counted: FxHashMap<(Ex, Ex), u32> = FxHashMap::default();
        for &p in extra {
            *counted.entry(p).or_insert(0) += 1;
        }
        Some(Counts {
            neg,
            pos,
            extra: counted,
            garbage: [0; 3],
            roles: it.roles.len(),
            vals: it.vals.len(),
        })
    }
}

/// What an edit of class axioms changes in the normalized axioms that the index reads.
pub struct Edit<'a> {
    /// the inclusions of the removed axioms, once for each axiom that gave them
    pub gone: &'a [(Ex, Ex)],
    /// the inclusions of the added axioms
    pub new: &'a [(Ex, Ex)],
    /// the disjointness sets of the removed and the added axioms
    pub gone_sets: &'a [Vec<Ex>],
    pub new_sets: &'a [Vec<Ex>],
    /// the inclusions `a ⊑ c` with `a ≠ c` that the edit makes appear (`true`) or
    /// vanish among the held axioms
    pub toggles: &'a [((Ex, Ex), bool)],
    /// the disjointness sets of the held axioms after the edit, in their order, when the
    /// edit changes them
    pub sets: Option<&'a [Vec<Ex>]>,
}

/// A change to one entry of one head's list.
type Change<T> = (Ex, T, bool);

/// Why a patch did not apply. The index and its counts are then out of step, and the
/// caller drops them and builds the index.
#[derive(Debug, PartialEq, Eq)]
pub enum Miss {
    /// the index keeps no counts, or the edit reaches what the patch does not cover
    Uncovered,
    /// a count would pass below zero, so the counts do not hold what the edit removes
    Underflow,
    /// the run's deadline or cancellation came, or its memory budget refused
    Halt(super::super::Error),
}

struct Patch<'a> {
    ix: &'a mut Index,
    told: Vec<Change<Ex>>,
    conj: Vec<Change<(Ex, Ex)>>,
    exist: Vec<Change<(Role, Ex)>>,
    extra: FxHashMap<(Ex, Ex), i64>,
    stack: Vec<Ex>,
    work: usize,
    poll: &'a dyn Fn() -> Result<(), super::super::Error>,
}

/// The work between two polls of a patch.
const POLL_STEP: usize = 4096;

impl Patch<'_> {
    fn tick(&mut self) -> Result<(), Miss> {
        self.work += 1;
        if self.work.is_multiple_of(POLL_STEP) {
            (self.poll)().map_err(Miss::Halt)?;
        }
        Ok(())
    }

    fn counts(&mut self) -> &mut Counts {
        self.ix
            .counts
            .as_mut()
            .expect("a patched index keeps counts")
    }

    /// One more negative occurrence of `root`, which registers what a negative
    /// expression gives at each expression whose count leaves zero.
    fn neg_inc(&mut self, root: Ex, it: &Interner) -> Result<(), Miss> {
        self.stack.push(root);
        while let Some(e) = self.stack.pop() {
            self.tick()?;
            let c = &mut self.counts().neg[e as usize];
            *c += 1;
            if *c > 1 {
                continue;
            }
            match it.nodes[e as usize] {
                Node::Conj(a, b) => {
                    self.conj.push((a, (b, e), true));
                    self.conj.push((b, (a, e), true));
                    self.stack.push(b);
                    self.stack.push(a);
                }
                Node::Exist(r, f) => {
                    self.exist.push((f, (r, e), true));
                    self.stack.push(f);
                }
                Node::Class(_) | Node::Top | Node::Bottom => {}
                _ => return Err(Miss::Uncovered),
            }
        }
        Ok(())
    }

    /// One negative occurrence of `root` less.
    fn neg_dec(&mut self, root: Ex, it: &Interner) -> Result<(), Miss> {
        self.stack.push(root);
        while let Some(e) = self.stack.pop() {
            self.tick()?;
            let c = &mut self.counts().neg[e as usize];
            if *c == 0 {
                return Err(Miss::Underflow);
            }
            *c -= 1;
            if *c > 0 {
                continue;
            }
            match it.nodes[e as usize] {
                Node::Conj(a, b) => {
                    self.conj.push((a, (b, e), false));
                    self.conj.push((b, (a, e), false));
                    self.stack.push(b);
                    self.stack.push(a);
                }
                Node::Exist(r, f) => {
                    self.exist.push((f, (r, e), false));
                    self.stack.push(f);
                }
                Node::Class(_) | Node::Top | Node::Bottom => {}
                _ => return Err(Miss::Uncovered),
            }
        }
        Ok(())
    }

    /// One more positive occurrence of `root`, which gives each existential restriction
    /// whose count leaves zero its successor context and, over an empty role, the
    /// bottom class.
    fn pos_inc(&mut self, root: Ex, it: &mut Interner) -> Result<(), Miss> {
        self.stack.push(root);
        while let Some(e) = self.stack.pop() {
            self.tick()?;
            let c = &mut self.counts().pos[e as usize];
            *c += 1;
            if *c > 1 {
                continue;
            }
            match it.nodes[e as usize] {
                Node::Conj(a, b) => {
                    self.stack.push(b);
                    self.stack.push(a);
                }
                Node::Exist(r, f) => {
                    if matches!(it.nodes[f as usize], Node::Nominal(_)) {
                        return Err(Miss::Uncovered);
                    }
                    self.stack.push(f);
                    if self.ix.roles.is_empty_role(r) {
                        *self.extra.entry((e, BOTTOM)).or_insert(0) += 1;
                    }
                    let succ = match self.ix.roles.range.get(r as usize).copied().flatten() {
                        Some(range) => it.conj(f, range),
                        None => f,
                    };
                    self.set_succ(e, succ, it);
                }
                Node::Class(_) | Node::Top | Node::Bottom => {}
                _ => return Err(Miss::Uncovered),
            }
        }
        Ok(())
    }

    /// One positive occurrence of `root` less.
    fn pos_dec(&mut self, root: Ex, it: &Interner) -> Result<(), Miss> {
        self.stack.push(root);
        while let Some(e) = self.stack.pop() {
            self.tick()?;
            let c = &mut self.counts().pos[e as usize];
            if *c == 0 {
                return Err(Miss::Underflow);
            }
            *c -= 1;
            if *c > 0 {
                continue;
            }
            match it.nodes[e as usize] {
                Node::Conj(a, b) => {
                    self.stack.push(b);
                    self.stack.push(a);
                }
                Node::Exist(r, f) => {
                    if matches!(it.nodes[f as usize], Node::Nominal(_)) {
                        return Err(Miss::Uncovered);
                    }
                    self.stack.push(f);
                    if self.ix.roles.is_empty_role(r) {
                        *self.extra.entry((e, BOTTOM)).or_insert(0) -= 1;
                    }
                    self.set_succ(e, f, it);
                }
                Node::Class(_) | Node::Top | Node::Bottom => {}
                _ => return Err(Miss::Uncovered),
            }
        }
        Ok(())
    }

    /// Sets the successor of `e`, growing the heads to an expression the patch interned.
    fn set_succ(&mut self, e: Ex, succ: Ex, it: &Interner) {
        grow_heads(&mut self.ix.heads, it);
        self.ix.heads[e as usize].succ = succ;
    }
}

/// The head that a build gives an expression with no rules.
fn bare(node: Node) -> Head {
    Head {
        node,
        succ: match node {
            Node::Exist(_, f) => f,
            _ => TOP,
        },
        ..NO_HEAD
    }
}

/// Grows `heads` to the interner's expressions with the heads a build gives them.
fn grow_heads(heads: &mut Vec<Head>, it: &Interner) {
    let from = heads.len();
    if from < it.nodes.len() {
        heads.extend(it.nodes[from..].iter().map(|&n| bare(n)));
    }
}

/// Applies the changes `ch`, sorted by head, to the lists of `table`. A head's new list
/// keeps the order a build gives it: sorted, and for the told subsumers without
/// repeats. It is written over the old one when it fits and at the end otherwise.
fn apply_table<T: Copy + Ord>(
    heads: &mut [Head],
    flat: &mut Vec<T>,
    garbage: &mut usize,
    ch: &mut [Change<T>],
    span: impl Fn(&mut Head) -> &mut Span,
    set: bool,
    tick: &mut dyn FnMut() -> Result<(), Miss>,
) -> Result<(), Miss> {
    // for one entry, its additions before its removals, since an expression the edit
    // registers and drops again gives both
    ch.sort_unstable_by_key(|&(h, v, on)| (h, v, !on));
    let mut list: Vec<T> = Vec::new();
    let mut i = 0;
    while i < ch.len() {
        let h = ch[i].0;
        let mut j = i;
        while j < ch.len() && ch[j].0 == h {
            j += 1;
        }
        let s = *span(&mut heads[h as usize]);
        list.clear();
        list.extend_from_slice(s.of(flat));
        for &(_, v, on) in &ch[i..j] {
            tick()?;
            if on {
                if !(set && list.contains(&v)) {
                    list.push(v);
                }
            } else {
                match list.iter().position(|&x| x == v) {
                    Some(p) => {
                        list.swap_remove(p);
                    }
                    None => return Err(Miss::Underflow),
                }
            }
        }
        list.sort_unstable();
        let (old, new) = (s.len as usize, list.len());
        let start = if new <= old {
            let at = s.start as usize;
            flat[at..at + new].copy_from_slice(&list);
            *garbage += old - new;
            s.start
        } else {
            // a list that does not fit lays the array out again with some room to spare
            // rather than letting it double
            if flat.len() + new > flat.capacity() {
                relayout(heads, flat, garbage, &span, new);
            }
            let at = u32::try_from(flat.len()).map_err(|_| Miss::Uncovered)?;
            flat.extend_from_slice(&list);
            *garbage += old;
            at
        };
        *span(&mut heads[h as usize]) = Span {
            start: if new == 0 { 0 } else { start },
            len: new as u32,
        };
        i = j;
    }
    Ok(())
}

/// Lays the lists of `table` out again in the order of the heads, as a build does,
/// once more than half of the array is out of use.
fn compact<T: Copy>(
    heads: &mut [Head],
    flat: &mut Vec<T>,
    garbage: &mut usize,
    span: impl Fn(&mut Head) -> &mut Span,
) {
    if *garbage == 0 || *garbage * 2 <= flat.len() {
        return;
    }
    relayout(heads, flat, garbage, &span, 0);
}

/// Lays the lists of `table` out again in the order of the heads, with room for `more`
/// entries and an eighth of the live ones beside them, so that a patch that spills a
/// list neither doubles the array nor lays it out again at every edit.
fn relayout<T: Copy>(
    heads: &mut [Head],
    flat: &mut Vec<T>,
    garbage: &mut usize,
    span: &impl Fn(&mut Head) -> &mut Span,
    more: usize,
) {
    let live = flat.len() - *garbage;
    let mut out = Vec::with_capacity(live + more + live / 8 + 64);
    for h in heads.iter_mut() {
        let s = *span(h);
        let at = out.len() as u32;
        out.extend_from_slice(s.of(flat));
        *span(h) = Span {
            start: if s.len == 0 { 0 } else { at },
            len: s.len,
        };
    }
    *flat = out;
    *garbage = 0;
}

impl Index {
    /// Patches the index of the last run of a kept OWL 2 EL run with an edit of class
    /// axioms (roadmap item 1365), over the interner of the new run, whose normalization
    /// of the edit interned the edit's expressions. `has_sub` says whether the held
    /// axioms give an inclusion after the edit. After an `Err` the index and its counts
    /// are out of step and the caller drops the index.
    pub(in crate::classify) fn patch(
        &mut self,
        edit: &Edit<'_>,
        has_sub: &dyn Fn((Ex, Ex)) -> bool,
        it: &mut Interner,
        poll: &dyn Fn() -> Result<(), super::super::Error>,
    ) -> Result<(), Miss> {
        let Some(c) = self.counts.as_ref() else {
            return Err(Miss::Uncovered);
        };
        if c.roles != it.roles.len()
            || c.vals != it.vals.len()
            || c.neg.len() != self.heads.len()
            || self.horn.is_some()
            || self.dl.is_some()
            || self.dt.is_some()
            || self.top_chain.is_some()
            || self.tops.iter().any(Option::is_some)
        {
            return Err(Miss::Uncovered);
        }
        // the expressions interned since the build, by the edit's normalization, take
        // the heads of expressions without rules, which only those the patch covers do
        if it.nodes[self.heads.len().min(it.nodes.len())..]
            .iter()
            .any(|n| {
                !matches!(
                    n,
                    Node::Class(_) | Node::Conj(..) | Node::Exist(..) | Node::Top | Node::Bottom
                )
            })
        {
            return Err(Miss::Uncovered);
        }
        // the arrays that the last patches left half out of use are laid out again
        {
            let c = self.counts.as_mut().expect("counts");
            let [g_told, g_conj, g_exist] = &mut c.garbage;
            compact(&mut self.heads, &mut self.told, g_told, |h| &mut h.told);
            compact(&mut self.heads, &mut self.conj, g_conj, |h| &mut h.conj);
            compact(&mut self.heads, &mut self.exist, g_exist, |h| &mut h.exist);
        }
        grow_heads(&mut self.heads, it);
        let n = it.nodes.len();
        {
            let c = self.counts.as_mut().expect("counts");
            c.neg.resize(n, 0);
            c.pos.resize(n, 0);
        }
        let mut p = Patch {
            ix: self,
            told: Vec::new(),
            conj: Vec::new(),
            exist: Vec::new(),
            extra: FxHashMap::default(),
            stack: Vec::new(),
            work: 0,
            poll,
        };
        // the additions first, so that an expression that the edit moves from one axiom
        // to another keeps its rules
        for &(a, c) in edit.new {
            p.neg_inc(a, it)?;
            p.pos_inc(c, it)?;
        }
        for &e in edit.new_sets.iter().flatten() {
            p.neg_inc(e, it)?;
        }
        for &(a, c) in edit.gone {
            p.neg_dec(a, it)?;
            p.pos_dec(c, it)?;
        }
        for &e in edit.gone_sets.iter().flatten() {
            p.neg_dec(e, it)?;
        }
        // the told pairs whose sources passed between none and some
        let toggled: FxHashMap<(Ex, Ex), bool> = edit.toggles.iter().copied().collect();
        let mut pairs: Vec<(Ex, Ex)> = toggled.keys().copied().collect();
        pairs.extend(p.extra.iter().filter(|(_, d)| **d != 0).map(|(k, _)| *k));
        pairs.sort_unstable();
        pairs.dedup();
        for pair in pairs {
            p.tick()?;
            let sub_after = pair.0 != pair.1 && has_sub(pair);
            let sub_before = pair.0 != pair.1
                && match toggled.get(&pair) {
                    Some(&on) => !on,
                    None => sub_after,
                };
            let d = p.extra.get(&pair).copied().unwrap_or(0);
            let was = p.counts().extra.get(&pair).copied().unwrap_or(0);
            let now = i64::from(was) + d;
            if now < 0 {
                return Err(Miss::Underflow);
            }
            let now = now as u32;
            let extra = &mut p.counts().extra;
            if now == 0 {
                extra.remove(&pair);
            } else {
                extra.insert(pair, now);
            }
            let (before, after) = (sub_before || was > 0, sub_after || now > 0);
            if before != after {
                p.told.push((pair.0, pair.1, after));
            }
        }
        let Patch {
            ix,
            mut told,
            mut conj,
            mut exist,
            mut work,
            ..
        } = p;
        grow_heads(&mut ix.heads, it);
        {
            let c = ix.counts.as_mut().expect("counts");
            c.neg.resize(ix.heads.len(), 0);
            c.pos.resize(ix.heads.len(), 0);
        }
        let mut tick = || -> Result<(), Miss> {
            work += 1;
            if work.is_multiple_of(POLL_STEP) {
                poll().map_err(Miss::Halt)?;
            }
            Ok(())
        };
        let c = ix.counts.as_mut().expect("counts");
        let [g_told, g_conj, g_exist] = &mut c.garbage;
        apply_table(
            &mut ix.heads,
            &mut ix.told,
            g_told,
            &mut told,
            |h| &mut h.told,
            true,
            &mut tick,
        )?;
        apply_table(
            &mut ix.heads,
            &mut ix.conj,
            g_conj,
            &mut conj,
            |h| &mut h.conj,
            false,
            &mut tick,
        )?;
        apply_table(
            &mut ix.heads,
            &mut ix.exist,
            g_exist,
            &mut exist,
            |h| &mut h.exist,
            false,
            &mut tick,
        )?;
        if let Some(sets) = edit.sets {
            let mut disj: Vec<(Ex, u32)> = Vec::new();
            for (s, set) in sets.iter().enumerate() {
                for &e in set {
                    tick()?;
                    disj.push((e, s as u32));
                }
            }
            for h in ix.heads.iter_mut() {
                h.disj = Span::default();
            }
            ix.disjoint = group(&disj, |h| &mut h.disj, &mut ix.heads);
        }
        // the accounting root that a build takes from the interner
        ix.numeric_ledger = it.ranges.ledger.clone();
        Ok(())
    }

    /// The live entries of the told, conjunction and existential arrays, which a build
    /// of the same axioms gives, without what patches left out of use.
    pub(super) fn spilled(&self) -> [usize; 3] {
        self.counts.as_ref().map_or([0; 3], |c| c.garbage)
    }
}

#[cfg(test)]
impl Index {
    /// Asserts that a patched index reads the rules of `b`, an index built over the same
    /// axioms and interner with counts: the same heads, lists and other tables, the same
    /// logical size, and the same counts.
    pub(in crate::classify) fn assert_patch_equivalent(&self, b: &Index) {
        assert_eq!(self.heads.len(), b.heads.len(), "heads");
        for (e, (x, y)) in self.heads.iter().zip(&b.heads).enumerate() {
            assert_eq!(x.node, y.node, "node of {e}");
            assert_eq!(x.succ, y.succ, "successor of {e}");
            assert_eq!(self.told_of(x), b.told_of(y), "told subsumers of {e}");
            assert_eq!(self.conj_of(x), b.conj_of(y), "conjunctions of {e}");
            assert_eq!(self.exist_of(x), b.exist_of(y), "existentials of {e}");
        }
        // the sets of each member, by their members, since a patch keeps the order of
        // the held sets while a build follows the order of the axioms
        let sets = |ix: &Index| {
            let mut sets: Vec<Vec<Ex>> = Vec::new();
            for (e, h) in ix.heads.iter().enumerate() {
                for &s in ix.disjoint_of(h) {
                    if sets.len() <= s as usize {
                        sets.resize(s as usize + 1, Vec::new());
                    }
                    sets[s as usize].push(e as Ex);
                }
            }
            ix.heads
                .iter()
                .map(|h| {
                    let mut of: Vec<Vec<Ex>> = ix
                        .disjoint_of(h)
                        .iter()
                        .map(|&s| sets[s as usize].clone())
                        .collect();
                    of.sort();
                    of
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(sets(self), sets(b), "disjointness sets");
        assert_eq!(self.selfs, b.selfs, "self restrictions");
        assert_eq!(self.universal, b.universal, "universal restrictions");
        assert_eq!(self.nominals, b.nominals, "nominals");
        assert_eq!(self.anonymous, b.anonymous, "anonymous individuals");
        assert_eq!(self.nominal_selfs, b.nominal_selfs);
        assert_eq!(self.tops, b.tops);
        assert_eq!(self.keys.len(), b.keys.len(), "keys");
        assert_eq!(self.vals.len(), b.vals.len(), "data values");
        assert_eq!(
            self.neg_data.len(),
            b.neg_data.len(),
            "negative data restrictions"
        );
        assert_eq!(self.roles.range, b.roles.range, "role ranges");
        assert_eq!(self.roles.sup, b.roles.sup, "role hierarchy");
        assert!(self.horn.is_none() && self.dl.is_none() && self.dt.is_none());
        assert_eq!(self.logical_bytes(), b.logical_bytes(), "logical bytes");
        let (x, y) = (
            self.counts.as_deref().expect("patched counts"),
            b.counts.as_deref().expect("built counts"),
        );
        assert_eq!(x.neg, y.neg, "negative counts");
        assert_eq!(x.pos, y.pos, "positive counts");
        assert_eq!(x.extra, y.extra, "other told sources");
        let live = |ix: &Index| {
            [
                ix.told.len() - ix.spilled()[0],
                ix.conj.len() - ix.spilled()[1],
                ix.exist.len() - ix.spilled()[2],
            ]
        };
        assert_eq!(live(self), live(b), "live entries");
    }

    /// The entries of the told array out of use, and its length.
    pub(in crate::classify) fn told_garbage(&self) -> (usize, usize) {
        (self.spilled()[0], self.told.len())
    }
}

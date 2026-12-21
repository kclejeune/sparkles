//! Rule-body planning from sampled bindings (spec F23, roadmap item 939).
//!
//! The greedy planner of [`plan`](super::plan) places, at each step, the atom with the
//! fewest estimated matches, and estimates each atom from averages: the rows of its
//! predicate over the predicate's distinct subjects or objects, and a fixed share of an
//! average predicate's rows for an atom whose predicate is a variable. The averages are
//! wrong where the rule itself says which values the atom is asked for. `prp-key` binds
//! the class and the key property from the ontology, and the greedy order then joins the
//! class's members with themselves before it reads a key value, since the average class
//! is small and the average predicate is not.
//!
//! This planner follows the bindings instead. It keeps a sample of up to [`SAMPLE`]
//! bindings of the steps placed so far, taken from the facts the plan will read, and
//! takes as an atom's estimate the mean number of candidates the atom has under those
//! bindings, counted in the derived tier's orders and the store's index. It places the
//! atom with the fewest, extends each sampled binding by facts of that atom, and goes on.
//! Builtins are placed as the greedy planner places them. A variable that a builtin
//! binds has no sampled value, and an atom that reads one keeps the greedy planner's
//! estimate, as does every atom once the sample has no binding left.
//!
//! A sample costs probes of the indexes, so the planner draws one only where it can pay.
//! A body with a variable predicate is always sampled, since the greedy estimate of such
//! an atom is a guess. A body whose predicates are all constants has estimates from the
//! statistics of its relations, and is sampled only when those put its plan at
//! [`LARGE_COST`] candidates or more. The planner then walks the greedy order with a
//! sample of four bindings first, and keeps it when they put its cost below [`MIN_COST`]
//! candidates, so that a plan that is cheap anyway pays for one short walk and no search.
//! Otherwise it searches as above, and its order replaces the greedy order only when the
//! sample puts its cost at no more than the greedy order's divided by [`SAVING`], and
//! when it needs no order over the whole tier by subject or object that the greedy order
//! does not. Bodies of fewer than [`MIN_ATOMS`] atoms keep the greedy order: the choice
//! among two atoms is which one reads the smaller relation, which the greedy planner's
//! counts already decide.
//! The sample is drawn at fixed places, so that a run plans the same way each time. In
//! the derived tier those are evenly spaced candidates in the order of their ids, which
//! is the same however the facts fall into runs, so the sampled orders follow the facts
//! and not the runs. After a deletion a bounded walk counts live rows and
//! samples in live-id order. A larger probe keeps the greedy plan. In the
//! store the places are the starts of blocks along a scan, which are fixed for a
//! snapshot. The same quads in other blocks, after another sequence of loads or a
//! compaction, can give another sample and another order.
//!
//! The order of a body's atoms changes the work of an evaluation and the order in which
//! it derives its facts, and never the facts. One kind of rule is the exception, and it
//! keeps the greedy order: a builtin checks a variable that is bound already by value,
//! so that the integer 3 passes for the decimal 3.0, where an atom matches the term
//! itself, and a variable that a builtin binds and that an atom also holds, or that
//! another builtin also binds, would be generated in one order and checked in another
//! ([`order_matters`]).
//!
//! A plan's probes are bounded. A read of the store stops at the end of one block of
//! its scan, and earlier at the block, the segment or the row of the snapshot's delta
//! that takes it past [`SAMPLE_ROWS`](crate::facts::SAMPLE_ROWS) rows, whatever share
//! of the rows belongs to other graphs. A sample of a relation makes one such read per
//! start, and a count reads the index's blocks at the two ends of its range at most.
//! The allowance counts the blocks, segments and delta rows a scan delivers, so a read
//! can enter more rows than its allowance by one of them, and a scan that merges the
//! delta can decode more than it delivers, as [`Base::sample`](crate::facts::Base::sample)
//! says. A
//! plan makes at most [`PROBES`] probes, and the facts they keep are charged to the
//! run's memory budget, [`PROBE_BYTES`] each, until the iteration is planned. A plan that
//! needs more probes, or more memory than the budget has left, or whose costs
//! overflow, or that fails to read the store, keeps the greedy order. The planner's
//! scans of the store count in the run's scans.

use super::*;
use crate::facts::UNCOUNTED;
use std::sync::atomic::AtomicU64;

/// The bindings the sample keeps.
pub(crate) const SAMPLE: usize = 16;
/// The bindings of the first walk of the greedy order, which only decides whether the
/// plan is large enough for a full sample and a search.
const FIRST_SAMPLE: usize = 4;
/// The candidates of the derived tier a probe reads for its facts.
const VISIT: usize = 64;
/// The places of a scan of the store that a binding's facts are sampled from. The facts
/// of the derived tier are sampled at evenly spaced candidates, which costs a read of
/// memory each. A fact of the store costs the decoding of its part of a block, and so
/// does each later probe with the values it binds, so the sample takes runs of
/// neighbouring facts from a few places: neighbours share their blocks, in this scan and
/// often in the scans their values lead to.
const STORE_STARTS: usize = 4;
/// The sampled order replaces the greedy order only when its sampled cost is at most
/// the greedy order's divided by this.
pub(crate) const SAVING: f64 = 2.0;
/// Bodies with fewer atoms keep the greedy order.
pub(crate) const MIN_ATOMS: usize = 3;
/// A body whose predicates are all constants is sampled only when the greedy planner's
/// own estimates put its plan above this many candidates. A probe of the store decodes a
/// part of a block, some tens of microseconds, and a walk of a body of six atoms makes
/// about a hundred, so the walk costs under a hundredth of a plan of this size.
pub(crate) const LARGE_COST: f64 = 2_000_000.0;
/// A greedy order whose sampled cost is below this many candidates is kept without a
/// search for another. The search counts each remaining atom under each sampled binding
/// at each step, some hundreds of index probes for a body of six atoms, which is the
/// work of an evaluation of this size.
pub(crate) const MIN_COST: f64 = 50_000.0;

/// The probes one plan may make. The first walk, the walk of the greedy order and the
/// search of a body of `n` atoms make at most `(4 + 16) * n + 16 * n * (n + 1) / 2`,
/// which is under this for bodies of up to 14 atoms. A longer body that needs more
/// keeps the greedy order.
pub(crate) const PROBES: usize = 2048;
/// The bytes a probe is charged to the run's memory budget, an upper bound of what it
/// keeps: at most [`SAMPLE`] facts of 24 bytes in a buffer of their number, the 48
/// bytes of its count and its buffer's header, and its entry of 64 bytes in the plan's
/// table, which a table at its lowest load and its copy while it grows make 300 at
/// most. The buffers a probe works in, of at most 64 facts, are freed before the next
/// probe and are not charged.
pub(crate) const PROBE_BYTES: usize = 1024;

/// Whether every body of [`MIN_ATOMS`] atoms or more is sampled and searched, whatever
/// its plan costs, which a test sets.
static SEARCH_ALL: AtomicBool = AtomicBool::new(false);

/// Sample and search every body of [`MIN_ATOMS`] atoms or more in the runs of this
/// process, whatever its plan costs. Tests on small inputs set it, since their plans
/// are all below [`LARGE_COST`] and [`MIN_COST`].
#[cfg(any(test, feature = "bench-internals"))]
pub(crate) fn search_all(on: bool) {
    SEARCH_ALL.store(on, Ordering::Relaxed);
}

/// The plans of this process that took the sampled order, for tests that must know the
/// sampled orders ran.
static CHANGED: AtomicU64 = AtomicU64::new(0);

/// The plans of this process that took the sampled order so far.
#[cfg(any(test, feature = "bench-internals"))]
pub(crate) fn changed_plans() -> u64 {
    CHANGED.load(Ordering::Relaxed)
}

/// The cost of an order by the greedy planner's estimates: the candidates its steps
/// visit, as [`Walk::run`] counts them from the sample.
fn estimated_cost(g: &Graph, rule: &CRule, ranges: &[(u32, u32)], order: &[usize]) -> f64 {
    let mut bound = vec![false; rule.nvars];
    let mut builtins: Vec<usize> = (0..rule.builtins.len()).collect();
    let mut scratch = Vec::new();
    let (mut card, mut cost) = (1.0f64, 0.0f64);
    for &i in order {
        place_builtins(rule, &mut bound, &mut builtins, &mut scratch);
        let a = &rule.atoms[i];
        let fanout = estimate(a, &bound, ranges[i], Some(g));
        cost += card * fanout.max(1.0);
        card *= fanout;
        bind_atom(a, &mut bound);
    }
    cost
}

/// The steps of the atoms in `order`, with each builtin placed as soon as its inputs are
/// bound, as [`plan_with`] places them. `None` when a builtin's inputs are never bound.
pub(crate) fn steps_in_order(
    rule: &CRule,
    ranges: &[(u32, u32)],
    order: &[usize],
) -> Option<Vec<Step>> {
    let mut bound = vec![false; rule.nvars];
    let mut steps = Vec::with_capacity(rule.atoms.len() + rule.builtins.len());
    let mut left: Vec<usize> = (0..rule.builtins.len()).collect();
    for &i in order {
        place_builtins(rule, &mut bound, &mut left, &mut steps);
        bind_atom(&rule.atoms[i], &mut bound);
        steps.push(Step::Atom {
            atom: i,
            lo: ranges[i].0,
            hi: ranges[i].1,
        });
    }
    place_builtins(rule, &mut bound, &mut left, &mut steps);
    left.is_empty().then_some(steps)
}

fn place_builtins(rule: &CRule, bound: &mut [bool], left: &mut Vec<usize>, steps: &mut Vec<Step>) {
    let mut progress = true;
    while progress {
        progress = false;
        left.retain(|&j| {
            let f = &rule.builtins[j];
            if f.inputs.iter().all(|&v| bound[v]) {
                steps.push(Step::Builtin(j));
                for &v in &f.outputs {
                    bound[v] = true;
                }
                progress = true;
                false
            } else {
                true
            }
        });
    }
}

fn bind_atom(a: &Atom, bound: &mut [bool]) {
    for s in [a.s, a.p, a.o] {
        if let Slot::Var(v) = s {
            bound[v] = true;
        }
    }
}

/// The atoms of `steps`, in their order.
fn atom_order(steps: &[Step]) -> Vec<usize> {
    steps
        .iter()
        .filter_map(|s| match *s {
            Step::Atom { atom, .. } => Some(atom),
            Step::Builtin(_) => None,
        })
        .collect()
}

/// Whether the order of the rule's atoms can change what the rule derives. A builtin
/// that is given a bound variable where it binds one checks the variable by value
/// ([`Eval::bind_and_continue`]), so that the integer 3 passes for the decimal 3.0, and
/// an atom matches the term itself. A variable that a builtin binds and that an atom
/// also holds, or that another builtin also binds, is therefore generated in one order
/// and checked in another, and the two can differ in the facts they derive and in the
/// terms of those facts.
pub(crate) fn order_matters(rule: &CRule) -> bool {
    rule.builtins.iter().enumerate().any(|(j, f)| {
        f.outputs.iter().any(|&v| {
            // A check stays a check if one required input can only be
            // supplied by an atom that binds this output at the same time.
            let contains = |a: &Atom, x| [a.s, a.p, a.o].contains(&Slot::Var(x));
            if f.inputs.iter().any(|&x| {
                x == v
                    || (!rule.builtins.iter().any(|b| b.outputs.contains(&x))
                        && rule.atoms.iter().any(|a| contains(a, x))
                        && rule.atoms.iter().all(|a| !contains(a, x) || contains(a, v)))
            }) {
                return false;
            }
            let holds = |s: Slot| s == Slot::Var(v);
            rule.atoms
                .iter()
                .any(|a| holds(a.s) || holds(a.p) || holds(a.o))
                || rule
                    .builtins
                    .iter()
                    .enumerate()
                    .any(|(k, other)| k != j && other.outputs.contains(&v))
        })
    })
}

/// Whether an order of sampled cost `cost` replaces the greedy order of sampled cost
/// `greedy`: when it costs at most the greedy order's cost divided by [`SAVING`]. Costs
/// that overflowed, or that are not numbers, say nothing, and the greedy order stays.
fn saves(cost: f64, greedy: f64) -> bool {
    cost.is_finite() && greedy.is_finite() && cost * SAVING <= greedy
}

/// The plan of `rule` over `ranges`: the greedy planner's, or the sampled order when
/// the sample makes it at least [`SAVING`] times cheaper. The flag says which.
#[cfg(test)]
pub(crate) fn plan(g: &Graph, rule: &CRule, ranges: &[(u32, u32)]) -> Option<(Vec<Step>, bool)> {
    plan_within(g, rule, ranges, PROBES)
}

/// [`plan`] with at most `probes` probes.
#[cfg(test)]
fn plan_within(
    g: &Graph,
    rule: &CRule,
    ranges: &[(u32, u32)],
    probes: usize,
) -> Option<(Vec<Step>, bool)> {
    plan_cached(g, rule, ranges, &mut Samples::new(g, None), probes)
}

/// All plans here read one immutable snapshot. The key includes the old/delta
/// split. A failed probe never enters this table.
pub(super) struct Samples<'a> {
    memo: Memo,
    probes: FxHashMap<Pattern, std::rc::Rc<Probe>>,
    held: Held,
    limits: Option<&'a Limits>,
}

impl<'a> Samples<'a> {
    pub(super) fn new(g: &Graph, limits: Option<&'a Limits>) -> Self {
        Self {
            memo: Memo::default(),
            probes: FxHashMap::default(),
            held: Held::new(g.budget()),
            limits,
        }
    }

    fn stopped(&self) -> bool {
        self.limits.is_some_and(Limits::stopped)
    }
}

pub(super) fn plan_cached(
    g: &Graph,
    rule: &CRule,
    ranges: &[(u32, u32)],
    cache: &mut Samples<'_>,
    probes: usize,
) -> Option<(Vec<Step>, bool)> {
    let greedy = super::plan(rule, ranges, Some(g))?;
    if rule.atoms.len() < MIN_ATOMS || order_matters(rule) || cache.stopped() {
        return Some((greedy, false));
    }
    let greedy_order = atom_order(&greedy);
    // a body whose predicates are all constants has estimates from its relations'
    // statistics, and the sample is drawn for it only when they make the plan a large one
    let guessed = rule.atoms.iter().any(|a| !matches!(a.p, Slot::Const(_)));
    let search_all = SEARCH_ALL.load(Ordering::Relaxed);
    if !search_all && !guessed && estimated_cost(g, rule, ranges, &greedy_order) < LARGE_COST {
        return Some((greedy, false));
    }
    // Include the previous and extended samples and their ordering scratch.
    let bytes = rule
        .nvars
        .checked_mul(size_of::<u64>())
        .and_then(|n| n.checked_add(size_of::<Vec<u64>>()))
        .and_then(|n| n.checked_mul(4 * SAMPLE + 1))
        .and_then(|n| {
            n.checked_add(
                rule.atoms
                    .len()
                    .checked_add(rule.builtins.len())?
                    .checked_mul(128)?,
            )
        });
    let Some(_scratch) = bytes.and_then(|n| Held::try_new(g.budget(), n).ok()) else {
        return Some((greedy, false));
    };
    let mut walk = Walk {
        g,
        rule,
        ranges,
        cache,
        limit: probes,
        spent: false,
    };
    let chosen = (|| {
        // the greedy order first, with a few bindings: an order they find cheap is kept
        // without a search for another, which would cost more than it could save
        if !search_all && walk.run(Some(&greedy_order), FIRST_SAMPLE).1 < MIN_COST {
            return None;
        }
        let (_, greedy_cost) = walk.run(Some(&greedy_order), SAMPLE);
        let (order, cost) = walk.run(None, SAMPLE);
        // a walk that ran out of probes or of memory, or failed to read the store, has
        // no estimate, and neither has one whose statistics hold a count that the index
        // could not give
        let uncounted = g.base().is_some_and(|b| b.uncounted());
        if walk.spent || uncounted || order == greedy_order || !saves(cost, greedy_cost) {
            return None;
        }
        let steps = steps_in_order(rule, ranges, &order)?;
        let (s, o) = index_needs(rule, &steps);
        let (gs, go) = index_needs(rule, &greedy);
        if (s && !gs) || (o && !go) {
            return None;
        }
        tracing::trace!(
            rule = %rule.name,
            greedy = ?greedy_order,
            sampled = ?order,
            greedy_cost,
            cost,
            "sampled order"
        );
        CHANGED.fetch_add(1, Ordering::Relaxed);
        Some(steps)
    })();
    if let Some(b) = g.base() {
        b.add_scans(std::mem::take(&mut cache.memo.scans));
    }
    Some(match chosen {
        Some(steps) => (steps, true),
        None => (greedy, false),
    })
}

/// A pattern and its rows: the key of a probe.
type Pattern = ([Option<u64>; 3], u32, u32);

/// What a probe of a pattern found: its candidates, and the first few facts among them.
struct Probe {
    count: f64,
    facts: Vec<Triple>,
}

struct Walk<'a, 'l> {
    g: &'a Graph,
    rule: &'a CRule,
    ranges: &'a [(u32, u32)],
    cache: &'a mut Samples<'l>,
    /// the probes the plan may make
    limit: usize,
    /// whether the plan ran out of probes or of memory, or a read of the store failed:
    /// its probes are empty from then on, and it keeps the greedy order
    spent: bool,
}

impl Walk<'_, '_> {
    /// Walk an order of the rule's atoms with a sample of its bindings: `forced` when
    /// given, and otherwise the order that places the atom with the fewest sampled
    /// candidates at each step. Returns the order and its cost, the candidates its steps
    /// are estimated to visit. The sample keeps `keep` bindings.
    fn run(&mut self, forced: Option<&[usize]>, keep: usize) -> (Vec<usize>, f64) {
        let rule = self.rule;
        let mut bound = vec![false; rule.nvars];
        // the variables the sampled bindings have values of
        let mut known = vec![false; rule.nvars];
        let mut sample: Vec<Vec<u64>> = vec![vec![0u64; rule.nvars]];
        let mut left: Vec<usize> = (0..rule.atoms.len()).collect();
        let mut builtins: Vec<usize> = (0..rule.builtins.len()).collect();
        let mut order = Vec::with_capacity(left.len());
        let (mut card, mut cost) = (1.0f64, 0.0f64);
        let mut scratch = Vec::new();
        while !left.is_empty() {
            if self.spent || self.cache.stopped() {
                self.spent = true;
                return (order, f64::INFINITY);
            }
            place_builtins(rule, &mut bound, &mut builtins, &mut scratch);
            let (at, fanout) = match forced {
                Some(f) => {
                    let i = f[order.len()];
                    let at = left.iter().position(|&x| x == i).unwrap();
                    (at, self.fanout(i, &bound, &known, &sample))
                }
                None => {
                    // the fewest sampled candidates, then the greedy planner's choice
                    let mut best: Option<(usize, f64, f64)> = None;
                    for (at, &i) in left.iter().enumerate() {
                        if self.spent || self.cache.stopped() {
                            self.spent = true;
                            return (order, f64::INFINITY);
                        }
                        let f = self.fanout(i, &bound, &known, &sample);
                        let e = estimate(&rule.atoms[i], &bound, self.ranges[i], Some(self.g));
                        let better = match best {
                            None => true,
                            Some((_, bf, be)) => {
                                f.total_cmp(&bf).then(e.total_cmp(&be)) == std::cmp::Ordering::Less
                            }
                        };
                        if better {
                            best = Some((at, f, e));
                        }
                    }
                    let (at, f, _) = best.unwrap();
                    (at, f)
                }
            };
            let i = left.remove(at);
            // every binding of the prefix asks the atom once, and reads its candidates
            cost += card * fanout.max(1.0);
            card *= fanout;
            sample = self.extend(i, &bound, &sample, keep);
            let a = &rule.atoms[i];
            bind_atom(a, &mut bound);
            if !sample.is_empty() {
                bind_atom(a, &mut known);
            }
            order.push(i);
        }
        (order, cost)
    }

    /// The pattern of `a` under the binding `b`: the values of its subject, predicate and
    /// object, and whether a position holds a variable that is bound without a sampled
    /// value.
    fn pattern(a: &Atom, b: &[u64], bound: &[bool]) -> ([Option<u64>; 3], bool) {
        let mut blind = false;
        let v = [a.s, a.p, a.o].map(|s| match s {
            Slot::Const(c) => Some(c),
            Slot::Any => None,
            Slot::Var(v) if b[v] != 0 => Some(b[v]),
            Slot::Var(v) => {
                blind |= bound[v];
                None
            }
        });
        (v, blind)
    }

    /// The candidates atom `i` has under a binding of the steps so far: the mean over the
    /// sample, or the greedy planner's estimate when the sample cannot say.
    fn fanout(&mut self, i: usize, bound: &[bool], known: &[bool], sample: &[Vec<u64>]) -> f64 {
        let a = &self.rule.atoms[i];
        let (lo, hi) = self.ranges[i];
        let statistical = estimate(a, bound, (lo, hi), Some(self.g));
        // a variable bound by a builtin has no sampled value, and a pattern without a
        // predicate is counted over the whole tier only when its order exists
        let unknown = |s: Slot| matches!(s, Slot::Var(v) if bound[v] && !known[v]);
        let no_predicate = match a.p {
            Slot::Const(_) => false,
            Slot::Var(v) => !known[v],
            Slot::Any => true,
        };
        if sample.is_empty() || no_predicate || unknown(a.s) || unknown(a.o) {
            return statistical;
        }
        let mut total = 0.0;
        for b in sample {
            let (pattern, _) = Self::pattern(a, b, bound);
            total += self.probe(pattern, lo, hi).count;
        }
        total / sample.len() as f64
    }

    /// The candidates of a pattern in the rows `[lo, hi)` and up to [`SAMPLE`] facts
    /// among them, from one read of the derived tier's order and one of the store's
    /// index where the store's facts are few. A pattern with a predicate alone, or with
    /// nothing bound, takes its count from the statistics and its facts from along the
    /// relation.
    fn probe(&mut self, pattern: [Option<u64>; 3], lo: u32, hi: u32) -> std::rc::Rc<Probe> {
        if let Some(p) = self.cache.probes.get(&(pattern, lo, hi)) {
            return p.clone();
        }
        if !self.spent
            && (self.cache.probes.len() >= self.limit
                || self.cache.held.try_grow(PROBE_BYTES).is_err())
        {
            self.spent = true;
        }
        if self.spent {
            return std::rc::Rc::new(Probe {
                count: 0.0,
                facts: Vec::new(),
            });
        }
        let mut p = self.probe_now(pattern, lo, hi);
        // a buffer of the facts' number, whatever the one they were gathered in holds
        p.facts = p.facts.as_slice().to_vec();
        let p = std::rc::Rc::new(p);
        if !self.spent {
            self.cache.probes.insert((pattern, lo, hi), p.clone());
        } else {
            self.cache.held.shrink(PROBE_BYTES);
        }
        p
    }

    fn probe_now(&mut self, [s, p, o]: [Option<u64>; 3], lo: u32, hi: u32) -> Probe {
        let g = self.g;
        let base = g.base().filter(|_| g.reads_base(lo, hi));
        let matches = |t: &Triple| {
            s.is_none_or(|x| x == t[0])
                && p.is_none_or(|x| x == t[1])
                && o.is_none_or(|x| x == t[2])
        };
        let mut facts: Vec<Triple> = Vec::new();
        if let (Some(s), Some(p), Some(o)) = (s, p, o) {
            // a membership test
            let t = [s, p, o];
            let held = g
                .cands(Some(s), Some(p), Some(o), lo, hi)
                .iter()
                .any(|id| g.alive(id))
                || base.is_some_and(|b| match b.contains_with(&mut self.cache.memo, &t) {
                    Ok(held) => held,
                    Err(_) => {
                        self.spent = true;
                        false
                    }
                });
            if held {
                facts.push(t);
            }
            return Probe {
                count: facts.len() as f64,
                facts,
            };
        }
        let cands = g.cands(s, p, o, lo, hi);
        let derived = if g.dead_rows() == 0 {
            for id in cands.spread(VISIT) {
                let t = g.triple(id);
                if matches(&t) {
                    facts.push(t);
                }
            }
            cands.count()
        } else {
            // Bound even filtered ranges by their physical length. Use a
            // second pass to keep the same spacing as a compacted tier.
            if cands.len() > 4096 {
                self.spent = true;
                return Probe { count: 0.0, facts };
            }
            let mut live = 0usize;
            for (i, id) in cands.iter().enumerate() {
                if i.is_multiple_of(VISIT) && self.cache.stopped() {
                    self.spent = true;
                    return Probe { count: 0.0, facts };
                }
                live += usize::from(g.alive(id));
            }
            let step = live.div_ceil(VISIT).max(1);
            let mut ordinal = 0usize;
            for (i, id) in cands.iter().enumerate() {
                if i.is_multiple_of(VISIT) && self.cache.stopped() {
                    self.spent = true;
                    return Probe { count: 0.0, facts };
                }
                if !g.alive(id) {
                    continue;
                }
                if ordinal.is_multiple_of(step) {
                    let t = g.triple(id);
                    if matches(&t) {
                        facts.push(t);
                    }
                }
                ordinal += 1;
            }
            live
        } as f64;
        if facts.len() > SAMPLE {
            let step = facts.len().div_ceil(SAMPLE);
            facts = facts.into_iter().step_by(step).collect();
        }
        let Some(base) = base else {
            return Probe {
                count: derived,
                facts,
            };
        };
        if s.is_none() && o.is_none() {
            // a relation, or every fact: the statistics count it, and its facts come from
            // a few places along it
            let stored = match p {
                Some(p) => base.count_p(p),
                None => base.len() as u64,
            };
            self.spent |= stored >= UNCOUNTED;
            let stored = stored as f64;
            let want = SAMPLE - facts.len().min(SAMPLE / 2);
            let mut some = Vec::new();
            let read = base.sample(&mut self.cache.memo, [s, p, o], want, STORE_STARTS, |t| {
                some.push(t);
                true
            });
            self.spent |= read.is_err();
            mix(&mut facts, some);
            return Probe {
                count: derived + stored,
                facts,
            };
        }
        // a probe with a subject or an object: its first facts, which are all of them
        // when they are few, and then the read counted them. A read that stops before
        // the end of the pattern's range, at the end of its block or of its allowance of
        // rows, leaves the count to the index.
        let mut some = Vec::new();
        let read = base.sample(&mut self.cache.memo, [s, p, o], SAMPLE + 1, 1, |t| {
            some.push(t);
            true
        });
        let whole = read.unwrap_or_else(|_| {
            self.spent = true;
            true
        });
        let stored = if whole && some.len() <= SAMPLE {
            some.len() as f64
        } else {
            some.truncate(SAMPLE);
            let n = base.count(s, p, o);
            self.spent |= n >= UNCOUNTED;
            n as f64
        };
        mix(&mut facts, some);
        Probe {
            count: derived + stored,
            facts,
        }
    }

    /// The sample after atom `i`: bindings of `sample` extended by facts of the atom.
    fn extend(
        &mut self,
        i: usize,
        bound: &[bool],
        sample: &[Vec<u64>],
        keep: usize,
    ) -> Vec<Vec<u64>> {
        if sample.is_empty() {
            return Vec::new();
        }
        let g = self.g;
        let a = &self.rule.atoms[i];
        let (lo, hi) = self.ranges[i];
        let hidden = !matches!(a.p, Slot::Const(_));
        // a few facts for each binding, and more when the bindings are few
        let want = (2 * keep).div_ceil(sample.len()).clamp(1, keep);
        let mut out: Vec<Vec<u64>> = Vec::new();
        for b in sample {
            let (pattern, _) = Self::pattern(a, b, bound);
            let probe = self.probe(pattern, lo, hi);
            let mut got = 0;
            for t in &probe.facts {
                if hidden && g.is_hidden(t[1]) {
                    continue;
                }
                if let Some(nb) = extended(a, *t, b) {
                    out.push(nb);
                    got += 1;
                    if got == want {
                        break;
                    }
                }
            }
        }
        if out.len() > keep {
            let step = out.len().div_ceil(keep);
            out = out.into_iter().step_by(step).collect();
        }
        out
    }
}

/// The facts of the derived tier and of the store in one sample of at most [`SAMPLE`]:
/// all of both when they fit, and otherwise as many of each as of the other.
fn mix(facts: &mut Vec<Triple>, stored: Vec<Triple>) {
    if facts.len() + stored.len() > SAMPLE {
        let keep = (SAMPLE - stored.len().min(SAMPLE / 2)).min(facts.len());
        facts.truncate(keep);
    }
    let room = SAMPLE - facts.len();
    facts.extend(stored.into_iter().take(room));
}

/// The binding `b` with the variables of `a` set from fact `t`, when the fact matches
/// the atom under it.
fn extended(a: &Atom, t: Triple, b: &[u64]) -> Option<Vec<u64>> {
    let mut nb = b.to_vec();
    for (slot, v) in [(a.s, t[0]), (a.p, t[1]), (a.o, t[2])] {
        match slot {
            Slot::Const(c) if c != v => return None,
            Slot::Var(x) if nb[x] == 0 => nb[x] = v,
            Slot::Var(x) if nb[x] != v => return None,
            _ => {}
        }
    }
    Some(nb)
}

#[cfg(test)]
#[path = "sampled_tests.rs"]
mod tests;

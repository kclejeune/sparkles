//! A keyed join that reads both of its inputs alternately, for an ASK whose first
//! matching pair ends the query ([`Kind::KeyedJoin`] with `ripple` set).
//!
//! An ordinary hash join reads its whole build input before its first output row. When
//! an ASK needs one pair and both inputs are large, that first read is most of the work.
//! This join instead reads a batch from one input, then from the other, with batches
//! that grow four times at each turn up to the cursor's batch size. Each new row is
//! tested against the rows of the other input read so far, through the candidate keys of
//! the equality ([`crate::sparql::eqkey`]), and then indexed for the other input's later
//! rows, so every pair is a candidate exactly once, when the later of its rows arrives.
//! This is the symmetric hash join of Wilschut and Apers. Once an input is exhausted, the
//! rows of the other one are only probed and no longer indexed.
//!
//! It holds prefixes of both inputs while both can produce rows, where a hash join
//! holds one complete input. At EOF it drops the other input's history and retains
//! only that input's active probe batch.
//!
//! An inner hash join on one variable that every row binds runs the same way under a LIMIT
//! of a few rows ([`JoinAlgo::Ripple`], item 947). The planner chooses that from estimates,
//! which may be wrong, and a search that finds too few pairs would then hold both inputs.
//! Such a join therefore stops reading the input with more estimated rows once it holds
//! half as many of them as the smaller input is estimated to have. It reads the smaller
//! input to its end, as a hash join's build does, then drops what it holds of the larger
//! one and only probes with the rest. Beyond the build input of the hash join it replaces
//! it never holds more rows than that prefix, though its index takes more bytes a row. The
//! planner therefore keeps the hash join for a LIMIT of more than one row when the query's
//! memory may not hold both ([`fits`]). An ASK or a `LIMIT 1` reads alternately under any
//! budget, since its first match can answer where the hash join's index does not fit.
use super::binary::{gather, map_bytes};
use super::{Buffer, CursorOptions, Operator, merge};
use crate::error::Result;
use crate::id::Id;
use crate::sparql::charged::IdMap;
use crate::sparql::ctx::{Ctx, RetainedCharge};
use crate::sparql::eqkey::{EqKey, eq_key};
use crate::sparql::exec;
use crate::sparql::expr::Expr;
use crate::sparql::plan::{JoinAlgo, Kind, Node};
use crate::sparql::table::{Table, VarId};
use std::sync::Arc;

/// The rows of the first batch read from each input.
const FIRST_BATCH: usize = 64;

/// The bytes of one row's candidate key.
const KEY_BYTES: u64 = std::mem::size_of::<EqKey>() as u64;

/// The rows of one input read so far, indexed by candidate key.
struct Side {
    held: Option<Buffer>,
    /// The candidate key of each held row, computed once when the row is read, since
    /// the row is indexed and probed with it.
    keys: Vec<EqKey>,
    keyed: IdMap<Id, Vec<u32>>,
    loose: Vec<u32>,
    /// The input has no more rows.
    done: bool,
    /// The rows of the next read.
    want: usize,
    charge: Option<RetainedCharge>,
    /// Capacity bytes of row-position vectors, excluding the map's buckets.
    position_bytes: u64,
}

impl Side {
    fn rows(&self) -> usize {
        self.held.as_ref().map_or(0, |b| b.table.len)
    }

    fn discard_history(&mut self) -> Result<()> {
        self.held = None;
        self.keys = Vec::new();
        self.keyed = IdMap::default();
        self.loose = Vec::new();
        self.position_bytes = 0;
        if let Some(charge) = &mut self.charge {
            charge.resize(1024)?;
        }
        Ok(())
    }
}

/// The new rows of one input that are being tested against the other input.
struct Probe {
    side: usize,
    row: usize,
    end: usize,
    /// How many candidates of `row` have been visited.
    offset: usize,
}

pub(super) struct Ripple {
    sides: [Side; 2],
    /// The equality's column in each input.
    key: [usize; 2],
    columns: Vec<(Option<usize>, Option<usize>)>,
    expression: Option<Expr>,
    turn: usize,
    probe: Option<Probe>,
    /// The input whose held rows are bounded while the other one has rows left, and the
    /// rows at which its reads stop.
    bounded: Option<(usize, usize)>,
}

pub(super) fn eligible(node: &Node) -> bool {
    node.children.len() == 2
        && matches!(
            node.kind,
            Kind::KeyedJoin { ripple: true, .. }
                | Kind::Join {
                    algo: JoinAlgo::Ripple,
                    ..
                }
        )
}

/// The rows at which a join of the inputs `l` and `r` stops reading the larger one.
fn history_limit(l: &Node, r: &Node) -> usize {
    ((l.est.min(r.est) / 2.0) as usize).max(FIRST_BATCH)
}

/// The most bytes that a symmetric inner join in place of the hash join `join` reserves by
/// its inputs' estimates, when it reads the smaller input to its end: the rows it holds
/// of both, their keys and indexes with the old storage of a growth beside the new, and
/// the batches in flight.
fn reserved_bytes(join: &Node) -> u64 {
    let (l, r) = (&join.children[0], &join.children[1]);
    let limit = history_limit(l, r);
    let side = |node: &Node, rows: usize| {
        let row = node.vars.len() as u64 * 8 * 3 + KEY_BYTES * 2 + 32;
        (rows as u64)
            .saturating_mul(row)
            .saturating_add(map_bytes(rows, 32).saturating_mul(2))
    };
    let (smaller, larger) = if r.est > l.est { (l, r) } else { (r, l) };
    let columns = (l.vars.len() + r.vars.len() + join.vars.len()) as u64;
    let batches = CursorOptions::default().batch_rows as u64 * (64 + columns * 32) + (64 << 10);
    side(smaller, smaller.est as usize)
        .saturating_add(side(larger, limit))
        .saturating_add(batches)
}

/// Whether the query has twice the memory left that a symmetric join in place of the hash
/// join `join` may reserve, whose two growing indexes take more than the hash join's one.
/// The estimates of the inputs are no bounds, so a budget that looks too small for the
/// hash join is no reason to choose the symmetric one.
pub(in crate::sparql) fn fits(ctx: &Ctx, join: &Node) -> bool {
    ctx.memory_room() >= reserved_bytes(join).saturating_mul(2)
}

fn candidate_key(ctx: &Ctx, id: Id, identity: bool) -> Result<EqKey> {
    if identity {
        debug_assert!(!id.is_undef());
        Ok(EqKey::Key(id))
    } else {
        eq_key(ctx, id)
    }
}

impl Ripple {
    fn finish_side(&mut self, side: usize) -> Result<()> {
        self.sides[side].done = true;
        if self.sides[side].rows() == 0 {
            self.sides[1 - side].done = true;
        } else {
            // Every retained row of the other side has already met this side's
            // complete input. Only its future probe batches can find new pairs.
            self.sides[1 - side].discard_history()?;
        }
        Ok(())
    }

    pub(super) fn new(ctx: &Ctx, node: &Node) -> Result<Self> {
        let (expression, left, right) = match &node.kind {
            Kind::KeyedJoin {
                expr, left, right, ..
            } => (Some(expr.clone()), left, right),
            Kind::Join {
                algo: JoinAlgo::Ripple,
                keys,
            } => (None, &keys[0], &keys[0]),
            _ => unreachable!("a ripple join"),
        };
        let (l, r) = (&node.children[0], &node.children[1]);
        let position = |vars: &[VarId], v: VarId| vars.iter().position(|x| *x == v);
        let key = [
            position(&l.vars, *left).expect("the left key"),
            position(&r.vars, *right).expect("the right key"),
        ];
        let columns = node
            .vars
            .iter()
            .map(|v| (position(&l.vars, *v), position(&r.vars, *v)))
            .collect();
        let side = || -> Result<Side> {
            Ok(Side {
                held: None,
                keys: Vec::new(),
                keyed: IdMap::default(),
                loose: Vec::new(),
                done: false,
                want: FIRST_BATCH,
                charge: ctx.retained_charge(1024)?,
                position_bytes: 0,
            })
        };
        let bounded = expression.is_none().then(|| {
            let larger = usize::from(r.est > l.est);
            (larger, history_limit(l, r))
        });
        Ok(Self {
            bounded,
            sides: [side()?, side()?],
            key,
            columns,
            expression,
            turn: 1,
            probe: None,
        })
    }

    /// Read the next batch of the input whose turn it is, keep its rows and index them
    /// unless the other input is exhausted, and start probing them. `false` once both
    /// inputs are exhausted.
    fn read(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [Operator],
        options: &CursorOptions,
    ) -> Result<bool> {
        loop {
            // A child may report EOF together with its final nonempty batch.
            // Its last batch has finished probing before another read begins.
            for (side, child) in children.iter().enumerate() {
                if child.done && !self.sides[side].done {
                    self.finish_side(side)?;
                }
            }
            if self.sides.iter().all(|s| s.done) {
                return Ok(false);
            }
            let mut s = if self.sides[self.turn].done {
                1 - self.turn
            } else {
                self.turn
            };
            self.turn = 1 - s;
            let mut want = self.sides[s].want;
            if let Some((larger, limit)) = self.bounded
                && s == larger
                && !self.sides[1 - s].done
            {
                let room = limit.saturating_sub(self.sides[s].rows());
                if room == 0 {
                    s = 1 - s;
                    want = self.sides[s].want;
                } else {
                    want = want.min(room);
                }
            }
            self.sides[s].want = self.sides[s]
                .want
                .saturating_mul(4)
                .min(options.batch_rows.max(1));
            let Some(batch) = children[s].next(ctx, options, want)? else {
                self.finish_side(s)?;
                continue;
            };
            let n = batch.table.len;
            if n == 0 {
                continue;
            }
            if self.sides[1 - s].done {
                // The previous probe batch has no remaining consumer.
                self.sides[s].held = None;
            }
            let side = &mut self.sides[s];
            let start = side.rows();
            crate::sparql::table::row_end(start.saturating_add(n))?;
            match &mut side.held {
                Some(held) => merge::append(ctx, held, &batch.table, 0..n)?,
                None => side.held = Some(batch),
            }
            // Each new row's key, which its probe uses too, when the row is indexed.
            // Rows that no later row of the other input will meet are not indexed, and
            // their probe keys each row as it reaches it, so that it keys no row past
            // the first matching pair.
            let index = !self.sides[1 - s].done;
            let key = self.key[s];
            let side = &mut self.sides[s];
            side.keys.truncate(start);
            let key_bytes = |rows: usize| (rows as u64).saturating_mul(KEY_BYTES);
            let keyed_rows = if index {
                start.saturating_add(n)
            } else {
                start
            };
            // Reserve before the keys, the map or its row vectors can allocate. The
            // keys move to an exact capacity while their old storage stays charged.
            // Each u32 vector's geometric capacity is at most four times its populated
            // rows. The old index remains charged while an allocation moves, and
            // reserving the map for every incoming key prevents any unplanned bucket
            // growth during the fill.
            if let Some(charge) = &mut side.charge {
                let mut bytes = key_bytes(side.keys.capacity())
                    .saturating_add(key_bytes(keyed_rows))
                    .saturating_add(map_bytes(side.keyed.capacity(), 32))
                    .saturating_add(side.position_bytes)
                    .saturating_add(1024);
                if index {
                    bytes = bytes
                        .saturating_add(map_bytes(side.keyed.len().saturating_add(n), 32))
                        .saturating_add((start.saturating_add(n) as u64).saturating_mul(16));
                }
                charge.resize(bytes)?;
            }
            if index {
                side.keys.reserve_exact(n);
            }
            let Side {
                held,
                keys,
                keyed,
                loose,
                position_bytes,
                ..
            } = side;
            let held = &held.as_ref().expect("held rows").table;
            if index {
                keyed.reserve(n);
            }
            for row in (start..start + n).take_while(|_| index) {
                if row.is_multiple_of(1024) {
                    ctx.check()?;
                }
                let k = candidate_key(ctx, held.cols[key][row], self.expression.is_none())?;
                keys.push(k);
                match k {
                    EqKey::Unbound => {}
                    EqKey::Key(k) => {
                        let rows = keyed.entry(k).or_default();
                        let before = rows.capacity();
                        rows.push(row as u32);
                        *position_bytes += (rows.capacity() - before) as u64 * 4;
                    }
                    EqKey::Loose => {
                        let before = loose.capacity();
                        loose.push(row as u32);
                        *position_bytes += (loose.capacity() - before) as u64 * 4;
                    }
                }
            }
            if let Some(charge) = &mut side.charge {
                charge.resize(
                    key_bytes(side.keys.capacity())
                        .saturating_add(map_bytes(side.keyed.capacity(), 32))
                        .saturating_add(side.position_bytes)
                        .saturating_add(1024),
                )?;
            }
            self.probe = Some(Probe {
                side: s,
                row: start,
                end: start + n,
                offset: 0,
            });
            return Ok(true);
        }
    }

    /// The candidate pairs of the probe from where it stopped, at most `room` of them,
    /// as (left row, right row).
    fn candidates(&mut self, ctx: &Ctx, room: usize, pairs: &mut Vec<(u32, u32)>) -> Result<()> {
        let Some(probe) = &mut self.probe else {
            return Ok(());
        };
        let (s, o) = (probe.side, 1 - probe.side);
        let keys = &self.sides[s].keys;
        let held = &self.sides[s].held.as_ref().expect("probed rows").table;
        let other = &self.sides[o];
        while probe.row < probe.end && pairs.len() < room {
            if probe.row.is_multiple_of(1024) {
                ctx.check()?;
            }
            // a row of a batch that is only probed is keyed here, as the probe reaches it
            let k = match keys.get(probe.row) {
                Some(k) => *k,
                None => candidate_key(
                    ctx,
                    held.cols[self.key[s]][probe.row],
                    self.expression.is_none(),
                )?,
            };
            let rows: &[u32] = match k {
                EqKey::Unbound => &[],
                EqKey::Key(k) => other.keyed.get(&k).map_or(&[], Vec::as_slice),
                EqKey::Loose => &other.loose,
            };
            while probe.offset < rows.len() && pairs.len() < room {
                let (mine, theirs) = (probe.row as u32, rows[probe.offset]);
                pairs.push(if s == 0 {
                    (mine, theirs)
                } else {
                    (theirs, mine)
                });
                probe.offset += 1;
            }
            if probe.offset < rows.len() {
                break;
            }
            probe.row += 1;
            probe.offset = 0;
        }
        if probe.row >= probe.end {
            self.probe = None;
        }
        Ok(())
    }

    pub(super) fn next(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [Operator],
        options: &CursorOptions,
        vars: &[VarId],
        cap: usize,
    ) -> Result<Option<Buffer>> {
        let mut output = Buffer::new(ctx, vars, 0)?;
        // Candidate pairs, both original and filtered row-position arrays, the
        // merged table, its mask and output capacity coexist before reconciliation.
        // Include vector growth and the columns' metadata before allocating them.
        let _pairs = ctx.charge(
            (cap as u64)
                .saturating_mul(64 + vars.len() as u64 * 32)
                .saturating_add(vars.len() as u64 * 96 + 512),
        )?;
        let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(cap.min(1 << 16));
        while output.table.len == 0 {
            ctx.check()?;
            if self.probe.is_none() && !self.read(ctx, children, options)? {
                break;
            }
            pairs.clear();
            self.candidates(ctx, cap, &mut pairs)?;
            if pairs.is_empty() {
                continue;
            }
            let empty = Table::new(Vec::new());
            let table = |s: usize| self.sides[s].held.as_ref().map_or(&empty, |b| &b.table);
            let (lp, rp): (Vec<u32>, Vec<u32>) = pairs.iter().copied().unzip();
            let Some(expression) = &self.expression else {
                gather(
                    &mut output.table,
                    &self.columns,
                    table(0),
                    table(1),
                    &lp,
                    &rp,
                );
                continue;
            };
            let mut merged = Table::new(vars.to_vec());
            gather(&mut merged, &self.columns, table(0), table(1), &lp, &rp);
            let keep = exec::filter_mask(ctx, &merged, std::slice::from_ref(expression))?;
            let (lp, rp): (Vec<u32>, Vec<u32>) = lp
                .iter()
                .zip(&rp)
                .zip(&keep)
                .filter(|(_, k)| **k)
                .map(|((l, r), _)| (*l, *r))
                .unzip();
            gather(
                &mut output.table,
                &self.columns,
                table(0),
                table(1),
                &lp,
                &rp,
            );
        }
        output.reconcile()?;
        Ok((!output.table.is_empty()).then_some(output))
    }

    /// Release both inputs' rows and indexes.
    pub(super) fn release_working_sets(&mut self) {
        for side in &mut self.sides {
            side.held = None;
            side.keys = Vec::new();
            side.keyed = IdMap::default();
            side.loose = Vec::new();
            side.position_bytes = 0;
            if let Some(charge) = &mut side.charge {
                let _ = charge.resize(0);
            }
        }
        self.probe = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, StoreOptions};
    use crate::{BudgetKind, Error};

    #[test]
    fn one_witness_does_not_build_either_large_values_input() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        let x = ctx.var("x");
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        let mut t = Table::new(vec![x]);
        for row in 0..65537 {
            t.push_row(&[Id::bnode(row)]);
        }
        let mut join = Node::leaf(
            Kind::Join {
                algo: JoinAlgo::Hash,
                keys: vec![x],
            },
            vec![x],
            65537.,
            String::new(),
        );
        join.children = vec![
            crate::sparql::exec::values_leaf(t.clone()),
            crate::sparql::exec::values_leaf(t),
        ];
        let mut base = Ctx::new(store.snapshot());
        assert_eq!(base.var("x"), x);
        base.enable_cursor_accounting().unwrap();
        let base = Arc::new(base);
        base.attach_owner();
        let mut full = Operator::build(
            &base,
            join.clone(),
            super::super::FallbackPolicy::RejectMaterialization,
        )
        .unwrap();
        let started = std::time::Instant::now();
        let baseline = full
            .next(&base, &CursorOptions::default(), 1)
            .unwrap()
            .unwrap();
        let full_time = started.elapsed();
        assert_eq!(baseline.table.cols[0], [Id::bnode(0)]);
        assert!(full.children.iter().any(|side| side.rows == 65537));
        drop((baseline, full));
        crate::sparql::demand::plan_slice(&ctx, &mut join, 0, Some(1));
        assert!(matches!(
            join.kind,
            Kind::Join {
                algo: JoinAlgo::Ripple,
                ..
            }
        ));
        let mut op = Operator::build(
            &ctx,
            join,
            super::super::FallbackPolicy::RejectMaterialization,
        )
        .unwrap();
        let started = std::time::Instant::now();
        let first = op
            .next(&ctx, &CursorOptions::default(), 1)
            .unwrap()
            .unwrap();
        eprintln!(
            "First pull, full hash {} bytes {full_time:?}, ripple {} bytes {:?}",
            base.mem_peak(),
            ctx.mem_peak(),
            started.elapsed()
        );
        assert!(ctx.mem_peak() < base.mem_peak());
        assert_eq!(first.table.cols[0], [Id::bnode(0)]);
        for side in &op.children {
            assert!((1..=64).contains(&side.rows), "read {} rows", side.rows);
        }
    }

    #[test]
    fn refused_index_growth_leaves_its_allocations_unchanged() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 7 << 10;
        let (x, y) = (ctx.var("x"), ctx.var("y"));
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        let values = |v| {
            let mut t = Table::new(vec![v]);
            for row in 0..64 {
                t.push_row(&[Id::bnode(row)]);
            }
            Node::leaf(Kind::Values(t), vec![v], 64.0, "values".into())
        };
        let (left, right) = (values(x), values(y));
        let mut join = Node::leaf(
            Kind::KeyedJoin {
                expr: Expr::Eq(Box::new(Expr::Var(x)), Box::new(Expr::Var(y))),
                left: x,
                right: y,
                ripple: true,
                witness: false,
            },
            vec![x, y],
            64.0,
            "keyed".into(),
        );
        join.children = vec![left.clone(), right.clone()];
        let mut children = vec![
            Operator::build(
                &ctx,
                left,
                super::super::FallbackPolicy::RejectMaterialization,
            )
            .unwrap(),
            Operator::build(
                &ctx,
                right,
                super::super::FallbackPolicy::RejectMaterialization,
            )
            .unwrap(),
        ];
        let mut ripple = Ripple::new(&ctx, &join).unwrap();
        assert!(matches!(
            ripple.read(&ctx, &mut children, &CursorOptions::default()),
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
        ));
        let side = &ripple.sides[1];
        assert_eq!(side.keyed.capacity(), 0);
        assert_eq!(side.loose.capacity(), 0);
        assert_eq!(side.position_bytes, 0);
        assert_eq!(side.charge.as_ref().unwrap().bytes(), 1024);
    }

    /// The inner join on `?x` of `left` and `right`, whose rows hold a key and a value of
    /// `?a` or `?b`.
    fn payload_join(ctx: &Ctx, algo: JoinAlgo, left: &[(u64, u64)], right: &[(u64, u64)]) -> Node {
        let (x, a, b) = (ctx.var("x"), ctx.var("a"), ctx.var("b"));
        let side = |v: VarId, rows: &[(u64, u64)]| {
            let mut t = Table::new(vec![x, v]);
            for &(key, value) in rows {
                t.push_row(&[Id::bnode(key), Id::bnode(value)]);
            }
            exec::values_leaf(t)
        };
        let mut join = Node::leaf(
            Kind::Join {
                algo,
                keys: vec![x],
            },
            vec![x, a, b],
            left.len().max(right.len()) as f64,
            String::new(),
        );
        join.children = vec![side(a, left), side(b, right)];
        join
    }

    fn accounted(store: &Store) -> Arc<Ctx> {
        limited(store, u64::MAX)
    }

    fn limited(store: &Store, limit: u64) -> Arc<Ctx> {
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = limit;
        ctx.enable_cursor_accounting().unwrap();
        ctx.into_shared()
    }

    fn operator(ctx: &Arc<Ctx>, node: Node) -> Operator {
        Operator::build(
            ctx,
            node,
            super::super::FallbackPolicy::RejectMaterialization,
        )
        .unwrap()
    }

    /// Up to `limit` rows of `op`, pulled `cap` at a time.
    fn pull(op: &mut Operator, ctx: &Arc<Ctx>, cap: usize, limit: usize) -> Vec<Vec<Id>> {
        let mut rows = Vec::new();
        while rows.len() < limit
            && let Some(batch) = op.next(ctx, &CursorOptions::default(), cap).unwrap()
        {
            assert!(batch.table.len <= cap);
            rows.extend((0..batch.table.len).map(|row| batch.table.row(row)));
        }
        rows
    }

    fn sorted(mut rows: Vec<Vec<Id>>) -> Vec<Vec<Id>> {
        rows.sort_unstable();
        rows
    }

    /// Read to its end, the symmetric join gives every pair of the hash join once, with
    /// repeated keys, one key that many rows share, keys of one input only and either
    /// input the larger, whatever its consumer asks for at a time (item 947).
    #[test]
    fn a_symmetric_join_read_to_its_end_gives_the_rows_of_the_hash_join() {
        let store = Store::in_memory(StoreOptions::default());
        let many: Vec<(u64, u64)> = (0..6500)
            .map(|i| (if i % 50 == 0 { 0 } else { i * 7 % 900 }, i))
            .collect();
        let few: Vec<(u64, u64)> = (0..2000)
            .map(|i| (if i % 40 == 0 { 0 } else { 300 + i % 800 }, i))
            .collect();
        for (left, right) in [(&many, &few), (&few, &many)] {
            let ctx = accounted(&store);
            let expected = sorted(pull(
                &mut operator(&ctx, payload_join(&ctx, JoinAlgo::Hash, left, right)),
                &ctx,
                4096,
                usize::MAX,
            ));
            assert!(expected.len() > 6500);
            for cap in [37, 4096] {
                let ctx = accounted(&store);
                let node = payload_join(&ctx, JoinAlgo::Ripple, left, right);
                let baseline = ctx.live_bytes();
                let mut op = operator(&ctx, node);
                let rows = pull(&mut op, &ctx, cap, usize::MAX);
                assert!(sorted(rows) == expected, "cap {cap}");
                drop(op);
                assert_eq!(ctx.live_bytes(), baseline, "cap {cap}");
            }
        }
    }

    /// A search that finds its pairs only at the end of the smaller input holds at most
    /// half as many rows of the larger one, where it would otherwise hold both inputs.
    #[test]
    fn a_long_search_holds_a_bounded_prefix_of_the_larger_input() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = accounted(&store);
        // the last five rows of each input match
        let larger: Vec<(u64, u64)> = (0..20_000)
            .map(|i| (if i < 19_995 { 100_000 + i } else { i - 14_000 }, i))
            .collect();
        let smaller: Vec<(u64, u64)> = (0..6000).map(|i| (i, i)).collect();
        for large in [0, 1] {
            let (left, right) = if large == 0 {
                (&larger, &smaller)
            } else {
                (&smaller, &larger)
            };
            let join = payload_join(&ctx, JoinAlgo::Ripple, left, right);
            let mut children: Vec<Operator> = join
                .children
                .iter()
                .map(|side| operator(&ctx, side.clone()))
                .collect();
            let mut ripple = Ripple::new(&ctx, &join).unwrap();
            let mut found = Vec::new();
            let mut most = 0;
            while ripple
                .read(&ctx, &mut children, &CursorOptions::default())
                .unwrap()
            {
                let mut pairs = Vec::new();
                ripple.candidates(&ctx, usize::MAX, &mut pairs).unwrap();
                assert!(ripple.probe.is_none());
                for (l, r) in pairs {
                    let value = |side: usize, row: u32| {
                        ripple.sides[side].held.as_ref().unwrap().table.cols[1][row as usize]
                    };
                    found.push(if large == 0 {
                        (value(0, l), value(1, r))
                    } else {
                        (value(1, r), value(0, l))
                    });
                }
                if !ripple.sides[1 - large].done {
                    most = most.max(ripple.sides[large].rows());
                }
            }
            assert_eq!(most, 3000);
            found.sort_unstable();
            let expected: Vec<(Id, Id)> = (0..5)
                .map(|i| (Id::bnode(19_995 + i), Id::bnode(5995 + i)))
                .collect();
            assert_eq!(found, expected);
        }
    }

    /// A LIMIT of a few rows after an OFFSET reads short prefixes of two large inputs and
    /// holds less than the hash join that indexes one of them, and a cancelled query
    /// stops at its next pull and releases what the join holds.
    #[test]
    fn a_small_demand_reads_prefixes_of_both_inputs() {
        let store = Store::in_memory(StoreOptions::default());
        let rows: Vec<(u64, u64)> = (0..65_537).map(|i| (i, i)).collect();
        let full = accounted(&store);
        let mut hash = operator(&full, payload_join(&full, JoinAlgo::Hash, &rows, &rows));
        assert_eq!(pull(&mut hash, &full, 25, 25).len(), 25);
        assert!(hash.children.iter().any(|side| side.rows == 65_537));

        let ctx = accounted(&store);
        let mut join = payload_join(&ctx, JoinAlgo::Hash, &rows, &rows);
        crate::sparql::demand::plan_slice(&ctx, &mut join, 5, Some(20));
        assert!(matches!(
            join.kind,
            Kind::Join {
                algo: JoinAlgo::Ripple,
                ..
            }
        ));
        let baseline = ctx.live_bytes();
        let mut op = operator(&ctx, join);
        let first = pull(&mut op, &ctx, 25, 25);
        assert_eq!(first.len(), 25);
        for row in &first {
            assert!(row[0] == row[1] && row[0] == row[2], "{row:?}");
        }
        for side in &op.children {
            assert!((1..=64).contains(&side.rows), "read {} rows", side.rows);
        }
        assert!(ctx.mem_peak() < full.mem_peak());

        ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(matches!(
            op.next(&ctx, &CursorOptions::default(), 25),
            Err(Error::Cancelled)
        ));
        drop(op);
        assert_eq!(ctx.live_bytes(), baseline);
    }

    /// A LIMIT of ten rows over keys that never match answers under every budget that the
    /// hash join answers under: the planner keeps the hash join until the budget has ample room for
    /// the two growing indexes, whose estimate covers what the symmetric join reserves.
    #[test]
    fn a_finite_budget_keeps_the_hash_join_unless_both_indexes_fit() {
        let store = Store::in_memory(StoreOptions::default());
        let left: Vec<(u64, u64)> = (0..20_000).map(|i| (i, i)).collect();
        let right: Vec<(u64, u64)> = (0..20_000).map(|i| (100_000 + i, i)).collect();
        let peak = |algo: JoinAlgo| {
            let ctx = accounted(&store);
            let mut op = operator(&ctx, payload_join(&ctx, algo, &left, &right));
            assert!(pull(&mut op, &ctx, 10, usize::MAX).is_empty());
            ctx.mem_peak()
        };
        let (hash, symmetric) = (peak(JoinAlgo::Hash), peak(JoinAlgo::Ripple));
        assert!(hash < symmetric, "{hash} against {symmetric}");
        let ctx = accounted(&store);
        let reserved = reserved_bytes(&payload_join(&ctx, JoinAlgo::Hash, &left, &right));
        assert!(symmetric <= reserved, "{symmetric} of {reserved}");

        let slack = 64 << 10;
        for (limit, ripples) in [
            (hash + slack, false),
            ((hash + symmetric) / 2 + slack, false),
            (symmetric + slack, false),
            (reserved * 2 + slack, true),
        ] {
            let ctx = limited(&store, limit);
            let mut join = payload_join(&ctx, JoinAlgo::Hash, &left, &right);
            crate::sparql::demand::plan_slice(&ctx, &mut join, 0, Some(10));
            assert_eq!(eligible(&join), ripples, "under {limit}");
            let mut op = operator(&ctx, join);
            assert!(pull(&mut op, &ctx, 10, 10).is_empty());
            assert!(ctx.mem_peak() <= limit);
        }
    }

    /// Inputs estimated at many times their rows keep the hash join, which fits a budget
    /// that looks too small for its index, where the symmetric join would hold more.
    #[test]
    fn overestimated_inputs_keep_the_hash_join_under_a_finite_budget() {
        let store = Store::in_memory(StoreOptions::default());
        let left: Vec<(u64, u64)> = (0..5000).map(|i| (i, i)).collect();
        let right: Vec<(u64, u64)> = (0..5000).map(|i| (100_000 + i, i)).collect();
        let planned = |ctx: &Ctx, algo: JoinAlgo| {
            let mut join = payload_join(ctx, algo, &left, &right);
            join.est = 1e6;
            for side in &mut join.children {
                side.est = 1e6;
            }
            join
        };
        let peak = |algo: JoinAlgo| {
            let ctx = accounted(&store);
            let mut op = operator(&ctx, planned(&ctx, algo));
            assert!(pull(&mut op, &ctx, 10, 10).is_empty());
            ctx.mem_peak()
        };
        let (hash, symmetric) = (peak(JoinAlgo::Hash), peak(JoinAlgo::Ripple));
        assert!(hash < symmetric, "{hash} against {symmetric}");
        let limit = hash + (symmetric - hash) / 2;
        // the index of a million rows would not fit
        assert!(limit < map_bytes(1_000_000, 16));
        for (offset, count) in [(0, 10), (5, 1), (5, 20)] {
            let ctx = limited(&store, limit);
            let mut join = planned(&ctx, JoinAlgo::Hash);
            crate::sparql::demand::plan_slice(&ctx, &mut join, offset, Some(count));
            assert!(!eligible(&join), "LIMIT {count} OFFSET {offset}");
            let mut op = operator(&ctx, join);
            assert!(pull(&mut op, &ctx, 10, 10).is_empty());
            assert!(ctx.mem_peak() <= limit);
        }
    }

    /// A `LIMIT 1` whose first match comes early answers under a budget that refuses the
    /// hash join's index.
    #[test]
    fn one_early_match_answers_where_the_hash_index_does_not_fit() {
        let store = Store::in_memory(StoreOptions::default());
        let rows: Vec<(u64, u64)> = (0..20_000).map(|i| (i, i)).collect();
        let limit = 1 << 20;
        let ctx = limited(&store, limit);
        let mut hash = operator(&ctx, payload_join(&ctx, JoinAlgo::Hash, &rows, &rows));
        assert!(matches!(
            hash.next(&ctx, &CursorOptions::default(), 1),
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
        ));

        let ctx = limited(&store, limit);
        let mut join = payload_join(&ctx, JoinAlgo::Hash, &rows, &rows);
        crate::sparql::demand::plan_slice(&ctx, &mut join, 0, Some(1));
        assert!(eligible(&join));
        let mut op = operator(&ctx, join);
        assert_eq!(
            pull(&mut op, &ctx, 1, 1),
            [vec![Id::bnode(0), Id::bnode(0), Id::bnode(0)]]
        );
        assert!(ctx.mem_peak() <= limit);
    }
}

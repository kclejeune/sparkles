//! One rule instance per derived row. Separate rule and offset columns avoid
//! padding. The compiled rule gives the length of the slice in the value pool.
//! Rows without a record continue to use the exact backward search.
use crate::budget::{BudgetFailure, Held};
use crate::engine::{Atom, CRule, Slot};
use crate::graph::Triple;
use rustc_hash::FxHashMap;

/// Candidates and their charge, transferred together to the merge.
pub(crate) type Captured = Option<(Vec<u64>, Held)>;

pub(crate) fn capture(
    buf: &mut Vec<u64>,
    t: Triple,
    bindings: &[u64],
    held: &mut Held,
) -> Result<(), BudgetFailure> {
    let len = buf.len() + 3 + bindings.len();
    reserve(buf, len, held)?;
    buf.extend_from_slice(&t);
    buf.extend_from_slice(bindings);
    Ok(())
}

const MISSING: u16 = u16::MAX;

#[derive(Clone)]
pub(crate) struct Schema {
    pub name: Box<str>,
    pub nvars: usize,
    pub atoms: Box<[Atom]>,
}

#[derive(Default)]
pub(crate) struct Records {
    schema: Vec<Schema>,
    schema_bytes: usize,
    rules: Vec<u16>,
    offsets: Vec<u32>,
    values: Vec<u64>,
}

impl Records {
    pub fn new<'a>(
        rules: impl Iterator<Item = &'a CRule> + Clone,
        held: &mut Held,
    ) -> Result<Self, BudgetFailure> {
        let count = rules.clone().count();
        let bytes = size_of::<Schema>() * count
            + rules
                .clone()
                .map(|r| r.name.len() + size_of::<Atom>() * r.atoms.len())
                .sum::<usize>();
        held.try_grow(bytes)?;
        let mut schema = Vec::with_capacity(count);
        schema.extend(rules.map(|r| Schema {
            name: r.name.as_str().into(),
            nvars: r.nvars,
            atoms: r.atoms.clone().into_boxed_slice(),
        }));
        Ok(Self {
            schema,
            schema_bytes: bytes,
            ..Self::default()
        })
    }

    pub fn bytes(&self) -> usize {
        self.schema_bytes
            + self.rules.capacity() * 2
            + self.offsets.capacity() * 4
            + self.values.capacity() * 8
    }

    pub fn has(&self, row: usize) -> bool {
        self.rules.get(row).is_some_and(|&ri| ri != MISSING)
    }

    pub fn get(&self, row: usize) -> Option<(&Schema, &[u64])> {
        if !self.has(row) {
            return None;
        }
        let ri = usize::from(self.rules[row]);
        let start = self.offsets[row] as usize;
        let schema = self.schema.get(ri)?;
        Some((
            schema,
            self.values.get(start..start.checked_add(schema.nvars)?)?,
        ))
    }

    pub(crate) fn instance(&self, row: usize) -> Option<(usize, &[u64])> {
        let (_, bindings) = self.get(row)?;
        Some((usize::from(self.rules[row]), bindings))
    }

    pub fn resize(&mut self, rows: usize, held: &mut Held) -> Result<(), BudgetFailure> {
        if rows > self.rules.len() {
            reserve(&mut self.rules, rows, held)?;
            reserve(&mut self.offsets, rows, held)?;
            self.rules.resize(rows, MISSING);
            self.offsets.resize(rows, 0);
        }
        Ok(())
    }

    pub fn put(
        &mut self,
        row: usize,
        ri: usize,
        vals: &[u64],
        held: &mut Held,
    ) -> Result<(), BudgetFailure> {
        if self.has(row)
            || ri >= MISSING as usize
            || self.schema.get(ri).is_none_or(|s| s.nvars != vals.len())
        {
            return Ok(());
        }
        let Ok(start) = u32::try_from(self.values.len()) else {
            return Ok(());
        };
        let len = self.values.len().saturating_add(vals.len());
        if len > u32::MAX as usize {
            return Ok(());
        }
        reserve(&mut self.values, len, held)?;
        self.values.extend_from_slice(vals);
        self.offsets[row] = start;
        self.rules[row] = ri as u16;
        Ok(())
    }

    pub fn remap(&mut self, moved: &FxHashMap<u64, u64>) {
        for atom in self.schema.iter_mut().flat_map(|s| s.atoms.iter_mut()) {
            for slot in [&mut atom.s, &mut atom.p, &mut atom.o] {
                if let Slot::Const(v) = slot
                    && let Some(&new) = moved.get(v)
                {
                    *v = new;
                }
            }
        }
        for v in &mut self.values {
            if let Some(&new) = moved.get(v) {
                *v = new;
            }
        }
    }

    /// Keep only live binding slices at the cache boundary. Charge the
    /// exact replacement alongside the old allocation until it is dropped.
    pub fn pack(
        &mut self,
        alive: impl Fn(usize) -> bool,
        held: &mut Held,
    ) -> Result<(), BudgetFailure> {
        let mut size = 0;
        for row in 0..self.rules.len() {
            if !alive(row) {
                self.clear(row);
            } else if let Some((_, bindings)) = self.get(row) {
                size += bindings.len();
            }
        }
        if size == self.values.capacity() {
            return Ok(());
        }
        held.try_grow(size * size_of::<u64>())?;
        let mut values = Vec::with_capacity(size);
        for row in 0..self.rules.len() {
            if let Some((_, b)) = self.get(row) {
                let start = values.len();
                values.extend_from_slice(b);
                self.offsets[row] = start as u32;
            }
        }
        let old = self.values.capacity();
        self.values = values;
        held.shrink(old * size_of::<u64>());
        Ok(())
    }

    /// Repack the pool when live rows move during a copy or compaction.
    pub fn copy_rows(
        &self,
        rows: impl Iterator<Item = usize> + Clone,
        n: usize,
        held: &mut Held,
    ) -> Result<Self, BudgetFailure> {
        self.copy_rows_checked(rows, n, held, || Ok(()))
    }

    pub(crate) fn copy_rows_checked<E: From<BudgetFailure>>(
        &self,
        rows: impl Iterator<Item = usize> + Clone,
        n: usize,
        held: &mut Held,
        mut check: impl FnMut() -> Result<(), E>,
    ) -> Result<Self, E> {
        held.try_grow(self.schema_bytes)?;
        let mut next = Self {
            schema: self.schema.clone(),
            schema_bytes: self.schema_bytes,
            ..Self::default()
        };
        next.resize(n, held)?;
        let mut size = 0;
        for (i, row) in rows.clone().enumerate() {
            if i.is_multiple_of(256) {
                check()?;
            }
            if let Some((_, values)) = self.get(row) {
                size += values.len();
            }
        }
        reserve(&mut next.values, size, held)?;
        for (dst, src) in rows.enumerate() {
            if dst.is_multiple_of(256) {
                check()?;
            }
            if let Some((_, values)) = self.get(src) {
                next.put(dst, usize::from(self.rules[src]), values, held)?;
            }
        }
        Ok(next)
    }

    pub fn relocate(&mut self, src: usize, dst: usize) {
        if self.has(src) && !self.has(dst) {
            self.rules[dst] = self.rules[src];
            self.offsets[dst] = self.offsets[src];
            self.rules[src] = MISSING;
        }
    }

    pub fn clear(&mut self, row: usize) {
        if let Some(ri) = self.rules.get_mut(row) {
            *ri = MISSING;
        }
    }
}

fn reserve<T>(v: &mut Vec<T>, n: usize, held: &mut Held) -> Result<(), BudgetFailure> {
    if n > v.capacity() {
        // A fresh column or compacted copy starts at its exact size. Later
        // appends double capacity, charging the replacement beside the old one.
        let n = n.max(v.capacity().saturating_mul(2));
        let old = v.capacity() * size_of::<T>();
        held.try_grow(n.saturating_mul(size_of::<T>()))?;
        v.reserve_exact(n - v.len());
        held.shrink(old);
    }
    Ok(())
}

/// A wildcard in a body has no binding column. List cells are implicit
/// premises. Neither can safely suppress an exact deletion check.
pub(crate) fn recordable(rule: &CRule) -> bool {
    use crate::builtins::BuiltinKind;
    !rule
        .builtins
        .iter()
        .any(|b| matches!(b.kind, BuiltinKind::NoValue | BuiltinKind::RelAbsent))
        && !crate::engine::reads_lists(rule)
        && rule
            .atoms
            .iter()
            .all(|a| ![a.s, a.p, a.o].contains(&Slot::Any))
}

pub(crate) fn premises<'a>(
    rule: &'a Schema,
    bindings: &'a [u64],
) -> impl Iterator<Item = Triple> + 'a {
    rule.atoms.iter().map(move |a| {
        [a.s, a.p, a.o].map(|s| match s {
            Slot::Const(v) => v,
            Slot::Var(i) => bindings[i],
            Slot::Any => unreachable!("recorded atoms have no anonymous variables"),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::Budget;

    #[test]
    fn growing_columns_charge_spare_capacity() {
        let budget = Budget::new(None);
        let mut held = Held::new(&budget);
        let mut records = Records::default();
        for rows in 1..=33 {
            records.resize(rows, &mut held).unwrap();
            assert_eq!(records.bytes(), held.bytes());
            assert_eq!(records.bytes(), 6 * rows.next_power_of_two());
        }
    }

    #[test]
    fn checkpoint_copy_polls_during_sizing_and_repacking() {
        let budget = Budget::new(None);
        let mut held = Held::new(&budget);
        let mut records = Records::default();
        records.resize(1024, &mut held).unwrap();
        // Four checks per pass. Interrupt in the middle of each one.
        for cancel_at in [3, 7] {
            let mut polls = 0;
            let mut scratch = Held::new(&budget);
            let result =
                records.copy_rows_checked(0..1024, 1024, &mut scratch, || -> anyhow::Result<()> {
                    polls += 1;
                    anyhow::ensure!(polls != cancel_at, "cancelled");
                    Ok(())
                });
            assert_eq!(result.err().unwrap().to_string(), "cancelled");
            assert_eq!(polls, cancel_at);
        }
    }

    #[test]
    fn cached_columns_use_six_bytes_per_row_plus_eight_per_binding() {
        let budget = Budget::new(None);
        let mut held = Held::new(&budget);
        let rule = CRule {
            name: "join".into(),
            nvars: 3,
            atoms: vec![],
            builtins: vec![],
            head: vec![],
        };
        let mut records = Records::new(std::iter::once(&rule), &mut held).unwrap();
        let header = records.bytes();
        records.resize(37, &mut held).unwrap();
        for i in 0..37 {
            records.put(i, 0, &[i as u64, 42, 13], &mut held).unwrap();
        }
        records.clear(4);
        records.put(4, 0, &[10, 11, 12], &mut held).unwrap();
        records.pack(|_| true, &mut held).unwrap();
        assert_eq!(records.bytes() - header, 37 * (6 + 3 * 8));
        assert_eq!(records.bytes(), held.bytes());
        assert_eq!(records.get(4).unwrap().1, [10, 11, 12]);
        let mut copy_held = Held::new(&budget);
        let copy = records
            .copy_rows((0..37).step_by(2), 19, &mut copy_held)
            .unwrap();
        assert_eq!(copy.get(2).unwrap().1, [10, 11, 12]);
        assert_eq!(copy.bytes() - header, 19 * (6 + 3 * 8));
        assert_eq!(copy.bytes(), copy_held.bytes());
    }
}

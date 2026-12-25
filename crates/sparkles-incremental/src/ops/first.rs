//! `DISTINCT` under an order by variables that the projection drops (spec F13 §4.4).
//!
//! The query sorts its solutions and keeps the first of each projected row, so a row
//! stands where its first solution stands. The operator keeps, for each projected row,
//! the values of the dropped order columns with their numbers of solutions, in the
//! query's order. Its output holds each projected row once, with the values of its first
//! solution, and an ordered window above it compares those. When a change gives a row
//! another first solution, the old output row leaves and the new one enters.
//!
//! Composite literals and triple terms may be incomparable. Once a key holds one, the
//! values are no longer sorted, and each change of a projected row reads all of its
//! values to find the first.

use super::super::pass::Pass;
use super::super::persist::{Reader, Writer};
use super::super::prov::{self, AChanges, Ann, AnnMap, Provenance};
use super::super::zset::{Changes, Row, consolidate};
use super::Node;
use rustc_hash::{FxBuildHasher, FxHashMap};
use sparkles_core::error::{Error, Result};
use sparkles_core::id::Id;
use sparkles_core::sparql::group::acc::{hbmap_insert_growth, vec_insert_growth};
use sparkles_core::sparql::sortkey::{SortKey, cmp_keys};
use std::cmp::Ordering;

type Groups = hashbrown::HashMap<Row, Vec<(Row, i64)>, FxBuildHasher>;

/// The version of the operator's state in a checkpoint.
const STATE_VERSION: u64 = 1;

#[derive(Clone, Debug)]
pub struct First {
    /// the projected columns followed by the dropped order columns
    pub inner: Node,
    /// the number of projected columns
    pub width: usize,
    /// the dropped order columns of the input in the order's sequence, with `true` for
    /// ascending
    pub keys: Vec<(usize, bool)>,
    asc: Vec<bool>,
    /// the values of each projected row, first solution first unless `partial`
    groups: Groups,
    /// the memory of the values
    values: u64,
    /// a key without a total order has been seen
    partial: bool,
    /// the annotation of each projected row, the sum of its solutions'
    anns: Option<AnnMap>,
    prov: Provenance,
}

impl First {
    pub fn new(inner: Node, width: usize, keys: Vec<(usize, bool)>) -> First {
        First {
            asc: keys.iter().map(|k| k.1).collect(),
            inner,
            width,
            keys,
            groups: Groups::default(),
            values: 0,
            partial: false,
            anns: None,
            prov: Provenance::None,
        }
    }

    pub fn enable_prov(&mut self, mode: Provenance) {
        self.prov = mode;
        self.anns = (!mode.is_none()).then(AnnMap::default);
    }

    fn key_of(&self, p: &Pass, rest: &[Id]) -> Vec<SortKey> {
        self.keys
            .iter()
            .map(|&(c, _)| SortKey::new(p.value(rest[c - self.width])))
            .collect()
    }

    /// The output row of `group`, whose values are `values`.
    fn first(&self, p: &Pass, group: &[Id], values: &[(Row, i64)]) -> Result<Option<Row>> {
        let Some(mut best) = values.first() else {
            return Ok(None);
        };
        if self.partial && values.len() > 1 {
            let mut key = self.key_of(p, &best.0);
            for v in &values[1..] {
                p.tick()?;
                let k = self.key_of(p, &v.0);
                if cmp_keys(&k, &key, &self.asc) == Ordering::Less {
                    (best, key) = (v, k);
                }
            }
        }
        Ok(Some(group.iter().chain(best.0.iter()).copied().collect()))
    }

    /// The place of `rest` among sorted `values`: its index, or where it belongs.
    fn place(
        &self,
        p: &Pass,
        values: &[(Row, i64)],
        rest: &Row,
        key: &[SortKey],
    ) -> std::result::Result<usize, usize> {
        if self.partial {
            let found = values.iter().position(|v| v.0 == *rest);
            return found.ok_or(values.len());
        }
        let cmp = |v: &(Row, i64)| cmp_keys(&self.key_of(p, &v.0), key, &self.asc);
        let mut at = values.partition_point(|v| cmp(v) == Ordering::Less);
        while let Some(v) = values.get(at)
            && cmp(v) == Ordering::Equal
        {
            if v.0 == *rest {
                return Ok(at);
            }
            at += 1;
        }
        Err(at)
    }

    /// Apply the input's changes and return each projected row they reach with its
    /// output before them.
    fn absorb(
        &mut self,
        p: &mut Pass,
        c: impl Iterator<Item = (Row, i64)>,
    ) -> Result<FxHashMap<Row, Option<Row>>> {
        let mut before: FxHashMap<Row, Option<Row>> = FxHashMap::default();
        let mut lease = p.scratch_lease();
        let mut tracked = self.bytes();
        let value = std::mem::size_of::<(Row, i64)>() as u64;
        for (row, w) in c {
            p.tick()?;
            let (group, rest) = row.split_at(self.width);
            if !before.contains_key(group) {
                let old = match self.groups.get(group) {
                    Some(v) => self.first(p, group, v)?,
                    None => None,
                };
                let ids = (row.len() + group.len()) as u64 * 8;
                lease.try_reserve(2 * std::mem::size_of::<(Row, Option<Row>)>() as u64 + ids)?;
                before.insert(group.into(), old);
            }
            if w == 0 {
                continue;
            }
            let rest: Row = rest.into();
            let key = self.key_of(p, &rest);
            self.partial |= !key.iter().all(SortKey::orders_totally);
            let values = self.groups.get(group).map_or(&[][..], |v| v);
            match self.place(p, values, &rest, &key) {
                Ok(i) => {
                    let values = self.groups.get_mut(group).expect("a group");
                    values[i].1 += w;
                    if values[i].1 == 0 {
                        values.remove(i);
                        self.values -= rest.len() as u64 * 8;
                        if values.is_empty() {
                            self.values -=
                                values.capacity() as u64 * value + group.len() as u64 * 8;
                            self.groups.remove(group);
                        }
                    }
                }
                Err(i) => {
                    let ids = row.len() as u64 * 8;
                    let growth = match self.groups.get(group) {
                        Some(v) => vec_insert_growth(v),
                        None => hbmap_insert_growth(&self.groups, 0) + 4 * value,
                    };
                    let next = self.bytes() + growth + ids;
                    if next > tracked {
                        p.sync_op_state(&mut tracked, next)?;
                    }
                    if !self.groups.contains_key(group) {
                        self.values += group.len() as u64 * 8;
                        self.groups.insert(group.into(), Vec::new());
                    }
                    let values = self.groups.get_mut(group).expect("a group");
                    let slots = values.capacity();
                    self.values += rest.len() as u64 * 8;
                    values.insert(i, (rest, w));
                    self.values += (values.capacity() - slots) as u64 * value;
                }
            }
        }
        p.sync_op_state(&mut tracked, self.bytes())?;
        p.push_output_lease(lease);
        Ok(before)
    }

    fn apply(&mut self, p: &mut Pass, c: Changes) -> Result<Changes> {
        let before = self.absorb(p, consolidate(c).into_iter())?;
        let mut lease = p.scratch_lease();
        let mut out = Changes::new();
        let width = self.inner.schema.len();
        for (group, old) in before {
            p.tick()?;
            let new = match self.groups.get(&group) {
                Some(v) => self.first(p, &group, v)?,
                None => None,
            };
            if old == new {
                continue;
            }
            for (row, w) in [(old, -1), (new, 1)] {
                if let Some(row) = row {
                    p.preadmit_changes_push(&out, width, &mut lease)?;
                    out.push((row, w));
                }
            }
        }
        p.push_output_lease(lease);
        Ok(out)
    }

    fn apply_a(&mut self, p: &mut Pass, c: AChanges) -> Result<AChanges> {
        let mode = p.prov;
        let max = mode.max_witnesses();
        let c = prov::consolidate(c);
        let before = self.absorb(p, c.iter().map(|(r, w, _)| (r.clone(), *w)))?;
        let mut anns = self.anns.take().unwrap_or_default();
        let mut old_anns: FxHashMap<Row, Ann> = FxHashMap::default();
        let mut tracked = prov::map_bytes(&anns, self.width);
        for (row, _, a) in c {
            let group: Row = row[..self.width].into();
            if !old_anns.contains_key(&group) {
                old_anns.insert(group.clone(), prov::get(&anns, &group, mode));
            }
            let growth = super::annotation_growth_for(&anns, &group, &a, false, max);
            p.sync_op_state(&mut tracked, prov::map_bytes(&anns, self.width) + growth)?;
            prov::absorb_row(&mut anns, &group, a, mode);
        }
        p.sync_op_state(&mut tracked, prov::map_bytes(&anns, self.width))?;
        let mut out = AChanges::new();
        for (group, old) in before {
            p.tick()?;
            let new = match self.groups.get(&group) {
                Some(v) => self.first(p, &group, v)?,
                None => None,
            };
            let was = old_anns.remove(&group).unwrap_or_else(|| Ann::zero(mode));
            let now = prov::get(&anns, &group, mode);
            if old == new {
                let d = now.sub(&was);
                if let Some(row) = new
                    && !d.is_zero()
                {
                    out.push((row, 0, d));
                }
                continue;
            }
            if let Some(row) = old {
                out.push((row, -1, was.scaled(-1)));
            }
            if let Some(row) = new {
                out.push((row, 1, now));
            }
        }
        self.anns = Some(anns);
        Ok(out)
    }

    pub fn init(&mut self, p: &mut Pass) -> Result<Changes> {
        self.clear();
        let mark = p.output_lease_mark();
        let c = self.inner.init(p)?;
        let leases = p.take_output_leases_since(mark);
        let out = self.apply(p, c)?;
        drop(leases);
        Ok(out)
    }

    pub fn delta(&mut self, p: &mut Pass) -> Result<Changes> {
        let mark = p.output_lease_mark();
        let c = self.inner.delta(p)?;
        let leases = p.take_output_leases_since(mark);
        let out = self.apply(p, c)?;
        drop(leases);
        Ok(out)
    }

    pub fn init_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        self.clear();
        let c = self.inner.init_a(p)?;
        self.apply_a(p, c)
    }

    pub fn delta_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        let c = self.inner.delta_a(p)?;
        self.apply_a(p, c)
    }

    /// The operator's whole output, from its state.
    pub fn rows(&self, p: &Pass, out: &mut dyn FnMut(Row, i64) -> Result<()>) -> Result<()> {
        for (group, values) in &self.groups {
            p.tick()?;
            if let Some(row) = self.first(p, group, values)? {
                out(row, 1)?;
            }
        }
        Ok(())
    }

    pub fn bytes(&self) -> u64 {
        self.values
            + self.groups.allocation_size() as u64
            + self
                .anns
                .as_ref()
                .map_or(0, |m| prov::map_bytes(m, self.width))
    }

    pub fn clear(&mut self) {
        self.groups = Groups::default();
        self.values = 0;
        self.partial = false;
        if let Some(m) = &mut self.anns {
            *m = AnnMap::default();
        }
    }

    pub fn describe(&self, vars: &[String]) -> String {
        let name = |c: usize| &vars[self.inner.schema[c] as usize];
        let keys: Vec<String> = self
            .keys
            .iter()
            .map(|&(c, asc)| match asc {
                true => format!("?{}", name(c)),
                false => format!("DESC(?{})", name(c)),
            })
            .collect();
        format!("the first solution by {}", keys.join(" "))
    }

    pub fn save(&self, w: &mut Writer) -> Result<()> {
        w.u64(STATE_VERSION);
        w.u64(u64::from(self.partial));
        w.u64(self.groups.len() as u64);
        for (group, values) in &self.groups {
            w.row(group)?;
            w.u64(values.len() as u64);
            for (rest, n) in values {
                w.row(rest)?;
                w.i64(*n);
            }
        }
        if let Some(m) = &self.anns {
            prov::save_map(w, m)?;
        }
        Ok(())
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        let version = r.u64()?;
        if version != STATE_VERSION {
            return Err(Error::Unsupported(format!(
                "unsupported ordered DISTINCT operator checkpoint state version {version}"
            )));
        }
        self.clear();
        self.partial = r.u64()? != 0;
        let corrupt = |what: &str| Error::Corrupt(format!("a view's ordered DISTINCT {what}"));
        let value = std::mem::size_of::<(Row, i64)>() as u64;
        for _ in 0..r.u64()? {
            let group = r.row()?;
            if group.len() != self.width || self.groups.contains_key(&group) {
                return Err(corrupt("holds a malformed or repeated row"));
            }
            r.charge_state(hbmap_insert_growth(&self.groups, 0) + group.len() as u64 * 8)?;
            let mut values = Vec::new();
            for _ in 0..r.u64()? {
                let rest = r.row()?;
                let n = r.i64()?;
                if rest.len() + self.width != self.inner.schema.len() || n <= 0 {
                    return Err(corrupt("holds a value of another width or weight"));
                }
                r.charge_state(vec_insert_growth(&values) + rest.len() as u64 * 8)?;
                self.values += rest.len() as u64 * 8;
                values.push((rest, n));
            }
            if values.is_empty() {
                return Err(corrupt("holds a row without a solution"));
            }
            self.values += values.capacity() as u64 * value + group.len() as u64 * 8;
            self.groups.insert(group, values);
        }
        if let Some(m) = self.anns.as_mut() {
            *m = prov::load_map(r, self.prov)?;
        }
        Ok(())
    }
}

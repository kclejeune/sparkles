//! Join: `Δ(A ⋈ B) = ΔA ⋈ B_old + A_new ⋈ ΔB`.
//!
//! A side that is a basic graph pattern is probed at the snapshot the term needs. A side
//! that is anything else keeps an arrangement of its rows by the join key, the shared
//! variables both sides always bind. Shared variables that a side may leave unbound are
//! checked row by row, as SPARQL's compatible mappings ask.

use super::super::pass::{EffectiveChanges, Pass, Which};
use super::super::persist::{Reader, Writer};
use super::super::prov::{self, AChanges, AnnMap, Provenance};
use super::super::zset::{Changes, consolidate, row_bytes};
use super::super::{budget::ScratchLease, terms::Terms, zset::Row};
use super::{Arrangement, Merge, Node, for_each_side_match_a};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use sparkles_core::error::Result;
use sparkles_core::id::Id;

#[derive(Clone, Debug)]
pub struct Join {
    pub left: Node,
    pub right: Node,
    pub m: Merge,
    /// the left's rows, unless the left is a pattern
    pub larr: Option<Arrangement>,
    pub rarr: Option<Arrangement>,
    /// the annotations of the arranged rows, when the circuit keeps them (spec F13 §5)
    pub lann: Option<AnnMap>,
    pub rann: Option<AnnMap>,
    prov: Provenance,
}

impl Join {
    pub fn new(left: Node, right: Node) -> Join {
        let m = Merge::new(&left, &right);
        let larr = left
            .as_bgp()
            .is_none()
            .then(|| Arrangement::new(m.key.iter().map(|k| k.0).collect(), left.schema.len()));
        let rarr = right
            .as_bgp()
            .is_none()
            .then(|| Arrangement::new(m.key.iter().map(|k| k.1).collect(), right.schema.len()));
        Join {
            left,
            right,
            m,
            larr,
            rarr,
            lann: None,
            rann: None,
            prov: Provenance::None,
        }
    }

    pub fn enable_prov(&mut self, mode: Provenance) {
        self.prov = mode;
        let on = !mode.is_none();
        self.lann = (on && self.larr.is_some()).then(AnnMap::default);
        self.rann = (on && self.rarr.is_some()).then(AnnMap::default);
    }

    /// [`init`](Self::init) with annotations: a merged row's annotation is the product
    /// of its sides' annotations as their states keep them.
    pub fn init_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        let l_mark = p.output_lease_mark();
        let l_raw = self.left.init_a(p)?;
        let l_lease = p.take_output_leases_since(l_mark);
        let l = prov::consolidate(l_raw);
        let r_mark = p.output_lease_mark();
        let r_raw = self.right.init_a(p)?;
        let r_lease = p.take_output_leases_since(r_mark);
        let r = prov::consolidate(r_raw);
        let mut tracked = self.bytes();
        let lw = self.left.schema.len();
        let rw = self.right.schema.len();
        let l = if let (Some(larr), Some(lann)) = (&mut self.larr, &mut self.lann) {
            let other = self.rarr.as_ref().map_or(0, |a| a.bytes())
                + self.rann.as_ref().map_or(0, |m| prov::map_bytes(m, rw));
            larr.clear();
            lann.clear();
            p.sync_op_state(&mut tracked, other)?;
            let mut eff = EffectiveChanges::new(p);
            for (idx, (row, w, a)) in l.into_iter().enumerate() {
                if idx % 1024 == 1023 {
                    p.tick()?;
                }
                let est = other + larr.annotated_peak(lann, &row, w, &a);
                if est > tracked {
                    p.sync_op_state(&mut tracked, est)?;
                }
                larr.add(&row, w);
                eff.push(p, lw, lann, (row, w, a))?;
            }
            p.sync_op_state(
                &mut tracked,
                other + larr.bytes() + prov::map_bytes(lann, lw),
            )?;
            drop(l_lease);
            let (eff, eff_lease) = eff.into_parts();
            (eff, vec![eff_lease])
        } else {
            (l, l_lease)
        };
        let (l, l_lease) = l;
        let r = if let (Some(rarr), Some(rann)) = (&mut self.rarr, &mut self.rann) {
            let other = self.larr.as_ref().map_or(0, |a| a.bytes())
                + self.lann.as_ref().map_or(0, |m| prov::map_bytes(m, lw));
            rarr.clear();
            rann.clear();
            p.sync_op_state(&mut tracked, other)?;
            let mut eff = EffectiveChanges::new(p);
            for (idx, (row, w, a)) in r.into_iter().enumerate() {
                if idx % 1024 == 1023 {
                    p.tick()?;
                }
                let est = other + rarr.annotated_peak(rann, &row, w, &a);
                if est > tracked {
                    p.sync_op_state(&mut tracked, est)?;
                }
                rarr.add(&row, w);
                eff.push(p, rw, rann, (row, w, a))?;
            }
            p.sync_op_state(
                &mut tracked,
                other + rarr.bytes() + prov::map_bytes(rann, rw),
            )?;
            drop(r_lease);
            let (eff, eff_lease) = eff.into_parts();
            (eff, vec![eff_lease])
        } else {
            (r, r_lease)
        };
        let (r, r_lease) = r;
        let mut by_key_lease = p.scratch_lease();
        let key_w = self.m.key.len();
        by_key_lease.try_reserve((r.len() as u64).saturating_mul(row_bytes(key_w) + 32))?;
        let mut by_key: FxHashMap<_, Vec<usize>> = FxHashMap::default();
        for (i, (row, _, _)) in r.iter().enumerate() {
            by_key.entry(self.m.key_right(row)).or_default().push(i);
        }
        let out_width = self.m.out.len();
        let mut out = AChanges::new();
        let mut out_lease = p.scratch_lease();
        let mut out_ann_bytes = 0u64;
        for (a, wa, aa) in &l {
            p.tick()?;
            if let Some(is) = by_key.get(&self.m.key_left(a)) {
                for &i in is {
                    let (b, wb, ab) = &r[i];
                    if self.m.compatible(a, b) {
                        let merged_ann = aa.mul(ab);
                        p.preadmit_achanges_push(
                            &out,
                            out_width,
                            &mut out_ann_bytes,
                            merged_ann.bytes(),
                            &mut out_lease,
                        )?;
                        out.push((self.m.merge(a, b), wa * wb, merged_ann));
                    }
                }
            }
        }
        drop(by_key);
        drop(by_key_lease);
        drop(r);
        drop(r_lease);
        drop(l);
        drop(l_lease);
        p.push_output_lease(out_lease);
        Ok(out)
    }

    /// [`delta`](Self::delta) with annotations. Each side's change is first absorbed
    /// into its state, and the effective change joins, so the output's change is the
    /// change of the product of the states.
    pub fn delta_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        let l_mark = p.output_lease_mark();
        let dl_raw = self.left.delta_a(p)?;
        let dl_lease = p.take_output_leases_since(l_mark);
        let dl = prov::consolidate(dl_raw);
        let r_mark = p.output_lease_mark();
        let dr_raw = self.right.delta_a(p)?;
        let dr_lease = p.take_output_leases_since(r_mark);
        let dr = prov::consolidate(dr_raw);
        let mut tracked = self.bytes();
        let lw = self.left.schema.len();
        let rw = self.right.schema.len();
        let (dl, dl_lease) = if let (Some(larr), Some(lann)) = (&mut self.larr, &mut self.lann) {
            let other = self.rarr.as_ref().map_or(0, |a| a.bytes())
                + self.rann.as_ref().map_or(0, |m| prov::map_bytes(m, rw));
            let mut eff = EffectiveChanges::new(p);
            for (idx, (row, w, a)) in dl.into_iter().enumerate() {
                if idx % 1024 == 1023 {
                    p.tick()?;
                }
                let est = other + larr.annotated_peak(lann, &row, w, &a);
                if est > tracked {
                    p.sync_op_state(&mut tracked, est)?;
                }
                larr.add(&row, w);
                eff.push(p, lw, lann, (row, w, a))?;
            }
            p.sync_op_state(
                &mut tracked,
                other + larr.bytes() + prov::map_bytes(lann, lw),
            )?;
            drop(dl_lease);
            let (eff, eff_lease) = eff.into_parts();
            (eff, vec![eff_lease])
        } else {
            (dl, dl_lease)
        };
        let out_width = self.m.out.len();
        let mut out = AChanges::new();
        let mut out_lease = p.scratch_lease();
        let mut out_ann_bytes = 0u64;
        // ΔA ⋈ B_old
        for (a, wa, aa) in &dl {
            p.tick()?;
            let key = self.m.key_left(a);
            let seed = self.m.seed_right(a);
            for_each_side_match_a(
                p,
                &self.right,
                self.rarr.as_ref(),
                self.rann.as_ref(),
                Which::Old,
                &key,
                &seed,
                |b, wb, ab, p| {
                    if self.m.compatible(a, b) {
                        let merged_ann = aa.mul(ab);
                        p.preadmit_achanges_push(
                            &out,
                            out_width,
                            &mut out_ann_bytes,
                            merged_ann.bytes(),
                            &mut out_lease,
                        )?;
                        out.push((self.m.merge(a, b), wa * wb, merged_ann));
                    }
                    Ok(())
                },
            )?;
        }
        drop(dl);
        drop(dl_lease);
        let (dr, dr_lease) = if let (Some(rarr), Some(rann)) = (&mut self.rarr, &mut self.rann) {
            let other = self.larr.as_ref().map_or(0, |a| a.bytes())
                + self.lann.as_ref().map_or(0, |m| prov::map_bytes(m, lw));
            let mut eff = EffectiveChanges::new(p);
            for (idx, (row, w, a)) in dr.into_iter().enumerate() {
                if idx % 1024 == 1023 {
                    p.tick()?;
                }
                let est = other + rarr.annotated_peak(rann, &row, w, &a);
                if est > tracked {
                    p.sync_op_state(&mut tracked, est)?;
                }
                rarr.add(&row, w);
                eff.push(p, rw, rann, (row, w, a))?;
            }
            p.sync_op_state(
                &mut tracked,
                other + rarr.bytes() + prov::map_bytes(rann, rw),
            )?;
            drop(dr_lease);
            let (eff, eff_lease) = eff.into_parts();
            (eff, vec![eff_lease])
        } else {
            (dr, dr_lease)
        };
        // A_new ⋈ ΔB
        for (b, wb, ab) in &dr {
            p.tick()?;
            let key = self.m.key_right(b);
            let seed = self.m.seed_left(b);
            for_each_side_match_a(
                p,
                &self.left,
                self.larr.as_ref(),
                self.lann.as_ref(),
                Which::New,
                &key,
                &seed,
                |a, wa, aa, p| {
                    if self.m.compatible(a, b) {
                        let merged_ann = aa.mul(ab);
                        p.preadmit_achanges_push(
                            &out,
                            out_width,
                            &mut out_ann_bytes,
                            merged_ann.bytes(),
                            &mut out_lease,
                        )?;
                        out.push((self.m.merge(a, b), wa * wb, merged_ann));
                    }
                    Ok(())
                },
            )?;
        }
        drop(dr);
        drop(dr_lease);
        p.push_output_lease(out_lease);
        Ok(out)
    }

    pub fn init(&mut self, p: &mut Pass) -> Result<Changes> {
        let l_mark = p.output_lease_mark();
        let l_raw = self.left.init(p)?;
        let l_lease = p.take_output_leases_since(l_mark);
        let l = consolidate(l_raw);
        let r_mark = p.output_lease_mark();
        let r_raw = self.right.init(p)?;
        let r_lease = p.take_output_leases_since(r_mark);
        let r = consolidate(r_raw);
        let mut tracked = self.bytes();
        // a rebuild starts from nothing: the old rows hold ids of the old term space
        let ann_other = self
            .lann
            .as_ref()
            .map_or(0, |m| prov::map_bytes(m, self.left.schema.len()))
            + self
                .rann
                .as_ref()
                .map_or(0, |m| prov::map_bytes(m, self.right.schema.len()));
        if let Some(larr) = &mut self.larr {
            let other = self.rarr.as_ref().map_or(0, |a| a.bytes()) + ann_other;
            larr.clear();
            p.sync_op_state(&mut tracked, other)?;
            for (idx, (row, w)) in l.iter().enumerate() {
                if idx % 1024 == 1023 {
                    p.tick()?;
                }
                let est = other + larr.bytes() + larr.growth_for(row, *w);
                if est > tracked {
                    p.sync_op_state(&mut tracked, est)?;
                }
                larr.add(row, *w);
            }
            p.sync_op_state(&mut tracked, other + larr.bytes())?;
        }
        if let Some(rarr) = &mut self.rarr {
            let other = self.larr.as_ref().map_or(0, |a| a.bytes()) + ann_other;
            rarr.clear();
            p.sync_op_state(&mut tracked, other)?;
            for (idx, (row, w)) in r.iter().enumerate() {
                if idx % 1024 == 1023 {
                    p.tick()?;
                }
                let est = other + rarr.bytes() + rarr.growth_for(row, *w);
                if est > tracked {
                    p.sync_op_state(&mut tracked, est)?;
                }
                rarr.add(row, *w);
            }
            p.sync_op_state(&mut tracked, other + rarr.bytes())?;
        }
        let mut by_key_lease = p.scratch_lease();
        let key_w = self.m.key.len();
        by_key_lease.try_reserve((r.len() as u64).saturating_mul(row_bytes(key_w) + 32))?;
        let mut by_key: FxHashMap<_, Vec<usize>> = FxHashMap::default();
        for (i, (row, _)) in r.iter().enumerate() {
            by_key.entry(self.m.key_right(row)).or_default().push(i);
        }
        let out_width = self.m.out.len();
        let mut out = Changes::new();
        let mut out_lease = p.scratch_lease();
        for (a, wa) in &l {
            p.tick()?;
            if let Some(is) = by_key.get(&self.m.key_left(a)) {
                for &i in is {
                    let (b, wb) = &r[i];
                    if self.m.compatible(a, b) {
                        p.preadmit_changes_push(&out, out_width, &mut out_lease)?;
                        out.push((self.m.merge(a, b), wa * wb));
                    }
                }
            }
        }
        drop(by_key);
        drop(by_key_lease);
        drop(r);
        drop(r_lease);
        drop(l);
        drop(l_lease);
        p.push_output_lease(out_lease);
        Ok(out)
    }

    // The partner arrangement and the resolved BGP slots are immutable for
    // the duration of each half join. Resolve local constants once on the
    // owning pass. Probes then need no access to its mutable term dictionary.
    fn probe_delta(
        &self,
        p: &mut Pass,
        rows: &mut [(Row, i64)],
        left: bool,
        out: &mut Changes,
        lease: &mut ScratchLease,
    ) -> Result<()> {
        let (node, arrangement, which) = if left {
            (&self.right, self.rarr.as_ref(), Which::Old)
        } else {
            (&self.left, self.larr.as_ref(), Which::New)
        };
        let bgp = node.as_bgp().map(|b| (b, b.resolve(p)));
        let merge = &self.m;
        let width = merge.out.len();
        let probe = |p: &mut Pass,
                     rows: &[(Row, i64)],
                     out: &mut Changes,
                     lease: &mut ScratchLease|
         -> Result<()> {
            for (row, weight) in rows {
                p.tick()?;
                let mut emit = |other: &[Id], w: i64, pass: &Pass| -> Result<()> {
                    let (a, b) = if left {
                        (&row[..], other)
                    } else {
                        (other, &row[..])
                    };
                    if merge.compatible(a, b) {
                        pass.preadmit_changes_push(out, width, lease)?;
                        out.push((merge.merge(a, b), weight * w));
                    }
                    Ok(())
                };
                if let Some(arr) = arrangement {
                    let key = if left {
                        merge.key_left(row)
                    } else {
                        merge.key_right(row)
                    };
                    for (i, (r, w)) in arr.get(&key).enumerate() {
                        if i % 1024 == 1023 {
                            p.check_control()?;
                        }
                        emit(r, w, p)?;
                    }
                } else {
                    let (b, slots) = bgp.as_ref().expect("unarranged side is a BGP");
                    let seed = if left {
                        merge.seed_right(row)
                    } else {
                        merge.seed_left(row)
                    };
                    let (matches, _credit) = b.probe_with_charged(p, slots, which, &seed)?;
                    for (r, w) in &matches {
                        emit(r, *w, p)?;
                    }
                }
            }
            Ok(())
        };
        if rows.len() <= 10_000
            || p.build_checks.is_some()
            || rayon::current_thread_index().is_none()
            || rayon::current_num_threads() == 1
        {
            return probe(p, rows, out, lease);
        }
        let (new, old, control, vars) = (&p.new, &p.old, p.control, p.vars);
        let (access, budget, inference) = (&p.access, &p.budget, &p.inference);
        // Partition in place so the delta stays covered by its original
        // lease. Further split a skewed bin (including a Cartesian product)
        // because no worker mutates the partner arrangement.
        use std::hash::{Hash, Hasher};
        let workers = rayon::current_num_threads().min(rows.len().div_ceil(1024));
        let bin = |row: &Row| {
            let mut hash = rustc_hash::FxHasher::default();
            for &(a, b) in &merge.key {
                row[if left { a } else { b }].hash(&mut hash);
            }
            hash.finish() as usize % workers
        };
        let mut partition_credit = p.scratch_lease();
        partition_credit.try_reserve(workers as u64 * 128)?;
        let mut ends = vec![0; workers];
        for (i, (row, _)) in rows.iter().enumerate() {
            if i % 1024 == 0 {
                control.check()?;
            }
            ends[bin(row)] += 1;
        }
        let mut next = Vec::with_capacity(workers);
        let mut total = 0;
        for end in &mut ends {
            next.push(total);
            total += *end;
            *end = total;
        }
        for i in 0..workers {
            while next[i] < ends[i] {
                let at = next[i];
                let dest = bin(&rows[at].0);
                if next[dest] % 1024 == 0 {
                    control.check()?;
                }
                rows.swap(at, next[dest]);
                next[dest] += 1;
            }
        }
        let chunk = rows.len().div_ceil(workers);
        let parts = ends
            .par_iter()
            .enumerate()
            .flat_map_iter(|(i, &end)| {
                let start = if i == 0 { 0 } else { ends[i - 1] };
                rows[start..end].chunks(chunk)
            })
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(|rows| {
                control.check()?;
                let mut terms = Terms::default();
                let vis = crate::pass::Vis::new(access.as_ref(), new);
                let mut local = Pass::new(
                    new.clone(),
                    old.clone(),
                    &[],
                    &[],
                    &mut terms,
                    &vis,
                    access.clone(),
                    control,
                    vars,
                );
                local.budget = budget.clone();
                local.inference = inference.clone();
                let mut credit = local.scratch_lease();
                let mut part = Changes::new();
                probe(&mut local, rows, &mut part, &mut credit)?;
                Ok((part, credit))
            })
            .collect::<Result<Vec<_>>>()?;
        // Keep all row payloads charged during the move and admit the
        // destination vector before its allocation, in input chunk order.
        let count = parts.iter().map(|(v, _)| v.len()).sum::<usize>();
        let bytes = (out.len() + count).max(out.capacity()) as u64
            * std::mem::size_of::<(Row, i64)>() as u64;
        lease.try_set(bytes + out.len() as u64 * width as u64 * 8)?;
        out.reserve_exact(count);
        for (part, mut credit) in parts {
            credit.transfer_to(lease, part.len() as u64 * width as u64 * 8);
            out.extend(part);
        }
        Ok(())
    }

    pub fn delta(&mut self, p: &mut Pass) -> Result<Changes> {
        let l_mark = p.output_lease_mark();
        let dl_raw = self.left.delta(p)?;
        let dl_lease = p.take_output_leases_since(l_mark);
        let mut dl = consolidate(dl_raw);
        let r_mark = p.output_lease_mark();
        let dr_raw = self.right.delta(p)?;
        let dr_lease = p.take_output_leases_since(r_mark);
        let mut dr = consolidate(dr_raw);
        let mut tracked = self.bytes();
        let mut out = Changes::new();
        let mut out_lease = p.scratch_lease();
        // ΔA ⋈ B_old
        self.probe_delta(p, &mut dl, true, &mut out, &mut out_lease)?;
        let ann_other = self
            .lann
            .as_ref()
            .map_or(0, |m| prov::map_bytes(m, self.left.schema.len()))
            + self
                .rann
                .as_ref()
                .map_or(0, |m| prov::map_bytes(m, self.right.schema.len()));
        if let Some(larr) = &mut self.larr {
            let other = self.rarr.as_ref().map_or(0, |a| a.bytes()) + ann_other;
            for (idx, (row, w)) in dl.iter().enumerate() {
                if idx % 1024 == 1023 {
                    p.tick()?;
                }
                let est = other + larr.bytes() + larr.growth_for(row, *w);
                if est > tracked {
                    p.sync_op_state(&mut tracked, est)?;
                }
                larr.add(row, *w);
            }
            p.sync_op_state(&mut tracked, other + larr.bytes())?;
        }
        drop(dl);
        drop(dl_lease);
        // A_new ⋈ ΔB
        self.probe_delta(p, &mut dr, false, &mut out, &mut out_lease)?;
        if let Some(rarr) = &mut self.rarr {
            let other = self.larr.as_ref().map_or(0, |a| a.bytes()) + ann_other;
            for (idx, (row, w)) in dr.iter().enumerate() {
                if idx % 1024 == 1023 {
                    p.tick()?;
                }
                let est = other + rarr.bytes() + rarr.growth_for(row, *w);
                if est > tracked {
                    p.sync_op_state(&mut tracked, est)?;
                }
                rarr.add(row, *w);
            }
            p.sync_op_state(&mut tracked, other + rarr.bytes())?;
        }
        drop(dr);
        drop(dr_lease);
        p.push_output_lease(out_lease);
        Ok(out)
    }

    pub fn bytes(&self) -> u64 {
        self.larr.as_ref().map_or(0, |a| a.bytes())
            + self.rarr.as_ref().map_or(0, |a| a.bytes())
            + self
                .lann
                .as_ref()
                .map_or(0, |m| prov::map_bytes(m, self.left.schema.len()))
            + self
                .rann
                .as_ref()
                .map_or(0, |m| prov::map_bytes(m, self.right.schema.len()))
    }

    pub fn clear(&mut self) {
        if let Some(a) = &mut self.larr {
            a.clear();
        }
        if let Some(a) = &mut self.rarr {
            a.clear();
        }
        if let Some(m) = &mut self.lann {
            *m = AnnMap::default();
        }
        if let Some(m) = &mut self.rann {
            *m = AnnMap::default();
        }
    }

    pub fn save(&self, w: &mut Writer) -> Result<()> {
        for a in [&self.larr, &self.rarr].into_iter().flatten() {
            a.save(w)?;
        }
        for m in [&self.lann, &self.rann].into_iter().flatten() {
            prov::save_map(w, m)?;
        }
        Ok(())
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        for a in [&mut self.larr, &mut self.rarr].into_iter().flatten() {
            a.load(r)?;
        }
        let mode = self.prov;
        for m in [&mut self.lann, &mut self.rann].into_iter().flatten() {
            *m = prov::load_map(r, mode)?;
        }
        Ok(())
    }
}

#[test]
fn annotated_join_admits_the_annotation_table_before_inserting() {
    use super::{Op, linear::Values};
    use crate::budget::ViewBudget;
    use crate::pass::Vis;
    use crate::prov::Ann;
    use sparkles_core::store::{Store, StoreOptions};
    use sparkles_core::task::Control;

    const WIDTH: usize = 16;
    let snap = Store::in_memory(StoreOptions::default()).snapshot();
    let vis = Vis::new(None, &snap);
    let control = Control::none();
    let values = |rows| Node {
        op: Op::Values(Box::new(Values { rows })),
        schema: (0..WIDTH as u32).collect(),
        certain: Vec::new(),
    };
    let mut empty = Join::new(values(vec![vec![None; WIDTH]]), values(Vec::new()));
    empty.enable_prov(Provenance::Count);

    // Measure the retained allocations independently of the growth projection.
    let mut filled = empty.clone();
    let row = vec![Id::UNDEF; WIDTH].into_boxed_slice();
    filled.larr.as_mut().unwrap().add(&row, 1);
    filled.lann.as_mut().unwrap().insert(row, Ann::Count(1));
    let output = 4 * size_of::<(Row, i64, Ann)>() + WIDTH * size_of::<Id>();
    let peak = filled.bytes() + output as u64 + Ann::Count(1).bytes();
    for limit in [peak - 1, peak] {
        let mut join = empty.clone();
        // Drop all shared slab owners before admission.
        join.larr.as_mut().unwrap().clear();
        join.rarr.as_mut().unwrap().clear();
        let budget = ViewBudget::new(Some(limit), None);
        let mut terms = Terms::default();
        let mut pass = Pass::new(
            snap.clone(),
            None,
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &control,
            &[],
        );
        pass.prov = Provenance::Count;
        pass.budget = Some(budget.handle());
        pass.reserve_pass(join.bytes()).unwrap();
        let result = join.init_a(&mut pass);
        let annotations = join.lann.as_ref().unwrap();
        if limit < peak {
            assert!(matches!(
                result,
                Err(sparkles_core::Error::BudgetExceeded(_))
            ));
            assert_eq!(annotations.allocation_size(), 0);
        } else {
            assert!(result.unwrap().is_empty());
            assert_eq!(annotations.len(), 1);
            assert_eq!(join.bytes(), filled.bytes());
        }
    }
}

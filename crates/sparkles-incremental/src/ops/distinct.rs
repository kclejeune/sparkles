//! Distinct: a row's output weight is 1 while its input weight is positive, so the
//! operator emits `+1` or `−1` when the input weight crosses zero. `REDUCED` is
//! maintained as `DISTINCT`, and a CONSTRUCT template's triples pass through it because
//! a graph is a set.

use super::super::pass::Pass;
use super::super::persist::{Reader, Writer};
use super::super::prov::AChanges;
use super::super::zset::Changes;
use super::Node;
use sparkles_core::error::Result;

#[derive(Clone, Debug)]
pub struct Distinct {
    pub inner: Node,
    pub weights: super::RowSlab<i64>,
}

impl Distinct {
    fn apply(&mut self, p: &mut Pass, c: Changes) -> Result<Changes> {
        let mut out = Changes::new();
        let mut tracked = self.bytes();
        for (i, (r, w)) in c.into_iter().enumerate() {
            let old = self.weights.get(&r).unwrap_or_default();
            let new = old + w;
            if old == 0 && new != 0 {
                let peak = self.bytes() + self.weights.growth();
                if peak > tracked {
                    p.sync_op_state(&mut tracked, peak)?;
                }
            }
            self.weights.set(&r, (new != 0).then_some(new));
            match (old > 0, new > 0) {
                (false, true) => out.push((r, 1)),
                (true, false) => out.push((r, -1)),
                _ => {}
            }
            if i % 1024 == 1023 {
                p.tick()?;
                p.sync_op_state(&mut tracked, self.bytes())?;
            }
        }
        p.sync_op_state(&mut tracked, self.bytes())?;
        Ok(out)
    }

    pub fn init(&mut self, p: &mut Pass) -> Result<Changes> {
        self.weights.clear();
        let mark = p.output_lease_mark();
        let c = self.inner.init(p)?;
        let c_leases = p.take_output_leases_since(mark);
        let out = self.apply(p, c)?;
        drop(c_leases);
        Ok(out)
    }

    pub fn delta(&mut self, p: &mut Pass) -> Result<Changes> {
        let mark = p.output_lease_mark();
        let c = self.inner.delta(p)?;
        let c_leases = p.take_output_leases_since(mark);
        let out = self.apply(p, c)?;
        drop(c_leases);
        Ok(out)
    }

    /// [`apply`](Self::apply) with annotations: a row's annotation is the sum of its
    /// input rows' annotations, so every annotation change passes, with the weight's
    /// crossing when there is one.
    fn apply_a(&mut self, p: &mut Pass, c: AChanges) -> Result<AChanges> {
        let mut out = AChanges::new();
        let mut tracked = self.bytes();
        for (i, (r, w, a)) in c.into_iter().enumerate() {
            let old = self.weights.get(&r).unwrap_or_default();
            let new = old + w;
            if old == 0 && new != 0 {
                let peak = self.bytes() + self.weights.growth();
                if peak > tracked {
                    p.sync_op_state(&mut tracked, peak)?;
                }
            }
            self.weights.set(&r, (new != 0).then_some(new));
            let d = match (old > 0, new > 0) {
                (false, true) => 1,
                (true, false) => -1,
                _ => 0,
            };
            if d != 0 || !a.is_zero() {
                out.push((r, d, a));
            }
            if i % 1024 == 1023 {
                p.tick()?;
                p.sync_op_state(&mut tracked, self.bytes())?;
            }
        }
        p.sync_op_state(&mut tracked, self.bytes())?;
        Ok(out)
    }

    pub fn init_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        self.weights.clear();
        let c = self.inner.init_a(p)?;
        self.apply_a(p, c)
    }

    pub fn delta_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        let c = self.inner.delta_a(p)?;
        self.apply_a(p, c)
    }

    pub fn bytes(&self) -> u64 {
        self.weights.bytes()
    }

    pub fn clear(&mut self) {
        self.weights.clear();
    }

    pub fn save(&self, w: &mut Writer) -> Result<()> {
        w.u64(self.weights.len() as u64);
        for (row, n) in self.weights.iter() {
            w.row(row)?;
            w.i64(n);
        }
        Ok(())
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        self.weights.clear();
        let mut charged = 0;
        for _ in 0..r.u64()? {
            let row = r.row()?;
            if row.len() != self.weights.width {
                return Err(sparkles_core::error::Error::Corrupt(
                    "a DISTINCT row has the wrong width".into(),
                ));
            }
            let n = self.weights.get(&row).unwrap_or_default() + r.i64()?;
            let next = self.bytes() + self.weights.growth_for(&row, n != 0);
            if next > charged {
                r.charge_state(next - charged)?;
                charged = next;
            }
            self.weights.set(&row, (n != 0).then_some(n));
        }
        Ok(())
    }
}

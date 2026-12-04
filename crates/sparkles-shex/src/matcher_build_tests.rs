use crate::ast::SemAct;
use crate::ir::{Dir, SeId, ShapeClass, ShapeIr, TcId, TcIr, Te, TeId};
use smallvec::SmallVec;

#[derive(Default)]
pub struct Builder {
    pub tcs: Vec<TcIr>,
    pub te: Vec<Te>,
}

impl Builder {
    /// A triple constraint on `pred` (`max`: `None` unbounded) whose value
    /// expression is `value` (`None`: any value).
    pub fn tc(
        &mut self,
        pred: &str,
        dir: Dir,
        value: Option<SeId>,
        min: u32,
        max: Option<u32>,
    ) -> TeId {
        let id = TcId(self.tcs.len() as u32);
        self.tcs.push(TcIr {
            pred: pred.to_string(),
            dir,
            value,
            pair: None,
            min,
            max,
            sem_acts: Vec::new(),
        });
        self.push(Te::Tc(id))
    }

    /// `tc` with a value expression, outgoing.
    pub fn p(&mut self, pred: &str, min: u32, max: Option<u32>) -> TeId {
        self.tc(pred, Dir::Out, Some(SeId(0)), min, max)
    }

    pub fn each(&mut self, kids: Vec<TeId>, min: u32, max: Option<u32>) -> TeId {
        self.push(Te::EachOf {
            kids,
            min,
            max,
            acts: Vec::new(),
        })
    }

    pub fn one(&mut self, kids: Vec<TeId>, min: u32, max: Option<u32>) -> TeId {
        self.push(Te::OneOf {
            kids,
            min,
            max,
            acts: Vec::new(),
        })
    }

    pub fn acts(&mut self, te: TeId, acts: Vec<SemAct>) {
        match &mut self.te[te.index()] {
            Te::Tc(tc) => self.tcs[tc.index()].sem_acts = acts,
            Te::EachOf { acts: a, .. } | Te::OneOf { acts: a, .. } => *a = acts,
        }
    }

    fn push(&mut self, te: Te) -> TeId {
        self.te.push(te);
        TeId(self.te.len() as u32 - 1)
    }

    /// The shape with expression `root`: `preds`, `max_occ` and the class as the
    /// compiler computes them.
    pub fn shape(self, root: Option<TeId>, extra: &[&str], closed: bool) -> ShapeIr {
        let mut preds: Vec<(String, Dir, SmallVec<[TcId; 2]>)> = Vec::new();
        for (i, tc) in self.tcs.iter().enumerate() {
            let id = TcId(i as u32);
            match preds
                .iter_mut()
                .find(|(p, d, _)| *p == tc.pred && *d == tc.dir)
            {
                Some(e) => e.2.push(id),
                None => preds.push((tc.pred.clone(), tc.dir, SmallVec::from_elem(id, 1))),
            }
        }
        let mut max_occ = vec![Some(0); self.tcs.len()];
        if let Some(r) = root {
            occ(&self, r, Some(1), &mut max_occ);
        }
        let det = preds.iter().all(|(_, _, t)| t.len() == 1);
        let flat_root = match root.map(|r| &self.te[r.index()]) {
            None | Some(Te::Tc(_)) => true,
            Some(Te::EachOf {
                kids,
                min: 1,
                max: Some(1),
                ..
            }) => kids.iter().all(|k| matches!(self.te[k.index()], Te::Tc(_))),
            _ => false,
        };
        let class = match (det, flat_root) {
            (true, true) => ShapeClass::Flat,
            (true, false) => ShapeClass::Deterministic,
            _ => ShapeClass::Ambiguous,
        };
        let flat_each_of = crate::ir::is_flat_each_of_te(&self.te, root, self.tcs.len());
        ShapeIr {
            closed,
            extra: extra.iter().map(|s| s.to_string()).collect(),
            tcs: self.tcs,
            te: self.te,
            root,
            preds,
            max_occ,
            class,
            flat_each_of,
            sem_acts: Vec::new(),
            ext: None,
        }
    }
}

fn occ(b: &Builder, te: TeId, factor: Option<u64>, out: &mut [Option<u64>]) {
    let mul = |f: Option<u64>, m: Option<u32>| match (f, m) {
        (Some(f), Some(m)) => Some(f * u64::from(m)),
        (Some(0), None) | (None, Some(0)) => Some(0),
        _ => None,
    };
    match &b.te[te.index()] {
        Te::Tc(tc) => out[tc.index()] = mul(factor, b.tcs[tc.index()].max),
        Te::EachOf { kids, max, .. } | Te::OneOf { kids, max, .. } => {
            for &k in kids {
                occ(b, k, mul(factor, *max), out);
            }
        }
    }
}

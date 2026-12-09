//! A deterministic watched-literal solver. The conflict analyser proposes a parent
//! and pivot. Resolution owns the learned clause and checks both pivot occurrences.
//! Each database has its own units, assumptions, trail and clause identifiers.
use super::{Budget, Result, Stop};

pub(super) type Lit = i32;
const NONE: usize = usize::MAX;
#[derive(Clone, Copy)]
struct Clause {
    start: usize,
    len: usize,
    watch: [usize; 2],
    next: [usize; 2],
}
#[derive(Default, Clone, Copy)]
struct Var {
    value: i8,
    occurs: bool,
    reason: usize,
    level: usize,
}

pub(super) struct Sat {
    lits: Vec<Lit>,
    clauses: Vec<Clause>,
    heads: Vec<usize>,
    vars: Vec<Var>,
    trail: Vec<Lit>,
    resolvent: Vec<Lit>,
    level: usize,
    next_free: usize,
}

fn key(l: Lit) -> usize {
    (l.unsigned_abs() as usize - 1) * 2 + usize::from(l < 0)
}

impl Sat {
    pub(super) fn new() -> Self {
        Self {
            lits: vec![],
            clauses: vec![],
            heads: vec![],
            vars: vec![],
            trail: vec![],
            resolvent: vec![],
            level: 0,
            next_free: 0,
        }
    }
    pub(super) fn var(&mut self, b: &mut Budget) -> Result<Lit> {
        if self.vars.len() >= i32::MAX as usize / 2 {
            return Err(Stop::Limit);
        }
        b.push(&mut self.vars, Var::default())?;
        for _ in 0..2 {
            b.push(&mut self.heads, NONE)?;
        }
        b.evidence.variables += 1;
        Ok(self.vars.len() as Lit)
    }
    pub(super) fn value(&self, l: Lit) -> i8 {
        self.vars[l.unsigned_abs() as usize - 1].value * l.signum() as i8
    }
    fn attach(&mut self, id: usize, side: usize) {
        let c = &mut self.clauses[id];
        let k = key(self.lits[c.start + c.watch[side]]);
        c.next[side] = self.heads[k];
        self.heads[k] = id * 2 + side;
    }
    /// Clauses need no canonical order. Repeated literals are factored when replaying
    /// a resolution step. A tautological clause can never start a conflict.
    pub(super) fn clause(
        &mut self,
        xs: impl IntoIterator<Item = Lit>,
        b: &mut Budget,
    ) -> Result<usize> {
        b.step()?;
        b.evidence.clauses += 1;
        let start = self.lits.len();
        for l in xs {
            self.vars[l.unsigned_abs() as usize - 1].occurs = true;
            b.push(&mut self.lits, l)?;
            b.evidence.literals += 1;
        }
        let len = self.lits.len() - start;
        let id = self.clauses.len();
        b.push(
            &mut self.clauses,
            Clause {
                start,
                len,
                watch: [0, 1],
                next: [NONE; 2],
            },
        )?;
        if len >= 2 {
            self.attach(id, 0);
            self.attach(id, 1);
        }
        Ok(id)
    }
    fn assign(&mut self, l: Lit, why: usize, b: &mut Budget) -> Result<()> {
        b.push(&mut self.trail, l)?;
        self.vars[l.unsigned_abs() as usize - 1] = Var {
            value: l.signum() as i8,
            occurs: true,
            reason: why,
            level: self.level,
        };
        Ok(())
    }
    fn propagate(&mut self, pos: &mut usize, b: &mut Budget) -> Result<Option<usize>> {
        while *pos < self.trail.len() {
            b.read()?;
            b.evidence.propagations += 1;
            let l = -self.trail[*pos];
            *pos += 1;
            let k = key(l);
            let mut link = self.heads[k];
            let mut previous = NONE;
            while link != NONE {
                b.read()?;
                let (id, side) = (link / 2, link % 2);
                let c = self.clauses[id];
                let next = c.next[side];
                let other = c.watch[1 - side];
                let unit = self.lits[c.start + other];
                if self.value(unit) != 1 {
                    let mut replace = None;
                    for i in 0..c.len {
                        b.read()?;
                        if i != other
                            && i != c.watch[side]
                            && self.value(self.lits[c.start + i]) >= 0
                        {
                            replace = Some(i);
                            break;
                        }
                    }
                    if let Some(i) = replace {
                        if previous == NONE {
                            self.heads[k] = next;
                        } else {
                            self.clauses[previous / 2].next[previous % 2] = next;
                        }
                        self.clauses[id].watch[side] = i;
                        self.attach(id, side);
                        link = next;
                        continue;
                    }
                    if self.value(unit) < 0 {
                        return Ok(Some(id));
                    }
                    if self.value(unit) == 0 {
                        self.assign(unit, id, b)?;
                    }
                }
                previous = link;
                link = next;
            }
        }
        Ok(None)
    }
    pub(super) fn clause_count(&self) -> usize {
        self.clauses.len()
    }

    pub(super) fn premise(&self, id: usize) -> Option<&[Lit]> {
        let c = self.clauses.get(id)?;
        self.lits.get(c.start..c.start.checked_add(c.len)?)
    }

    #[cfg(test)]
    pub(super) fn flip_first_literal(&mut self, id: usize) {
        self.lits[self.clauses[id].start] *= -1;
    }

    fn parent(&self, id: usize) -> &[Lit] {
        let c = self.clauses[id];
        &self.lits[c.start..c.start + c.len]
    }
    /// The proof kernel receives only immutable database clauses and a signed pivot.
    /// It builds their actual resolvent. Substituting the analyser's desired nogood
    /// here would trust its implication graph as a logical justification.
    fn resolve(&mut self, parent: usize, pivot: Lit, b: &mut Budget) -> Result<()> {
        b.step()?;
        b.evidence.resolutions += 1;
        let mut found = false;
        let mut i = 0;
        while i < self.resolvent.len() {
            b.read()?;
            if self.resolvent[i] == -pivot {
                self.resolvent.swap_remove(i);
                found = true;
            } else {
                i += 1;
            }
        }
        if !found {
            return Err(Stop::Invalid);
        }
        found = false;
        let c = self.clauses[parent];
        for i in c.start..c.start + c.len {
            let l = self.lits[i];
            b.read()?;
            if l == pivot {
                found = true;
                continue;
            }
            let mut duplicate = false;
            for &r in &self.resolvent {
                b.read()?;
                if r == -l {
                    return Err(Stop::Invalid);
                }
                if r == l {
                    duplicate = true;
                    break;
                }
            }
            if !duplicate {
                b.push(&mut self.resolvent, l)?;
            }
        }
        if !found {
            return Err(Stop::Invalid);
        }
        Ok(())
    }
    fn learn(&mut self, id: usize, b: &mut Budget) -> Result<Option<(Lit, usize)>> {
        b.evidence.conflicts += 1;
        self.resolvent.clear();
        for i in 0..self.clauses[id].len {
            let lit = self.parent(id)[i];
            let mut fresh = true;
            for r in &self.resolvent {
                b.read()?;
                fresh &= *r != lit;
            }
            if fresh {
                b.push(&mut self.resolvent, lit)?;
            }
        }
        // Resolve in reverse trail order. Every reason precedes its conclusion,
        // so the finished clause contains only negations of decision literals.
        for i in (0..self.trail.len()).rev() {
            b.read()?;
            let p = self.trail[i];
            let v = self.vars[p.unsigned_abs() as usize - 1];
            if v.reason == NONE {
                continue;
            }
            for j in 0..self.resolvent.len() {
                b.read()?;
                if self.resolvent[j] == -p {
                    self.resolve(v.reason, p, b)?;
                    break;
                }
            }
        }
        if self.resolvent.is_empty() {
            return Ok(None);
        }
        // The two highest levels must be watched before backjumping.
        for i in 0..self.resolvent.len().min(2) {
            let mut best = i;
            for j in i + 1..self.resolvent.len() {
                b.read()?;
                let level = |l: Lit| self.vars[l.unsigned_abs() as usize - 1].level;
                if level(self.resolvent[j]) > level(self.resolvent[best]) {
                    best = j;
                }
            }
            self.resolvent.swap(i, best);
        }
        let xs = std::mem::take(&mut self.resolvent);
        let unit = xs[0];
        let level = xs
            .get(1)
            .map_or(0, |l| self.vars[l.unsigned_abs() as usize - 1].level);
        let learned = self.clause(xs.iter().copied(), b)?;
        self.resolvent = xs;
        while let Some(&l) = self.trail.last() {
            b.read()?;
            let v = &mut self.vars[l.unsigned_abs() as usize - 1];
            if v.level <= level {
                break;
            }
            self.next_free = self.next_free.min(l.unsigned_abs() as usize - 1);
            v.value = 0;
            self.trail.pop();
        }
        self.level = level;
        Ok(Some((unit, learned)))
    }
    pub(super) fn restart(&mut self, b: &mut Budget) -> Result<()> {
        while let Some(l) = self.trail.pop() {
            b.read()?;
            self.vars[l.unsigned_abs() as usize - 1].value = 0;
        }
        self.level = 0;
        self.next_free = 0;
        Ok(())
    }
    pub(super) fn solve(&mut self, b: &mut Budget) -> Result<bool> {
        let mut pos = 0;
        for i in 0..self.clauses.len() {
            b.read()?;
            match self.parent(i) {
                [] => return Ok(false),
                &[l] if self.value(l) < 0 => {
                    // Two initial units (or a previously assumed unit) resolve to empty.
                    return match self.learn(i, b)? {
                        None => Ok(false),
                        Some(_) => Err(Stop::Invalid),
                    };
                }
                &[l] if self.value(l) == 0 => self.assign(l, i, b)?,
                _ => (),
            }
        }
        loop {
            if let Some(id) = self.propagate(&mut pos, b)? {
                let Some((l, why)) = self.learn(id, b)? else {
                    return Ok(false);
                };
                pos = self.trail.len();
                self.assign(l, why, b)?;
            } else {
                let mut decision = None;
                for i in self.next_free..self.vars.len() {
                    b.read()?;
                    if self.vars[i].occurs && self.vars[i].value == 0 {
                        self.next_free = i + 1;
                        decision = Some(-((i + 1) as Lit));
                        break;
                    }
                }
                let Some(l) = decision else {
                    return Ok(true);
                };
                b.step()?;
                b.evidence.decisions += 1;
                self.level += 1;
                self.assign(l, NONE, b)?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolution_rejects_a_missing_signed_pivot() {
        super::super::tests::run_test(|b| {
            let mut db = Sat::new();
            let p = db.var(b).unwrap();
            let q = db.var(b).unwrap();
            let wrong = db.clause([-p, q], b).unwrap();
            db.resolvent.push(-p);
            assert!(matches!(db.resolve(wrong, p, b), Err(Stop::Invalid)));
        });
    }
    #[test]
    fn conflict_learning_matches_all_assignments_on_small_formulas() {
        let mut state = 15u32;
        let mut random = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            state.rotate_left(13)
        };
        for _ in 0..250 {
            super::super::tests::run_test(|b| {
                let mut db = Sat::new();
                for _ in 0..4 {
                    db.var(b).unwrap();
                }
                let clauses: Vec<Vec<Lit>> = (0..(random() % 20 + 3))
                    .map(|_| {
                        (0..(random() % 4 + 1))
                            .map(|_| {
                                let l = random() % 8;
                                let var = 1 + (l / 2) as Lit;
                                if l % 2 == 0 { var } else { -var }
                            })
                            .collect()
                    })
                    .collect();
                let exists = (0u32..16).any(|mask| {
                    clauses.iter().all(|c| {
                        c.iter()
                            .any(|l| ((mask >> (l.unsigned_abs() - 1)) & 1 != 0) == (*l > 0))
                    })
                });
                for c in &clauses {
                    db.clause(c.iter().copied(), b).unwrap();
                }
                assert_eq!(db.solve(b).unwrap(), exists, "{clauses:?}");
            })
        }
    }
}

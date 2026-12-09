//! Finite countermodels and unrestricted ground refutations for counted DL frontiers.
use super::*;
use crate::transform::Meter;
use crate::vocab;
use AxiomKind as K;
use ClassExpression as C;
use ObjectPropertyExpression as P;

mod encode;
mod isolated;
mod lower;
mod model;
mod output;
mod sat;
mod syntax;

#[derive(Debug)]
enum Stop {
    Limit,
    Invalid,
    Caller(Error),
}
type Result<T> = std::result::Result<T, Stop>;
impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        Self::Caller(e)
    }
}

struct Budget<'a> {
    memory: Meter<'a>,
    limits: &'a Limits,
    spent: usize,
    bound: usize,
    visits: usize,
    evidence: HybridEvidence,
}
impl Budget<'_> {
    fn step(&mut self) -> Result<()> {
        if self.spent >= self.bound {
            return Err(Stop::Limit);
        }
        self.spent += 1;
        if self.spent.is_multiple_of(64) {
            poll(self.limits)?;
        }
        Ok(())
    }
    fn read(&mut self) -> Result<()> {
        if self.visits.is_multiple_of(16) {
            self.step()?;
        }
        self.visits += 1;
        Ok(())
    }
    fn push<T>(&mut self, v: &mut Vec<T>, x: T) -> Result<()> {
        self.read()?;
        self.memory.push(v, x).then_some(()).ok_or(Stop::Limit)
    }
    fn zeros<T: Clone>(&mut self, len: usize, x: T) -> Result<Vec<T>> {
        let bytes = len.checked_mul(size_of::<T>()).ok_or(Stop::Limit)?;
        if !self.memory.grow(bytes) {
            return Err(Stop::Limit);
        }
        let mut v = Vec::with_capacity(len);
        for _ in 0..len {
            self.read()?;
            v.push(x.clone());
        }
        Ok(v)
    }
}
/// Bottom-up merge sort reads one slot per output on every pass. Both the
/// work debit and the scratch capacity are independent of the permutation.
fn canonical_rows<'a>(input: &[&'a K], b: &mut Budget) -> Result<Vec<&'a K>> {
    use polled::PolledKey;
    use std::hash::Hasher;
    let Some(&first) = input.first() else {
        return Ok(Vec::new());
    };
    let mut rows = b.zeros(input.len(), (("", 0u64), first))?;
    let mut unsupported = false;
    for (dst, &ax) in rows.iter_mut().zip(input) {
        b.read()?;
        // Validate recursive expressions before any structural comparison or
        // hashing. A bounded IRI prefix keeps related names near one another.
        if logical(ax) && !index::top_inclusion(ax) {
            match syntax::axiom(ax, b) {
                Ok(()) => {}
                Err(Stop::Limit) => {
                    // Skip recursive hashing of this row, but charge the remaining
                    // rows identically wherever the unsupported row appeared.
                    unsupported = true;
                    continue;
                }
                Err(stop) => return Err(stop),
            }
        }
        let first_iri = visit_axiom_entities(ax, &mut |e| {
            let iri = match e {
                EntityRef::Class(c) => c.as_str(),
                EntityRef::NamedIndividual(i) => i.as_str(),
                EntityRef::ObjectProperty(p) => p.as_str(),
                _ => "",
            };
            Err::<(), _>(iri.get(..iri.len().min(512)).unwrap_or(""))
        })
        .err()
        .unwrap_or("");
        let mut hash = rustc_hash::FxHasher::default();
        ax.hash_polled(
            &mut hash,
            &mut 0,
            &Diagnostics(std::cell::RefCell::new(&mut *b)),
        )
        .map_err(diagnostic_stop)?;
        *dst = ((first_iri, hash.finish()), ax);
    }
    if unsupported {
        return Err(Stop::Limit);
    }
    let mut scratch = b.zeros(rows.len(), (("", 0), first))?;
    let mut width = 1usize;
    while width < rows.len() {
        for (chunk, out) in rows
            .chunks(width.saturating_mul(2))
            .zip(scratch.chunks_mut(width.saturating_mul(2)))
        {
            let (left, right) = chunk.split_at(width.min(chunk.len()));
            let (mut i, mut j) = (0, 0);
            for dst in out {
                b.read()?;
                if j == right.len() || (i < left.len() && left[i].0 <= right[j].0) {
                    *dst = left[i];
                    i += 1;
                } else {
                    *dst = right[j];
                    j += 1;
                }
            }
        }
        std::mem::swap(&mut rows, &mut scratch);
        width = width.saturating_mul(2);
    }
    let mut sorted = b.zeros(rows.len(), first)?;
    for (i, &(key, ax)) in rows.iter().enumerate() {
        b.read()?;
        // A hash collision cannot choose the order of unequal premises.
        if i != 0
            && rows[i - 1].0 == key
            && !ax
                .eq_polled(
                    rows[i - 1].1,
                    &mut 0,
                    &Diagnostics(std::cell::RefCell::new(&mut *b)),
                )
                .map_err(diagnostic_stop)?
        {
            return Err(Stop::Limit);
        }
        sorted[i] = ax;
    }
    let bytes = vec_bytes(&scratch) + vec_bytes(&rows);
    drop((scratch, rows));
    b.memory.free(bytes);
    Ok(sorted)
}

/// The original-profile report walks the same source rows as the solver.
struct Diagnostics<'a, 'b>(std::cell::RefCell<&'a mut Budget<'b>>);

fn diagnostic_stop(error: Error) -> Stop {
    match error {
        Error::Incomplete(_) => Stop::Limit,
        other => Stop::Caller(other),
    }
}

impl ScratchBudget for Diagnostics<'_, '_> {
    const POLL_EVERY: usize = 1;

    fn poll(&self) -> std::result::Result<(), Error> {
        self.0.borrow_mut().read().map_err(|stop| match stop {
            Stop::Caller(e) => e,
            _ => Error::Incomplete(Vec::new()),
        })
    }
    fn grow(&mut self, bytes: usize) -> std::result::Result<(), Error> {
        self.0
            .get_mut()
            .memory
            .grow(bytes)
            .then_some(())
            .ok_or_else(|| self.overflow())
    }
    fn release(&mut self, bytes: usize) {
        self.0.get_mut().memory.free(bytes);
    }
    fn overflow(&self) -> Error {
        Error::Memory {
            limit: self.0.borrow().limits.max_memory.unwrap_or(usize::MAX),
            used: usize::MAX,
        }
    }
}

struct Signature<'a> {
    classes: Vec<&'a Class>,
    roles: Vec<&'a ObjectProperty>,
    names: Vec<&'a NamedIndividual>,
}
fn add<'a, T: Ord>(v: &mut Vec<&'a T>, x: &'a T, b: &mut Budget) -> Result<()> {
    if let Err(i) = v.binary_search(&x) {
        b.push(v, x)?;
        for j in (i + 1..v.len()).rev() {
            b.read()?;
            v.swap(j, j - 1);
        }
    }
    Ok(())
}
impl<'a> Signature<'a> {
    fn read(rows: &[&'a K], b: &mut Budget) -> Result<Self> {
        let mut sig = Self {
            classes: vec![],
            roles: vec![],
            names: vec![],
        };
        for &ax in rows {
            b.read()?;
            if !logical(ax) {
                continue;
            }
            if index::top_inclusion(ax) {
                continue;
            }
            visit_axiom_entities(ax, &mut |e| {
                b.read()?;
                if e.iri_str()
                    .is_some_and(|s| s.len() > 512 || s.starts_with(dl_reduce::PREFIX))
                {
                    return Err(Stop::Limit);
                }
                match e {
                    EntityRef::Class(c)
                        if !matches!(c.as_str(), vocab::OWL_THING | vocab::OWL_NOTHING) =>
                    {
                        add(&mut sig.classes, c, b)
                    }
                    EntityRef::Class(_) => Ok(()),
                    EntityRef::DataProperty(_)
                    | EntityRef::AnnotationProperty(_)
                    | EntityRef::Datatype(_)
                        if matches!(ax, K::Declaration(_)) =>
                    {
                        Ok(())
                    }
                    EntityRef::ObjectProperty(p)
                        if !matches!(
                            p.as_str(),
                            vocab::OWL_TOP_OBJECT_PROPERTY | vocab::OWL_BOTTOM_OBJECT_PROPERTY
                        ) =>
                    {
                        add(&mut sig.roles, p, b)
                    }
                    EntityRef::NamedIndividual(n) if !index::is_anonymous(n) => {
                        add(&mut sig.names, n, b)
                    }
                    _ => Err(Stop::Limit),
                }
            })?;
        }
        Ok(sig)
    }
    fn class(&self, c: &Class) -> Result<usize> {
        match c.as_str() {
            vocab::OWL_THING => Ok(0),
            vocab::OWL_NOTHING => Ok(1),
            _ => self
                .classes
                .binary_search(&c)
                .map(|i| i + 2)
                .map_err(|_| Stop::Invalid),
        }
    }
    fn role(&self, p: &P) -> Result<usize> {
        self.roles
            .binary_search(&p.named())
            .map_err(|_| Stop::Invalid)
    }
    fn name(&self, i: &Individual) -> Result<usize> {
        let Individual::Named(n) = i else {
            return Err(Stop::Invalid);
        };
        self.names.binary_search(&n).map_err(|_| Stop::Invalid)
    }
}
#[derive(Clone, Copy)]
enum Source {
    Class(usize),
    Name(usize),
}
#[derive(Clone, Copy)]
enum Query {
    Consistent,
    Counter(Source, usize),
}

fn source(row: usize, classes: usize) -> Source {
    if row < classes {
        Source::Class(row)
    } else {
        Source::Name(row - classes)
    }
}
struct Answers {
    cols: usize,
    rows: usize,
    words: usize,
    positive: Vec<u64>,
    negative: Vec<u64>,
    isolated: Vec<u64>,
    consistent: bool,
}
impl Answers {
    fn new(s: &Signature, b: &mut Budget) -> Result<Self> {
        let cols = s.classes.len().checked_add(2).ok_or(Stop::Limit)?;
        let rows = cols.checked_add(s.names.len()).ok_or(Stop::Limit)?;
        let words = rows.div_ceil(64);
        let count = words.checked_mul(cols).ok_or(Stop::Limit)?;
        Ok(Self {
            cols,
            rows,
            words,
            positive: b.zeros(count, 0)?,
            negative: b.zeros(count, 0)?,
            isolated: b.zeros(words, 0)?,
            consistent: true,
        })
    }
    fn point(&self, row: usize) -> usize {
        if row < self.cols {
            self.rows - self.cols + row
        } else {
            row - self.cols
        }
    }
    fn cell(&self, row: usize, col: usize) -> (usize, u64) {
        let p = self.point(row);
        (col * self.words + p / 64, 1 << (p % 64))
    }
    fn proved(&self, row: usize, col: usize) -> bool {
        if row == 1 || row == col || col == 0 {
            return true;
        }
        let (i, m) = self.cell(row, col);
        let (bot, _) = self.cell(row, 1);
        (self.positive[i] | self.positive[bot]) & m != 0
    }
    fn check_model(&mut self, m: &model::Model, b: &mut Budget) -> Result<()> {
        for row in 0..self.rows {
            b.read()?;
            // An empty source extension witnesses no pair. Sparse models of large
            // signatures usually have only a handful of nonempty source classes.
            let src = source(row, self.cols);
            if !m.excludes(src, 1) {
                continue;
            }
            for col in 0..self.cols {
                b.read()?;
                if m.excludes(source(row, self.cols), col) {
                    if self.proved(row, col) {
                        return Err(Stop::Invalid);
                    }
                    let (i, mask) = self.cell(row, col);
                    self.negative[i] |= mask;
                }
            }
        }
        Ok(())
    }
    fn witness(&mut self, q: Query, s: &Signature, rows: &[&K], b: &mut Budget) -> Result<bool> {
        // A palette may need aliases, all distinct names, or an unnamed witness.
        let last = (s.names.len() + 2).clamp(4, encode::SLOTS);
        for n in (1..=last).filter(|n| *n <= 3 || n.is_power_of_two() || *n == last) {
            let mark = b.memory.mark();
            let m = encode::witness(s, rows, n, q, b)?;
            if let Some(m) = m {
                self.check_model(&m, b)?;
                drop(m);
                b.memory.settle(mark, 0, 0);
                return Ok(true);
            }
            b.memory.settle(mark, 0, 0);
        }
        Ok(false)
    }
    fn classify(s: &Signature, rows: &[&K], b: &mut Budget) -> Result<Self> {
        let mut a = Self::new(s, b)?;
        let mark = b.memory.mark();
        let isolated = isolated::try_model(rows, s, b)?;
        let ground = isolated.as_ref().map(|v| v.ground);
        let consistent = ground.is_some();
        if let Some(proved) = isolated {
            for (dst, src) in a
                .positive
                .iter_mut()
                .zip(proved.columns)
                .chain(a.isolated.iter_mut().zip(proved.valid))
                .chain(a.negative.iter_mut().zip(proved.negative))
            {
                b.read()?;
                *dst = src;
            }
        }
        b.memory.settle(mark, 0, 0);
        if !consistent && !a.witness(Query::Consistent, s, rows, b)? {
            let mark = b.memory.mark();
            if !encode::refuted(s, rows, Query::Consistent, b)? {
                return Err(Stop::Limit);
            }
            b.memory.settle(mark, 0, 0);
            a.consistent = false;
            return Ok(a);
        }
        for row in 0..a.rows {
            b.read()?;
            let point = a.point(row);
            if a.isolated[point / 64] & (1 << (point % 64)) != 0 {
                continue;
            }
            for col in 0..a.cols {
                b.read()?;
                let (i, mask) = a.cell(row, col);
                if a.proved(row, col) || a.negative[i] & mask != 0 {
                    continue;
                }
                // A named individual or a subclass witness in the checked
                // isolated model can settle another class's row as well.
                if consistent && row < a.cols {
                    let mut witnessed = false;
                    for word in 0..a.words {
                        b.read()?;
                        let valid = a.isolated[word] & !a.positive[a.words + word];
                        if valid
                            & a.positive[row * a.words + word]
                            & !a.positive[col * a.words + word]
                            != 0
                        {
                            witnessed = true;
                            break;
                        }
                    }
                    if witnessed {
                        a.negative[i] |= mask;
                        continue;
                    }
                }
                b.evidence.pending = Some((row, col));
                let q = Query::Counter(source(row, a.cols), col);
                let mark = b.memory.mark();
                let proved = encode::refuted(s, rows, q, b)?;
                b.memory.settle(mark, 0, 0);
                if proved {
                    a.positive[i] |= mask;
                } else {
                    let mut found = false;
                    if let Some(g) = ground
                        && s.names.len() >= encode::SLOTS
                        && matches!(q, Query::Counter(Source::Class(_), _))
                    {
                        for n in [1, 2, 3, 4, 6, 8] {
                            let mark = b.memory.mark();
                            if let Some(m) = encode::component(g, n, q, Some(&a), b)? {
                                a.check_model(&m, b)?;
                                found = true;
                            }
                            b.memory.settle(mark, 0, 0);
                            if found {
                                break;
                            }
                        }
                    }
                    if !found && !a.witness(q, s, rows, b)? {
                        return Err(Stop::Limit);
                    }
                }
            }
        }
        b.evidence.pending = None;
        Ok(a)
    }
    fn assemble(
        &self,
        s: &Signature,
        rows: &[&K],
        sat: &mut Saturation,
        session: &certified::Session,
        b: &mut Budget,
    ) -> Result<(bool, Taxonomy, Stats)> {
        let mut owned = Vec::new();
        let mut kept = Vec::new();
        let class = |i: usize| match i {
            0 => Class::thing(),
            1 => Class::nothing(),
            _ => s.classes[i - 2].clone(),
        };
        let bytes = |i: usize| match i {
            0 => vocab::OWL_THING.len(),
            1 => vocab::OWL_NOTHING.len(),
            _ => s.classes[i - 2].as_str().len(),
        };
        let mut emit = |bytes: usize, f: &mut dyn FnMut() -> K, b: &mut Budget| -> Result<()> {
            if !b.memory.grow(bytes) {
                return Err(Stop::Limit);
            }
            b.push(&mut owned, f())
        };
        for c in &s.classes {
            emit(
                c.as_str().len(),
                &mut || K::Declaration(Entity::Class((*c).clone())),
                b,
            )?
        }
        // The Horn normalizer ignores bare role and individual declarations.
        // Materialize tautological rows for names used in logical operands so
        // these contexts remain visible to realization and hierarchy visitors.
        let mut individuals = b.zeros(s.names.len(), false)?;
        let mut roles = b.zeros(s.roles.len(), false)?;
        for &ax in rows {
            b.read()?;
            if matches!(ax, K::Declaration(_)) || !logical(ax) || index::top_inclusion(ax) {
                continue;
            }
            visit_axiom_entities(ax, &mut |e| {
                b.read()?;
                match e {
                    EntityRef::NamedIndividual(n) => {
                        individuals[s.names.binary_search(&n).map_err(|_| Stop::Invalid)?] = true
                    }
                    EntityRef::ObjectProperty(p) => {
                        roles[s.roles.binary_search(&p).map_err(|_| Stop::Invalid)?] = true
                    }
                    _ => (),
                }
                Ok::<(), Stop>(())
            })?;
        }
        for (&n, used) in s.names.iter().zip(individuals) {
            b.read()?;
            if used {
                emit(
                    n.as_str().len() + bytes(0),
                    &mut || K::ClassAssertion(class(0).into(), Individual::Named(n.clone())),
                    b,
                )?;
            }
        }
        for (&p, used) in s.roles.iter().zip(roles) {
            b.read()?;
            if used {
                emit(
                    p.as_str().len() + bytes(0),
                    &mut || K::ObjectPropertyDomain(P::Property(p.clone()), class(0).into()),
                    b,
                )?;
            }
        }
        for &ax in rows {
            b.read()?;
            // The query surface reads the told unary role hierarchy. All named
            // types are already certified, and these synthetic rows contain
            // no role assertions on which a chain or transitivity could fire.
            if matches!(
                ax,
                K::Declaration(_)
                    | K::SymmetricObjectProperty(_)
                    | K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(_), _)
                    | K::InverseObjectProperties(..)
                    | K::EquivalentObjectProperties(_)
            ) {
                b.push(&mut kept, ax)?
            }
        }
        if self.consistent {
            for col in 1..self.cols {
                for word in 0..self.words {
                    b.read()?;
                    let mut points = self.positive[col * self.words + word];
                    if col != 1 {
                        points &= !self.positive[self.words + word];
                    }
                    while points != 0 {
                        b.read()?;
                        let p = word * 64 + points.trailing_zeros() as usize;
                        points &= points - 1;
                        let row = if p < s.names.len() {
                            p + self.cols
                        } else {
                            p - s.names.len()
                        };
                        if row == col || row == 1 {
                            continue;
                        }
                        if row < self.cols {
                            emit(
                                bytes(row) + bytes(col),
                                &mut || K::SubClassOf(class(row).into(), class(col).into()),
                                b,
                            )?;
                        } else {
                            let n = s.names[row - self.cols];
                            emit(
                                n.as_str().len() + bytes(col),
                                &mut || {
                                    K::ClassAssertion(
                                        class(col).into(),
                                        Individual::Named(n.clone()),
                                    )
                                },
                                b,
                            )?;
                        }
                    }
                }
            }
        } else {
            emit(
                bytes(0) + bytes(1),
                &mut || K::SubClassOf(class(0).into(), class(1).into()),
                b,
            )?;
        }
        for ax in &owned {
            b.push(&mut kept, ax)?
        }
        let outside = {
            let mut diagnostics = Diagnostics(std::cell::RefCell::new(&mut *b));
            dl_reduce::Reduction::outside_el(rows, &[], &mut diagnostics)
                .map_err(diagnostic_stop)?
        };
        let mark = b.memory.mark();
        let tax = self.taxonomy(s, b)?;
        b.memory.settle(mark, 0, tax.estimated_bytes());
        sat.reset_empty();
        sat.dirty = true;
        sat.excluded = vec![];
        let distinct = std::mem::take(&mut sat.distinct_axioms);
        let incremental = std::mem::take(&mut sat.incremental_intent);
        let beside = b.memory.mark();
        let allowance = b.bound - b.spent;
        sat.assembly_work = Some(AtomicUsize::new(allowance));
        let result = session.component(sat, &kept, None, beside, true, Some(tax));
        let native = allowance - sat.assembly_work.take().unwrap().into_inner();
        b.evidence.assembly = native;
        sat.distinct_axioms = distinct;
        sat.incremental_intent = incremental;
        sat.reduced = true;
        let Some((ok, tax, mut stats)) = result? else {
            return Err(Stop::Limit);
        };
        if ok != self.consistent || stats.conclusions > b.bound.saturating_sub(b.spent) {
            return Err(Stop::Limit);
        }
        stats.outside_el = outside;
        stats.tier = stats.outside_el.tier();
        stats.added = rows.len();
        stats.taxonomy_memory = tax.estimated_bytes();
        stats.memory = stats
            .memory
            .saturating_sub(beside)
            .saturating_add(stats.taxonomy_memory);
        stats.peak_memory = session.peak.get();
        Ok((ok, tax, stats))
    }
}

pub(super) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    session: &certified::Session,
    spent: &mut usize,
    evidence: &mut HybridEvidence,
) -> std::result::Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let live = sat.pre_plan_live_bytes_poll(session.held, session.limits)?;
    let admit = |n| {
        live.checked_add(n)
            .is_some_and(|total| session.accept(total))
    };
    let mut b = Budget {
        limits: session.limits,
        memory: Meter::new(Some(&admit)),
        spent: 0,
        bound: session.limits.dl_work.unwrap_or(DL_WORK_BOUND).min(524_288),
        visits: 0,
        evidence: HybridEvidence::default(),
    };
    let result = (|| {
        // Fixed recursion-depth and row-array scratch of the compiler and evaluator.
        if !b.memory.grow(256 * 1024) {
            return Err(Stop::Limit);
        }
        let sorted = canonical_rows(rows, &mut b)?;
        let rows = sorted.as_slice();
        let s = Signature::read(rows, &mut b)?;
        syntax::simple_roles(rows, &s, &mut b)?;
        let answers = Answers::classify(&s, rows, &mut b)?;
        answers.assemble(&s, rows, sat, session, &mut b)
    })();
    b.evidence.abandoned = result.is_err();
    *spent = b.spent;
    *evidence = b.evidence;
    match result {
        Ok((ok, tax, mut stats)) => {
            stats.hybrid_work = b.spent;
            stats.hybrid_certified = true;
            stats.hybrid_evidence = b.evidence;
            Ok(Some((ok, tax, stats)))
        }
        Err(Stop::Limit | Stop::Invalid | Stop::Caller(Error::Memory { .. })) => Ok(None),
        Err(Stop::Caller(e)) => Err(e),
    }
}
#[cfg(test)]
mod tests;

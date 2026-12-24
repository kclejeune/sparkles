//! Bottom locality for a marked split. Each pick extends the immutable
//! base IRI dictionary. A fresh signature drives both posting lists, even
//! when a name occurs only on the right or under a different entity kind.
use super::*;
use crate::vocab;

#[derive(Default, Clone, Copy)]
struct Head {
    first: u32,
    logical: bool,
}

#[derive(Clone, Copy)]
enum Test {
    Declaration,
    // The number of IRI occurrences on the left, including duplicates.
    Inclusion(u8),
    General,
}

struct Row<'a> {
    ax: &'a K,
    end: u32,
    test: Test,
}

pub(super) struct Index<'a, 'm> {
    rows: Vec<Row<'a>>,
    ids: FxHashMap<&'a str, u32>,
    names: Vec<&'a str>,
    heads: Vec<Head>,
    links: Vec<(u32, u32)>,
    occurrences: Vec<u32>,
    initial: [Vec<u32>; 2],
    held: Held<'m>,
}

fn entities<'a>(
    ax: &'a K,
    s: &Scratch<'_>,
    mut visit: impl FnMut(&'a str) -> Result<(), ScanStop>,
) -> Result<(), ScanStop> {
    crate::model::visit_axiom_structure(ax, &mut |e| {
        s.scan_step()?;
        visit(match e {
            EntityRef::Class(c) => c.as_str(),
            EntityRef::ObjectProperty(p) => p.as_str(),
            EntityRef::DataProperty(p) => p.as_str(),
            EntityRef::NamedIndividual(n) => n.as_str(),
            EntityRef::Datatype(d) => d,
            _ => return Ok(()),
        })
    })
}

// For ordinary names, nonempty conjunctions and existentials, the
// bottom test requires all names on the left and the top test requires
// any name on the right. Neither side contains literals. Bound this
// optional recognition walk and leave other expressions to split_local.
fn inclusion(ax: &K) -> Option<u8> {
    fn arity(c: &C, remaining: &mut u8) -> Option<u8> {
        *remaining = remaining.checked_sub(1)?;
        match c {
            C::Class(c) if !matches!(c.as_str(), vocab::OWL_THING | vocab::OWL_NOTHING) => Some(1),
            C::ObjectSomeValuesFrom(p, f)
                if !matches!(
                    p.named().as_str(),
                    vocab::OWL_TOP_OBJECT_PROPERTY | vocab::OWL_BOTTOM_OBJECT_PROPERTY
                ) =>
            {
                Some(1 + arity(f, remaining)?)
            }
            C::ObjectIntersectionOf(cs) if !cs.is_empty() => {
                let mut n = 0;
                for child in cs {
                    n += arity(child, remaining)?;
                }
                Some(n)
            }
            _ => None,
        }
    }
    let K::SubClassOf(left, right) = ax else {
        return None;
    };
    let mut remaining = 16;
    let n = arity(left, &mut remaining)?;
    arity(right, &mut remaining)?;
    Some(n)
}

fn id(n: usize) -> Result<u32, ScanStop> {
    u32::try_from(n).map_err(|_| ScanStop::Over)
}

impl<'a, 'm> Index<'a, 'm> {
    pub(super) fn build(given: &[&'a K], s: &Scratch<'m>) -> Result<Self, ScanStop> {
        Self::from_rows(given, None, false, s)
    }

    fn from_rows(
        given: &[&'a K],
        base: Option<&Index<'_, '_>>,
        star: bool,
        s: &Scratch<'m>,
    ) -> Result<Self, ScanStop> {
        let mut ix = Self {
            rows: Vec::new(),
            ids: FxHashMap::default(),
            names: Vec::new(),
            heads: Vec::new(),
            links: Vec::new(),
            occurrences: Vec::new(),
            initial: Default::default(),
            held: Held::new(s.meter),
        };
        ix.held.reserve_vec(&mut ix.rows, given.len(), s)?;
        ix.held.reserve_vec(&mut ix.links, given.len(), s)?;
        ix.held
            .reserve_vec(&mut ix.occurrences, given.len().saturating_mul(2), s)?;
        if let Some(base) = base {
            ix.held.reserve_vec(&mut ix.heads, base.heads.len(), s)?;
            for _ in &base.heads {
                s.scan_step()?;
                ix.heads.push(Head::default());
            }
        }
        for &ax in given {
            s.scan_step()?;
            let pos = id(ix.rows.len())?;
            let test = if let K::Declaration(e) = ax {
                let name = ix.intern(e.iri().as_str(), base, s)?;
                ix.post(name, pos, s)?;
                Test::Declaration
            } else if logical(ax) {
                let lhs = inclusion(ax);
                let start = ix.occurrences.len();
                entities(ax, s, |iri| {
                    let name = ix.intern(iri, base, s)?;
                    ix.heads[name as usize].logical = true;
                    if star || lhs.is_none_or(|n| ix.occurrences.len() - start < n as usize) {
                        ix.post(name, pos, s)?;
                    }
                    ix.held.push_vec(&mut ix.occurrences, name, s)?;
                    Ok(())
                })?;
                if let Some(n) = lhs {
                    Test::Inclusion(n)
                } else {
                    let mut scratch = Held::new(s.meter);
                    scratch.grow(crate::transform::literal_scratch(ax), s)?;
                    for top in [false, true] {
                        if (!top || star) && !crate::transform::split_local(ax, top, &|_| false) {
                            ix.held.push_vec(&mut ix.initial[top as usize], pos, s)?;
                        }
                    }
                    Test::General
                }
            } else {
                Test::General
            };
            ix.rows.push(Row {
                ax,
                end: id(ix.occurrences.len())?,
                test,
            });
        }
        Ok(ix)
    }

    fn intern(
        &mut self,
        iri: &'a str,
        base: Option<&Index<'_, '_>>,
        s: &Scratch<'_>,
    ) -> Result<u32, ScanStop> {
        if let Some(&n) = base
            .and_then(|b| b.ids.get(iri))
            .or_else(|| self.ids.get(iri))
        {
            return Ok(n);
        }
        let n = id(self.heads.len())?;
        *self.held.map_entry(&mut self.ids, iri, s)? = n;
        self.held.push_vec(&mut self.names, iri, s)?;
        self.held.push_vec(&mut self.heads, Head::default(), s)?;
        Ok(n)
    }

    fn post(&mut self, name: u32, pos: u32, s: &Scratch<'_>) -> Result<(), ScanStop> {
        let head = &mut self.heads[name as usize];
        if head.first == 0 || self.links[head.first as usize - 1].0 != pos {
            self.held.push_vec(&mut self.links, (pos, head.first), s)?;
            head.first = id(self.links.len())?;
        }
        Ok(())
    }

    fn signature(&self, j: usize) -> &[u32] {
        let start = if j == 0 { 0 } else { self.rows[j - 1].end };
        &self.occurrences[start as usize..self.rows[j].end as usize]
    }
}

struct Cursor<'a, 'm> {
    signature: Vec<bool>,
    queue: Vec<u32>,
    // Sources absent from both halves can still emit a mark group.
    // Also keep picked-only names if the optional pick index was refused.
    extra: FxHashMap<&'a str, u32>,
    names: Vec<&'a str>,
    taken: Vec<u64>,
    count: usize,
    logical: usize,
    held: Held<'m>,
}

fn contains(bits: &[u64], j: usize) -> bool {
    bits[j / 64] & (1 << (j % 64)) != 0
}

#[derive(Clone, Copy)]
struct Space<'b, 'a> {
    base: &'b Index<'a, 'b>,
    pick: Option<&'b Index<'a, 'b>>,
}

impl<'b, 'a> Space<'b, 'a> {
    fn id(self, iri: &str) -> Option<u32> {
        self.base
            .ids
            .get(iri)
            .or_else(|| self.pick?.ids.get(iri))
            .copied()
    }

    fn name(self, n: usize, cur: &Cursor<'a, '_>) -> &'a str {
        if let Some(&iri) = self.base.names.get(n) {
            return iri;
        }
        let n = n - self.base.names.len();
        let picked = self.pick.map_or(&[][..], |p| p.names.as_slice());
        picked
            .get(n)
            .copied()
            .unwrap_or_else(|| cur.names[n - picked.len()])
    }
}

impl<'a, 'm> Cursor<'a, 'm> {
    fn new(space: Space<'_, 'a>, rows: usize, s: &Scratch<'m>) -> Result<Self, ScanStop> {
        let mut cur = Self {
            signature: Vec::new(),
            queue: Vec::new(),
            extra: FxHashMap::default(),
            names: Vec::new(),
            taken: Vec::new(),
            count: 0,
            logical: 0,
            held: Held::new(s.meter),
        };
        let n = space.pick.unwrap_or(space.base).heads.len();
        cur.held.reserve_vec(&mut cur.signature, n, s)?;
        for _ in 0..n {
            s.scan_step()?;
            cur.signature.push(false);
        }
        cur.held.reserve_vec(&mut cur.taken, rows.div_ceil(64), s)?;
        for _ in 0..rows.div_ceil(64) {
            s.scan_step()?;
            cur.taken.push(0);
        }
        Ok(cur)
    }

    fn seed(&mut self, n: u32, s: &Scratch<'_>) -> Result<(), ScanStop> {
        s.scan_step()?;
        if !std::mem::replace(&mut self.signature[n as usize], true) {
            self.held.push_vec(&mut self.queue, n, s)?;
        }
        Ok(())
    }

    fn seed_name(
        &mut self,
        space: Space<'_, 'a>,
        iri: &'a str,
        s: &Scratch<'_>,
    ) -> Result<(), ScanStop> {
        let n = if let Some(n) = space.id(iri).or_else(|| self.extra.get(iri).copied()) {
            n
        } else {
            let n = id(self.signature.len())?;
            *self.held.map_entry(&mut self.extra, iri, s)? = n;
            self.held.push_vec(&mut self.names, iri, s)?;
            self.held.push_vec(&mut self.signature, false, s)?;
            n
        };
        self.seed(n, s)
    }

    fn has(&self, space: Space<'_, '_>, iri: &str) -> bool {
        space
            .id(iri)
            .or_else(|| self.extra.get(iri).copied())
            .is_some_and(|n| self.signature[n as usize])
    }

    fn take(&mut self, j: usize, sig: &[u32], s: &Scratch<'_>) -> Result<(), ScanStop> {
        self.taken[j / 64] |= 1 << (j % 64);
        self.count += 1;
        for &n in sig {
            self.seed(n, s)?;
        }
        Ok(())
    }

    fn nonlocal(
        &self,
        space: Space<'_, '_>,
        ax: &K,
        top: bool,
        s: &Scratch<'_>,
    ) -> Result<bool, ScanStop> {
        // Poll even inside wide or deeply nested expressions.
        entities(ax, s, |_| Ok(()))?;
        let mut scratch = Held::new(s.meter);
        scratch.grow(crate::transform::literal_scratch(ax), s)?;
        Ok(!crate::transform::split_local(ax, top, &|iri| {
            self.has(space, iri)
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn extend(
        &mut self,
        name: u32,
        space: Space<'_, '_>,
        ix: &Index<'_, '_>,
        offset: usize,
        top: bool,
        active: Option<&[u64]>,
        s: &Scratch<'_>,
    ) -> Result<(), ScanStop> {
        let Some(head) = ix.heads.get(name as usize) else {
            return Ok(());
        };
        let mut link = head.first;
        while link != 0 {
            s.scan_step()?;
            let (j, next) = ix.links[link as usize - 1];
            link = next;
            let j = j as usize;
            if contains(&self.taken, offset + j) {
                continue;
            }
            let row = &ix.rows[j];
            let sig = ix.signature(j);
            if !matches!(row.test, Test::Declaration) {
                if active.is_some_and(|a| !contains(a, j)) {
                    continue;
                }
                let take = match row.test {
                    Test::Inclusion(n) if top => sig[n as usize..]
                        .iter()
                        .any(|&id| self.signature[id as usize]),
                    Test::Inclusion(n) => sig[..n as usize]
                        .iter()
                        .all(|&id| self.signature[id as usize]),
                    Test::General => self.nonlocal(space, row.ax, top, s)?,
                    Test::Declaration => unreachable!(),
                };
                if !take {
                    continue;
                }
                self.logical += 1;
            }
            self.take(offset + j, sig, s)?;
        }
        Ok(())
    }

    fn conservative(
        &self,
        space: Space<'_, '_>,
        ax: &K,
        s: &Scratch<'_>,
    ) -> Result<bool, ScanStop> {
        let missing = |c: &C| {
            matches!(c, C::Class(a) if a.as_str() != vocab::OWL_THING
                && space.base.ids.get(a.as_str()).is_some_and(|&n| space.base.heads[n as usize].logical && !self.signature[n as usize]))
        };
        if let K::SubClassOf(lhs, _) = ax {
            if let C::ObjectIntersectionOf(cs) = lhs {
                for c in cs {
                    s.scan_step()?;
                    if missing(c) {
                        return self.nonlocal(space, ax, false, s);
                    }
                }
            } else if missing(lhs) {
                return self.nonlocal(space, ax, false, s);
            }
        }
        Ok(true)
    }
}

pub(super) fn extract<'a, 'm>(
    base: &Index<'a, '_>,
    picked: &[&'a K],
    seeds: &[&str],
    mut groups: Option<&mut split::Groups<'_, '_>>,
    generated: &'a mut MeteredAxioms<'m>,
    s: &Scratch<'m>,
) -> Result<HeldVec<'m, &'a K>, ScanStop> {
    let pick = match Index::from_rows(picked, Some(base), false, s) {
        Ok(ix) => Some(ix),
        Err(ScanStop::Caller(Error::Memory { .. })) => None,
        Err(e) => return Err(e),
    };
    let offset = base.rows.len();
    let space = Space {
        base,
        pick: pick.as_ref(),
    };
    let mut cur = Cursor::new(
        space,
        offset.checked_add(picked.len()).ok_or(ScanStop::Over)?,
        s,
    )?;
    for &iri in seeds {
        cur.seed_name(space, iri, s)?;
    }
    for &j in &base.initial[0] {
        s.scan_step()?;
        cur.take(j as usize, base.signature(j as usize), s)?;
    }
    if let Some(ix) = &pick {
        for &j in &ix.initial[0] {
            s.scan_step()?;
            cur.take(offset + j as usize, ix.signature(j as usize), s)?;
        }
    }
    let mut emitted = FxHashSet::default();
    loop {
        while let Some(n) = cur.queue.pop() {
            s.scan_step()?;
            cur.extend(n, space, base, 0, false, None, s)?;
            if let Some(ix) = &pick {
                cur.extend(n, space, ix, offset, false, None, s)?;
            }
            // Emit a complete group, even clauses that are still local.
            // New marks can wake either half. An absent generated name
            // can only refer back to the same, already emitted node.
            if let Some(g) = groups.as_deref_mut()
                && let Some(x) = g.node(space.name(n as usize, &cur))
                && cur.held.insert_set(&mut emitted, x, s)?
            {
                let start = generated.len();
                let before = s.meter.mark() - vec_bytes(&generated.axioms);
                let result = g.emit(x, &mut generated.axioms, s);
                generated.heap += s.meter.mark() - vec_bytes(&generated.axioms) - before;
                if !result? {
                    return Err(ScanStop::Over);
                }
                for ax in &generated.axioms[start..] {
                    s.scan_step()?;
                    entities(ax, s, |name| {
                        if let Some(id) = space.id(name) {
                            cur.seed(id, s)?;
                        }
                        Ok(())
                    })?;
                }
            }
        }
        if pick.is_some() {
            break;
        }
        // Without picked postings only fixed names can cause this
        // conservative check to reject a row. Keep the exact predicate
        // even on missing antecedents because literals may be ill typed.
        for (j, &ax) in picked.iter().enumerate() {
            s.scan_step()?;
            if !contains(&cur.taken, offset + j) && cur.conservative(space, ax, s)? {
                cur.take(offset + j, &[], s)?;
                if !matches!(ax, K::Declaration(_)) {
                    entities(ax, s, |iri| cur.seed_name(space, iri, s))?;
                }
            }
        }
        if cur.queue.is_empty() {
            break;
        }
    }
    gather(cur, base, picked, generated.as_slice(), s)
}

fn gather<'a, 'm>(
    mut cur: Cursor<'_, 'm>,
    base: &Index<'a, '_>,
    picked: &[&'a K],
    generated: &'a [K],
    s: &Scratch<'m>,
) -> Result<HeldVec<'m, &'a K>, ScanStop> {
    let mut rows = Vec::new();
    cur.held
        .reserve_vec(&mut rows, cur.count.saturating_add(generated.len()), s)?;
    for (word, mut bits) in cur.taken.into_iter().enumerate() {
        s.scan_step()?;
        while bits != 0 {
            s.scan_step()?;
            let j = word * 64 + bits.trailing_zeros() as usize;
            rows.push(if j < base.rows.len() {
                base.rows[j].ax
            } else {
                picked[j - base.rows.len()]
            });
            bits &= bits - 1;
        }
    }
    for ax in generated {
        s.scan_step()?;
        rows.push(ax);
    }
    cur.held.bytes -= vec_bytes(&rows);
    Ok(HeldVec::new(s.meter, rows))
}

// The bottom module and the target seeds are specific to this pick.
// Rebuild both posting directions over that module and start each pass
// with just the requested signature. Declarations follow the final
// signature but never affect the choice of direction or convergence.
pub(super) fn star<'a, 'm>(
    rows: &[&'a K],
    seeds: &[&str],
    s: &Scratch<'m>,
) -> Result<HeldVec<'m, &'a K>, ScanStop> {
    let ix = Index::from_rows(rows, None, true, s)?;
    let space = Space {
        base: &ix,
        pick: None,
    };
    let pass = |top: bool, seed: bool, active: Option<&[u64]>| {
        let mut cur = Cursor::new(space, rows.len(), s)?;
        if seed {
            for &iri in seeds {
                s.scan_step()?;
                if let Some(n) = space.id(iri) {
                    cur.seed(n, s)?;
                }
            }
        }
        for &j in &ix.initial[top as usize] {
            s.scan_step()?;
            if active.is_none_or(|a| contains(a, j as usize)) {
                cur.take(j as usize, ix.signature(j as usize), s)?;
                cur.logical += 1;
            }
        }
        while let Some(n) = cur.queue.pop() {
            s.scan_step()?;
            cur.extend(n, space, &ix, 0, top, active, s)?;
        }
        Ok::<_, ScanStop>(cur)
    };
    let bottom_size = pass(false, false, None)?.logical;
    let mut top = bottom_size > pass(true, false, None)?.logical;
    let mut cur = pass(top, true, None)?;
    for _ in 1..16 {
        top = !top;
        let next = pass(top, true, Some(&cur.taken))?;
        let fixed = next.logical == cur.logical;
        cur = next;
        if fixed {
            break;
        }
    }
    gather(cur, &ix, &[], &[], s)
}

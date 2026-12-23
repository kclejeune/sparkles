//! Bottom locality for a marked split. Keep the two sets of postings separate so
//! the fixed half never borrows a pick. A single queue of borrowed IRIs drives
//! both halves, including names that occur only on the right or in declarations.
use super::*;

#[derive(Default)]
struct Head {
    first: usize,
    logical: bool,
}

pub(super) struct Index<'a, 'm> {
    rows: Vec<&'a K>,
    heads: FxHashMap<&'a str, Head>,
    links: Vec<(usize, usize)>,
    initial: Vec<usize>,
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

impl<'a, 'm> Index<'a, 'm> {
    pub(super) fn build(given: &[&'a K], s: &Scratch<'m>) -> Result<Self, ScanStop> {
        let mut ix = Self {
            rows: Vec::new(),
            heads: FxHashMap::default(),
            links: Vec::new(),
            initial: Vec::new(),
            held: Held::new(s.meter),
        };
        ix.held.reserve_vec(&mut ix.rows, given.len(), s)?;
        ix.held.reserve_vec(&mut ix.links, given.len(), s)?;
        for &ax in given {
            s.scan_step()?;
            let pos = ix.rows.len();
            ix.rows.push(ax);
            if let K::Declaration(e) = ax {
                ix.post(e.iri().as_str(), pos, false, s)?;
                continue;
            }
            if !logical(ax) {
                continue;
            }
            // An ordinary named inclusion, or one making a named
            // existential witness, depends on the left name alone.
            if let K::SubClassOf(C::Class(a), rhs) = ax
                && a.as_str() != crate::vocab::OWL_THING
                && (matches!(rhs, C::Class(_))
                    || matches!(rhs, C::ObjectSomeValuesFrom(_, f) if matches!(**f, C::Class(_))))
            {
                ix.post(a.as_str(), pos, true, s)?;
                entities(ax, s, |iri| {
                    if iri != a.as_str() {
                        ix.held.map_entry(&mut ix.heads, iri, s)?.logical = true;
                    }
                    Ok(())
                })?;
            } else {
                entities(ax, s, |iri| ix.post(iri, pos, true, s))?;
                let mut scratch = Held::new(s.meter);
                scratch.grow(crate::transform::literal_scratch(ax), s)?;
                if !crate::transform::split_local(ax, &|_| false) {
                    ix.held.push_vec(&mut ix.initial, pos, s)?;
                }
            }
        }
        Ok(ix)
    }

    fn post(
        &mut self,
        iri: &'a str,
        pos: usize,
        logical: bool,
        s: &Scratch<'_>,
    ) -> Result<(), ScanStop> {
        let head = self.held.map_entry(&mut self.heads, iri, s)?;
        head.logical |= logical;
        if head.first == 0 || self.links[head.first - 1].0 != pos {
            self.held.push_vec(&mut self.links, (pos, head.first), s)?;
            head.first = self.links.len();
        }
        Ok(())
    }
}

struct Cursor<'a, 'm> {
    signature: FxHashSet<&'a str>,
    queue: Vec<&'a str>,
    taken: Vec<u64>,
    count: usize,
    held: Held<'m>,
}

impl<'a, 'm> Cursor<'a, 'm> {
    fn seed(&mut self, iri: &'a str, s: &Scratch<'_>) -> Result<(), ScanStop> {
        s.scan_step()?;
        if self.held.insert_set(&mut self.signature, iri, s)? {
            self.held.push_vec(&mut self.queue, iri, s)?;
        }
        Ok(())
    }

    fn contains(&self, id: usize) -> bool {
        self.taken[id / 64] & (1 << (id % 64)) != 0
    }

    fn take(&mut self, id: usize, ax: &'a K, s: &Scratch<'_>) -> Result<(), ScanStop> {
        self.taken[id / 64] |= 1 << (id % 64);
        self.count += 1;
        if !matches!(ax, K::Declaration(_)) {
            entities(ax, s, |iri| self.seed(iri, s))?;
        }
        Ok(())
    }

    fn extend(
        &mut self,
        iri: &str,
        ix: &Index<'a, '_>,
        offset: usize,
        s: &Scratch<'_>,
    ) -> Result<(), ScanStop> {
        let Some(head) = ix.heads.get(iri) else {
            return Ok(());
        };
        let mut link = head.first;
        while link != 0 {
            s.scan_step()?;
            let (j, next) = ix.links[link - 1];
            link = next;
            let ax = ix.rows[j];
            if self.contains(offset + j) {
                continue;
            }
            if !matches!(ax, K::Declaration(_)) && !self.nonlocal(ax, s)? {
                continue;
            }
            self.take(offset + j, ax, s)?;
        }
        Ok(())
    }

    fn nonlocal(&self, ax: &K, s: &Scratch<'_>) -> Result<bool, ScanStop> {
        // Charge the repeated predicate walk, including wide intersections.
        entities(ax, s, |_| Ok(()))?;
        let mut scratch = Held::new(s.meter);
        scratch.grow(crate::transform::literal_scratch(ax), s)?;
        Ok(!crate::transform::split_local(ax, &|name| {
            self.signature.contains(name)
        }))
    }

    // Without picked postings, preserve names absent from the fixed logical rows.
    // Even a missing fixed antecedent cannot justify dropping a row with an
    // ill-typed literal. Confirm locality before excluding any such candidate.
    fn conservative(
        &self,
        base: &Index<'_, '_>,
        ax: &K,
        s: &Scratch<'_>,
    ) -> Result<bool, ScanStop> {
        let missing = |c: &C| {
            matches!(c, C::Class(a) if a.as_str() != crate::vocab::OWL_THING
            && base.heads.get(a.as_str()).is_some_and(|h| h.logical)
            && !self.signature.contains(a.as_str()))
        };
        if let K::SubClassOf(lhs, _) = ax {
            if let C::ObjectIntersectionOf(cs) = lhs {
                for c in cs {
                    s.scan_step()?;
                    if missing(c) {
                        return self.nonlocal(ax, s);
                    }
                }
            } else if missing(lhs) {
                return self.nonlocal(ax, s);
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
    let pick = match Index::build(picked, s) {
        Ok(ix) => Some(ix),
        Err(ScanStop::Caller(Error::Memory { .. })) => None,
        Err(e) => return Err(e),
    };
    // Without picked postings only fixed names can cause the conservative
    // check to reject a row. It accepts every picked-only trigger already.
    let offset = base.rows.len();
    let mut cur = Cursor {
        signature: FxHashSet::default(),
        queue: Vec::new(),
        taken: Vec::new(),
        count: 0,
        held: Held::new(s.meter),
    };
    let n = offset.checked_add(picked.len()).ok_or(ScanStop::Over)?;
    cur.held.reserve_vec(&mut cur.taken, n.div_ceil(64), s)?;
    for _ in 0..n.div_ceil(64) {
        s.scan_step()?;
        cur.taken.push(0);
    }
    for &iri in seeds {
        cur.seed(iri, s)?;
    }
    for &j in &base.initial {
        s.scan_step()?;
        cur.take(j, base.rows[j], s)?;
    }
    if let Some(ix) = &pick {
        for &j in &ix.initial {
            s.scan_step()?;
            cur.take(offset + j, picked[j], s)?;
        }
    }
    let mut emitted = FxHashSet::default();
    loop {
        while let Some(iri) = cur.queue.pop() {
            s.scan_step()?;
            cur.extend(iri, base, 0, s)?;
            if let Some(ix) = &pick {
                cur.extend(iri, ix, offset, s)?;
            }
            // Every group clause needs a class of this node, its probe or
            // its filler probe on the left. Include the whole group once,
            // even the clauses that are still local. A new mark can wake
            // either index. Names absent from both can only refer back to
            // this same node, whose whole group is already present.
            if let Some(g) = groups.as_deref_mut()
                && let Some(x) = g.node(iri)
                && cur.held.insert_set(&mut emitted, x, s)?
            {
                let start = generated.len();
                // probe_below transfers the retained clones and the vector
                // growth to this round. Also account for a partial group.
                let before = s.meter.mark() - vec_bytes(&generated.axioms);
                let result = g.emit(x, &mut generated.axioms, s);
                generated.heap += s.meter.mark() - vec_bytes(&generated.axioms) - before;
                if !result? {
                    return Err(ScanStop::Over);
                }
                for ax in &generated.axioms[start..] {
                    s.scan_step()?;
                    entities(ax, s, |name| {
                        if let Some((&key, _)) = base
                            .heads
                            .get_key_value(name)
                            .or_else(|| pick.as_ref()?.heads.get_key_value(name))
                        {
                            cur.seed(key, s)?;
                        }
                        Ok(())
                    })?;
                }
            }
        }
        if pick.is_some() {
            break;
        }
        for (j, &ax) in picked.iter().enumerate() {
            s.scan_step()?;
            if !cur.contains(offset + j) && cur.conservative(base, ax, s)? {
                cur.take(offset + j, ax, s)?;
            }
        }
        if cur.queue.is_empty() {
            break;
        }
    }
    let mut rows = Vec::new();
    cur.held
        .reserve_vec(&mut rows, cur.count.saturating_add(generated.len()), s)?;
    for (word, mut bits) in cur.taken.into_iter().enumerate() {
        s.scan_step()?;
        while bits != 0 {
            s.scan_step()?;
            let j = word * 64 + bits.trailing_zeros() as usize;
            rows.push(if j < offset {
                base.rows[j]
            } else {
                picked[j - offset]
            });
            bits &= bits - 1;
        }
    }
    for ax in generated.as_slice() {
        s.scan_step()?;
        rows.push(ax);
    }
    cur.held.bytes -= vec_bytes(&rows);
    Ok(HeldVec::new(s.meter, rows))
}

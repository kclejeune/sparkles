//! Project terminal R4 outputs out of a disposable upper bound. Only
//! the route from a filler to a private marker is suspended. All other
//! producers and the marker's ordinary definition stay in the index.
//! No rule can consume the resulting named class. Consequently the
//! projection cannot change links, clashes, or the set of witnesses.
use super::super::{
    horn::HornIx,
    index::Role,
    saturate::{self, Contexts, Dynamic, Totals},
};
use super::*;

pub(in crate::classify) struct TargetObserver {
    ends: Vec<u32>,
}

fn passive(ix: &Index, r: Role, f: Ex, e: Ex) -> bool {
    let h = ix.horn.as_ref().unwrap();
    let quiet = |id| {
        let x = ix.head(id);
        ix.exist_of(x).is_empty()
            && ix.disjoint_of(x).is_empty()
            && ix.conj_of(x).is_empty()
            && h.blocks.all_of(id).is_empty()
            && !h.is(id, HornIx::FILLER)
    };
    let x = ix.head(e);
    if x.pos
        || !matches!(x.node, Node::Fresh(_))
        || !quiet(e)
        || !matches!(h.body_exist(e),Some((s,d,_)) if s==r && d==f)
    {
        return false;
    }
    let [t] = ix.told_of(x) else {
        return false;
    };
    matches!(ix.head(*t).node, Node::Class(_)) && quiet(*t) && ix.told_of(ix.head(*t)).is_empty()
}

impl TargetObserver {
    pub(in crate::classify) fn bytes(&self) -> usize {
        self.ends.capacity() * 4
    }

    pub(in crate::classify) fn detach(
        ix: &mut Index,
        base: usize,
        cap: Option<usize>,
        min: usize,
    ) -> Option<Self> {
        if !saturate::plain(ix) || !diff_horn::supported(ix) {
            return None;
        }
        let n = ix.head_len();
        let mut found = 0;
        for f in 0..n as Ex {
            if ix.shared_exist(f).is_none() {
                found += ix
                    .exist_of(ix.head(f))
                    .iter()
                    .filter(|&&(r, e)| passive(ix, r, f, e))
                    .count();
                if found >= min {
                    break;
                }
            }
        }
        if found < min || cap.is_some_and(|m| base.saturating_add(n * 4) > m) {
            return None;
        }
        let mut ends = vec![0; n];
        for i in 0..ends.len() {
            let f = i as Ex;
            if !ix.exist_of(ix.head(f)).is_empty() && ix.shared_exist(f).is_none() {
                ends[i] = ix.detach_outputs(f, |ix, r, e| {
                    passive(ix, r, f, e)
                        && ends[e as usize] == 0
                        && ends[ix.told_of(ix.head(e))[0] as usize] == 0
                });
            }
        }

        Some(Self { ends })
    }

    pub(in crate::classify) fn finish(
        self,
        ix: &Index,
        ctx: &Contexts,
        d: &Dynamic,
        t: &mut Totals,
        cap: Option<usize>,
    ) -> Result<(), Error> {
        // Every loop also produces Back(me,r). All composed edges read
        // the same Back buckets as immediate and batched R4. Bottom
        // already closes its sources. Only static class rows and Thing
        // can be read by the fold, including its guarded source roots.
        let mut row = Vec::<Ex>::new();
        for i in 0..ctx.len() + d.len() {
            let me = i as Ex;
            let c = if i < ctx.len() {
                ctx[i].get().map(Box::as_ref)
            } else {
                d.get_ctx(me)
            };
            let Some(c) = c else { continue };
            let mut st = c.st.lock();
            if st.bottom || st.back.is_empty() {
                continue;
            }
            let visible = |a: Ex| a == TOP || matches!(ix.head(a).node, Node::Class(_));
            for j in 0..st.back.len() {
                let (q, sources) = &st.back[j];
                if !sources.list.iter().copied().any(visible) {
                    continue;
                }
                row.clear();
                for &f in &st.subs {
                    let end = self.ends.get(f as usize).copied().unwrap_or(0);
                    if end == 0 {
                        continue;
                    }
                    for &(r, e) in ix.outputs(f, end) {
                        if ix.roles.sub(*q, r) {
                            if row.len() == row.capacity() {
                                let growth =
                                    retained_norm::vec_growth(row.len(), row.capacity(), 1, 4);
                                admit(t, cap, growth)?;
                                let old = row.capacity();
                                row.reserve(1);
                                t.memory += (row.capacity() - old) * 4;
                            }
                            row.push(ix.told_of(ix.head(e))[0]);
                        }
                    }
                }
                if row.is_empty() {
                    continue;
                }
                for &a in &sources.list {
                    if a == me || !visible(a) {
                        continue;
                    }
                    let Some(src) = ctx[a as usize].get() else {
                        return Err(Error::Memory {
                            used: t.memory,
                            limit: cap.unwrap_or(usize::MAX),
                        });
                    };
                    deliver(&mut src.st.lock(), &row, t, cap)?;
                }
                if sources.list.contains(&me) && visible(me) {
                    deliver(&mut st, &row, t, cap)?;
                }
            }
        }
        t.memory -= self.bytes() + row.capacity() * 4;
        Ok(())
    }
}

fn admit(t: &mut Totals, cap: Option<usize>, extra: usize) -> Result<(), Error> {
    let used = t.memory.saturating_add(extra);
    if let Some(limit) = cap
        && used > limit
    {
        return Err(Error::Memory { limit, used });
    }
    t.peak = t.peak.max(used);
    t.admitted_peak = t.admitted_peak.max(used);
    Ok(())
}

fn deliver(
    st: &mut saturate::State,
    row: &[Ex],
    t: &mut Totals,
    cap: Option<usize>,
) -> Result<(), Error> {
    if st.bottom {
        return Ok(());
    }
    for &target in row {
        if st.subs.contains(&target) {
            continue;
        }
        let (net, overlap) = st.subs.projected_growth_bytes(1);
        admit(t, cap, net.saturating_add(overlap))?;
        let before = st.subs.bytes();
        st.subs.insert(target);
        t.memory = t.memory - before + st.subs.bytes();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{class, ontology};
    use super::*;

    #[test]
    fn terminal_join_reads_back_links_and_preserves_semantic_readers() {
        let axioms = ontology(
            "SubObjectPropertyOf(:q :p)
            SubClassOf(:A ObjectSomeValuesFrom(:q :F))
            SubClassOf(:A ObjectAllValuesFrom(:q :G))
            SubClassOf(ObjectSomeValuesFrom(:p :F) :Target)
            SubClassOf(ObjectSomeValuesFrom(:p :G) :Read)
            SubClassOf(:Read :Other)
            SubClassOf(:Loop ObjectHasSelf(:p)) SubClassOf(:Loop :F)",
        );
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let session = Session {
            limits: &limits,
            held: 0,
            admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let mut sat = Saturation::new();
        session
            .exact(&mut sat, &rows, None, 0, true)
            .unwrap()
            .unwrap();
        let ex = |name| sat.met_class_ex(class(name).as_str()).unwrap();
        let (a, b, f, g, target) = (ex("A"), ex("Loop"), ex("F"), ex("G"), ex("Target"));
        assert!(sat.raw_has_subsumer(a, target) && sat.raw_has_subsumer(b, target));
        let ix = sat.index.as_mut().unwrap();
        assert!(TargetObserver::detach(ix, 0, Some(1), 1).is_none());
        let obs = TargetObserver::detach(ix, 0, None, 1).unwrap();
        assert_ne!(obs.ends[f as usize], 0);
        assert_eq!(obs.ends[g as usize], 0);
        for source in [a, b] {
            let mut state = sat.ctx[source as usize].get().unwrap().st.lock();
            let kept = state
                .subs
                .iter()
                .copied()
                .filter(|&x| x != target)
                .collect();
            state.subs = saturate::Subs::Compact(saturate::Compact::List(kept));
        }
        let mut totals = Totals {
            memory: 1 << 20,
            ..Totals::default()
        };
        obs.finish(
            ix,
            &sat.ctx,
            sat.dynamic.as_ref().unwrap(),
            &mut totals,
            None,
        )
        .unwrap();
        assert!(sat.raw_has_subsumer(a, target) && sat.raw_has_subsumer(b, target));
    }
}

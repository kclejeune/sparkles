//! Membership of many quads in one snapshot, looked up in the order of the index.
//!
//! A single lookup asks the block cache for the four columns of the block its quad falls
//! in, which is a large part of its cost once the terms are resolved. A batch sorts its
//! quads into the order of the SPO index and reads the base index and the delta forward,
//! so each block and each leaf of the delta is fetched once for all the quads in it.

use super::*;
use crate::budgeted::{Control, FnControl, Unlimited};
use crate::index::{KeyProbe, PROBE_CHECK_STRIDE};

/// The fewest quads with known terms that are sorted. A shorter batch is looked up quad by
/// quad, since the sort and its buffer cost more than the few block fetches they could
/// save. The value is an estimate from the cost of a block fetch and has not been timed.
const SORT_FROM: usize = 16;

impl Snapshot {
    /// Whether the snapshot has each quad, in the order given, as
    /// [`contains`](Self::contains) answers it. `None` stands for a quad with a term the
    /// snapshot does not know, which is in no snapshot. A long batch reads each index
    /// block once, and takes 40 bytes for each quad besides the answers while it runs.
    pub fn contains_all(&self, quads: &[Option<[Id; 4]>]) -> Result<Vec<bool>> {
        self.contains_all_with(quads, &Unlimited, 0)
    }

    /// [`contains_all`](Self::contains_all), calling `check` before each block is read and
    /// at least once for every 1024 quads given, known or not. An error of `check` ends
    /// the call and is returned. The sort of the batch is not interrupted.
    pub fn contains_all_checked(
        &self,
        quads: &[Option<[Id; 4]>],
        check: &impl Fn() -> Result<()>,
    ) -> Result<Vec<bool>> {
        self.contains_all_with(quads, &FnControl(check), 0)
    }

    /// [`contains_all`](Self::contains_all) under `limit`, for a caller that holds `held`
    /// bytes. An accounting carrier admits the answers, the sorted batch and each decoded
    /// segment before they are allocated.
    pub(crate) fn contains_all_with<C: Control>(
        &self,
        quads: &[Option<[Id; 4]>],
        limit: &C,
        held: u64,
    ) -> Result<Vec<bool>> {
        let held = held.saturating_add(quads.len() as u64);
        limit.check(held)?;
        let mut found = vec![false; quads.len()];
        // Each pass checks at the stride of the input, so a long run of unknown quads is
        // stopped as one of known quads is.
        let mut known = 0;
        for run in quads.chunks(PROBE_CHECK_STRIDE) {
            limit.check(held)?;
            known += run.iter().flatten().count();
        }
        let spo = Perm::Spo.index();
        let (ins, del) = (&self.delta.ins[spo], &self.delta.del[spo]);
        let base = self.perm(Perm::Spo);
        let layer = self.derived_layer();
        // the answer of the derived layer when the quad's graph is the layer's
        let derived = |quad: &[Id; 4], key: Key, held: u64| match layer {
            Some(layer) if layer.graph() == quad[3] => layer
                .range_count(Perm::Spo, key, key, &|| limit.check(held))
                .map(|n| Some(n != 0)),
            _ => Ok(None),
        };

        if known < SORT_FROM {
            for (i, quad) in quads.iter().enumerate() {
                if i.is_multiple_of(PROBE_CHECK_STRIDE) {
                    limit.check(held)?;
                }
                let Some(quad) = quad else {
                    continue;
                };
                let key = Perm::Spo.to_key(quad);
                found[i] = match derived(quad, key, held)? {
                    Some(there) => there,
                    None if ins.contains(&key) => true,
                    None if del.contains(&key) => false,
                    None => base.contains_with(&self.cache, &key, limit, held)?,
                };
            }
            return Ok(found);
        }

        let held = held.saturating_add((known * size_of::<KeyProbe>()) as u64);
        limit.check(held)?;
        let mut probes: Vec<KeyProbe> = Vec::with_capacity(known);
        for (i, quad) in quads.iter().enumerate() {
            if i.is_multiple_of(PROBE_CHECK_STRIDE) {
                limit.check(held)?;
            }
            let Some(quad) = quad else {
                continue;
            };
            let key = Perm::Spo.to_key(quad);
            match derived(quad, key, held)? {
                Some(there) => found[i] = there,
                None => probes.push((key, i)),
            }
        }
        probes.sort_unstable();
        limit.check(held)?;

        // The delta decides the quads it inserts or deletes, and the base the others.
        if !ins.is_empty() || !del.is_empty() {
            let (mut ins, mut del) = (ins.ascending(), del.ascending());
            let mut kept = 0;
            for n in 0..probes.len() {
                if n.is_multiple_of(PROBE_CHECK_STRIDE) {
                    limit.check(held)?;
                }
                let (key, i) = probes[n];
                if ins.contains(&key) {
                    found[i] = true;
                } else if !del.contains(&key) {
                    probes[kept] = (key, i);
                    kept += 1;
                }
            }
            probes.truncate(kept);
        }
        base.contains_sorted(&self.cache, &probes, &mut found, limit, held)?;
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{HistoryOptions, ReadLimit};
    use std::cell::Cell;

    type Batch = Vec<Option<[Id; 4]>>;

    fn one_by_one(snap: &Snapshot, batch: &[Option<[Id; 4]>]) -> Vec<bool> {
        batch
            .iter()
            .map(|quad| quad.is_some_and(|quad| snap.contains(&quad).unwrap()))
            .collect()
    }

    /// Every combination of the terms below, some of which the snapshot does not know, in
    /// an order that is not the index's, with each tenth quad repeated.
    fn candidates(snap: &Snapshot) -> Batch {
        let id = |iri: String| snap.lookup_iri(&iri);
        let mut batch = Vec::new();
        for s in 0..42 {
            let s = id(format!("urn:s{s}"));
            for p in ["urn:p0", "urn:p1", "urn:s1", "urn:unknown"] {
                let p = id(p.into());
                for g in [None, Some("urn:g"), Some("urn:h"), Some("urn:unknown")] {
                    let g = match g {
                        None => Some(Id::DEFAULT_GRAPH),
                        Some(g) => id(g.into()),
                    };
                    let quad = |o| Some([s?, p?, Id::from_i64(o)?, g?]);
                    batch.extend((0..22).map(quad));
                }
            }
        }
        let repeats: Batch = batch.iter().copied().step_by(10).collect();
        batch.extend(repeats);
        let mut random = 0x123456789abcdefu64;
        for i in (1..batch.len()).rev() {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            batch.swap(i, (random % (i as u64 + 1)) as usize);
        }
        batch
    }

    /// Insert and delete the quads of `s`, `p`, `o` and `g` that `change` picks.
    fn write(store: &Store, change: impl Fn(u64, u64, i64, &str) -> Option<bool>) {
        let mut tx = store.write();
        for s in 0..40 {
            let si = tx
                .intern_key(&crate::id::iri_key(&format!("urn:s{s}")))
                .unwrap();
            for p in 0..2 {
                let pi = tx
                    .intern_key(&crate::id::iri_key(&format!("urn:p{p}")))
                    .unwrap();
                for g in ["", "urn:g", "urn:h"] {
                    for o in 0..20 {
                        let Some(insert) = change(s, p, o, g) else {
                            continue;
                        };
                        let gi = match g {
                            "" => Id::DEFAULT_GRAPH,
                            g => tx.intern_key(&crate::id::iri_key(g)).unwrap(),
                        };
                        let quad = [si, pi, Id::from_i64(o).unwrap(), gi];
                        let changed = if insert {
                            tx.insert(quad)
                        } else {
                            tx.delete(quad)
                        };
                        assert!(changed.unwrap());
                    }
                }
            }
        }
        tx.commit().unwrap();
    }

    /// A store on disk with quads in the default graph and `urn:g`, even objects only.
    fn compacted() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        write(&store, |_, _, o, g| {
            (g != "urn:h" && o % 2 == 0).then_some(true)
        });
        store.compact().unwrap();
        (dir, store)
    }

    /// Batches of every length around the threshold, and long ones, agree with single
    /// lookups, whichever loop answers them.
    fn check(snap: &Snapshot) {
        let all = candidates(snap);
        let expected = one_by_one(snap, &all);
        assert!(expected.contains(&true) && expected.contains(&false));
        assert!(all.contains(&None));
        assert_eq!(snap.contains_all(&all).unwrap(), expected);
        let mut sorted = all.clone();
        sorted.sort_unstable();
        assert_eq!(
            snap.contains_all(&sorted).unwrap(),
            one_by_one(snap, &sorted)
        );
        for len in (0..=2 * SORT_FROM).chain([64, 257, 3000]) {
            for at in [0, 1000, 5000] {
                assert_eq!(
                    snap.contains_all(&all[at..at + len]).unwrap(),
                    expected[at..at + len],
                    "{len} quads from {at}"
                );
            }
        }
        // one quad many times, there and not there
        for there in [true, false] {
            let i = (0..all.len())
                .find(|&i| all[i].is_some() && expected[i] == there)
                .unwrap();
            assert_eq!(snap.contains_all(&[all[i]; 100]).unwrap(), [there; 100]);
        }
        assert_eq!(snap.contains_all(&[None; 100]).unwrap(), [false; 100]);
    }

    #[test]
    fn a_batch_agrees_with_single_lookups() {
        let empty = Store::in_memory(StoreOptions::default());
        let quad = [Id::DEFAULT_GRAPH; 4];
        for len in [0, 1, 100] {
            assert_eq!(
                empty
                    .snapshot()
                    .contains_all(&vec![Some(quad); len])
                    .unwrap(),
                vec![false; len]
            );
        }

        // every quad in the delta
        let memory = Store::in_memory(StoreOptions::default());
        write(&memory, |_, _, o, g| {
            (g != "urn:h" && o % 2 == 0).then_some(true)
        });
        assert!(!memory.snapshot().delta.is_empty());
        check(&memory.snapshot());

        // every quad in the base
        let (_dir, store) = compacted();
        let before = store.snapshot();
        assert!(before.delta.is_empty());
        check(&before);

        // the base with quads deleted from it and quads inserted next to them, also in a
        // graph and at objects that the base does not have
        write(&store, |s, _, o, g| match (g, o % 2) {
            ("urn:h", _) => (s % 7 == 0).then_some(true),
            (_, 0) => (s % 3 == 0).then_some(false),
            _ => (s % 5 == 0).then_some(true),
        });
        let after = store.snapshot();
        assert!(after.delta.inserts() > 0 && after.delta.deletes() > 0);
        check(&after);
        // the earlier snapshot still answers from its own state
        check(&before);

        // half of the deleted base quads put back, which takes their deletions out of the
        // delta and leaves the base to answer for them
        write(&store, |s, _, o, g| {
            (g != "urn:h" && o % 2 == 0 && s % 6 == 0).then_some(true)
        });
        let restored = store.snapshot();
        assert!(restored.delta.deletes() > 0);
        assert!(restored.delta.deletes() < after.delta.deletes());
        assert_eq!(restored.delta.inserts(), after.delta.inserts());
        let [s, p] = ["urn:s0", "urn:p0"].map(|iri| restored.lookup_iri(iri).unwrap());
        let batch: Batch = (0..10)
            .rev()
            .flat_map(|o| [Some([s, p, Id::from_i64(2 * o).unwrap(), Id::DEFAULT_GRAPH]); 2])
            .collect();
        assert!(batch.len() >= SORT_FROM);
        for (snap, there) in [(&before, true), (&after, false), (&restored, true)] {
            assert_eq!(snap.contains_all(&batch).unwrap(), [there; 20]);
            assert_eq!(one_by_one(snap, &batch), [there; 20]);
        }
        check(&restored);
        check(&after);
    }

    #[test]
    fn a_batch_reads_the_derived_layer() {
        let store = Store::in_memory(StoreOptions::default());
        write(&store, |_, _, o, g| (g.is_empty() && o < 4).then_some(true));
        let mut tx = store.write_as(CommitKind::Reason);
        let [s, p] =
            ["urn:s1", "urn:p0"].map(|iri| tx.intern_key(&crate::id::iri_key(iri)).unwrap().0);
        let rows = (0..256)
            .map(|o| [s, p, Id::from_i64(2 * o).unwrap().0])
            .collect();
        tx.stage_derived(DerivedFacts {
            rows,
            ..Default::default()
        })
        .unwrap();
        tx.commit().unwrap();
        let snap = store.snapshot();
        let inferred = snap.derived_layer().unwrap().graph();
        let batch: Batch = (0..600)
            .rev()
            .map(|o| {
                let g = if o % 3 == 0 {
                    Id::DEFAULT_GRAPH
                } else {
                    inferred
                };
                Some([Id(s), Id(p), Id::from_i64(o).unwrap(), g])
            })
            .collect();
        let expected = one_by_one(&snap, &batch);
        assert!(expected.contains(&true) && expected.contains(&false));
        assert_eq!(snap.contains_all(&batch).unwrap(), expected);
        for few in batch.chunks(SORT_FROM - 1) {
            assert_eq!(snap.contains_all(few).unwrap(), one_by_one(&snap, few));
        }
    }

    /// Quads with unknown terms are looked up nowhere, and a batch of them still checks at
    /// the stride of the input, in the passes before and after the threshold is applied.
    #[test]
    fn a_batch_of_unknown_quads_stops_at_its_check() {
        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();
        let stop_at = |batch: &[Option<[Id; 4]>], stop: usize| {
            let calls = Cell::new(0);
            let answer = snap.contains_all_checked(batch, &|| {
                calls.set(calls.get() + 1);
                if calls.get() == stop {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            });
            (answer, calls.get())
        };
        let unknown: Batch = vec![None; 4096];
        let (answer, calls) = stop_at(&unknown, 2);
        assert!(matches!(answer, Err(Error::Cancelled)));
        assert_eq!(calls, 2);

        // the same number of unknown quads after enough known ones to be sorted
        let mut mixed = vec![Some([Id::DEFAULT_GRAPH; 4]); SORT_FROM];
        mixed.extend(&unknown);
        for batch in [&unknown, &mixed] {
            let (answer, calls) = stop_at(batch, usize::MAX);
            assert_eq!(answer.unwrap(), vec![false; batch.len()]);
            // once to start, and at the stride in the count and in the pass after it
            assert!(calls > 2 * (batch.len() / PROBE_CHECK_STRIDE), "{calls}");
        }
    }

    #[test]
    fn a_batch_stops_at_its_check_and_its_memory_cap() {
        let (_dir, store) = compacted();
        write(&store, |s, _, o, g| {
            (g == "urn:h" && s < 5 && o < 5).then_some(true)
        });
        let snap = store.snapshot();
        let all = candidates(&snap);
        let expected = one_by_one(&snap, &all);

        // stopped at each of its checks in turn, until it has none left to stop at
        let mut stops = 0;
        loop {
            let left = Cell::new(stops);
            let answer = snap.contains_all_checked(&all, &|| match left.get() {
                0 => Err(Error::Cancelled),
                n => {
                    left.set(n - 1);
                    Ok(())
                }
            });
            match answer {
                Ok(answer) => {
                    assert_eq!(answer, expected);
                    break;
                }
                Err(e) => assert!(matches!(e, Error::Cancelled), "{e}"),
            }
            stops += 1;
        }
        assert!(stops > all.len() / PROBE_CHECK_STRIDE);

        let options = HistoryOptions::default();
        let limit = |memory| ReadLimit {
            options: &options,
            memory: Some(memory),
            held: 0,
        };
        for quads in [&all[..], &all[..SORT_FROM / 2]] {
            assert_eq!(
                snap.contains_all_with(quads, &limit(64 << 20), 0).unwrap(),
                expected[..quads.len()]
            );
        }
        // the answers fit, and the sorted batch does not
        let small = limit(all.len() as u64 + 1024);
        assert!(matches!(
            snap.contains_all_with(&all, &small, 0),
            Err(Error::BudgetExceeded(_))
        ));
        // what the caller holds counts toward the cap
        assert!(matches!(
            snap.contains_all_with(&all, &limit(64 << 20), 64 << 20),
            Err(Error::BudgetExceeded(_))
        ));
    }
}

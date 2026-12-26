use super::*;
use crate::budget::Budget;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};

/// A pattern's count is the number of its facts with one input graph, and a sample
/// of a scan that spans several blocks takes matching facts from along it.
#[test]
fn counts_and_samples_of_patterns() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
    let mut nt = String::new();
    for i in 0..600_000u64 {
        nt.push_str(&format!(
            "<urn:s{}> <urn:p{}> <urn:o{}> .\n",
            i / 3,
            i % 3,
            i % 500
        ));
    }
    store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let id = |iri: &str| snap.lookup_iri(iri).unwrap().0;
    let (s, p, o) = (id("urn:s7"), id("urn:p1"), id("urn:o22"));
    let base = Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
    let facts = |s, p, o| {
        let mut out = Vec::new();
        base.for_each(s, p, o, |t| {
            out.push(t);
            true
        })
        .unwrap();
        out
    };
    for pattern in [
        (Some(s), Some(p), None),
        (None, Some(p), Some(o)),
        (None, Some(p), None),
        (Some(s), None, None),
        (None, None, None),
        (Some(s), Some(p), Some(o)),
    ] {
        let (s, p, o) = pattern;
        assert_eq!(
            base.count(s, p, o),
            facts(s, p, o).len() as u64,
            "{pattern:?}"
        );
    }
    // a relation of several blocks: eight facts from four places, not its first eight
    let relation = facts(None, Some(p), None);
    assert!(
        base.blocks(None, Some(p), None) >= 4,
        "{}",
        base.blocks(None, Some(p), None)
    );
    let mut memo = Memo::default();
    let mut got = Vec::new();
    let whole = base
        .sample(&mut memo, [None, Some(p), None], 8, 4, |t| {
            got.push(t);
            true
        })
        .unwrap();
    assert!(!whole);
    assert_eq!(got.len(), 8);
    assert!(got.iter().all(|t| t[1] == p && relation.contains(t)));
    let mut distinct = got.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), 8);
    assert_ne!(got, relation[..8]);
    assert_eq!(got[..2], relation[..2]);
    // a probe within one block: its facts, and no more than asked for
    let mut few = Vec::new();
    let whole = base
        .sample(&mut memo, [Some(s), None, None], 2, 4, |t| {
            few.push(t);
            true
        })
        .unwrap();
    assert_eq!(few, facts(Some(s), None, None)[..2]);
    // it stopped at the two it was asked for, and a sample that reads to the end of
    // a scan within one block says that it read every fact
    assert!(!whole);
    let mut all = Vec::new();
    let whole = base
        .sample(&mut memo, [Some(s), None, None], 100, 4, |t| {
            all.push(t);
            true
        })
        .unwrap();
    assert!(whole);
    assert_eq!(all, facts(Some(s), None, None));
    // facts the caller does not take do not count, and a start gives up after a few
    let mut offered = 0;
    base.sample(&mut memo, [None, Some(p), None], 8, 4, |_| {
        offered += 1;
        false
    })
    .unwrap();
    assert!((1..=4 * (4 * 8 + 8)).contains(&offered), "{offered}");
}

/// A sample does not read a relation through, whatever share of its rows belongs to
/// graphs that are not read: the rows its starts enter are within the allowance and
/// one block for each start. Two input graphs hold a few facts of a predicate and a
/// third graph, which is not an input, holds 400,000. The count is of rows entered
/// in all, not of blocks decoded by each start.
#[test]
fn a_sample_reads_one_block_per_start() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
    let mut nq = String::new();
    for i in 0..400_000u64 {
        nq.push_str(&format!(
            "<urn:s{i}> <urn:p> <urn:o{}> <urn:other> .\n",
            i % 7
        ));
    }
    for i in 0..6u64 {
        nq.push_str(&format!(
            "<urn:s{}> <urn:p> <urn:x> <urn:g{}> .\n",
            i * 60_000,
            i % 2
        ));
    }
    store
        .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
        .unwrap();
    let snap = store.snapshot();
    let id = |iri: &str| snap.lookup_iri(iri).unwrap();
    let p = id("urn:p").0;
    let base = Base::new(snap.clone(), &[id("urn:g0"), id("urn:g1")]).unwrap();
    let blocks = base.blocks(None, Some(p), None);
    assert!(blocks >= 4, "{blocks}");
    let mut every = Vec::new();
    base.for_each(None, Some(p), None, |t| {
        every.push(t);
        true
    })
    .unwrap();
    assert_eq!(every.len(), 6);
    for starts in [1, 2] {
        let mut memo = Memo::default();
        let mut got = Vec::new();
        let whole = base
            .sample(&mut memo, [None, Some(p), None], 8, starts, |t| {
                got.push(t);
                true
            })
            .unwrap();
        assert!(!whole);
        assert!(got.iter().all(|t| every.contains(t)), "{got:?}");
        // each start stops with the block that takes it past its allowance, among
        // the predicate's blocks, which hold the 400,006 rows of every graph
        let most = starts as u64 * (SAMPLE_ROWS + sparkles_core::index::BLOCK_ROWS as u64);
        assert!(memo.rows > 0 && memo.rows <= most, "{}", memo.rows);
    }
}

/// The rows of a snapshot's delta are read within the allowance too: 60,000 quads of
/// a graph that is not read, inserted in one commit and held in no block. A delta
/// over blocks or segments, and deleted rows, are not covered here.
#[test]
fn a_sample_of_a_delta_stops_at_its_allowance() {
    let store = Store::in_memory(StoreOptions::default());
    let iri = |s: String| oxrdf::NamedNode::new_unchecked(s);
    let quad = |i: u64, g: &str| {
        oxrdf::Quad::new(
            iri(format!("urn:s{i}")),
            iri("urn:p".into()),
            iri(format!("urn:o{}", i % 7)),
            oxrdf::GraphName::NamedNode(iri(g.into())),
        )
    };
    let mut txn = store.write();
    let mut labels = Default::default();
    for i in 0..60_000u64 {
        let q = txn.encode_quad(&quad(i, "urn:other"), &mut labels).unwrap();
        txn.insert(q).unwrap();
    }
    for i in 0..6u64 {
        let g = format!("urn:g{}", i % 2);
        let q = txn.encode_quad(&quad(i * 9_000, &g), &mut labels).unwrap();
        txn.insert(q).unwrap();
    }
    txn.commit().unwrap();
    let snap = store.snapshot();
    let id = |iri: &str| snap.lookup_iri(iri).unwrap();
    let p = id("urn:p").0;
    let base = Base::new(snap.clone(), &[id("urn:g0"), id("urn:g1")]).unwrap();
    assert_eq!(
        base.blocks(None, Some(p), None),
        0,
        "the quads are in a block"
    );
    let mut memo = Memo::default();
    let mut got = Vec::new();
    let whole = base
        .sample(&mut memo, [None, Some(p), None], 8, 4, |t| {
            got.push(t);
            true
        })
        .unwrap();
    assert!(!whole);
    assert!(got.len() < 6, "{got:?}");
    assert!(
        memo.rows >= SAMPLE_ROWS && memo.rows <= SAMPLE_ROWS + 1,
        "{}",
        memo.rows
    );
}

/// The default graph alone, whose GSPO order a new `partitioned` dataset reads from SPO.
#[test]
fn segment_reads_match_whole_blocks() {
    check_segment_reads(false);
}

/// The default graph beside a named graph, which makes the dataset store GSPO.
#[test]
fn segment_reads_match_whole_blocks_beside_a_named_graph() {
    check_segment_reads(true);
}

fn check_segment_reads(named: bool) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
    let mut r = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = |n: u64| {
        r ^= r << 13;
        r ^= r >> 7;
        r ^= r << 17;
        r % n
    };
    let mut nq = String::new();
    for _ in 0..90_000 {
        let (s, p, o) = (next(12_000), next(6), next(4_000));
        nq.push_str(&format!("<urn:s{s}> <urn:p{p}> <urn:o{o}> .\n"));
    }
    if named {
        for i in 0..100 {
            nq.push_str(&format!("<urn:s{i}> <urn:p0> <urn:o{i}> <urn:g> .\n"));
        }
    }
    store
        .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
        .unwrap();
    let snap = store.snapshot();
    let virtual_gspo = snap.generation.meta.has_feature("default-gspo-v1");
    // these settings select another layout for a dataset without named graphs
    let default_writer = ["SPARKLES_FORMAT6_DEFAULT_GSPO", "SPARKLES_INDEX_FORMAT"]
        .iter()
        .all(|v| std::env::var_os(v).is_none());
    if named || default_writer {
        assert_eq!(virtual_gspo, !named);
    }
    let gspo = snap.perm(Perm::Gspo);
    assert!(gspo.segmented() && gspo.blocks.len() > 1);
    let g = Id::DEFAULT_GRAPH;
    let mut all: Vec<Triple> = Vec::new();
    snap.scan(Perm::Gspo, &[g.0], |c| {
        match c {
            Chunk::Block(b, s, e) => {
                all.extend((s..e).map(|i| [b.cols[1][i], b.cols[2][i], b.cols[3][i]]))
            }
            Chunk::Row(k) => all.push([k[1], k[2], k[3]]),
        }
        Ok(true)
    })
    .unwrap();
    // a store opened afresh has an empty block cache and no block read whole yet:
    // point and sorted probes of a few facts there decode segments and no whole
    // column, and answer as the scan does
    drop(snap);
    drop(store);
    let store = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
    let snap = store.snapshot();
    let gspo = snap.perm(Perm::Gspo);
    {
        let base = Base::new(snap.clone(), &[g]).unwrap();
        // Counting the graph's facts can decode the graph column of a block that holds
        // two graphs whole, so the probes are held to what they add to the cache.
        let whole = |b: usize, c: usize| snap.cache.has_cols(gspo, b, 1 << c);
        let before: Vec<[bool; 4]> = (0..gspo.blocks.len())
            .map(|b| std::array::from_fn(|c| whole(b, c)))
            .collect();
        let misses = snap.cache.misses();
        let have: rustc_hash::FxHashSet<Triple> = all.iter().copied().collect();
        let mut probes: Vec<Triple> = Vec::new();
        for _ in 0..3 {
            let t = all[next(all.len() as u64) as usize];
            let other = [t[0], t[1], all[next(all.len() as u64) as usize][2]];
            assert!(base.contains(&t).unwrap());
            assert_eq!(base.contains(&other).unwrap(), have.contains(&other));
            probes.extend([t, other]);
        }
        probes.sort_unstable();
        probes.dedup();
        let want: Vec<bool> = probes.iter().map(|t| have.contains(t)).collect();
        assert_eq!(base.contains_sorted(&probes).unwrap(), want);
        assert_eq!(
            base.contains_sorted_checked(&probes, &|| Ok(())).unwrap(),
            want
        );
        assert!(snap.cache.misses() > misses, "the probes decoded nothing");
        for (b, m) in gspo.blocks.iter().enumerate() {
            // The cache reports a column that the block's keys prove constant as held,
            // although nothing decoded it. The graph is such a column in a large block of
            // one graph. The subject, predicate and object are not, in any block.
            assert_ne!(m.first[..2], m.last[..2]);
            for (c, &held) in before[b].iter().enumerate() {
                assert!(
                    !whole(b, c) || (c == 0 && held),
                    "the probes decoded column {c} of block {b} whole"
                );
            }
        }
    }
    let budget = Budget::unlimited();
    for round in 0..2 {
        for i in 0..100 {
            let t = all[next(all.len() as u64) as usize];
            // a tier of its own reads the blocks afresh, one with lookups keeps answers
            let mut base = Base::new(snap.clone(), &[g]).unwrap();
            if round == 1 {
                base = base.with_lookups(Lookups::new(&budget, lookups::DEFAULT_MAX_BYTES));
            }
            for mask in 1u8..8 {
                let at = |c: usize| (mask & (1 << c) != 0).then_some(t[c]);
                let k = [at(0), at(1), at(2)];
                let pat = [k[0].unwrap_or(0), k[1].unwrap_or(0), k[2].unwrap_or(0)];
                let mut want: Vec<Triple> = all
                    .iter()
                    .filter(|x| (0..3).all(|c| k[c].is_none_or(|v| v == x[c])))
                    .copied()
                    .collect();
                want.sort_by_key(|x| rank(&pat, x));
                for _ in 0..2 {
                    let mut got = Vec::new();
                    base.for_each(k[0], k[1], k[2], |x| {
                        got.push(x);
                        true
                    })
                    .unwrap();
                    assert_eq!(got, want, "round {round} lookup {i} {pat:?}");
                    assert!(base.any(&mut Memo::default(), k[0], k[1], k[2]).unwrap());
                }
                // the shares of the scan, cut at segment starts, list the same facts
                for rows in [1, 100, 4096] {
                    let mut got = Vec::new();
                    let mut memo = Memo::default();
                    for r in base.ranges(k[0], k[1], k[2], rows).unwrap() {
                        base.for_range(&mut memo, &r, k[0], k[1], k[2], |x| {
                            got.push(x);
                            true
                        })
                        .unwrap();
                    }
                    assert_eq!(got, want, "round {round} shares {i} {pat:?} {rows}");
                }
            }
            assert!(base.contains(&t).unwrap());
            let other = [t[0], t[1], all[next(all.len() as u64) as usize][2]];
            assert_eq!(base.contains(&other).unwrap(), all.contains(&other));
        }
        // sorted probes, in runs searched in parallel, half of them facts
        let mut probes: Vec<Triple> = (0..3_000)
            .map(|j| {
                let t = all[next(all.len() as u64) as usize];
                if j % 2 == 0 {
                    t
                } else {
                    [t[0], t[1], next(4_000)]
                }
            })
            .collect();
        probes.sort_unstable();
        probes.dedup();
        let base = Base::new(snap.clone(), &[g]).unwrap();
        let have: rustc_hash::FxHashSet<Triple> = all.iter().copied().collect();
        let want: Vec<bool> = probes.iter().map(|t| have.contains(t)).collect();
        for n in [1, 10, probes.len()] {
            assert_eq!(base.contains_sorted(&probes[..n]).unwrap(), want[..n]);
        }
    }
}

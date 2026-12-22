//! Label propagation (spec F14 §4), with the community detection rule of LDBC
//! Graphalytics: synchronous updates, and a tie goes to the smallest label.
//!
//! A node takes the label that most of its neighbours had in the last round, or the
//! label of the largest total edge weight. A directed projection counts the labels of
//! the in-neighbours as well, once for each edge.

use super::memory::{Buffer, Growing, Work};
use super::{BLOCK, CHECK_EVERY, Control, Graph, Par};
use crate::Result;

pub struct Output {
    /// the community of each node: the index of one of its members
    pub label: Vec<u32>,
    pub iterations: u32,
    pub converged: bool,
}

pub fn run(g: &Graph, max_iterations: u32, par: &Par, ctl: &Control) -> Result<Output> {
    run_view(g.as_view(), max_iterations, par, ctl)
}

#[doc(hidden)]
pub fn run_view(
    g: super::graph::GraphView<'_>,
    max_iterations: u32,
    par: &Par,
    ctl: &Control,
) -> Result<Output> {
    let n = g.n();
    let mut label = Buffer::collect("labelprop-label", n, 0..n as u32, ctl)?;
    let mut next = Buffer::<u32>::zeroed("labelprop-next", n, ctl)?;
    let incoming = g.inn_parallel(ctl, Some(par))?;
    let inn = &*incoming;
    // A node's vote can change only if an input label changed last round.
    // Both directions participate, even on a directed projection.
    let mut changed = Buffer::<u64>::zeroed(
        "labelprop-changed",
        if max_iterations > 1 {
            n.div_ceil(64)
        } else {
            0
        },
        ctl,
    )?;
    let mut iterations = 0;
    let mut converged = false;
    for it in 0..max_iterations {
        ctl.check()?;
        let prev = &label;
        par.chunks_mut(&mut next, BLOCK, |lo, chunk| {
            let mut work = Work::new(ctl)?;
            // the labels around one node, charged as the largest row needs
            let mut seen: Growing<(u32, f64)> = Growing::new("labelprop-seen", ctl)?;
            let mut histogram = Growing::<(u32, u32)>::new("labelprop-histogram", ctl)?;
            let sides: &[&super::Csr] = if g.symmetric { &[g.out] } else { &[g.out, inn] };
            // the rows of the chunk are counted at once while they stay within an interval
            let hi = lo + chunk.len();
            let mut counted = [true; 2];
            for (c, csr) in counted.iter_mut().zip(sides) {
                *c = work.rows(&csr.off, lo, hi, "labelprop-node")?;
            }
            for (i, slot) in chunk.iter_mut().enumerate() {
                let u = (lo + i) as u32;
                for (&counted, csr) in counted.iter().zip(sides) {
                    work.row(counted, &csr.off, u as usize, "labelprop-node")?;
                }
                let neighbours = || sides.iter().flat_map(|csr| csr.row(u).iter().copied());
                if it != 0 && !neighbours().any(|v| changed[v as usize / 64] & (1 << (v % 64)) != 0)
                {
                    *slot = prev[u as usize];
                    continue;
                }
                let degree = || sides.iter().map(|csr| csr.deg(u)).sum::<usize>();
                if !g.weighted() && degree() <= u32::MAX as usize {
                    let degree = degree();
                    let mut votes = neighbours().map(|v| prev[v as usize]);
                    if degree <= 2 {
                        *slot = votes.min().unwrap_or(prev[u as usize]);
                        continue;
                    }
                    let mut small = [(0u32, 0u32); 32];
                    let table = if degree <= 16 {
                        &mut small[..]
                    } else {
                        let slots = degree
                            .checked_mul(2)
                            .and_then(usize::checked_next_power_of_two)
                            .ok_or_else(|| super::bad("labelprop", "neighbour count overflows"))?;
                        histogram.clear();
                        histogram.extend(std::iter::repeat_n((0, 0), slots))?;
                        &mut histogram[..]
                    };
                    let mask = table.len() - 1;
                    let mut best = (u32::MAX, 0);
                    for (j, l) in (&mut votes).enumerate() {
                        if j % CHECK_EVERY == CHECK_EVERY - 1 {
                            ctl.check()?;
                        }
                        let mut h = (l.wrapping_mul(0x9e37_79b9) as usize) & mask;
                        while table[h].1 != 0 && table[h].0 != l {
                            h = (h + 1) & mask;
                        }
                        table[h].0 = l;
                        table[h].1 += 1;
                        let count = table[h].1;
                        if count > best.1 || (count == best.1 && l < best.0) {
                            best = (l, count);
                        }
                    }
                    *slot = best.0;
                    continue;
                }
                seen.clear();
                for csr in sides {
                    let (r, w) = (csr.row(u), csr.wrow(u));
                    match w {
                        Some(w) => seen
                            .extend(r.iter().zip(w).map(|(&v, &w)| (prev[v as usize], w as f64)))?,
                        None => seen.extend(r.iter().map(|&v| (prev[v as usize], 1.0)))?,
                    }
                }
                if seen.is_empty() {
                    *slot = prev[u as usize];
                    continue;
                }
                seen.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
                let seen: &[(u32, f64)] = &seen;
                let mut best = (prev[u as usize], -1.0f64);
                let mut k = 0;
                while k < seen.len() {
                    let l = seen[k].0;
                    let mut total = 0.0;
                    while k < seen.len() && seen[k].0 == l {
                        total += seen[k].1;
                        k += 1;
                    }
                    // labels come in increasing order, so a tie keeps the smaller one
                    if total > best.1 {
                        best = (l, total);
                    }
                }
                *slot = best.0;
            }
            Ok(())
        })?;
        iterations = it + 1;
        let mut same = true;
        for (block, (a, b)) in label.chunks(64).zip(next.chunks(64)).enumerate() {
            if (block * 64).is_multiple_of(CHECK_EVERY) {
                ctl.check()?;
            }
            if a != b {
                same = false;
                if iterations == max_iterations {
                    break;
                }
                changed[block] = a
                    .iter()
                    .zip(b)
                    .enumerate()
                    .fold(0, |bits, (i, (x, y))| bits | (u64::from(x != y) << i));
            } else if iterations < max_iterations {
                changed[block] = 0;
            }
        }
        std::mem::swap(&mut label, &mut next);
        if same {
            converged = true;
            break;
        }
    }
    Ok(Output {
        label: label.into_output(),
        iterations,
        converged,
    })
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::*;

    #[test]
    fn two_cliques_get_two_labels() {
        let mut e = Vec::new();
        for a in 0..4u32 {
            for b in a + 1..4 {
                e.push((a, b));
                e.push((a + 4, b + 4));
            }
        }
        e.push((3, 4));
        let g = ugraph(8, &e);
        let o = run(&g, 10, &Par::single(), &Control::unlimited()).unwrap();
        assert!(o.label[..4].iter().all(|&l| l == o.label[0]));
        assert!(o.label[4..].iter().all(|&l| l == o.label[4]));
    }

    /// The rule of the module, applied with a map per node over the edge list.
    fn reference(n: usize, edges: &[(u32, u32)], symmetric: bool, rounds: u32) -> Vec<u32> {
        let mut label: Vec<u32> = (0..n as u32).collect();
        for _ in 0..rounds {
            let mut count: Vec<std::collections::BTreeMap<u32, u32>> = vec![Default::default(); n];
            for &(a, b) in edges {
                // a symmetric graph holds both directions already; a directed one
                // counts the in-neighbours too
                *count[a as usize].entry(label[b as usize]).or_default() += 1;
                if !symmetric {
                    *count[b as usize].entry(label[a as usize]).or_default() += 1;
                }
            }
            let next: Vec<u32> = (0..n)
                .map(|u| {
                    let mut best = (label[u], 0);
                    // ascending labels: a later label wins only with more votes
                    for (&l, &k) in &count[u] {
                        if k > best.1 {
                            best = (l, k);
                        }
                    }
                    best.0
                })
                .collect();
            if next == label {
                break;
            }
            label = next;
        }
        label
    }

    #[test]
    fn matches_a_reference_on_random_graphs() {
        let mut rng = crate::Rng::new(5);
        for case in 0..30 {
            let n = 20 + rng.below(30) as u32;
            let mut e: Vec<(u32, u32)> = (0..2 * n)
                .map(|_| (rng.below(n as usize) as u32, rng.below(n as usize) as u32))
                .filter(|e| e.0 != e.1)
                .collect();
            e.sort_unstable();
            e.dedup();
            let rounds = 1 + case % 6;
            for symmetric in [false, true] {
                let (g, both) = if symmetric {
                    // an edge given both ways is two edges, and each counts
                    let both: Vec<(u32, u32)> =
                        e.iter().flat_map(|&(a, b)| [(a, b), (b, a)]).collect();
                    (ugraph(n, &e), both)
                } else {
                    (digraph(n, &e), e.clone())
                };
                let want = reference(n as usize, &both, symmetric, rounds);
                for par in [Par::single(), Par::with_threads(3)] {
                    let o = run(&g, rounds, &par, &Control::unlimited()).unwrap();
                    assert_eq!(o.label, want, "case {case}, symmetric {symmetric}");
                }
            }
        }
    }

    #[test]
    fn hub_multiplicities_and_oscillating_components_match_each_round() {
        let mut edges = (1..150).map(|i| (0, i)).collect::<Vec<_>>();
        edges.extend([(0, 71), (0, 71), (3, 0), (150, 151), (152, 152)]);
        let g = digraph(155, &edges);
        for it in 1..=7 {
            let out = run(&g, it, &Par::single(), &Control::unlimited()).unwrap();
            assert_eq!(out.label, reference(155, &edges, false, it));
            assert_eq!(out.iterations, it);
            assert!(!out.converged);
        }
    }

    #[test]
    fn tie_goes_to_the_smallest_label() {
        // node 1 sees labels 0 and 2 once each
        let g = ugraph(3, &[(0, 1), (1, 2)]);
        let o = run(&g, 1, &Par::single(), &Control::unlimited()).unwrap();
        assert_eq!(o.label[1], 0);
    }
}

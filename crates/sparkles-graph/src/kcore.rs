//! k-core decomposition by Batagelj and Zaversnik's bucket algorithm (spec F14 §4).
//! Linear in the number of edges. The graph is read as undirected and simple.

use super::memory::{Buffer, Work};
use super::{Control, Graph};
use crate::Result;

/// The core number of each node.
pub fn run(g: &Graph, ctl: &Control) -> Result<Vec<u32>> {
    run_view(g.as_view(), ctl)
}

#[doc(hidden)]
pub fn run_view(g: super::graph::GraphView<'_>, ctl: &Control) -> Result<Vec<u32>> {
    let s = g.simple_view(None, ctl)?;
    let n = s.n();
    let mut work = Work::new(ctl)?;
    let mut deg = Buffer::collect(
        "kcore-degree",
        n,
        (0..n as u32).map(|u| s.deg(u) as u32),
        ctl,
    )?;
    let mut max_deg = 0;
    for chunk in deg.chunks(super::CHECK_EVERY) {
        work.tick_n(chunk.len(), "kcore-max-degree")?;
        max_deg = max_deg.max(chunk.iter().copied().max().unwrap_or(0) as usize);
    }
    // bin[d] = start of the nodes of degree d in `vert`
    let mut bin = Buffer::<usize>::zeroed("kcore-bins", max_deg + 2, ctl)?;
    for &d in deg.iter() {
        work.tick("kcore-bins")?;
        bin[d as usize + 1] += 1;
    }
    for d in 0..=max_deg {
        work.tick("kcore-bins")?;
        bin[d + 1] += bin[d];
    }
    let mut pos = Buffer::<usize>::zeroed("kcore-position", n, ctl)?;
    let mut vert = Buffer::<u32>::zeroed("kcore-order", n, ctl)?;
    {
        let mut at = Buffer::collect("kcore-cursor", bin.len(), bin.iter().copied(), ctl)?;
        for v in 0..n {
            work.tick("kcore-order")?;
            let d = deg[v] as usize;
            pos[v] = at[d];
            vert[at[d]] = v as u32;
            at[d] += 1;
        }
    }
    for i in 0..n {
        let v = vert[i];
        let row = s.row(v);
        work.tick("kcore-peel")?;
        for chunk in row.chunks(super::CHECK_EVERY) {
            work.tick_n(chunk.len(), "kcore-peel")?;
            for &u in chunk {
                let (du, dv) = (deg[u as usize], deg[v as usize]);
                if du > dv {
                    // move u to the front of its bin and shrink its degree
                    let pu = pos[u as usize];
                    let pw = bin[du as usize];
                    let w = vert[pw];
                    if u != w {
                        pos[u as usize] = pw;
                        pos[w as usize] = pu;
                        vert[pu] = w;
                        vert[pw] = u;
                    }
                    bin[du as usize] += 1;
                    deg[u as usize] -= 1;
                }
            }
        }
    }
    ctl.check()?;
    Ok(deg.into_output())
}

/// Peel one degree level at a time. Only the transition from k+1 to
/// k enqueues a neighbour. Concurrent visits cannot lower its core below k.
#[doc(hidden)]
pub fn run_parallel(
    g: super::graph::GraphView<'_>,
    par: &super::Par,
    ctl: &Control,
) -> Result<Vec<u32>> {
    if par.threads() == 1 || g.n() < super::BLOCK * 2 {
        return run_view(g, ctl);
    }
    let simple = g.simple_view(Some(par), ctl)?;
    peel(&simple, par, ctl)
}

fn peel(s: &super::Csr, par: &super::Par, ctl: &Control) -> Result<Vec<u32>> {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    let n = s.n();
    let degree = Buffer::collect(
        "kcore-degree",
        n,
        (0..n as u32).map(|u| AtomicU32::new(s.deg(u) as u32)),
        ctl,
    )?;
    let mut remaining = Buffer::collect("kcore-order", n, 0..n as u32, ctl)?;
    let mut frontier = Buffer::new("kcore-frontier", n, ctl)?;
    let mut work = Work::new(ctl)?;
    let mut level = 0;
    while !remaining.is_empty() {
        ctl.check()?;
        let mut kept = 0;
        let mut next = u32::MAX;
        for i in 0..remaining.len() {
            work.tick("kcore-order")?;
            let u = remaining[i];
            let d = degree[u as usize].load(Relaxed);
            if d == level {
                frontier.push(u)?;
            } else if d > level {
                next = next.min(d);
                remaining[kept] = u;
                kept += 1;
            }
        }
        remaining.truncate(kept);
        if frontier.is_empty() {
            level = next;
            continue;
        }
        while !frontier.is_empty() {
            let parts = par.blocks(frontier.len(), super::BLOCK / 8, |lo, hi| {
                let mut work = Work::new(ctl)?;
                let mut found = super::memory::Growing::new("kcore-next", ctl)?;
                for &u in &frontier[lo..hi] {
                    work.tick("kcore-peel")?;
                    for chunk in s.row(u).chunks(super::CHECK_EVERY) {
                        work.tick_n(chunk.len(), "kcore-peel")?;
                        for &v in chunk {
                            let d = &degree[v as usize];
                            let mut old = d.load(Relaxed);
                            while old > level {
                                match d.compare_exchange_weak(old, old - 1, Relaxed, Relaxed) {
                                    Ok(_) => {
                                        if old == level + 1 {
                                            found.push(v)?;
                                        }
                                        break;
                                    }
                                    Err(now) => old = now,
                                }
                            }
                        }
                    }
                }
                Ok(found)
            })?;
            frontier.clear();
            for part in parts {
                ctl.check()?;
                frontier.extend(&part)?;
            }
        }
        level += 1;
    }
    Ok(Buffer::collect(
        "kcore-output",
        n,
        degree.iter().map(|d| d.load(Relaxed)),
        ctl,
    )?
    .into_output())
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::*;

    #[test]
    fn triangle_with_a_tail() {
        // a b c triangle, c-d, d-e
        let g = ugraph(5, &[(0, 1), (1, 2), (2, 0), (2, 3), (3, 4)]);
        assert_eq!(run(&g, &Control::unlimited()).unwrap(), vec![2, 2, 2, 1, 1]);
    }

    #[test]
    fn parallel_peeling_and_simple_merge_match_serial() {
        let n = 2 * crate::BLOCK as u32 + 17;
        let edges: Vec<_> = (0..n - 2)
            .flat_map(|i| [(i, i), (i, i + 1), (i, i + 2), (i + 1, i)])
            .collect();
        let g = digraph(n, &edges);
        let ctl = Control::unlimited();
        let par = crate::Par::with_threads(3);
        assert_eq!(
            run_parallel(g.as_view(), &par, &ctl).unwrap(),
            run(&g, &ctl).unwrap()
        );
        let s = ugraph(n, &[(1, 2), (2, 3), (3, 1)]);
        assert!(matches!(
            s.as_view().simple_view(Some(&par), &ctl).unwrap(),
            std::borrow::Cow::Borrowed(_)
        ));
        assert_eq!(
            run_parallel(s.as_view(), &par, &ctl).unwrap(),
            run(&s, &ctl).unwrap()
        );
    }

    #[test]
    fn matches_repeated_peeling() {
        let mut x = 5u64;
        let mut rnd = |m: u32| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 33) as u32 % m
        };
        for _ in 0..30 {
            let n = 25u32;
            let e: Vec<(u32, u32)> = (0..50).map(|_| (rnd(n), rnd(n))).collect();
            let g = ugraph(n, &e);
            let got = run(&g, &Control::unlimited()).unwrap();
            // reference: for k = 1.., peel nodes of degree < k until stable
            let mut adj = vec![std::collections::BTreeSet::new(); n as usize];
            for &(a, b) in &e {
                if a != b {
                    adj[a as usize].insert(b);
                    adj[b as usize].insert(a);
                }
            }
            let mut core = vec![0u32; n as usize];
            for k in 1..=n {
                let mut alive = vec![true; n as usize];
                loop {
                    let mut changed = false;
                    for v in 0..n as usize {
                        if alive[v]
                            && (adj[v].iter().filter(|&&u| alive[u as usize]).count() as u32) < k
                        {
                            alive[v] = false;
                            changed = true;
                        }
                    }
                    if !changed {
                        break;
                    }
                }
                for v in 0..n as usize {
                    if alive[v] {
                        core[v] = k;
                    }
                }
            }
            assert_eq!(got, core);
            let ctl = Control::unlimited();
            assert_eq!(
                peel(
                    &g.simple(&ctl).unwrap(),
                    &super::super::Par::with_threads(3),
                    &ctl
                )
                .unwrap(),
                core
            );
        }
    }
}

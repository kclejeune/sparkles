//! Weakly and strongly connected components (spec F14 §4).
//!
//! Components are numbered from 0 in the order of their smallest node, so the numbers
//! are stable for a commit and a projection.

use super::graph::GraphView;
use super::memory::{Buffer, Growing, Work};
use super::{BLOCK, CHECK_EVERY, Control, Graph, Par};
use crate::Result;
use std::sync::atomic::{AtomicU32, Ordering};

pub struct Components {
    /// the component of each node
    pub comp: Vec<u32>,
    pub count: u32,
}

/// Number the components by the smallest node: `root(v)` is a representative of `v`'s
/// component, and any representative works.
fn number(n: usize, mut root: impl FnMut(usize) -> u32, ctl: &Control) -> Result<Components> {
    let mut first = Buffer::splat("components-first", n, u32::MAX, ctl)?;
    let mut comp = Buffer::zeroed("components-output", n, ctl)?;
    let mut work = Work::new(ctl)?;
    let mut count = 0u32;
    for lo in (0..n).step_by(CHECK_EVERY) {
        let hi = (lo + CHECK_EVERY).min(n);
        work.tick_n(hi - lo, "components-number")?;
        for v in lo..hi {
            let r = root(v) as usize;
            if first[r] == u32::MAX {
                first[r] = count;
                count += 1;
            }
            comp[v] = first[r];
        }
    }
    ctl.check()?;
    Ok(Components {
        comp: comp.into_output(),
        count,
    })
}

/// Weakly connected components: union-find with path halving, parallel over nodes. The
/// larger root always links under the smaller one, so a component's root is its smallest
/// node whatever the order of the unions.
pub fn wcc(g: &Graph, par: &Par, ctl: &Control) -> Result<Components> {
    wcc_view(g.as_view(), par, ctl)
}

#[doc(hidden)]
pub fn wcc_view(g: GraphView<'_>, par: &Par, ctl: &Control) -> Result<Components> {
    let n = g.n();
    let parent_buffer = Buffer::collect("wcc-parent", n, (0..n as u32).map(AtomicU32::new), ctl)?;
    // the hot loops index a plain slice
    let parent: &[AtomicU32] = &parent_buffer;
    let find = |mut x: u32| -> u32 {
        loop {
            let p = parent[x as usize].load(Ordering::Relaxed);
            if p == x {
                return x;
            }
            let gp = parent[p as usize].load(Ordering::Relaxed);
            // path halving
            let _ = parent[x as usize].compare_exchange_weak(
                p,
                gp,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            x = gp;
        }
    };
    par.blocks(n, BLOCK, |lo, hi| {
        let mut work = Work::new(ctl)?;
        let counted = work.rows(&g.out.off, lo, hi, "wcc-union")?;
        for u in lo..hi {
            work.row(counted, &g.out.off, u, "wcc-union")?;
            for &v in g.out.row(u as u32) {
                let (mut a, mut b) = (find(u as u32), find(v));
                while a != b {
                    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
                    match parent[hi as usize].compare_exchange(
                        hi,
                        lo,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => break,
                        Err(_) => {
                            a = find(a);
                            b = find(b);
                        }
                    }
                }
            }
        }
        Ok(())
    })?;
    number(n, |v| find(v as u32), ctl)
}

/// Strongly connected components: Tarjan's algorithm with an explicit stack.
pub fn scc(g: &Graph, ctl: &Control) -> Result<Components> {
    scc_view(g.as_view(), ctl)
}

#[doc(hidden)]
pub fn scc_view(g: GraphView<'_>, ctl: &Control) -> Result<Components> {
    let n = g.n();
    const UNSEEN: u32 = u32::MAX;
    let mut index = Buffer::splat("scc-index", n, UNSEEN, ctl)?;
    let mut low = Buffer::<u32>::zeroed("scc-low", n, ctl)?;
    let mut on_stack = Buffer::splat("scc-on-stack", n, false, ctl)?;
    let mut root = Buffer::splat("scc-root", n, UNSEEN, ctl)?;
    let mut stack: Growing<u32> = Growing::new("scc-stack", ctl)?;
    let mut call: Growing<(u32, u32)> = Growing::new("scc-call", ctl)?;
    let mut work = Work::new(ctl)?;
    let mut next = 0u32;
    for s in 0..n as u32 {
        // the starts are counted a block at a time
        if (s as usize).is_multiple_of(CHECK_EVERY) {
            work.tick_n(CHECK_EVERY, "scc-start")?;
        }
        if index[s as usize] != UNSEEN {
            continue;
        }
        // A node's row is counted when the search enters it, its first CHECK_EVERY edges
        // and one more for finishing it, so the search polls once its work passes the
        // interval. A longer row counts each further piece of CHECK_EVERY edges before
        // the scan reads it.
        work.tick_n(g.out.row(s).len().min(CHECK_EVERY) + 1, "scc-dfs")?;
        call.push((s, 0))?;
        index[s as usize] = next;
        low[s as usize] = next;
        next += 1;
        stack.push(s)?;
        on_stack[s as usize] = true;
        while let Some(&(u, i)) = call.last() {
            let row = g.out.row(u);
            // the next edge to a node not yet seen, updating `low` on the way, within the
            // piece of the row that is counted
            let mut i = i as usize;
            if i > 0 && i.is_multiple_of(CHECK_EVERY) && i < row.len() {
                // the next piece of a long row, counted before it is read
                work.tick_n((row.len() - i).min(CHECK_EVERY), "scc-dfs")?;
            }
            let mut child = None;
            let piece = &row[..row.len().min((i / CHECK_EVERY + 1) * CHECK_EVERY)];
            while i < piece.len() {
                let v = piece[i];
                i += 1;
                if index[v as usize] == UNSEEN {
                    child = Some(v);
                    break;
                } else if on_stack[v as usize] {
                    low[u as usize] = low[u as usize].min(index[v as usize]);
                }
            }
            if let Some(top) = call.last_mut() {
                top.1 = i as u32;
            }
            if let Some(v) = child {
                work.tick_n(g.out.row(v).len().min(CHECK_EVERY) + 1, "scc-dfs")?;
                index[v as usize] = next;
                low[v as usize] = next;
                next += 1;
                stack.push(v)?;
                on_stack[v as usize] = true;
                call.push((v, 0))?;
            } else if i < row.len() {
                // the piece ended, and the next turn counts the next one
            } else {
                call.pop();
                if let Some(&(parent, _)) = call.last() {
                    low[parent as usize] = low[parent as usize].min(low[u as usize]);
                }
                if low[u as usize] == index[u as usize] {
                    // u is the root of a component: pop it
                    while let Some(w) = stack.pop() {
                        on_stack[w as usize] = false;
                        root[w as usize] = u;
                        if w == u {
                            break;
                        }
                    }
                }
            }
        }
    }
    drop((index, low, on_stack, stack, call));
    number(n, |v| root[v], ctl)
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::*;

    fn a1() -> Graph {
        digraph(8, &[(0, 1), (1, 2), (2, 0), (2, 3), (3, 4), (4, 3), (5, 6)])
    }

    #[test]
    fn wcc_finds_three_and_h() {
        let c = wcc(&a1(), &Par::single(), &Control::unlimited()).unwrap();
        assert_eq!(c.count, 3);
        assert_eq!(c.comp, vec![0, 0, 0, 0, 0, 1, 1, 2]);
    }

    #[test]
    fn scc_splits_the_chain() {
        let c = scc(&a1(), &Control::unlimited()).unwrap();
        // {a b c}, {d e}, {f}, {g}, {h}
        assert_eq!(c.count, 5);
        assert_eq!(c.comp, vec![0, 0, 0, 1, 1, 2, 3, 4]);
    }

    /// Rows longer than one piece of CHECK_EVERY edges, scanned across piece boundaries
    /// both when a child ends a piece and when a piece holds no child.
    #[test]
    fn scc_scans_long_rows_in_pieces() {
        let m = 2 * CHECK_EVERY as u32 + 5;
        // node 0 reaches every other node and each links back: one component, with a
        // child found at every edge of the long row
        let edges: Vec<(u32, u32)> = (1..=m).flat_map(|v| [(0, v), (v, 0)]).collect();
        let c = scc(&digraph(m + 1, &edges), &Control::unlimited()).unwrap();
        assert_eq!(c.count, 1);
        // the last node links to every other node, all seen before it but node 5, which
        // links to it and so shares its component
        let hub = m;
        let mut edges: Vec<(u32, u32)> = (0..hub).map(|v| (hub, v)).collect();
        edges.push((5, hub));
        let c = scc(&digraph(m + 1, &edges), &Control::unlimited()).unwrap();
        assert_eq!(c.count, m);
        assert_eq!(c.comp[5], c.comp[hub as usize]);
        assert_eq!(c.comp[4], 4);
        assert_eq!(c.comp[6], 6);
    }

    #[test]
    fn wcc_matches_repeated_search_on_random_graphs() {
        let mut x = 99u64;
        let mut rnd = |m: u32| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 33) as u32 % m
        };
        for _ in 0..20 {
            let n = 60;
            let e: Vec<(u32, u32)> = (0..50).map(|_| (rnd(n), rnd(n))).collect();
            let g = digraph(n, &e);
            let one = wcc(&g, &Par::single(), &Control::unlimited()).unwrap();
            let four = wcc(&g, &Par::with_threads(4), &Control::unlimited()).unwrap();
            assert_eq!(one.comp, four.comp);
            // reference: repeated label sweeps
            let mut lab: Vec<u32> = (0..n).collect();
            loop {
                let mut changed = false;
                for &(a, b) in &e {
                    let m = lab[a as usize].min(lab[b as usize]);
                    if lab[a as usize] != m || lab[b as usize] != m {
                        lab[a as usize] = m;
                        lab[b as usize] = m;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            let reference = number(lab.len(), |v| lab[v], &Control::unlimited()).unwrap();
            assert_eq!(one.comp, reference.comp);
        }
    }

    #[test]
    fn scc_matches_reachability_on_random_graphs() {
        let mut x = 7u64;
        let mut rnd = |m: u32| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 33) as u32 % m
        };
        for _ in 0..20 {
            let n = 30u32;
            let e: Vec<(u32, u32)> = (0..45).map(|_| (rnd(n), rnd(n))).collect();
            let g = digraph(n, &e);
            let c = scc(&g, &Control::unlimited()).unwrap();
            // reach[a][b] by Floyd-Warshall
            let mut reach = vec![vec![false; n as usize]; n as usize];
            for i in 0..n as usize {
                reach[i][i] = true;
            }
            for &(a, b) in &e {
                reach[a as usize][b as usize] = true;
            }
            for k in 0..n as usize {
                for i in 0..n as usize {
                    for j in 0..n as usize {
                        if reach[i][k] && reach[k][j] {
                            reach[i][j] = true;
                        }
                    }
                }
            }
            for a in 0..n as usize {
                for b in 0..n as usize {
                    assert_eq!(
                        c.comp[a] == c.comp[b],
                        reach[a][b] && reach[b][a],
                        "nodes {a} and {b}"
                    );
                }
            }
        }
    }
}

//! Triangle counts and clustering coefficients (spec F14 §4).
//!
//! The graph is read as undirected and simple. Edges are oriented from the node of lower
//! degree to the one of higher degree (the forward algorithm), which bounds the work by
//! the arboricity of the graph. Each triangle is found once and counted for its three
//! nodes with atomic adds, which do not depend on the order.

use super::graph::{GraphView, try_for_each_simple_neighbour};
use super::memory::{Buffer, Growing, Work};
use super::{BLOCK, CHECK_EVERY, Control, Csr, Graph, Par, bad};
use crate::Result;
use std::sync::atomic::{AtomicU64, Ordering};

/// The number of triangles each node is on.
pub fn count(g: &Graph, par: &Par, ctl: &Control) -> Result<Vec<u32>> {
    count_view(g.as_view(), par, ctl)
}

/// Counts without the legacy 32-bit result limit.
pub fn count_u64(g: &Graph, par: &Par, ctl: &Control) -> Result<Vec<u64>> {
    count_u64_view(g.as_view(), par, ctl)
}

#[doc(hidden)]
pub fn count_u64_view(g: GraphView<'_>, par: &Par, ctl: &Control) -> Result<Vec<u64>> {
    let s = g.simple_view(Some(par), ctl)?;
    let counts = count_in_u64(&s, par, ctl)?;
    wide_counts(&counts, ctl)
}

fn wide_counts(counts: &[AtomicU64], ctl: &Control) -> Result<Vec<u64>> {
    let mut out = Buffer::<u64>::new("triangles-u64", counts.len(), ctl)?;
    let mut work = Work::new(ctl)?;
    for chunk in counts.chunks(CHECK_EVERY) {
        work.tick_n(chunk.len(), "triangles-u64")?;
        for c in chunk {
            out.push_within(c.load(Ordering::Relaxed));
        }
    }
    Ok(out.into_output())
}

/// Checked adapter for the existing 32-bit sparkles-core API.
#[doc(hidden)]
pub fn count_view(g: GraphView<'_>, par: &Par, ctl: &Control) -> Result<Vec<u32>> {
    let s = g.simple_view(Some(par), ctl)?;
    let counts = count_in_u64(&s, par, ctl)?;
    let out = checked_u32_counts(&counts, ctl)?;
    drop(counts);
    Ok(out)
}

fn checked_u32_counts(counts: &[AtomicU64], ctl: &Control) -> Result<Vec<u32>> {
    let mut out = Buffer::<u32>::new("triangles-u32", counts.len(), ctl)?;
    let mut work = Work::new(ctl)?;
    for chunk in counts.chunks(CHECK_EVERY) {
        work.tick_n(chunk.len(), "triangles-u32")?;
        for c in chunk {
            let v = u32::try_from(c.load(Ordering::Relaxed))
                .map_err(|_| bad("triangles", "triangle count exceeds u32::MAX"))?;
            out.push_within(v);
        }
    }
    Ok(out.into_output())
}

/// The first element is below the target. Gallop only on skewed tails.
#[inline]
fn advance(row: &[u32], other: usize, target: u32) -> usize {
    if row.len() <= other.saturating_mul(8) || row[1] >= target {
        return 1;
    }
    let mut end = 2;
    while end < row.len() && row[end] < target {
        end *= 2;
    }
    let start = end / 2 + 1;
    start + row[start..end.min(row.len())].partition_point(|&x| x < target)
}

fn count_in_u64(s: &Csr, par: &Par, ctl: &Control) -> Result<Buffer<AtomicU64>> {
    let n = s.n();
    let mut work = Work::new(ctl)?;
    // rank by (degree, index)
    let mut order = Buffer::collect("triangles-order", n, 0..n as u32, ctl)?;
    ctl.check()?;
    par.sort_by_key(&mut order, |&u| (s.deg(u), u));
    ctl.check()?;
    let mut rank = Buffer::<u32>::zeroed("triangles-rank", n, ctl)?;
    for (c, chunk) in order.chunks(CHECK_EVERY).enumerate() {
        work.tick_n(chunk.len(), "triangles-rank")?;
        for (i, &u) in chunk.iter().enumerate() {
            rank[u as usize] = (c * CHECK_EVERY + i) as u32;
        }
    }
    // the neighbours of higher rank, sorted by rank: half the stored edges
    let mut off = Buffer::<u64>::zeroed("triangles-offsets", n + 1, ctl)?;
    par.chunks_mut(&mut off[1..], BLOCK, |lo, counts| {
        let mut work = Work::new(ctl)?;
        for (j, count) in counts.iter_mut().enumerate() {
            let u = lo + j;
            work.tick("triangles-orient")?;
            for chunk in s.row(u as u32).chunks(CHECK_EVERY) {
                work.tick_n(chunk.len(), "triangles-orient")?;
                *count += chunk
                    .iter()
                    .filter(|&&v| rank[v as usize] > rank[u])
                    .count() as u64;
            }
        }
        Ok(())
    })?;
    let mut longest = 0;
    for u in 0..n {
        work.tick("triangles-orient")?;
        longest = longest.max(off[u + 1] as usize);
        let base = off[u];
        off[u + 1] += base;
    }
    let mut adj = Buffer::<u32>::zeroed("triangles-edges", off[n] as usize, ctl)?;
    par.rows_mut(&mut adj, &off, |lo, hi, dst| {
        let mut work = Work::new(ctl)?;
        for u in lo..hi {
            work.tick("triangles-orient")?;
            let start = (off[u] - off[lo]) as usize;
            let mut end = start;
            for chunk in s.row(u as u32).chunks(CHECK_EVERY) {
                work.tick_n(chunk.len(), "triangles-orient")?;
                for &v in chunk {
                    let rv = rank[v as usize];
                    if rv > rank[u] {
                        dst[end] = rv;
                        end += 1;
                    }
                }
            }
            dst[start..end].sort_unstable();
        }
        Ok(())
    })?;
    // work in rank space: node r has the neighbours up[r]
    let tri_buffer = Buffer::collect(
        "triangles-counts",
        n,
        (0..n).map(|_| AtomicU64::new(0)),
        ctl,
    )?;
    // the hot loops index plain slices
    let (order_s, adj_s, off_s, tri): (&[u32], &[u32], &[u64], &[AtomicU64]) =
        (&order, &adj, &off, &tri_buffer);
    let up = |r: u32| -> &[u32] {
        let u = order_s[r as usize] as usize;
        &adj_s[off_s[u] as usize..off_s[u + 1] as usize]
    };
    par.blocks(n, BLOCK / 4, |lo, hi| {
        let mut work = Work::new(ctl)?;
        // the common elements of a and b, each counted for r, q and itself
        let merge = |r: u32, q: u32, a: &[u32], b: &[u32]| {
            let (mut i, mut j) = (0, 0);
            let mut found = 0u64;
            while i < a.len() && j < b.len() {
                match a[i].cmp(&b[j]) {
                    std::cmp::Ordering::Less => i += advance(&a[i..], b.len() - j, b[j]),
                    std::cmp::Ordering::Greater => j += advance(&b[j..], a.len() - i, a[i]),
                    std::cmp::Ordering::Equal => {
                        let t = a[i];
                        tri[order_s[t as usize] as usize].fetch_add(1, Ordering::Relaxed);
                        found += 1;
                        i += 1;
                        j += 1;
                    }
                }
            }
            if found > 0 {
                tri[order_s[r as usize] as usize].fetch_add(found, Ordering::Relaxed);
                tri[order_s[q as usize] as usize].fetch_add(found, Ordering::Relaxed);
            }
        };
        for r in lo as u32..hi as u32 {
            let a = up(r);
            // each merge takes at most a.len() + longest steps
            let bound = a
                .len()
                .saturating_mul(a.len().saturating_add(longest))
                .saturating_add(1);
            if bound <= CHECK_EVERY {
                // the merges of a node this small stay within one interval: they are
                // counted together by their bound before they start
                work.tick_n(bound, "triangles-node")?;
                for (p, &q) in a.iter().enumerate() {
                    merge(r, q, &a[p + 1..], up(q));
                }
            } else {
                large(&mut work, r, a, &up, &merge)?;
            }
        }
        Ok(())
    })?;
    drop((order, rank, off, adj));
    Ok(tri_buffer)
}

/// The merges of a node whose merges can pass one polling interval: each merge is
/// counted before it starts. Out of line, so the loop over small nodes stays compact.
#[inline(never)]
fn large<'a>(
    work: &mut Work,
    r: u32,
    a: &[u32],
    up: &impl Fn(u32) -> &'a [u32],
    merge: &impl Fn(u32, u32, &[u32], &[u32]),
) -> Result<()> {
    work.tick_n(a.len() + 1, "triangles-node")?;
    for (p, &q) in a.iter().enumerate() {
        let tail = &a[p + 1..];
        let b = up(q);
        work.tick_n(tail.len() + b.len(), "triangles-intersect")?;
        merge(r, q, tail, b);
    }
    Ok(())
}

pub struct Clustering {
    pub coefficient: Vec<f64>,
    pub triangles: Vec<u32>,
}

/// Clustering with wide per-node triangle counts.
pub struct WideClustering {
    pub coefficient: Vec<f64>,
    pub triangles: Vec<u64>,
}

/// The local clustering coefficient of each node: the triangles on it over the pairs of
/// its neighbours.
pub fn clustering(g: &Graph, par: &Par, ctl: &Control) -> Result<Clustering> {
    clustering_view(g.as_view(), par, ctl)
}

#[doc(hidden)]
pub fn clustering_view(g: GraphView<'_>, par: &Par, ctl: &Control) -> Result<Clustering> {
    let (coefficient, triangles) = clustering_with(g, par, ctl, checked_u32_counts)?;
    Ok(Clustering {
        coefficient,
        triangles,
    })
}

/// Clustering without the legacy 32-bit result limit.
pub fn clustering_u64(g: &Graph, par: &Par, ctl: &Control) -> Result<WideClustering> {
    clustering_u64_view(g.as_view(), par, ctl)
}

#[doc(hidden)]
pub fn clustering_u64_view(g: GraphView<'_>, par: &Par, ctl: &Control) -> Result<WideClustering> {
    let (coefficient, triangles) = clustering_with(g, par, ctl, wide_counts)?;
    Ok(WideClustering {
        coefficient,
        triangles,
    })
}

fn clustering_with<T>(
    g: GraphView<'_>,
    par: &Par,
    ctl: &Control,
    convert: fn(&[AtomicU64], &Control) -> Result<Vec<T>>,
) -> Result<(Vec<f64>, Vec<T>)> {
    let s = g.simple_view(Some(par), ctl)?;
    let counts = count_in_u64(&s, par, ctl)?;
    let triangles = convert(&counts, ctl)?;
    let mut coefficient = Buffer::new("clustering-output", s.n(), ctl)?;
    let mut work = Work::new(ctl)?;
    for u in 0..s.n() as u32 {
        work.tick("clustering-output")?;
        let d = s.deg(u) as f64;
        coefficient.push(if d < 2.0 {
            0.0
        } else {
            2.0 * counts[u as usize].load(Ordering::Relaxed) as f64 / (d * (d - 1.0))
        })?;
    }
    drop(counts);
    Ok((coefficient.into_output(), triangles))
}

/// Out-of-line polling loop for directed triangle merges whose node exceeds one interval.
#[inline(never)]
fn large_directed<'a>(
    work: &mut Work,
    r: u32,
    a: &[u32],
    ma: &[u8],
    up: &impl Fn(u32) -> (&'a [u32], &'a [u8]),
    merge: &impl Fn(u32, u32, u8, &[u32], &[u8], &[u32], &[u8]) -> u64,
) -> Result<u64> {
    work.tick_n(a.len() + 1, "clustering-node")?;
    let mut r_acc = 0u64;
    for (p, &q) in a.iter().enumerate() {
        let tail = &a[p + 1..];
        let mtail = &ma[p + 1..];
        let (b, mb) = up(q);
        work.tick_n(tail.len() + b.len(), "clustering-intersect")?;
        r_acc += merge(r, q, ma[p], tail, mtail, b, mb);
    }
    Ok(r_acc)
}

/// The local clustering coefficient as LDBC Graphalytics defines it: the neighbourhood of
/// a node is its in- and out-neighbours, and the coefficient is the number of directed
/// edges among them over the number of ordered pairs of them.
///
/// Triangles of the undirected simple projection are enumerated once using the degree-rank
/// orientation. Each oriented edge carries its direction multiplicity (`1` or `2`, counting
/// parallel edges in the same direction once), so every triangle `{r, q, t}` contributes
/// each opposite pair's directed arc count directly without scanning neighbour rows.
pub fn clustering_graphalytics(g: &Graph, par: &Par, ctl: &Control) -> Result<Vec<f64>> {
    clustering_graphalytics_view(g.as_view(), par, ctl)
}

#[doc(hidden)]
pub fn clustering_graphalytics_view(
    g: GraphView<'_>,
    par: &Par,
    ctl: &Control,
) -> Result<Vec<f64>> {
    let n = g.n();
    if n == 0 {
        return Ok(Vec::new());
    }
    let incoming = g.inn_parallel(ctl, Some(par))?;
    let inn = &*incoming;
    let mut work = Work::new(ctl)?;

    // Pass 1: unique undirected simple degree per vertex.
    let mut deg = Buffer::<u32>::zeroed("clustering-degrees", n, ctl)?;
    let mut total_undirected = 0usize;
    if g.symmetric {
        for u in 0..n as u32 {
            let row = g.out.row(u);
            work.tick("clustering-neighbours")?;
            let mut d = 0u32;
            let mut last = u32::MAX;
            for chunk in row.chunks(CHECK_EVERY) {
                work.tick_n(chunk.len(), "clustering-neighbours")?;
                for &v in chunk {
                    if v != u && v != last {
                        d += 1;
                        last = v;
                    }
                }
            }
            deg[u as usize] = d;
            total_undirected += d as usize;
        }
    } else {
        for u in 0..n as u32 {
            let (o, r) = (g.out.row(u), inn.row(u));
            let mut d = 0u32;
            try_for_each_simple_neighbour(u, o, r, &mut work, "clustering-neighbours", |_, _| {
                d += 1;
                Ok(())
            })?;
            deg[u as usize] = d;
            total_undirected += d as usize;
        }
    }

    // Pass 2: rank by (simple degree, index).
    let mut order = Buffer::collect("clustering-order", n, 0..n as u32, ctl)?;
    ctl.check()?;
    order.sort_unstable_by_key(|&u| (deg[u as usize], u));
    ctl.check()?;
    let mut rank = Buffer::<u32>::zeroed("clustering-rank", n, ctl)?;
    for (c, chunk) in order.chunks(CHECK_EVERY).enumerate() {
        work.tick_n(chunk.len(), "clustering-rank")?;
        for (i, &u) in chunk.iter().enumerate() {
            rank[u as usize] = (c * CHECK_EVERY + i) as u32;
        }
    }

    // Pass 3: orient simple edges from lower rank to higher rank, retaining direction
    // multiplicity (1 or 2) for directed graphs.
    let oriented_edges = total_undirected / 2;
    let mut off = Buffer::<u64>::zeroed("clustering-offsets", n + 1, ctl)?;
    let mut adj = Buffer::<u32>::new("clustering-edges", oriented_edges, ctl)?;
    let mut longest = 0usize;
    let mut mult = if g.symmetric {
        for u in 0..n as u32 {
            let start = adj.len();
            let row = g.out.row(u);
            work.tick("clustering-orient")?;
            let ru = rank[u as usize];
            let mut last = u32::MAX;
            for chunk in row.chunks(CHECK_EVERY) {
                work.tick_n(chunk.len(), "clustering-orient")?;
                for &v in chunk {
                    if v != u && v != last {
                        last = v;
                        let rv = rank[v as usize];
                        if rv > ru {
                            adj.push(rv)?;
                        }
                    }
                }
            }
            adj[start..].sort_unstable();
            longest = longest.max(adj.len() - start);
            off[u as usize + 1] = adj.len() as u64;
        }
        None
    } else {
        let mut mult = Buffer::<u8>::new("clustering-mult", oriented_edges, ctl)?;
        let mut pairs: Growing<(u32, u8)> = Growing::new("clustering-orient-row", ctl)?;
        for u in 0..n as u32 {
            let start = adj.len();
            let (o, r) = (g.out.row(u), inn.row(u));
            let ru = rank[u as usize];
            pairs.clear();
            try_for_each_simple_neighbour(u, o, r, &mut work, "clustering-orient", |v, m| {
                let rv = rank[v as usize];
                if rv > ru {
                    pairs.push((rv, m))?;
                }
                Ok(())
            })?;
            pairs.sort_unstable_by_key(|&(rv, _)| rv);
            for chunk in pairs.chunks(CHECK_EVERY) {
                work.tick_n(chunk.len(), "clustering-orient")?;
                for &(rv, m) in chunk {
                    adj.push(rv)?;
                    mult.push(m)?;
                }
            }
            longest = longest.max(adj.len() - start);
            off[u as usize + 1] = adj.len() as u64;
        }
        Some(mult)
    };
    drop((rank, incoming));

    // Pass 4: degree-oriented triangle enumeration accumulating directed arcs per centre.
    let dir_tri = Buffer::collect(
        "clustering-counts",
        n,
        (0..n).map(|_| AtomicU64::new(0)),
        ctl,
    )?;
    let (order_s, adj_s, off_s, tri): (&[u32], &[u32], &[u64], &[AtomicU64]) =
        (&order, &adj, &off, &dir_tri);

    if let Some(mult_buf) = mult.as_deref() {
        let up = |r: u32| -> (&[u32], &[u8]) {
            let u = order_s[r as usize] as usize;
            let range = off_s[u] as usize..off_s[u + 1] as usize;
            (&adj_s[range.clone()], &mult_buf[range])
        };
        par.blocks(n, BLOCK / 4, |lo, hi| {
            let mut work = Work::new(ctl)?;
            let merge =
                |_: u32, q: u32, m_rq: u8, a: &[u32], ma: &[u8], b: &[u32], mb: &[u8]| -> u64 {
                    let (mut i, mut j) = (0, 0);
                    let mut r_acc = 0u64;
                    let mut q_acc = 0u64;
                    while i < a.len() && j < b.len() {
                        match a[i].cmp(&b[j]) {
                            std::cmp::Ordering::Less => i += 1,
                            std::cmp::Ordering::Greater => j += 1,
                            std::cmp::Ordering::Equal => {
                                let t = a[i];
                                r_acc += mb[j] as u64;
                                q_acc += ma[i] as u64;
                                tri[order_s[t as usize] as usize]
                                    .fetch_add(m_rq as u64, Ordering::Relaxed);
                                i += 1;
                                j += 1;
                            }
                        }
                    }
                    if q_acc > 0 {
                        tri[order_s[q as usize] as usize].fetch_add(q_acc, Ordering::Relaxed);
                    }
                    r_acc
                };
            for r in lo as u32..hi as u32 {
                let (a, ma) = up(r);
                let bound = a
                    .len()
                    .saturating_mul(a.len().saturating_add(longest))
                    .saturating_add(1);
                let r_acc = if bound <= CHECK_EVERY {
                    work.tick_n(bound, "clustering-node")?;
                    let mut acc = 0u64;
                    for (p, &q) in a.iter().enumerate() {
                        let (b, mb) = up(q);
                        acc += merge(r, q, ma[p], &a[p + 1..], &ma[p + 1..], b, mb);
                    }
                    acc
                } else {
                    large_directed(&mut work, r, a, ma, &up, &merge)?
                };
                if r_acc > 0 {
                    tri[order_s[r as usize] as usize].fetch_add(r_acc, Ordering::Relaxed);
                }
            }
            Ok(())
        })?;
    } else {
        // Symmetric graph: every undirected edge is reciprocal (multiplicity 2).
        let up = |r: u32| -> &[u32] {
            let u = order_s[r as usize] as usize;
            &adj_s[off_s[u] as usize..off_s[u + 1] as usize]
        };
        par.blocks(n, BLOCK / 4, |lo, hi| {
            let mut work = Work::new(ctl)?;
            let merge = |r: u32, q: u32, a: &[u32], b: &[u32]| {
                let (mut i, mut j) = (0, 0);
                let mut found = 0u64;
                while i < a.len() && j < b.len() {
                    match a[i].cmp(&b[j]) {
                        std::cmp::Ordering::Less => i += 1,
                        std::cmp::Ordering::Greater => j += 1,
                        std::cmp::Ordering::Equal => {
                            let t = a[i];
                            tri[order_s[t as usize] as usize].fetch_add(2, Ordering::Relaxed);
                            found += 2;
                            i += 1;
                            j += 1;
                        }
                    }
                }
                if found > 0 {
                    tri[order_s[r as usize] as usize].fetch_add(found, Ordering::Relaxed);
                    tri[order_s[q as usize] as usize].fetch_add(found, Ordering::Relaxed);
                }
            };
            for r in lo as u32..hi as u32 {
                let a = up(r);
                let bound = a
                    .len()
                    .saturating_mul(a.len().saturating_add(longest))
                    .saturating_add(1);
                if bound <= CHECK_EVERY {
                    work.tick_n(bound, "clustering-node")?;
                    for (p, &q) in a.iter().enumerate() {
                        merge(r, q, &a[p + 1..], up(q));
                    }
                } else {
                    large(&mut work, r, a, &up, &merge)?;
                }
            }
            Ok(())
        })?;
    }

    drop((order, off, adj));
    mult.take();
    let mut out = Buffer::<f64>::new("clustering-output", n, ctl)?;
    for u in 0..n {
        work.tick("clustering-output")?;
        let d = deg[u] as f64;
        out.push_within(if d < 2.0 {
            0.0
        } else {
            dir_tri[u].load(Ordering::Relaxed) as f64 / (d * (d - 1.0))
        });
    }
    drop(dir_tri);
    Ok(out.into_output())
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::*;

    #[test]
    fn checked_u32_counts_rejects_overflow_instead_of_wrapping() {
        let ok_in = [
            AtomicU64::new(0),
            AtomicU64::new(1),
            AtomicU64::new(u32::MAX as u64),
        ];
        let ok = checked_u32_counts(&ok_in, &Control::unlimited()).unwrap();
        assert_eq!(ok, vec![0, 1, u32::MAX]);
        let bad_in = [AtomicU64::new(0), AtomicU64::new(u32::MAX as u64 + 1)];
        let ctl = Control::unlimited();
        assert_eq!(wide_counts(&bad_in, &ctl).unwrap(), [0, 1 << 32]);
        let err = checked_u32_counts(&bad_in, &Control::unlimited()).unwrap_err();
        assert!(err.to_string().contains("u32::MAX"), "{err}");
    }

    #[test]
    fn scratch_triangle_counters_release_their_memory_charge() {
        let g = ugraph(100, &[]);
        let make_ctl = |budget: u64| {
            Control::new(
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                None,
                budget,
            )
        };

        // Graphalytics clustering returns only the 100 * 8 = 800-byte coefficient vector;
        // its 800-byte scratch AtomicU64 counter buffer must be released before return.
        let ctl = make_ctl(10_000);
        let _lcc = clustering_graphalytics(&g, &Par::single(), &ctl).unwrap();
        assert_eq!(10_000 - ctl.remaining(), 800);

        let legacy = Control::unlimited();
        let old: Vec<u32> = count(&g, &Par::single(), &legacy).unwrap();
        let Clustering {
            triangles,
            coefficient,
        } = clustering(&g, &Par::single(), &legacy).unwrap();
        let wide = clustering_u64(&g, &Par::single(), &legacy).unwrap();
        assert_eq!(old, triangles);
        assert_eq!(
            wide.triangles,
            old.into_iter().map(u64::from).collect::<Vec<_>>()
        );
        assert_eq!(coefficient, wide.coefficient);

        // The symmetric simple CSR is borrowed. Only the 800-byte counts
        // remain charged after releasing the 800-byte atomic scratch.
        let ctl = make_ctl(10_000);
        let _t: Vec<u64> = count_u64(&g, &Par::single(), &ctl).unwrap();
        assert_eq!(10_000 - ctl.remaining(), 800);

        // Clustering retains the counts and the coefficients.
        let ctl = make_ctl(10_000);
        let _c = clustering_u64(&g, &Par::single(), &ctl).unwrap();
        assert_eq!(10_000 - ctl.remaining(), 800 + 800);

        // Two clustering calls sharing a 5,500-byte budget both succeed once the first
        // call releases its 800-byte scratch counter charge.
        let ctl = make_ctl(5_500);
        let _c1 = clustering(&g, &Par::single(), &ctl).unwrap();
        let _c2 = clustering(&g, &Par::single(), &ctl).unwrap();

        // A conversion error in `checked_u32_counts` must also release its charge.
        let ctl = make_ctl(1_000);
        let overflow = [AtomicU64::new(u32::MAX as u64 + 1)];
        assert!(checked_u32_counts(&overflow, &ctl).is_err());
        assert_eq!(ctl.remaining(), 1_000);
    }

    #[test]
    fn triangle_and_tail() {
        let g = ugraph(5, &[(0, 1), (1, 2), (2, 0), (2, 3), (3, 4)]);
        let t = count(&g, &Par::single(), &Control::unlimited()).unwrap();
        assert_eq!(t, vec![1, 1, 1, 0, 0]);
        let c = clustering(&g, &Par::single(), &Control::unlimited()).unwrap();
        assert_eq!(c.coefficient[0], 1.0);
        assert!((c.coefficient[2] - 1.0 / 3.0).abs() < 1e-12);
        assert_eq!(c.coefficient[4], 0.0);
    }

    #[test]
    fn matches_triple_loop() {
        let mut x = 3u64;
        let mut rnd = |m: u32| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 33) as u32 % m
        };
        for _ in 0..20 {
            let n = 30u32;
            let e: Vec<(u32, u32)> = (0..120).map(|_| (rnd(n), rnd(n))).collect();
            let g = ugraph(n, &e);
            let mut adj = vec![vec![false; n as usize]; n as usize];
            for &(a, b) in &e {
                if a != b {
                    adj[a as usize][b as usize] = true;
                    adj[b as usize][a as usize] = true;
                }
            }
            let mut want = vec![0u32; n as usize];
            for a in 0..n as usize {
                for b in a + 1..n as usize {
                    for c in b + 1..n as usize {
                        if adj[a][b] && adj[b][c] && adj[a][c] {
                            want[a] += 1;
                            want[b] += 1;
                            want[c] += 1;
                        }
                    }
                }
            }
            assert_eq!(
                count(&g, &Par::single(), &Control::unlimited()).unwrap(),
                want
            );
            assert_eq!(
                count(&g, &Par::with_threads(3), &Control::unlimited()).unwrap(),
                want
            );
        }
    }

    #[test]
    fn graphalytics_lcc_on_an_undirected_triangle() {
        let g = ugraph(3, &[(0, 1), (1, 2), (2, 0)]);
        let c = clustering_graphalytics(&g, &Par::single(), &Control::unlimited()).unwrap();
        assert_eq!(c, vec![1.0, 1.0, 1.0]);
    }

    /// Reference LDBC Graphalytics LCC directly from the definition.
    fn reference_graphalytics_lcc(g: &Graph) -> Vec<f64> {
        let n = g.n();
        let view = g.as_view();
        let inn = view.inn(&Control::unlimited()).unwrap();
        let mut out = vec![0.0; n];
        for v in 0..n as u32 {
            let mut nb: Vec<u32> = view
                .out
                .row(v)
                .iter()
                .chain(inn.row(v))
                .copied()
                .filter(|&u| u != v)
                .collect();
            nb.sort_unstable();
            nb.dedup();
            let d = nb.len();
            if d < 2 {
                continue;
            }
            let mut edges = 0u64;
            for &u in &nb {
                let mut last = u32::MAX;
                for &w in view.out.row(u) {
                    if w != last && w != u && nb.binary_search(&w).is_ok() {
                        edges += 1;
                    }
                    last = w;
                }
            }
            out[v as usize] = edges as f64 / (d as f64 * (d as f64 - 1.0));
        }
        out
    }

    #[test]
    fn graphalytics_lcc_matches_reference_with_parallel_reciprocal_and_self_edges() {
        let mut x = 17u64;
        let mut rnd = |m: u32| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 33) as u32 % m
        };
        for round in 0..25 {
            let n = 28u32;
            let mut e: Vec<(u32, u32)> = (0..180).map(|_| (rnd(n), rnd(n))).collect();
            // Inject explicit self-loops, parallel edges, and reciprocal pairs.
            e.push((0, 0));
            e.push((1, 2));
            e.push((1, 2));
            e.push((2, 1));
            e.push((2, 3));
            e.push((1, 3));
            let g = if round % 5 == 0 {
                ugraph(n, &e)
            } else {
                digraph(n, &e)
            };
            let want = reference_graphalytics_lcc(&g);
            let got1 = clustering_graphalytics(&g, &Par::single(), &Control::unlimited()).unwrap();
            let got3 =
                clustering_graphalytics(&g, &Par::with_threads(3), &Control::unlimited()).unwrap();
            assert_eq!(got1, want, "round {round} single-thread mismatch");
            assert_eq!(got3, want, "round {round} multi-thread mismatch");
        }
    }

    #[test]
    fn graphalytics_lcc_4096_spoke_wheel_exact_and_fast() {
        // Hub 0 with D=4,096 outgoing spokes and a directed ring on the D leaves.
        // The naive neighbour-row scan does D^2 = 16,777,216 leaf-to-hub inspections;
        // degree-oriented traversal bounds every leaf's forward list to <= 3 edges.
        let spokes = 4096u32;
        let n = spokes + 1;
        let mut edges = Vec::with_capacity(2 * spokes as usize);
        for i in 1..=spokes {
            edges.push((0, i));
            let next = if i == spokes { 1 } else { i + 1 };
            edges.push((i, next));
        }
        let g = digraph(n, &edges);
        let t0 = std::time::Instant::now();
        let got = clustering_graphalytics(&g, &Par::single(), &Control::unlimited()).unwrap();
        let elapsed = t0.elapsed();
        assert_eq!(got.len(), n as usize);
        let want_hub = spokes as f64 / (spokes as f64 * (spokes as f64 - 1.0));
        let want_leaf = 2.0 / 6.0;
        assert_eq!(got[0], want_hub);
        for (i, &v) in got.iter().enumerate().skip(1) {
            assert_eq!(v, want_leaf, "leaf {i}");
        }
        // Even in debug builds, degree-oriented traversal over 4,096 spokes finishes
        // well under a second.
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "4096-spoke wheel took {elapsed:?}"
        );
    }
}

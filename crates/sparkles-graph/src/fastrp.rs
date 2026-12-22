//! FastRP node embeddings by very sparse random projection (spec F14 §4; Chen et al.,
//! CIKM 2019).
//!
//! Every node starts with a random vector whose entries are `+√3`, `-√3` or 0 with
//! probabilities 1/6, 1/6 and 2/3, drawn from a generator seeded by the run's seed and the
//! node, so the vector does not depend on the number of threads. Round `k` replaces each
//! node's vector with the weighted mean of its neighbours' vectors from round `k - 1`.
//!
//! The parameters mean what they do in Neo4j GDS. The length of `iterationWeights` is the
//! number of propagations, and `iterationWeights[i]` weights round `i + 1`. The random
//! vectors are round 0, and `nodeSelfInfluence` is its weight, so it behaves like an
//! iteration weight for a 0th iteration. The embedding is the sum of the L2-normalized
//! rounds, each times its weight, normalized once more.

use super::memory::{Buffer, Work};
use super::{BLOCK, Control, Graph, Par, Rng, bad};
use crate::Result;

#[derive(Clone, Debug)]
pub struct Params {
    pub dimension: usize,
    /// the weight of round 1, 2, ...: one propagation for each entry
    pub iteration_weights: Vec<f64>,
    /// the weight of round 0, the random vectors themselves
    pub node_self_influence: f64,
    /// the random vector of a node is scaled by its degree to this power
    pub normalization_strength: f64,
    pub seed: u64,
}

impl Default for Params {
    fn default() -> Params {
        Params {
            dimension: 128,
            iteration_weights: vec![0.0, 1.0, 1.0],
            node_self_influence: 0.0,
            normalization_strength: 0.0,
            seed: 0,
        }
    }
}

fn normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    if norm > 0.0 {
        let inv = (1.0 / norm) as f32;
        for x in v {
            *x *= inv;
        }
    }
}

fn accumulate(dest: &mut [f32], row: &[f32], weight: f64) {
    let norm = row.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    let inv = (norm > 0.0).then(|| (1.0 / norm) as f32);
    for (s, &x) in dest.iter_mut().zip(row) {
        *s += inv.map_or(x, |inv| x * inv) * weight as f32;
    }
}

/// The embeddings, `dimension` values for each node, in node order.
pub fn run(g: &Graph, p: &Params, par: &Par, ctl: &Control) -> Result<Vec<f32>> {
    run_view(g.as_view(), p, par, ctl)
}

#[doc(hidden)]
pub fn run_view(
    g: super::graph::GraphView<'_>,
    p: &Params,
    par: &Par,
    ctl: &Control,
) -> Result<Vec<f32>> {
    let d = p.dimension;
    if d == 0 {
        return Err(bad("fastRP", "dimension must be above 0"));
    }
    if p.node_self_influence == 0.0 && p.iteration_weights.iter().all(|w| *w == 0.0) {
        return Err(bad(
            "fastRP",
            "iterationWeights must have a non-zero weight unless nodeSelfInfluence is not zero",
        ));
    }
    if d > crate::MAX_VECTOR_DIM {
        return Err(bad(
            "fastRP",
            format!("dimension must be at most {}", crate::MAX_VECTOR_DIM),
        ));
    }
    let n = g.n();
    let len = n
        .checked_mul(d)
        .filter(|len| len.checked_mul(std::mem::size_of::<f32>() * 3).is_some())
        .ok_or_else(|| bad("fastRP", "the embeddings of this graph are too large"))?;
    // Allocate the sum only when a contributing round needs it.
    let sqrt_s = 3f32.sqrt();
    let mut prev = Buffer::<f32>::zeroed("fastrp-round", len, ctl)?;
    // one polling unit per 128 values of a vector, so a node of a wide embedding counts
    // for more than one of a narrow embedding
    let units = d.div_ceil(128);
    let block = (BLOCK / 8).max(1) * d;
    let mut weight = p.node_self_influence;
    let mut weights = &p.iteration_weights[..];
    if weight == 0.0 && p.normalization_strength == 0.0 && !weights.is_empty() {
        // Each pair of bits encodes 0, +sqrt(3) or -sqrt(3). Keep the
        // generator order and the f32 product and sum order of the dense path.
        let stride = d.div_ceil(4);
        let mut codes = Buffer::<u8>::zeroed("fastrp-ternary", n * stride, ctl)?;
        par.chunks_mut(&mut codes, (BLOCK / 8).max(1) * stride, |lo, chunk| {
            let mut work = Work::new(ctl)?;
            for (i, row) in chunk.chunks_mut(stride).enumerate() {
                work.tick_n(units, "fastrp-initialize")?;
                let mut rng = Rng::for_item(p.seed, (lo / stride + i) as u64);
                for j in 0..d {
                    let r = rng.next_f64();
                    let code = if r < 1.0 / 6.0 {
                        1
                    } else if r < 1.0 / 3.0 {
                        2
                    } else {
                        0
                    };
                    row[j / 4] |= code << (2 * (j % 4));
                }
            }
            Ok(())
        })?;
        par.chunks_mut(&mut prev, block, |lo, chunk| {
            let mut work = Work::new(ctl)?;
            for (i, dest) in chunk.chunks_mut(d).enumerate() {
                let u = (lo / d + i) as u32;
                let (row, w) = (g.out.row(u), g.out.wrow(u));
                work.tick_n(units, "fastrp-propagate")?;
                let total = w.map_or(row.len() as f64, |w| w.iter().map(|&x| x as f64).sum());
                if total <= 0.0 {
                    continue;
                }
                for (j, &x) in row.iter().enumerate() {
                    work.tick_n(units, "fastrp-propagate")?;
                    let share = (w.map_or(1.0, |w| w[j] as f64) / total) as f32;
                    let table = [0.0 * share, sqrt_s * share, -sqrt_s * share, 0.0];
                    let start = x as usize * stride;
                    for (out, &byte) in dest.chunks_mut(4).zip(&codes[start..start + stride]) {
                        for (k, lane) in out.iter_mut().enumerate() {
                            *lane += table[((byte >> (k * 2)) & 3) as usize];
                        }
                    }
                }
            }
            Ok(())
        })?;
        weight = weights[0];
        weights = &weights[1..];
    } else {
        par.chunks_mut(&mut prev, (BLOCK / 8).max(1) * d, |lo, chunk| {
            let mut work = Work::new(ctl)?;
            for (i, v) in chunk.chunks_mut(d).enumerate() {
                work.tick_n(units, "fastrp-initialize")?;
                let u = lo / d + i;
                let mut rng = Rng::for_item(p.seed, u as u64);
                for x in v.iter_mut() {
                    let r = rng.next_f64();
                    *x = if r < 1.0 / 6.0 {
                        sqrt_s
                    } else if r < 1.0 / 3.0 {
                        -sqrt_s
                    } else {
                        0.0
                    };
                }
                if p.normalization_strength != 0.0 {
                    let deg = (g.out.deg(u as u32) as f64).max(1.0);
                    let scale = deg.powf(p.normalization_strength) as f32;
                    for x in v.iter_mut() {
                        *x *= scale;
                    }
                }
            }
            Ok(())
        })?;
    }
    // Keep unnormalized rows for propagation. A zero-weight prefix can
    // ping-pong between two buffers. For the last round, accumulate into
    // the spare buffer with just one temporary row per worker.
    let mut sum = None;
    let mut spare = Buffer::<f32>::zeroed("fastrp-next", len, ctl)?;
    for (round, &next_weight) in weights.iter().enumerate() {
        ctl.check()?;
        let propagate = |u: u32, v: &mut [f32], work: &mut Work<'_>| -> Result<()> {
            v.fill(0.0);
            let (row, w) = (g.out.row(u), g.out.wrow(u));
            work.tick_n(units, "fastrp-propagate")?;
            let total: f64 = match w {
                Some(w) => w.iter().map(|&x| x as f64).sum(),
                None => row.len() as f64,
            };
            if total <= 0.0 {
                return Ok(());
            }
            for (k, &x) in row.iter().enumerate() {
                work.tick_n(units, "fastrp-propagate")?;
                let share = (w.map_or(1.0, |w| w[k] as f64) / total) as f32;
                let src = &prev[x as usize * d..(x as usize + 1) * d];
                let (dst, tail) = v.as_chunks_mut::<16>();
                let (src, rest) = src.as_chunks::<16>();
                for (a, b) in dst.iter_mut().zip(src) {
                    for j in 0..16 {
                        a[j] += b[j] * share;
                    }
                }
                for (a, b) in tail.iter_mut().zip(rest) {
                    *a += b * share;
                }
            }
            Ok(())
        };
        if round + 1 == weights.len() {
            let mut result = sum.take().unwrap_or(spare);
            par.chunks_mut(&mut result, block, |lo, chunk| {
                let mut work = Work::new(ctl)?;
                let mut scratch = Buffer::<f32>::zeroed("fastrp-final-row", d, ctl)?;
                for (i, dest) in chunk.chunks_mut(d).enumerate() {
                    let u = lo / d + i;
                    if weight != 0.0 {
                        work.tick_n(units, "fastrp-add")?;
                        accumulate(dest, &prev[u * d..(u + 1) * d], weight);
                    }
                    propagate(u as u32, &mut scratch, &mut work)?;
                    if next_weight != 0.0 {
                        work.tick_n(units, "fastrp-add")?;
                        accumulate(dest, &scratch, next_weight);
                    }
                    work.tick_n(units, "fastrp-normalize")?;
                    normalize(dest);
                }
                Ok(())
            })?;
            return Ok(result.into_output());
        }
        if weight != 0.0 {
            if sum.is_none() {
                sum = Some(Buffer::<f32>::zeroed("fastrp-sum", len, ctl)?);
            }
            let dest = sum.as_mut().unwrap();
            par.chunks_mut(dest, block, |lo, chunk| {
                let mut work = Work::new(ctl)?;
                for (i, v) in chunk.chunks_mut(d).enumerate() {
                    work.tick_n(units, "fastrp-add")?;
                    let at = lo + i * d;
                    accumulate(v, &prev[at..at + d], weight);
                }
                Ok(())
            })?;
        }
        par.chunks_mut(&mut spare, block, |lo, chunk| {
            let mut work = Work::new(ctl)?;
            for (i, v) in chunk.chunks_mut(d).enumerate() {
                propagate((lo / d + i) as u32, v, &mut work)?;
            }
            Ok(())
        })?;
        std::mem::swap(&mut prev, &mut spare);
        // The old input becomes a clean destination only for the final sum.
        if round + 2 == weights.len() && sum.is_none() {
            for chunk in spare.chunks_mut(crate::CHECK_EVERY) {
                ctl.check()?;
                chunk.fill(0.0);
            }
        }
        weight = next_weight;
    }
    // Only one contributing round remains.
    let mut sum = spare;
    par.chunks_mut(&mut sum, block, |lo, chunk| {
        let mut work = Work::new(ctl)?;
        for (i, v) in chunk.chunks_mut(d).enumerate() {
            work.tick_n(units, "fastrp-add")?;
            let at = lo + i * d;
            accumulate(v, &prev[at..at + d], weight);
        }
        Ok(())
    })?;
    par.chunks_mut(&mut sum, (BLOCK / 8).max(1) * d, |_, chunk| {
        let mut work = Work::new(ctl)?;
        for v in chunk.chunks_mut(d) {
            work.tick_n(units, "fastrp-normalize")?;
            normalize(v);
        }
        Ok(())
    })?;
    Ok(sum.into_output())
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::*;

    fn cosine(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(x, y)| x * y).sum()
    }

    fn two_cliques() -> Graph {
        let mut e = Vec::new();
        for a in 0..6u32 {
            for b in a + 1..6 {
                e.push((a, b));
                e.push((a + 6, b + 6));
            }
        }
        e.push((5, 6));
        ugraph(12, &e)
    }

    #[test]
    fn packed_first_round_is_bit_exact_at_dimension_boundaries() {
        let g = two_cliques();
        for dimension in [1, 3, 4, 15, 16, 17, 129] {
            for weights in [vec![1.0], vec![0.0, 1.0, 1.0], vec![1.0, -0.5, 0.25]] {
                let mut p = Params {
                    dimension,
                    iteration_weights: weights,
                    ..Params::default()
                };
                let ctl = Control::unlimited();
                let par = Par::single();
                let packed = run(&g, &p, &par, &ctl).unwrap();
                // A tiny nonzero strength selects the dense initializer but
                // its degree factor rounds to exactly 1 in every row.
                p.normalization_strength = f64::MIN_POSITIVE;
                let dense = run(&g, &p, &par, &ctl).unwrap();
                assert!(
                    packed
                        .iter()
                        .zip(dense)
                        .all(|(a, b)| a.to_bits() == b.to_bits())
                );
            }
        }
    }

    #[test]
    fn deterministic_and_thread_independent() {
        let g = two_cliques();
        let p = Params {
            dimension: 16,
            seed: 7,
            ..Params::default()
        };
        let a = run(&g, &p, &Par::single(), &Control::unlimited()).unwrap();
        let b = run(&g, &p, &Par::with_threads(3), &Control::unlimited()).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len(), 12 * 16);
        let c = run(
            &g,
            &Params { seed: 8, ..p },
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
        assert_ne!(a, c);
    }

    #[test]
    fn a_dimension_beyond_a_vector_index_is_refused() {
        let g = two_cliques();
        for dimension in [crate::MAX_VECTOR_DIM + 1, usize::MAX, 1 << 62] {
            let p = Params {
                dimension,
                ..Params::default()
            };
            let e = run(&g, &p, &Par::single(), &Control::unlimited()).unwrap_err();
            assert!(e.to_string().contains("dimension"), "{e}");
        }
    }

    fn path3() -> Graph {
        ugraph(3, &[(0, 1), (1, 2)])
    }

    fn embed(g: &Graph, weights: &[f64], self_influence: f64) -> Vec<f32> {
        let p = Params {
            dimension: 32,
            iteration_weights: weights.to_vec(),
            node_self_influence: self_influence,
            seed: 5,
            ..Params::default()
        };
        run(g, &p, &Par::single(), &Control::unlimited()).unwrap()
    }

    fn close(a: &[f32], b: &[f32]) {
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() < 1e-5, "{a:?} != {b:?}");
        }
    }

    /// The length of `iterationWeights` is the number of propagations, as in GDS, so the
    /// random vectors are not weighted by `iterationWeights[0]`.
    #[test]
    fn one_iteration_weight_is_one_propagation() {
        let g = path3();
        let d = 32;
        // the normalized random vectors, which are round 0 alone
        let random = embed(&g, &[], 1.0);
        let one = embed(&g, &[1.0], 0.0);
        // node 0 has the single neighbour 1, so its first round is the random vector of 1
        close(&one[..d], &random[d..2 * d]);
        // node 2 has the single neighbour 1 as well
        close(&one[2 * d..], &random[d..2 * d]);
        // and the old reading, where the first weight scaled the random vectors, is gone
        assert!(
            one[..d]
                .iter()
                .zip(&random[..d])
                .any(|(a, b)| (a - b).abs() > 1e-3)
        );
    }

    #[test]
    fn node_self_influence_weights_the_random_vectors() {
        let g = path3();
        let d = 32;
        let random = embed(&g, &[], 1.0);
        // a lone round 0 is the normalized random vector, whatever its weight
        close(&embed(&g, &[], 3.0), &random);
        // a zero iteration weight adds nothing
        close(&embed(&g, &[0.0], 1.0), &random);
        // both rounds, with equal weights, are not either one alone
        let both = embed(&g, &[1.0], 1.0);
        let one = embed(&g, &[1.0], 0.0);
        assert_ne!(&both[..d], &one[..d]);
        assert_ne!(&both[..d], &random[..d]);
    }

    #[test]
    fn empty_iteration_weights_need_a_node_self_influence() {
        let p = Params {
            iteration_weights: vec![],
            ..Params::default()
        };
        let e = run(&path3(), &p, &Par::single(), &Control::unlimited()).unwrap_err();
        assert!(e.to_string().contains("iterationWeights"), "{e}");
    }

    #[test]
    fn all_zero_weights_need_a_node_self_influence() {
        for weights in [vec![0.0], vec![0.0, 0.0, 0.0]] {
            let p = Params {
                iteration_weights: weights,
                ..Params::default()
            };
            let e = run(&path3(), &p, &Par::single(), &Control::unlimited()).unwrap_err();
            assert!(e.to_string().contains("iterationWeights"), "{e}");
        }
        // a self influence alone is a valid embedding
        let p = Params {
            iteration_weights: vec![0.0],
            node_self_influence: 1.0,
            ..Params::default()
        };
        assert!(run(&path3(), &p, &Par::single(), &Control::unlimited()).is_ok());
    }

    #[test]
    fn the_default_runs_three_propagations() {
        // the GDS default (0.0, 1.0, 1.0) with no self influence weights A^2 and A^3
        let g = two_cliques();
        let p = Params {
            dimension: 16,
            seed: 2,
            ..Params::default()
        };
        let a = run(&g, &p, &Par::single(), &Control::unlimited()).unwrap();
        let b = run(
            &g,
            &Params {
                iteration_weights: vec![0.0, 1.0, 1.0],
                node_self_influence: 0.0,
                ..p.clone()
            },
            &Par::with_threads(3),
            &Control::unlimited(),
        )
        .unwrap();
        assert_eq!(a, b);
        let two = run(
            &g,
            &Params {
                iteration_weights: vec![0.0, 1.0],
                ..p
            },
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
        assert_ne!(a, two);
    }

    #[test]
    fn nodes_of_a_clique_are_closer() {
        let g = two_cliques();
        let p = Params {
            dimension: 64,
            iteration_weights: vec![0.0, 1.0, 1.0, 1.0],
            seed: 3,
            ..Params::default()
        };
        let e = run(&g, &p, &Par::single(), &Control::unlimited()).unwrap();
        let v = |i: usize| &e[i * 64..(i + 1) * 64];
        // 0 and 1 share a clique, 0 and 11 do not
        assert!(cosine(v(0), v(1)) > cosine(v(0), v(11)));
        assert!(cosine(v(11), v(10)) > cosine(v(11), v(1)));
    }
}

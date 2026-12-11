//! Indexed subsumption pruning and strict-superset mask lookup for OWL 2 QL rewriting.
//!
//! Replaces `O(B^2)` pairwise subsumption checks with a bucketed subset trie processed in
//! increasing atom-count order, and replaces `O(G^2)` strict-superset scans during
//! witness suppression with an inverted variable-mask index.

use super::{T, admit_vec_push};
use rustc_hash::FxHashMap;
use sparkles_core::error::Result;
use std::hash::Hash;
use std::sync::Arc;

/// A node in the subset trie over sorted, deduplicated atom signatures `A`.
struct TrieNode<A> {
    /// Minimum atom count of any terminal sequence in this subtree (`usize::MAX` if none).
    min_terminal_len: usize,
    /// Whether a surviving sequence ends at this exact node.
    terminal: bool,
    /// Children sorted strictly by atom `A`, mapping to child node indices.
    children: Vec<(A, u32)>,
}

/// Subset trie for exact strict-subset queries over sorted, deduplicated atom slices.
struct SubsetTrie<A> {
    nodes: Vec<TrieNode<A>>,
    nodes_charged: usize,
    children_charged: usize,
}

impl<A: Copy + Eq + Ord> SubsetTrie<A> {
    fn new(held: &mut crate::budget::Held) -> Result<Self> {
        let mut nodes = Vec::new();
        let mut nodes_charged = 0usize;
        admit_vec_push(
            &mut nodes,
            TrieNode {
                min_terminal_len: usize::MAX,
                terminal: false,
                children: Vec::new(),
            },
            held,
            &mut nodes_charged,
        )?;
        Ok(Self {
            nodes,
            nodes_charged,
            children_charged: 0,
        })
    }

    /// Return `true` iff the trie already holds a sequence `S` with `S.len() < target.len()`
    /// and `S ⊆ target` (`target` must be sorted and deduplicated).
    fn has_strict_subset(
        &self,
        target: &[A],
        steps: &mut usize,
        stop: &dyn Fn() -> Result<()>,
    ) -> Result<bool> {
        if target.is_empty() || self.nodes[0].min_terminal_len >= target.len() {
            return Ok(false);
        }
        self.probe(0, 0, 0, target, steps, stop)
    }

    fn probe(
        &self,
        node_idx: usize,
        depth: usize,
        pos: usize,
        target: &[A],
        steps: &mut usize,
        stop: &dyn Fn() -> Result<()>,
    ) -> Result<bool> {
        *steps += 1;
        if (*steps).is_multiple_of(256) {
            stop()?;
        }
        let node = &self.nodes[node_idx];
        let target_len = target.len();
        if node.min_terminal_len >= target_len {
            return Ok(false);
        }
        if node.terminal {
            // `min_terminal_len < target_len` and we only descend when `depth + 1 < target_len`,
            // so every terminal reached here has strictly fewer atoms than `target`.
            return Ok(true);
        }
        let remaining = target_len - pos;
        if depth + remaining < node.min_terminal_len {
            return Ok(false);
        }
        if depth + 1 >= target_len || node.children.is_empty() {
            return Ok(false);
        }
        let children = &node.children;
        if remaining <= children.len() {
            // Probe only signatures present in `target[pos..]`.
            for (offset, &atom) in target[pos..].iter().enumerate() {
                if depth + remaining - offset < node.min_terminal_len {
                    break;
                }
                *steps += 1;
                if (*steps).is_multiple_of(256) {
                    stop()?;
                }
                if let Ok(cidx) = children.binary_search_by_key(&atom, |&(a, _)| a) {
                    let child = children[cidx].1 as usize;
                    if self.probe(child, depth + 1, pos + offset + 1, target, steps, stop)? {
                        return Ok(true);
                    }
                }
            }
        } else {
            // Fewer children than remaining target atoms: search each child in `target[pos..]`.
            let tail = &target[pos..];
            for &(atom, child) in children {
                *steps += 1;
                if (*steps).is_multiple_of(256) {
                    stop()?;
                }
                if let Ok(offset) = tail.binary_search(&atom)
                    && depth + remaining - offset >= node.min_terminal_len
                    && self.probe(
                        child as usize,
                        depth + 1,
                        pos + offset + 1,
                        target,
                        steps,
                        stop,
                    )?
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Insert a sorted, deduplicated sequence `seq` into the trie.
    fn insert(
        &mut self,
        seq: &[A],
        held: &mut crate::budget::Held,
        steps: &mut usize,
        stop: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        let len = seq.len();
        let mut cur = 0usize;
        if len < self.nodes[cur].min_terminal_len {
            self.nodes[cur].min_terminal_len = len;
        }
        for &atom in seq {
            *steps += 1;
            if (*steps).is_multiple_of(256) {
                stop()?;
            }
            let next = match self.nodes[cur]
                .children
                .binary_search_by_key(&atom, |&(a, _)| a)
            {
                Ok(i) => self.nodes[cur].children[i].1 as usize,
                Err(insert_at) => {
                    let new_id = self.nodes.len() as u32;
                    admit_vec_push(
                        &mut self.nodes,
                        TrieNode {
                            min_terminal_len: len,
                            terminal: false,
                            children: Vec::new(),
                        },
                        held,
                        &mut self.nodes_charged,
                    )?;
                    let children = &mut self.nodes[cur].children;
                    let old_cap = children.capacity();
                    let elem = size_of::<(A, u32)>();
                    let next_cap =
                        sparkles_budget::sizes::vec_grown(old_cap, children.len(), 1, elem);
                    if next_cap > old_cap {
                        let add = next_cap.saturating_mul(elem);
                        held.try_grow(add)
                            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                        children.reserve_exact(next_cap - children.len());
                        let rel = old_cap.saturating_mul(elem);
                        held.shrink(rel);
                        self.children_charged = self
                            .children_charged
                            .saturating_add(add)
                            .saturating_sub(rel);
                    }
                    children.insert(insert_at, (atom, new_id));
                    new_id as usize
                }
            };
            cur = next;
            if len < self.nodes[cur].min_terminal_len {
                self.nodes[cur].min_terminal_len = len;
            }
        }
        self.nodes[cur].terminal = true;
        Ok(())
    }
}

/// Admit `FxHashMap` growth before inserting a new key.
pub(super) fn admit_hashmap_reserve<K: Eq + Hash, V>(
    map: &mut FxHashMap<K, V>,
    held: &mut crate::budget::Held,
    charged: &mut usize,
) -> Result<()> {
    let old_cap = map.capacity();
    if map.len() >= old_cap {
        let add_items = if old_cap == 0 { 8 } else { 1 };
        let next_cap = sparkles_budget::sizes::table_grown(old_cap, map.len(), add_items);
        let add_bytes = sparkles_budget::sizes::table_bytes_for::<(K, V)>(next_cap);
        held.try_grow(add_bytes)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        map.reserve(add_items);
        let actual_bytes = sparkles_budget::sizes::table_bytes_for::<(K, V)>(map.capacity());
        let total = charged.saturating_add(add_bytes);
        if actual_bytes > total {
            held.try_grow(actual_bytes - total)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        } else {
            held.shrink(total - actual_bytes);
        }
        *charged = actual_bytes;
    }
    Ok(())
}

/// Remove every branch in `branches` that is strictly subsumed by another branch in
/// `branches` having identical canonical `binds`, identical sorted bound-variable IDs,
/// strictly fewer atoms, and a subset of atoms.
///
/// Preserves the original relative order of all surviving branches. Every branch's
/// `atoms` slice and `binds` slice must already be sorted and deduplicated.
pub(super) fn prune_subsumed<Q, A>(
    branches: Vec<Q>,
    atoms_of: impl Fn(&Q) -> &[A],
    binds_of: impl Fn(&Q) -> &[(u32, T)],
    fill_bound_vars: impl Fn(&Q, &mut Vec<u32>),
    budget: &Arc<crate::budget::Budget>,
    stop: &dyn Fn() -> Result<()>,
) -> Result<Vec<Q>>
where
    A: Copy + Eq + Ord + Hash,
{
    if branches.len() <= 1 {
        return Ok(branches);
    }
    let mut held = crate::budget::Held::new(budget);
    let mut steps = 0usize;

    // Two-level bucket map: `binds -> (sorted_bound_vars -> branch indices)`.
    // Using `Vec<u32>` as the inner key lets us probe with `&[u32]` without allocating on hits.
    type InnerBuckets = FxHashMap<Vec<u32>, Vec<usize>>;
    let mut buckets: FxHashMap<&[(u32, T)], (InnerBuckets, usize)> = FxHashMap::default();
    let mut outer_charged = 0usize;
    let mut vec_charged = 0usize;
    let mut bvars_scratch: Vec<u32> = Vec::new();

    for (idx, q) in branches.iter().enumerate() {
        steps += 1;
        if steps.is_multiple_of(256) {
            stop()?;
        }
        let binds = binds_of(q);
        bvars_scratch.clear();
        fill_bound_vars(q, &mut bvars_scratch);
        if !buckets.contains_key(binds) {
            admit_hashmap_reserve(&mut buckets, &mut held, &mut outer_charged)?;
            buckets.insert(binds, (FxHashMap::default(), 0usize));
        }
        let (inner, inner_charged) = buckets.get_mut(binds).expect("inserted above");
        if let Some(list) = inner.get_mut(bvars_scratch.as_slice()) {
            admit_vec_push(list, idx, &mut held, &mut vec_charged)?;
        } else {
            admit_hashmap_reserve(inner, &mut held, inner_charged)?;
            let key_bytes = bvars_scratch.len().saturating_mul(size_of::<u32>());
            held.try_grow(key_bytes.saturating_add(size_of::<usize>()))
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
            vec_charged = vec_charged.saturating_add(key_bytes.saturating_add(size_of::<usize>()));
            let key = bvars_scratch.clone();
            let list = vec![idx];
            inner.insert(key, list);
        }
    }
    drop(bvars_scratch);

    held.try_grow(branches.len().saturating_mul(size_of::<bool>()))
        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
    let mut keep = vec![true; branches.len()];

    for (inner, _) in buckets.values_mut() {
        for indices in inner.values_mut() {
            steps += 1;
            if steps.is_multiple_of(256) {
                stop()?;
            }
            if indices.len() <= 1 {
                continue;
            }
            // Process each bucket by increasing atom count so every strictly shorter
            // surviving branch is already in the trie before longer branches probe it.
            indices.sort_unstable_by_key(|&i| (atoms_of(&branches[i]).len(), i));
            let mut trie_held = crate::budget::Held::new(budget);
            let mut trie = SubsetTrie::<A>::new(&mut trie_held)?;
            for &idx in indices.iter() {
                let atoms = atoms_of(&branches[idx]);
                if trie.has_strict_subset(atoms, &mut steps, stop)? {
                    keep[idx] = false;
                } else {
                    trie.insert(atoms, &mut trie_held, &mut steps, stop)?;
                }
            }
            drop(trie);
            drop(trie_held);
        }
    }

    drop(buckets);
    drop(held);

    let mut out = Vec::with_capacity(branches.len());
    for (q, k) in branches.into_iter().zip(keep) {
        if k {
            out.push(q);
        }
    }
    Ok(out)
}

/// Inverted variable-mask index for strict-superset lookup during witness suppression.
///
/// Given a vector of sorted, deduplicated variable-ID mask slices, answers
/// `strict_supersets(target)` with all group indices `g` where `masks[g].len() > target.len()`
/// and `target ⊆ masks[g]`, in ascending index order.
pub(super) struct MaskIndex<'a> {
    masks: Vec<&'a [u32]>,
    /// When every variable ID across all masks is `< 64`, stores exact bitmasks for O(1) tests.
    bits: Option<Vec<u64>>,
    /// Posting list per variable ID -> sorted ascending group indices containing that variable.
    by_var: FxHashMap<u32, Vec<usize>>,
    /// All group indices whose mask is non-empty (exact strict supersets of the empty mask).
    non_empty: Vec<usize>,
    _held: crate::budget::Held,
}

impl<'a> MaskIndex<'a> {
    pub(super) fn build(
        masks: Vec<&'a [u32]>,
        budget: &Arc<crate::budget::Budget>,
        stop: &dyn Fn() -> Result<()>,
    ) -> Result<Self> {
        let mut held = crate::budget::Held::new(budget);
        let mut steps = 0usize;
        held.try_grow(masks.capacity().saturating_mul(size_of::<&[u32]>()))
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;

        let max_var = masks
            .iter()
            .flat_map(|m| m.iter().copied())
            .max()
            .unwrap_or(0);
        let use_bits = max_var < 64;
        let bits = if use_bits {
            held.try_grow(masks.len().saturating_mul(size_of::<u64>()))
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
            let mut b = Vec::with_capacity(masks.len());
            for &m in &masks {
                steps += 1;
                if steps.is_multiple_of(256) {
                    stop()?;
                }
                let mut mask_bits = 0u64;
                for &v in m {
                    mask_bits |= 1u64 << v;
                }
                b.push(mask_bits);
            }
            Some(b)
        } else {
            None
        };

        let mut by_var: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
        let mut non_empty = Vec::new();
        let mut map_charged = 0usize;
        let mut vec_charged = 0usize;

        for (g_idx, &mask) in masks.iter().enumerate() {
            steps += 1;
            if steps.is_multiple_of(256) {
                stop()?;
            }
            if !mask.is_empty() {
                admit_vec_push(&mut non_empty, g_idx, &mut held, &mut vec_charged)?;
            }
            for &v in mask {
                steps += 1;
                if steps.is_multiple_of(256) {
                    stop()?;
                }
                if let Some(postings) = by_var.get_mut(&v) {
                    admit_vec_push(postings, g_idx, &mut held, &mut vec_charged)?;
                } else {
                    admit_hashmap_reserve(&mut by_var, &mut held, &mut map_charged)?;
                    held.try_grow(size_of::<usize>())
                        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                    vec_charged = vec_charged.saturating_add(size_of::<usize>());
                    let postings = vec![g_idx];
                    by_var.insert(v, postings);
                }
            }
        }

        Ok(Self {
            masks,
            bits,
            by_var,
            non_empty,
            _held: held,
        })
    }

    /// Populate `out` with all group indices `g` such that `masks[g]` is a strict superset
    /// of `target` (sorted, deduplicated variable IDs), in ascending index order.
    pub(super) fn strict_supersets(
        &self,
        target: &[u32],
        out: &mut Vec<usize>,
        stop: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        out.clear();
        let mut steps = 0usize;
        if target.is_empty() {
            for &g in &self.non_empty {
                steps += 1;
                if steps.is_multiple_of(256) {
                    stop()?;
                }
                out.push(g);
            }
            return Ok(());
        }
        // Start from the rarest variable in `target` to minimize candidate scans.
        let mut shortest: Option<&[usize]> = None;
        for &v in target {
            steps += 1;
            if steps.is_multiple_of(256) {
                stop()?;
            }
            let Some(postings) = self.by_var.get(&v) else {
                return Ok(());
            };
            if shortest.is_none_or(|s| postings.len() < s.len()) {
                shortest = Some(postings.as_slice());
            }
        }
        let Some(candidates) = shortest else {
            return Ok(());
        };
        let target_len = target.len();
        if let Some(bits) = &self.bits {
            let mut target_bits = 0u64;
            for &v in target {
                target_bits |= 1u64 << v;
            }
            for &g in candidates {
                steps += 1;
                if steps.is_multiple_of(256) {
                    stop()?;
                }
                if self.masks[g].len() > target_len && (bits[g] & target_bits) == target_bits {
                    out.push(g);
                }
            }
        } else {
            for &g in candidates {
                steps += 1;
                if steps.is_multiple_of(256) {
                    stop()?;
                }
                if self.masks[g].len() > target_len && sorted_is_subset(target, self.masks[g]) {
                    out.push(g);
                }
            }
        }
        Ok(())
    }
}

/// Whether sorted slice `sub` is a subset of sorted slice `sup`.
pub(super) fn sorted_is_subset<E: Ord>(sub: &[E], sup: &[E]) -> bool {
    if sub.len() > sup.len() {
        return false;
    }
    let mut i = 0usize;
    let mut j = 0usize;
    while i < sub.len() && j < sup.len() {
        match sub[i].cmp(&sup[j]) {
            std::cmp::Ordering::Less => return false,
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Greater => {
                j += 1;
            }
        }
    }
    i == sub.len()
}

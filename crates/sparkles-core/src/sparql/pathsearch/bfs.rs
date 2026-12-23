//! Deduplicated breadth-first and bidirectional breadth-first search cores shared by
//! eager `Engine` and streaming `SearchContext`.

use super::backend::{ContainsKey, SearchBackend};
use super::{
    Bans, ByteCharge, ChargedTree, Edge, HbSet, Parent, Step, VIRT, insert_hb_set, push_vec,
    set_bytes, sort_checked_by_key, vec_bytes,
};
use crate::error::Result;

/// Grow a breadth-first tree by one level. `virt` is the node the virtual id stands for:
/// when the tree's root is virtual it is expanded as that node, and when `close` is set a
/// neighbour equal to it is recorded as the virtual id (the end of a cycle) and never
/// expanded. Returns the nodes of the new level, sorted ascending.
#[allow(clippy::too_many_arguments)]
pub(super) fn grow_tree_core<B, BN, BE>(
    backend: &mut B,
    tree: &mut ChargedTree,
    frontier: &[u64],
    depth: u32,
    all: bool,
    virt: u64,
    close: bool,
    bans: Option<&Bans<'_, BN, BE>>,
    charge: &mut B::Charge,
    outer_excluding_tree: u64,
) -> Result<Vec<u64>>
where
    B: SearchBackend,
    BN: ContainsKey<u64>,
    BE: ContainsKey<Edge>,
{
    // Every frontier is a singleton root or the sorted, unique output of
    // this routine. VIRT is u64::MAX, so closing a cycle only trims the
    // last element. The caller already holds credit for the whole slice.
    if B::FINE_POLLS {
        backend.ctx().check()?;
    }
    let ordinary = frontier.strip_suffix(&[VIRT]).unwrap_or(frontier);
    let virt_root = tree.root == VIRT && ordinary.len() != frontier.len();
    // A reverse cycle must not expand the real root twice. Only a root
    // in the middle of a level needs a separate contiguous scan buffer.
    let mut filtered = Vec::new();
    let scan = if tree.root == VIRT
        && let Ok(pos) = ordinary.binary_search(&virt)
    {
        let (before, after) = (&ordinary[..pos], &ordinary[pos + 1..]);
        if before.is_empty() {
            after
        } else if after.is_empty() {
            before
        } else {
            let bytes = vec_bytes::<u64>(ordinary.len() - 1);
            charge.resize(
                backend
                    .base_bytes(outer_excluding_tree)
                    .saturating_add(tree.retained_bytes())
                    .saturating_add(bytes),
            )?;
            filtered.reserve_exact(ordinary.len() - 1);
            for chunk in before.chunks(4096).chain(after.chunks(4096)) {
                if B::FINE_POLLS {
                    backend.ctx().check()?;
                }
                filtered.extend_from_slice(chunk);
            }
            &filtered
        }
    } else {
        ordinary
    };
    let scan_bytes = vec_bytes::<u64>(filtered.capacity());
    let mut found: Vec<(u64, Step)> = Vec::new();
    backend.expand(
        scan,
        tree.forward,
        &mut found,
        charge,
        outer_excluding_tree
            .saturating_add(tree.retained_bytes())
            .saturating_add(scan_bytes),
    )?;
    drop(filtered);
    if virt_root {
        let mut more: Vec<(u64, Step)> = Vec::new();
        let found_bytes = vec_bytes::<(u64, Step)>(found.capacity());
        backend.expand(
            &[virt],
            tree.forward,
            &mut more,
            charge,
            outer_excluding_tree
                .saturating_add(tree.retained_bytes())
                .saturating_add(found_bytes),
        )?;
        let mut base = backend
            .base_bytes(outer_excluding_tree)
            .saturating_add(tree.retained_bytes())
            .saturating_add(found_bytes)
            .saturating_add(vec_bytes::<(u64, Step)>(more.capacity()));
        for (idx, (_, s)) in more.into_iter().enumerate() {
            if B::FINE_POLLS && idx.is_multiple_of(4096) {
                backend.ctx().check()?;
            }
            base = push_vec(&mut found, (VIRT, s), charge, base)?;
        }
    }
    let found_bytes = vec_bytes::<(u64, Step)>(found.capacity());
    let mut next: Vec<u64> = Vec::new();
    let mut base = backend
        .base_bytes(outer_excluding_tree)
        .saturating_add(tree.retained_bytes())
        .saturating_add(found_bytes);
    charge.resize(base)?;
    for (edge_idx, (x, st)) in found.into_iter().enumerate() {
        if B::FINE_POLLS && edge_idx.is_multiple_of(4096) {
            backend.ctx().check()?;
        }
        let y = if close && st.node == virt {
            VIRT
        } else {
            st.node
        };
        if y == tree.root {
            continue;
        }
        if let Some(b) = bans {
            let e = Edge::oriented(x, y, st, tree.forward);
            if b.nodes.contains_key(&y) || b.edges.contains_key(&e) {
                continue;
            }
        }
        let parent = Parent {
            node: x,
            p: st.p,
            rev: st.rev,
        };
        if let Some(&(_, lvl)) = tree.first.get(&y) {
            if all && lvl == depth + 1 {
                base = tree.push_extra(y, parent, charge, base)?;
            }
        } else {
            base = tree.insert_first(y, parent, depth + 1, charge, base)?;
            base = push_vec(&mut next, y, charge, base)?;
        }
    }
    // `found` has been consumed and dropped.
    let mut base = backend
        .base_bytes(outer_excluding_tree)
        .saturating_add(tree.retained_bytes())
        .saturating_add(vec_bytes::<u64>(next.capacity()));
    charge.resize(base)?;
    backend.visit(next.len() as u64)?;
    if B::FINE_POLLS {
        sort_checked_by_key(&mut next, backend.ctx(), |&y| y)?;
    } else {
        next.sort_unstable();
    }
    for (i, &y) in next.iter().enumerate() {
        if B::FINE_POLLS && i.is_multiple_of(4096) {
            backend.ctx().check()?;
        }
        base = tree.push_order((y, depth + 1), charge, base)?;
    }
    charge.resize(
        backend
            .base_bytes(outer_excluding_tree)
            .saturating_add(tree.retained_bytes())
            .saturating_add(vec_bytes::<u64>(next.capacity())),
    )?;
    Ok(next)
}

/// Breadth-first search from `root` to `targets` (or every reachable node when `targets`
/// is `None`).
#[allow(clippy::too_many_arguments)]
pub(super) fn bfs_core<B: SearchBackend>(
    backend: &mut B,
    root: u64,
    forward: bool,
    targets: Option<impl IntoIterator<Item = u64>>,
    all: bool,
    close: bool,
    charge: &mut B::Charge,
    outer_bytes: u64,
) -> Result<ChargedTree> {
    backend.set_roots(&[root], charge, outer_bytes)?;
    let mut tree = ChargedTree::new(root, forward);
    let mut frontier: Vec<u64> = Vec::new();
    let mut missing: HbSet<u64> = HbSet::default();
    let mut base = backend.base_bytes(outer_bytes);
    base = push_vec(&mut frontier, root, charge, base)?;
    let has_targets = targets.is_some();
    if let Some(ts) = targets {
        for (i, x) in ts.into_iter().enumerate() {
            if B::FINE_POLLS && i.is_multiple_of(4096) {
                backend.ctx().check()?;
            }
            let key = if close && x == root { VIRT } else { x };
            (_, base) = insert_hb_set(&mut missing, key, charge, base)?;
        }
    }
    let mut depth = 0u32;
    let max = backend.spec().max_len.unwrap_or(u32::MAX);
    backend.visit(1)?;
    while !frontier.is_empty() && depth < max {
        let f_bytes = vec_bytes::<u64>(frontier.capacity());
        let m_bytes = set_bytes(&missing);
        let next = grow_tree_core::<B, HbSet<u64>, HbSet<Edge>>(
            backend,
            &mut tree,
            &frontier,
            depth,
            all,
            root,
            close,
            None,
            charge,
            outer_bytes.saturating_add(f_bytes).saturating_add(m_bytes),
        )?;
        frontier = next;
        depth += 1;
        if has_targets {
            for (idx, y) in frontier.iter().enumerate() {
                if B::FINE_POLLS && idx.is_multiple_of(4096) {
                    backend.ctx().check()?;
                }
                missing.remove(y);
            }
            if missing.is_empty() {
                break;
            }
        }
        charge.resize(
            backend
                .base_bytes(outer_bytes)
                .saturating_add(tree.retained_bytes())
                .saturating_add(vec_bytes::<u64>(frontier.capacity()))
                .saturating_add(set_bytes(&missing)),
        )?;
    }
    drop(frontier);
    drop(missing);
    charge.resize(
        backend
            .base_bytes(outer_bytes)
            .saturating_add(tree.retained_bytes()),
    )?;
    Ok(tree)
}

/// Bidirectional breadth-first search from `s` to `tt` (where `tt == VIRT` closes a cycle
/// at `virt`). Returns the two trees and the passable meeting nodes when a path exists.
#[allow(clippy::too_many_arguments)]
pub(super) fn bidi_core<B, BN, BE>(
    backend: &mut B,
    s: u64,
    tt: u64,
    virt: u64,
    all: bool,
    bans: Option<&Bans<'_, BN, BE>>,
    max: Option<u32>,
    charge: &mut B::Charge,
    outer_bytes: u64,
) -> Result<Option<(ChargedTree, ChargedTree, Vec<u64>)>>
where
    B: SearchBackend,
    BN: ContainsKey<u64>,
    BE: ContainsKey<Edge>,
{
    let cycle = tt == VIRT;
    backend.set_roots(&[s, if cycle { virt } else { tt }], charge, outer_bytes)?;
    let mut f = ChargedTree::new(s, true);
    let mut b = ChargedTree::new(tt, false);
    let mut ff: Vec<u64> = Vec::new();
    let mut bf: Vec<u64> = Vec::new();
    let mut base = backend.base_bytes(outer_bytes);
    base = push_vec(&mut ff, s, charge, base)?;
    let _ = push_vec(&mut bf, tt, charge, base)?;
    let (mut fd, mut bd) = (0u32, 0u32);
    let max = max.unwrap_or(u32::MAX);
    backend.visit(2)?;
    loop {
        if fd.saturating_add(bd) >= max || ff.is_empty() || bf.is_empty() {
            drop(f);
            drop(b);
            drop(ff);
            drop(bf);
            charge.resize(backend.base_bytes(outer_bytes))?;
            return Ok(None);
        }
        let forward = ff.len() <= bf.len();
        if forward {
            let extra = outer_bytes
                .saturating_add(b.retained_bytes())
                .saturating_add(vec_bytes::<u64>(ff.capacity()))
                .saturating_add(vec_bytes::<u64>(bf.capacity()));
            ff = grow_tree_core(
                backend, &mut f, &ff, fd, all, virt, cycle, bans, charge, extra,
            )?;
            fd += 1;
        } else {
            let extra = outer_bytes
                .saturating_add(f.retained_bytes())
                .saturating_add(vec_bytes::<u64>(ff.capacity()))
                .saturating_add(vec_bytes::<u64>(bf.capacity()));
            bf = grow_tree_core(
                backend, &mut b, &bf, bd, all, virt, false, bans, charge, extra,
            )?;
            bd += 1;
        }
        let mut meet: Vec<u64> = Vec::new();
        let trees_and_fronts = outer_bytes
            .saturating_add(f.retained_bytes())
            .saturating_add(b.retained_bytes())
            .saturating_add(vec_bytes::<u64>(ff.capacity()))
            .saturating_add(vec_bytes::<u64>(bf.capacity()));
        let mut mbase = backend.base_bytes(trees_and_fronts);
        charge.resize(mbase)?;
        if forward {
            for (i, &y) in ff.iter().enumerate() {
                if B::FINE_POLLS && i.is_multiple_of(4096) {
                    backend.ctx().check()?;
                }
                if b.contains(y) {
                    mbase = push_vec(&mut meet, y, charge, mbase)?;
                }
            }
        } else {
            for (i, &y) in bf.iter().enumerate() {
                if B::FINE_POLLS && i.is_multiple_of(4096) {
                    backend.ctx().check()?;
                }
                if f.contains(y) {
                    mbase = push_vec(&mut meet, y, charge, mbase)?;
                }
            }
        }
        if backend.has_hub_or_sink_filter() {
            let mut w = 0usize;
            for r in 0..meet.len() {
                if B::FINE_POLLS && r.is_multiple_of(4096) {
                    backend.ctx().check()?;
                }
                let m = meet[r];
                let extra_for_block =
                    trees_and_fronts.saturating_add(vec_bytes::<u64>(meet.capacity()));
                let pass =
                    m == s || m == tt || backend.is_passable_mid(m, charge, extra_for_block)?;
                if pass {
                    meet[w] = m;
                    w += 1;
                }
            }
            meet.truncate(w);
        }
        if meet.is_empty() {
            drop(meet);
            charge.resize(backend.base_bytes(trees_and_fronts))?;
            continue;
        }
        drop(ff);
        drop(bf);
        charge.resize(
            backend
                .base_bytes(outer_bytes)
                .saturating_add(f.retained_bytes())
                .saturating_add(b.retained_bytes())
                .saturating_add(vec_bytes::<u64>(meet.capacity())),
        )?;
        return Ok(Some((f, b, meet)));
    }
}

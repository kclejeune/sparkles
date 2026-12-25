//! Packed R-trees: Hilbert-sorted, 16-entry nodes, `f32` boxes in the flatbush layout of
//! `geo-index`, read through that layout directly so that a tree held in memory and a
//! tree read from a file are searched by the same code.

use std::sync::Arc;

use geo_index::indices::Indices;
use geo_index::rtree::sort::HilbertSort;
use geo_index::rtree::{RTreeBuilder, RTreeIndex, RTreeMetadata};

/// Round an `f64` bounding box outward to `f32` so the box still contains every point.
pub fn round_out(b: [f64; 4]) -> [f32; 4] {
    let down = |x: f64| {
        let f = x as f32;
        if f64::from(f) > x { f.next_down() } else { f }
    };
    let up = |x: f64| {
        let f = x as f32;
        if f64::from(f) < x { f.next_up() } else { f }
    };
    [down(b[0]), down(b[1]), up(b[2]), up(b[3])]
}

/// Whether two `f32` bounding boxes `[min_x, min_y, max_x, max_y]` overlap.
#[inline]
pub fn boxes_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

/// Intersection rectangle of two overlapping boxes.
#[inline]
fn box_intersection(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

#[inline]
fn collect_overlapping_children(
    t: &Tree<'_>,
    node: usize,
    clip: [f32; 4],
    buf: &mut [(usize, [f32; 4]); NODE_SIZE as usize],
) -> usize {
    let (start, end) = t.child_range(node);
    let mut n = 0usize;
    let mut p = start;
    while p < end {
        let b = t.bbox(p);
        if boxes_overlap(b, clip) && n < buf.len() {
            buf[n] = (p, b);
            n += 1;
        }
        p += 4;
    }
    n
}

#[inline]
fn sort_by_min_x(entries: &mut [(usize, [f32; 4])]) {
    for i in 1..entries.len() {
        let key = entries[i];
        let mut j = i;
        while j > 0 && entries[j - 1].1[0] > key.1[0] {
            entries[j] = entries[j - 1];
            j -= 1;
        }
        entries[j] = key;
    }
}

/// X-axis plane sweep over two small child slices (`<= NODE_SIZE` entries each), emitting
/// every overlapping `(pos_a, pos_b)` pair exactly once.
#[inline]
fn sweep_child_pairs<E>(
    sa: &mut [(usize, [f32; 4])],
    sb: &mut [(usize, [f32; 4])],
    mut emit: impl FnMut(usize, usize) -> Result<(), E>,
) -> Result<(), E> {
    if sa.is_empty() || sb.is_empty() {
        return Ok(());
    }
    if sa.len() * sb.len() <= 16 {
        for &(pa, ba) in sa.iter() {
            for &(pb, bb) in sb.iter() {
                if boxes_overlap(ba, bb) {
                    emit(pa, pb)?;
                }
            }
        }
        return Ok(());
    }
    sort_by_min_x(sa);
    sort_by_min_x(sb);
    let (mut ia, mut ib) = (0usize, 0usize);
    while ia < sa.len() && ib < sb.len() {
        if sa[ia].1[0] <= sb[ib].1[0] {
            let (pa, ba) = sa[ia];
            let mut j = ib;
            while j < sb.len() && sb[j].1[0] <= ba[2] {
                let (pb, bb) = sb[j];
                if ba[1] <= bb[3] && ba[3] >= bb[1] {
                    emit(pa, pb)?;
                }
                j += 1;
            }
            ia += 1;
        } else {
            let (pb, bb) = sb[ib];
            let mut i = ia;
            while i < sa.len() && sa[i].1[0] <= bb[2] {
                let (pa, ba) = sa[i];
                if ba[1] <= bb[3] && ba[3] >= bb[1] {
                    emit(pa, pb)?;
                }
                i += 1;
            }
            ib += 1;
        }
    }
    Ok(())
}

/// Maximum dual-tree internal node expansions between cooperative cancellation polls.
const DUAL_POLL_STEPS: u64 = 64;

#[inline]
fn next_vec_cap(len: usize, cap: usize) -> usize {
    if len < cap {
        cap
    } else if cap == 0 {
        4
    } else {
        cap.saturating_mul(2)
    }
}

/// Event emitted by [`PackedTree::dual_tree_subtree`] so callers can share mutable state
/// (such as releasing optional caches before refusing required DFS stack growth) across
/// both stack admission and leaf refinement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtreeEvent {
    /// Projected DFS stack capacity in bytes, emitted before growing the stack.
    StackBytes(u64),
    /// One overlapping `(item_a, item_b)` leaf pair.
    Leaf(u32, u32),
}

enum DualEmit {
    Leaf(u32, u32),
    Internal(usize, usize),
}

/// Expand one overlapping pair `(a, b)` of two trees using level-synchronized descent
/// with Brinkhoff-Kriegel-Seeger intersection-box pruning and X-axis plane sweep.
/// Emits either [`DualEmit::Leaf`] item pairs or [`DualEmit::Internal`] node pairs.
#[inline]
fn expand_dual_pair<E>(
    ta: &Tree<'_>,
    tb: &Tree<'_>,
    a: usize,
    b: usize,
    nodes: &mut u64,
    on_emit: &mut impl FnMut(DualEmit) -> Result<(), E>,
) -> Result<(), E> {
    let la = ta.level_of(a);
    let lb = tb.level_of(b);
    if la == 0 && lb == 0 {
        return on_emit(DualEmit::Leaf(ta.item(a) as u32, tb.item(b) as u32));
    }
    if la > lb {
        *nodes += 1;
        let bb = tb.bbox(b);
        let (start, end) = ta.child_range(a);
        let mut p = start;
        if la == 1 && lb == 0 {
            let ib = tb.item(b) as u32;
            while p < end {
                if boxes_overlap(ta.bbox(p), bb) {
                    on_emit(DualEmit::Leaf(ta.item(p) as u32, ib))?;
                }
                p += 4;
            }
        } else {
            while p < end {
                if boxes_overlap(ta.bbox(p), bb) {
                    on_emit(DualEmit::Internal(p, b))?;
                }
                p += 4;
            }
        }
        return Ok(());
    }
    if lb > la {
        *nodes += 1;
        let ba = ta.bbox(a);
        let (start, end) = tb.child_range(b);
        let mut p = start;
        if lb == 1 && la == 0 {
            let ia = ta.item(a) as u32;
            while p < end {
                if boxes_overlap(ba, tb.bbox(p)) {
                    on_emit(DualEmit::Leaf(ia, tb.item(p) as u32))?;
                }
                p += 4;
            }
        } else {
            while p < end {
                if boxes_overlap(ba, tb.bbox(p)) {
                    on_emit(DualEmit::Internal(a, p))?;
                }
                p += 4;
            }
        }
        return Ok(());
    }
    // Equal internal levels (`la == lb >= 1`): intersection-box restriction + X-axis sweep.
    *nodes += 2;
    let clip = box_intersection(ta.bbox(a), tb.bbox(b));
    let mut ca = [(0usize, [0.0f32; 4]); NODE_SIZE as usize];
    let mut cb = [(0usize, [0.0f32; 4]); NODE_SIZE as usize];
    let na = collect_overlapping_children(ta, a, clip, &mut ca);
    if na == 0 {
        return Ok(());
    }
    let nb = collect_overlapping_children(tb, b, clip, &mut cb);
    if nb == 0 {
        return Ok(());
    }
    if la == 1 {
        sweep_child_pairs(&mut ca[..na], &mut cb[..nb], |pa, pb| {
            on_emit(DualEmit::Leaf(ta.item(pa) as u32, tb.item(pb) as u32))
        })
    } else {
        sweep_child_pairs(&mut ca[..na], &mut cb[..nb], |pa, pb| {
            on_emit(DualEmit::Internal(pa, pb))
        })
    }
}

/// Resumable dual-tree R-tree join cursor holding only node-position pairs (`Send`).
pub struct DualTreeCursor {
    stack: Vec<(usize, usize)>,
}

impl DualTreeCursor {
    /// Initial bytes required to open a non-empty [`DualTreeCursor`].
    pub const fn initial_bytes() -> u64 {
        std::mem::size_of::<(usize, usize)>() as u64
    }

    /// Open a dual-tree join over `ta` and `tb`.
    pub fn open(ta: &Tree<'_>, tb: &Tree<'_>) -> Self {
        let ra = ta.root();
        let rb = tb.root();
        let stack = if boxes_overlap(ta.bbox(ra), tb.bbox(rb)) {
            vec![(ra, rb)]
        } else {
            Vec::new()
        };
        Self { stack }
    }

    pub fn is_done(&self) -> bool {
        self.stack.is_empty()
    }

    pub fn retained_bytes(&self) -> u64 {
        (self.stack.capacity() * std::mem::size_of::<(usize, usize)>()) as u64
    }

    /// Advance the traversal until `out` receives at least `limit` overlapping item pairs
    /// or the join finishes. Returns `true` when the join is exhausted.
    pub fn next_pairs(
        &mut self,
        ta: &Tree<'_>,
        tb: &Tree<'_>,
        out: &mut Vec<(u32, u32)>,
        limit: usize,
        nodes: &mut u64,
    ) -> bool {
        self.next_pairs_checked::<std::convert::Infallible>(
            (ta, tb),
            out,
            limit,
            nodes,
            &mut |_, _| Ok(()),
            &mut || Ok(()),
        )
        .unwrap()
    }

    /// Advance the traversal like [`Self::next_pairs`], polling `check` every
    /// [`DUAL_POLL_STEPS`] internal expansions or leaf emissions and invoking
    /// `on_grow(stack_bytes, out_bytes)` before growing either the internal stack or `out`.
    pub fn next_pairs_checked<E>(
        &mut self,
        trees: (&Tree<'_>, &Tree<'_>),
        out: &mut Vec<(u32, u32)>,
        limit: usize,
        nodes: &mut u64,
        on_grow: &mut impl FnMut(u64, u64) -> Result<(), E>,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        let (ta, tb) = trees;
        let target = out.len().saturating_add(limit.max(1));
        let mut steps = 0u64;
        while out.len() < target {
            steps += 1;
            if steps.is_multiple_of(DUAL_POLL_STEPS) {
                check()?;
            }
            let Some((a, b)) = self.stack.pop() else {
                return Ok(true);
            };
            let stack = &mut self.stack;
            let mut leaf_steps = 0u64;
            expand_dual_pair(ta, tb, a, b, nodes, &mut |ev| match ev {
                DualEmit::Leaf(ia, ib) => {
                    leaf_steps += 1;
                    if leaf_steps.is_multiple_of(DUAL_POLL_STEPS) {
                        check()?;
                    }
                    if out.len() == out.capacity() {
                        let next_cap = next_vec_cap(out.len(), out.capacity());
                        let stack_b =
                            (stack.capacity() * std::mem::size_of::<(usize, usize)>()) as u64;
                        let out_b = (next_cap * std::mem::size_of::<(u32, u32)>()) as u64;
                        on_grow(stack_b, out_b)?;
                        out.reserve_exact(next_cap - out.len());
                    }
                    out.push((ia, ib));
                    Ok(())
                }
                DualEmit::Internal(pa, pb) => {
                    if stack.len() == stack.capacity() {
                        let next_cap = next_vec_cap(stack.len(), stack.capacity());
                        let stack_b = (next_cap * std::mem::size_of::<(usize, usize)>()) as u64;
                        let out_b = (out.capacity() * std::mem::size_of::<(u32, u32)>()) as u64;
                        on_grow(stack_b, out_b)?;
                        stack.reserve_exact(next_cap - stack.len());
                    }
                    stack.push((pa, pb));
                    Ok(())
                }
            })?;
        }
        Ok(self.stack.is_empty())
    }
}

/// Entries per tree node.
pub const NODE_SIZE: u16 = 16;

/// A packed tree and the bytes it lives in.
pub struct PackedTree {
    data: TreeData,
    meta: RTreeMetadata<f32>,
}

/// Where a tree's bytes are: built in memory, or a region of a mapped index file.
enum TreeData {
    Owned(Vec<u8>),
    Mapped {
        file: Arc<dyn AsRef<[u8]> + Send + Sync>,
        at: usize,
        len: usize,
    },
}

// Flatbush stores child positions in coordinate slots, four per node.
// The greatest position is the first child of the root. Count all levels
// below that child level before allowing geo-index to allocate the tree.
fn fits_layout(items: u64) -> bool {
    if items == 0 || items > u64::from(u32::MAX) {
        return false;
    }
    let mut width = items;
    let mut below = 0;
    while width > u64::from(NODE_SIZE) {
        below += width;
        width = width.div_ceil(u64::from(NODE_SIZE));
    }
    u32::try_from(4 * below).is_ok() && (below + width + 1) * 20 + 8 <= isize::MAX as u64
}

impl PackedTree {
    /// Pack `boxes` (`None` for empty or unrepresentable input); the tree's item `i` is the `i`-th box.
    pub fn pack(boxes: impl ExactSizeIterator<Item = [f32; 4]>) -> Option<PackedTree> {
        let n = boxes.len();
        if !fits_layout(n as u64) {
            return None;
        }
        let mut b = RTreeBuilder::<f32>::new_with_node_size(u32::try_from(n).ok()?, NODE_SIZE);
        for x in boxes {
            b.add(x[0], x[1], x[2], x[3]);
        }
        let t = b.finish::<HilbertSort>();
        let meta = t.metadata().clone();
        Some(PackedTree {
            data: TreeData::Owned(t.into_inner()),
            meta,
        })
    }

    /// The tree of `items` items in the `len` bytes at `at` of `file`'s data (`None`:
    /// not such a tree, or not aligned for reading in place).
    pub fn mapped(
        file: Arc<dyn AsRef<[u8]> + Send + Sync>,
        at: usize,
        len: usize,
        items: u64,
    ) -> Option<Self> {
        if !fits_layout(items) {
            return None;
        }
        let b = (*file).as_ref().get(at..at.checked_add(len)?)?;
        if !(b.as_ptr() as usize).is_multiple_of(8) {
            return None;
        }
        let meta = RTreeMetadata::<f32>::from_slice(b).ok()?;
        if meta.node_size() != NODE_SIZE || u64::from(meta.num_items()) != items || items == 0 {
            return None;
        }
        Some(PackedTree {
            data: TreeData::Mapped { file, at, len },
            meta,
        })
    }

    /// The tree's bytes (the flatbush layout).
    pub fn data(&self) -> &[u8] {
        match &self.data {
            TreeData::Owned(v) => v,
            TreeData::Mapped { file, at, len } => &(**file).as_ref()[*at..*at + *len],
        }
    }

    /// Whether the tree is read from a mapped file.
    pub fn is_mapped(&self) -> bool {
        matches!(self.data, TreeData::Mapped { .. })
    }

    /// The tree's nodes.
    pub fn tree(&self) -> Tree<'_> {
        let d = self.data();
        Tree {
            boxes: self.meta.boxes_slice(d),
            indices: self.meta.indices_slice(d),
            items: self.meta.num_items() as usize * 4,
            node: self.meta.node_size() as usize * 4,
            bounds: self.meta.level_bounds(),
        }
    }

    /// Bytes held (the tree's buffer).
    pub fn bytes(&self) -> u64 {
        self.meta.data_buffer_length() as u64
    }

    /// Upper-bound bytes required to pack `n` items (flatbush buffer plus Hilbert sort
    /// scratch), used for pre-admission before calling [`Self::pack`].
    pub fn estimate_bytes(n: usize) -> u64 {
        if n == 0 {
            return 0;
        }
        let n = n as u64;
        let mut level = n;
        let mut nodes = n;
        while level > 1 {
            level = level.div_ceil(u64::from(NODE_SIZE));
            nodes = nodes.saturating_add(level);
        }
        // Flatbush uses two-byte indices below 16,384 nodes.
        let node_bytes = 16 + if nodes < 16_384 { 2 } else { 4 };
        let hilbert = if n > u64::from(NODE_SIZE) {
            // Applying the permutation keeps leaf coordinate and index copies
            // alongside the (Hilbert key, insertion index) tuples.
            n.saturating_mul(node_bytes + size_of::<(u32, u32)>() as u64)
        } else {
            0
        };
        // Leave room for the header and both copies of the level metadata.
        nodes
            .saturating_mul(node_bytes)
            .saturating_add(hilbert)
            .saturating_add(256)
    }

    /// Height of the tree.
    pub fn num_levels(&self) -> usize {
        self.meta.level_bounds().len()
    }

    /// The items whose box intersects one of the CRS84 `windows` (each once); counts the
    /// nodes visited in `nodes`.
    pub fn search(&self, windows: &[[f64; 4]], nodes: &mut u64) -> Vec<u32> {
        let mut out = Vec::new();
        self.search_into(windows, nodes, &mut Vec::new(), &mut out);
        out
    }

    /// Reuse the caller's traversal stack and result storage. A wrapping
    /// longitude interval needs two windows but still visits each leaf once.
    pub fn search_into(
        &self,
        windows: &[[f64; 4]],
        nodes: &mut u64,
        stack: &mut Vec<usize>,
        out: &mut Vec<u32>,
    ) {
        stack.clear();
        out.clear();
        let mut inline = [[0.0; 4]; 2];
        let many;
        let ws = if windows.len() <= inline.len() {
            for (slot, &w) in inline.iter_mut().zip(windows) {
                *slot = round_out(w);
            }
            &inline[..windows.len()]
        } else {
            many = windows.iter().copied().map(round_out).collect::<Vec<_>>();
            &many[..]
        };
        let hits = |b: [f32; 4]| {
            ws.iter()
                .any(|w| b[0] <= w[2] && b[2] >= w[0] && b[1] <= w[3] && b[3] >= w[1])
        };
        let t = self.tree();
        let root = t.root();
        if t.is_item(root) {
            if hits(t.bbox(root)) {
                out.push(t.item(root) as u32);
            }
            return;
        }
        stack.push(root);
        while let Some(n) = stack.pop() {
            *nodes += 1;
            for c in t.children(n) {
                if !hits(t.bbox(c)) {
                    continue;
                }
                if t.is_item(c) {
                    out.push(t.item(c) as u32);
                } else {
                    stack.push(c);
                }
            }
        }
    }

    /// Synchronous dual-tree R-tree join returning every pair `(item_a, item_b)` of
    /// insertion indices whose `f32` boxes overlap.
    pub fn join_trees(&self, other: &PackedTree, nodes: &mut u64) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        let ta = self.tree();
        let tb = other.tree();
        let (ra, rb) = (ta.root(), tb.root());
        if !boxes_overlap(ta.bbox(ra), tb.bbox(rb)) {
            return out;
        }
        let _ = self.dual_tree_subtree::<std::convert::Infallible>(
            other,
            (ra, rb),
            nodes,
            &mut || Ok(()),
            &mut |ev| {
                if let SubtreeEvent::Leaf(ia, ib) = ev {
                    out.push((ia, ib));
                }
                Ok(())
            },
        );
        out
    }

    /// Expand the top levels of a dual-tree join in BFS order until either the join is
    /// finished or at least `min_tasks` independent internal subtree pairs are ready for
    /// parallel workers. Polls `check` every [`DUAL_POLL_STEPS`] expansions, calls
    /// `on_queue_bytes` before growing the internal BFS queue, and delivers leaf pairs
    /// discovered during top-level expansion directly to `on_leaf_pair`.
    pub fn dual_tree_expand<E>(
        &self,
        other: &PackedTree,
        min_tasks: usize,
        nodes: &mut u64,
        on_queue_bytes: &mut impl FnMut(u64) -> Result<(), E>,
        check: &mut impl FnMut() -> Result<(), E>,
        on_leaf_pair: &mut impl FnMut(u32, u32) -> Result<(), E>,
    ) -> Result<Vec<(usize, usize)>, E> {
        let ta = self.tree();
        let tb = other.tree();
        let (ra, rb) = (ta.root(), tb.root());
        if !boxes_overlap(ta.bbox(ra), tb.bbox(rb)) {
            return Ok(Vec::new());
        }
        let init_cap = 16usize;
        on_queue_bytes((init_cap * std::mem::size_of::<(usize, usize)>()) as u64)?;
        let mut queue = std::collections::VecDeque::with_capacity(init_cap);
        queue.push_back((ra, rb));
        let mut steps = 0u64;
        while !queue.is_empty() && queue.len() < min_tasks {
            steps += 1;
            if steps.is_multiple_of(DUAL_POLL_STEPS) {
                check()?;
            }
            let Some((a, b)) = queue.pop_front() else {
                break;
            };
            expand_dual_pair(&ta, &tb, a, b, nodes, &mut |ev| match ev {
                DualEmit::Leaf(ia, ib) => on_leaf_pair(ia, ib),
                DualEmit::Internal(pa, pb) => {
                    if queue.len() == queue.capacity() {
                        let next_cap = next_vec_cap(queue.len(), queue.capacity());
                        on_queue_bytes((next_cap * std::mem::size_of::<(usize, usize)>()) as u64)?;
                        queue.reserve_exact(next_cap - queue.len());
                    }
                    queue.push_back((pa, pb));
                    Ok(())
                }
            })?;
        }
        let out_bytes = (queue.len() * std::mem::size_of::<(usize, usize)>()) as u64;
        let q_bytes = (queue.capacity() * std::mem::size_of::<(usize, usize)>()) as u64;
        on_queue_bytes(q_bytes.saturating_add(out_bytes))?;
        let tasks: Vec<(usize, usize)> = queue.into_iter().collect();
        on_queue_bytes((tasks.capacity() * std::mem::size_of::<(usize, usize)>()) as u64)?;
        Ok(tasks)
    }

    /// Traverse one `(root_a, root_b)` subtree pair of a dual-tree join using DFS with
    /// intersection-box pruning and X-axis plane sweep, polling `check` every
    /// [`DUAL_POLL_STEPS`] expansions and delivering stack-growth byte budgets and
    /// overlapping `(item_a, item_b)` leaf pairs through `on_event`.
    pub fn dual_tree_subtree<E>(
        &self,
        other: &PackedTree,
        root: (usize, usize),
        nodes: &mut u64,
        check: &mut impl FnMut() -> Result<(), E>,
        on_event: &mut impl FnMut(SubtreeEvent) -> Result<(), E>,
    ) -> Result<(), E> {
        let ta = self.tree();
        let tb = other.tree();
        let init_cap = 8usize;
        on_event(SubtreeEvent::StackBytes(
            (init_cap * std::mem::size_of::<(usize, usize)>()) as u64,
        ))?;
        let mut stack = Vec::with_capacity(init_cap);
        stack.push(root);
        let mut steps = 0u64;
        while let Some((a, b)) = stack.pop() {
            steps += 1;
            if steps.is_multiple_of(DUAL_POLL_STEPS) {
                check()?;
            }
            expand_dual_pair(&ta, &tb, a, b, nodes, &mut |ev| match ev {
                DualEmit::Leaf(ia, ib) => on_event(SubtreeEvent::Leaf(ia, ib)),
                DualEmit::Internal(pa, pb) => {
                    if stack.len() == stack.capacity() {
                        let next_cap = next_vec_cap(stack.len(), stack.capacity());
                        on_event(SubtreeEvent::StackBytes(
                            (next_cap * std::mem::size_of::<(usize, usize)>()) as u64,
                        ))?;
                        stack.reserve_exact(next_cap - stack.len());
                    }
                    stack.push((pa, pb));
                    Ok(())
                }
            })?;
        }
        Ok(())
    }

    /// Estimated items whose box intersects one of `windows`: the subtree sizes of the
    /// intersecting nodes of the highest level with at least 256 nodes (an upper bound
    /// within one node per window boundary).
    pub fn estimate(&self, windows: &[[f64; 4]]) -> f64 {
        let t = self.tree();
        let n = self.meta.num_items() as usize;
        let ws: Vec<[f32; 4]> = windows.iter().copied().map(round_out).collect();
        let levels = self.num_levels();
        let mut level = 0;
        for l in (0..levels).rev() {
            if t.level_boxes(l).len() / 4 >= 256 {
                level = l;
                break;
            }
        }
        let boxes = t.level_boxes(level);
        let span = (NODE_SIZE as usize).saturating_pow(level as u32);
        let mut total = 0usize;
        for (j, b) in boxes.as_chunks::<4>().0.iter().enumerate() {
            let hit = ws
                .iter()
                .any(|w| b[0] <= w[2] && b[2] >= w[0] && b[1] <= w[3] && b[3] >= w[1]);
            if hit {
                let lo = j.saturating_mul(span);
                total += j.saturating_add(1).saturating_mul(span).min(n) - lo.min(n);
            }
        }
        total as f64
    }
}

/// A packed tree read through its layout: nodes are positions in `boxes` (four
/// coordinates each), level by level from the items up to the root; a node's index entry
/// is its first child's position, an item's its insertion index.
pub struct Tree<'a> {
    boxes: &'a [f32],
    indices: Indices<'a>,
    /// positions below this are items
    items: usize,
    node: usize,
    bounds: &'a [usize],
}

impl<'a> Tree<'a> {
    pub fn root(&self) -> usize {
        self.boxes.len() - 4
    }

    pub fn bbox(&self, pos: usize) -> [f32; 4] {
        [
            self.boxes[pos],
            self.boxes[pos + 1],
            self.boxes[pos + 2],
            self.boxes[pos + 3],
        ]
    }

    pub fn is_item(&self, pos: usize) -> bool {
        pos < self.items
    }

    /// The insertion index of the item at `pos`.
    pub fn item(&self, pos: usize) -> usize {
        self.indices.get(pos >> 2)
    }

    /// The `[start, end)` coordinate range (step 4) of the children of the node at `pos`.
    #[inline]
    pub fn child_range(&self, pos: usize) -> (usize, usize) {
        let start = self.indices.get(pos >> 2);
        let level_end = self
            .bounds
            .iter()
            .copied()
            .find(|&b| b > start)
            .unwrap_or(self.boxes.len());
        (start, (start + self.node).min(level_end))
    }

    /// The level of the node at `pos` (`0` for leaf items, `1` for leaf parents, ...).
    #[inline]
    pub fn level_of(&self, pos: usize) -> usize {
        if pos < self.items {
            return 0;
        }
        for (l, &bound) in self.bounds.iter().enumerate().skip(1) {
            if pos < bound {
                return l;
            }
        }
        self.bounds.len().saturating_sub(1)
    }

    /// The positions of the children of the node at `pos`.
    pub fn children(&self, pos: usize) -> impl Iterator<Item = usize> + use<> {
        let (start, end) = self.child_range(pos);
        (start..end).step_by(4)
    }

    /// The boxes of level `l` (0: the items), four coordinates each.
    pub fn level_boxes(&self, l: usize) -> &'a [f32] {
        let lo = if l == 0 { 0 } else { self.bounds[l - 1] };
        &self.boxes[lo..self.bounds[l]]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_admits_tree_and_hilbert_scratch() {
        let count = 65_536;
        let tree = PackedTree::pack((0..count).map(|i| {
            let x = i as f32;
            [x, x, x + 1.0, x + 1.0]
        }))
        .unwrap();
        let leaf_copies = count * (size_of::<[f32; 4]>() + size_of::<u32>());
        let hilbert = count * size_of::<(u32, u32)>();
        let peak = tree.bytes() + (leaf_copies + hilbert) as u64;
        assert!(PackedTree::estimate_bytes(count) >= peak);
    }

    #[test]
    fn flatbush_coordinate_limit_precedes_item_limit() {
        #[cfg(target_pointer_width = "64")]
        assert!(fits_layout(1_006_632_960));
        assert!(!fits_layout(1_006_632_961));
        assert!(!fits_layout(1 << 32));
        assert!(
            PackedTree::pack((0..1_006_632_961usize).map(|_| panic!("must not iterate"))).is_none()
        );
    }

    #[test]
    fn layout_matches_geo_index() {
        let boxes: Vec<[f32; 4]> = (0..1000)
            .map(|i| {
                let (x, y) = ((i % 40) as f32, (i / 40) as f32);
                [x, y, x + 0.5, y + 0.5]
            })
            .collect();
        let t = PackedTree::pack(boxes.clone().into_iter()).unwrap();
        let bytes = t.data().to_vec();
        let r = geo_index::rtree::RTreeRef::<f32>::try_new(&bytes).unwrap();
        assert_eq!(t.num_levels(), r.num_levels());
        for l in 0..t.num_levels() {
            assert_eq!(t.tree().level_boxes(l), r.boxes_at_level(l).unwrap());
        }
        // fixed values, so that both readers cannot agree on a changed layout
        let per_level: Vec<usize> = (0..r.num_levels())
            .map(|l| r.boxes_at_level(l).unwrap().len() / 4)
            .collect();
        assert_eq!(per_level, [1000, 63, 4, 1]);
        let root = r.root();
        assert_eq!((root.max_x(), root.max_y()), (39.5, 24.5));
        assert_eq!(root.children().unwrap().count(), 4);
        let mut nodes = 0;
        let mut a = t.search(&[[0.0, 0.0, 1.0, 1.0]], &mut nodes);
        let mut b = r.search(0.0, 0.0, 1.0, 1.0);
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b);
        assert_eq!(a.len(), 4);
        assert!(nodes > 0);
    }

    #[test]
    fn dual_tree_join_matches_brute_force() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next_f32 = || -> f32 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % 10_000) as f32 / 100.0
        };
        let mut make_boxes = |n: usize, span: f32| -> Vec<[f32; 4]> {
            (0..n)
                .map(|_| {
                    let x = next_f32();
                    let y = next_f32();
                    [x, y, x + span, y + span]
                })
                .collect()
        };
        // Covers single-item, exact NODE_SIZE boundary, multi-level, mismatched heights,
        // self-join, coincident boxes, and disjoint clusters.
        let cases = [
            (make_boxes(1, 5.0), make_boxes(1, 5.0)),
            (make_boxes(15, 8.0), make_boxes(16, 8.0)),
            (make_boxes(17, 6.0), make_boxes(17, 6.0)),
            (make_boxes(20, 4.0), make_boxes(400, 4.0)),
            (make_boxes(400, 4.0), make_boxes(20, 4.0)),
            (make_boxes(250, 3.5), make_boxes(250, 3.5)),
            // Coincident boxes (tests tie-breaking in X-axis plane sweep).
            (
                vec![[1.0, 1.0, 2.0, 2.0]; 30],
                vec![[1.0, 1.0, 2.0, 2.0]; 25],
            ),
            // Completely disjoint clusters.
            (
                (0..40)
                    .map(|i| [i as f32, 0.0, i as f32 + 0.5, 0.5])
                    .collect(),
                (0..40)
                    .map(|i| [1000.0 + i as f32, 1000.0, 1000.5 + i as f32, 1000.5])
                    .collect(),
            ),
        ];
        for (ci, (ba, bb)) in cases.iter().enumerate() {
            let ta = PackedTree::pack(ba.iter().copied()).unwrap();
            let tb = PackedTree::pack(bb.iter().copied()).unwrap();

            let mut expected = Vec::new();
            for (i, &a) in ba.iter().enumerate() {
                for (j, &b) in bb.iter().enumerate() {
                    if boxes_overlap(a, b) {
                        expected.push((i as u32, j as u32));
                    }
                }
            }
            expected.sort_unstable();

            // 1. Direct `join_trees`.
            let mut nodes = 0;
            let mut got = ta.join_trees(&tb, &mut nodes);
            got.sort_unstable();
            assert_eq!(got, expected, "case {ci} join_trees");

            // 2. Parallel-style `dual_tree_expand` + `dual_tree_subtree`.
            let mut expanded = Vec::new();
            let mut exp_nodes = 0;
            let tasks = ta
                .dual_tree_expand::<std::convert::Infallible>(
                    &tb,
                    32,
                    &mut exp_nodes,
                    &mut |_| Ok(()),
                    &mut || Ok(()),
                    &mut |ia, ib| {
                        expanded.push((ia, ib));
                        Ok(())
                    },
                )
                .unwrap();
            for root in tasks {
                ta.dual_tree_subtree::<std::convert::Infallible>(
                    &tb,
                    root,
                    &mut exp_nodes,
                    &mut || Ok(()),
                    &mut |ev| {
                        if let SubtreeEvent::Leaf(ia, ib) = ev {
                            expanded.push((ia, ib));
                        }
                        Ok(())
                    },
                )
                .unwrap();
            }
            expanded.sort_unstable();
            assert_eq!(expanded, expected, "case {ci} expand+subtree");

            // 3. Resumable `DualTreeCursor` across small chunk limits.
            for limit in [1usize, 7, 64] {
                let tra = ta.tree();
                let trb = tb.tree();
                let mut cur = DualTreeCursor::open(&tra, &trb);
                let mut streamed = Vec::new();
                let mut cur_nodes = 0;
                loop {
                    let done = cur.next_pairs(&tra, &trb, &mut streamed, limit, &mut cur_nodes);
                    if done {
                        break;
                    }
                }
                assert!(cur.is_done());
                streamed.sort_unstable();
                assert_eq!(streamed, expected, "case {ci} cursor limit={limit}");
            }
        }
    }

    #[test]
    fn dual_tree_polls_cancellation_during_internal_descent_with_no_leaf_hits() {
        // Build two 3-level trees whose root/internal envelopes overlap heavily but whose
        // actual leaves sit in tiny interleaved non-overlapping strips, so internal node
        // expansions run many steps (> 2 * DUAL_POLL_STEPS) without producing leaf pairs.
        let n = 2_500usize;
        let ba: Vec<[f32; 4]> = (0..n)
            .map(|i| {
                let x = (i as f32) * 2.0;
                [x, 0.0, x + 0.5, 100.0]
            })
            .collect();
        let bb: Vec<[f32; 4]> = (0..n)
            .map(|i| {
                let x = (i as f32) * 2.0 + 1.0;
                [x, 0.0, x + 0.5, 100.0]
            })
            .collect();
        let ta = PackedTree::pack(ba.into_iter()).unwrap();
        let tb = PackedTree::pack(bb.into_iter()).unwrap();

        let mut polls = 0usize;
        let mut nodes = 0u64;
        let res = ta.dual_tree_subtree(
            &tb,
            (ta.tree().root(), tb.tree().root()),
            &mut nodes,
            &mut || {
                polls += 1;
                if polls >= 2 { Err("cancelled") } else { Ok(()) }
            },
            &mut |_| Ok(()),
        );
        assert_eq!(res, Err("cancelled"));
        assert!(polls >= 2);

        let tra = ta.tree();
        let trb = tb.tree();
        let mut cur = DualTreeCursor::open(&tra, &trb);
        let mut buf = Vec::new();
        let mut cur_polls = 0usize;
        let mut cur_nodes = 0u64;
        let cres = cur.next_pairs_checked(
            (&tra, &trb),
            &mut buf,
            256,
            &mut cur_nodes,
            &mut |_, _| Ok(()),
            &mut || {
                cur_polls += 1;
                if cur_polls >= 2 {
                    Err("cancelled")
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(cres, Err("cancelled"));
        assert!(buf.is_empty());
    }
}

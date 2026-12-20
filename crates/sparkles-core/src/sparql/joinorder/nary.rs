//! Plan one wide connected group without enumerating adjacent pairs. Consecutive
//! holders of a variable form a chain, so each quad pattern has at most eight
//! neighbours even at a hub. Cutting a spanning tree near its centre keeps both
//! halves connected. Each side therefore joins on a real key, even for shuffled
//! chains, cycles and stars joined at a bridge.
use super::{Expr, FxHashMap, Node, PlanCredit, Planner, Result, VarId};

const NONE: usize = usize::MAX;

struct Link {
    to: usize,
    key: VarId,
    next: usize,
}

struct Group<'a> {
    items: &'a mut [Vec<Node>],
    head: Vec<usize>,
    links: Vec<Link>,
    parent: Vec<usize>,
    size: Vec<usize>,
    stack: Vec<usize>,
}

pub(super) fn order(
    pl: &Planner,
    items: &mut [Vec<Node>],
    filters: &mut Vec<Expr>,
) -> Result<Node> {
    let n = items.len();
    let slots = items.iter().map(|paths| paths[0].vars.len()).sum::<usize>();
    let _credit = PlanCredit::new(pl, super::GROUP_PHASE, |layout| {
        layout.map::<VarId, usize>(slots)?;
        layout.slots::<Link>(slots.saturating_mul(2))?;
        layout.slots::<usize>(n.saturating_mul(5))
    })?;
    let mut order: Vec<_> = (0..n).collect();
    order.sort_unstable_by(|&a, &b| items[a][0].est.total_cmp(&items[b][0].est).then(a.cmp(&b)));
    let mut last = FxHashMap::with_capacity_and_hasher(slots, Default::default());
    let mut head = vec![NONE; n];
    let mut links = Vec::with_capacity(2 * slots);
    for &i in &order {
        pl.ctx.check()?;
        for &key in &items[i][0].vars {
            if let Some(j) = last.insert(key, i) {
                for (from, to) in [(i, j), (j, i)] {
                    links.push(Link {
                        to,
                        key,
                        next: head[from],
                    });
                    head[from] = links.len() - 1;
                }
            }
        }
    }
    Group {
        items,
        head,
        links,
        parent: vec![0; n],
        size: vec![0; n],
        stack: Vec::with_capacity(n),
    }
    .build(pl, &mut order, filters, None)
}

impl Group<'_> {
    /// Write a DFS preorder into the group's own index slice. Only unvisited
    /// members of this slice have parent NONE. The subtree of each node is
    /// contiguous, so a single rotation isolates the most even cut.
    fn split(&mut self, pl: &Planner, order: &mut [usize]) -> Result<(usize, VarId)> {
        for &i in order.iter() {
            self.parent[i] = NONE;
            self.size[i] = 1;
        }
        let root = order[0];
        self.parent[root] = root;
        self.stack.push(root);
        let mut at = 0usize;
        while let Some(i) = self.stack.pop() {
            if at.is_multiple_of(256) {
                pl.ctx.check()?;
            }
            order[at] = i;
            at += 1;
            let mut link = self.head[i];
            while link != NONE {
                let Link { to, next, .. } = self.links[link];
                if self.parent[to] == NONE {
                    self.parent[to] = i;
                    self.stack.push(to);
                }
                link = next;
            }
        }
        debug_assert_eq!(at, order.len());
        let mut cut = 1;
        let mut best = order.len();
        for pos in (1..order.len()).rev() {
            let i = order[pos];
            let size = self.size[i];
            self.size[self.parent[i]] += size;
            let larger = size.max(order.len() - size);
            if larger < best {
                best = larger;
                cut = pos;
            }
        }
        let i = order[cut];
        let mut link = self.head[i];
        while self.links[link].to != self.parent[i] {
            link = self.links[link].next;
        }
        // Keep the first (most selective) member in the left group.
        order[cut..].rotate_left(self.size[i]);
        Ok((order.len() - self.size[i], self.links[link].key))
    }

    fn build(
        &mut self,
        pl: &Planner,
        order: &mut [usize],
        filters: &mut Vec<Expr>,
        key: Option<VarId>,
    ) -> Result<Node> {
        pl.ctx.check()?;
        let node = if let [i] = order {
            let paths = &mut self.items[*i];
            let pos = paths
                .iter()
                .position(|path| path.sorted.first().copied() == key)
                .unwrap_or(0);
            paths.swap_remove(pos)
        } else {
            let (cut, key) = self.split(pl, order)?;
            let (a, b) = order.split_at_mut(cut);
            let left = self.build(pl, a, filters, Some(key))?;
            let right = self.build(pl, b, filters, Some(key))?;
            super::cheapest_step(left, right, pl)?
        };
        pl.place_filters(node, filters)
    }
}

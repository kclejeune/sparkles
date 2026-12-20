//! Plan a wide group without enumerating adjacent pairs. Consecutive holders
//! of a variable form a chain. A quad has at most eight neighbours, so a
//! balanced edge cut keeps both halves connected. Wider inputs (VALUES,
//! subqueries and OPTIONAL) may require grouping branches at a vertex.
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
    preorder: Vec<usize>,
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
        layout.slots::<usize>(n.saturating_mul(6))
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
        preorder: Vec::with_capacity(n),
    }
    .build(pl, &mut order, filters, None, 1)
}

impl Group<'_> {
    /// Preorder keeps a subtree contiguous. A previous vertex cut can
    /// leave a forest. Link its other roots to the first root for sizing
    /// only. The actual join keys always come from the two child plans.
    fn split(&mut self, pl: &Planner, order: &mut [usize]) -> Result<(usize, Option<VarId>)> {
        let n = order.len();
        for &i in order.iter() {
            self.parent[i] = NONE;
            self.size[i] = 1;
        }
        self.preorder.clear();
        for &root in order.iter() {
            if self.parent[root] != NONE {
                continue;
            }
            self.parent[root] = order[0];
            self.stack.push(root);
            while let Some(i) = self.stack.pop() {
                if self.preorder.len().is_multiple_of(256) {
                    pl.ctx.check()?;
                }
                self.preorder.push(i);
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
        }
        order.copy_from_slice(&self.preorder);
        let mut cut = 1;
        let mut best = n;
        for pos in (1..n).rev() {
            let i = order[pos];
            let size = self.size[i];
            self.size[self.parent[i]] += size;
            let larger = size.max(n - size);
            if larger < best {
                best = larger;
                cut = pos;
            }
        }
        let (start, count) = if n - best >= super::min_partition(n) {
            (cut, self.size[order[cut]])
        } else {
            // The deepest subtree holding more than half the group has
            // the centroid at its root. No incident edge cuts off even
            // (n-1)/8, so collect whole child subtrees until we have a
            // quarter. Their joint size stays below half. Keep the hub
            // exactly once, even when it contains duplicate bindings.
            let hub = order.iter().rposition(|&i| self.size[i] > n / 2).unwrap();
            let start = hub + 1;
            let mut count = 0;
            while count < n.div_ceil(4) {
                count += self.size[order[start + count]];
            }
            (start, count)
        };
        let i = order[start];
        let mut link = self.head[i];
        while link != NONE && self.links[link].to != self.parent[i] {
            link = self.links[link].next;
        }
        let key = self.links.get(link).map(|l| l.key);
        order[start..].rotate_left(count);
        Ok((n - count, key))
    }

    fn build(
        &mut self,
        pl: &Planner,
        order: &mut [usize],
        filters: &mut Vec<Expr>,
        key: Option<VarId>,
        depth: usize,
    ) -> Result<Node> {
        crate::sparql::depth::check_plan(depth)?;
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
            let left = self.build(pl, a, filters, key, depth + 1)?;
            let right = self.build(pl, b, filters, key, depth + 1)?;
            super::cheapest_step(left, right, pl)?
        };
        pl.place_filters(node, filters)
    }
}

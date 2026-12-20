//! Plan a wide group without enumerating adjacent pairs. Consecutive holders
//! of a variable form a chain. A quad has at most eight neighbours, so a
//! balanced edge cut keeps both halves connected. Wider inputs (VALUES,
//! subqueries and OPTIONAL) can require joining branches one by one.
use super::{Charge, Expr, FxHashMap, Node, PlanCredit, Planner, Result, VarId};
use crate::sparql::{depth, plan::Kind, table::Table};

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
    retained: Option<Charge<'a>>,
}

pub(super) fn order(
    pl: &Planner,
    items: &mut Vec<Vec<Node>>,
    filters: &mut Vec<Expr>,
) -> Result<Node> {
    split_singletons(pl, items)?;
    let n = items.len();
    let slots = items.iter().map(|paths| paths[0].vars.len()).sum::<usize>();
    let credit = PlanCredit::new(pl, super::GROUP_PHASE, |layout| {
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
    // One charge for the group. A failed build releases it with the
    // partial plan. Only a completed plan transfers it to its owner.
    let mut group = Group {
        retained: credit.plan.as_ref().map(Charge::part),
        items,
        head,
        links,
        parent: vec![0; n],
        size: vec![0; n],
        stack: Vec::with_capacity(n),
    };
    let node = group.build(pl, &mut order, filters, None, 1)?;
    pl.retain_plan_scratch(group.retained)?;
    Ok(node)
}

fn singleton(paths: &[Node]) -> Option<&Table> {
    let [node] = paths else { return None };
    let Kind::Values(table) = &node.kind else {
        return None;
    };
    (table.len == 1 && node.certain.len() == table.vars.len()).then_some(table)
}

/// An intact input holding all the singleton's keys already connects its
/// branches. Splitting would turn one keyed join into a chain along it.
fn covered(pl: &Planner, items: &[Vec<Node>], vars: &[VarId]) -> Result<bool> {
    for paths in items {
        let other = &paths[0].vars;
        if other.len() < vars.len() || singleton(paths).is_some() {
            continue;
        }
        pl.ctx.check()?;
        let _credit = PlanCredit::new(pl, super::GROUP_PHASE, |layout| {
            layout.map::<VarId, ()>(other.len())
        })?;
        let keys = super::plan::VarSet::new(other, vars.len());
        if vars.iter().all(|v| keys.contains(v)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A fully bound singleton is the natural join of overlapping projections
/// of its one row. Share one column between neighbours so even a 10,000-key
/// binding has a bounded-degree representation. Never factor a bag of rows
/// this way: joining projections could mix tuples or multiply duplicates.
fn split_singletons(pl: &Planner, items: &mut Vec<Vec<Node>>) -> Result<()> {
    let original = items.len();
    let widest_intact = items
        .iter()
        .filter(|paths| singleton(paths).is_none())
        .map(|paths| paths[0].vars.len())
        .max()
        .unwrap_or(0);
    for i in 0..original {
        let Some(table) = singleton(&items[i]) else {
            continue;
        };
        let width = table.vars.len();
        let parts = super::singleton_parts(width);
        if parts == 1 || (width <= widest_intact && covered(pl, &items[..original], &table.vars)?) {
            continue;
        }
        let credit = PlanCredit::new(pl, super::GROUP_PHASE, |layout| {
            layout.slots::<Vec<Node>>(items.len() + parts - 1)?;
            layout.slots::<Node>(parts)?;
            for _ in 0..parts {
                layout.slots::<VarId>(3 * 4)?;
                layout.slots::<Vec<crate::id::Id>>(4)?;
                layout.slots::<crate::id::Id>(4)?;
                layout.map::<VarId, f64>(4)?;
                layout.add(8)?;
            }
            Ok(())
        })?;
        items.reserve_exact(parts - 1);
        let Kind::Values(table) = items[i].pop().unwrap().kind else {
            unreachable!()
        };
        for start in (0..width - 1).step_by(3) {
            pl.ctx.check()?;
            let end = (start + 4).min(width);
            let vars = table.vars[start..end].to_vec();
            let part = Table {
                vars: vars.clone(),
                cols: table.cols[start..end].to_vec(),
                len: 1,
                sorted: Vec::new(),
            };
            let leaf = Node::leaf(Kind::Values(part), vars, 1.0, "1 row".into());
            if start == 0 {
                items[i].push(leaf);
            } else {
                items.push(vec![leaf]);
            }
        }
        if let Some(held) = credit.prep {
            pl.retain_planning(held);
        }
        pl.retain_plan_scratch(credit.plan)?;
    }
    Ok(())
}

enum Split {
    Edge { cut: usize, key: VarId },
    Hub,
}

impl Group<'_> {
    fn parent_key(&self, i: usize) -> VarId {
        let mut link = self.head[i];
        while self.links[link].to != self.parent[i] {
            link = self.links[link].next;
        }
        self.links[link].key
    }

    /// Both sides of every cut are connected. Preorder makes each child
    /// subtree contiguous, with the complement connected through its parent.
    fn split(&mut self, pl: &Planner, order: &mut [usize]) -> Result<Split> {
        let n = order.len();
        for &i in order.iter() {
            self.parent[i] = NONE;
            self.size[i] = 1;
        }
        let root = order[0];
        self.parent[root] = root;
        self.stack.push(root);
        for (pos, slot) in order.iter_mut().enumerate() {
            if pos.is_multiple_of(256) {
                pl.ctx.check()?;
            }
            let i = self.stack.pop().expect("connected join group");
            *slot = i;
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
        if n - best >= super::min_partition(n) {
            let i = order[cut];
            let count = self.size[i];
            order[cut..].rotate_left(count);
            Ok(Split::Edge {
                cut: n - count,
                key: self.parent_key(i),
            })
        } else {
            // Move the centroid first, followed by its child subtrees.
            // The remainder, if any, is the branch through its parent.
            let hub = order.iter().rposition(|&i| self.size[i] > n / 2).unwrap();
            order.rotate_left(hub);
            Ok(Split::Hub)
        }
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
        if let [i] = order {
            let paths = &mut self.items[*i];
            let pos = paths
                .iter()
                .position(|path| path.sorted.first().copied() == key)
                .unwrap_or(0);
            return pl.place_filters(paths.swap_remove(pos), filters);
        }
        if let Split::Edge { cut, key } = self.split(pl, order)? {
            let (a, b) = order.split_at_mut(cut);
            let left = self.build(pl, a, filters, Some(key), depth + 1)?;
            let right = self.build(pl, b, filters, Some(key), depth + 1)?;
            return pl.place_filters(
                super::cheapest_step(left, right, pl, self.retained.as_ref())?,
                filters,
            );
        }

        // A cut between independent branches would require a Cartesian
        // product. Keep the hub once and fold branches into it iteratively.
        // Refuse an impossible spine before allocating its growing metadata.
        let hub = order[0];
        let end = self.size[hub];
        let branches = order[1..end]
            .iter()
            .filter(|&&i| self.parent[i] == hub)
            .count()
            + usize::from(end < order.len());
        depth::check_plan(depth + branches)?;
        let mut acc = self.build(pl, &mut order[..1], filters, key, depth + 1)?;
        let mut pos = 1;
        while pos < order.len() {
            let (next, edge) = if pos < end {
                let child = order[pos];
                (pos + self.size[child], self.parent_key(child))
            } else {
                (order.len(), self.parent_key(hub))
            };
            let branch = self.build(pl, &mut order[pos..next], filters, Some(edge), depth + 1)?;
            acc = pl.place_filters(
                super::cheapest_step(acc, branch, pl, self.retained.as_ref())?,
                filters,
            )?;
            depth::check_plan(depth - 1 + acc.depth())?;
            pos = next;
        }
        Ok(acc)
    }
}

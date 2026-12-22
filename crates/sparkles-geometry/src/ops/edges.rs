//! Immutable edge directory for simple polygon shells. The index only clips
//! the search. Every orientation uses the original double precision coordinates.
use super::cells::Side;
use crate::tree::{PackedTree, Tree, boxes_overlap, round_out};
use georust::kernels::{Kernel, Orientation, RobustKernel};
use georust::{Coord, Geometry, Intersects, Line, Rect};

pub(super) struct Edges(PackedTree);

// The recursion is bounded by the height of the packed tree. A failed
// certificate stops traversal and leaves the decision to Relate.
fn visit(
    tree: &Tree<'_>,
    pos: usize,
    window: [f32; 4],
    f: &mut impl FnMut(usize) -> Option<()>,
) -> Option<()> {
    if !boxes_overlap(window, tree.bbox(pos)) {
        return Some(());
    }
    if tree.is_item(pos) {
        return f(tree.item(pos));
    }
    for child in tree.children(pos) {
        visit(tree, child, window, f)?;
    }
    Some(())
}

fn bounds(l: Line) -> [f32; 4] {
    round_out([
        l.start.x.min(l.end.x),
        l.start.y.min(l.end.y),
        l.start.x.max(l.end.x),
        l.start.y.max(l.end.y),
    ])
}

impl Edges {
    pub(super) fn build(g: &Geometry) -> Option<Self> {
        let Geometry::Polygon(p) = g else { return None };
        let ring = &p.exterior().0;
        if !p.interiors().is_empty()
            || ring.len() < 4
            || ring.first() != ring.last()
            || ring
                .iter()
                .any(|c| !(c.x as f32).is_finite() || !(c.y as f32).is_finite())
        {
            return None;
        }
        let n = ring.len() - 1;
        let line = |i: usize| Line::new(ring[i], ring[i + 1]);
        let packed = PackedTree::pack((0..n).map(|i| bounds(line(i))))?;
        let tree = packed.tree();
        // Reject backtracking, repeated points and non-adjacent contacts.
        // Abandon the optional index on adversarially dense envelopes.
        let mut remaining = n.saturating_mul(32);
        for i in 0..n {
            let a = line(i);
            let b = line((i + 1) % n);
            if a.start == a.end || a.intersects(&b.end) || b.intersects(&a.start) {
                return None;
            }
            visit(&tree, tree.root(), bounds(a), &mut |j| {
                remaining = remaining.checked_sub(1)?;
                if j > i + 1 && !(i == 0 && j == n - 1) && a.intersects(&line(j)) {
                    return None;
                }
                Some(())
            })?;
        }
        Some(Self(packed))
    }

    pub(super) fn bytes(&self) -> usize {
        self.0.data().len()
    }

    // When the entire closed box misses the boundary, connectedness makes
    // one corner representative of every point in it, including multipart
    // input. For a point, test boundary contact during the ray walk itself.
    pub(super) fn side(&self, g: &Geometry, rect: Rect) -> Option<Side> {
        let Geometry::Polygon(p) = g else { return None };
        let ring = &p.exterior().0;
        let tree = self.0.tree();
        let q: Coord = rect.min();
        let hi = rect.max();
        if ![q.x, q.y, hi.x, hi.y].iter().all(|x| x.is_finite()) {
            return None;
        }
        if q != hi {
            visit(
                &tree,
                tree.root(),
                round_out([q.x, q.y, hi.x, hi.y]),
                &mut |i| (!rect.intersects(&Line::new(ring[i], ring[i + 1]))).then_some(()),
            )?;
        }
        let mut winding = 0i64;
        visit(
            &tree,
            tree.root(),
            round_out([q.x, q.y, f64::from(f32::MAX), q.y]),
            &mut |i| {
                let (a, b) = (ring[i], ring[i + 1]);
                if q.y < a.y.min(b.y) || q.y > a.y.max(b.y) || q.x > a.x.max(b.x) {
                    return Some(());
                }
                match RobustKernel::orient2d(a, b, q) {
                    Orientation::Collinear if q.x >= a.x.min(b.x) => return None,
                    Orientation::CounterClockwise if a.y <= q.y && q.y < b.y => winding += 1,
                    Orientation::Clockwise if b.y <= q.y && q.y < a.y => winding -= 1,
                    _ => {}
                }
                Some(())
            },
        )?;
        Some(if winding == 0 {
            Side::Outside
        } else {
            Side::Inside
        })
    }
}

#[test]
fn ray_uses_the_actual_ordinate_and_defers_contact() {
    fn shareable<T: Send + Sync>() {}
    shareable::<Edges>();
    let g = super::wkt("POLYGON((-1 0.5, 2 0.5, 2 2, -1 2, -1 0.5))").g;
    let index = Edges::build(&g).unwrap();
    let at = |y| index.side(&g, Rect::new((0.5, y), (0.5, y)));
    assert_eq!(at(0.25), Some(Side::Outside));
    assert_eq!(at(0.75), Some(Side::Inside));
    assert_eq!(at(0.5), None);
    assert_eq!(index.side(&g, Rect::new((0., 0.), (1., 1.))), None);
    assert!(Edges::build(&super::wkt("POLYGON((0 0,2 2,0 2,2 0,0 0))").g).is_none());
}

//! Exact tests on rectangular regions. The tree's rounded envelopes can
//! select candidates, but only the original coordinates can prove contact.
use super::georust::{Coord, Geometry, Rect};
use super::{Geom, Relation};

// Keep differences and their products in the normal range of the scalar
// orientation test, including differences between adjacent ordinates.
fn safe(x: f64) -> bool {
    x == 0.0 || (1e-100..=1e100).contains(&x.abs())
}

/// Four monotone runs along alternating axes, closed at the first corner,
/// prove a positive-area rectangle. Accept collinear subdivisions (including
/// county borders) but defer reversals, repeated vertices and mid-side starts.
/// Bound the work on arbitrary shells as in the point-in-state join.
pub(super) fn shell(mut ring: impl ExactSizeIterator<Item = Coord>) -> Option<Rect> {
    if !(5..=129).contains(&ring.len()) {
        return None;
    }
    let start = ring.next()?;
    let mut a = start;
    let mut opposite = start;
    let mut runs = 0;
    let mut previous = None;
    for b in ring {
        if !safe(a.x) || !safe(a.y) {
            return None;
        }
        let direction = match (a.x == b.x, a.y == b.y) {
            (true, false) => (true, b.y > a.y),
            (false, true) => (false, b.x > a.x),
            _ => return None,
        };
        if previous != Some(direction) {
            if previous.is_some_and(|(vertical, _)| vertical == direction.0) {
                return None;
            }
            previous = Some(direction);
            runs += 1;
            if runs == 3 {
                opposite = a;
            } else if runs > 4 {
                return None;
            }
        }
        a = b;
    }
    (runs == 4 && a == start).then(|| Rect::new(start, opposite))
}

pub(super) fn of(g: &Geom) -> Option<Rect> {
    if g.empty {
        return None;
    }
    match &g.g {
        Geometry::Polygon(p) if p.interiors().is_empty() => shell(p.exterior().0.iter().copied()),
        Geometry::Rect(r)
            if r.min().x < r.max().x
                && r.min().y < r.max().y
                && [r.min().x, r.min().y, r.max().x, r.max().y]
                    .into_iter()
                    .all(safe) =>
        {
            Some(*r)
        }
        _ => None,
    }
}

pub(super) fn contains_point(region: &Geom, point: &Geom) -> Option<bool> {
    let Geometry::Point(q) = &point.g else {
        return None;
    };
    if point.empty || !safe(q.x()) || !safe(q.y()) || !super::join::same_frame(region, point) {
        return None;
    }
    let r = of(region)?;
    Some(r.min().x < q.x() && q.x() < r.max().x && r.min().y < q.y() && q.y() < r.max().y)
}

pub(super) fn relation(a: &Geom, b: &Geom, r: Relation) -> Option<bool> {
    if !super::join::same_frame(a, b) {
        return None;
    }
    Some(holds(of(a)?, of(b)?, r))
}

/// For two non-degenerate boxes, contact means their closed projections
/// intersect on both axes but their open projections do not. Proper parts
/// are tangential exactly when at least one supporting side is shared.
pub(super) fn holds(a: Rect, b: Rect, r: Relation) -> bool {
    use Relation::*;
    let (lo, hi, p, q) = (a.min(), a.max(), b.min(), b.max());
    let apart = hi.x < p.x || q.x < lo.x || hi.y < p.y || q.y < lo.y;
    let contact = hi.x == p.x || q.x == lo.x || hi.y == p.y || q.y == lo.y;
    let within = p.x <= lo.x && p.y <= lo.y && hi.x <= q.x && hi.y <= q.y;
    let contains = lo.x <= p.x && lo.y <= p.y && q.x <= hi.x && q.y <= hi.y;
    let shared = lo.x == p.x || lo.y == p.y || hi.x == q.x || hi.y == q.y;
    match r {
        SfEquals | EhEquals | Rcc8Eq => within && contains,
        SfDisjoint | EhDisjoint | Rcc8Dc => apart,
        SfIntersects => !apart,
        SfTouches | EhMeet | Rcc8Ec => !apart && contact,
        SfWithin => within,
        SfContains => contains,
        SfOverlaps | EhOverlap | Rcc8Po => !apart && !contact && !within && !contains,
        SfCrosses => false,
        EhCovers | Rcc8Tppi => contains && !within && shared,
        EhCoveredBy | Rcc8Tpp => within && !contains && shared,
        EhInside | Rcc8Ntpp => within && !shared,
        EhContains | Rcc8Ntppi => contains && !shared,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::{WKT_LITERAL, ops::relate, parse, persist};

    fn geometry(s: &str) -> Geom {
        parse(s, WKT_LITERAL).unwrap()
    }

    #[test]
    fn rectangle_contacts_agree_with_all_scalar_relations() {
        // Two edges per side, as in the county self-join.
        let a = geometry("POLYGON((2 2,3 2,5 2,5 3,5 5,3 5,2 5,2 3,2 2))");
        let spans = [
            (0, 1),
            (0, 2),
            (0, 4),
            (0, 6),
            (2, 5),
            (2, 4),
            (3, 4),
            (3, 6),
            (5, 6),
        ];
        for (x, u) in spans {
            for (y, v) in spans {
                let b = geometry(&format!(
                    "POLYGON(({x} {y},{x} {v},{u} {v},{u} {y},{x} {y}))"
                ));
                for (a, b) in [(&a, &b), (&b, &a)] {
                    for r in Relation::ALL {
                        assert_eq!(
                            relation(a, b, r),
                            Some(relate::relation(a, b, r).unwrap()),
                            "{r:?} {:?} {:?}",
                            a.g,
                            b.g
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn record_requires_a_whole_rectangular_shell() {
        for (s, yes) in [
            ("POLYGON((0 0,1 0,1 1,0 1,0 0))", true),
            ("POLYGON((0 0,0 1,0 2,2 2,2 0,0 0))", true),
            ("POLYGON((0 0,1 0,1 0,0 0,0 0))", false),
            ("POLYGON((1 1,1 1,1 1,1 1,1 1))", false),
            ("POLYGON((0 0,2 0,1 0,1 1,0 1,0 0))", false),
            ("POLYGON((0 0,2 0,1 1,0 1,0 0))", false),
            (
                "POLYGON((0 0,4 0,4 4,0 4,0 0),(1 1,1 2,2 2,2 1,1 1))",
                false,
            ),
            ("LINESTRING(0 0,1 0,1 1,0 1,0 0)", false),
            ("POLYGON EMPTY", false),
        ] {
            let g = geometry(s);
            assert_eq!(of(&g).is_some(), yes, "{s}");
            let mut data = Vec::new();
            persist::encode(&g, &mut data).unwrap();
            assert_eq!(persist::rectangle(&data, g.vertices), of(&g), "{s}");
            assert!(persist::rectangle(&data, g.vertices + 1).is_none());
            for n in 0..data.len() {
                assert!(persist::rectangle(&data[..n], g.vertices).is_none());
            }
            data.push(0);
            assert!(persist::rectangle(&data, g.vertices).is_none());
        }
    }

    #[test]
    fn exact_contact_uses_original_coordinates_in_a_common_frame() {
        let a = geometry("POLYGON((10 50,12 50,12 51,10 51,10 50))");
        let b = geometry(
            "<http://www.opengis.net/def/crs/EPSG/0/4326> POLYGON((50 12,51 12,51 13,50 13,50 12))",
        );
        assert_eq!(relation(&a, &b, Relation::SfTouches), Some(true));
        for x in [12.0f64.next_down(), 12.0f64.next_up()] {
            let b = geometry(&format!("POLYGON(({x} 50,{x} 51,13 51,13 50,{x} 50))"));
            assert_eq!(relation(&a, &b, Relation::SfTouches), Some(false));
            assert_eq!(relation(&a, &b, Relation::SfIntersects), Some(x < 12.0));
        }
        for crs in ["http://www.opengis.net/def/crs/EPSG/0/3857", "urn:unknown"] {
            let b = geometry(&format!("<{crs}> POLYGON((12 50,12 51,13 51,13 50,12 50))"));
            assert_eq!(relation(&a, &b, Relation::SfTouches), None);
        }
    }
}

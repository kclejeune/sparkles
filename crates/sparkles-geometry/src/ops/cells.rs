//! A cell grid over a region, which decides most tests of small geometries against it
//! without the exact computation.
//!
//! The grid covers the region's envelope. A cell that an edge of the region passes
//! through, or comes close to, is a boundary cell. Every other cell is entirely in the
//! region's interior or entirely outside it: cells connected without crossing a boundary
//! cell are on the same side, so one point-in-polygon test per connected group decides
//! them all. A geometry whose envelope covers only interior cells lies in the region's
//! interior, and one whose envelope covers only outside cells (or lies off the grid) is
//! disjoint from it. Anything else needs the exact test.
//!
//! The idea is QLever's, whose spatial joins approximate regions by grid cells; nothing
//! of its code is used.

use georust::algorithm::buffer::{BufferStyle, LineCap, LineJoin};
use georust::{
    Area, BoundingRect, Buffer, ConvexHull, Coord, Geometry, Intersects, LineString, Polygon, Rect,
    Simplify,
};

/// Regions with fewer vertices are tested exactly: their tests are cheap already.
pub const MIN_VERTICES: u32 = 32;
/// Maximum vertices kept across a region's simplified outer approximation.
pub const MAX_OUTER_VERTICES: usize = 64;
/// Maximum disjoint interior rectangles merged from the cell grid's interior cells.
pub const MAX_INTERIOR_RECTS: usize = 8;
/// Version of the [`RegionApprox`] approximation layout (hashed into index identity).
pub const APPROX_VERSION: u32 = 1;
/// Cells per axis, at most.
const MAX_SIDE: usize = 256;
/// Cells per axis, at least.
const MIN_SIDE: usize = 8;

const OUTSIDE: u8 = 0;
const INSIDE: u8 = 1;
const BOUNDARY: u8 = 2;
const UNSET: u8 = 3;

/// Where a geometry's envelope lies relative to the region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// in the region's interior
    Inside,
    /// disjoint from the region
    Outside,
}

/// The cells of one region.
#[derive(Clone, Debug)]
pub struct CellGrid {
    min: Coord<f64>,
    /// cell width and height
    w: f64,
    h: f64,
    nx: usize,
    ny: usize,
    // Adjacent planes hold the low and high bits of 64 consecutive cells.
    cells: Vec<[u64; 2]>,
}

/// Complete spatial approximation for an indexed region (polygon or multipolygon with at
/// least [`MIN_VERTICES`] vertices):
///
/// 1. [`CellGrid`]: classifies cells across the envelope as interior, outside or boundary.
/// 2. `outer`: conservative simplified outer polygon(s) (Douglas-Peucker on an outward
///    buffer, at most [`MAX_OUTER_VERTICES`] vertices total) satisfying `g ⊆ outer`.
/// 3. `interior_rects`: up to [`MAX_INTERIOR_RECTS`] disjoint axis-aligned rectangles
///    merged from the grid's interior cells, each strictly inside `Int(g)`.
#[derive(Clone, Debug)]
pub struct RegionApprox {
    pub grid: CellGrid,
    pub outer: Vec<Polygon<f64>>,
    pub interior_rects: Vec<[f64; 4]>,
}

impl CellGrid {
    fn get(&self, i: usize) -> u8 {
        let [lo, hi] = self.cells[i / 64];
        let bit = i % 64;
        ((lo >> bit) & 1 | ((hi >> bit) & 1) << 1) as u8
    }

    // Flood fill and edge marking only transition from UNSET, or mark
    // the same boundary repeatedly.
    fn mark(&mut self, i: usize, value: u8) {
        let mask = !(1 << (i % 64));
        let planes = &mut self.cells[i / 64];
        if value & 1 == 0 {
            planes[0] &= mask;
        }
        if value & 2 == 0 {
            planes[1] &= mask;
        }
    }

    /// Grid dimensions `(nx, ny)` chosen by [`CellGrid::build`] for `g` and `vertices`,
    /// or `None` when no cell grid would be built.
    fn dims(g: &Geometry<f64>, vertices: u32) -> Option<(usize, usize)> {
        if vertices < MIN_VERTICES {
            return None;
        }
        if !matches!(g, Geometry::Polygon(_) | Geometry::MultiPolygon(_)) {
            return None;
        }
        let rect = georust::BoundingRect::bounding_rect(g)?;
        let (min, max) = (rect.min(), rect.max());
        let (dx, dy) = (max.x - min.x, max.y - min.y);
        if !(dx > 0.0 && dy > 0.0 && dx.is_finite() && dy.is_finite()) {
            return None;
        }
        // 16 cells per vertex, in the envelope's proportions: a few boundary cells per
        // edge, most cells decided
        let n = (16.0 * f64::from(vertices)).clamp(256.0, (MAX_SIDE * MAX_SIDE) as f64);
        let aspect = dx / dy;
        let nx = ((n * aspect).sqrt().round() as usize).clamp(MIN_SIDE, MAX_SIDE);
        let ny = ((n / aspect).sqrt().round() as usize).clamp(MIN_SIDE, MAX_SIDE);
        Some((nx, ny))
    }

    /// The grid of a polygon or multipolygon with at least [`MIN_VERTICES`] vertices
    /// (`None` for other geometries, or a degenerate envelope).
    pub fn build(g: &Geometry<f64>, vertices: u32) -> Option<CellGrid> {
        let (nx, ny) = Self::dims(g, vertices)?;
        let polys: Vec<&Polygon<f64>> = match g {
            Geometry::Polygon(p) => vec![p],
            Geometry::MultiPolygon(m) => m.0.iter().collect(),
            _ => return None,
        };
        let rect = georust::BoundingRect::bounding_rect(g)?;
        let (min, max) = (rect.min(), rect.max());
        let (dx, dy) = (max.x - min.x, max.y - min.y);
        let mut grid = CellGrid {
            min,
            w: dx / nx as f64,
            h: dy / ny as f64,
            nx,
            ny,
            cells: vec![[u64::MAX; 2]; (nx * ny).div_ceil(64)],
        };
        for p in &polys {
            grid.mark_ring(p.exterior());
            for r in p.interiors() {
                grid.mark_ring(r);
            }
        }
        grid.fill(g);
        Some(grid)
    }

    /// The cell columns or rows that the interval `[lo, hi]` of one axis touches, with
    /// a margin of a millionth of a cell on each side.
    fn span(lo: f64, hi: f64, origin: f64, size: f64, n: usize) -> Option<(usize, usize)> {
        let eps = 1e-6;
        let a = ((lo - origin) / size - eps).floor();
        let b = ((hi - origin) / size + eps).floor();
        if !(a.is_finite() && b.is_finite()) || b < 0.0 || a >= n as f64 {
            return None;
        }
        Some((a.max(0.0) as usize, (b as usize).min(n - 1)))
    }

    /// Mark the cells every edge of `ring` passes through as boundary cells: per column
    /// the edge crosses, the rows of the part of the edge in that column.
    fn mark_ring(&mut self, ring: &LineString<f64>) {
        for l in ring.lines() {
            let (a, b) = (l.start, l.end);
            let Some((c0, c1)) =
                Self::span(a.x.min(b.x), a.x.max(b.x), self.min.x, self.w, self.nx)
            else {
                continue;
            };
            for c in c0..=c1 {
                // the edge's extent in y within column c
                let (x0, x1) = (
                    self.min.x + c as f64 * self.w,
                    self.min.x + (c + 1) as f64 * self.w,
                );
                let (ylo, yhi) = if a.x == b.x {
                    (a.y.min(b.y), a.y.max(b.y))
                } else {
                    let at = |x: f64| a.y + (b.y - a.y) * ((x - a.x) / (b.x - a.x));
                    let xa = x0.max(a.x.min(b.x));
                    let xb = x1.min(a.x.max(b.x));
                    let (ya, yb) = (at(xa), at(xb));
                    (ya.min(yb), ya.max(yb))
                };
                if let Some((r0, r1)) = Self::span(ylo, yhi, self.min.y, self.h, self.ny) {
                    for r in r0..=r1 {
                        self.mark(r * self.nx + c, BOUNDARY);
                    }
                }
            }
        }
    }

    /// Classify the other cells: each group of cells connected without a boundary cell
    /// by one test of its first cell's centre.
    fn fill(&mut self, g: &Geometry<f64>) {
        // `nx <= MAX_SIDE (256)` and `ny <= MAX_SIDE (256)`, so every cell index fits in `u16`.
        let mut stack: Vec<u16> = Vec::new();
        for start in 0..(self.nx * self.ny) {
            if self.get(start) != UNSET {
                continue;
            }
            let (c, r) = (start % self.nx, start / self.nx);
            let centre = Coord {
                x: self.min.x + (c as f64 + 0.5) * self.w,
                y: self.min.y + (r as f64 + 0.5) * self.h,
            };
            let side = if g.intersects(&centre) {
                INSIDE
            } else {
                OUTSIDE
            };
            self.mark(start, side);
            stack.push(start as u16);
            while let Some(i_u16) = stack.pop() {
                let i = usize::from(i_u16);
                let (c, r) = (i % self.nx, i / self.nx);
                let (nx, ny) = (self.nx, self.ny);
                let mut visit = |j: usize| {
                    if self.get(j) == UNSET {
                        self.mark(j, side);
                        stack.push(j as u16);
                    }
                };
                if c > 0 {
                    visit(i - 1);
                }
                if c + 1 < nx {
                    visit(i + 1);
                }
                if r > 0 {
                    visit(i - nx);
                }
                if r + 1 < ny {
                    visit(i + nx);
                }
            }
        }
    }

    /// Where the envelope `[minx, miny, maxx, maxy]` lies, when the cells decide it.
    pub fn side(&self, b: [f64; 4]) -> Option<Side> {
        if b.iter().any(|v| v.is_nan()) {
            return None;
        }
        let max_x = self.min.x + self.nx as f64 * self.w;
        let max_y = self.min.y + self.ny as f64 * self.h;
        let off_grid = b[0] < self.min.x || b[1] < self.min.y || b[2] > max_x || b[3] > max_y;
        let (Some((c0, c1)), Some((r0, r1))) = (
            Self::span(b[0], b[2], self.min.x, self.w, self.nx),
            Self::span(b[1], b[3], self.min.y, self.h, self.ny),
        ) else {
            // entirely off the grid, so outside the region's envelope
            return Some(Side::Outside);
        };
        let mut inside = false;
        let mut outside = false;
        for r in r0..=r1 {
            let end = r * self.nx + c1;
            let mut i = r * self.nx + c0;
            while i <= end {
                let [low, boundary] = self.cells[i / 64];
                let last = end.min(i | 63);
                let mask = (u64::MAX << (i % 64)) & (u64::MAX >> (63 - last % 64));
                inside |= low & mask != 0;
                outside |= !low & mask != 0;
                if boundary & mask != 0 || (inside && outside) {
                    return None;
                }
                i = last + 1;
            }
        }
        if inside {
            (!off_grid).then_some(Side::Inside)
        } else {
            Some(Side::Outside)
        }
    }

    /// Cells of each kind: (outside, inside, boundary).
    #[cfg(test)]
    fn counts(&self) -> (usize, usize, usize) {
        let n = |k: u8| (0..self.nx * self.ny).filter(|&i| self.get(i) == k).count();
        (n(OUTSIDE), n(INSIDE), n(BOUNDARY))
    }

    /// Retained heap bytes of this grid (backing capacity plus struct size).
    pub fn mem_size(&self) -> usize {
        self.cells.capacity() * 16 + std::mem::size_of::<CellGrid>()
    }

    /// Extract up to [`MAX_INTERIOR_RECTS`] large disjoint axis-aligned rectangles
    /// consisting solely of `INSIDE` cells, using maximal-rectangle-in-histogram passes.
    pub fn interior_rectangles(&self) -> Vec<[f64; 4]> {
        let mut avail: Vec<bool> = (0..self.nx * self.ny)
            .map(|i| self.get(i) == INSIDE)
            .collect();
        let mut rects = Vec::new();
        let mut heights = vec![0usize; self.nx];
        let mut stack: Vec<(usize, usize)> = Vec::with_capacity(self.nx);

        for _ in 0..MAX_INTERIOR_RECTS {
            heights.fill(0);
            let mut best_area = 0usize;
            let mut best = (0usize, 0usize, 0usize, 0usize); // (r0, c0, r1, c1)

            for r in 0..self.ny {
                let row_off = r * self.nx;
                for c in 0..self.nx {
                    if avail[row_off + c] {
                        heights[c] += 1;
                    } else {
                        heights[c] = 0;
                    }
                }
                stack.clear();
                for (c, h) in heights
                    .iter()
                    .copied()
                    .chain(std::iter::once(0))
                    .enumerate()
                {
                    let mut start = c;
                    while let Some(&(sc, sh)) = stack.last() {
                        if sh <= h {
                            break;
                        }
                        stack.pop();
                        let width = c - sc;
                        let area = sh * width;
                        if area > best_area {
                            best_area = area;
                            best = (r + 1 - sh, sc, r, c - 1);
                        }
                        start = sc;
                    }
                    if h > 0 {
                        stack.push((start, h));
                    }
                }
            }
            if best_area == 0 {
                break;
            }
            let (r0, c0, r1, c1) = best;
            for r in r0..=r1 {
                for c in c0..=c1 {
                    avail[r * self.nx + c] = false;
                }
            }
            rects.push([
                self.min.x + c0 as f64 * self.w,
                self.min.y + r0 as f64 * self.h,
                self.min.x + (c1 + 1) as f64 * self.w,
                self.min.y + (r1 + 1) as f64 * self.h,
            ]);
        }
        rects
    }

    /// Encode this grid into `out` (4 cells packed per byte, 2 bits per cell).
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.min.x.to_le_bytes());
        out.extend_from_slice(&self.min.y.to_le_bytes());
        out.extend_from_slice(&self.w.to_le_bytes());
        out.extend_from_slice(&self.h.to_le_bytes());
        out.extend_from_slice(&(self.nx as u16).to_le_bytes());
        out.extend_from_slice(&(self.ny as u16).to_le_bytes());
        let packed_len = (self.nx * self.ny).div_ceil(4);
        let start = out.len();
        out.resize(start + packed_len, 0);
        for i in 0..self.nx * self.ny {
            let c = self.get(i);
            out[start + (i >> 2)] |= (c & 0b11) << ((i & 3) * 2);
        }
    }

    /// Encoded byte length matching [`CellGrid::encode`].
    pub fn encoded_len(&self) -> usize {
        36 + (self.nx * self.ny).div_ceil(4)
    }

    /// Decode a grid encoded by [`CellGrid::encode`], advancing `at`.
    pub fn decode(b: &[u8], at: &mut usize) -> Option<CellGrid> {
        let f64_at = |at: &mut usize| -> Option<f64> {
            let s = b.get(*at..at.checked_add(8)?)?;
            *at += 8;
            Some(f64::from_le_bytes(s.try_into().ok()?))
        };
        let u16_at = |at: &mut usize| -> Option<u16> {
            let s = b.get(*at..at.checked_add(2)?)?;
            *at += 2;
            Some(u16::from_le_bytes(s.try_into().ok()?))
        };
        let min_x = f64_at(at)?;
        let min_y = f64_at(at)?;
        let w = f64_at(at)?;
        let h = f64_at(at)?;
        let nx = usize::from(u16_at(at)?);
        let ny = usize::from(u16_at(at)?);
        if !(min_x.is_finite()
            && min_y.is_finite()
            && w > 0.0
            && w.is_finite()
            && h > 0.0
            && h.is_finite()
            && (MIN_SIDE..=MAX_SIDE).contains(&nx)
            && (MIN_SIDE..=MAX_SIDE).contains(&ny))
        {
            return None;
        }
        let n = nx.checked_mul(ny)?;
        let packed_len = n.div_ceil(4);
        let packed = b.get(*at..at.checked_add(packed_len)?)?;
        *at += packed_len;
        let mut grid = CellGrid {
            min: Coord { x: min_x, y: min_y },
            w,
            h,
            nx,
            ny,
            cells: vec![[u64::MAX; 2]; n.div_ceil(64)],
        };
        for i in 0..n {
            let v = (packed[i >> 2] >> ((i & 3) * 2)) & 0b11;
            if v == UNSET {
                return None;
            }
            grid.mark(i, v);
        }
        Some(grid)
    }
}

impl RegionApprox {
    /// Build all three approximations for a region with at least [`MIN_VERTICES`] vertices.
    pub fn build(g: &Geometry<f64>, vertices: u32) -> Option<RegionApprox> {
        let grid = CellGrid::build(g, vertices)?;
        let interior_rects = grid.interior_rectangles();
        let outer = build_outer(g);
        Some(RegionApprox {
            grid,
            outer,
            interior_rects,
        })
    }

    /// Guaranteed upper bound on [`RegionApprox::mem_size`] (retained heap bytes) for
    /// `g` and `vertices`, covering `CellGrid::build`'s 16 cells/vertex grid (with axis
    /// clamps), outer ring capacities, interior rectangle capacities, and `Arc` header.
    pub fn estimate_mem_size(g: &Geometry<f64>, vertices: u32) -> usize {
        let Some((nx, ny)) = CellGrid::dims(g, vertices) else {
            return 0;
        };
        let grid_bytes = nx.saturating_mul(ny).div_ceil(64) * 16 + std::mem::size_of::<CellGrid>();
        let max_polys = match g {
            Geometry::Polygon(_) => 1usize,
            Geometry::MultiPolygon(mp) if mp.0.is_empty() => 0,
            Geometry::MultiPolygon(mp) if mp.0.len() <= 4 => mp.0.len(),
            Geometry::MultiPolygon(_) => 1,
            _ => 0,
        };
        let outer_vec_cap = max_polys.next_power_of_two().max(max_polys);
        let outer_bytes = MAX_OUTER_VERTICES
            .saturating_add(max_polys)
            .saturating_mul(2)
            .saturating_mul(std::mem::size_of::<Coord<f64>>())
            .saturating_add(outer_vec_cap.saturating_mul(std::mem::size_of::<Polygon<f64>>()));
        let rects_bytes = MAX_INTERIOR_RECTS
            .next_power_of_two()
            .saturating_mul(std::mem::size_of::<[f64; 4]>());
        grid_bytes
            .saturating_add(outer_bytes)
            .saturating_add(rects_bytes)
            .saturating_add(std::mem::size_of::<RegionApprox>())
            .saturating_add(64)
    }

    /// Guaranteed upper bound on peak heap allocation during [`RegionApprox::build`] for
    /// `g` and `vertices`, including flood-fill stack, histogram scratch, and outer-ring
    /// simplification/buffering scratch.
    pub fn estimate_peak_mem_size(g: &Geometry<f64>, vertices: u32) -> usize {
        let Some((nx, ny)) = CellGrid::dims(g, vertices) else {
            return 0;
        };
        let retained = Self::estimate_mem_size(g, vertices);
        let cells = nx.saturating_mul(ny);
        // `CellGrid::fill` pushes `u16` cell indices (at most `cells` unique pushes);
        // doubling `Vec<u16>` peak during growth is bounded by `3 * cells.next_power_of_two()`.
        let fill_peak = cells
            .saturating_add(cells.next_power_of_two().saturating_mul(3))
            .saturating_add(256);
        // `interior_rectangles` holds `avail` (`cells`), `heights` (`nx * 8`), and `stack` (`nx * 16`).
        let hist_peak = cells
            .saturating_mul(2)
            .saturating_add(nx.saturating_mul(24))
            .saturating_add(512);
        // `build_outer` clones the exterior ring directly when `vertices <= MAX_OUTER_VERTICES`,
        // and otherwise runs `convex_hull`, Douglas-Peucker `simplify`, and `buffer_with_style`
        // on rings of at most `MAX_OUTER_VERTICES / 2` vertices.
        let outer_peak = if (vertices as usize) <= MAX_OUTER_VERTICES {
            retained
                .saturating_add((vertices as usize).saturating_mul(32))
                .saturating_add(1024)
        } else {
            retained
                .saturating_add((vertices as usize).saturating_mul(96))
                .saturating_add(24_576)
        };
        retained.max(fill_peak).max(hist_peak).max(outer_peak)
    }

    /// Retained heap bytes of this approximation (backing capacities plus struct size).
    pub fn mem_size(&self) -> usize {
        let outer_pts: usize = self
            .outer
            .iter()
            .map(|p| {
                p.exterior()
                    .0
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Coord<f64>>())
                    .saturating_add(
                        p.interiors()
                            .len()
                            .saturating_mul(std::mem::size_of::<LineString<f64>>()),
                    )
            })
            .sum();
        self.grid
            .mem_size()
            .saturating_add(
                self.outer
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Polygon<f64>>()),
            )
            .saturating_add(outer_pts)
            .saturating_add(
                self.interior_rects
                    .capacity()
                    .saturating_mul(std::mem::size_of::<[f64; 4]>()),
            )
            .saturating_add(std::mem::size_of::<RegionApprox>())
            .saturating_add(64)
    }

    /// Whether `self.outer` intersects `other.outer`. If false, the two regions are
    /// guaranteed disjoint.
    pub fn outers_intersect(&self, other: &RegionApprox) -> bool {
        self.outer
            .iter()
            .any(|a| other.outer.iter().any(|b| a.intersects(b)))
    }

    /// Whether `self.outer` intersects the axis-aligned box `b`. If false, any geometry
    /// inside `b` is guaranteed disjoint from this region.
    pub fn outer_intersects_box(&self, b: [f64; 4]) -> bool {
        let rect = Rect::new((b[0], b[1]), (b[2], b[3]));
        self.outer.iter().any(|a| a.intersects(&rect))
    }

    /// Whether the axis-aligned box `b` lies completely inside one of `self.interior_rects`
    /// (guaranteeing that any geometry inside `b` lies strictly inside `Int(self)`).
    pub fn interior_contains_box(&self, b: [f64; 4]) -> bool {
        self.interior_rects
            .iter()
            .any(|r| r[0] <= b[0] && r[1] <= b[1] && b[2] <= r[2] && b[3] <= r[3])
    }

    /// Whether any interior rectangle of `self` meets any interior rectangle of `other`
    /// (guaranteeing `Int(self) ∩ Int(other) ≠ ∅`).
    pub fn interiors_intersect(&self, other: &RegionApprox) -> bool {
        self.interior_rects.iter().any(|a| {
            other
                .interior_rects
                .iter()
                .any(|b| a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3])
        })
    }

    /// Whether `self` has an interior rectangle completely disjoint from `other.outer`
    /// (guaranteeing `Int(self) ∩ Ext(other) ≠ ∅`).
    pub fn has_interior_outside_outer(&self, other: &RegionApprox) -> bool {
        self.interior_rects
            .iter()
            .any(|&r| !other.outer_intersects_box(r))
    }

    /// Whether `self` has an interior rectangle completely disjoint from box `b`
    /// (guaranteeing `Int(self) ∩ Ext(other) ≠ ∅` for any geometry inside `b`).
    pub fn has_interior_outside_box(&self, b: [f64; 4]) -> bool {
        self.interior_rects
            .iter()
            .any(|r| r[2] < b[0] || b[2] < r[0] || r[3] < b[1] || b[3] < r[1])
    }

    /// Encode this approximation into `out` (for versioned `column.spkg` persistence).
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(APPROX_VERSION as u8);
        self.grid.encode(out);
        out.extend_from_slice(&(self.outer.len() as u32).to_le_bytes());
        for p in &self.outer {
            let ring = &p.exterior().0;
            out.extend_from_slice(&(ring.len() as u32).to_le_bytes());
            for c in ring {
                out.extend_from_slice(&c.x.to_le_bytes());
                out.extend_from_slice(&c.y.to_le_bytes());
            }
        }
        out.push(self.interior_rects.len() as u8);
        for r in &self.interior_rects {
            for v in r {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }

    /// Encoded byte length matching [`RegionApprox::encode`].
    pub fn encoded_len(&self) -> usize {
        let outer_bytes: usize = self
            .outer
            .iter()
            .map(|p| 4 + 16 * p.exterior().0.len())
            .sum();
        1 + self.grid.encoded_len() + 4 + outer_bytes + 1 + 32 * self.interior_rects.len()
    }

    /// Decode a [`RegionApprox`] written by [`RegionApprox::encode`], advancing `at`.
    pub fn decode(b: &[u8], at: &mut usize) -> Option<RegionApprox> {
        let ver = *b.get(*at)?;
        *at += 1;
        if ver != APPROX_VERSION as u8 {
            return None;
        }
        let grid = CellGrid::decode(b, at)?;
        let u32_at = |at: &mut usize| -> Option<u32> {
            let s = b.get(*at..at.checked_add(4)?)?;
            *at += 4;
            Some(u32::from_le_bytes(s.try_into().ok()?))
        };
        let f64_at = |at: &mut usize| -> Option<f64> {
            let s = b.get(*at..at.checked_add(8)?)?;
            *at += 8;
            Some(f64::from_le_bytes(s.try_into().ok()?))
        };
        let n_outer = u32_at(at)? as usize;
        if n_outer > 64 {
            return None;
        }
        let mut outer = Vec::with_capacity(n_outer);
        for _ in 0..n_outer {
            let n_pts = u32_at(at)? as usize;
            if !(4..=MAX_OUTER_VERTICES + 1).contains(&n_pts) {
                return None;
            }
            let mut ring = Vec::with_capacity(n_pts);
            for _ in 0..n_pts {
                let x = f64_at(at)?;
                let y = f64_at(at)?;
                if !(x.is_finite() && y.is_finite()) {
                    return None;
                }
                ring.push(Coord { x, y });
            }
            outer.push(Polygon::new(LineString(ring), vec![]));
        }
        let n_rects = *b.get(*at)? as usize;
        *at += 1;
        if n_rects > MAX_INTERIOR_RECTS {
            return None;
        }
        let mut interior_rects = Vec::with_capacity(n_rects);
        for _ in 0..n_rects {
            let r = [f64_at(at)?, f64_at(at)?, f64_at(at)?, f64_at(at)?];
            if r.iter().any(|v| !v.is_finite()) || r[0] > r[2] || r[1] > r[3] {
                return None;
            }
            interior_rects.push(r);
        }
        Some(RegionApprox {
            grid,
            outer,
            interior_rects,
        })
    }
}

/// Build a conservative outer approximation (`g ⊆ union(out)`) with at most
/// [`MAX_OUTER_VERTICES`] vertices total across all polygons.
fn build_outer(g: &Geometry<f64>) -> Vec<Polygon<f64>> {
    match g {
        Geometry::Polygon(p) => vec![outer_polygon(p, MAX_OUTER_VERTICES)],
        Geometry::MultiPolygon(mp) => {
            if mp.0.is_empty() {
                return Vec::new();
            }
            if mp.0.len() == 1 {
                return vec![outer_polygon(&mp.0[0], MAX_OUTER_VERTICES)];
            }
            if mp.0.len() <= 4 {
                let budget = (MAX_OUTER_VERTICES / mp.0.len()).max(8);
                return mp.0.iter().map(|p| outer_polygon(p, budget)).collect();
            }
            // Many components: convex hull covers all of them in a single polygon.
            let hull = mp.convex_hull();
            vec![outer_polygon(&hull, MAX_OUTER_VERTICES)]
        }
        _ => Vec::new(),
    }
}

/// Build one conservative outer polygon covering `p` with at most `max_verts` vertices.
fn outer_polygon(p: &Polygon<f64>, max_verts: usize) -> Polygon<f64> {
    let ext = p.exterior();
    let Some(rect) = p.bounding_rect() else {
        return Polygon::new(LineString(vec![]), vec![]);
    };
    let bbox_poly = || rect.to_polygon();
    // Already small enough: exact exterior ring (without holes) strictly covers `p`.
    if ext.0.len() <= max_verts && ext.0.len() >= 4 {
        return Polygon::new(ext.clone(), vec![]);
    }
    let diag = (rect.max().x - rect.min().x).hypot(rect.max().y - rect.min().y);
    if !(diag > 0.0 && diag.is_finite()) {
        return bbox_poly();
    }
    let mut best_poly: Option<Polygon<f64>> = None;
    let mut best_area = f64::INFINITY;
    let hull = p.convex_hull();
    if hull.exterior().0.len() <= max_verts && hull.exterior().0.len() >= 4 {
        best_area = hull.unsigned_area();
        best_poly = Some(hull);
    }
    // Douglas-Peucker simplify to at most `target` vertices, then buffer outward by
    // `eps / 0.90 + margin` with Round(pi/4) joins so the inscribed buffer strictly
    // contains the exact Minkowski sum `S ⊕ B(0, eps) ⊇ p`.
    for target in [max_verts / 2, max_verts / 3, 12] {
        let target = target.max(4);
        let mut lo = diag * 1e-5;
        let mut hi = diag * 0.5;
        let mut best: Option<(LineString<f64>, f64)> = None;
        for _ in 0..14 {
            let mid = 0.5 * (lo + hi);
            let s = ext.simplify(mid);
            if s.0.len() <= target && s.0.len() >= 4 {
                best = Some((s, mid));
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let Some((simp, eps)) = best else {
            continue;
        };
        let d = eps / 0.90 + diag * 1e-8;
        let style = BufferStyle::new(d)
            .line_join(LineJoin::Round(std::f64::consts::FRAC_PI_4))
            .line_cap(LineCap::Square);
        let buffered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Polygon::new(simp, vec![]).buffer_with_style(style)
        }));
        if let Ok(mp) = buffered
            && mp.0.len() == 1
        {
            let cand = Polygon::new(mp.0[0].exterior().clone(), vec![]);
            if cand.exterior().0.len() <= max_verts
                && cand.exterior().0.len() >= 4
                && covers_ring(&cand, ext)
            {
                let area = cand.unsigned_area();
                if area < best_area {
                    best_poly = Some(cand);
                }
                break;
            }
        }
    }
    best_poly.unwrap_or_else(bbox_poly)
}

/// Quick conservative check that every vertex of `ring` lies inside or on `outer`.
fn covers_ring(outer: &Polygon<f64>, ring: &LineString<f64>) -> bool {
    let Some(ob) = outer.bounding_rect() else {
        return false;
    };
    let Some(rb) = ring.bounding_rect() else {
        return false;
    };
    if ob.min().x > rb.min().x
        || ob.min().y > rb.min().y
        || ob.max().x < rb.max().x
        || ob.max().y < rb.max().y
    {
        return false;
    }
    ring.0.iter().all(|c| outer.intersects(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use georust::{Point, Relate};

    /// A star with `n` points and a square hole, as a polygon of `2n` vertices.
    fn star(n: usize) -> Geometry<f64> {
        let mut ring: Vec<Coord<f64>> = (0..2 * n)
            .map(|i| {
                let a = std::f64::consts::PI * i as f64 / n as f64;
                let r = if i % 2 == 0 { 10.0 } else { 4.0 };
                Coord {
                    x: r * a.cos(),
                    y: r * a.sin(),
                }
            })
            .collect();
        ring.push(ring[0]);
        let hole = LineString::from(vec![
            (-1.0, -1.0),
            (-1.0, 1.0),
            (1.0, 1.0),
            (1.0, -1.0),
            (-1.0, -1.0),
        ]);
        Geometry::Polygon(Polygon::new(LineString::from(ring), vec![hole]))
    }

    #[test]
    fn small_and_non_areal_geometries_have_no_grid() {
        assert!(CellGrid::build(&star(4), 9).is_none());
        let line = Geometry::LineString(LineString::from(vec![(0.0, 0.0); 40]));
        assert!(CellGrid::build(&line, 40).is_none());
    }

    #[test]
    fn planes_round_trip_across_unaligned_rows() {
        let grid = CellGrid::build(&star(350), 350).unwrap();
        assert!(!grid.nx.is_multiple_of(64));
        let mut bytes = Vec::new();
        grid.encode(&mut bytes);
        assert_eq!(bytes.len(), grid.encoded_len());
        let mut at = 0;
        let restored = CellGrid::decode(&bytes, &mut at).unwrap();
        assert_eq!(at, bytes.len());
        assert_eq!(grid.cells, restored.cells);
        assert_eq!(
            grid.mem_size(),
            size_of::<CellGrid>() + (grid.nx * grid.ny).div_ceil(64) * 16
        );
        bytes[36] |= 3;
        assert!(CellGrid::decode(&bytes, &mut 0).is_none());
    }

    #[test]
    fn the_cells_agree_with_the_exact_test() {
        let g = star(40);
        let grid = CellGrid::build(&g, 81).unwrap();
        let (outside, inside, boundary) = grid.counts();
        assert!(outside > 0 && inside > 0 && boundary > 0);
        // a deterministic spread of points and small boxes over and around the star
        let mut decided = 0;
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % 26_000) as f64 / 1000.0 - 13.0
        };
        for i in 0..20_000 {
            let (px, py) = (next(), next());
            let size = if i % 2 == 0 { 0.0 } else { 0.2 };
            let b = [px, py, px + size, py + size];
            let Some(side) = grid.side(b) else { continue };
            decided += 1;
            let probe: Geometry<f64> = if size == 0.0 {
                Point::new(px, py).into()
            } else {
                georust::Rect::new((b[0], b[1]), (b[2], b[3]))
                    .to_polygon()
                    .into()
            };
            let im = g.relate(&probe);
            match side {
                Side::Inside => assert!(im.is_contains_properly(), "{b:?} inside"),
                Side::Outside => assert!(im.is_disjoint(), "{b:?} outside"),
            }
        }
        assert!(decided > 10_000, "{decided}");
    }

    #[test]
    fn edges_on_cell_borders_mark_their_cells() {
        // a square with many vertices along its edges, which lie on cell borders
        let mut ring = Vec::new();
        for i in 0..10 {
            ring.push((i as f64, 0.0));
        }
        for i in 0..10 {
            ring.push((10.0, i as f64));
        }
        for i in 0..10 {
            ring.push((10.0 - i as f64, 10.0));
        }
        for i in 0..10 {
            ring.push((0.0, 10.0 - i as f64));
        }
        ring.push((0.0, 0.0));
        let g = Geometry::Polygon(Polygon::new(LineString::from(ring), vec![]));
        let grid = CellGrid::build(&g, 41).unwrap();
        // points on the edges are never decided
        for p in [[5.0, 0.0], [10.0, 5.0], [0.0, 0.0], [5.0, 10.0]] {
            assert_eq!(grid.side([p[0], p[1], p[0], p[1]]), None, "{p:?}");
        }
        assert_eq!(grid.side([5.0, 5.0, 5.0, 5.0]), Some(Side::Inside));
        assert_eq!(grid.side([11.0, 5.0, 12.0, 6.0]), Some(Side::Outside));
        assert_eq!(grid.side([-3.0, -3.0, -2.0, 20.0]), Some(Side::Outside));
        assert_eq!(grid.side([-3.0, 4.0, 5.0, 5.0]), None);
    }
}

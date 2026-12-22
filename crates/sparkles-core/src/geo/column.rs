//! The geometry column of an index build: literal id → parsed geometry and its CRS84
//! envelope, for the base literals of indexed predicates (parsed in parallel blocks
//! when the base is built, or read from the generation's `column.spkg`) and for the
//! literals the commit path met since (parsed once, behind a lock).
//!
//! Literals that are not indexed are remembered too, with the reason, so the commit path
//! parses each literal once and the status can count them.
//!
//! An entry read from a file keeps only its envelope and its place in the file; the
//! geometry is decoded from its record the first time it is asked for (no text is
//! parsed), and kept.

use super::GeomRef;
use super::config::{DistanceModel, GeoConfig};
use super::crs::{CRS84, CRS84_IRI, CrsRef};
use super::geom::{Geom, GeomError, GeomType};
use super::persist::{self, FileKind, Identity, Mapped};
use super::vocab::{GEOJSON_LITERAL, GML_LITERAL, KML_LITERAL, MetricProperty, WKT_LITERAL};
use super::wgs84::{self, Pair};
use crate::id::{Id, KEY_SEP, Tag};
use crate::store::Snapshot;
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use sparkles_budget::sizes::{table_bytes_for, table_grown};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Metric model tag stored in `column.spkg` v3 entries.
pub(crate) const METRIC_MODEL_NONE: u8 = 0;
pub(crate) const METRIC_MODEL_PLANAR: u8 = 1;
pub(crate) const METRIC_MODEL_GEODESIC: u8 = 2;
pub(crate) const METRIC_MODEL_HAVERSINE: u8 = 3;

/// Metadata flag bits stored in `column.spkg` entries.
pub(crate) const META_FLAG_LINEARIZED: u8 = 1;
pub(crate) const META_FLAG_EMPTY: u8 = 2;
pub(crate) const META_FLAG_HAS_Z: u8 = 4;
pub(crate) const META_FLAG_HAS_M: u8 = 8;
/// Every coordinate in the geometry (including polygon/multipolygon interior rings and
/// geometry collections) is in a WGS 84 CRS (`CrsId::is_wgs84`), finite, within valid
/// geographic bounds (`[-180, 180]` lon, `[-90, 90]` lat), and contained within the
/// geometry's indexed WGS 84 envelope (`bbox84`).
pub(crate) const META_FLAG_WGS84_IN_BOUNDS: u8 = 16;
const META_FLAGS_MASK: u8 = META_FLAG_LINEARIZED
    | META_FLAG_EMPTY
    | META_FLAG_HAS_Z
    | META_FLAG_HAS_M
    | META_FLAG_WGS84_IN_BOUNDS;

#[inline]
fn coord_in_wgs84_and_box(lon: f64, lat: f64, bbox: [f64; 4]) -> bool {
    lon.is_finite()
        && lat.is_finite()
        && (-180.0..=180.0).contains(&lon)
        && (-90.0..=90.0).contains(&lat)
        && (bbox[0]..=bbox[2]).contains(&lon)
        && (bbox[1]..=bbox[3]).contains(&lat)
}

/// Whether `g` is non-empty, in a WGS 84 CRS (`CrsId::is_wgs84`), and every coordinate
/// in `g` (including polygon/multipolygon interior rings and geometry collections) is
/// finite, within valid geographic bounds (`[-180, 180]` lon, `[-90, 90]` lat), and
/// contained within `g`'s indexed WGS 84 envelope (`g.bbox84()`).
///
/// Checking envelope containment is required because `geo::BoundingRect` for `Polygon`
/// and `MultiPolygon` inspects only exterior rings whereas exact distance measures
/// interior rings too; a polygon whose interior ring lies outside its exterior ring's
/// envelope must not be certified as prunable by its indexed box.
pub(crate) fn wgs84_all_coords_in_bounds(g: &Geom) -> bool {
    use sparkles_geometry::georust::CoordsIter;
    if g.empty || !g.crs.known().is_some_and(|c| c.is_wgs84()) {
        return false;
    }
    let Some(bbox) = g.bbox84() else {
        return false;
    };
    if !super::index::wgs84_box_in_bounds(bbox) {
        return false;
    }
    let mut any = false;
    for c in g.g.coords_iter() {
        any = true;
        if !coord_in_wgs84_and_box(c.x, c.y, bbox) {
            return false;
        }
    }
    any
}

/// Whether `g` is non-empty, has a known CRS, and every coordinate in `g` (including
/// polygon/multipolygon interior rings and geometry collections) maps to finite WGS 84
/// coordinates within standard geographic bounds (`[-180, 180]` lon, `[-90, 90]` lat)
/// and within `g`'s indexed WGS 84 envelope (`g.bbox84()`).
pub(crate) fn geom_all_coords_in_wgs84_bounds(g: &Geom) -> bool {
    use sparkles_geometry::georust::CoordsIter;
    if g.empty {
        return false;
    }
    let Some(crs) = g.crs.known() else {
        return false;
    };
    if crs.is_wgs84() {
        return wgs84_all_coords_in_bounds(g);
    }
    let Some(bbox) = g.bbox84() else {
        return false;
    };
    if !super::index::wgs84_box_in_bounds(bbox) {
        return false;
    }
    let mut any = false;
    for c in g.g.coords_iter() {
        any = true;
        let Some((lon, lat)) = super::crs::to_lonlat(crs, c.x, c.y) else {
            return false;
        };
        if !coord_in_wgs84_and_box(lon, lat, bbox) {
            return false;
        }
    }
    any
}

/// Whether an indexed [`ColumnEntry`] is guaranteed to have every coordinate (including
/// polygon/multipolygon interior rings and geometry collections) within standard WGS 84
/// geographic bounds (`[-180, 180]` lon, `[-90, 90]` lat) and within the entry's indexed
/// envelope (`e.bbox84()`), without decoding mapped files.
pub(crate) fn entry_all_coords_in_wgs84_bounds(e: &ColumnEntry) -> bool {
    if !super::index::wgs84_box_in_bounds(e.bbox84()) {
        return false;
    }
    if e.crs().known().is_some_and(|c| c.is_wgs84()) {
        return e.meta().is_some_and(|m| m.wgs84_in_bounds());
    }
    match e.meta().and_then(|m| m.declared_type()) {
        Some(
            GeomType::Point
            | GeomType::MultiPoint
            | GeomType::LineString
            | GeomType::MultiLineString
            | GeomType::LinearRing,
        ) => true,
        _ => match &e.geom {
            Source::Parsed { geom, .. } => geom_all_coords_in_wgs84_bounds(geom),
            Source::Mapped { .. } => false,
        },
    }
}

/// Sentinel declared-type byte for non-geometry entries in `column.spkg`.
const DECLARED_NONE: u8 = 0xFF;

/// Designated canonical quiet-NaN sentinel for unavailable metrics in `column.spkg`.
const METRIC_UNAVAILABLE: f64 = f64::NAN;

/// Precomputed SI geometry metrics and lightweight metadata stored in `column.spkg` (v3)
/// so metric functions, metric property rewrites, and simple accessors answer in O(1)
/// without decoding geometry coordinates.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EntryMeta {
    pub area_m2: f64,
    pub length_m: f64,
    pub perimeter_m: f64,
    pub dim: i8,
    pub metric_model: u8,
    pub flags: u8,
    pub declared: u8,
}

#[inline]
fn valid_metric_value(v: f64) -> bool {
    v.is_finite() && v >= 0.0
}

#[inline]
fn normalize_metric(v: f64) -> Option<f64> {
    if !v.is_finite() || v < 0.0 {
        None
    } else if v == 0.0 {
        Some(0.0)
    } else {
        Some(v)
    }
}

impl EntryMeta {
    pub(crate) fn empty_non_geom() -> Self {
        Self {
            area_m2: METRIC_UNAVAILABLE,
            length_m: METRIC_UNAVAILABLE,
            perimeter_m: METRIC_UNAVAILABLE,
            dim: -1,
            metric_model: METRIC_MODEL_NONE,
            flags: 0,
            declared: DECLARED_NONE,
        }
    }

    pub(crate) fn point_crs84() -> Self {
        Self {
            area_m2: 0.0,
            length_m: 0.0,
            perimeter_m: 0.0,
            dim: 0,
            metric_model: METRIC_MODEL_PLANAR,
            flags: META_FLAG_WGS84_IN_BOUNDS,
            declared: persist::type_code(GeomType::Point),
        }
    }

    pub(crate) fn compute(g: &Geom, model: DistanceModel) -> Self {
        let flags = if g.linearized {
            META_FLAG_LINEARIZED
        } else {
            0
        } | if g.empty { META_FLAG_EMPTY } else { 0 }
            | if g.layout.has_z() { META_FLAG_HAS_Z } else { 0 }
            | if g.layout.has_m() { META_FLAG_HAS_M } else { 0 }
            | if wgs84_all_coords_in_bounds(g) {
                META_FLAG_WGS84_IN_BOUNDS
            } else {
                0
            };
        let declared = persist::type_code(g.declared);
        let dim = g.dim();
        let unavailable = Self {
            area_m2: METRIC_UNAVAILABLE,
            length_m: METRIC_UNAVAILABLE,
            perimeter_m: METRIC_UNAVAILABLE,
            dim,
            metric_model: METRIC_MODEL_NONE,
            flags,
            declared,
        };
        match super::ops::measure::compute_metrics(g, model) {
            Ok(m) => {
                let (Some(area_m2), Some(length_m), Some(perimeter_m)) = (
                    normalize_metric(m.area_m2),
                    normalize_metric(m.length_m),
                    normalize_metric(m.perimeter_m),
                ) else {
                    return unavailable;
                };
                let metric_model = if m.planar || dim == 0 || g.empty {
                    // Points, empty geometries, and planar CRSs have model-independent metrics.
                    METRIC_MODEL_PLANAR
                } else {
                    match model {
                        DistanceModel::Geodesic => METRIC_MODEL_GEODESIC,
                        DistanceModel::Haversine => METRIC_MODEL_HAVERSINE,
                    }
                };
                Self {
                    area_m2,
                    length_m,
                    perimeter_m,
                    dim,
                    metric_model,
                    flags,
                    declared,
                }
            }
            Err(_) => unavailable,
        }
    }

    /// Strict validation of persisted `column.spkg` v3 metadata at open, including
    /// consistency between `metric_model` and the entry's stored CRS.
    pub(crate) fn is_valid(&self, is_geom: bool, crs: Option<&CrsRef>) -> bool {
        if !is_geom {
            return self.declared == DECLARED_NONE
                && self.metric_model == METRIC_MODEL_NONE
                && self.dim == -1
                && self.flags == 0
                && self.area_m2.is_nan()
                && self.length_m.is_nan()
                && self.perimeter_m.is_nan();
        }
        if (self.flags & !META_FLAGS_MASK) != 0 {
            return false;
        }
        if self.wgs84_in_bounds() {
            if self.is_empty() {
                return false;
            }
            if let Some(crs) = crs
                && !crs.known().is_some_and(|c| c.is_wgs84())
            {
                return false;
            }
        }
        let Some(decl) = persist::type_of(self.declared) else {
            return false;
        };
        let dim_ok = match decl {
            GeomType::Point | GeomType::MultiPoint => self.dim == 0,
            GeomType::LineString | GeomType::MultiLineString | GeomType::LinearRing => {
                self.dim == 1
            }
            GeomType::Polygon
            | GeomType::MultiPolygon
            | GeomType::Triangle
            | GeomType::Tin
            | GeomType::PolyhedralSurface => self.dim == 2,
            GeomType::GeometryCollection => {
                if self.is_empty() {
                    self.dim == -1
                } else {
                    (-1..=2).contains(&self.dim)
                }
            }
        };
        if !dim_ok {
            return false;
        }
        match self.metric_model {
            METRIC_MODEL_NONE => {
                self.area_m2.is_nan() && self.length_m.is_nan() && self.perimeter_m.is_nan()
            }
            METRIC_MODEL_PLANAR | METRIC_MODEL_GEODESIC | METRIC_MODEL_HAVERSINE => {
                if !(valid_metric_value(self.area_m2)
                    && valid_metric_value(self.length_m)
                    && valid_metric_value(self.perimeter_m))
                {
                    return false;
                }
                if (self.is_empty() || self.dim == 0)
                    && (self.metric_model != METRIC_MODEL_PLANAR
                        || self.area_m2 != 0.0
                        || self.length_m != 0.0
                        || self.perimeter_m != 0.0)
                {
                    return false;
                }
                if let Some(crs) = crs {
                    match crs.known().map(|id| id.is_geographic()) {
                        None => return false,
                        Some(false) => {
                            if self.metric_model != METRIC_MODEL_PLANAR {
                                return false;
                            }
                        }
                        Some(true) => {
                            if !self.is_empty()
                                && self.dim > 0
                                && self.metric_model == METRIC_MODEL_PLANAR
                            {
                                return false;
                            }
                        }
                    }
                }
                true
            }
            _ => false,
        }
    }

    #[inline]
    pub(crate) fn matches_model(&self, model: DistanceModel) -> bool {
        match self.metric_model {
            METRIC_MODEL_PLANAR => true,
            METRIC_MODEL_GEODESIC => model == DistanceModel::Geodesic,
            METRIC_MODEL_HAVERSINE => model == DistanceModel::Haversine,
            _ => false,
        }
    }

    #[inline]
    pub(crate) fn area_m2(&self, model: DistanceModel) -> Option<f64> {
        (self.matches_model(model) && valid_metric_value(self.area_m2)).then_some(self.area_m2)
    }

    #[inline]
    pub(crate) fn length_m(&self, model: DistanceModel) -> Option<f64> {
        (self.matches_model(model) && valid_metric_value(self.length_m)).then_some(self.length_m)
    }

    #[inline]
    pub(crate) fn perimeter_m(&self, model: DistanceModel) -> Option<f64> {
        (self.matches_model(model) && valid_metric_value(self.perimeter_m))
            .then_some(self.perimeter_m)
    }

    #[inline]
    pub(crate) fn metric_size(&self, model: DistanceModel) -> Option<f64> {
        if !self.matches_model(model) {
            return None;
        }
        if self.is_empty() {
            return Some(0.0);
        }
        match self.dim {
            2 => valid_metric_value(self.area_m2).then_some(self.area_m2),
            1 => valid_metric_value(self.length_m).then_some(self.length_m),
            _ => Some(0.0),
        }
    }

    #[inline]
    pub(crate) fn metric_property(
        &self,
        prop: MetricProperty,
        model: DistanceModel,
    ) -> Option<f64> {
        match prop {
            MetricProperty::HasMetricArea => self.area_m2(model),
            MetricProperty::HasMetricLength => self.length_m(model),
            MetricProperty::HasMetricPerimeterLength => self.perimeter_m(model),
            MetricProperty::HasMetricSize => self.metric_size(model),
        }
    }

    #[inline]
    pub(crate) fn linearized(&self) -> bool {
        self.flags & META_FLAG_LINEARIZED != 0
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.flags & META_FLAG_EMPTY != 0
    }

    #[inline]
    pub(crate) fn has_z(&self) -> bool {
        self.flags & META_FLAG_HAS_Z != 0
    }

    #[inline]
    pub(crate) fn has_m(&self) -> bool {
        self.flags & META_FLAG_HAS_M != 0
    }

    #[inline]
    pub(crate) fn wgs84_in_bounds(&self) -> bool {
        self.flags & META_FLAG_WGS84_IN_BOUNDS != 0
    }

    #[inline]
    pub(crate) fn declared_type(&self) -> Option<GeomType> {
        persist::type_of(self.declared)
    }
}

/// A geometry literal of the column.
pub struct ColumnEntry {
    /// the CRS84 envelope, rounded outward to `f32`
    bbox: [f32; 4],
    geom: Source,
}

// The container pays for the Arc handle. The last clone releases the
// entry and both reference counts, even if the originating view is gone.
const ENTRY_ARC_BYTES: u64 = (size_of::<ColumnEntry>() + 2 * size_of::<usize>()) as u64;

enum MappedCredit {
    Query {
        _lease: crate::sparql::query_memory::QueryMemoryLease,
    },
    Retained {
        _lease: sparkles_budget::MemoryLease,
    },
}

/// Where an entry's geometry is.
enum Source {
    Parsed {
        geom: GeomRef,
        /// Precomputed SI metrics and metadata (`None` for transient recheck entries).
        meta: Option<Box<EntryMeta>>,
        // Query-parsed entries keep their admission even when a hit is cloned out of
        // the search's memo. Store-owned entries have no query charge.
        _charge: Option<Box<crate::sparql::query_memory::QueryMemoryLease>>,
    },
    /// entry `i` of a column file, decoded on first use
    Mapped {
        file: Arc<ColumnFile>,
        i: u32,
        _charge: Option<MappedCredit>,
    },
}

/// Metadata and immediate refinement need no per-hit allocation. Only
/// hits escaping a scan take ownership of a shared handle.
pub(crate) enum BaseEntry<'a> {
    Shared(&'a Arc<ColumnEntry>),
    Mapped(ColumnEntry),
}

impl std::ops::Deref for BaseEntry<'_> {
    type Target = ColumnEntry;
    fn deref(&self) -> &ColumnEntry {
        match self {
            Self::Shared(e) => e,
            Self::Mapped(e) => e,
        }
    }
}

impl BaseEntry<'_> {
    pub(crate) fn into_arc(self, ctx: &crate::sparql::ctx::Ctx) -> crate::Result<Arc<ColumnEntry>> {
        match self {
            Self::Shared(e) => Ok(e.clone()),
            Self::Mapped(mut e) => {
                let Source::Mapped { _charge, .. } = &mut e.geom else {
                    unreachable!("mapped base entry");
                };
                *_charge = Some(MappedCredit::Query {
                    _lease: ctx.charge(ENTRY_ARC_BYTES)?.output_lease(ENTRY_ARC_BYTES)?,
                });
                Ok(Arc::new(e))
            }
        }
    }
}

struct Decoded {
    geom: GeomRef,
    _lease: Option<sparkles_budget::MemoryLease>,
}

impl ColumnEntry {
    /// An entry for `geom`, whose CRS84 envelope is `bbox84`, with precomputed metrics
    /// using the default distance model.
    #[allow(dead_code)]
    pub(crate) fn new(geom: GeomRef, bbox84: [f64; 4]) -> ColumnEntry {
        let meta = EntryMeta::compute(&geom, DistanceModel::default());
        ColumnEntry::with_meta(geom, bbox84, Some(meta))
    }

    /// An entry for `geom`, whose CRS84 envelope is `bbox84`, with optional precomputed
    /// metrics.
    pub(crate) fn with_meta(
        geom: GeomRef,
        bbox84: [f64; 4],
        meta: Option<EntryMeta>,
    ) -> ColumnEntry {
        ColumnEntry {
            bbox: round_out(bbox84),
            geom: Source::Parsed {
                geom,
                meta: meta.map(Box::new),
                _charge: None,
            },
        }
    }

    /// The envelope in CRS84, rounded outward to `f32`.
    pub fn bbox84(&self) -> [f64; 4] {
        self.bbox.map(f64::from)
    }

    /// Whether this entry owns a query-scoped memory lease (`Source::Parsed { _charge: Some(_) }`)
    /// that must not be outlived by an unleased `GeomRef` clone in a pull-local `PreparedCache`.
    #[inline]
    pub(crate) fn has_query_lease(&self) -> bool {
        matches!(
            self.geom,
            Source::Parsed {
                _charge: Some(_),
                ..
            }
        )
    }

    /// The envelope as the trees hold it.
    pub(crate) fn bbox(&self) -> [f32; 4] {
        self.bbox
    }

    /// The parsed geometry.
    pub fn geom(&self, snap: &Snapshot) -> Result<GeomRef, GeomError> {
        match &self.geom {
            Source::Parsed { geom: g, .. } => Ok(g.clone()),
            Source::Mapped { file, i, .. } => {
                let shard = &file.cache[*i as usize % file.cache.len()];
                if let Some(hit) = shard.read().get(i) {
                    return Ok(hit.geom.clone());
                }
                let geom = file
                    .decode(*i as usize)
                    .ok_or_else(|| GeomError::new("damaged spatial index record"))?;
                // Reserve both the geometry and the hash table's growth
                // headroom. A denied reservation leaves the record uncached.
                let bytes = geom.mem_size() as u64 + 8 * (size_of::<(u32, Decoded)>() as u64 + 1);
                let Ok(lease) = snap.cache.retained.reserve(bytes) else {
                    // The geometry remains usable by this caller. A later hit
                    // can retry retention after another owner releases credit.
                    return Ok(geom);
                };
                let mut cache = shard.write();
                let hit = cache.entry(*i).or_insert_with(|| {
                    file.decoded.fetch_add(bytes, Ordering::Relaxed);
                    Decoded {
                        geom,
                        _lease: lease,
                    }
                });
                Ok(hit.geom.clone())
            }
        }
    }

    /// The geometry's CRS (without decoding it).
    pub(crate) fn crs(&self) -> CrsRef {
        match &self.geom {
            Source::Parsed { geom: g, .. } => g.crs.clone(),
            Source::Mapped { file, i, .. } => file.crs_of(*i as usize),
        }
    }

    /// Precomputed SI metrics and lightweight metadata (without decoding coordinates).
    pub(crate) fn meta(&self) -> Option<EntryMeta> {
        match &self.geom {
            Source::Parsed { meta, .. } => meta.as_deref().copied(),
            Source::Mapped { file, i, .. } => Some(file.entry(*i as usize).meta),
        }
    }

    /// Estimated memory of the entry and its geometry (an entry of a file: the entry
    /// alone; geometries decoded from files are counted by the file).
    pub(crate) fn bytes(&self) -> u64 {
        let g = match &self.geom {
            Source::Parsed { geom: g, meta, .. } => {
                g.mem_size()
                    + meta
                        .as_ref()
                        .map_or(0, |_| std::mem::size_of::<EntryMeta>())
            }
            Source::Mapped { .. } => 0,
        };
        (std::mem::size_of::<ColumnEntry>() + g) as u64
    }

    /// Vertices of the geometry (without decoding it).
    pub(crate) fn vertices(&self) -> u32 {
        match &self.geom {
            Source::Parsed { geom: g, .. } => g.vertices,
            Source::Mapped { file, i, .. } => file.entry(*i as usize).vertices,
        }
    }

    /// Bytes of the entry's record in a column file.
    fn record_len(&self) -> usize {
        match &self.geom {
            Source::Parsed { geom: g, .. } => persist::encoded_len(g),
            Source::Mapped { file, i, .. } => file.record(*i as usize).map_or(0, <[u8]>::len),
        }
    }
}

/// The smallest `f32` box that contains the `f64` box `b`.
pub(crate) fn round_out(b: [f64; 4]) -> [f32; 4] {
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

/// Why a geometry literal of an indexed predicate is not indexed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Skip {
    /// does not parse
    Malformed,
    /// a CRS this build cannot place on the globe (the IRI, for the status)
    UnknownCrs(Arc<str>),
    /// longer than `maxGeometryBytes` (functions still evaluate it)
    TooLarge,
    /// more than `maxVertices` vertices (functions refuse it too)
    TooComplex,
    /// an empty geometry
    Empty,
}

/// What the column knows of a literal.
#[derive(Clone)]
pub(crate) enum Slot {
    Geom(Arc<ColumnEntry>),
    Skipped(Skip),
    /// not a geometry literal (another datatype, an IRI, a blank node)
    Other,
}

/// A file lookup keeps the geometry entry inline until the caller knows
/// whether it needs query credit, retained credit or just a temporary.
pub(super) enum Lookup {
    Classified(Slot),
    Mapped(ColumnEntry),
}

impl Lookup {
    pub(super) fn into_query(self, ctx: &crate::sparql::ctx::Ctx) -> crate::Result<Slot> {
        match self {
            Self::Classified(s) => Ok(s),
            Self::Mapped(e) => BaseEntry::Mapped(e).into_arc(ctx).map(Slot::Geom),
        }
    }

    fn temporary(self) -> Slot {
        match self {
            Self::Classified(s) => s,
            Self::Mapped(e) => Slot::Geom(Arc::new(e)),
        }
    }
}

impl Slot {
    /// A skipped literal that a `geof:` function could still find in a relation or
    /// within a distance of a constant: one too long to index, or one in a built-in CRS
    /// whose envelope has no place in longitude and latitude. Searches hand its rows
    /// out as candidates whatever the window, so that a pushed filter answers as the
    /// plain one does. The other skipped literals never pass such a test: a malformed
    /// literal or one with too many vertices is a type error for the functions too, an
    /// empty geometry intersects nothing and has no distance, and an unknown CRS has no
    /// common CRS with a constant the index can place.
    pub fn rechecked(&self) -> bool {
        match self {
            Slot::Skipped(Skip::TooLarge) => true,
            Slot::Skipped(Skip::UnknownCrs(iri)) => super::crs::lookup(iri).is_some(),
            _ => false,
        }
    }
}

/// The IRI of a CRS, for the status.
fn crs_iri(c: &CrsRef) -> Arc<str> {
    match c {
        CrsRef::Unknown(iri) => iri.clone(),
        CrsRef::Known(_) => c.iri().into(),
    }
}

/// Result of pure borrowed inspection of a vocabulary key before any geometry parsing.
pub(crate) enum KeyInspection {
    /// No parsing needed: not a geometry literal, too large, or invalid UTF-8.
    Done(Slot),
    /// Valid UTF-8 geometry literal ready to copy and parse outside vocabulary locks.
    Parse { dt: &'static str, lex_len: usize },
}

/// Inspect a borrowed vocabulary key without allocating or parsing. Safe to run under
/// delta/local vocabulary read locks.
pub(crate) fn inspect_key(key: &[u8], cfg: &GeoConfig, recheck: bool) -> KeyInspection {
    if key.first() != Some(&b'"') {
        return KeyInspection::Done(Slot::Other);
    }
    let Some(sep) = key.iter().rposition(|&b| b == KEY_SEP) else {
        return KeyInspection::Done(Slot::Other);
    };
    let suffix = &key[sep + 1..];
    let Some(dt) = suffix.strip_prefix(b"^") else {
        return KeyInspection::Done(Slot::Other);
    };
    let Some(dt) = [WKT_LITERAL, GEOJSON_LITERAL, GML_LITERAL, KML_LITERAL]
        .into_iter()
        .find(|d| d.as_bytes() == dt)
    else {
        return KeyInspection::Done(Slot::Other);
    };
    let lex = &key[1..sep];
    if lex.len() > cfg.max_geometry_bytes && !recheck {
        return KeyInspection::Done(Slot::Skipped(Skip::TooLarge));
    }
    if std::str::from_utf8(lex).is_err() {
        return KeyInspection::Done(Slot::Skipped(Skip::Malformed));
    }
    KeyInspection::Parse {
        dt,
        lex_len: lex.len(),
    }
}

/// Extract the UTF-8 lexical form of a literal key previously accepted by [`inspect_key`].
pub(crate) fn extract_lex(key: &[u8]) -> Option<&str> {
    if key.first() != Some(&b'"') {
        return None;
    }
    let sep = key.iter().rposition(|&b| b == KEY_SEP)?;
    std::str::from_utf8(&key[1..sep]).ok()
}

/// Parse an already-extracted geometry literal lexical form outside any vocabulary lock.
///
/// `compute_meta` controls whether persistent index metadata (`EntryMeta` and polygon
/// approximations) is precomputed; persistent index builds pass `!recheck`, while
/// query-time fallback scans pass `false` since they only need the envelope and geometry.
pub(crate) fn parse_slot(
    lex: &str,
    dt: &'static str,
    cfg: &GeoConfig,
    recheck: bool,
    compute_meta: bool,
) -> Slot {
    // the parser is not trusted with arbitrary input: a panic is a malformed literal
    let parsed = std::panic::catch_unwind(|| super::parse::parse(lex, dt));
    let mut g = match parsed {
        Ok(Ok(g)) => g,
        _ => return Slot::Skipped(Skip::Malformed),
    };
    if g.vertices > cfg.max_vertices {
        return Slot::Skipped(Skip::TooComplex);
    }
    if g.empty {
        return Slot::Skipped(Skip::Empty);
    }
    if let CrsRef::Unknown(iri) = &g.crs {
        return Slot::Skipped(Skip::UnknownCrs(iri.clone()));
    }
    match g.bbox84() {
        Some(b) if b.iter().all(|x| x.is_finite()) => {
            let meta = if compute_meta {
                g.build_approx();
                Some(EntryMeta::compute(&g, cfg.distance))
            } else {
                None
            };
            Slot::Geom(Arc::new(ColumnEntry::with_meta(Arc::new(g), b, meta)))
        }
        _ if recheck => Slot::Geom(Arc::new(ColumnEntry::with_meta(
            Arc::new(g),
            [-180.0, -90.0, 180.0, 90.0],
            None,
        ))),
        _ => Slot::Skipped(Skip::UnknownCrs(crs_iri(&g.crs))),
    }
}

/// Estimated retained bytes of one cached `Slot`.
pub(crate) fn slot_bytes(slot: &Slot) -> u64 {
    match slot {
        Slot::Skipped(Skip::UnknownCrs(iri)) => (iri.len() as u64).saturating_add(64),
        _ => 64,
    }
}

/// Classify and parse literal `id` under query memory controls without holding delta or
/// local vocabulary locks across geometry parsing. Admits parse working memory onto
/// `parse_charge` before copying the lexical form or invoking the parser.
pub(crate) fn classify_controlled(
    ctx: &crate::sparql::ctx::Ctx,
    id: Id,
    cfg: &GeoConfig,
    recheck: bool,
    parse_charge: &crate::sparql::ctx::Charge<'_>,
) -> crate::error::Result<Slot> {
    let inspection = ctx.with_controlled_key(id, |k| Ok(inspect_key(k, cfg, recheck)))?;
    let (dt, lex_len) = match inspection {
        None => return Ok(Slot::Other),
        Some(KeyInspection::Done(slot)) => return Ok(slot),
        Some(KeyInspection::Parse { dt, lex_len }) => (dt, lex_len),
    };
    let work_bytes = (lex_len as u64).saturating_mul(4).saturating_add(256);
    parse_charge.add(work_bytes)?;
    ctx.check()?;
    let lex = ctx
        .with_controlled_key(id, |k| Ok(extract_lex(k).map(str::to_owned)))?
        .flatten();
    let Some(lex) = lex else {
        return Ok(Slot::Other);
    };
    if dt == GEOJSON_LITERAL {
        parse_charge.add(super::parse::geojson_structure_bytes(&lex))?;
        ctx.check()?;
    }
    let mut slot = parse_slot(&lex, dt, cfg, recheck, false);
    drop(lex);
    ctx.check()?;
    if let Slot::Geom(entry) = &mut slot {
        let entry = Arc::get_mut(entry).expect("newly parsed geometry");
        let bytes = entry.bytes()
            + std::mem::size_of::<crate::sparql::query_memory::QueryMemoryLease>() as u64;
        let Source::Parsed { _charge, .. } = &mut entry.geom else {
            unreachable!("newly parsed geometry");
        };
        *_charge = Some(Box::new(parse_charge.output_lease(bytes)?));
    }
    Ok(slot)
}

/// Classify the literal with vocabulary key `key` under the limits of `cfg`.
pub(crate) fn classify(key: &[u8], cfg: &GeoConfig) -> Slot {
    classify_with(key, cfg, false)
}

/// The geometry of a [`Slot::rechecked`] literal, parsed as functions parse it (no
/// length limit); an envelope off the globe becomes the whole world, so every window
/// meets it.
#[cfg(test)]
fn recheck(key: &[u8], cfg: &GeoConfig) -> Option<Arc<ColumnEntry>> {
    match classify_with(key, cfg, true) {
        Slot::Geom(e) => Some(e),
        _ => None,
    }
}

fn classify_with(key: &[u8], cfg: &GeoConfig, recheck: bool) -> Slot {
    match inspect_key(key, cfg, recheck) {
        KeyInspection::Done(slot) => slot,
        KeyInspection::Parse { dt, .. } => match extract_lex(key) {
            Some(lex) => parse_slot(lex, dt, cfg, recheck, !recheck),
            None => Slot::Skipped(Skip::Malformed),
        },
    }
}

/// Literal counts of the status: indexed literals, skipped ones by reason, literals per
/// CRS (every parsed, non-empty literal, unknown CRSs included), and memory.
#[derive(Clone, Debug, Default)]
pub(crate) struct Counts {
    pub literals: u64,
    pub malformed: u64,
    pub unknown_crs: u64,
    pub too_large: u64,
    pub empty: u64,
    pub out_of_wgs84_bounds: u64,
    pub crs: FxHashMap<Arc<str>, u64>,
    pub bytes: u64,
}

impl Counts {
    pub fn add(&mut self, s: &Slot) {
        match s {
            Slot::Geom(e) => {
                self.literals += 1;
                self.bytes += e.bytes();
                self.crs_seen(&e.crs());
                if !entry_all_coords_in_wgs84_bounds(e) {
                    self.out_of_wgs84_bounds += 1;
                }
            }
            Slot::Skipped(Skip::Malformed) => self.malformed += 1,
            Slot::Skipped(Skip::TooLarge | Skip::TooComplex) => self.too_large += 1,
            Slot::Skipped(Skip::Empty) => self.empty += 1,
            Slot::Skipped(Skip::UnknownCrs(iri)) => {
                self.unknown_crs += 1;
                // Each skipped slot owns an Arc<str> with exactly len bytes.
                // Equal IRIs can have distinct allocations despite the counts map.
                self.bytes = self.bytes.saturating_add(iri.len() as u64);
                *self.crs.entry(iri.clone()).or_default() += 1;
            }
            Slot::Other => {}
        }
    }

    fn crs_seen(&mut self, c: &CrsRef) {
        if let CrsRef::Known(id) = c
            && *id == CRS84
            && let Some(n) = self.crs.get_mut(CRS84_IRI)
        {
            *n += 1;
            return;
        }
        *self.crs.entry(crs_iri(c)).or_default() += 1;
    }

    pub fn merge(&mut self, o: &Counts) {
        self.literals += o.literals;
        self.malformed += o.malformed;
        self.unknown_crs += o.unknown_crs;
        self.too_large += o.too_large;
        self.empty += o.empty;
        self.out_of_wgs84_bounds += o.out_of_wgs84_bounds;
        self.bytes += o.bytes;
        for (k, v) in &o.crs {
            *self.crs.entry(k.clone()).or_default() += v;
        }
    }
}

/// The literals the commit path classified since the build.
#[derive(Default)]
struct Extra {
    lease: Option<sparkles_budget::MemoryLease>,
    map: FxHashMap<u64, Slot>,
    // Base literals reused by inserted quads. The file already counted
    // their literal and CRS, so only the new storage contributes bytes.
    mapped: FxHashMap<u64, Arc<ColumnEntry>>,
    mapped_table: Option<sparkles_budget::MemoryLease>,
    counts: Counts,
    /// W3C Basic Geo points met by commits, and their ids by `[s, g, lat, long]`
    pairs: FxHashMap<u64, Pair>,
    pair_ids: FxHashMap<[u64; 4], u64>,
}

impl Extra {
    fn retain_mapped(
        &mut self,
        snap: &Snapshot,
        id: u64,
        mut entry: ColumnEntry,
    ) -> crate::Result<Slot> {
        if let Some(shared) = self.mapped.get(&id) {
            return Ok(Slot::Geom(shared.clone()));
        }
        let Source::Mapped { _charge, .. } = &mut entry.geom else {
            unreachable!("mapped column lookup");
        };
        *_charge = snap
            .cache
            .retained
            .reserve(ENTRY_ARC_BYTES)?
            .map(|lease| MappedCredit::Retained { _lease: lease });
        if self.mapped.len() == self.mapped.capacity() {
            // Keep both tables covered until the resize has completed.
            let next = table_grown(self.mapped.capacity(), self.mapped.len(), 1);
            let bytes = table_bytes_for::<(u64, Arc<ColumnEntry>)>(next);
            let lease = snap.cache.retained.reserve(bytes as u64)?;
            self.mapped.reserve(1);
            self.mapped_table = lease;
        }
        let entry = Arc::new(entry);
        self.mapped.insert(id, entry.clone());
        Ok(Slot::Geom(entry))
    }

    fn admit(&mut self, snap: &Snapshot, bytes: u64) -> crate::Result<()> {
        let held = self.lease.as_ref().map_or(0, |l| l.bytes());
        snap.cache
            .retained
            .resize(&mut self.lease, held.saturating_add(bytes))
    }
}

/// The geometry column of one build (one generation and configuration).
pub(crate) struct Column {
    /// the base literals of the indexed predicates (immutable after the build)
    base: FxHashMap<u64, Slot>,
    base_counts: Counts,
    /// literals met by commits since: delta literals, and base literals that were not
    /// objects of indexed predicates in the base. Ids are stable within a generation, so
    /// entries are never removed.
    extra: RwLock<Extra>,
    /// the file the base literals were read from
    file: Option<Arc<ColumnFile>>,
    /// the W3C Basic Geo points of the base rows (their geometries are in `base`)
    pairs: FxHashMap<u64, Pair>,
    /// base literals the build parsed, and those it took from the previous generation
    pub parsed: u64,
    pub reused: u64,
}

/// What a build may take from the previous generation: its snapshot (to find a literal's
/// id there by its key) and its column, built under the same configuration.
pub(crate) struct Reuse<'a> {
    pub snap: &'a Snapshot,
    pub column: &'a Column,
}

/// Distinct literals classified per parallel block of a build.
const BLOCK: usize = 4096;

impl Column {
    pub fn empty() -> Column {
        Column {
            base: FxHashMap::default(),
            base_counts: Counts::default(),
            extra: RwLock::new(Extra::default()),
            file: None,
            pairs: FxHashMap::default(),
            parsed: 0,
            reused: 0,
        }
    }

    /// Classify the distinct base-vocabulary ids `ids` (sorted) of `snap`'s generation
    /// in parallel blocks; a literal the previous generation's column holds (`reuse`)
    /// is taken from it instead of being parsed again. `step` admits each
    /// classified slot before the worker retains it for the shared base.
    pub fn build(
        snap: &Snapshot,
        ids: &[u64],
        cfg: &GeoConfig,
        reuse: Option<&Reuse<'_>>,
        step: &(dyn Fn(usize, u64) -> crate::error::Result<()> + Sync),
    ) -> crate::error::Result<Column> {
        use rayon::prelude::*;
        let vocab = &snap.generation.vocab;
        let reused = AtomicU64::new(0);
        let blocks: Vec<Vec<(u64, Slot)>> = ids
            .par_chunks(BLOCK)
            .map(|chunk| {
                let payloads: Vec<u64> =
                    chunk.iter().map(|&o| vocab.rank_or_end(Id(o)).0).collect();
                let mut out = Vec::with_capacity(chunk.len());
                let mut n = 0;
                let mut result = Ok(());
                vocab.get_sorted(&payloads, |pl, key| {
                    if result.is_err() {
                        return;
                    }
                    let prev = reuse.and_then(|r| r.column.get(r.snap.lookup_key(key)?.0));
                    if prev.is_some() {
                        n += 1;
                    }
                    let slot = prev.unwrap_or_else(|| classify(key, cfg));
                    let bytes = slot_bytes(&slot)
                        + match &slot {
                            Slot::Geom(e) => e.bytes(),
                            _ => 0,
                        };
                    result = step(1, bytes);
                    if result.is_ok() {
                        out.push((vocab.id_for_rank(crate::vocab::VocabRank(pl)).0, slot));
                    }
                });
                result?;
                reused.fetch_add(n, Ordering::Relaxed);
                Ok(out)
            })
            .collect::<crate::error::Result<_>>()?;
        let mut base = FxHashMap::default();
        base.reserve(ids.len());
        let mut counts = Counts::default();
        for (id, s) in blocks.into_iter().flatten() {
            counts.add(&s);
            base.insert(id, s);
        }
        let reused = reused.into_inner();
        Ok(Column {
            base,
            base_counts: counts,
            extra: RwLock::new(Extra::default()),
            file: None,
            pairs: FxHashMap::default(),
            parsed: ids.len() as u64 - reused,
            reused,
        })
    }

    /// Immediate metadata/geometry access or a build that charges its own slots.
    /// Queries retaining an entry use lookup and into_query.
    pub fn get(&self, o: u64) -> Option<Slot> {
        self.lookup(o).map(Lookup::temporary)
    }

    pub(super) fn lookup(&self, o: u64) -> Option<Lookup> {
        self.base_lookup(o).or_else(|| {
            self.extra
                .read()
                .map
                .get(&o)
                .cloned()
                .map(Lookup::Classified)
        })
    }

    fn base_lookup(&self, o: u64) -> Option<Lookup> {
        self.base
            .get(&o)
            .cloned()
            .map(Lookup::Classified)
            .or_else(|| self.file.as_ref()?.lookup(o))
    }

    fn base_slot(&self, o: u64) -> Option<Slot> {
        self.base_lookup(o).map(Lookup::temporary)
    }

    /// The indexed geometry of a base literal (no lock).
    pub fn base_entry(&self, o: u64) -> Option<BaseEntry<'_>> {
        match self.base.get(&o) {
            Some(Slot::Geom(e)) => Some(BaseEntry::Shared(e)),
            Some(_) => None,
            None => {
                let file = self.file.as_ref()?;
                let i = file.find(o)?;
                let e = file.entry(i);
                (e.kind == KIND_GEOM).then(|| {
                    BaseEntry::Mapped(ColumnEntry {
                        bbox: e.bbox,
                        geom: Source::Mapped {
                            _charge: None,
                            file: file.clone(),
                            i: i as u32,
                        },
                    })
                })
            }
        }
    }

    /// The geometry of object `o` of `snap`, classified now (and remembered) if the
    /// column has not seen it.
    pub fn get_or_classify(&self, o: Id, snap: &Snapshot, cfg: &GeoConfig) -> crate::Result<Slot> {
        if !matches!(o.tag(), Tag::Vocab | Tag::Delta) {
            return Ok(Slot::Other);
        }
        match self.lookup(o.0) {
            Some(Lookup::Classified(s)) => return Ok(s),
            Some(Lookup::Mapped(e)) => return self.extra.write().retain_mapped(snap, o.0, e),
            None => {}
        }
        let s = match snap.key(o) {
            Some(k) => classify(&k, cfg),
            None => Slot::Other,
        };
        let mut x = self.extra.write();
        if let Some(prev) = x.map.get(&o.0) {
            return Ok(prev.clone());
        }
        let bytes = slot_bytes(&s)
            + match &s {
                Slot::Geom(e) => e.bytes(),
                _ => 0,
            };
        x.admit(snap, bytes)?;
        x.counts.add(&s);
        x.map.insert(o.0, s.clone());
        Ok(s)
    }

    /// Add the W3C Basic Geo points of the base: their pairs, and their geometries
    /// (`None`: the column read them from its file already).
    pub fn add_base_pairs(&mut self, pairs: Vec<(u64, Pair, Option<Arc<ColumnEntry>>)>) {
        self.pairs.reserve(pairs.len());
        for (id, p, e) in pairs {
            if let Some(e) = e {
                // memory, but no literal of the counts
                self.base_counts.bytes += e.bytes();
                self.base.insert(id, Slot::Geom(e));
            }
            self.pairs.insert(id, p);
        }
    }

    /// The base's W3C Basic Geo points, by id.
    pub fn base_pairs(&self) -> Vec<(u64, Pair)> {
        let mut v: Vec<(u64, Pair)> = self.pairs.iter().map(|(&k, &p)| (k, p)).collect();
        v.sort_unstable_by_key(|x| x.0);
        v
    }

    /// The pair of the point `o` (base or commit path).
    pub fn pair(&self, o: u64) -> Option<Pair> {
        if let Some(p) = self.pairs.get(&o) {
            return Some(*p);
        }
        self.extra.read().pairs.get(&o).copied()
    }

    /// The point of subject `s`, graph `g` and the objects `lat`, `long` met by a commit:
    /// its id and geometry, made by `make` the first time (`None`: not a point).
    pub fn commit_pair(
        &self,
        snap: &Snapshot,
        key: [u64; 4],
        make: impl FnOnce() -> Option<(Pair, Arc<ColumnEntry>)>,
    ) -> crate::Result<Option<(u64, Arc<ColumnEntry>)>> {
        let entry = |x: &Extra, id: u64| match x.map.get(&id) {
            Some(Slot::Geom(e)) => Some((id, e.clone())),
            _ => None,
        };
        if let Some(&id) = self.extra.read().pair_ids.get(&key) {
            return Ok(entry(&self.extra.read(), id));
        }
        let Some((pair, e)) = make() else {
            return Ok(None);
        };
        let mut x = self.extra.write();
        if let Some(&id) = x.pair_ids.get(&key) {
            return Ok(entry(&x, id));
        }
        let id = wgs84::pair_id((self.pairs.len() + x.pairs.len()) as u64);
        // The slot, id-to-pair and coordinate-to-id maps grow together.
        x.admit(snap, e.bytes().saturating_add(192))?;
        x.counts.bytes += e.bytes();
        x.map.insert(id, Slot::Geom(e.clone()));
        x.pairs.insert(id, pair);
        x.pair_ids.insert(key, id);
        Ok(Some((id, e)))
    }

    /// Counts over every literal classified so far.
    pub fn counts(&self) -> Counts {
        let mut c = self.base_counts.clone();
        c.merge(&self.extra.read().counts);
        c
    }

    /// Whether every indexed base geometry in this column has all coordinates (including
    /// polygon/multipolygon interior rings and geometry collections) within standard
    /// WGS 84 bounds (`[-180, 180]` lon, `[-90, 90]` lat).
    #[inline]
    pub(crate) fn base_all_in_wgs84_bounds(&self) -> bool {
        self.base_counts.out_of_wgs84_bounds == 0
    }

    /// Estimated memory of the column (geometries decoded from its file included).
    pub fn bytes(&self) -> u64 {
        let extra = self.extra.read();
        let slots = (self.base.capacity() + extra.map.capacity()) as u64;
        let crs = (self.base_counts.crs.capacity() + extra.counts.crs.capacity()) as u64;
        let decoded = self
            .file
            .as_ref()
            .map_or(0, |f| f.decoded.load(Ordering::Relaxed));
        self.base_counts.bytes
            + extra.counts.bytes
            + extra.mapped.len() as u64 * ENTRY_ARC_BYTES
            + table_bytes_for::<(u64, Arc<ColumnEntry>)>(extra.mapped.capacity()) as u64
            + slots * 64
            + crs * size_of::<(Arc<str>, u64)>() as u64
            + decoded
            + self.pairs.capacity() as u64 * 64
            + extra.pairs.capacity() as u64 * 64
            + extra.pair_ids.capacity() as u64 * 64
    }

    /// Bytes of geometry records decoded from the mapped `column.spkg` file so far.
    #[cfg(test)]
    pub(crate) fn decoded_bytes(&self) -> u64 {
        self.file
            .as_ref()
            .map_or(0, |f| f.decoded.load(Ordering::Relaxed))
    }

    /// Write the base literals to `path` (`column.spkg`), for the generation and
    /// configuration `ident`.
    pub fn write(&self, path: &Path, ident: &Identity) -> crate::error::Result<()> {
        let mut ids: Vec<u64> = self.base.keys().copied().collect();
        if let Some(file) = &self.file {
            ids.extend((0..file.n).map(|i| file.entry(i).o));
        }
        ids.sort_unstable();
        ids.dedup();
        // the CRS table, and each entry's place in the data
        let mut crs: Vec<Arc<str>> = Vec::new();
        let mut crs_ix: FxHashMap<Arc<str>, u32> = FxHashMap::default();
        let mut ix = |iri: &str| -> u32 {
            if let Some(&i) = crs_ix.get(iri) {
                return i;
            }
            let a: Arc<str> = iri.into();
            crs.push(a.clone());
            crs_ix.insert(a, crs.len() as u32 - 1);
            crs.len() as u32 - 1
        };
        let mut entries = Vec::with_capacity(ids.len() * ENTRY);
        let mut off = 0u64;
        for &o in &ids {
            let (kind, crs_i, bbox, len, vertices, meta) = match &self
                .base_slot(o)
                .expect("base directory key")
            {
                Slot::Geom(e) => (
                    KIND_GEOM,
                    ix(e.crs().iri()),
                    e.bbox,
                    e.record_len() as u32,
                    e.vertices(),
                    e.meta().unwrap_or_else(EntryMeta::empty_non_geom),
                ),
                Slot::Skipped(Skip::UnknownCrs(iri)) => (
                    KIND_UNKNOWN_CRS,
                    ix(iri),
                    [0.0; 4],
                    0,
                    0,
                    EntryMeta::empty_non_geom(),
                ),
                Slot::Skipped(s) => (skip_code(s), 0, [0.0; 4], 0, 0, EntryMeta::empty_non_geom()),
                Slot::Other => (KIND_OTHER, 0, [0.0; 4], 0, 0, EntryMeta::empty_non_geom()),
            };
            entries.extend_from_slice(&o.to_le_bytes());
            entries.extend_from_slice(&off.to_le_bytes());
            for x in bbox {
                entries.extend_from_slice(&x.to_le_bytes());
            }
            entries.extend_from_slice(&len.to_le_bytes());
            entries.extend_from_slice(&vertices.to_le_bytes());
            entries.extend_from_slice(&kind.to_le_bytes());
            entries.extend_from_slice(&crs_i.to_le_bytes());
            entries.extend_from_slice(&meta.area_m2.to_le_bytes());
            entries.extend_from_slice(&meta.length_m.to_le_bytes());
            entries.extend_from_slice(&meta.perimeter_m.to_le_bytes());
            entries.extend_from_slice(&[
                meta.dim as u8,
                meta.metric_model,
                meta.flags,
                meta.declared,
            ]);
            entries.extend_from_slice(&0u32.to_le_bytes());
            off += u64::from(len);
        }
        let mut index = persist::index_prefix(ident);
        index.extend_from_slice(&(ids.len() as u64).to_le_bytes());
        index.extend_from_slice(&(crs.len() as u64).to_le_bytes());
        for iri in &crs {
            index.extend_from_slice(&(iri.len() as u32).to_le_bytes());
            index.extend_from_slice(iri.as_bytes());
        }
        index.resize(persist::pad8(index.len()), 0);
        index.extend_from_slice(&entries);
        drop(entries);
        persist::write_file(
            path,
            FileKind::Column,
            ident,
            ids.len() as u64,
            &index,
            |sink| {
                let mut buf = Vec::new();
                for &o in &ids {
                    if let Slot::Geom(e) = &self.base_slot(o).expect("base directory key") {
                        match &e.geom {
                            Source::Parsed { geom: g, .. } => {
                                buf.clear();
                                persist::encode(g, &mut buf)?;
                                sink.put(&buf)?;
                            }
                            Source::Mapped { file, i, .. } => {
                                sink.put(file.record(*i as usize).unwrap_or_default())?
                            }
                        }
                    }
                }
                Ok(())
            },
        )
    }

    /// The column of the file `map` (`column.spkg`, checked); `Err` names what is
    /// wrong with it.
    pub fn read(map: Arc<Mapped>) -> Result<Column, String> {
        let file = Arc::new(ColumnFile::new(map)?);
        if file.n > u32::MAX as usize {
            return Err("too many column entries".into());
        }
        let mut counts = Counts::default();
        let mut last = None;
        let mut off = 0u64;
        for i in 0..file.n {
            let e = file.entry(i);
            if last.is_some_and(|l| l >= e.o) {
                return Err("column entries out of order".into());
            }
            last = Some(e.o);
            if e.reserved != 0 {
                return Err("damaged column entry metadata".into());
            }
            let slot = match e.kind {
                KIND_GEOM => {
                    // records follow each other in entry order
                    if e.off != off || file.record(i).is_none() || e.crs as usize >= file.crs.len()
                    {
                        return Err("column entry out of bounds".into());
                    }
                    let crs = &file.crs[e.crs as usize];
                    if !e.meta.is_valid(true, Some(crs))
                        || (e.meta.wgs84_in_bounds()
                            && !super::index::wgs84_box_in_bounds(e.bbox.map(f64::from)))
                    {
                        return Err("damaged column entry metadata".into());
                    }
                    off += u64::from(e.len);
                    if !wgs84::is_pair(e.o) {
                        let entry = ColumnEntry {
                            bbox: e.bbox,
                            geom: Source::Mapped {
                                _charge: None,
                                file: file.clone(),
                                i: i as u32,
                            },
                        };
                        counts.literals += 1;
                        counts.crs_seen(crs);
                        if !entry_all_coords_in_wgs84_bounds(&entry) {
                            counts.out_of_wgs84_bounds += 1;
                        }
                    }
                    continue;
                }
                KIND_UNKNOWN_CRS => {
                    if !e.meta.is_valid(false, None) {
                        return Err("damaged column entry metadata".into());
                    }
                    match file.crs.get(e.crs as usize) {
                        Some(c) => Slot::Skipped(Skip::UnknownCrs(match c {
                            CrsRef::Unknown(iri) => iri.clone(),
                            c => c.iri().into(),
                        })),
                        None => return Err("column entry out of bounds".into()),
                    }
                }
                KIND_OTHER => {
                    if !e.meta.is_valid(false, None) {
                        return Err("damaged column entry metadata".into());
                    }
                    Slot::Other
                }
                k => {
                    if !e.meta.is_valid(false, None) {
                        return Err("damaged column entry metadata".into());
                    }
                    Slot::Skipped(skip_of(k).ok_or("unknown column entry kind")?)
                }
            };
            // points of W3C Basic Geo pairs are no literals
            if !wgs84::is_pair(e.o) {
                counts.add(&slot);
            }
        }
        if persist::pad8(off as usize) != file.map.data().len() {
            return Err("column data has the wrong length".into());
        }
        Ok(Column {
            base: FxHashMap::default(),
            base_counts: counts,
            extra: RwLock::new(Extra::default()),
            file: Some(file),
            pairs: FxHashMap::default(),
            parsed: 0,
            reused: 0,
        })
    }
}

/// Bytes of a column file entry (v3: 48-byte header + 32-byte precomputed metrics/meta).
const ENTRY: usize = 80;

const KIND_GEOM: u32 = 0;
const KIND_UNKNOWN_CRS: u32 = 2;
const KIND_OTHER: u32 = 6;

fn skip_code(s: &Skip) -> u32 {
    match s {
        Skip::Malformed => 1,
        Skip::UnknownCrs(_) => KIND_UNKNOWN_CRS,
        Skip::TooLarge => 3,
        Skip::TooComplex => 4,
        Skip::Empty => 5,
    }
}

fn skip_of(k: u32) -> Option<Skip> {
    Some(match k {
        1 => Skip::Malformed,
        3 => Skip::TooLarge,
        4 => Skip::TooComplex,
        5 => Skip::Empty,
        _ => return None,
    })
}

/// An entry of a column file.
struct RawEntry {
    o: u64,
    off: u64,
    bbox: [f32; 4],
    len: u32,
    vertices: u32,
    kind: u32,
    crs: u32,
    meta: EntryMeta,
    reserved: u32,
}

/// A mapped `column.spkg`.
pub(crate) struct ColumnFile {
    map: Arc<Mapped>,
    crs: Vec<CrsRef>,
    /// where the entries start in the index section
    entries: usize,
    n: usize,
    /// memory of the geometries decoded so far
    decoded: AtomicU64,
    // Handles are transient. The file retains each admitted decode once,
    // even across unrelated lookups or concurrent readers of the same ID.
    cache: [RwLock<FxHashMap<u32, Decoded>>; 16],
}

impl ColumnFile {
    fn new(map: Arc<Mapped>) -> Result<ColumnFile, String> {
        let idx = map.index();
        let bad = || "damaged column index".to_string();
        let n = persist::read_u64(idx, 16).ok_or_else(bad)?;
        let ncrs = persist::read_u64(idx, 24).ok_or_else(bad)?;
        if n != map.header.rows {
            return Err(bad());
        }
        let mut at = 32;
        let mut crs = Vec::new();
        for _ in 0..ncrs {
            let len = persist::read_u32(idx, at).ok_or_else(bad)? as usize;
            let b = idx.get(at + 4..at + 4 + len).ok_or_else(bad)?;
            let iri = std::str::from_utf8(b).map_err(|_| bad())?;
            crs.push(CrsRef::from_iri(Some(iri)));
            at += 4 + len;
        }
        let entries = persist::pad8(at);
        let n = usize::try_from(n).map_err(|_| bad())?;
        if n.checked_mul(ENTRY).and_then(|b| b.checked_add(entries)) != Some(idx.len()) {
            return Err(bad());
        }
        Ok(ColumnFile {
            map,
            crs,
            entries,
            n,
            decoded: AtomicU64::new(0),
            cache: Default::default(),
        })
    }

    fn find(&self, id: u64) -> Option<usize> {
        // Only touch the ID of each fixed-width record until we find it.
        let directory = &self.map.index()[self.entries..];
        let (mut lo, mut hi) = (0, self.n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let at = mid * ENTRY;
            let key = u64::from_le_bytes(directory[at..at + 8].try_into().unwrap());
            match key.cmp(&id) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    fn lookup(self: &Arc<Self>, id: u64) -> Option<Lookup> {
        let mid = self.find(id)?;
        let e = self.entry(mid);
        if e.kind == KIND_GEOM {
            return Some(Lookup::Mapped(ColumnEntry {
                bbox: e.bbox,
                geom: Source::Mapped {
                    _charge: None,
                    file: self.clone(),
                    i: mid as u32,
                },
            }));
        }
        Some(Lookup::Classified(match e.kind {
            KIND_UNKNOWN_CRS => Slot::Skipped(Skip::UnknownCrs(crs_iri(&self.crs[e.crs as usize]))),
            KIND_OTHER => Slot::Other,
            k => Slot::Skipped(skip_of(k)?),
        }))
    }

    fn entry(&self, i: usize) -> RawEntry {
        let b = &self.map.index()[self.entries + i * ENTRY..][..ENTRY];
        let u32_at = |k: usize| u32::from_le_bytes(b[k..k + 4].try_into().unwrap());
        let f32_at = |k: usize| f32::from_le_bytes(b[k..k + 4].try_into().unwrap());
        let f64_at = |k: usize| f64::from_le_bytes(b[k..k + 8].try_into().unwrap());
        RawEntry {
            o: u64::from_le_bytes(b[0..8].try_into().unwrap()),
            off: u64::from_le_bytes(b[8..16].try_into().unwrap()),
            bbox: [f32_at(16), f32_at(20), f32_at(24), f32_at(28)],
            len: u32_at(32),
            vertices: u32_at(36),
            kind: u32_at(40),
            crs: u32_at(44),
            meta: EntryMeta {
                area_m2: f64_at(48),
                length_m: f64_at(56),
                perimeter_m: f64_at(64),
                dim: b[72] as i8,
                metric_model: b[73],
                flags: b[74],
                declared: b[75],
            },
            reserved: u32_at(76),
        }
    }

    /// The record of entry `i` (`None`: out of the data).
    fn record(&self, i: usize) -> Option<&[u8]> {
        let e = self.entry(i);
        let start = usize::try_from(e.off).ok()?;
        self.map
            .data()
            .get(start..start.checked_add(e.len as usize)?)
    }

    fn crs_of(&self, i: usize) -> CrsRef {
        self.crs
            .get(self.entry(i).crs as usize)
            .cloned()
            .unwrap_or(CrsRef::Known(CRS84))
    }

    /// Decode the geometry of entry `i`.
    fn decode(&self, i: usize) -> Option<GeomRef> {
        let g = persist::decode(self.record(i)?, self.crs_of(i))?;
        Some(Arc::new(g))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(lex: &str, dt: &str) -> Vec<u8> {
        let mut k = vec![b'"'];
        k.extend_from_slice(lex.as_bytes());
        k.push(KEY_SEP);
        k.push(b'^');
        k.extend_from_slice(dt.as_bytes());
        k
    }

    #[test]
    fn compact_geojson_refuses_before_allocating_the_value_tree() {
        use crate::error::{BudgetKind, Error};
        use crate::sparql::ctx::Ctx;
        use crate::store::{Store, StoreOptions};
        use oxrdf::{Literal, NamedNode, Term};

        let positions = 8192;
        let lex = format!(
            r#"{{"type":"LineString","coordinates":[{}[1,1]]}}"#,
            "[0,0],".repeat(positions - 1)
        );
        let term = Term::Literal(Literal::new_typed_literal(
            &lex,
            NamedNode::new_unchecked(GEOJSON_LITERAL),
        ));
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        let id = ctx.intern_term(&term);
        let baseline = ctx.live_bytes_for_tests();
        // The old lexical allowance and retained coordinate array both fit here.
        // Three JSON value slots per position already exceed the remaining budget.
        ctx.mem_limit = baseline + 256 * 1024;
        let mut result = None;
        let peak = crate::test_alloc::record_peak_live(|| {
            let charge = ctx.charge(0).unwrap();
            result = Some(classify_controlled(
                &ctx,
                id,
                &GeoConfig::default(),
                true,
                &charge,
            ));
        });
        assert!(
            peak < 2 * lex.len(),
            "parser allocated {peak} bytes before refusing"
        );
        assert!(matches!(
            result.unwrap(),
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
        ));
        assert_eq!(ctx.live_bytes_for_tests(), baseline);

        let control = Ctx::new(store.snapshot());
        let id = control.intern_term(&term);
        let baseline = control.live_bytes_for_tests();
        let charge = control.charge(0).unwrap();
        let slot = classify_controlled(&control, id, &GeoConfig::default(), true, &charge).unwrap();
        let Slot::Geom(entry) = slot else {
            panic!("compact GeoJSON control must parse");
        };
        assert_eq!(
            entry.geom(&control.snap).unwrap().vertices,
            positions as u32
        );
        assert!(control.live_bytes_for_tests() >= baseline + entry.bytes());
        drop(entry);
        assert_eq!(control.live_bytes_for_tests(), baseline);
    }

    fn check_geojson_parse_peak(lex: &str, check: impl FnOnce(&Slot)) {
        use crate::sparql::ctx::Ctx;
        use crate::store::{Store, StoreOptions};
        use oxrdf::{Literal, NamedNode, Term};

        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        let id = ctx.intern_term(&Term::Literal(Literal::new_typed_literal(
            lex,
            NamedNode::new_unchecked(GEOJSON_LITERAL),
        )));
        let baseline = ctx.live_bytes_for_tests();
        const HEADROOM: usize = 320 * 1024;
        ctx.mem_limit = baseline + HEADROOM as u64;
        let mut slot = None;
        let peak = crate::test_alloc::record_peak_live(|| {
            let charge = ctx.charge(0).unwrap();
            slot =
                Some(classify_controlled(&ctx, id, &GeoConfig::default(), true, &charge).unwrap());
        });
        assert!(peak <= HEADROOM, "GeoJSON parse allocated {peak} bytes");
        let slot = slot.unwrap();
        check(&slot);
        if let Slot::Geom(entry) = &slot {
            assert!(ctx.live_bytes_for_tests() >= baseline + entry.bytes());
        }
        drop(slot);
        assert_eq!(ctx.live_bytes_for_tests(), baseline);
    }

    #[test]
    fn geojson_foreign_member_does_not_parse_a_value_tree_inside_a_string() {
        // The escaped spelling tests the decoded key. Its array text must
        // stay a string even when this is the first key of a nested object.
        let lex = format!(
            r#"{{"type":"Point","coordinates":[1,2],"properties":{{"$serde_json::private::\u0052awValue":"[{}0]"}}}}"#,
            "0,".repeat(32767)
        );
        check_geojson_parse_peak(&lex, |slot| {
            let Slot::Geom(entry) = slot else {
                panic!("the foreign member must not affect the point");
            };
            assert_eq!(entry.bbox84(), [1.0, 2.0, 1.0, 2.0]);
        });
    }

    #[test]
    fn geojson_unknown_type_diagnostic_stays_in_the_parse_budget() {
        // JSON allows raw DEL, which Rust's Debug can expand to six bytes.
        let lex = format!(r#"{{"type":"{}"}}"#, "\x7f".repeat(65536));
        check_geojson_parse_peak(&lex, |slot| {
            assert!(matches!(slot, Slot::Skipped(Skip::Malformed)));
        });
    }

    #[test]
    fn geojson_fractional_point_classifies_with_literal_reserved_keys() {
        let valid = r#"{"type":"Point","coordinates":[2.25,48.84],"properties":{"$serde_json::private::Number":"not a number","extra":1}}"#;
        check_geojson_parse_peak(valid, |slot| {
            let Slot::Geom(entry) = slot else {
                panic!("fractional Point with literal reserved foreign key must parse");
            };
            let Source::Parsed { geom, .. } = &entry.geom else {
                panic!("newly classified geometry must be parsed");
            };
            assert_eq!(
                geom.g,
                sparkles_geometry::georust::Geometry::Point(
                    sparkles_geometry::georust::Point::new(2.25, 48.84)
                )
            );
            let bbox = entry.bbox84();
            assert!(bbox[0] <= 2.25 && 2.25 <= bbox[2] && bbox[1] <= 48.84 && 48.84 <= bbox[3]);
        });

        let spoofed =
            r#"{"type":"Point","coordinates":[{"$serde_json::private::Number":"2.25"},48.84]}"#;
        check_geojson_parse_peak(spoofed, |slot| {
            assert!(matches!(slot, Slot::Skipped(Skip::Malformed)));
        });
    }

    #[test]
    fn classify_literals() {
        let cfg = GeoConfig::default();
        let Slot::Geom(e) = classify(&key("POINT(1 2)", WKT_LITERAL), &cfg) else {
            panic!("a point is indexed");
        };
        assert_eq!(e.bbox84(), [1.0, 2.0, 1.0, 2.0]);
        assert!(matches!(
            classify(&key("POINT(1)", WKT_LITERAL), &cfg),
            Slot::Skipped(Skip::Malformed)
        ));
        assert!(matches!(
            classify(&key("", WKT_LITERAL), &cfg),
            Slot::Skipped(Skip::Empty)
        ));
        assert!(matches!(
            classify(
                &key("<http://example.org/mars> POINT(1 1)", WKT_LITERAL),
                &cfg
            ),
            Slot::Skipped(Skip::UnknownCrs(_))
        ));
        assert!(matches!(
            classify(&key("POINT(1 2)", "http://example.org/dt"), &cfg),
            Slot::Other
        ));
        assert!(matches!(
            classify(b"<http://example.org/x>", &cfg),
            Slot::Other
        ));
        let small = GeoConfig {
            max_geometry_bytes: 4,
            ..GeoConfig::default()
        };
        let s = classify(&key("POINT(1 2)", WKT_LITERAL), &small);
        assert!(matches!(s, Slot::Skipped(Skip::TooLarge)));
        // still a candidate of searches, parsed without the length limit
        assert!(s.rechecked());
        let e = recheck(&key("POINT(1 2)", WKT_LITERAL), &small).unwrap();
        assert_eq!(e.bbox84(), [1.0, 2.0, 1.0, 2.0]);
        let few = GeoConfig {
            max_vertices: 3,
            ..GeoConfig::default()
        };
        let s = classify(&key("POLYGON((0 0, 1 0, 1 1, 0 0))", WKT_LITERAL), &few);
        assert!(matches!(s, Slot::Skipped(Skip::TooComplex)));
        assert!(!s.rechecked());
        assert!(recheck(&key("POLYGON((0 0, 1 0, 1 1, 0 0))", WKT_LITERAL), &few).is_none());
        // the other reasons are no candidates
        for lex in ["POINT(1)", "", "<http://example.org/mars> POINT(1 1)"] {
            assert!(!classify(&key(lex, WKT_LITERAL), &cfg).rechecked(), "{lex}");
        }
    }

    #[test]
    fn boxes_round_outward() {
        let x = 0.1f64;
        let b = round_out([x, x, x, x]);
        assert!(f64::from(b[0]) <= x && f64::from(b[1]) <= x);
        assert!(f64::from(b[2]) >= x && f64::from(b[3]) >= x);
        assert!(b[0] < b[2]);
        // exactly representable values stay
        assert_eq!(round_out([1.0, -2.5, 3.0, 4.0]), [1.0, -2.5, 3.0, 4.0]);
    }

    fn reopen_points(n: usize) -> (tempfile::TempDir, crate::store::Store) {
        use crate::io::{RdfFormat, Source as RdfSource};
        use crate::store::{Store, StoreOptions};
        use std::fmt::Write;
        let dir = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
            let mut data = String::from("@prefix geo: <http://www.opengis.net/ont/geosparql#> .\n");
            for i in 0..n {
                writeln!(
                    data,
                    r#"<urn:point{i}> geo:asWKT "POINT({i} 3)"^^geo:wktLiteral ."#
                )
                .unwrap();
            }
            store
                .load_base(&[RdfSource::from_bytes(
                    data.into_bytes(),
                    RdfFormat::Turtle,
                    None,
                )])
                .unwrap();
            store.enable_geo(GeoConfig::default()).unwrap();
        }
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        assert_eq!(store.wait_geo().unwrap().state, "ready");
        assert!(
            store
                .snapshot()
                .geo
                .as_ref()
                .unwrap()
                .base
                .as_ref()
                .unwrap()
                .column
                .file
                .is_some()
        );
        (dir, store)
    }

    #[test]
    fn mapped_transaction_fallback_charges_pending_hits_and_escaped_entries() {
        use crate::geo::search::{Hit, SearchStats, window};
        use crate::sparql::{ctx::Ctx, plan::GraphFilter};
        let (_dir, store) = reopen_points(32);
        let txn = store.write();
        let snap = Arc::new(txn.view());
        let pred = snap
            .lookup_iri("http://www.opengis.net/ont/geosparql#asWKT")
            .unwrap();
        let entry = (size_of::<ColumnEntry>() + 2 * size_of::<usize>()) as u64;
        let buffers = (64 + 32) * size_of::<Hit>() as u64;
        for short in [1, 0] {
            let mut ctx = Ctx::new(snap.clone());
            let baseline = ctx.live_bytes_for_tests();
            ctx.mem_limit = baseline + buffers + 32 * entry - short;
            let mut st = SearchStats::default();
            let mut held = Vec::new();
            let result = window(
                &ctx,
                &[pred],
                &[[-180., -90., 180., 90.]],
                &GraphFilter::All,
                &mut st,
                &mut |hits| {
                    held.extend(hits.iter().map(|hit| hit.entry.clone()));
                    Ok(())
                },
            );
            if short == 1 {
                assert!(matches!(result, Err(crate::Error::BudgetExceeded(_))));
                assert!(held.is_empty());
            } else {
                result.unwrap();
                assert!(st.fallback);
                assert_eq!(held.len(), 32);
                assert_eq!(ctx.live_bytes_for_tests(), baseline + 32 * entry);
                drop(held);
            }
            assert_eq!(ctx.live_bytes_for_tests(), baseline);
        }
    }

    #[test]
    fn mapped_inserts_share_retained_entries_across_pinned_views() {
        use crate::sparql::pool::QueryPool;
        let (_dir, store) = reopen_points(1);
        let pool = QueryPool::with_retained_capacity(64 << 20, 8 << 20).unwrap();
        store.bind_bulk_pool(&pool);
        let entry = (size_of::<ColumnEntry>() + 2 * size_of::<usize>()) as u64;
        let reserved = || pool.domain_stats().retained_reserved;
        {
            let snap = store.snapshot();
            let view = snap.geo.as_ref().unwrap();
            let base = view.base.as_ref().unwrap();
            let before = base.column.bytes();
            let free = pool.domain_stats().retained_capacity - reserved();
            let busy = pool.retained_parent().reserve(free - entry + 1).unwrap();
            assert!(matches!(
                base.column
                    .get_or_classify(Id(base.rows[0].o), &snap, &view.config),
                Err(crate::Error::BudgetExceeded(_))
            ));
            assert_eq!(base.column.bytes(), before);
            drop(busy);
        }
        let add = |first: usize| {
            let triples = (first..first + 16)
                .map(|i| format!(r#"<urn:copy{i}> geo:asWKT "POINT(0 3)"^^geo:wktLiteral . "#))
                .collect::<String>();
            store.update(&format!("PREFIX geo: <http://www.opengis.net/ont/geosparql#> INSERT DATA {{ {triples} }}")).unwrap();
        };
        let initial = reserved();
        add(0);
        let old = store.snapshot();
        let v = old.geo.as_ref().unwrap();
        assert_eq!(v.tail.len(), 16);
        let shared = &v.tail.iter().next().unwrap().entry;
        assert!(v.tail.iter().all(|r| Arc::ptr_eq(&r.entry, shared)));
        assert!(reserved() >= initial + v.overlay_bytes() + entry);
        let bytes = v.base.as_ref().unwrap().column.bytes();
        add(16);
        {
            let snap = store.snapshot();
            let new = snap.geo.as_ref().unwrap();
            assert_eq!(new.tail.len(), 32);
            assert!(new.tail.iter().all(|r| Arc::ptr_eq(&r.entry, shared)));
            assert_eq!(new.base.as_ref().unwrap().column.bytes(), bytes);
            assert!(reserved() >= initial + v.overlay_bytes() + new.overlay_bytes() + entry);
        }
        // Reinstall from the mapped file while the first tail is still pinned.
        assert_eq!(
            store.enable_geo(GeoConfig::default()).unwrap().state,
            "ready"
        );
        let current = store.snapshot();
        let overlay = &current.geo.as_ref().unwrap().overlay;
        assert_eq!(overlay.rows.len(), 32);
        assert!(
            overlay
                .rows
                .iter()
                .all(|r| Arc::ptr_eq(&r.entry, &overlay.rows[0].entry))
        );
        assert!(!Arc::ptr_eq(&overlay.rows[0].entry, shared));
        assert_eq!(v.tail.len(), 16);
        let escaped = shared.clone();
        let pinned = reserved();
        let release = v.overlay_bytes();
        drop(old);
        assert!(reserved() <= pinned - release);
        let held = reserved();
        drop(escaped);
        assert_eq!(reserved(), held - entry);
    }

    #[test]
    fn mapped_hit_credit_follows_the_last_clone() {
        use crate::sparql::ctx::Ctx;
        let (_dir, store) = reopen_points(1);
        let snap = store.snapshot();
        let column = &snap.geo.as_ref().unwrap().base.as_ref().unwrap().column;
        let file = column.file.as_ref().unwrap();
        let id = (0..file.n)
            .map(|i| file.entry(i))
            .find(|e| e.kind == KIND_GEOM)
            .unwrap()
            .o;
        let mut ctx = Ctx::new(snap.clone());
        let baseline = ctx.live_bytes_for_tests();
        let bytes = (size_of::<ColumnEntry>() + 2 * size_of::<usize>()) as u64;
        ctx.mem_limit = baseline + bytes - 1;
        assert!(matches!(
            column.base_entry(id).unwrap().into_arc(&ctx),
            Err(crate::error::Error::BudgetExceeded(_))
        ));
        assert_eq!(ctx.live_bytes_for_tests(), baseline);
        let mut ctx = Ctx::new(snap.clone());
        ctx.mem_limit = baseline + bytes;
        let hit = column.base_entry(id).unwrap().into_arc(&ctx).unwrap();
        let held = hit.clone();
        drop(hit);
        assert_eq!(ctx.live_bytes_for_tests(), baseline + bytes);
        drop(held);
        assert_eq!(ctx.live_bytes_for_tests(), baseline);
    }

    /// `column.spkg` v3 persists precomputed SI metrics and lightweight metadata so
    /// `geof:metricArea`/`length`/`perimeter`, accessors, and `geo:hasMetric*` rewrites
    /// answer from the mmap'd index section with zero geometry record decodes, match
    /// unindexed evaluation across eager and cursor modes, fall back cleanly on a
    /// `DistanceModel` switch, and refuse corrupted entry metadata.
    #[test]
    fn column_v3_persists_precomputed_metrics_without_decoding() {
        use crate::io::{RdfFormat, Source as RdfSource};
        use crate::sparql::{QueryOptions, query};
        use crate::store::{Store, StoreOptions};
        use oxrdf::Term;

        let ttl = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:fPoly geo:hasDefaultGeometry ex:gPoly .
ex:gPoly geo:asWKT "POLYGON((0 0, 1 0, 1 1, 0 1, 0 0))"^^geo:wktLiteral .
ex:fHole geo:hasDefaultGeometry ex:gHole .
ex:gHole geo:asWKT "POLYGON((0 0, 2 0, 2 2, 0 2, 0 0), (0.2 0.2, 1 0.2, 1 1, 0.2 1, 0.2 0.2))"^^geo:wktLiteral .
ex:fCw geo:hasDefaultGeometry ex:gCw .
ex:gCw geo:asWKT "POLYGON((0 0, 0 1, 1 1, 1 0, 0 0))"^^geo:wktLiteral .
ex:fProj geo:hasDefaultGeometry ex:gProj .
ex:gProj geo:asWKT "<http://www.opengis.net/def/crs/EPSG/0/3857> POLYGON((0 0, 100 0, 100 200, 0 200, 0 0))"^^geo:wktLiteral .
ex:fLine geo:hasDefaultGeometry ex:gLine .
ex:gLine geo:asWKT "LINESTRING(0 0, 1 0, 1 1)"^^geo:wktLiteral .
ex:fPt geo:hasDefaultGeometry ex:gPt .
ex:gPt geo:asWKT "POINT Z(2 3 4)"^^geo:wktLiteral .
ex:fEmpty geo:hasDefaultGeometry ex:gEmpty .
ex:gEmpty geo:asWKT "POLYGON EMPTY"^^geo:wktLiteral .
ex:fBad geo:hasDefaultGeometry ex:gBad .
ex:gBad geo:asWKT "NOT WKT"^^geo:wktLiteral .
"#;
        let dir = tempfile::tempdir().unwrap();
        let plain = Store::in_memory(StoreOptions::default());
        plain
            .load(&[RdfSource::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();

        {
            let ds = Store::open(dir.path(), StoreOptions::default()).unwrap();
            ds.load_base(&[RdfSource::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
            let cfg = GeoConfig {
                query_rewrite: true,
                ..GeoConfig::default()
            };
            ds.enable_geo(cfg).unwrap();
            ds.wait_geo();
            let status = ds.geo_status().unwrap();
            assert_eq!(status.state, "ready");
        }

        // Reopen from disk so `column.spkg` v3 is mmap'd without parsing literals.
        let ds = Store::open(dir.path(), StoreOptions::default()).unwrap();
        ds.wait_geo();
        let status = ds.geo_status().unwrap();
        assert_eq!(status.state, "ready");
        assert!(status.files.unwrap().opened, "reopened from column.spkg v3");

        let pfx = "PREFIX ex: <http://example.org/>
PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
PREFIX uom: <http://www.opengis.net/def/uom/OGC/1.0/>
";
        let queries = [
            "SELECT ?g (geof:metricArea(?w) AS ?a) (geof:area(?w, uom:squareKilometre) AS ?akm) \
             (geof:metricLength(?w) AS ?l) (geof:length(?w, uom:kilometre) AS ?lkm) \
             (geof:metricPerimeter(?w) AS ?p) (geof:perimeter(?w, uom:kilometre) AS ?pkm) \
             (geof:dimension(?w) AS ?d) (geof:coordinateDimension(?w) AS ?cd) \
             (geof:spatialDimension(?w) AS ?sd) (geof:is3D(?w) AS ?z) \
             (geof:isMeasured(?w) AS ?m) (geof:isEmpty(?w) AS ?e) \
             (geof:geometryType(?w) AS ?t) (geof:getSRID(?w) AS ?srid) \
             WHERE { ?g geo:asWKT ?w } ORDER BY ?g",
            "SELECT ?x ?v WHERE { ?x geo:hasMetricArea ?v } ORDER BY ?x",
            "SELECT ?x ?v WHERE { ?x geo:hasMetricLength ?v } ORDER BY ?x",
            "SELECT ?x ?v WHERE { ?x geo:hasMetricPerimeterLength ?v } ORDER BY ?x",
            "SELECT ?x ?v WHERE { ?x geo:hasMetricSize ?v } ORDER BY ?x",
        ];

        let run = |store: &Store, q: &str, cursor: bool| -> Vec<Vec<Option<Term>>> {
            let full = format!("{pfx}{q}");
            let opts = QueryOptions {
                no_cache: true,
                ..Default::default()
            };
            if !cursor {
                return query(store.snapshot(), &full, &opts)
                    .unwrap()
                    .test_application_rows();
            }
            let mut cur = crate::sparql::select_cursor(
                store.snapshot(),
                &full,
                &opts,
                &crate::sparql::CursorOptions {
                    batch_rows: 4,
                    fallback: crate::sparql::FallbackPolicy::RejectMaterialization,
                    ..Default::default()
                },
            )
            .unwrap();
            let mut out = Vec::new();
            while let Some(batch) = cur.next_batch().unwrap() {
                for i in 0..batch.len() {
                    out.push(batch.row(i).unwrap().values().to_vec());
                }
            }
            out
        };

        // Compare geof:* functions & accessors against unindexed store (both eager & cursor)
        // with bit-exact equality (no epsilon tolerance).
        for cursor in [false, true] {
            let expected = run(&plain, queries[0], cursor);
            let actual = run(&ds, queries[0], cursor);
            assert_eq!(actual, expected, "exact mismatch cursor={cursor}");
        }

        // Exact FILTER equality and bound-object derived property lookup using the exact
        // unindexed live values (would fail on even a 1-ULP discrepancy!).
        let live_poly = run(
            &plain,
            "SELECT (geof:metricArea(?w) AS ?a) (geof:metricLength(?w) AS ?l) (geof:metricPerimeter(?w) AS ?p) \
             WHERE { ex:gPoly geo:asWKT ?w }",
            false,
        );
        let term_lit = |t: &Option<Term>| match t {
            Some(Term::Literal(l)) => l.value().to_string(),
            other => panic!("expected literal, got {other:?}"),
        };
        let exact_area = term_lit(&live_poly[0][0]);
        let exact_len = term_lit(&live_poly[0][1]);
        let exact_perim = term_lit(&live_poly[0][2]);
        let eq_filter = format!(
            "SELECT ?g WHERE {{ ?g geo:asWKT ?w . \
             FILTER(geof:metricArea(?w) = \"{exact_area}\"^^<http://www.w3.org/2001/XMLSchema#double> && \
                    geof:metricLength(?w) = \"{exact_len}\"^^<http://www.w3.org/2001/XMLSchema#double> && \
                    geof:metricPerimeter(?w) = \"{exact_perim}\"^^<http://www.w3.org/2001/XMLSchema#double>) }} \
             ORDER BY ?g"
        );
        let exp_eq_filter = run(&plain, &eq_filter, false);
        assert!(!exp_eq_filter.is_empty());
        for cursor in [false, true] {
            let rows = run(&ds, &eq_filter, cursor);
            assert_eq!(
                rows, exp_eq_filter,
                "exact FILTER equality mismatch cursor={cursor}"
            );
        }
        let bound_prop = format!(
            "SELECT ?g WHERE {{ ?g geo:hasMetricLength \"{exact_len}\"^^<http://www.w3.org/2001/XMLSchema#double> }} \
             ORDER BY ?g"
        );
        let eager_bound = run(&ds, &bound_prop, false);
        let cursor_bound = run(&ds, &bound_prop, true);
        assert_eq!(
            eager_bound, cursor_bound,
            "bound-object hasMetricLength eager vs cursor mismatch"
        );
        assert!(
            eager_bound.iter().any(|r| matches!(
                &r[0],
                Some(Term::NamedNode(n)) if n.as_str() == "http://example.org/gPoly"
            )),
            "bound-object hasMetricLength must match ex:gPoly: {eager_bound:?}"
        );
        assert!(
            eager_bound.iter().any(|r| matches!(
                &r[0],
                Some(Term::NamedNode(n)) if n.as_str() == "http://example.org/fPoly"
            )),
            "bound-object hasMetricLength must match ex:fPoly: {eager_bound:?}"
        );

        // Run all 4 GeoSPARQL 1.1 metric property rewrites (both eager & cursor).
        for q in &queries[1..] {
            let eager = run(&ds, q, false);
            let streamed = run(&ds, q, true);
            assert_eq!(eager, streamed, "eager vs cursor mismatch on {q}");
            assert!(!eager.is_empty(), "expected rows for {q}");
        }

        // Critical verification: zero geometry records were decoded from `column.spkg`!
        let snap = ds.snapshot();
        let base = snap.geo.as_deref().unwrap().base.as_ref().unwrap();
        let decoded = base
            .column
            .file
            .as_ref()
            .unwrap()
            .decoded
            .load(Ordering::Relaxed);
        assert_eq!(
            decoded, 0,
            "metric functions, accessors, and metric rewrites must not decode coordinates"
        );

        // Switching distance model to Haversine without rebuilding cleanly falls back to
        // live Haversine for geographic polygons while keeping exact values.
        let haversine_cfg = GeoConfig {
            query_rewrite: true,
            distance: DistanceModel::Haversine,
            ..GeoConfig::default()
        };
        ds.enable_geo(haversine_cfg).unwrap();
        ds.wait_geo();
        let hav_rows = run(
            &ds,
            "SELECT (geof:metricArea(?w) AS ?a) WHERE { ex:gPoly geo:asWKT ?w }",
            false,
        );
        let hav_area: f64 = match &hav_rows[0][0] {
            Some(Term::Literal(l)) => l.value().parse().unwrap(),
            other => panic!("unexpected: {other:?}"),
        };
        let geo_ref = super::super::ops::measure::area_m2(
            &super::super::parse("POLYGON((0 0, 1 0, 1 1, 0 1, 0 0))", WKT_LITERAL).unwrap(),
            DistanceModel::Geodesic,
        )
        .unwrap();
        let hav_ref = super::super::ops::measure::area_m2(
            &super::super::parse("POLYGON((0 0, 1 0, 1 1, 0 1, 0 0))", WKT_LITERAL).unwrap(),
            DistanceModel::Haversine,
        )
        .unwrap();
        assert_eq!(hav_area.to_bits(), hav_ref.to_bits());
        assert!((hav_area - geo_ref).abs() / geo_ref > 1e-4);

        // Corrupted v3 `EntryMeta` payloads (CRC-corrected) must be cleanly refused at open.
        let gen_name = snap.generation.name.clone();
        drop(snap);
        drop(ds);
        let col_path = dir
            .path()
            .join(&gen_name)
            .join(persist::DIR)
            .join(persist::COLUMN_FILE);
        let orig = std::fs::read(&col_path).unwrap();
        let header = persist::Header::decode(&orig).unwrap();
        let idx_end = persist::HEADER_BYTES + header.index_bytes as usize;
        let orig_map = Arc::new(Mapped::open(&col_path, FileKind::Column, None, true).unwrap());
        let orig_file = ColumnFile::new(orig_map).unwrap();
        let mut poly_idx = None;
        let mut geo_line_idx = None;
        let mut proj_poly_idx = None;
        let mut geo_point_planar_ok = false;
        let mut non_geom_idx = None;
        for i in 0..orig_file.n {
            let e = orig_file.entry(i);
            if e.kind == KIND_GEOM {
                let crs = &orig_file.crs[e.crs as usize];
                match crs.known().map(|id| id.is_geographic()) {
                    Some(true) => {
                        if e.meta.dim == 2 && !e.meta.is_empty() && poly_idx.is_none() {
                            poly_idx = Some(i);
                        } else if e.meta.dim == 1 && !e.meta.is_empty() && geo_line_idx.is_none() {
                            geo_line_idx = Some(i);
                        } else if e.meta.dim == 0 && e.meta.metric_model == METRIC_MODEL_PLANAR {
                            geo_point_planar_ok = true;
                        }
                    }
                    Some(false)
                        if e.meta.dim == 2 && !e.meta.is_empty() && proj_poly_idx.is_none() =>
                    {
                        proj_poly_idx = Some(i);
                    }
                    Some(false) | None => {}
                }
            } else if non_geom_idx.is_none() {
                non_geom_idx = Some(i);
            }
        }
        let poly_idx = poly_idx.expect("geographic polygon entry");
        let geo_line_idx = geo_line_idx.expect("geographic linestring entry");
        let proj_poly_idx = proj_poly_idx.expect("projected polygon entry");
        let non_geom_idx = non_geom_idx.expect("non-geometry entry");
        assert!(
            geo_point_planar_ok,
            "geographic point must keep METRIC_MODEL_PLANAR"
        );
        // Also verify `EntryMeta::is_valid` directly for geographic empty polygons and unknown CRS.
        let empty_geo_poly = EntryMeta {
            area_m2: 0.0,
            length_m: 0.0,
            perimeter_m: 0.0,
            dim: 2,
            metric_model: METRIC_MODEL_PLANAR,
            flags: META_FLAG_EMPTY,
            declared: persist::type_code(GeomType::Polygon),
        };
        assert!(empty_geo_poly.is_valid(true, Some(&CrsRef::from_iri(None))));
        let unknown_crs = CrsRef::from_iri(Some("http://example.org/unknown-crs"));
        assert!(!empty_geo_poly.is_valid(true, Some(&unknown_crs)));
        let unknown_crs_none = EntryMeta {
            area_m2: METRIC_UNAVAILABLE,
            length_m: METRIC_UNAVAILABLE,
            perimeter_m: METRIC_UNAVAILABLE,
            metric_model: METRIC_MODEL_NONE,
            ..empty_geo_poly
        };
        assert!(unknown_crs_none.is_valid(true, Some(&unknown_crs)));
        let entries_start = orig_file.entries;

        let check_refused = |label: &str, entry_i: usize, mutate: &dyn Fn(&mut [u8])| {
            let mut raw = orig.clone();
            let at = persist::HEADER_BYTES + entries_start + entry_i * ENTRY;
            mutate(&mut raw[at..at + ENTRY]);
            let new_crc = persist::crc32(&[&raw[persist::HEADER_BYTES..idx_end]]);
            let footer_at = raw.len() - persist::FOOTER_BYTES;
            raw[footer_at + 8..footer_at + 12].copy_from_slice(&new_crc.to_le_bytes());
            let bad_path = dir.path().join(format!("bad_{label}.spkg"));
            std::fs::write(&bad_path, &raw).unwrap();
            let mapped = Arc::new(Mapped::open(&bad_path, FileKind::Column, None, true).unwrap());
            let err = Column::read(mapped)
                .err()
                .unwrap_or_else(|| panic!("mutation {label} should be refused"));
            assert!(
                err.contains("metadata"),
                "mutation {label}: unexpected err: {err}"
            );
        };

        // EntryMeta offsets within an 80-byte entry:
        // 48..56 area_m2, 56..64 length_m, 64..72 perimeter_m,
        // 72 dim, 73 metric_model, 74 flags, 75 declared, 76..80 reserved.
        check_refused("reserved_nonzero", poly_idx, &|e| e[79] = 1);
        check_refused("neg_finite_area", poly_idx, &|e| {
            e[48..56].copy_from_slice(&(-1.0f64).to_le_bytes());
        });
        check_refused("pos_inf_length", poly_idx, &|e| {
            e[56..64].copy_from_slice(&f64::INFINITY.to_le_bytes());
        });
        check_refused("neg_inf_perim", poly_idx, &|e| {
            e[64..72].copy_from_slice(&f64::NEG_INFINITY.to_le_bytes());
        });
        check_refused("nan_with_geodesic_model", poly_idx, &|e| {
            e[48..56].copy_from_slice(&f64::NAN.to_le_bytes());
        });
        check_refused("finite_with_none_model", poly_idx, &|e| {
            e[73] = METRIC_MODEL_NONE;
        });
        check_refused("geo_poly_with_planar_model", poly_idx, &|e| {
            e[73] = METRIC_MODEL_PLANAR;
        });
        check_refused("geo_line_with_planar_model", geo_line_idx, &|e| {
            e[73] = METRIC_MODEL_PLANAR;
        });
        check_refused("proj_poly_with_geodesic_model", proj_poly_idx, &|e| {
            e[73] = METRIC_MODEL_GEODESIC;
        });
        check_refused("proj_poly_with_haversine_model", proj_poly_idx, &|e| {
            e[73] = METRIC_MODEL_HAVERSINE;
        });
        check_refused("geom_with_declared_none", poly_idx, &|e| {
            e[75] = DECLARED_NONE;
        });
        check_refused("geom_with_mismatched_dim", poly_idx, &|e| {
            e[72] = 0; // Polygon declared with dim=0
        });
        check_refused("non_geom_with_declared_point", non_geom_idx, &|e| {
            e[75] = persist::type_code(GeomType::Point);
        });
        check_refused("non_geom_with_planar_model", non_geom_idx, &|e| {
            e[73] = METRIC_MODEL_PLANAR;
            e[48..56].copy_from_slice(&0.0f64.to_le_bytes());
            e[56..64].copy_from_slice(&0.0f64.to_le_bytes());
            e[64..72].copy_from_slice(&0.0f64.to_le_bytes());
        });
        check_refused("non_geom_with_finite_metric", non_geom_idx, &|e| {
            e[48..56].copy_from_slice(&1.0f64.to_le_bytes());
        });
    }
}

//! Pure GeoSPARQL geometry engine: CRS registry, units, vocabulary constants, geometry
//! types, WKT/GeoJSON/GML/KML parsing & writing, topological/metric/overlay operations,
//! and packed flatbush R-trees.
//!
//! With default features disabled, only the pure vocabulary, CRS tables, unit tables,
//! and `types` compile (matching `sparkles-core` without its `geo` feature).

use serde::{Deserialize, Serialize};

pub mod crs;
pub mod grids;
pub mod types;
pub mod units;
pub mod vocab;

#[cfg(feature = "geo")]
pub mod geom;
#[cfg(feature = "geo")]
pub mod ops;
#[cfg(feature = "geo")]
pub mod parse;
#[cfg(feature = "geo")]
pub mod tree;
#[cfg(feature = "geo")]
pub mod write;
#[cfg(feature = "geo")]
pub mod xml;

#[cfg(all(test, feature = "geo"))]
mod smoke_tests;

#[cfg(feature = "geo")]
pub use georust;

#[cfg(feature = "geo")]
pub use geom::{Geom, GeomError, GeomType, Layout};
#[cfg(feature = "geo")]
pub use parse::{parse, parse_limited};
#[cfg(feature = "geo")]
pub use write::{literal, to_geojson, to_wkt};

pub use vocab::{GEOJSON_LITERAL, MetricProperty, Relation, SpatialPfKind, WKT_LITERAL};

/// Default vertex cap when parsing geometry literals without an index configuration.
pub const DEFAULT_MAX_VERTICES: u32 = 1_000_000;

/// A parsed geometry shared between the index, the per-query memo and plans.
#[cfg(feature = "geo")]
pub type GeomRef = std::sync::Arc<geom::Geom>;
/// A parsed geometry (none exist without the feature).
#[cfg(not(feature = "geo"))]
pub type GeomRef = std::convert::Infallible;

/// How distances (and lengths, areas) are measured on geographic coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DistanceModel {
    /// on the WGS 84 ellipsoid (Karney's algorithms)
    #[default]
    Geodesic,
    /// on a sphere of the mean Earth radius (faster, up to about 0.5 % off)
    Haversine,
}

impl DistanceModel {
    pub fn as_str(self) -> &'static str {
        match self {
            DistanceModel::Geodesic => "geodesic",
            DistanceModel::Haversine => "haversine",
        }
    }
}

/// 64-bit FNV-1a, for configuration hashes and result-cache keys (stable across runs
/// and builds, unlike `std`'s hasher).
#[derive(Clone, Copy, Debug)]
pub struct Fnv(u64);

impl Fnv {
    pub fn new() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
    pub fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 ^= u64::from(x);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    /// A length-prefixed field, so `("ab", "c")` and `("a", "bc")` differ.
    pub fn field(&mut self, b: &[u8]) {
        self.bytes(&(b.len() as u64).to_le_bytes());
        self.bytes(b);
    }
    pub fn finish(self) -> u64 {
        self.0
    }
}

impl Default for Fnv {
    fn default() -> Self {
        Fnv::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_reference_values() {
        // published FNV-1a 64 test vectors
        assert_eq!(Fnv::new().finish(), 0xcbf2_9ce4_8422_2325);
        let mut h = Fnv::new();
        h.bytes(b"a");
        assert_eq!(h.finish(), 0xaf63_dc4c_8601_ec8c);
        let mut h = Fnv::new();
        h.bytes(b"foobar");
        assert_eq!(h.finish(), 0x8594_4171_f739_67e8);
    }
}

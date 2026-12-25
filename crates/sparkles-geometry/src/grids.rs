//! Opt-in datum shift grids: NTv2 (`.gsb`) and NADCON (`.las`/`.los` binary pairs and
//! `.lla` ASCII grids) supplied by the operator at runtime.
//!
//! Sparkles ships no grid files, because national datum grids carry their own licenses.
//! An operator registers a directory of grid files with [`register_dir`] (or individual
//! grids with [`register_bytes`] / [`register_nadcon_pair`]). A CRS whose `+nadgrids` or
//! `+datum=NAD27` requires grid files is accepted once its grids are present and
//! transformed with bilinear interpolation (and iterative inversion for the reverse
//! direction), matching PROJ. A CRS whose required grid is missing is refused, naming
//! the missing file.
//!
//! Loaded grids contribute to [`fingerprint`], which is part of persisted spatial index
//! identity so changing grid files triggers an index rebuild.

use crate::Fnv;
use parking_lot::RwLock;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, LazyLock};

/// Error loading a datum shift grid file or directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridError(pub String);

impl std::fmt::Display for GridError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GridError {}

/// One rectangular bilinear-interpolation shift subgrid in East-positive degrees.
///
/// Internally every subgrid is normalized to:
/// - `min_lon`, `min_lat`: south-west corner in degrees (East-positive, North-positive)
/// - `d_lon > 0`, `d_lat > 0`: grid spacing in degrees
/// - `n_lon >= 2`, `n_lat >= 2`: number of nodes along each axis
/// - `shifts`: row-major `[row * n_lon + col]` where `row = 0` is `min_lat` (south) and
///   `col = 0` is `min_lon` (west). Each entry `(dlon_deg, dlat_deg)` is the forward
///   shift in degrees (East-positive, North-positive): `target = source + shift`.
#[derive(Clone, Debug)]
struct Subgrid {
    name: String,
    parent: Option<String>,
    min_lon: f64,
    max_lon: f64,
    min_lat: f64,
    max_lat: f64,
    d_lon: f64,
    d_lat: f64,
    n_lon: usize,
    n_lat: usize,
    /// `(dlon_deg, dlat_deg)` at `(row, col)` (East-positive, North-positive)
    shifts: Vec<(f64, f64)>,
    /// Shifted-space envelope of this subgrid alone (`[min_lon + min_dlon, ...]`).
    shifted_min_lon: f64,
    shifted_max_lon: f64,
    shifted_min_lat: f64,
    shifted_max_lat: f64,
    /// Union of shifted-space envelopes across this subgrid and all its descendants.
    subtree_min_lon: f64,
    subtree_max_lon: f64,
    subtree_min_lat: f64,
    subtree_max_lat: f64,
    children: Vec<usize>,
}

impl Subgrid {
    #[allow(clippy::too_many_arguments)]
    fn new(
        name: String,
        parent: Option<String>,
        min_lon: f64,
        max_lon: f64,
        min_lat: f64,
        max_lat: f64,
        d_lon: f64,
        d_lat: f64,
        n_lon: usize,
        n_lat: usize,
        shifts: Vec<(f64, f64)>,
    ) -> Self {
        let mut min_dlon = f64::INFINITY;
        let mut max_dlon = f64::NEG_INFINITY;
        let mut min_dlat = f64::INFINITY;
        let mut max_dlat = f64::NEG_INFINITY;
        for &(dlon, dlat) in &shifts {
            min_dlon = min_dlon.min(dlon);
            max_dlon = max_dlon.max(dlon);
            min_dlat = min_dlat.min(dlat);
            max_dlat = max_dlat.max(dlat);
        }
        let shifted_min_lon = min_lon + min_dlon;
        let shifted_max_lon = max_lon + max_dlon;
        let shifted_min_lat = min_lat + min_dlat;
        let shifted_max_lat = max_lat + max_dlat;
        Self {
            name,
            parent,
            min_lon,
            max_lon,
            min_lat,
            max_lat,
            d_lon,
            d_lat,
            n_lon,
            n_lat,
            shifts,
            shifted_min_lon,
            shifted_max_lon,
            shifted_min_lat,
            shifted_max_lat,
            subtree_min_lon: shifted_min_lon,
            subtree_max_lon: shifted_max_lon,
            subtree_min_lat: shifted_min_lat,
            subtree_max_lat: shifted_max_lat,
            children: Vec::new(),
        }
    }

    fn contains(&self, lon: f64, lat: f64) -> bool {
        // Small epsilon (1e-9 deg ≈ 0.1 mm) so points on the exact boundary match.
        const EPS: f64 = 1e-9;
        lon >= self.min_lon - EPS
            && lon <= self.max_lon + EPS
            && lat >= self.min_lat - EPS
            && lat <= self.max_lat + EPS
    }

    fn contains_shifted_self(&self, lon_dst: f64, lat_dst: f64) -> bool {
        const EPS: f64 = 1e-9;
        lon_dst >= self.shifted_min_lon - EPS
            && lon_dst <= self.shifted_max_lon + EPS
            && lat_dst >= self.shifted_min_lat - EPS
            && lat_dst <= self.shifted_max_lat + EPS
    }

    fn contains_shifted_subtree(&self, lon_dst: f64, lat_dst: f64) -> bool {
        const EPS: f64 = 1e-9;
        lon_dst >= self.subtree_min_lon - EPS
            && lon_dst <= self.subtree_max_lon + EPS
            && lat_dst >= self.subtree_min_lat - EPS
            && lat_dst <= self.subtree_max_lat + EPS
    }

    /// Bilinear interpolation of `(dlon_deg, dlat_deg)` at `(lon, lat)` inside this
    /// subgrid.
    fn interpolate(&self, lon: f64, lat: f64) -> (f64, f64) {
        let fx = ((lon - self.min_lon) / self.d_lon).clamp(0.0, (self.n_lon - 1) as f64);
        let fy = ((lat - self.min_lat) / self.d_lat).clamp(0.0, (self.n_lat - 1) as f64);
        let c = (fx.floor() as usize).min(self.n_lon - 2);
        let r = (fy.floor() as usize).min(self.n_lat - 2);
        let tx = (fx - c as f64).clamp(0.0, 1.0);
        let ty = (fy - r as f64).clamp(0.0, 1.0);

        let i00 = r * self.n_lon + c;
        let i01 = i00 + 1;
        let i10 = i00 + self.n_lon;
        let i11 = i10 + 1;

        let p00 = self.shifts[i00];
        let p01 = self.shifts[i01];
        let p10 = self.shifts[i10];
        let p11 = self.shifts[i11];

        let w00 = (1.0 - tx) * (1.0 - ty);
        let w01 = tx * (1.0 - ty);
        let w10 = (1.0 - tx) * ty;
        let w11 = tx * ty;

        let dlon = w00 * p00.0 + w01 * p01.0 + w10 * p10.0 + w11 * p11.0;
        let dlat = w00 * p00.1 + w01 * p01.1 + w10 * p10.1 + w11 * p11.1;
        (dlon, dlat)
    }
}

/// A parsed datum shift grid (NTv2 or NADCON).
#[derive(Clone, Debug)]
pub struct ShiftGrid {
    subgrids: Vec<Subgrid>,
    roots: Vec<usize>,
    hash: u64,
}

impl ShiftGrid {
    /// Parse an NTv2 binary grid (`.gsb`), supporting both little-endian and big-endian
    /// files and hierarchical subgrids.
    pub fn parse_ntv2(bytes: &[u8]) -> Result<ShiftGrid, GridError> {
        const REC: usize = 16;
        const HEADER_BYTES: usize = 11 * REC;
        if bytes.len() < HEADER_BYTES {
            return Err(GridError(
                "NTv2 file truncated before overview header".into(),
            ));
        }
        if &bytes[0..8] != b"NUM_OREC" {
            return Err(GridError(
                "not an NTv2 file (missing NUM_OREC header)".into(),
            ));
        }
        let le = match (
            u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            u32::from_be_bytes(bytes[8..12].try_into().unwrap()),
        ) {
            (11, _) => true,
            (_, 11) => false,
            _ => return Err(GridError("invalid NTv2 NUM_OREC value".into())),
        };
        let read_u32 = |b: &[u8]| -> u32 {
            let arr: [u8; 4] = b.try_into().unwrap();
            if le {
                u32::from_le_bytes(arr)
            } else {
                u32::from_be_bytes(arr)
            }
        };
        let read_f32 = |b: &[u8]| -> f32 {
            let arr: [u8; 4] = b.try_into().unwrap();
            if le {
                f32::from_le_bytes(arr)
            } else {
                f32::from_be_bytes(arr)
            }
        };
        let read_f64 = |b: &[u8]| -> f64 {
            let arr: [u8; 8] = b.try_into().unwrap();
            if le {
                f64::from_le_bytes(arr)
            } else {
                f64::from_be_bytes(arr)
            }
        };
        let read_str = |b: &[u8]| -> String {
            String::from_utf8_lossy(b)
                .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace())
                .to_string()
        };

        let mut num_file = 0usize;
        let mut deg_scale = 3600.0_f64;
        for i in 0..11 {
            let rec = &bytes[i * REC..(i + 1) * REC];
            let key = read_str(&rec[0..8]);
            match key.as_str() {
                "NUM_FILE" => num_file = read_u32(&rec[8..12]) as usize,
                "GS_TYPE" => {
                    let t = read_str(&rec[8..16]);
                    deg_scale = match t.as_str() {
                        "SECONDS" | "" => 3600.0,
                        "MINUTES" => 60.0,
                        "DEGREES" => 1.0,
                        other => {
                            return Err(GridError(format!("unsupported NTv2 GS_TYPE {other:?}")));
                        }
                    };
                }
                _ => {}
            }
        }
        if num_file == 0 {
            return Err(GridError("NTv2 file contains zero subgrids".into()));
        }

        // every subgrid has a header, so the file's length bounds how many it can hold
        let most = (bytes.len() - HEADER_BYTES) / HEADER_BYTES;
        if num_file > most {
            return Err(GridError(format!(
                "NTv2 file truncated: NUM_FILE is {num_file}, but the file has room for at most {most} subgrids"
            )));
        }

        let mut pos = HEADER_BYTES;
        let mut subgrids = Vec::with_capacity(num_file);
        for sg_idx in 0..num_file {
            if bytes.len() - pos < HEADER_BYTES {
                return Err(GridError(format!(
                    "NTv2 file truncated at subgrid {sg_idx} header"
                )));
            }
            let mut name = String::new();
            let mut parent = String::new();
            let mut s_lat = 0.0;
            let mut n_lat_bound = 0.0;
            let mut e_long = 0.0;
            let mut w_long = 0.0;
            let mut lat_inc = 0.0;
            let mut long_inc = 0.0;
            let mut gs_count = 0usize;

            for i in 0..11 {
                let rec = &bytes[pos + i * REC..pos + (i + 1) * REC];
                let key = read_str(&rec[0..8]);
                match key.as_str() {
                    "SUB_NAME" => name = read_str(&rec[8..16]),
                    "PARENT" => parent = read_str(&rec[8..16]),
                    "S_LAT" => s_lat = read_f64(&rec[8..16]),
                    "N_LAT" => n_lat_bound = read_f64(&rec[8..16]),
                    "E_LONG" => e_long = read_f64(&rec[8..16]),
                    "W_LONG" => w_long = read_f64(&rec[8..16]),
                    "LAT_INC" => lat_inc = read_f64(&rec[8..16]),
                    "LONG_INC" => long_inc = read_f64(&rec[8..16]),
                    "GS_COUNT" => gs_count = read_u32(&rec[8..12]) as usize,
                    _ => {}
                }
            }
            pos += HEADER_BYTES;

            if !(lat_inc > 0.0 && long_inc > 0.0 && n_lat_bound > s_lat && w_long > e_long) {
                return Err(GridError(format!(
                    "NTv2 subgrid {name:?} has invalid bounds or increments"
                )));
            }
            // the cast saturates, so an extent that is too large becomes `usize::MAX`
            let nodes = |extent: f64, inc: f64| ((extent / inc).round() as usize).checked_add(1);
            let (Some(n_lat), Some(n_lon)) = (
                nodes(n_lat_bound - s_lat, lat_inc),
                nodes(w_long - e_long, long_inc),
            ) else {
                return Err(GridError(format!(
                    "NTv2 subgrid {name:?} has too many nodes"
                )));
            };
            if n_lat < 2 || n_lon < 2 || n_lat.checked_mul(n_lon) != Some(gs_count) {
                return Err(GridError(format!(
                    "NTv2 subgrid {name:?} node count mismatch: {n_lat}x{n_lon} != {gs_count}"
                )));
            }
            let data_bytes = gs_count
                .checked_mul(REC)
                .ok_or_else(|| GridError("NTv2 subgrid size overflow".into()))?;
            if bytes.len() - pos < data_bytes {
                return Err(GridError(format!(
                    "NTv2 file truncated in subgrid {name:?} data"
                )));
            }

            // NTv2 columns run east-to-west (west-positive longitude from E_LONG to W_LONG).
            // Normalize to west-to-east (East-positive longitude from -W_LONG to -E_LONG)
            // and East-positive shifts (`dlon_east = -dlon_west`).
            let mut shifts = vec![(0.0, 0.0); gs_count];
            for r in 0..n_lat {
                for c_west in 0..n_lon {
                    let off = pos + (r * n_lon + c_west) * REC;
                    let dlat = f64::from(read_f32(&bytes[off..off + 4])) / deg_scale;
                    let dlon_west = f64::from(read_f32(&bytes[off + 4..off + 8])) / deg_scale;
                    if !dlat.is_finite() || !dlon_west.is_finite() {
                        return Err(GridError(format!(
                            "NTv2 subgrid {name:?} contains non-finite shift"
                        )));
                    }
                    let c_east = (n_lon - 1) - c_west;
                    shifts[r * n_lon + c_east] = (-dlon_west, dlat);
                }
            }
            pos += data_bytes;

            let parent_opt = if parent.is_empty() || parent.eq_ignore_ascii_case("NONE") {
                None
            } else {
                Some(parent)
            };
            subgrids.push(Subgrid::new(
                name,
                parent_opt,
                -w_long / deg_scale,
                -e_long / deg_scale,
                s_lat / deg_scale,
                n_lat_bound / deg_scale,
                long_inc / deg_scale,
                lat_inc / deg_scale,
                n_lon,
                n_lat,
                shifts,
            ));
        }

        let mut roots = Vec::new();
        for i in 0..subgrids.len() {
            if let Some(p_name) = subgrids[i].parent.clone() {
                if let Some(p_idx) = subgrids
                    .iter()
                    .position(|s| s.name.eq_ignore_ascii_case(&p_name))
                {
                    subgrids[p_idx].children.push(i);
                } else {
                    roots.push(i);
                }
            } else {
                roots.push(i);
            }
        }
        // Propagate shifted coverage envelopes bottom-up so a parent's subtree check
        // never prunes a descendant whose displacement extends beyond the parent's own.
        fn propagate_subtree(subgrids: &mut [Subgrid], idx: usize, visiting: &mut [bool]) {
            if visiting[idx] {
                return;
            }
            visiting[idx] = true;
            let children = subgrids[idx].children.clone();
            let mut min_lon = subgrids[idx].shifted_min_lon;
            let mut max_lon = subgrids[idx].shifted_max_lon;
            let mut min_lat = subgrids[idx].shifted_min_lat;
            let mut max_lat = subgrids[idx].shifted_max_lat;
            for c in children {
                propagate_subtree(subgrids, c, visiting);
                min_lon = min_lon.min(subgrids[c].subtree_min_lon);
                max_lon = max_lon.max(subgrids[c].subtree_max_lon);
                min_lat = min_lat.min(subgrids[c].subtree_min_lat);
                max_lat = max_lat.max(subgrids[c].subtree_max_lat);
            }
            subgrids[idx].subtree_min_lon = min_lon;
            subgrids[idx].subtree_max_lon = max_lon;
            subgrids[idx].subtree_min_lat = min_lat;
            subgrids[idx].subtree_max_lat = max_lat;
            visiting[idx] = false;
        }
        let mut visiting = vec![false; subgrids.len()];
        for &r in &roots {
            propagate_subtree(&mut subgrids, r, &mut visiting);
        }
        let mut h = Fnv::new();
        h.field(b"ntv2");
        h.bytes(bytes);
        Ok(ShiftGrid {
            subgrids,
            roots,
            hash: h.finish(),
        })
    }

    /// Parse a NADCON binary pair (`.las` latitude shifts + `.los` longitude shifts).
    ///
    /// Follows NOAA NADCON format: header record of `(nc + 1) * 4` bytes followed by
    /// `nr` rows of `[4-byte FORTRAN prefix, nc × f32]`. Shifts are in arc-seconds with
    /// North-positive latitude and West-positive longitude (`lon_dst = lon_src - los/3600`).
    pub fn parse_nadcon_binary(las: &[u8], los: &[u8]) -> Result<ShiftGrid, GridError> {
        struct NadFile {
            nc: usize,
            nr: usize,
            xmin: f64,
            dx: f64,
            ymin: f64,
            dy: f64,
            values: Vec<f32>,
        }
        fn parse_one(b: &[u8], label: &str) -> Result<NadFile, GridError> {
            if b.len() < 96 {
                return Err(GridError(format!(
                    "NADCON {label} file truncated in header"
                )));
            }
            let i32_at = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
            let f32_at = |o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
            let nc = i32_at(64);
            let nr = i32_at(68);
            let nz = i32_at(72);
            if nc < 2 || nr < 2 || nz != 1 {
                return Err(GridError(format!(
                    "NADCON {label} invalid grid dimensions {nc}x{nr}x{nz}"
                )));
            }
            let (nc, nr) = (nc as usize, nr as usize);
            let xmin = f64::from(f32_at(76));
            let dx = f64::from(f32_at(80));
            let ymin = f64::from(f32_at(84));
            let dy = f64::from(f32_at(88));
            if !(dx > 0.0 && dy > 0.0 && xmin.is_finite() && ymin.is_finite()) {
                return Err(GridError(format!("NADCON {label} invalid bounds/spacing")));
            }
            let row_bytes = (nc + 1)
                .checked_mul(4)
                .ok_or_else(|| GridError("NADCON row size overflow".into()))?;
            let header_bytes = row_bytes.max(96);
            let need = header_bytes
                .checked_add(
                    nr.checked_mul(row_bytes)
                        .ok_or_else(|| GridError("NADCON grid size overflow".into()))?,
                )
                .ok_or_else(|| GridError("NADCON file size overflow".into()))?;
            if b.len() < need {
                return Err(GridError(format!(
                    "NADCON {label} file truncated ({} < {need} bytes)",
                    b.len()
                )));
            }
            let mut values = Vec::with_capacity(nc * nr);
            for r in 0..nr {
                let row_off = header_bytes + r * row_bytes + 4;
                for c in 0..nc {
                    let v = f32_at(row_off + c * 4);
                    if !v.is_finite() {
                        return Err(GridError(format!("NADCON {label} non-finite shift")));
                    }
                    values.push(v);
                }
            }
            Ok(NadFile {
                nc,
                nr,
                xmin,
                dx,
                ymin,
                dy,
                values,
            })
        }

        let la = parse_one(las, ".las")?;
        let lo = parse_one(los, ".los")?;
        if la.nc != lo.nc
            || la.nr != lo.nr
            || (la.xmin - lo.xmin).abs() > 1e-6
            || (la.dx - lo.dx).abs() > 1e-6
            || (la.ymin - lo.ymin).abs() > 1e-6
            || (la.dy - lo.dy).abs() > 1e-6
        {
            return Err(GridError(
                "NADCON .las and .los headers do not match".into(),
            ));
        }

        // Convert NADCON shifts (arc-seconds, West-positive longitude) to East-positive
        // degrees (`dlon_east = -los / 3600`, `dlat = las / 3600`).
        let shifts: Vec<(f64, f64)> = lo
            .values
            .iter()
            .zip(&la.values)
            .map(|(&dlon_w, &dlat)| (-f64::from(dlon_w) / 3600.0, f64::from(dlat) / 3600.0))
            .collect();
        let sg = Subgrid::new(
            "NADCON".into(),
            None,
            la.xmin,
            la.xmin + (la.nc - 1) as f64 * la.dx,
            la.ymin,
            la.ymin + (la.nr - 1) as f64 * la.dy,
            la.dx,
            la.dy,
            la.nc,
            la.nr,
            shifts,
        );
        let mut h = Fnv::new();
        h.field(b"nadcon-bin");
        h.field(las);
        h.field(los);
        Ok(ShiftGrid {
            subgrids: vec![sg],
            roots: vec![0],
            hash: h.finish(),
        })
    }

    /// Parse a PROJ ASCII `.lla` NADCON grid file.
    ///
    /// Header line 2: `n_lon n_lat 1 min_lon d_lon min_lat d_lat` (degrees, East-positive).
    /// Each row `r:` contains delta-encoded micro-arc-second `(dlon_west, dlat_north)`
    /// integer pairs (West-positive longitude, North-positive latitude, matching PROJ's
    /// `nad2bin` and NTv2/NADCON conventions).
    pub fn parse_lla(text: &str) -> Result<ShiftGrid, GridError> {
        let mut lines = text.lines();
        let _desc = lines
            .next()
            .ok_or_else(|| GridError("empty .lla grid file".into()))?;
        let hdr = lines
            .next()
            .ok_or_else(|| GridError("missing .lla header line".into()))?;
        let parts: Vec<&str> = hdr.split_whitespace().collect();
        if parts.len() < 7 {
            return Err(GridError("malformed .lla header line".into()));
        }
        let n_lon: usize = parts[0]
            .parse()
            .map_err(|_| GridError("invalid .lla n_lon".into()))?;
        let n_lat: usize = parts[1]
            .parse()
            .map_err(|_| GridError("invalid .lla n_lat".into()))?;
        let min_lon: f64 = parts[3]
            .parse()
            .map_err(|_| GridError("invalid .lla min_lon".into()))?;
        let d_lon: f64 = parts[4]
            .parse()
            .map_err(|_| GridError("invalid .lla d_lon".into()))?;
        let min_lat: f64 = parts[5]
            .parse()
            .map_err(|_| GridError("invalid .lla min_lat".into()))?;
        let d_lat: f64 = parts[6]
            .parse()
            .map_err(|_| GridError("invalid .lla d_lat".into()))?;
        if n_lon < 2 || n_lat < 2 || !(d_lon > 0.0 && d_lat > 0.0) {
            return Err(GridError("invalid .lla grid dimensions or spacing".into()));
        }
        // a node is two integers, each followed by a space or a line end, and the last
        // line end may be missing; the row labels take more than that one byte
        const NODE_BYTES: usize = 4;
        let nodes = n_lon
            .checked_mul(n_lat)
            .filter(|n| {
                n.checked_mul(NODE_BYTES)
                    .is_some_and(|bytes| bytes <= text.len())
            })
            .ok_or_else(|| {
                GridError(format!(
                    ".lla grid of {n_lon}x{n_lat} nodes does not fit in a file of {} bytes",
                    text.len()
                ))
            })?;
        let mut shifts = vec![(0.0, 0.0); nodes];
        let mut cur_row: Option<usize> = None;
        let mut col = 0usize;
        let mut acc_lon = 0i64;
        let mut acc_lat = 0i64;
        let mut pending_lon: Option<i64> = None;
        let mut seen_rows = 0usize;

        for line in lines {
            for tok in line.split_whitespace() {
                if let Some(r_str) = tok.strip_suffix(':') {
                    if let Some(prev) = cur_row
                        && col != n_lon
                    {
                        return Err(GridError(format!(
                            ".lla row {prev} has {col} columns, expected {n_lon}"
                        )));
                    }
                    let r: usize = r_str
                        .parse()
                        .map_err(|_| GridError(format!("invalid .lla row index {tok:?}")))?;
                    if r >= n_lat {
                        return Err(GridError(format!(
                            ".lla row {r} out of range (n_lat={n_lat})"
                        )));
                    }
                    cur_row = Some(r);
                    col = 0;
                    acc_lon = 0;
                    acc_lat = 0;
                    pending_lon = None;
                    seen_rows += 1;
                } else {
                    let v: i64 = tok
                        .parse()
                        .map_err(|_| GridError(format!("invalid .lla integer {tok:?}")))?;
                    match pending_lon.take() {
                        None => pending_lon = Some(v),
                        Some(dlon_delta) => {
                            let r = cur_row
                                .ok_or_else(|| GridError(".lla data before row header".into()))?;
                            if col >= n_lon {
                                return Err(GridError(format!(
                                    ".lla row {r} has too many columns"
                                )));
                            }
                            let sum = |acc: i64, delta: i64| {
                                acc.checked_add(delta).ok_or_else(|| {
                                    GridError(format!(".lla row {r} has a shift out of range"))
                                })
                            };
                            acc_lon = sum(acc_lon, dlon_delta)?;
                            acc_lat = sum(acc_lat, v)?;
                            // PROJ .lla stores West-positive longitude and North-positive
                            // latitude shifts in micro-arc-seconds (1 deg = 3.6e9 µas);
                            // negate longitude into internal East-positive degrees.
                            shifts[r * n_lon + col] =
                                (-(acc_lon as f64) / 3.6e9, acc_lat as f64 / 3.6e9);
                            col += 1;
                        }
                    }
                }
            }
        }
        if seen_rows != n_lat || col != n_lon || pending_lon.is_some() {
            return Err(GridError(format!(
                ".lla incomplete grid: {seen_rows}/{n_lat} rows"
            )));
        }

        let sg = Subgrid::new(
            "LLA".into(),
            None,
            min_lon,
            min_lon + (n_lon - 1) as f64 * d_lon,
            min_lat,
            min_lat + (n_lat - 1) as f64 * d_lat,
            d_lon,
            d_lat,
            n_lon,
            n_lat,
            shifts,
        );
        let mut h = Fnv::new();
        h.field(b"lla");
        h.bytes(text.as_bytes());
        Ok(ShiftGrid {
            subgrids: vec![sg],
            roots: vec![0],
            hash: h.finish(),
        })
    }

    /// Find the most specific subgrid containing `(lon, lat)` (degrees, East-positive).
    fn find_subgrid(&self, lon: f64, lat: f64) -> Option<(&Subgrid, f64)> {
        // Try lon as-is and wrapped by ±360° in case a grid spans 0..360 vs -180..180.
        for adj in [lon, lon - 360.0, lon + 360.0] {
            for &r in &self.roots {
                if self.subgrids[r].contains(adj, lat) {
                    let mut cur = r;
                    loop {
                        let next = self.subgrids[cur]
                            .children
                            .iter()
                            .copied()
                            .find(|&c| self.subgrids[c].contains(adj, lat));
                        match next {
                            Some(c) => cur = c,
                            None => return Some((&self.subgrids[cur], adj)),
                        }
                    }
                }
            }
        }
        None
    }

    /// Forward datum shift (source datum → WGS 84 / target datum) in degrees.
    /// Returns `None` if `(lon, lat)` is outside the grid's coverage.
    pub fn forward(&self, lon: f64, lat: f64) -> Option<(f64, f64)> {
        let (sg, adj_lon) = self.find_subgrid(lon, lat)?;
        let (dlon, dlat) = sg.interpolate(adj_lon, lat);
        Some((lon + dlon, lat + dlat))
    }

    /// Inverse datum shift (WGS 84 / target datum → source datum) in degrees, solved by
    /// fixed-point iteration over shifted subgrid coverage with forward-domain and
    /// residual verification.
    pub fn inverse(&self, lon_dst: f64, lat_dst: f64) -> Option<(f64, f64)> {
        fn try_subgrid(
            grid: &ShiftGrid,
            idx: usize,
            lon_dst: f64,
            lat_dst: f64,
            wrap: f64,
        ) -> Option<(f64, f64)> {
            let sg = &grid.subgrids[idx];
            let adj_dst = lon_dst + wrap;
            if !sg.contains_shifted_subtree(adj_dst, lat_dst) {
                return None;
            }
            // Prefer more specific child subgrids before their parent.
            for &child in &sg.children {
                if let Some(hit) = try_subgrid(grid, child, lon_dst, lat_dst, wrap) {
                    return Some(hit);
                }
            }
            if !sg.contains_shifted_self(adj_dst, lat_dst) {
                return None;
            }
            let mut lon = adj_dst.clamp(sg.min_lon, sg.max_lon);
            let mut lat = lat_dst.clamp(sg.min_lat, sg.max_lat);
            for _ in 0..16 {
                let (dlon, dlat) = sg.interpolate(
                    lon.clamp(sg.min_lon, sg.max_lon),
                    lat.clamp(sg.min_lat, sg.max_lat),
                );
                let err_lon = (lon + dlon) - adj_dst;
                let err_lat = (lat + dlat) - lat_dst;
                lon -= err_lon;
                lat -= err_lat;
                if err_lon.abs() <= 1e-11 && err_lat.abs() <= 1e-11 {
                    if !sg.contains(lon, lat) {
                        return None;
                    }
                    let lon_clamped = lon.clamp(sg.min_lon, sg.max_lon);
                    let lat_clamped = lat.clamp(sg.min_lat, sg.max_lat);
                    let lon_out = lon_clamped - wrap;
                    let (fl, fa) = grid.forward(lon_out, lat_clamped)?;
                    if (fl - lon_dst).abs() <= 1e-10 && (fa - lat_dst).abs() <= 1e-10 {
                        return Some((lon_out, lat_clamped));
                    }
                    return None;
                }
            }
            None
        }

        for wrap in [0.0, -360.0, 360.0] {
            for &r in &self.roots {
                if let Some(hit) = try_subgrid(self, r, lon_dst, lat_dst, wrap) {
                    return Some(hit);
                }
            }
        }
        None
    }

    /// Content hash of this grid.
    pub fn content_hash(&self) -> u64 {
        self.hash
    }
}

/// Process-wide store of operator-supplied datum shift grids.
static GRIDS: LazyLock<RwLock<BTreeMap<String, Arc<ShiftGrid>>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

fn norm_key(name: &str) -> String {
    name.trim()
        .trim_start_matches('@')
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase()
}

/// Register a parsed grid under `name` (e.g. `"OSTN15_NTv2_OSGBtoETRS.gsb"` or `"conus"`).
/// Also indexes by stem when `name` has a `.lla` extension so both `foo.lla` and `foo`
/// resolve. Re-registering identical content is a no-op; conflicting content under an
/// existing name is rejected without modifying the registry or its fingerprint.
fn insert_grid(name: &str, grid: Arc<ShiftGrid>) -> Result<(), GridError> {
    let key = norm_key(name);
    let stem = key.strip_suffix(".lla").map(str::to_string);
    let mut map = GRIDS.write();
    if let Some(existing) = map.get(&key)
        && existing.content_hash() != grid.content_hash()
    {
        return Err(GridError(format!(
            "shift grid {name:?} is already registered with different content"
        )));
    }
    if let Some(st) = &stem
        && let Some(existing) = map.get(st)
        && existing.content_hash() != grid.content_hash()
    {
        return Err(GridError(format!(
            "shift grid alias {st:?} is already registered with different content"
        )));
    }
    let changed = map
        .insert(key.clone(), grid.clone())
        .is_none_or(|prev| prev.content_hash() != grid.content_hash());
    if let Some(st) = stem {
        map.entry(st).or_insert(grid);
    }
    drop(map);
    if changed {
        crate::crs::clear_epsg_misses();
    }
    Ok(())
}

/// Register a single NTv2 (`.gsb`) or PROJ ASCII NADCON (`.lla`) grid from bytes.
pub fn register_bytes(name: &str, bytes: &[u8]) -> Result<(), GridError> {
    let lower = norm_key(name);
    let grid = if lower.ends_with(".lla") {
        let text = std::str::from_utf8(bytes)
            .map_err(|e| GridError(format!("{name}: invalid UTF-8: {e}")))?;
        ShiftGrid::parse_lla(text)?
    } else {
        ShiftGrid::parse_ntv2(bytes)?
    };
    insert_grid(name, Arc::new(grid))
}

/// Register a NADCON binary grid pair (`.las` and `.los`) under `name` (e.g. `"conus"`).
pub fn register_nadcon_pair(name: &str, las: &[u8], los: &[u8]) -> Result<(), GridError> {
    let grid = ShiftGrid::parse_nadcon_binary(las, los)?;
    insert_grid(name, Arc::new(grid))
}

/// Scan `dir` for NTv2 (`.gsb`) and NADCON (`.las`/`.los` pairs, `.lla`) grid files and
/// register them. Returns the number of grids loaded.
pub fn register_dir(dir: &Path) -> Result<usize, GridError> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| GridError(format!("cannot read grid directory {}: {e}", dir.display())))?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| GridError(format!("grid directory entry: {e}")))?;
        let p = entry.path();
        if p.is_file() {
            paths.push(p);
        }
    }
    paths.sort();

    let mut las_files: BTreeMap<String, std::path::PathBuf> = BTreeMap::new();
    let mut los_files: BTreeMap<String, std::path::PathBuf> = BTreeMap::new();
    let mut loaded = 0usize;

    for p in paths {
        let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let lower = fname.to_ascii_lowercase();
        if lower.ends_with(".gsb") {
            let bytes = std::fs::read(&p)
                .map_err(|e| GridError(format!("cannot read {}: {e}", p.display())))?;
            let grid = ShiftGrid::parse_ntv2(&bytes)
                .map_err(|e| GridError(format!("{}: {e}", p.display())))?;
            insert_grid(fname, Arc::new(grid))?;
            loaded += 1;
        } else if lower.ends_with(".lla") {
            let text = std::fs::read_to_string(&p)
                .map_err(|e| GridError(format!("cannot read {}: {e}", p.display())))?;
            let grid = ShiftGrid::parse_lla(&text)
                .map_err(|e| GridError(format!("{}: {e}", p.display())))?;
            insert_grid(fname, Arc::new(grid))?;
            loaded += 1;
        } else if let Some(stem) = lower.strip_suffix(".las") {
            las_files.insert(stem.to_string(), p);
        } else if let Some(stem) = lower.strip_suffix(".los") {
            los_files.insert(stem.to_string(), p);
        }
    }

    for (stem, las_path) in las_files {
        if let Some(los_path) = los_files.get(&stem) {
            let las = std::fs::read(&las_path)
                .map_err(|e| GridError(format!("cannot read {}: {e}", las_path.display())))?;
            let los = std::fs::read(los_path)
                .map_err(|e| GridError(format!("cannot read {}: {e}", los_path.display())))?;
            let grid = ShiftGrid::parse_nadcon_binary(&las, &los)
                .map_err(|e| GridError(format!("NADCON pair {stem}: {e}")))?;
            insert_grid(&stem, Arc::new(grid))?;
            loaded += 1;
        }
    }
    Ok(loaded)
}

/// Look up a registered grid by filename or stem (`@` prefix stripped).
pub fn lookup(name: &str) -> Option<Arc<ShiftGrid>> {
    let key = norm_key(name);
    let map = GRIDS.read();
    if let Some(g) = map.get(&key) {
        return Some(g.clone());
    }
    if let Some(stem) = key
        .strip_suffix(".lla")
        .or_else(|| key.strip_suffix(".gsb"))
        && let Some(g) = map.get(stem)
    {
        return Some(g.clone());
    }
    None
}

/// Names of all registered grids (sorted, normalized).
pub fn registered() -> Vec<String> {
    GRIDS.read().keys().cloned().collect()
}

/// Deterministic FNV-1a fingerprint of all registered datum shift grids (0 when none are
/// registered). Included in persisted spatial index identity so adding or replacing grid
/// files triggers a rebuild.
pub fn fingerprint() -> u64 {
    let map = GRIDS.read();
    if map.is_empty() {
        return 0;
    }
    let mut h = Fnv::new();
    for (k, g) in map.iter() {
        h.field(k.as_bytes());
        h.field(&g.content_hash().to_le_bytes());
    }
    h.finish()
}

/// Apply a fallback list of grids in order (as PROJ `+nadgrids=a,b,c` does): the first
/// grid covering `(lon, lat)` shifts the point.
pub fn shift_forward(grids: &[Arc<ShiftGrid>], lon: f64, lat: f64) -> Option<(f64, f64)> {
    for g in grids {
        if let Some(p) = g.forward(lon, lat) {
            return Some(p);
        }
    }
    None
}

/// Inverse of [`shift_forward`]: the first grid covering `(lon, lat)` reverses the shift.
pub fn shift_inverse(grids: &[Arc<ShiftGrid>], lon: f64, lat: f64) -> Option<(f64, f64)> {
    for g in grids {
        if let Some(p) = g.inverse(lon, lat) {
            return Some(p);
        }
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Build a minimal valid little-endian NTv2 `.gsb` buffer with one subgrid.
    /// `shifts_arcsec` is ordered row-by-row (south to north), column-by-column
    /// (east to west, matching NTv2's west-positive convention): `(dlat_arcsec, dlon_west_arcsec)`.
    pub(crate) fn build_ntv2(
        s_lat_deg: f64,
        n_lat_deg: f64,
        w_lon_deg: f64,
        e_lon_deg: f64,
        n_lat: usize,
        n_lon: usize,
        shifts_arcsec: &[(f32, f32)],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let put_u32 = |out: &mut Vec<u8>, k: &[u8; 8], v: u32| {
            out.extend_from_slice(k);
            out.extend_from_slice(&v.to_le_bytes());
            out.extend_from_slice(&[0u8; 4]);
        };
        let put_str = |out: &mut Vec<u8>, k: &[u8; 8], v: &[u8; 8]| {
            out.extend_from_slice(k);
            out.extend_from_slice(v);
        };
        let put_f64 = |out: &mut Vec<u8>, k: &[u8; 8], v: f64| {
            out.extend_from_slice(k);
            out.extend_from_slice(&v.to_le_bytes());
        };
        // Overview header (11 records)
        put_u32(&mut out, b"NUM_OREC", 11);
        put_u32(&mut out, b"NUM_SREC", 11);
        put_u32(&mut out, b"NUM_FILE", 1);
        put_str(&mut out, b"GS_TYPE ", b"SECONDS ");
        put_str(&mut out, b"VERSION ", b"NTv2.0  ");
        put_str(&mut out, b"SYSTEM_F", b"OSGB36  ");
        put_str(&mut out, b"SYSTEM_T", b"ETRS89  ");
        put_f64(&mut out, b"MAJOR_F ", 6_377_563.396);
        put_f64(&mut out, b"MINOR_F ", 6_356_256.909);
        put_f64(&mut out, b"MAJOR_T ", 6_378_137.0);
        put_f64(&mut out, b"MINOR_T ", 6_356_752.314);
        // Subgrid header (11 records)
        let s_lat = s_lat_deg * 3600.0;
        let n_lat_s = n_lat_deg * 3600.0;
        // NTv2 longitudes are West-positive: E_LONG = -e_lon_deg * 3600, W_LONG = -w_lon_deg * 3600
        let e_long = -e_lon_deg * 3600.0;
        let w_long = -w_lon_deg * 3600.0;
        let lat_inc = (n_lat_s - s_lat) / (n_lat - 1) as f64;
        let long_inc = (w_long - e_long) / (n_lon - 1) as f64;
        put_str(&mut out, b"SUB_NAME", b"ROOT    ");
        put_str(&mut out, b"PARENT  ", b"NONE    ");
        put_str(&mut out, b"CREATED ", b"20261203");
        put_str(&mut out, b"UPDATED ", b"20261203");
        put_f64(&mut out, b"S_LAT   ", s_lat);
        put_f64(&mut out, b"N_LAT   ", n_lat_s);
        put_f64(&mut out, b"E_LONG  ", e_long);
        put_f64(&mut out, b"W_LONG  ", w_long);
        put_f64(&mut out, b"LAT_INC ", lat_inc);
        put_f64(&mut out, b"LONG_INC", long_inc);
        put_u32(&mut out, b"GS_COUNT", (n_lat * n_lon) as u32);
        for &(dlat, dlon_w) in shifts_arcsec {
            out.extend_from_slice(&dlat.to_le_bytes());
            out.extend_from_slice(&dlon_w.to_le_bytes());
            out.extend_from_slice(&0.0f32.to_le_bytes());
            out.extend_from_slice(&0.0f32.to_le_bytes());
        }
        out
    }

    #[test]
    fn ntv2_bilinear_forward_and_inverse() {
        // 2x2 grid covering lon [-2, 0] (west-positive 0..2), lat [50, 52]
        // NTv2 column 0 is eastmost (lon=0), column 1 is westmost (lon=-2).
        // Put spatially varying shifts so bilinear interpolation is non-trivial:
        // (lat=50, lon=0): dlat=1.0", dlon_w=2.0" -> dlon_e=-2.0"
        // (lat=50, lon=-2): dlat=3.0", dlon_w=4.0" -> dlon_e=-4.0"
        // (lat=52, lon=0): dlat=5.0", dlon_w=6.0" -> dlon_e=-6.0"
        // (lat=52, lon=-2): dlat=7.0", dlon_w=8.0" -> dlon_e=-8.0"
        let gsb = build_ntv2(
            50.0,
            52.0,
            -2.0,
            0.0,
            2,
            2,
            &[(1.0, 2.0), (3.0, 4.0), (5.0, 6.0), (7.0, 8.0)],
        );
        let grid = ShiftGrid::parse_ntv2(&gsb).unwrap();
        // Center (-1.0, 51.0): average of all four corners = dlat 4.0", dlon_e -5.0"
        let (lon2, lat2) = grid.forward(-1.0, 51.0).unwrap();
        assert!((lon2 - (-1.0 - 5.0 / 3600.0)).abs() < 1e-12, "{lon2}");
        assert!((lat2 - (51.0 + 4.0 / 3600.0)).abs() < 1e-12, "{lat2}");
        // Inverse recovers (-1.0, 51.0) to sub-nanometre precision
        let (lon_back, lat_back) = grid.inverse(lon2, lat2).unwrap();
        assert!((lon_back - (-1.0)).abs() < 1e-11, "{lon_back}");
        assert!((lat_back - 51.0).abs() < 1e-11, "{lat_back}");
        // Outside grid coverage returns None
        assert!(grid.forward(10.0, 51.0).is_none());
    }

    #[test]
    fn nadcon_binary_and_lla_parse() {
        // Minimal 2x2 NADCON .las / .los pair over lon [-80, -78], lat [35, 37]
        let make_nad = |vals: &[f32]| -> Vec<u8> {
            let nc = 2i32;
            let nr = 2i32;
            let row_bytes = ((nc + 1) * 4) as usize;
            let header_bytes = row_bytes.max(96);
            let mut b = vec![0u8; header_bytes + nr as usize * row_bytes];
            b[64..68].copy_from_slice(&nc.to_le_bytes());
            b[68..72].copy_from_slice(&nr.to_le_bytes());
            b[72..76].copy_from_slice(&1i32.to_le_bytes());
            b[76..80].copy_from_slice(&(-80.0f32).to_le_bytes());
            b[80..84].copy_from_slice(&2.0f32.to_le_bytes());
            b[84..88].copy_from_slice(&35.0f32.to_le_bytes());
            b[88..92].copy_from_slice(&2.0f32.to_le_bytes());
            for r in 0..2 {
                let off = header_bytes + r * row_bytes + 4;
                for c in 0..2 {
                    b[off + c * 4..off + c * 4 + 4].copy_from_slice(&vals[r * 2 + c].to_le_bytes());
                }
            }
            b
        };
        let las = make_nad(&[1.0, 1.0, 1.0, 1.0]); // +1" north
        let los = make_nad(&[2.0, 2.0, 2.0, 2.0]); // +2" west -> -2" east
        let g = ShiftGrid::parse_nadcon_binary(&las, &los).unwrap();
        let (lon, lat) = g.forward(-79.0, 36.0).unwrap();
        assert!((lon - (-79.0 - 2.0 / 3600.0)).abs() < 1e-12);
        assert!((lat - (36.0 + 1.0 / 3600.0)).abs() < 1e-12);
        let (lb, lab) = g.inverse(lon, lat).unwrap();
        assert!((lb - (-79.0)).abs() < 1e-11 && (lab - 36.0).abs() < 1e-11);

        // Equivalent .lla ASCII grid (micro-arc-seconds, West-positive longitude as in PROJ nad2bin)
        let lla =
            "Test LLA\n2 2 1 -80.0 2.0 35.0 2.0\n0: 2000000 1000000 0 0\n1: 2000000 1000000 0 0\n";
        let g2 = ShiftGrid::parse_lla(lla).unwrap();
        let (lon2, lat2) = g2.forward(-79.0, 36.0).unwrap();
        assert!((lon2 - lon).abs() < 1e-12 && (lat2 - lat).abs() < 1e-12);
    }

    #[test]
    fn lla_matches_ntv2_west_positive_longitude_convention() {
        // Review #5: positive .lla longitude shifts are West-positive (same as NTv2).
        let lla = "Test\n2 2 1 -80 2 35 2\n0: 2000000 1000000 1000000 500000\n1: 4000000 2000000 -1000000 500000\n";
        let g_lla = ShiftGrid::parse_lla(lla).unwrap();
        // Equivalent NTv2 grid (row 0 = lat 35, col 0 = eastmost lon -78, col 1 = westmost lon -80):
        // row 0: lon -80 has (dlat=1.0", dlon_w=2.0"), lon -78 has (dlat=1.5", dlon_w=3.0")
        // row 1: lon -80 has (dlat=2.0", dlon_w=4.0"), lon -78 has (dlat=2.5", dlon_w=3.0")
        let gsb = build_ntv2(
            35.0,
            37.0,
            -80.0,
            -78.0,
            2,
            2,
            &[(1.5, 3.0), (1.0, 2.0), (2.5, 3.0), (2.0, 4.0)],
        );
        let g_ntv2 = ShiftGrid::parse_ntv2(&gsb).unwrap();
        for &(lon, lat) in &[(-80.0, 35.0), (-78.0, 35.0), (-80.0, 37.0), (-79.25, 36.4)] {
            let (l1, a1) = g_lla.forward(lon, lat).unwrap();
            let (l2, a2) = g_ntv2.forward(lon, lat).unwrap();
            assert!(
                (l1 - l2).abs() < 1e-12 && (a1 - a2).abs() < 1e-12,
                "at ({lon}, {lat}): ({l1}, {a1}) vs ({l2}, {a2})"
            );
        }
        // Sol's exact constant-shift fixture:
        let exact = "Test\n2 2 1 -80 2 35 2\n0: 2000000 1000000 0 0\n1: 2000000 1000000 0 0\n";
        let g = ShiftGrid::parse_lla(exact).unwrap();
        let (lon, lat) = g.forward(-79.0, 36.0).unwrap();
        assert!((lon - (-79.0 - 2.0 / 3600.0)).abs() < 1e-12, "{lon}");
        assert!((lat - (36.0 + 1.0 / 3600.0)).abs() < 1e-12, "{lat}");
    }

    #[test]
    fn ntv2_counts_beyond_the_file_are_refused() {
        let gsb = build_ntv2(50.0, 52.0, -2.0, 0.0, 2, 2, &[(1.0, 2.0); 4]);
        let refusal = |at: usize, value: &[u8]| {
            let mut bytes = gsb.clone();
            bytes[at..at + value.len()].copy_from_slice(value);
            ShiftGrid::parse_ntv2(&bytes).unwrap_err().to_string()
        };
        // record `r` of header `h` holds its value from byte 8 on
        let field = |h: usize, r: usize| (h * 11 + r) * 16 + 8;
        let e = refusal(field(0, 2), &u32::MAX.to_le_bytes());
        assert!(e.contains("room for at most 1 subgrids"), "{e}");
        let e = refusal(field(0, 2), &2u32.to_le_bytes());
        assert!(e.contains("room for at most 1 subgrids"), "{e}");
        // LAT_INC and LONG_INC so small that the node count saturates
        for r in [8, 9] {
            let e = refusal(field(1, r), &f64::MIN_POSITIVE.to_le_bytes());
            assert!(e.contains("too many nodes"), "{e}");
        }
        let e = refusal(field(1, 10), &u32::MAX.to_le_bytes());
        assert!(e.contains("node count mismatch"), "{e}");
        // an overview header alone, as a file cut after it
        let mut head = gsb[..176].to_vec();
        head[field(0, 2)..][..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(ShiftGrid::parse_ntv2(&head).is_err());
        for n in 0..gsb.len() {
            assert!(ShiftGrid::parse_ntv2(&gsb[..n]).is_err(), "cut at {n}");
        }
    }

    #[test]
    fn lla_dimensions_beyond_the_file_are_refused() {
        let rows = "0: 0 0 0 0\n1: 0 0 0 0";
        let parse = |dims: &str| ShiftGrid::parse_lla(&format!("\n{dims} 1 -80 2 35 2\n{rows}"));
        // the densest file: one-digit integers and no line end after the last
        parse("2 2").unwrap();
        // a product that overflows, one that wraps to 0, and one that only allocates
        for dims in [
            format!("{0} {0}", usize::MAX),
            format!("{} 2", usize::MAX / 2 + 1),
            "20000 20000".into(),
        ] {
            let e = parse(&dims).unwrap_err().to_string();
            assert!(e.contains("does not fit in a file"), "{dims}: {e}");
        }
        // a file whose rows are dense enough to make its other bytes negligible
        let (n_lon, n_lat) = (500, 3);
        let mut dense = format!("\n{n_lon} {n_lat} 1 0 1 0 1\n");
        for r in 0..n_lat {
            dense.push_str(&format!("{r}:{}\n", " 0 0".repeat(n_lon)));
        }
        ShiftGrid::parse_lla(dense.trim_end()).unwrap();
        // the deltas of a row add up past the range of an integer
        let max = i64::MAX;
        for row in [format!("{max} 0 1 0"), format!("0 {max} 0 1")] {
            let text = format!("\n2 2 1 -80 2 35 2\n0: {row}\n1: 0 0 0 0\n");
            let e = ShiftGrid::parse_lla(&text).unwrap_err().to_string();
            assert!(e.contains("shift out of range"), "{e}");
        }
    }

    #[test]
    fn inverse_grid_shift_succeeds_at_shifted_coverage_edge_and_rejects_outside() {
        // Review #7: source edge (-80, 36) shifts westward outside [-80, -78].
        let lla = "Test\n2 2 1 -80 2 35 2\n0: 2000000 1000000 0 0\n1: 2000000 1000000 0 0\n";
        let g = ShiftGrid::parse_lla(lla).unwrap();
        let (lon_dst, lat_dst) = g.forward(-80.0, 36.0).unwrap();
        assert!(
            lon_dst < -80.0,
            "expected westward shift past min_lon: {lon_dst}"
        );
        let (lon_back, lat_back) = g
            .inverse(lon_dst, lat_dst)
            .expect("edge inverse must succeed");
        assert!((lon_back - (-80.0)).abs() < 1e-11, "{lon_back}");
        assert!((lat_back - 36.0).abs() < 1e-11, "{lat_back}");
        // Far outside shifted coverage must return None.
        assert!(g.inverse(-81.0, 36.0).is_none());
        assert!(g.inverse(-77.0, 36.0).is_none());
    }

    #[test]
    fn inverse_grid_shift_reaches_child_extending_beyond_parent_shifted_edge() {
        // Round-2 #5: parent has west edge -80° with zero shift; child shares -80° with
        // constant 2" westward shift, so source -79.9999° shifts to -80.0004555...°
        // outside the parent's own shifted envelope.
        let mut out = Vec::new();
        let put_u32 = |out: &mut Vec<u8>, k: &[u8; 8], v: u32| {
            out.extend_from_slice(k);
            out.extend_from_slice(&v.to_le_bytes());
            out.extend_from_slice(&[0u8; 4]);
        };
        let put_str = |out: &mut Vec<u8>, k: &[u8; 8], v: &[u8; 8]| {
            out.extend_from_slice(k);
            out.extend_from_slice(v);
        };
        let put_f64 = |out: &mut Vec<u8>, k: &[u8; 8], v: f64| {
            out.extend_from_slice(k);
            out.extend_from_slice(&v.to_le_bytes());
        };
        let push_subgrid = |out: &mut Vec<u8>,
                            name: &[u8; 8],
                            parent: &[u8; 8],
                            s_lat_deg: f64,
                            n_lat_deg: f64,
                            w_lon_deg: f64,
                            e_lon_deg: f64,
                            dlon_w_arcsec: f32| {
            let s_lat = s_lat_deg * 3600.0;
            let n_lat_s = n_lat_deg * 3600.0;
            let e_long = -e_lon_deg * 3600.0;
            let w_long = -w_lon_deg * 3600.0;
            put_str(out, b"SUB_NAME", name);
            put_str(out, b"PARENT  ", parent);
            put_str(out, b"CREATED ", b"20261203");
            put_str(out, b"UPDATED ", b"20261203");
            put_f64(out, b"S_LAT   ", s_lat);
            put_f64(out, b"N_LAT   ", n_lat_s);
            put_f64(out, b"E_LONG  ", e_long);
            put_f64(out, b"W_LONG  ", w_long);
            put_f64(out, b"LAT_INC ", n_lat_s - s_lat);
            put_f64(out, b"LONG_INC", w_long - e_long);
            put_u32(out, b"GS_COUNT", 4);
            for _ in 0..4 {
                out.extend_from_slice(&0.0f32.to_le_bytes());
                out.extend_from_slice(&dlon_w_arcsec.to_le_bytes());
                out.extend_from_slice(&0.0f32.to_le_bytes());
                out.extend_from_slice(&0.0f32.to_le_bytes());
            }
        };
        put_u32(&mut out, b"NUM_OREC", 11);
        put_u32(&mut out, b"NUM_SREC", 11);
        put_u32(&mut out, b"NUM_FILE", 2);
        put_str(&mut out, b"GS_TYPE ", b"SECONDS ");
        put_str(&mut out, b"VERSION ", b"NTv2.0  ");
        put_str(&mut out, b"SYSTEM_F", b"NAD27   ");
        put_str(&mut out, b"SYSTEM_T", b"NAD83   ");
        put_f64(&mut out, b"MAJOR_F ", 6_378_206.4);
        put_f64(&mut out, b"MINOR_F ", 6_356_583.8);
        put_f64(&mut out, b"MAJOR_T ", 6_378_137.0);
        put_f64(&mut out, b"MINOR_T ", 6_356_752.314);
        push_subgrid(
            &mut out,
            b"PARENT  ",
            b"NONE    ",
            35.0,
            37.0,
            -80.0,
            -78.0,
            0.0,
        );
        push_subgrid(
            &mut out,
            b"CHILD   ",
            b"PARENT  ",
            35.0,
            36.0,
            -80.0,
            -79.0,
            2.0,
        );

        let g = ShiftGrid::parse_ntv2(&out).unwrap();
        let (lon_dst, lat_dst) = g.forward(-79.9999, 35.5).unwrap();
        assert!(
            lon_dst < -80.0,
            "child should shift west of parent edge: {lon_dst}"
        );
        let (lon_back, lat_back) = g
            .inverse(lon_dst, lat_dst)
            .expect("nested child shifted-edge inverse must succeed");
        assert!((lon_back - (-79.9999)).abs() < 1e-11, "{lon_back}");
        assert!((lat_back - 35.5).abs() < 1e-11, "{lat_back}");
    }
}

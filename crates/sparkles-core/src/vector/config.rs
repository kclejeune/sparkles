//! Configured vector indexes of a dataset (`<root>/vector.json`) and their status
//! (`GET /$/vector/{ds}`).

use super::{MAX_DIM, MAX_K, Metric};
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The configuration file of a dataset's vector indexes.
pub const CONFIG_FILE: &str = "vector.json";
/// The version of `vector.json` this build writes and reads.
pub const FORMAT_VERSION: u32 = 1;
/// Indexes per dataset.
pub const MAX_INDEXES: usize = 64;

/// Recall and speed settings of an index's HNSW graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HnswConfig {
    /// links per node (`2M` on the bottom layer); more links raise recall, memory and
    /// build time
    #[serde(default = "default_m")]
    pub m: usize,
    /// candidates kept while a node is inserted; more raise recall and build time
    #[serde(default = "default_ef_construction")]
    pub ef_construction: usize,
    /// candidates kept by a search (at least `k`); more raise recall and latency. A query
    /// can set its own with the `ef:N` option.
    #[serde(default = "default_ef_search")]
    pub ef_search: usize,
}

fn default_m() -> usize {
    16
}
fn default_ef_construction() -> usize {
    128
}
fn default_ef_search() -> usize {
    128
}

impl Default for HnswConfig {
    fn default() -> Self {
        HnswConfig {
            m: default_m(),
            ef_construction: default_ef_construction(),
            ef_search: default_ef_search(),
        }
    }
}

/// Largest `M`, `efConstruction` and `efSearch`.
pub const MAX_M: usize = 128;
pub const MAX_EF: usize = 4096;
/// Largest number of Product Quantization subspaces.
pub const MAX_PQ_SUBSPACES: usize = 1024;
/// Default bits per Product Quantization subspace code (256 centroids).
pub const DEFAULT_PQ_BITS: u8 = 8;

/// Quantization mode for an index's approximate HNSW traversal table.
///
/// Traversal uses quantized distances only to select candidates; every returned candidate
/// is rescored with the exact `f32` [`super::score`] kernel so final scores and ordering
/// stay exact.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Quantization {
    /// Per-vector 8-bit scalar quantization (default; preserves existing behavior).
    #[default]
    Sq8,
    /// Full-precision `f32` traversal (disables quantization).
    F32,
    /// Half-precision IEEE 754 binary16 traversal (2 bytes/dim).
    F16,
    /// 1-bit Binary Quantization: sign-bit packing into `u64` words with POPCNT/Hamming
    /// distance and exact `f32` (or optional SQ8 -> `f32`) rescoring of top-`rerank_k`.
    Bq {
        /// Oversampled candidate pool before rescoring (`None`: automatic oversampling).
        rerank_k: Option<usize>,
        /// Optional intermediate SQ8 rescoring before exact `f32` scoring.
        sq8_rescore: bool,
    },
    /// Product Quantization: subspace k-means codebooks with LUT asymmetric distance
    /// computation and exact `f32` rescoring of top-`rerank_k`.
    Pq {
        /// Number of subspaces (`0`: automatic choice from dimension).
        subspaces: usize,
        /// Bits per subspace code (`1..=8`, default `8` = 256 centroids).
        bits: u8,
        /// Oversampled candidate pool before rescoring (`None`: automatic oversampling).
        rerank_k: Option<usize>,
    },
}

impl Quantization {
    /// 1-bit Binary Quantization with optional `rerank_k` and SQ8 intermediate rescoring.
    pub const fn bq(rerank_k: Option<usize>, sq8_rescore: bool) -> Self {
        Quantization::Bq {
            rerank_k,
            sq8_rescore,
        }
    }

    /// Product Quantization with `subspaces` (`0` = auto), `bits` per code (`1..=8`), and
    /// optional `rerank_k`.
    pub const fn pq(subspaces: usize, bits: u8, rerank_k: Option<usize>) -> Self {
        Quantization::Pq {
            subspaces,
            bits,
            rerank_k,
        }
    }

    pub fn is_default(&self) -> bool {
        matches!(self, Quantization::Sq8)
    }

    /// Whether this mode persists its quantized representation in `.spkv` v2 files.
    pub fn persists_in_spkv(&self) -> bool {
        matches!(
            self,
            Quantization::F16 | Quantization::Bq { .. } | Quantization::Pq { .. }
        )
    }

    /// Configured `rerank_k` override for BQ/PQ modes.
    pub fn rerank_k(&self) -> Option<usize> {
        match *self {
            Quantization::Bq { rerank_k, .. } | Quantization::Pq { rerank_k, .. } => rerank_k,
            Quantization::Sq8 | Quantization::F32 | Quantization::F16 => None,
        }
    }

    /// Validate quantization parameters against `dim`.
    pub fn validate(&self, dim: usize) -> Result<()> {
        match *self {
            Quantization::Sq8 | Quantization::F32 | Quantization::F16 => Ok(()),
            Quantization::Bq { rerank_k, .. } => {
                if let Some(rk) = rerank_k
                    && !(1..=MAX_EF.max(MAX_K)).contains(&rk)
                {
                    return Err(Error::invalid(format!(
                        "quantization.rerankK: must be 1..={}",
                        MAX_EF.max(MAX_K)
                    )));
                }
                Ok(())
            }
            Quantization::Pq {
                subspaces,
                bits,
                rerank_k,
            } => {
                if !(1..=8).contains(&bits) {
                    return Err(Error::invalid("quantization.bits: must be 1..=8"));
                }
                if subspaces > dim || subspaces > MAX_PQ_SUBSPACES {
                    return Err(Error::invalid(format!(
                        "quantization.subspaces: must be 0 (auto) or 1..={}",
                        dim.min(MAX_PQ_SUBSPACES)
                    )));
                }
                if let Some(rk) = rerank_k
                    && !(1..=MAX_EF.max(MAX_K)).contains(&rk)
                {
                    return Err(Error::invalid(format!(
                        "quantization.rerankK: must be 1..={}",
                        MAX_EF.max(MAX_K)
                    )));
                }
                Ok(())
            }
        }
    }
}

impl Serialize for Quantization {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct BqObj {
            mode: &'static str,
            #[serde(skip_serializing_if = "Option::is_none")]
            rerank_k: Option<usize>,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            sq8_rescore: bool,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct PqObj {
            mode: &'static str,
            #[serde(skip_serializing_if = "is_zero")]
            subspaces: usize,
            bits: u8,
            #[serde(skip_serializing_if = "Option::is_none")]
            rerank_k: Option<usize>,
        }
        fn is_zero(v: &usize) -> bool {
            *v == 0
        }
        match *self {
            Quantization::Sq8 => s.serialize_str("sq8"),
            Quantization::F32 => s.serialize_str("f32"),
            Quantization::F16 => s.serialize_str("f16"),
            Quantization::Bq {
                rerank_k: None,
                sq8_rescore: false,
            } => s.serialize_str("bq"),
            Quantization::Bq {
                rerank_k,
                sq8_rescore,
            } => BqObj {
                mode: "bq",
                rerank_k,
                sq8_rescore,
            }
            .serialize(s),
            Quantization::Pq {
                subspaces: 0,
                bits: DEFAULT_PQ_BITS,
                rerank_k: None,
            } => s.serialize_str("pq"),
            Quantization::Pq {
                subspaces,
                bits,
                rerank_k,
            } => PqObj {
                mode: "pq",
                subspaces,
                bits,
                rerank_k,
            }
            .serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Quantization {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Obj {
            mode: String,
            #[serde(default)]
            rerank_k: Option<usize>,
            #[serde(default)]
            sq8_rescore: bool,
            #[serde(default)]
            subspaces: usize,
            #[serde(default = "default_pq_bits")]
            bits: u8,
        }
        fn default_pq_bits() -> u8 {
            DEFAULT_PQ_BITS
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Name(String),
            Object(Obj),
        }
        let from_name = |name: &str| -> std::result::Result<Quantization, D::Error> {
            match name {
                "sq8" | "i8" => Ok(Quantization::Sq8),
                "f32" => Ok(Quantization::F32),
                "f16" => Ok(Quantization::F16),
                "bq" | "binary" => Ok(Quantization::Bq {
                    rerank_k: None,
                    sq8_rescore: false,
                }),
                "pq" => Ok(Quantization::Pq {
                    subspaces: 0,
                    bits: DEFAULT_PQ_BITS,
                    rerank_k: None,
                }),
                other => Err(serde::de::Error::custom(format!(
                    "unknown quantization mode {other:?} (expected f32, f16, sq8, i8, bq, binary, or pq)"
                ))),
            }
        };
        match Repr::deserialize(d)? {
            Repr::Name(name) => from_name(&name),
            Repr::Object(o) => match o.mode.as_str() {
                "sq8" | "i8" => Ok(Quantization::Sq8),
                "f32" => Ok(Quantization::F32),
                "f16" => Ok(Quantization::F16),
                "bq" | "binary" => Ok(Quantization::Bq {
                    rerank_k: o.rerank_k,
                    sq8_rescore: o.sq8_rescore,
                }),
                "pq" => Ok(Quantization::Pq {
                    subspaces: o.subspaces,
                    bits: o.bits,
                    rerank_k: o.rerank_k,
                }),
                other => Err(serde::de::Error::custom(format!(
                    "unknown quantization mode {other:?} (expected f32, f16, sq8, i8, bq, binary, or pq)"
                ))),
            },
        }
    }
}

fn default_metric() -> Metric {
    Metric::Cosine
}
fn default_hnsw() -> Option<HnswConfig> {
    Some(HnswConfig::default())
}
fn default_exact_threshold() -> usize {
    10_000
}
fn default_format_version() -> u32 {
    FORMAT_VERSION
}

/// `hnsw`: an object (missing fields take their defaults), or `false` / `null` for an
/// index searched exactly.
mod hnsw_option {
    use super::HnswConfig;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<HnswConfig>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(c) => c.serialize(s),
            None => s.serialize_bool(false),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<HnswConfig>, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Flag(bool),
            Config(HnswConfig),
        }
        match Option::<Repr>::deserialize(d)? {
            None | Some(Repr::Flag(false)) => Ok(None),
            Some(Repr::Flag(true)) => Ok(Some(HnswConfig::default())),
            Some(Repr::Config(c)) => Ok(Some(c)),
        }
    }
}

/// One configured index: the body of `PUT /$/vector/{ds}/{name}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VectorIndexConfig {
    /// the embedding predicate (an IRI)
    pub predicate: String,
    /// vectors of other dimensions are not indexed (counted as `wrongDimension`)
    pub dimension: usize,
    /// the metric of the graph and the default of searches
    #[serde(default = "default_metric")]
    pub metric: Metric,
    /// a label of the embedding model (not interpreted)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// the approximate index; `false` keeps only the packed vectors (exact search)
    #[serde(default = "default_hnsw", with = "hnsw_option")]
    pub hnsw: Option<HnswConfig>,
    /// searches over at most this many rows are exact
    #[serde(default = "default_exact_threshold")]
    pub exact_threshold: usize,
    /// compute the vectors from the dataset's text with an embeddings endpoint (F08)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<super::embed::EmbeddingConfig>,
    /// quantization mode for approximate traversal (default: `sq8`)
    #[serde(default, skip_serializing_if = "Quantization::is_default")]
    pub quantization: Quantization,
}

/// The body of `PUT /$/vector/{ds}/{name}` as a client sends it: a
/// [`VectorIndexConfig`] whose `dimension` may be left out for the server to infer. Its
/// members and their defaults are those of the configuration, so a duplicate or unknown
/// member is refused as it is there.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VectorIndexRequest {
    pub predicate: String,
    #[serde(default)]
    pub dimension: Option<usize>,
    #[serde(default = "default_metric")]
    pub metric: Metric,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default = "default_hnsw", with = "hnsw_option")]
    pub hnsw: Option<HnswConfig>,
    #[serde(default = "default_exact_threshold")]
    pub exact_threshold: usize,
    #[serde(default)]
    pub embedding: Option<super::embed::EmbeddingConfig>,
    #[serde(default)]
    pub quantization: Quantization,
}

impl VectorIndexRequest {
    /// The configuration with `dimension`, which the server takes when the request
    /// gives none.
    pub fn into_config(self, dimension: usize) -> VectorIndexConfig {
        VectorIndexConfig {
            predicate: self.predicate,
            dimension: self.dimension.unwrap_or(dimension),
            metric: self.metric,
            model: self.model,
            hnsw: self.hnsw,
            exact_threshold: self.exact_threshold,
            embedding: self.embedding,
            quantization: self.quantization,
        }
    }
}

impl VectorIndexConfig {
    /// A configuration with the defaults.
    pub fn new(predicate: &str, dimension: usize) -> VectorIndexConfig {
        VectorIndexConfig {
            predicate: predicate.into(),
            dimension,
            metric: default_metric(),
            model: None,
            hnsw: default_hnsw(),
            exact_threshold: default_exact_threshold(),
            embedding: None,
            quantization: Quantization::default(),
        }
    }

    /// Check the configuration; the error names the offending field.
    pub fn validate(&self) -> Result<()> {
        let bad = |m: String| Err(Error::invalid(m));
        if oxiri::Iri::parse(self.predicate.as_str()).is_err() {
            return bad(format!("predicate: {:?} is not an IRI", self.predicate));
        }
        if !(1..=MAX_DIM).contains(&self.dimension) {
            return bad(format!("dimension: must be 1..={MAX_DIM}"));
        }
        if let Some(h) = &self.hnsw {
            if !(2..=MAX_M).contains(&h.m) {
                return bad(format!("hnsw.m: must be 2..={MAX_M}"));
            }
            if !(1..=MAX_EF).contains(&h.ef_construction) {
                return bad(format!("hnsw.efConstruction: must be 1..={MAX_EF}"));
            }
            if !(1..=MAX_EF).contains(&h.ef_search) {
                return bad(format!("hnsw.efSearch: must be 1..={MAX_EF}"));
            }
        }
        if self.model.as_ref().is_some_and(|m| m.len() > 256) {
            return bad("model: at most 256 bytes".into());
        }
        if let Some(e) = &self.embedding {
            e.validate(&self.predicate)?;
        }
        self.quantization.validate(self.dimension)?;
        Ok(())
    }

    /// FNV-1a of the fields that decide what is built (predicate, dimension, metric, `M`,
    /// `efConstruction`, and non-default quantization build settings): the identity of an
    /// index's files. `efSearch`, `rerankK`, the exact threshold and the model label
    /// change only searches.
    pub fn build_hash(&self) -> u64 {
        let key = if self.quantization.is_default() {
            serde_json::json!([
                FORMAT_VERSION,
                super::persist::FILE_VERSION_V1,
                self.predicate,
                self.dimension,
                self.metric,
                self.hnsw.map(|h| (h.m, h.ef_construction)),
            ])
        } else {
            let qkey = match self.quantization {
                Quantization::Sq8 => serde_json::json!("sq8"),
                Quantization::F32 => serde_json::json!("f32"),
                // Version-tag F16 and PQ build hashes so pre-fix v2 files (without the
                // severe-offset F16 guard or f64 PQ training) cleanly invalidate and rebuild.
                Quantization::F16 => serde_json::json!(["f16", 2]),
                Quantization::Bq { sq8_rescore, .. } => {
                    serde_json::json!(["bq", sq8_rescore])
                }
                Quantization::Pq {
                    subspaces, bits, ..
                } => serde_json::json!(["pq", 2, subspaces, bits]),
            };
            serde_json::json!([
                FORMAT_VERSION,
                super::persist::FILE_VERSION_V2,
                self.predicate,
                self.dimension,
                self.metric,
                self.hnsw.map(|h| (h.m, h.ef_construction)),
                qkey,
            ])
        };
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in serde_json::to_vec(&key).expect("serializable") {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }
}

/// Check an index name: 1–64 ASCII letters, digits, `_`, `-` or `.`, not starting with
/// a dot.
pub fn validate_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    if ok {
        Ok(())
    } else {
        Err(Error::invalid(format!(
            "index name {name:?}: 1 to 64 letters, digits, '_', '-' or '.', not starting with '.'"
        )))
    }
}

/// `vector.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorConfigFile {
    #[serde(default = "default_format_version")]
    pub format_version: u32,
    #[serde(default)]
    pub indexes: BTreeMap<String, VectorIndexConfig>,
}

impl Default for VectorConfigFile {
    fn default() -> Self {
        VectorConfigFile {
            format_version: FORMAT_VERSION,
            indexes: BTreeMap::new(),
        }
    }
}

impl VectorConfigFile {
    pub fn validate(&self) -> Result<()> {
        if self.format_version != FORMAT_VERSION {
            return Err(Error::invalid(format!(
                "formatVersion: {} is not supported (this build reads {FORMAT_VERSION})",
                self.format_version
            )));
        }
        let mut preds = std::collections::BTreeSet::new();
        for (n, c) in &self.indexes {
            validate_name(n)?;
            c.validate()
                .map_err(|e| Error::invalid(format!("index {n}: {e}")))?;
            if !preds.insert(&c.predicate) {
                return Err(Error::invalid(format!(
                    "index {n}: <{}> is indexed twice",
                    c.predicate
                )));
            }
        }
        Ok(())
    }
}

/// The per-query options of `spk:vectorSearch` that concern the index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchMode {
    /// `exact:true`: never the HNSW graph
    pub exact: bool,
    /// `ef:N`: candidates kept by the graph search
    pub ef: Option<usize>,
}

impl SearchMode {
    pub fn validate_ef(ef: usize) -> Result<usize> {
        if (1..=MAX_EF.max(MAX_K)).contains(&ef) {
            Ok(ef)
        } else {
            Err(Error::invalid(format!(
                "spk:vectorSearch: ef must be 1..={}",
                MAX_EF.max(MAX_K)
            )))
        }
    }
}

/// Status of one configured index (`GET /$/vector/{ds}`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorIndexStatus {
    pub name: String,
    pub predicate: String,
    pub dimension: usize,
    pub metric: Metric,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// `ready`, `building`, `failed` or `over-budget`
    pub state: String,
    /// build progress (0–1) while `building`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f32>,
    /// why the index is `failed` (`index-failed`) or `over-budget` (`over-budget`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// what `code` means, without the cause of a failed build, which the log holds
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// the generation the index was built for
    pub generation: String,
    /// vectors in the generation's base (the packed rows)
    pub rows: u64,
    /// changes since the base that searches overlay exactly
    pub overlay: VectorOverlay,
    pub skipped: VectorSkipped,
    pub memory: VectorMemory,
    /// the graph's settings, or `null` for an index searched exactly
    pub hnsw: Option<HnswStatus>,
    pub exact_threshold: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<VectorFiles>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_build: Option<VectorBuild>,
    /// the embedding worker's state, for an index that computes its vectors
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<super::embed::EmbeddingStatus>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorOverlay {
    pub inserts: u64,
    pub deletes: u64,
    /// inserted rows the graph holds since the background task added them, so searches
    /// find them through it
    #[serde(default)]
    pub indexed: u64,
    /// inserted rows the background task has yet to add to the graph, which searches
    /// score exactly meanwhile
    #[serde(default)]
    pub pending: u64,
    /// rows are pending and the graph cannot take another inserted node within the vector
    /// memory budget, so they stay pending until the budget allows more or the next
    /// compaction releases the inserted nodes
    #[serde(default)]
    pub over_budget: bool,
}

/// Literals of the predicate that are not indexed, by reason (rows).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorSkipped {
    pub malformed: u64,
    pub wrong_dimension: u64,
    /// indexed, but never a cosine result
    pub zero_norm: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorMemory {
    /// packed vectors, norms and term ids
    pub segment_bytes: u64,
    /// the graph's links
    pub hnsw_bytes: u64,
    /// `heap` (built in this process) or `mmap` (read in place from the index file)
    pub residency: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HnswStatus {
    pub m: usize,
    pub ef_construction: usize,
    pub ef_search: usize,
    /// nodes in the graph (rows with one (subject, vector) pair count once)
    pub nodes: u64,
    pub layers: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorFiles {
    pub bytes: u64,
    /// read from a file written before, not built
    pub opened: bool,
}

/// A recall measurement (`POST /$/vector/{ds}/{name}/recall`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorRecall {
    pub k: usize,
    pub samples: usize,
    /// the graph search's `ef`
    pub ef: usize,
    /// recall@k against the exact search, 0–1
    pub recall: f64,
    /// mean milliseconds per search through the graph and exactly
    pub hnsw_ms: f64,
    pub exact_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorBuild {
    pub at: String,
    pub ms: f64,
    pub rows: u64,
    /// the graph was carried over from the previous generation's build, with only
    /// the rows that changed inserted or repaired
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub carried: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_forms() {
        let c: VectorIndexConfig =
            serde_json::from_str(r#"{"predicate":"http://x/emb","dimension":3}"#).unwrap();
        assert_eq!(c, VectorIndexConfig::new("http://x/emb", 3));
        assert_eq!(c.hnsw, Some(HnswConfig::default()));
        let off: VectorIndexConfig = serde_json::from_str(
            r#"{"predicate":"http://x/emb","dimension":3,"hnsw":false,"metric":"dot"}"#,
        )
        .unwrap();
        assert_eq!((off.hnsw, off.metric), (None, Metric::Dot));
        let j = serde_json::to_value(&off).unwrap();
        assert_eq!(j["hnsw"], false);
        assert_eq!(serde_json::from_value::<VectorIndexConfig>(j).unwrap(), off);
        let some: VectorIndexConfig =
            serde_json::from_str(r#"{"predicate":"http://x/emb","dimension":3,"hnsw":{"m":8}}"#)
                .unwrap();
        assert_eq!(some.hnsw.unwrap().m, 8);
        assert_eq!(some.hnsw.unwrap().ef_search, 128);
        assert!(
            serde_json::from_str::<VectorIndexConfig>(
                r#"{"predicate":"http://x/emb","dimension":3,"metric":"hamming"}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<VectorIndexConfig>(
                r#"{"predicate":"http://x/emb","dimension":3,"typo":1}"#
            )
            .is_err()
        );
    }

    #[test]
    fn validation_and_hashes() {
        let ok = VectorIndexConfig::new("http://x/emb", 3);
        assert!(ok.validate().is_ok());
        let err = |c: VectorIndexConfig| c.validate().unwrap_err().to_string();
        assert!(err(VectorIndexConfig::new("not an iri", 3)).contains("predicate:"));
        assert!(err(VectorIndexConfig::new("http://x/emb", 0)).contains("dimension:"));
        let mut c = ok.clone();
        c.hnsw = Some(HnswConfig {
            m: 1,
            ..Default::default()
        });
        assert!(err(c).contains("hnsw.m"));
        // efSearch and the threshold leave the files valid; M does not
        let mut c = ok.clone();
        c.hnsw.as_mut().unwrap().ef_search = 200;
        c.exact_threshold = 5;
        assert_eq!(c.build_hash(), ok.build_hash());
        c.hnsw.as_mut().unwrap().m = 32;
        assert_ne!(c.build_hash(), ok.build_hash());
        assert!(validate_name("minilm-384_v1.2").is_ok());
        for bad in ["", ".x", "a/b", "a b", &"x".repeat(65)] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
        let mut f = VectorConfigFile::default();
        f.indexes.insert("a".into(), ok.clone());
        f.indexes.insert("b".into(), ok);
        assert!(f.validate().unwrap_err().to_string().contains("twice"));
    }

    #[test]
    fn quantization_json_validation_and_build_hashes() {
        // Default config omits `quantization` and defaults to Sq8.
        let def = VectorIndexConfig::new("http://x/emb", 64);
        assert_eq!(def.quantization, Quantization::Sq8);
        let j = serde_json::to_value(&def).unwrap();
        assert!(j.get("quantization").is_none());

        // Shorthand forms round-trip cleanly.
        for (raw, expected) in [
            (r#""f32""#, Quantization::F32),
            (r#""f16""#, Quantization::F16),
            (r#""sq8""#, Quantization::Sq8),
            (r#""i8""#, Quantization::Sq8),
            (r#""bq""#, Quantization::bq(None, false)),
            (r#""binary""#, Quantization::bq(None, false)),
            (r#""pq""#, Quantization::pq(0, DEFAULT_PQ_BITS, None)),
        ] {
            let s =
                format!(r#"{{"predicate":"http://x/emb","dimension":64,"quantization":{raw}}}"#);
            let cfg: VectorIndexConfig = serde_json::from_str(&s).unwrap();
            assert_eq!(cfg.quantization, expected, "raw={raw}");
            assert!(cfg.validate().is_ok());
        }

        // Structured BQ & PQ configs round-trip through JSON.
        let bq_cfg: VectorIndexConfig = serde_json::from_str(
            r#"{"predicate":"http://x/emb","dimension":128,"quantization":{"mode":"bq","rerankK":128,"sq8Rescore":true}}"#,
        )
        .unwrap();
        assert_eq!(bq_cfg.quantization, Quantization::bq(Some(128), true));
        assert!(bq_cfg.validate().is_ok());
        let bq_rt: VectorIndexConfig =
            serde_json::from_value(serde_json::to_value(&bq_cfg).unwrap()).unwrap();
        assert_eq!(bq_rt, bq_cfg);

        let pq_cfg: VectorIndexConfig = serde_json::from_str(
            r#"{"predicate":"http://x/emb","dimension":128,"quantization":{"mode":"pq","subspaces":16,"bits":8,"rerankK":64}}"#,
        )
        .unwrap();
        assert_eq!(pq_cfg.quantization, Quantization::pq(16, 8, Some(64)));
        assert!(pq_cfg.validate().is_ok());
        let pq_rt: VectorIndexConfig =
            serde_json::from_value(serde_json::to_value(&pq_cfg).unwrap()).unwrap();
        assert_eq!(pq_rt, pq_cfg);

        // Changing rerankK keeps build_hash; changing mode/subspaces/bits/sq8Rescore changes it.
        let mut pq_rerank = pq_cfg.clone();
        pq_rerank.quantization = Quantization::pq(16, 8, Some(256));
        assert_eq!(pq_rerank.build_hash(), pq_cfg.build_hash());

        let mut pq_other_m = pq_cfg.clone();
        pq_other_m.quantization = Quantization::pq(8, 8, Some(64));
        assert_ne!(pq_other_m.build_hash(), pq_cfg.build_hash());

        let mut bq_rerank = bq_cfg.clone();
        bq_rerank.quantization = Quantization::bq(Some(256), true);
        assert_eq!(bq_rerank.build_hash(), bq_cfg.build_hash());
        let mut bq_no_sq8 = bq_cfg.clone();
        bq_no_sq8.quantization = Quantization::bq(Some(128), false);
        assert_ne!(bq_no_sq8.build_hash(), bq_cfg.build_hash());

        // Validation catches invalid PQ/BQ settings.
        let mut bad = VectorIndexConfig::new("http://x/emb", 16);
        bad.quantization = Quantization::pq(32, 8, None);
        assert!(bad.validate().is_err());
        bad.quantization = Quantization::pq(4, 0, None);
        assert!(bad.validate().is_err());
        bad.quantization = Quantization::pq(4, 9, None);
        assert!(bad.validate().is_err());
        bad.quantization = Quantization::bq(Some(0), false);
        assert!(bad.validate().is_err());
        assert!(
            serde_json::from_str::<VectorIndexConfig>(
                r#"{"predicate":"http://x/emb","dimension":16,"quantization":"unknown"}"#
            )
            .is_err()
        );
    }
}

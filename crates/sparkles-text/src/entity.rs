//! Multi-field full-text entity documents, BM25F search, incremental single-field
//! updates, and versioned on-disk persistence (F03 Roadmap item 35).
//!
//! Each entity is identified by `(subject, graph)` ([`EntityId`]) and indexed as a single
//! Tantivy document with one analyzed text field per configured [`EntityFieldConfig`].
//! Each field maintains its own analyzer, token stream, field length (`fieldnorms`), and
//! BM25F weight/normalization parameters.
//!
//! ## On-disk format versioning
//!
//! Multi-field entity indexes write format version [`ENTITY_FORMAT_VERSION`] (`3`) to a
//! checksummed binary manifest (`entity.meta`) alongside the Tantivy directory and record
//! the format version in the Tantivy commit payload. Readers also open legacy single-field
//! indexes (format versions `1` and `2`, matching F03's single-field schemas) in
//! read-only compatibility mode, and refuse any unknown format version with
//! [`EntityError::UnsupportedFormatVersion`].

use crate::Analyzer;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Legacy single-field format version 1 (stored `s`/`g`, single `text` field).
pub const LEGACY_FORMAT_VERSION_V1: u32 = 1;
/// Legacy single-field format version 2 (fast-field `s`/`g`, single `text` field).
pub const LEGACY_FORMAT_VERSION_V2: u32 = 2;
/// Current multi-field entity document format version.
pub const ENTITY_FORMAT_VERSION: u32 = 3;
/// Format versions accepted by readers.
pub const SUPPORTED_FORMAT_VERSIONS: &[u32] = &[
    LEGACY_FORMAT_VERSION_V1,
    LEGACY_FORMAT_VERSION_V2,
    ENTITY_FORMAT_VERSION,
];

/// Default graph IRI matching Jena/Sparkles default graph semantics.
pub const DEFAULT_GRAPH_IRI: &str = "urn:x-arq:DefaultGraph";
/// Default per-value truncation limit in UTF-8 bytes (256 KiB).
pub const DEFAULT_MAX_TEXT_BYTES: usize = 262_144;
/// Default BM25F term-frequency saturation parameter `k1`.
pub const DEFAULT_BM25F_K1: f32 = 1.2;
/// Default BM25F length normalization parameter `b`.
pub const DEFAULT_BM25F_B: f32 = 0.75;
/// Default Tantivy writer arena budget (32 MiB, matching F03 §4.5).
pub const DEFAULT_WRITER_HEAP_BYTES: usize = 32 * 1024 * 1024;
/// Minimum Tantivy writer arena budget accepted by Tantivy's indexer.
pub const MIN_WRITER_HEAP_BYTES: usize = 15_000_000;
/// Default byte budget for uncommitted staged entity mutations.
pub const DEFAULT_MAX_STAGING_BYTES: usize = 16 * 1024 * 1024;
/// Default hit cap for searches without an explicit `limit`.
pub const DEFAULT_MAX_HITS: usize = 1_000_000;
/// Manifest filename stored inside a persistent entity index directory.
pub const META_FILE_NAME: &str = "entity.meta";

const META_MAGIC: &[u8; 8] = b"SPKSENT\0";
const RESERVED_FIELD_NAMES: &[&str] = &[
    "key",
    "s",
    "p",
    "o",
    "g",
    "lang",
    "_doc_kind",
    "_entity_key",
    "_s",
    "_g",
    "_present",
];

/// Errors returned by multi-field entity configuration, indexing, persistence, and search.
#[derive(Debug, thiserror::Error)]
pub enum EntityError {
    #[error("invalid entity index configuration: {0}")]
    InvalidConfig(String),
    #[error("unknown entity field '{field}' (configured: {})", configured.join(", "))]
    UnknownField {
        field: String,
        configured: Vec<String>,
    },
    #[error("entity query parse error: {0}")]
    QueryParse(String),
    #[error("unsupported entity index format version {found} (supported versions: {supported:?})")]
    UnsupportedFormatVersion {
        found: u32,
        supported: &'static [u32],
    },
    #[error("corrupt entity index metadata: {0}")]
    CorruptMetadata(String),
    #[error(
        "entity staging memory budget exceeded ({used_bytes} bytes > limit {limit_bytes} bytes)"
    )]
    MemoryBudgetExceeded {
        used_bytes: usize,
        limit_bytes: usize,
    },
    #[error("entity search matched more than {limit} documents; add a limit")]
    HitLimitExceeded { limit: usize },
    #[error("index format version {version} is read-only for multi-field entity mutations")]
    ReadOnlyFormat { version: u32 },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("full-text index error: {0}")]
    Index(String),
    #[cfg(feature = "cjk-dict")]
    #[error(transparent)]
    Dict(#[from] crate::DictError),
}

pub type Result<T> = std::result::Result<T, EntityError>;

/// Global BM25F scoring parameters.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bm25fParams {
    /// Term-frequency saturation parameter `k1 >= 0.0` (default `1.2`).
    #[serde(default = "default_k1")]
    pub k1: f32,
    /// Default field length normalization parameter `b` in `0.0..=1.0` (default `0.75`).
    #[serde(default = "default_b")]
    pub b: f32,
}

fn default_k1() -> f32 {
    DEFAULT_BM25F_K1
}

fn default_b() -> f32 {
    DEFAULT_BM25F_B
}

fn default_boost() -> f32 {
    1.0
}

fn default_max_text_bytes() -> usize {
    DEFAULT_MAX_TEXT_BYTES
}

impl Default for Bm25fParams {
    fn default() -> Self {
        Self {
            k1: DEFAULT_BM25F_K1,
            b: DEFAULT_BM25F_B,
        }
    }
}

impl Bm25fParams {
    pub fn validate(&self) -> Result<()> {
        if !self.k1.is_finite() || self.k1 < 0.0 {
            return Err(EntityError::InvalidConfig(format!(
                "bm25f.k1 must be finite and >= 0.0, got {}",
                self.k1
            )));
        }
        if !self.b.is_finite() || !(0.0..=1.0).contains(&self.b) {
            return Err(EntityError::InvalidConfig(format!(
                "bm25f.b must be finite and in 0.0..=1.0, got {}",
                self.b
            )));
        }
        Ok(())
    }
}

/// Configuration of one named field inside a multi-field entity document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityFieldConfig {
    /// Logical field name used in queries (e.g. `title:foo`) and document maps.
    pub name: String,
    /// RDF predicate IRIs routed into this field (may be empty if populated by field name).
    #[serde(default)]
    pub predicates: Vec<String>,
    /// Analyzer for this field (`None` uses the standard Sparkles analyzer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analyzer: Option<Analyzer>,
    /// BM25F field boost weight `w_f > 0.0` (default `1.0`).
    #[serde(default = "default_boost")]
    pub boost: f32,
    /// Optional per-field BM25F length normalization `b_f` in `0.0..=1.0`.
    /// Falls back to [`Bm25fParams::b`] when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub b: Option<f32>,
}

impl EntityFieldConfig {
    /// Creates a field configuration with default standard analyzer and boost `1.0`.
    pub fn new(
        name: impl Into<String>,
        predicates: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            name: name.into(),
            predicates: predicates.into_iter().map(Into::into).collect(),
            analyzer: None,
            boost: 1.0,
            b: None,
        }
    }

    pub fn with_analyzer(mut self, analyzer: Analyzer) -> Self {
        self.analyzer = Some(analyzer);
        self
    }

    pub fn with_boost(mut self, boost: f32) -> Self {
        self.boost = boost;
        self
    }

    pub fn with_b(mut self, b: f32) -> Self {
        self.b = Some(b);
        self
    }

    /// Effective `b_f` using `defaults.b` when per-field `b` is unset.
    pub fn effective_b(&self, defaults: Bm25fParams) -> f32 {
        self.b.unwrap_or(defaults.b)
    }
}

/// Multi-field entity document configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityConfig {
    /// Named fields of each entity document.
    pub fields: Vec<EntityFieldConfig>,
    /// Global BM25F parameters.
    #[serde(default)]
    pub bm25f: Bm25fParams,
    /// Maximum UTF-8 bytes indexed per field value (truncated on a char boundary).
    #[serde(default = "default_max_text_bytes")]
    pub max_text_bytes: usize,
}

impl Default for EntityConfig {
    fn default() -> Self {
        Self::single_field(None)
    }
}

impl EntityConfig {
    /// Creates a multi-field configuration with default BM25F parameters.
    pub fn new(fields: Vec<EntityFieldConfig>) -> Self {
        Self {
            fields,
            bm25f: Bm25fParams::default(),
            max_text_bytes: DEFAULT_MAX_TEXT_BYTES,
        }
    }

    /// Creates a backward-compatible single-field configuration with field `"text"`.
    pub fn single_field(analyzer: Option<Analyzer>) -> Self {
        let mut f = EntityFieldConfig::new("text", Vec::<String>::new());
        f.analyzer = analyzer;
        Self::new(vec![f])
    }

    pub fn with_bm25f(mut self, bm25f: Bm25fParams) -> Self {
        self.bm25f = bm25f;
        self
    }

    pub fn with_max_text_bytes(mut self, max_text_bytes: usize) -> Self {
        self.max_text_bytes = max_text_bytes;
        self
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// Looks up a field configuration by its logical name.
    pub fn field(&self, name: &str) -> Option<&EntityFieldConfig> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// Iterates over all fields configured to index `predicate`.
    pub fn fields_for_predicate<'a>(
        &'a self,
        predicate: &'a str,
    ) -> impl Iterator<Item = &'a EntityFieldConfig> {
        self.fields
            .iter()
            .filter(move |f| f.predicates.iter().any(|p| p == predicate))
    }

    /// Validates field names, boosts, normalization parameters, and budgets.
    pub fn validate(&self) -> Result<()> {
        self.bm25f.validate()?;
        if self.fields.is_empty() {
            return Err(EntityError::InvalidConfig(
                "entity configuration must define at least one field".into(),
            ));
        }
        if self.max_text_bytes == 0 {
            return Err(EntityError::InvalidConfig(
                "max_text_bytes must be > 0".into(),
            ));
        }
        let mut seen = BTreeSet::new();
        for f in &self.fields {
            validate_field_name(&f.name)?;
            if !seen.insert(f.name.as_str()) {
                return Err(EntityError::InvalidConfig(format!(
                    "duplicate entity field name {:?}",
                    f.name
                )));
            }
            if !f.boost.is_finite() || f.boost <= 0.0 {
                return Err(EntityError::InvalidConfig(format!(
                    "field {:?}: boost must be finite and > 0.0, got {}",
                    f.name, f.boost
                )));
            }
            if let Some(b) = f.b
                && (!b.is_finite() || !(0.0..=1.0).contains(&b))
            {
                return Err(EntityError::InvalidConfig(format!(
                    "field {:?}: b must be finite and in 0.0..=1.0, got {b}",
                    f.name
                )));
            }
            for p in &f.predicates {
                if p.is_empty() {
                    return Err(EntityError::InvalidConfig(format!(
                        "field {:?}: predicate IRI must not be empty",
                        f.name
                    )));
                }
            }
        }
        Ok(())
    }

    #[cfg(feature = "text")]
    fn configured_names(&self) -> Vec<String> {
        self.fields.iter().map(|f| f.name.clone()).collect()
    }
}

fn validate_field_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(EntityError::InvalidConfig(
            "entity field name must not be empty".into(),
        ));
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_alphabetic() {
        return Err(EntityError::InvalidConfig(format!(
            "entity field name {name:?} must start with an ASCII letter"
        )));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(EntityError::InvalidConfig(format!(
            "entity field name {name:?} may only contain ASCII letters, digits, '_' and '-'"
        )));
    }
    if RESERVED_FIELD_NAMES.contains(&name) {
        return Err(EntityError::InvalidConfig(format!(
            "entity field name {name:?} is reserved for internal index fields"
        )));
    }
    Ok(())
}

/// Memory and hit budgets enforced by [`EntityIndex`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityMemoryBudget {
    /// Tantivy `IndexWriter` heap arena in bytes (default 32 MiB, minimum 15 MiB).
    pub writer_heap_bytes: usize,
    /// Maximum estimated bytes buffered in uncommitted incremental staging (default 16 MiB).
    pub max_staging_bytes: usize,
    /// Maximum hits collected by an unlimited search before returning [`EntityError::HitLimitExceeded`].
    pub max_hits: usize,
}

impl Default for EntityMemoryBudget {
    fn default() -> Self {
        Self {
            writer_heap_bytes: DEFAULT_WRITER_HEAP_BYTES,
            max_staging_bytes: DEFAULT_MAX_STAGING_BYTES,
            max_hits: DEFAULT_MAX_HITS,
        }
    }
}

impl EntityMemoryBudget {
    pub fn validate(&self) -> Result<()> {
        if self.writer_heap_bytes < MIN_WRITER_HEAP_BYTES {
            return Err(EntityError::InvalidConfig(format!(
                "writer_heap_bytes ({}) must be at least {MIN_WRITER_HEAP_BYTES}",
                self.writer_heap_bytes
            )));
        }
        if self.max_hits == 0 {
            return Err(EntityError::InvalidConfig("max_hits must be > 0".into()));
        }
        Ok(())
    }
}

/// Stable identity of an entity document: `(subject, graph)`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EntityId {
    pub subject: String,
    pub graph: String,
}

impl EntityId {
    /// Creates an entity identifier in the default graph (`urn:x-arq:DefaultGraph`).
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            graph: DEFAULT_GRAPH_IRI.to_owned(),
        }
    }

    /// Creates an entity identifier in a specific named graph.
    pub fn in_graph(subject: impl Into<String>, graph: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            graph: graph.into(),
        }
    }

    /// Canonical collision-free binary key: `u32_be(subject.len()) || subject || graph`.
    pub fn encode_key(&self) -> Vec<u8> {
        let s = self.subject.as_bytes();
        let g = self.graph.as_bytes();
        let mut out = Vec::with_capacity(4 + s.len() + g.len());
        out.extend_from_slice(&(s.len() as u32).to_be_bytes());
        out.extend_from_slice(s);
        out.extend_from_slice(g);
        out
    }
}

/// Complete field values for one entity document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityDocument {
    pub id: EntityId,
    /// Field name -> non-empty list of literal text values.
    pub fields: BTreeMap<String, Vec<String>>,
}

impl EntityDocument {
    pub fn new(id: EntityId) -> Self {
        Self {
            id,
            fields: BTreeMap::new(),
        }
    }

    /// Sets or appends a single literal value on `field`.
    pub fn with_field(mut self, field: impl Into<String>, value: impl Into<String>) -> Self {
        self.add_value(field, value);
        self
    }

    /// Appends multiple literal values to `field`.
    pub fn with_field_values(
        mut self,
        field: impl Into<String>,
        values: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        let entry = self.fields.entry(field.into()).or_default();
        entry.extend(values.into_iter().map(Into::into));
        self
    }

    /// Appends one literal value to `field`.
    pub fn add_value(&mut self, field: impl Into<String>, value: impl Into<String>) {
        self.fields
            .entry(field.into())
            .or_default()
            .push(value.into());
    }

    /// Builds an entity document by routing `(predicate, literal)` pairs into every field
    /// in `config` whose `predicates` include that predicate IRI.
    pub fn from_predicate_values<'a>(
        id: EntityId,
        config: &EntityConfig,
        pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Self {
        let mut doc = Self::new(id);
        for (pred, lit) in pairs {
            for field in config.fields_for_predicate(pred) {
                doc.add_value(field.name.clone(), lit);
            }
        }
        doc
    }

    pub fn is_empty(&self) -> bool {
        self.fields.values().all(Vec::is_empty)
    }

    /// Conservative heap byte estimate used to enforce [`EntityMemoryBudget::max_staging_bytes`].
    pub fn estimated_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>() + self.id.subject.len() + self.id.graph.len();
        for (k, vals) in &self.fields {
            total += k.len() + std::mem::size_of::<Vec<String>>() + 32;
            for v in vals {
                total += v.len() + std::mem::size_of::<String>();
            }
        }
        total
    }
}

/// Graph scope filter for multi-field entity queries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GraphFilter {
    /// Search entities in all graphs (default and named).
    #[default]
    All,
    /// Search only entities in the default graph (`urn:x-arq:DefaultGraph`).
    Default,
    /// Search only entities in named graphs (excluding the default graph).
    NamedOnly,
    /// Search only entities whose graph IRI is in this set.
    Only(Vec<String>),
}

/// Options controlling multi-field entity search and streaming.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EntitySearchOptions {
    /// Optional explicit field filter: unqualified query clauses search only these fields,
    /// and inline `field:` qualifiers targeting fields outside this list are rejected.
    pub fields: Option<Vec<String>>,
    /// Graph scope restriction.
    pub graph: GraphFilter,
    /// Restrict results to a single entity subject.
    pub subject: Option<String>,
    /// Top-`k` hit cap (`None` returns all matches up to `max_hits`).
    pub limit: Option<usize>,
    /// Override for unlimited search hit cap (defaults to index [`EntityMemoryBudget::max_hits`]).
    pub max_hits: Option<usize>,
    /// Load stored per-field text values into each [`EntityHit`] (default `false`, using
    /// fast fields only with zero doc-store reads).
    pub include_fields: bool,
}

impl EntitySearchOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_fields(mut self, fields: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.fields = Some(fields.into_iter().map(Into::into).collect());
        self
    }

    pub fn with_graph(mut self, graph: GraphFilter) -> Self {
        self.graph = graph;
        self
    }

    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    pub fn with_max_hits(mut self, max_hits: usize) -> Self {
        self.max_hits = Some(max_hits);
        self
    }

    pub fn with_include_fields(mut self, include_fields: bool) -> Self {
        self.include_fields = include_fields;
        self
    }
}

/// One ranked entity search result.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityHit {
    pub id: EntityId,
    pub score: f32,
    /// 1-based competition rank (equal scores share a rank; `0` for unordered streaming hits).
    pub rank: usize,
    /// Stored field values when [`EntitySearchOptions::include_fields`] is `true`.
    pub fields: Option<BTreeMap<String, Vec<String>>>,
}

/// Collection-level token and length statistics for one entity field.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldStats {
    pub name: String,
    pub total_tokens: u64,
    pub entity_docs: u64,
    pub avg_field_length: f32,
}

// ------------------------------------------------------------ versioned metadata --

/// Standard IEEE 802.3 CRC-32 checksum (zero external dependencies).
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn push_str(out: &mut Vec<u8>, s: &str) -> Result<()> {
    let len = u32::try_from(s.len())
        .map_err(|_| EntityError::InvalidConfig("string length exceeds u32".into()))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| EntityError::CorruptMetadata("integer overflow".into()))?;
        if end > self.buf.len() {
            return Err(EntityError::CorruptMetadata("truncated metadata".into()));
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32> {
        let b: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(u32::from_le_bytes(b))
    }

    fn read_u64(&mut self) -> Result<u64> {
        let b: [u8; 8] = self.take(8)?.try_into().unwrap();
        Ok(u64::from_le_bytes(b))
    }

    fn read_f32(&mut self) -> Result<f32> {
        let b: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(f32::from_le_bytes(b))
    }

    fn read_str(&mut self) -> Result<String> {
        let len = self.read_u32()? as usize;
        let bytes = self.take(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| EntityError::CorruptMetadata("invalid UTF-8 in metadata".into()))
    }
}

/// Encodes `entity.meta` bytes for a supported format version (`1`, `2`, or `3`).
pub fn encode_meta(version: u32, config: &EntityConfig) -> Result<Vec<u8>> {
    if !SUPPORTED_FORMAT_VERSIONS.contains(&version) {
        return Err(EntityError::UnsupportedFormatVersion {
            found: version,
            supported: SUPPORTED_FORMAT_VERSIONS,
        });
    }
    let mut out = Vec::new();
    out.extend_from_slice(META_MAGIC);
    out.extend_from_slice(&version.to_le_bytes());

    match version {
        LEGACY_FORMAT_VERSION_V1 | LEGACY_FORMAT_VERSION_V2 => {
            if config.fields.len() != 1 || config.fields[0].name != "text" {
                return Err(EntityError::InvalidConfig(format!(
                    "legacy format version {version} only supports a single 'text' field"
                )));
            }
            out.extend_from_slice(&(config.max_text_bytes as u64).to_le_bytes());
            match config.fields[0].analyzer {
                None => out.push(0),
                Some(a) => {
                    out.push(1);
                    push_str(&mut out, a.name())?;
                }
            }
        }
        ENTITY_FORMAT_VERSION => {
            config.validate()?;
            out.extend_from_slice(&config.bm25f.k1.to_le_bytes());
            out.extend_from_slice(&config.bm25f.b.to_le_bytes());
            out.extend_from_slice(&(config.max_text_bytes as u64).to_le_bytes());
            let count = u32::try_from(config.fields.len())
                .map_err(|_| EntityError::InvalidConfig("too many fields".into()))?;
            out.extend_from_slice(&count.to_le_bytes());
            for f in &config.fields {
                push_str(&mut out, &f.name)?;
                let pcount = u32::try_from(f.predicates.len())
                    .map_err(|_| EntityError::InvalidConfig("too many predicates".into()))?;
                out.extend_from_slice(&pcount.to_le_bytes());
                for p in &f.predicates {
                    push_str(&mut out, p)?;
                }
                match f.analyzer {
                    None => out.push(0),
                    Some(a) => {
                        out.push(1);
                        push_str(&mut out, a.name())?;
                    }
                }
                out.extend_from_slice(&f.boost.to_le_bytes());
                match f.b {
                    None => out.push(0),
                    Some(b) => {
                        out.push(1);
                        out.extend_from_slice(&b.to_le_bytes());
                    }
                }
            }
        }
        _ => unreachable!(),
    }

    let sum = crc32(&out);
    out.extend_from_slice(&sum.to_le_bytes());
    Ok(out)
}

/// Decodes and validates `entity.meta` bytes, refusing unknown format versions cleanly.
pub fn decode_meta(bytes: &[u8]) -> Result<(u32, EntityConfig)> {
    if bytes.len() < META_MAGIC.len() + 4 + 4 {
        return Err(EntityError::CorruptMetadata(
            "metadata file too short".into(),
        ));
    }
    if &bytes[..META_MAGIC.len()] != META_MAGIC {
        return Err(EntityError::CorruptMetadata(
            "invalid entity metadata magic header".into(),
        ));
    }
    let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    // Check format version before payload/checksum decoding so future versions that
    // change payload layout or checksum algorithms always surface UnsupportedFormatVersion.
    if !SUPPORTED_FORMAT_VERSIONS.contains(&version) {
        return Err(EntityError::UnsupportedFormatVersion {
            found: version,
            supported: SUPPORTED_FORMAT_VERSIONS,
        });
    }

    let body_end = bytes.len() - 4;
    let stored_crc = u32::from_le_bytes(bytes[body_end..].try_into().unwrap());
    let computed_crc = crc32(&bytes[..body_end]);
    if stored_crc != computed_crc {
        return Err(EntityError::CorruptMetadata(format!(
            "metadata checksum mismatch (stored {stored_crc:#010x}, computed {computed_crc:#010x})"
        )));
    }

    let mut cur = Cursor::new(&bytes[12..body_end]);
    let config = match version {
        LEGACY_FORMAT_VERSION_V1 | LEGACY_FORMAT_VERSION_V2 => {
            let max_text_bytes = usize::try_from(cur.read_u64()?)
                .map_err(|_| EntityError::CorruptMetadata("max_text_bytes overflow".into()))?;
            let analyzer = match cur.read_u8()? {
                0 => None,
                1 => {
                    let name = cur.read_str()?;
                    let a = Analyzer::named(&name).ok_or_else(|| {
                        EntityError::CorruptMetadata(format!("unknown analyzer {name:?}"))
                    })?;
                    Some(a)
                }
                tag => {
                    return Err(EntityError::CorruptMetadata(format!(
                        "invalid analyzer flag {tag}"
                    )));
                }
            };
            EntityConfig::single_field(analyzer).with_max_text_bytes(max_text_bytes)
        }
        ENTITY_FORMAT_VERSION => {
            let k1 = cur.read_f32()?;
            let b = cur.read_f32()?;
            let max_text_bytes = usize::try_from(cur.read_u64()?)
                .map_err(|_| EntityError::CorruptMetadata("max_text_bytes overflow".into()))?;
            let field_count = cur.read_u32()? as usize;
            let mut fields = Vec::with_capacity(field_count.min(1024));
            for _ in 0..field_count {
                let name = cur.read_str()?;
                let pcount = cur.read_u32()? as usize;
                let mut predicates = Vec::with_capacity(pcount.min(1024));
                for _ in 0..pcount {
                    predicates.push(cur.read_str()?);
                }
                let analyzer = match cur.read_u8()? {
                    0 => None,
                    1 => {
                        let aname = cur.read_str()?;
                        let a = Analyzer::named(&aname).ok_or_else(|| {
                            EntityError::CorruptMetadata(format!("unknown analyzer {aname:?}"))
                        })?;
                        Some(a)
                    }
                    tag => {
                        return Err(EntityError::CorruptMetadata(format!(
                            "invalid analyzer flag {tag}"
                        )));
                    }
                };
                let boost = cur.read_f32()?;
                let field_b = match cur.read_u8()? {
                    0 => None,
                    1 => Some(cur.read_f32()?),
                    tag => {
                        return Err(EntityError::CorruptMetadata(format!(
                            "invalid field b flag {tag}"
                        )));
                    }
                };
                fields.push(EntityFieldConfig {
                    name,
                    predicates,
                    analyzer,
                    boost,
                    b: field_b,
                });
            }
            EntityConfig {
                fields,
                bm25f: Bm25fParams { k1, b },
                max_text_bytes,
            }
        }
        _ => unreachable!(),
    };

    if cur.pos != cur.buf.len() {
        return Err(EntityError::CorruptMetadata(
            "unexpected trailing bytes in metadata".into(),
        ));
    }
    config.validate()?;
    Ok((version, config))
}

/// Extracts `"format": <u32>` from a JSON commit payload without needing `serde_json`.
#[cfg(any(feature = "text", test))]
pub(crate) fn parse_payload_format(payload: &str) -> Option<u32> {
    let key = "\"format\"";
    let start = payload.find(key)? + key.len();
    let rest = payload[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return None;
    }
    rest[..digits_len].parse().ok()
}

// ------------------------------------------------------------ Tantivy backend --

#[cfg(feature = "text")]
mod index_impl {
    use super::*;
    use crate::lucene::{MultiFieldQueryConfig, QueryField, parse_multi_field};
    use rustc_hash::FxHashMap;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use tantivy::collector::{Collector, SegmentCollector, TopDocs};
    use tantivy::columnar::BytesColumn;
    use tantivy::query::{
        BooleanQuery, ConstScoreQuery, EnableScoring, Occur, Query, TermQuery, TermSetQuery,
    };
    use tantivy::schema::{
        BytesOptions, Field, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing,
        TextOptions, Value,
    };
    use tantivy::{
        DocAddress, DocId, Index, IndexReader, IndexWriter, ReloadPolicy, Score, Searcher,
        SegmentOrdinal, SegmentReader, TERMINATED, TantivyDocument, Term,
    };

    const STANDARD_TOKENIZER: &str = "sparkles_standard";
    const DOC_KIND_ENTITY: &str = "entity";

    fn tokenizer_name(a: Option<Analyzer>) -> String {
        match a {
            None => STANDARD_TOKENIZER.to_owned(),
            Some(a) => format!("sparkles_{}", a.name()),
        }
    }

    fn entity_field_schema_name(logical: &str) -> String {
        format!("ef_{logical}")
    }

    fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
        if s.len() <= max_bytes {
            return s;
        }
        let mut end = max_bytes;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        &s[..end]
    }

    fn tantivy_err(e: tantivy::TantivyError) -> EntityError {
        EntityError::Index(e.to_string())
    }

    struct SchemaFields {
        /// `Some` on Format 3 multi-field indexes; `None` on legacy v1/v2 indexes.
        doc_kind: Option<Field>,
        /// `Some` on Format 3 (`_entity_key`); `None` on legacy v1/v2 indexes.
        entity_key: Option<Field>,
        /// Subject bytes field (`_s` in v3, `s` in v1/v2).
        subject: Field,
        subject_name: &'static str,
        /// Graph raw string field (`_g` in v3, `g` in v1/v2).
        graph: Field,
        graph_name: &'static str,
        /// Whether both subject and graph are Tantivy fast fields (`true` on v2/v3, `false` on v1).
        use_fast_id_fields: bool,
        /// Multi-valued raw string field recording present field names (`_present` in v3).
        present: Option<Field>,
        /// Logical field definitions paired with their Tantivy schema `Field`.
        text_fields: Vec<(EntityFieldConfig, Field)>,
    }

    impl SchemaFields {
        fn field_by_name(&self, name: &str) -> Option<(&EntityFieldConfig, Field)> {
            self.text_fields
                .iter()
                .find(|(cfg, _)| cfg.name == name)
                .map(|(cfg, f)| (cfg, *f))
        }

        fn doc_count_term(&self) -> Option<Term> {
            self.doc_kind
                .map(|f| Term::from_field_text(f, DOC_KIND_ENTITY))
        }
    }

    fn build_v3_schema(config: &EntityConfig) -> (Schema, SchemaFields) {
        let mut b = Schema::builder();
        let doc_kind = b.add_text_field("_doc_kind", STRING);
        let entity_key = b.add_bytes_field(
            "_entity_key",
            BytesOptions::default().set_indexed().set_fast(),
        );
        let subject = b.add_bytes_field(
            "_s",
            BytesOptions::default()
                .set_indexed()
                .set_fast()
                .set_stored(),
        );
        let graph = b.add_text_field("_g", STRING | tantivy::schema::FAST | STORED);
        let present = b.add_text_field("_present", STRING);

        let mut text_fields = Vec::with_capacity(config.fields.len());
        for fcfg in &config.fields {
            let tok = tokenizer_name(fcfg.analyzer);
            let opts = TextOptions::default()
                .set_indexing_options(
                    TextFieldIndexing::default()
                        .set_tokenizer(&tok)
                        .set_index_option(IndexRecordOption::WithFreqsAndPositions)
                        .set_fieldnorms(true),
                )
                .set_stored();
            let field = b.add_text_field(&entity_field_schema_name(&fcfg.name), opts);
            text_fields.push((fcfg.clone(), field));
        }

        let schema = b.build();
        let fields = SchemaFields {
            doc_kind: Some(doc_kind),
            entity_key: Some(entity_key),
            subject,
            subject_name: "_s",
            graph,
            graph_name: "_g",
            use_fast_id_fields: true,
            present: Some(present),
            text_fields,
        };
        (schema, fields)
    }

    fn resolve_v3_schema(schema: &Schema, config: &EntityConfig) -> Result<SchemaFields> {
        let get = |name: &str| {
            schema
                .get_field(name)
                .map_err(|_| EntityError::CorruptMetadata(format!("missing schema field {name:?}")))
        };
        let doc_kind = get("_doc_kind")?;
        let entity_key = get("_entity_key")?;
        let subject = get("_s")?;
        let graph = get("_g")?;
        let present = get("_present")?;
        let use_fast_id_fields =
            schema.get_field_entry(subject).is_fast() && schema.get_field_entry(graph).is_fast();

        let mut text_fields = Vec::with_capacity(config.fields.len());
        for fcfg in &config.fields {
            let schema_name = entity_field_schema_name(&fcfg.name);
            let field = get(&schema_name)?;
            text_fields.push((fcfg.clone(), field));
        }
        Ok(SchemaFields {
            doc_kind: Some(doc_kind),
            entity_key: Some(entity_key),
            subject,
            subject_name: "_s",
            graph,
            graph_name: "_g",
            use_fast_id_fields,
            present: Some(present),
            text_fields,
        })
    }

    fn resolve_legacy_schema(schema: &Schema, config: &EntityConfig) -> Result<SchemaFields> {
        let get = |name: &str| {
            schema
                .get_field(name)
                .map_err(|_| EntityError::CorruptMetadata(format!("missing legacy field {name:?}")))
        };
        let subject = get("s")?;
        let graph = get("g")?;
        let text = get("text")?;
        let use_fast_id_fields =
            schema.get_field_entry(subject).is_fast() && schema.get_field_entry(graph).is_fast();
        let fcfg = config
            .fields
            .first()
            .cloned()
            .unwrap_or_else(|| EntityFieldConfig::new("text", Vec::<String>::new()));
        Ok(SchemaFields {
            doc_kind: None,
            entity_key: None,
            subject,
            subject_name: "s",
            graph,
            graph_name: "g",
            use_fast_id_fields,
            present: None,
            text_fields: vec![(fcfg, text)],
        })
    }

    fn register_tokenizers(index: &Index, config: &EntityConfig) -> Result<()> {
        index
            .tokenizers()
            .register(STANDARD_TOKENIZER, crate::standard_analyzer());
        for a in Analyzer::every().filter(|a| !a.needs_dictionary()) {
            index
                .tokenizers()
                .register(&tokenizer_name(Some(a)), crate::language_analyzer(a));
        }
        for f in &config.fields {
            if let Some(a) = f.analyzer
                && a.needs_dictionary()
            {
                register_dict_tokenizer(index, a)?;
            }
        }
        Ok(())
    }

    #[cfg(feature = "cjk-dict")]
    fn register_dict_tokenizer(index: &Index, a: Analyzer) -> Result<()> {
        let dict = crate::dict::load(a.name())?;
        let analyzer = tantivy::tokenizer::TextAnalyzer::builder(crate::dict::DictTokenizer(dict))
            .filter(crate::filters::MapFilter(crate::filters::lowercase))
            .build();
        index
            .tokenizers()
            .register(&tokenizer_name(Some(a)), analyzer);
        Ok(())
    }

    #[cfg(not(feature = "cjk-dict"))]
    fn register_dict_tokenizer(_index: &Index, a: Analyzer) -> Result<()> {
        Err(EntityError::InvalidConfig(format!(
            "analyzer {:?} requires the 'cjk-dict' cargo feature",
            a.name()
        )))
    }

    fn write_meta_atomic(dir: &Path, version: u32, config: &EntityConfig) -> Result<()> {
        let bytes = encode_meta(version, config)?;
        let tmp = dir.join(format!("{META_FILE_NAME}.tmp"));
        let dst = dir.join(META_FILE_NAME);
        {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp, &dst)?;
        Ok(())
    }

    enum StagedEntity {
        Upsert(EntityDocument),
        Deleted,
    }

    impl StagedEntity {
        fn estimated_bytes(&self, key_len: usize) -> usize {
            let base = key_len + 64;
            match self {
                StagedEntity::Upsert(doc) => base + doc.estimated_bytes(),
                StagedEntity::Deleted => base,
            }
        }
    }

    /// Multi-field full-text entity index backed by Tantivy with BM25F scoring,
    /// incremental per-field updates, streaming execution, and versioned persistence.
    pub struct EntityIndex {
        dir: Option<PathBuf>,
        format_version: u32,
        config: EntityConfig,
        budgets: EntityMemoryBudget,
        index: Index,
        reader: IndexReader,
        writer: Option<IndexWriter>,
        fields: SchemaFields,
        staging: FxHashMap<Vec<u8>, StagedEntity>,
        staging_bytes: usize,
    }

    impl EntityIndex {
        /// Creates a new in-memory multi-field entity index (format version 3).
        pub fn in_ram(config: EntityConfig) -> Result<Self> {
            Self::in_ram_with_budget(config, EntityMemoryBudget::default())
        }

        /// Creates a new in-memory multi-field entity index with explicit memory budgets.
        pub fn in_ram_with_budget(
            config: EntityConfig,
            budgets: EntityMemoryBudget,
        ) -> Result<Self> {
            config.validate()?;
            budgets.validate()?;
            let (schema, fields) = build_v3_schema(&config);
            let index = Index::create_in_ram(schema);
            register_tokenizers(&index, &config)?;
            let mut writer = index
                .writer_with_num_threads(1, budgets.writer_heap_bytes)
                .map_err(tantivy_err)?;
            let mut prepared = writer.prepare_commit().map_err(tantivy_err)?;
            prepared.set_payload(&v3_payload(&config));
            prepared.commit().map_err(tantivy_err)?;
            let reader = index
                .reader_builder()
                .reload_policy(ReloadPolicy::Manual)
                .try_into()
                .map_err(tantivy_err)?;
            Ok(Self {
                dir: None,
                format_version: ENTITY_FORMAT_VERSION,
                config,
                budgets,
                index,
                reader,
                writer: Some(writer),
                fields,
                staging: FxHashMap::default(),
                staging_bytes: 0,
            })
        }

        /// Creates a new persistent multi-field entity index at `dir` (format version 3).
        pub fn create(dir: impl AsRef<Path>, config: EntityConfig) -> Result<Self> {
            Self::create_with_budget(dir, config, EntityMemoryBudget::default())
        }

        /// Creates a new persistent multi-field entity index at `dir` with explicit budgets.
        pub fn create_with_budget(
            dir: impl AsRef<Path>,
            config: EntityConfig,
            budgets: EntityMemoryBudget,
        ) -> Result<Self> {
            config.validate()?;
            budgets.validate()?;
            let dir = dir.as_ref();
            std::fs::create_dir_all(dir)?;
            let (schema, fields) = build_v3_schema(&config);
            let index = Index::create_in_dir(dir, schema).map_err(tantivy_err)?;
            register_tokenizers(&index, &config)?;
            write_meta_atomic(dir, ENTITY_FORMAT_VERSION, &config)?;
            let mut writer = index
                .writer_with_num_threads(1, budgets.writer_heap_bytes)
                .map_err(tantivy_err)?;
            let mut prepared = writer.prepare_commit().map_err(tantivy_err)?;
            prepared.set_payload(&v3_payload(&config));
            prepared.commit().map_err(tantivy_err)?;
            let reader = index
                .reader_builder()
                .reload_policy(ReloadPolicy::Manual)
                .try_into()
                .map_err(tantivy_err)?;
            Ok(Self {
                dir: Some(dir.to_path_buf()),
                format_version: ENTITY_FORMAT_VERSION,
                config,
                budgets,
                index,
                reader,
                writer: Some(writer),
                fields,
                staging: FxHashMap::default(),
                staging_bytes: 0,
            })
        }

        /// Opens an existing persistent index at `dir`.
        ///
        /// Format version 3 opens writable; legacy single-field format versions 1 and 2
        /// open in backward-compatible read-only mode. Unknown format versions are refused
        /// with [`EntityError::UnsupportedFormatVersion`].
        pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
            Self::open_inner(dir.as_ref(), EntityMemoryBudget::default(), false)
        }

        /// Opens an existing persistent index at `dir` with explicit memory budgets.
        pub fn open_with_budget(
            dir: impl AsRef<Path>,
            budgets: EntityMemoryBudget,
        ) -> Result<Self> {
            Self::open_inner(dir.as_ref(), budgets, false)
        }

        /// Opens an existing persistent index at `dir` without acquiring a Tantivy writer.
        pub fn open_read_only(dir: impl AsRef<Path>) -> Result<Self> {
            Self::open_inner(dir.as_ref(), EntityMemoryBudget::default(), true)
        }

        fn open_inner(dir: &Path, budgets: EntityMemoryBudget, read_only: bool) -> Result<Self> {
            budgets.validate()?;
            let meta_path = dir.join(META_FILE_NAME);
            let decoded_meta = if meta_path.exists() {
                let bytes = std::fs::read(&meta_path)?;
                Some(decode_meta(&bytes)?)
            } else {
                None
            };

            let index = Index::open_in_dir(dir).map_err(tantivy_err)?;
            let metas = index.load_metas().map_err(tantivy_err)?;
            let payload_version = metas.payload.as_deref().and_then(parse_payload_format);
            if let Some(pv) = payload_version
                && !SUPPORTED_FORMAT_VERSIONS.contains(&pv)
            {
                return Err(EntityError::UnsupportedFormatVersion {
                    found: pv,
                    supported: SUPPORTED_FORMAT_VERSIONS,
                });
            }

            let (format_version, config, fields) = match decoded_meta {
                Some((ver, cfg)) => {
                    if let Some(pv) = payload_version
                        && pv != ver
                    {
                        return Err(EntityError::CorruptMetadata(format!(
                            "entity.meta format version {ver} disagrees with commit payload format {pv}"
                        )));
                    }
                    let fields = if ver == ENTITY_FORMAT_VERSION {
                        resolve_v3_schema(&index.schema(), &cfg)?
                    } else {
                        resolve_legacy_schema(&index.schema(), &cfg)?
                    };
                    (ver, cfg, fields)
                }
                None => {
                    let ver = match payload_version {
                        Some(LEGACY_FORMAT_VERSION_V1) => LEGACY_FORMAT_VERSION_V1,
                        Some(LEGACY_FORMAT_VERSION_V2) => LEGACY_FORMAT_VERSION_V2,
                        Some(ENTITY_FORMAT_VERSION) => {
                            return Err(EntityError::CorruptMetadata(
                                "missing entity.meta for format version 3 index".into(),
                            ));
                        }
                        Some(other) => {
                            return Err(EntityError::UnsupportedFormatVersion {
                                found: other,
                                supported: SUPPORTED_FORMAT_VERSIONS,
                            });
                        }
                        None => {
                            // Allow opening legacy single-field Tantivy indexes created
                            // without an explicit payload if they match the v1/v2 schema.
                            LEGACY_FORMAT_VERSION_V1
                        }
                    };
                    let cfg = EntityConfig::single_field(None);
                    let fields = resolve_legacy_schema(&index.schema(), &cfg)?;
                    (ver, cfg, fields)
                }
            };

            register_tokenizers(&index, &config)?;
            let writer = if !read_only && format_version == ENTITY_FORMAT_VERSION {
                Some(
                    index
                        .writer_with_num_threads(1, budgets.writer_heap_bytes)
                        .map_err(tantivy_err)?,
                )
            } else {
                None
            };
            let reader = index
                .reader_builder()
                .reload_policy(ReloadPolicy::Manual)
                .try_into()
                .map_err(tantivy_err)?;

            Ok(Self {
                dir: Some(dir.to_path_buf()),
                format_version,
                config,
                budgets,
                index,
                reader,
                writer,
                fields,
                staging: FxHashMap::default(),
                staging_bytes: 0,
            })
        }

        /// On-disk format version (`1`, `2`, or `3`).
        pub fn format_version(&self) -> u32 {
            self.format_version
        }

        /// Active configuration of this index.
        pub fn config(&self) -> &EntityConfig {
            &self.config
        }

        /// Underlying Tantivy [`Index`] handle.
        pub fn index(&self) -> &Index {
            &self.index
        }

        /// Active memory and hit budgets.
        pub fn budgets(&self) -> EntityMemoryBudget {
            self.budgets
        }

        /// Underlying directory for persistent indexes (`None` for in-RAM indexes).
        pub fn dir(&self) -> Option<&Path> {
            self.dir.as_deref()
        }

        /// Whether this handle rejects mutations (opened read-only or legacy format 1/2).
        pub fn is_read_only(&self) -> bool {
            self.writer.is_none()
        }

        /// Current estimated heap bytes used by uncommitted staged mutations.
        pub fn staging_bytes(&self) -> usize {
            self.staging_bytes
        }

        /// Number of committed live entity documents currently visible to searchers.
        pub fn num_entities(&self) -> Result<u64> {
            let searcher = self.reader.searcher();
            match self.fields.doc_count_term() {
                Some(term) => {
                    let q = TermQuery::new(term, IndexRecordOption::Basic);
                    let count = searcher
                        .search(&q, &tantivy::collector::Count)
                        .map_err(tantivy_err)?;
                    Ok(count as u64)
                }
                None => Ok(searcher.num_docs()),
            }
        }

        /// Returns collection-level token and average-length statistics for `field`.
        pub fn field_stats(&self, field_name: &str) -> Result<FieldStats> {
            let (_, field) = self.require_field(field_name)?;
            let searcher = self.reader.searcher();
            let mut total_tokens = 0u64;
            for seg in searcher.segment_readers() {
                total_tokens += seg
                    .inverted_index(field)
                    .map_err(tantivy_err)?
                    .total_num_tokens();
            }
            let entity_docs = match self.fields.doc_count_term() {
                Some(t) => searcher.doc_freq(&t).map_err(tantivy_err)?,
                None => searcher
                    .segment_readers()
                    .iter()
                    .map(|s| u64::from(s.max_doc()))
                    .sum(),
            };
            let avg_field_length = if entity_docs == 0 {
                0.0
            } else {
                (total_tokens as f64 / entity_docs as f64) as f32
            };
            Ok(FieldStats {
                name: field_name.to_owned(),
                total_tokens,
                entity_docs,
                avg_field_length,
            })
        }

        /// Returns the indexed field length (decoded from Tantivy's `fieldnorms`) of a
        /// committed entity document in `field_name`, or `None` if the entity is absent.
        pub fn entity_field_length(&self, id: &EntityId, field_name: &str) -> Result<Option<u32>> {
            let (_, field) = self.require_field(field_name)?;
            let Some(entity_key_field) = self.fields.entity_key else {
                return Err(EntityError::ReadOnlyFormat {
                    version: self.format_version,
                });
            };
            let searcher = self.reader.searcher();
            let key = id.encode_key();
            let q = TermQuery::new(
                Term::from_field_bytes(entity_key_field, &key),
                IndexRecordOption::Basic,
            );
            let top = searcher
                .search(&q, &TopDocs::with_limit(1).order_by_score())
                .map_err(tantivy_err)?;
            let Some((_, addr)) = top.into_iter().next() else {
                return Ok(None);
            };
            let seg = searcher.segment_reader(addr.segment_ord);
            let fn_reader = seg
                .fieldnorms_readers()
                .get_field(field)
                .map_err(tantivy_err)?;
            Ok(Some(fn_reader.map_or(0, |r| r.fieldnorm(addr.doc_id))))
        }

        /// Reads an entity's current field values (consulting staged uncommitted changes
        /// before falling back to the committed index).
        pub fn get_entity(&self, id: &EntityId) -> Result<Option<EntityDocument>> {
            let key = id.encode_key();
            if let Some(staged) = self.staging.get(&key) {
                return Ok(match staged {
                    StagedEntity::Upsert(doc) => Some(doc.clone()),
                    StagedEntity::Deleted => None,
                });
            }
            self.load_committed_entity(id, &key)
        }

        fn load_committed_entity(
            &self,
            id: &EntityId,
            key: &[u8],
        ) -> Result<Option<EntityDocument>> {
            let Some(entity_key_field) = self.fields.entity_key else {
                return Ok(None);
            };
            let searcher = self.reader.searcher();
            let q = TermQuery::new(
                Term::from_field_bytes(entity_key_field, key),
                IndexRecordOption::Basic,
            );
            let top = searcher
                .search(&q, &TopDocs::with_limit(1).order_by_score())
                .map_err(tantivy_err)?;
            let Some((_, addr)) = top.into_iter().next() else {
                return Ok(None);
            };
            let tdoc: TantivyDocument = searcher.doc(addr).map_err(tantivy_err)?;
            Ok(Some(self.extract_stored_entity(id.clone(), &tdoc)))
        }

        fn extract_stored_entity(&self, id: EntityId, tdoc: &TantivyDocument) -> EntityDocument {
            let mut doc = EntityDocument::new(id);
            for (fcfg, field) in &self.fields.text_fields {
                let vals: Vec<String> = tdoc
                    .get_all(*field)
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                if !vals.is_empty() {
                    doc.fields.insert(fcfg.name.clone(), vals);
                }
            }
            doc
        }

        fn require_writable(&self) -> Result<()> {
            if self.writer.is_none() {
                return Err(EntityError::ReadOnlyFormat {
                    version: self.format_version,
                });
            }
            Ok(())
        }

        fn require_field(&self, name: &str) -> Result<(&EntityFieldConfig, Field)> {
            self.fields
                .field_by_name(name)
                .ok_or_else(|| EntityError::UnknownField {
                    field: name.to_owned(),
                    configured: self.config.configured_names(),
                })
        }

        fn stage_entry(&mut self, key: Vec<u8>, entry: StagedEntity) -> Result<()> {
            let new_bytes = entry.estimated_bytes(key.len());
            let prev_bytes = self
                .staging
                .get(&key)
                .map_or(0, |old| old.estimated_bytes(key.len()));
            let next_total = self.staging_bytes.saturating_sub(prev_bytes) + new_bytes;
            if next_total > self.budgets.max_staging_bytes {
                return Err(EntityError::MemoryBudgetExceeded {
                    used_bytes: next_total,
                    limit_bytes: self.budgets.max_staging_bytes,
                });
            }
            self.staging.insert(key, entry);
            self.staging_bytes = next_total;
            Ok(())
        }

        /// Stages a full entity upsert (replaces all fields of `doc.id`).
        /// If `doc` has no non-empty field values, stages deletion of `doc.id`.
        pub fn upsert_entity(&mut self, mut doc: EntityDocument) -> Result<()> {
            self.require_writable()?;
            for name in doc.fields.keys() {
                self.require_field(name)?;
            }
            doc.fields.retain(|_, v| !v.is_empty());
            let key = doc.id.encode_key();
            if doc.fields.is_empty() {
                self.stage_entry(key, StagedEntity::Deleted)
            } else {
                self.stage_entry(key, StagedEntity::Upsert(doc))
            }
        }

        /// Incrementally replaces the values of a single `field` on entity `id` without
        /// modifying or corrupting any other fields of `id`.
        ///
        /// Passing an empty `values` vector removes that field (and deletes the entity if
        /// no other fields remain).
        pub fn set_field(&mut self, id: &EntityId, field: &str, values: Vec<String>) -> Result<()> {
            self.require_writable()?;
            self.require_field(field)?;
            let key = id.encode_key();
            let mut doc = self
                .get_entity(id)?
                .unwrap_or_else(|| EntityDocument::new(id.clone()));
            if values.is_empty() {
                doc.fields.remove(field);
            } else {
                doc.fields.insert(field.to_owned(), values);
            }
            if doc.is_empty() {
                self.stage_entry(key, StagedEntity::Deleted)
            } else {
                self.stage_entry(key, StagedEntity::Upsert(doc))
            }
        }

        /// Incrementally appends one value to `field` on entity `id`, preserving all
        /// existing values on `field` and all other fields.
        pub fn add_field_value(
            &mut self,
            id: &EntityId,
            field: &str,
            value: impl Into<String>,
        ) -> Result<()> {
            self.require_writable()?;
            self.require_field(field)?;
            let key = id.encode_key();
            let mut doc = self
                .get_entity(id)?
                .unwrap_or_else(|| EntityDocument::new(id.clone()));
            doc.add_value(field.to_owned(), value);
            self.stage_entry(key, StagedEntity::Upsert(doc))
        }

        /// Incrementally removes one matching occurrence of `value` from `field` on entity
        /// `id`, preserving all other values and fields. Returns `true` if a value was
        /// removed. Deletes the entity document if no fields remain.
        pub fn remove_field_value(
            &mut self,
            id: &EntityId,
            field: &str,
            value: &str,
        ) -> Result<bool> {
            self.require_writable()?;
            self.require_field(field)?;
            let key = id.encode_key();
            let Some(mut doc) = self.get_entity(id)? else {
                return Ok(false);
            };
            let removed = if let Some(vals) = doc.fields.get_mut(field) {
                if let Some(pos) = vals.iter().position(|v| v == value) {
                    vals.remove(pos);
                    if vals.is_empty() {
                        doc.fields.remove(field);
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !removed {
                return Ok(false);
            }
            if doc.is_empty() {
                self.stage_entry(key, StagedEntity::Deleted)?;
            } else {
                self.stage_entry(key, StagedEntity::Upsert(doc))?;
            }
            Ok(true)
        }

        /// Incrementally deletes all values of `field` on entity `id`, preserving other
        /// fields. Deletes the entity if no fields remain. Returns `true` if the field
        /// existed on `id`.
        pub fn delete_field(&mut self, id: &EntityId, field: &str) -> Result<bool> {
            self.require_writable()?;
            self.require_field(field)?;
            let key = id.encode_key();
            let Some(mut doc) = self.get_entity(id)? else {
                return Ok(false);
            };
            if doc.fields.remove(field).is_none() {
                return Ok(false);
            }
            if doc.is_empty() {
                self.stage_entry(key, StagedEntity::Deleted)?;
            } else {
                self.stage_entry(key, StagedEntity::Upsert(doc))?;
            }
            Ok(true)
        }

        /// Incrementally adds a literal value via its RDF predicate IRI, routing it to
        /// every configured field that maps `predicate`. Returns `true` if at least one
        /// field accepted the predicate.
        pub fn add_predicate_value(
            &mut self,
            id: &EntityId,
            predicate: &str,
            value: impl Into<String>,
        ) -> Result<bool> {
            self.require_writable()?;
            let target_fields: Vec<String> = self
                .config
                .fields_for_predicate(predicate)
                .map(|f| f.name.clone())
                .collect();
            if target_fields.is_empty() {
                return Ok(false);
            }
            let value = value.into();
            let key = id.encode_key();
            let mut doc = self
                .get_entity(id)?
                .unwrap_or_else(|| EntityDocument::new(id.clone()));
            for name in target_fields {
                doc.add_value(name, value.clone());
            }
            self.stage_entry(key, StagedEntity::Upsert(doc))?;
            Ok(true)
        }

        /// Incrementally removes a literal value via its RDF predicate IRI from every
        /// configured field that maps `predicate`. Returns `true` if any value was removed.
        pub fn remove_predicate_value(
            &mut self,
            id: &EntityId,
            predicate: &str,
            value: &str,
        ) -> Result<bool> {
            self.require_writable()?;
            let target_fields: Vec<String> = self
                .config
                .fields_for_predicate(predicate)
                .map(|f| f.name.clone())
                .collect();
            if target_fields.is_empty() {
                return Ok(false);
            }
            let key = id.encode_key();
            let Some(mut doc) = self.get_entity(id)? else {
                return Ok(false);
            };
            let mut removed_any = false;
            for name in target_fields {
                if let Some(vals) = doc.fields.get_mut(&name)
                    && let Some(pos) = vals.iter().position(|v| v == value)
                {
                    vals.remove(pos);
                    if vals.is_empty() {
                        doc.fields.remove(&name);
                    }
                    removed_any = true;
                }
            }
            if !removed_any {
                return Ok(false);
            }
            if doc.is_empty() {
                self.stage_entry(key, StagedEntity::Deleted)?;
            } else {
                self.stage_entry(key, StagedEntity::Upsert(doc))?;
            }
            Ok(true)
        }

        /// Stages deletion of the entire entity document `id`.
        pub fn delete_entity(&mut self, id: &EntityId) -> Result<()> {
            self.require_writable()?;
            let key = id.encode_key();
            self.stage_entry(key, StagedEntity::Deleted)
        }

        /// Streams complete [`EntityDocument`]s directly into the Tantivy writer without
        /// materializing the iterator or retaining documents in the staging overlay.
        ///
        /// Any previously staged mutations are flushed to the writer first. Call
        /// [`EntityIndex::commit`] to publish streamed documents to searchers.
        pub fn index_entities_streaming<I>(&mut self, docs: I) -> Result<usize>
        where
            I: IntoIterator<Item = EntityDocument>,
        {
            self.require_writable()?;
            self.flush_staging_to_writer()?;
            let mut count = 0usize;
            for mut doc in docs {
                for name in doc.fields.keys() {
                    self.require_field(name)?;
                }
                doc.fields.retain(|_, v| !v.is_empty());
                let key = doc.id.encode_key();
                let entity_key_field = self.fields.entity_key.expect("v3 entity_key");
                let writer = self.writer.as_mut().expect("writable");
                writer.delete_term(Term::from_field_bytes(entity_key_field, &key));
                if !doc.fields.is_empty() {
                    let tdoc = build_tantivy_doc(&self.fields, &self.config, &key, &doc);
                    writer.add_document(tdoc).map_err(tantivy_err)?;
                }
                count += 1;
            }
            Ok(count)
        }

        fn flush_staging_to_writer(&mut self) -> Result<()> {
            if self.staging.is_empty() {
                return Ok(());
            }
            let entity_key_field = self.fields.entity_key.expect("v3 entity_key");
            let staging = std::mem::take(&mut self.staging);
            self.staging_bytes = 0;
            let writer = self.writer.as_mut().expect("writable");
            for (key, entry) in staging {
                writer.delete_term(Term::from_field_bytes(entity_key_field, &key));
                if let StagedEntity::Upsert(doc) = entry {
                    let tdoc = build_tantivy_doc(&self.fields, &self.config, &key, &doc);
                    writer.add_document(tdoc).map_err(tantivy_err)?;
                }
            }
            Ok(())
        }

        /// Commits all staged and streamed writes, attaches the versioned payload, and
        /// reloads the reader so subsequent searches see the updates immediately.
        pub fn commit(&mut self) -> Result<u64> {
            self.require_writable()?;
            self.flush_staging_to_writer()?;
            let payload = v3_payload(&self.config);
            let writer = self.writer.as_mut().expect("writable");
            let mut prepared = writer.prepare_commit().map_err(tantivy_err)?;
            prepared.set_payload(&payload);
            let opstamp = prepared.commit().map_err(tantivy_err)?;
            self.reader.reload().map_err(tantivy_err)?;
            Ok(opstamp)
        }

        /// Discards all uncommitted staged and streamed writes.
        pub fn rollback(&mut self) -> Result<()> {
            self.require_writable()?;
            self.staging.clear();
            self.staging_bytes = 0;
            let writer = self.writer.as_mut().expect("writable");
            writer.rollback().map_err(tantivy_err)?;
            self.reader.reload().map_err(tantivy_err)?;
            Ok(())
        }

        /// Executes a ranked BM25F multi-field search and returns hits ordered by
        /// descending score (breaking ties by [`EntityId`]) with 1-based competition ranks.
        ///
        /// With `opts.limit == Some(k)`, uses Tantivy's bounded `TopDocs(k)` heap without
        /// materializing all matching documents. With `opts.limit == None`, enforces
        /// `opts.max_hits` (or `self.budgets.max_hits`) during collection.
        pub fn search(&self, query: &str, opts: &EntitySearchOptions) -> Result<Vec<EntityHit>> {
            let searcher = self.reader.searcher();
            let final_query = self.build_search_query(&searcher, query, opts)?;

            if opts.limit == Some(0) {
                return Ok(Vec::new());
            }

            let raw_hits: Vec<(Score, DocAddress)> = match opts.limit {
                Some(k) => searcher
                    .search(&final_query, &TopDocs::with_limit(k).order_by_score())
                    .map_err(tantivy_err)?,
                None => {
                    let max_hits = opts.max_hits.unwrap_or(self.budgets.max_hits);
                    if max_hits == 0 {
                        return Err(EntityError::InvalidConfig("max_hits must be > 0".into()));
                    }
                    let collector = BudgetedCollector { max_hits };
                    match searcher
                        .search(&final_query, &collector)
                        .map_err(tantivy_err)?
                    {
                        Ok(hits) => hits,
                        Err(limit) => return Err(EntityError::HitLimitExceeded { limit }),
                    }
                }
            };

            let mut hits = self.resolve_hits(&searcher, raw_hits, opts.include_fields)?;
            hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));

            let mut prev_score: Option<f32> = None;
            let mut rank = 0usize;
            for (idx, hit) in hits.iter_mut().enumerate() {
                if prev_score != Some(hit.score) {
                    rank = idx + 1;
                    prev_score = Some(hit.score);
                }
                hit.rank = rank;
            }
            Ok(hits)
        }

        /// Streams matching entities directly from segment scorers without materializing
        /// a hit vector (O(1) memory across arbitrarily many matches).
        ///
        /// Invokes `on_hit` for each matching entity with its BM25F score (`rank == 0`).
        /// Returning `Ok(false)` stops iteration immediately. Respects `opts.limit` and
        /// `opts.max_hits` (falling back to `self.budgets.max_hits`).
        pub fn stream_matches<F>(
            &self,
            query: &str,
            opts: &EntitySearchOptions,
            mut on_hit: F,
        ) -> Result<usize>
        where
            F: FnMut(EntityHit) -> Result<bool>,
        {
            let searcher = self.reader.searcher();
            let final_query = self.build_search_query(&searcher, query, opts)?;
            if opts.limit == Some(0) {
                return Ok(0);
            }
            let max_hits = opts.max_hits.unwrap_or(self.budgets.max_hits);
            let weight = final_query
                .weight(EnableScoring::enabled_from_searcher(&searcher))
                .map_err(tantivy_err)?;

            let mut emitted = 0usize;
            let mut s_buf = Vec::new();
            let mut g_buf = Vec::new();

            for (seg_ord, seg) in searcher.segment_readers().iter().enumerate() {
                let mut scorer = weight.scorer(seg, 1.0).map_err(tantivy_err)?;
                let alive = seg.alive_bitset();
                let (s_col, g_col) = if self.fields.use_fast_id_fields {
                    let sc = seg
                        .fast_fields()
                        .bytes(self.fields.subject_name)
                        .map_err(tantivy_err)?;
                    let gc: Option<BytesColumn> = seg
                        .fast_fields()
                        .str(self.fields.graph_name)
                        .map_err(tantivy_err)?
                        .map(Into::into);
                    (sc, gc)
                } else {
                    (None, None)
                };

                let mut doc = scorer.doc();
                while doc != TERMINATED {
                    if alive.is_none_or(|a| a.is_alive(doc)) {
                        if let Some(lim) = opts.limit {
                            if emitted >= lim {
                                return Ok(emitted);
                            }
                        } else if emitted >= max_hits {
                            return Err(EntityError::HitLimitExceeded { limit: max_hits });
                        }
                        let score = scorer.score();
                        let addr = DocAddress::new(seg_ord as SegmentOrdinal, doc);
                        let id = self.read_entity_id_streaming(
                            &searcher,
                            addr,
                            s_col.as_ref(),
                            g_col.as_ref(),
                            &mut s_buf,
                            &mut g_buf,
                        )?;
                        let fields = if opts.include_fields {
                            let tdoc: TantivyDocument = searcher.doc(addr).map_err(tantivy_err)?;
                            Some(self.extract_stored_entity(id.clone(), &tdoc).fields)
                        } else {
                            None
                        };
                        emitted += 1;
                        let keep_going = on_hit(EntityHit {
                            id,
                            score,
                            rank: 0,
                            fields,
                        })?;
                        if !keep_going {
                            return Ok(emitted);
                        }
                    }
                    doc = scorer.advance();
                }
            }
            Ok(emitted)
        }

        /// Returns Tantivy's BM25F score explanation for `id` against `query`, or `None`
        /// if `id` does not exist or does not match.
        pub fn explain(
            &self,
            query: &str,
            opts: &EntitySearchOptions,
            id: &EntityId,
        ) -> Result<Option<String>> {
            let Some(entity_key_field) = self.fields.entity_key else {
                return Ok(None);
            };
            let searcher = self.reader.searcher();
            let key = id.encode_key();
            let lookup = TermQuery::new(
                Term::from_field_bytes(entity_key_field, &key),
                IndexRecordOption::Basic,
            );
            let top = searcher
                .search(&lookup, &TopDocs::with_limit(1).order_by_score())
                .map_err(tantivy_err)?;
            let Some((_, addr)) = top.into_iter().next() else {
                return Ok(None);
            };
            let final_query = self.build_search_query(&searcher, query, opts)?;
            match final_query.explain(&searcher, addr) {
                Ok(exp) => Ok(Some(exp.to_pretty_json())),
                Err(_) => Ok(None),
            }
        }

        fn build_search_query(
            &self,
            searcher: &Searcher,
            query: &str,
            opts: &EntitySearchOptions,
        ) -> Result<Box<dyn Query>> {
            let active_fields = self.resolve_query_fields(opts.fields.as_deref())?;
            let mf_cfg = MultiFieldQueryConfig {
                fields: &active_fields,
                k1: self.config.bm25f.k1,
                doc_count_term: self.fields.doc_count_term(),
                present_field: self.fields.present,
            };
            let parsed =
                parse_multi_field(query, searcher, &mf_cfg).map_err(EntityError::QueryParse)?;

            let mut filters: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            if let Some(marker) = self.fields.doc_count_term() {
                filters.push((
                    Occur::Must,
                    Box::new(TermQuery::new(marker, IndexRecordOption::Basic)),
                ));
            }
            if let Some(subj) = &opts.subject {
                filters.push((
                    Occur::Must,
                    Box::new(TermQuery::new(
                        Term::from_field_bytes(self.fields.subject, subj.as_bytes()),
                        IndexRecordOption::Basic,
                    )),
                ));
            }
            match &opts.graph {
                GraphFilter::All => {}
                GraphFilter::Default => {
                    filters.push((
                        Occur::Must,
                        Box::new(TermQuery::new(
                            Term::from_field_text(self.fields.graph, DEFAULT_GRAPH_IRI),
                            IndexRecordOption::Basic,
                        )),
                    ));
                }
                GraphFilter::NamedOnly => {
                    filters.push((
                        Occur::MustNot,
                        Box::new(TermQuery::new(
                            Term::from_field_text(self.fields.graph, DEFAULT_GRAPH_IRI),
                            IndexRecordOption::Basic,
                        )),
                    ));
                }
                GraphFilter::Only(graphs) => {
                    let terms: Vec<Term> = graphs
                        .iter()
                        .map(|g| Term::from_field_text(self.fields.graph, g))
                        .collect();
                    filters.push((Occur::Must, Box::new(TermSetQuery::new(terms))));
                }
            }

            if filters.is_empty() {
                return Ok(parsed.query);
            }
            let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::with_capacity(1 + filters.len());
            clauses.push((Occur::Must, parsed.query));
            for (occur, f) in filters {
                let unscored: Box<dyn Query> = match occur {
                    Occur::Must => Box::new(ConstScoreQuery::new(f, 0.0)),
                    _ => f,
                };
                clauses.push((occur, unscored));
            }
            Ok(Box::new(BooleanQuery::new(clauses)))
        }

        fn resolve_query_fields(&self, filter: Option<&[String]>) -> Result<Vec<QueryField>> {
            let mut out = Vec::new();
            match filter {
                None => {
                    for (cfg, field) in &self.fields.text_fields {
                        out.push(QueryField {
                            name: cfg.name.clone(),
                            field: *field,
                            analyzer: cfg.analyzer,
                            boost: cfg.boost,
                            b: cfg.effective_b(self.config.bm25f),
                        });
                    }
                }
                Some(names) => {
                    if names.is_empty() {
                        return Err(EntityError::InvalidConfig(
                            "explicit field filter must not be empty".into(),
                        ));
                    }
                    let mut seen = BTreeSet::new();
                    for name in names {
                        let (cfg, field) = self.require_field(name)?;
                        if seen.insert(name.as_str()) {
                            out.push(QueryField {
                                name: cfg.name.clone(),
                                field,
                                analyzer: cfg.analyzer,
                                boost: cfg.boost,
                                b: cfg.effective_b(self.config.bm25f),
                            });
                        }
                    }
                }
            }
            Ok(out)
        }

        fn read_entity_id_streaming(
            &self,
            searcher: &Searcher,
            addr: DocAddress,
            s_col: Option<&BytesColumn>,
            g_col: Option<&BytesColumn>,
            s_buf: &mut Vec<u8>,
            g_buf: &mut Vec<u8>,
        ) -> Result<EntityId> {
            if let (Some(sc), Some(gc)) = (s_col, g_col) {
                s_buf.clear();
                g_buf.clear();
                if let Some(ord) = sc.term_ords(addr.doc_id).next() {
                    sc.ord_to_bytes(ord, s_buf)?;
                }
                if let Some(ord) = gc.term_ords(addr.doc_id).next() {
                    gc.ord_to_bytes(ord, g_buf)?;
                }
                let subject = String::from_utf8_lossy(s_buf).into_owned();
                let graph = if g_buf.is_empty() {
                    DEFAULT_GRAPH_IRI.to_owned()
                } else {
                    String::from_utf8_lossy(g_buf).into_owned()
                };
                return Ok(EntityId { subject, graph });
            }
            // Fallback for legacy format v1 indexes where `s` and `g` are stored-only.
            let tdoc: TantivyDocument = searcher.doc(addr).map_err(tantivy_err)?;
            let subject = tdoc
                .get_first(self.fields.subject)
                .and_then(|v| {
                    v.as_bytes()
                        .map(|b| String::from_utf8_lossy(b).into_owned())
                        .or_else(|| v.as_str().map(str::to_owned))
                })
                .unwrap_or_default();
            let graph = tdoc
                .get_first(self.fields.graph)
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| DEFAULT_GRAPH_IRI.to_owned());
            Ok(EntityId { subject, graph })
        }

        fn resolve_hits(
            &self,
            searcher: &Searcher,
            raw_hits: Vec<(Score, DocAddress)>,
            include_fields: bool,
        ) -> Result<Vec<EntityHit>> {
            if raw_hits.is_empty() {
                return Ok(Vec::new());
            }
            let mut out = Vec::with_capacity(raw_hits.len());
            let mut s_buf = Vec::new();
            let mut g_buf = Vec::new();
            // Cache per-segment fast-field column handles so each segment opens once.
            let mut seg_cols: FxHashMap<
                SegmentOrdinal,
                (Option<BytesColumn>, Option<BytesColumn>),
            > = FxHashMap::default();

            for (score, addr) in raw_hits {
                let (s_col, g_col) = match seg_cols.entry(addr.segment_ord) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        if self.fields.use_fast_id_fields {
                            let seg = searcher.segment_reader(addr.segment_ord);
                            let sc = seg
                                .fast_fields()
                                .bytes(self.fields.subject_name)
                                .map_err(tantivy_err)?;
                            let gc = seg
                                .fast_fields()
                                .str(self.fields.graph_name)
                                .map_err(tantivy_err)?
                                .map(Into::into);
                            e.insert((sc, gc))
                        } else {
                            e.insert((None, None))
                        }
                    }
                };
                let id = self.read_entity_id_streaming(
                    searcher,
                    addr,
                    s_col.as_ref(),
                    g_col.as_ref(),
                    &mut s_buf,
                    &mut g_buf,
                )?;
                let fields = if include_fields {
                    let tdoc: TantivyDocument = searcher.doc(addr).map_err(tantivy_err)?;
                    Some(self.extract_stored_entity(id.clone(), &tdoc).fields)
                } else {
                    None
                };
                out.push(EntityHit {
                    id,
                    score,
                    rank: 0,
                    fields,
                });
            }
            Ok(out)
        }
    }

    fn v3_payload(config: &EntityConfig) -> String {
        format!(
            "{{\"format\":{ENTITY_FORMAT_VERSION},\"kind\":\"entity\",\"fields\":{}}}",
            config.fields.len()
        )
    }

    fn build_tantivy_doc(
        fields: &SchemaFields,
        config: &EntityConfig,
        key: &[u8],
        doc: &EntityDocument,
    ) -> TantivyDocument {
        let mut tdoc = TantivyDocument::default();
        if let Some(dk) = fields.doc_kind {
            tdoc.add_text(dk, DOC_KIND_ENTITY);
        }
        if let Some(ek) = fields.entity_key {
            tdoc.add_bytes(ek, key);
        }
        tdoc.add_bytes(fields.subject, doc.id.subject.as_bytes());
        tdoc.add_text(fields.graph, &doc.id.graph);

        for (fcfg, field) in &fields.text_fields {
            if let Some(vals) = doc.fields.get(&fcfg.name) {
                let mut added_any = false;
                for v in vals {
                    if !v.is_empty() {
                        let truncated = truncate_utf8(v, config.max_text_bytes);
                        tdoc.add_text(*field, truncated);
                        added_any = true;
                    }
                }
                if added_any && let Some(present) = fields.present {
                    tdoc.add_text(present, &fcfg.name);
                }
            }
        }
        tdoc
    }

    /// Tantivy collector enforcing `max_hits` strictly during streaming collection so an
    /// unbounded query never allocates past `max_hits`.
    struct BudgetedCollector {
        max_hits: usize,
    }

    struct BudgetedSegmentCollector {
        segment_ord: SegmentOrdinal,
        max_hits: usize,
        hits: Vec<(Score, DocAddress)>,
        overflowed: bool,
    }

    impl Collector for BudgetedCollector {
        type Fruit = std::result::Result<Vec<(Score, DocAddress)>, usize>;
        type Child = BudgetedSegmentCollector;

        fn for_segment(
            &self,
            segment_local_id: SegmentOrdinal,
            _segment: &SegmentReader,
        ) -> tantivy::Result<Self::Child> {
            Ok(BudgetedSegmentCollector {
                segment_ord: segment_local_id,
                max_hits: self.max_hits,
                hits: Vec::new(),
                overflowed: false,
            })
        }

        fn requires_scoring(&self) -> bool {
            true
        }

        fn merge_fruits(&self, segment_fruits: Vec<Self::Fruit>) -> tantivy::Result<Self::Fruit> {
            let mut total = 0usize;
            for fruit in &segment_fruits {
                match fruit {
                    Ok(v) => {
                        total = total.saturating_add(v.len());
                        if total > self.max_hits {
                            return Ok(Err(self.max_hits));
                        }
                    }
                    Err(lim) => return Ok(Err(*lim)),
                }
            }
            let mut all = Vec::with_capacity(total);
            for fruit in segment_fruits {
                all.extend(fruit.unwrap());
            }
            Ok(Ok(all))
        }
    }

    impl SegmentCollector for BudgetedSegmentCollector {
        type Fruit = std::result::Result<Vec<(Score, DocAddress)>, usize>;

        fn collect(&mut self, doc: DocId, score: Score) {
            if self.overflowed {
                return;
            }
            if self.hits.len() >= self.max_hits {
                self.overflowed = true;
                self.hits.clear();
                return;
            }
            self.hits
                .push((score, DocAddress::new(self.segment_ord, doc)));
        }

        fn harvest(self) -> Self::Fruit {
            if self.overflowed {
                Err(self.max_hits)
            } else {
                Ok(self.hits)
            }
        }
    }
}

#[cfg(feature = "text")]
pub use index_impl::EntityIndex;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_entity_config_and_budgets() {
        let valid = EntityConfig::new(vec![
            EntityFieldConfig::new("title", ["http://www.w3.org/2000/01/rdf-schema#label"])
                .with_analyzer(Analyzer::EnglishLucene)
                .with_boost(2.5)
                .with_b(0.5),
            EntityFieldConfig::new("body", ["http://schema.org/description"]).with_boost(1.0),
        ]);
        assert!(valid.validate().is_ok());

        // Empty fields
        assert!(EntityConfig::new(vec![]).validate().is_err());

        // Duplicate field names
        let dup = EntityConfig::new(vec![
            EntityFieldConfig::new("title", ["p1"]),
            EntityFieldConfig::new("title", ["p2"]),
        ]);
        assert!(dup.validate().is_err());

        // Reserved and malformed field names
        for bad in ["", "1abc", "_s", "key", "a:b", "a b"] {
            let cfg = EntityConfig::new(vec![EntityFieldConfig::new(bad, ["p1"])]);
            assert!(cfg.validate().is_err(), "expected {bad:?} to be rejected");
        }

        // Invalid boosts and BM25F parameters
        for bad_boost in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            let cfg = EntityConfig::new(vec![
                EntityFieldConfig::new("title", ["p1"]).with_boost(bad_boost),
            ]);
            assert!(cfg.validate().is_err());
        }
        for bad_b in [-0.1, 1.1, f32::NAN] {
            let cfg =
                EntityConfig::new(vec![EntityFieldConfig::new("title", ["p1"]).with_b(bad_b)]);
            assert!(cfg.validate().is_err());
        }
        assert!(
            EntityConfig::single_field(None)
                .with_bm25f(Bm25fParams { k1: -0.1, b: 0.75 })
                .validate()
                .is_err()
        );
        assert!(
            EntityConfig::single_field(None)
                .with_max_text_bytes(0)
                .validate()
                .is_err()
        );

        // Budgets
        assert!(EntityMemoryBudget::default().validate().is_ok());
        assert!(
            EntityMemoryBudget {
                writer_heap_bytes: MIN_WRITER_HEAP_BYTES - 1,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            EntityMemoryBudget {
                max_hits: 0,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn meta_round_trip_and_version_refusal() {
        let cfg = EntityConfig::new(vec![
            EntityFieldConfig::new("name", ["http://www.w3.org/2000/01/rdf-schema#label"])
                .with_analyzer(Analyzer::EnglishLucene)
                .with_boost(3.0)
                .with_b(0.6),
            EntityFieldConfig::new(
                "body",
                [
                    "http://schema.org/description",
                    "http://purl.org/dc/terms/abstract",
                ],
            )
            .with_boost(1.25),
        ])
        .with_bm25f(Bm25fParams { k1: 1.5, b: 0.7 })
        .with_max_text_bytes(65_536);

        let bytes = encode_meta(ENTITY_FORMAT_VERSION, &cfg).unwrap();
        let (ver, decoded) = decode_meta(&bytes).unwrap();
        assert_eq!(ver, ENTITY_FORMAT_VERSION);
        assert_eq!(decoded, cfg);

        // Legacy v1 and v2 round-trip
        for legacy_ver in [LEGACY_FORMAT_VERSION_V1, LEGACY_FORMAT_VERSION_V2] {
            let single =
                EntityConfig::single_field(Some(Analyzer::FrenchLight)).with_max_text_bytes(1024);
            let b = encode_meta(legacy_ver, &single).unwrap();
            let (v, dec) = decode_meta(&b).unwrap();
            assert_eq!(v, legacy_ver);
            assert_eq!(dec, single);
        }

        // Unknown versions are refused cleanly with UnsupportedFormatVersion
        for unknown in [0u32, 4, 99, u32::MAX] {
            assert!(matches!(
                encode_meta(unknown, &cfg),
                Err(EntityError::UnsupportedFormatVersion { found, .. }) if found == unknown
            ));
            let mut fake = Vec::new();
            fake.extend_from_slice(META_MAGIC);
            fake.extend_from_slice(&unknown.to_le_bytes());
            fake.extend_from_slice(&[0u8; 8]);
            let sum = crc32(&fake);
            fake.extend_from_slice(&sum.to_le_bytes());
            assert!(matches!(
                decode_meta(&fake),
                Err(EntityError::UnsupportedFormatVersion { found, .. }) if found == unknown
            ));
        }

        // Corruption detection: bad magic, flipped byte, truncated, trailing byte
        let mut bad_magic = bytes.clone();
        bad_magic[0] = b'X';
        assert!(matches!(
            decode_meta(&bad_magic),
            Err(EntityError::CorruptMetadata(_))
        ));

        let mut flipped = bytes.clone();
        flipped[16] ^= 0xFF;
        assert!(matches!(
            decode_meta(&flipped),
            Err(EntityError::CorruptMetadata(_))
        ));

        assert!(matches!(
            decode_meta(&bytes[..10]),
            Err(EntityError::CorruptMetadata(_))
        ));

        let mut trailing = bytes[..bytes.len() - 4].to_vec();
        trailing.push(0);
        let sum = crc32(&trailing);
        trailing.extend_from_slice(&sum.to_le_bytes());
        assert!(matches!(
            decode_meta(&trailing),
            Err(EntityError::CorruptMetadata(_))
        ));
    }

    #[test]
    fn routes_predicates_and_parses_payload_format() {
        let cfg = EntityConfig::new(vec![
            EntityFieldConfig::new("exact", ["rdfs:label"]),
            EntityFieldConfig::new("stemmed", ["rdfs:label", "skos:altLabel"])
                .with_analyzer(Analyzer::EnglishLucene),
        ]);
        let doc = EntityDocument::from_predicate_values(
            EntityId::new("ex:item"),
            &cfg,
            [
                ("rdfs:label", "Running Fox"),
                ("skos:altLabel", "Swift Fox"),
                ("ex:ignored", "Unindexed"),
            ],
        );
        assert_eq!(doc.fields["exact"], vec!["Running Fox"]);
        assert_eq!(doc.fields["stemmed"], vec!["Running Fox", "Swift Fox"]);
        assert!(!doc.fields.contains_key("ex:ignored"));

        assert_eq!(parse_payload_format(r#"{"format":2,"seq":42}"#), Some(2));
        assert_eq!(
            parse_payload_format(r#"{"seq":1, "format" : 99}"#),
            Some(99)
        );
        assert_eq!(parse_payload_format(r#"{"seq":1}"#), None);
    }
}

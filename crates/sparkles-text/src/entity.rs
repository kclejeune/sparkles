//! Multi-field full-text entity documents, BM25F search, incremental single-field
//! updates, and versioned on-disk persistence (F03 Roadmap item 35).
//!
//! Each entity is identified by `(subject, graph)` ([`EntityId`]) and indexed as a single
//! Tantivy document with one analyzed text field per configured [`EntityFieldConfig`].
//! Each field maintains its own analyzer, token stream, field length (`fieldnorms`), and
//! BM25F weight/normalization parameters. Lossless original field values are stored in an
//! internal binary payload (`_raw_fields`) so incremental single-field removals match
//! exact original literals even when indexed text was truncated to `max_text_bytes` or
//! contains empty strings.
//!
//! ## On-disk format versioning & legacy compatibility
//!
//! Multi-field entity indexes write format version [`ENTITY_FORMAT_VERSION`] (`3`) to a
//! checksummed binary manifest (`entity.meta`, including pinned dictionary fingerprints)
//! alongside the Tantivy directory and record `{"format":3,...}` in the Tantivy commit
//! payload. Readers also open legacy single-field indexes (format versions `1` and `2`,
//! matching F03's per-quad schemas and Sparkles vocabulary term-key encodings) in
//! read-only compatibility mode, and refuse any unknown, out-of-range, or malformed
//! format version cleanly. Note that legacy v1/v2 indexes have quad/literal granularity
//! (one document per matching literal rather than one merged document per entity).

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
/// Maximum accepted field boost weight (guards against numerical overflow).
pub const MAX_FIELD_BOOST: f32 = 1.0e6;
/// Maximum accepted BM25F `k1` saturation parameter.
pub const MAX_BM25F_K1: f32 = 1.0e6;
/// Default Tantivy writer arena budget (32 MiB, matching F03 §4.5).
pub const DEFAULT_WRITER_HEAP_BYTES: usize = 32 * 1024 * 1024;
/// Minimum Tantivy writer arena budget accepted by Tantivy's indexer.
pub const MIN_WRITER_HEAP_BYTES: usize = 15_000_000;
/// Default byte budget for uncommitted staged entity mutations.
pub const DEFAULT_MAX_STAGING_BYTES: usize = 16 * 1024 * 1024;
/// Default cap on uncommitted delete operations queued in the Tantivy writer.
pub const DEFAULT_MAX_PENDING_DELETES: usize = 16_384;
/// Default hit cap for searches without an explicit `limit` (or with `limit > max_hits`).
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
    "_raw_fields",
    // Lucene boolean/range keywords cannot be lexed as unescaped field names before `:`
    "AND",
    "OR",
    "NOT",
    "TO",
];

/// Errors returned by multi-field entity configuration, indexing, persistence, and search.
#[derive(Debug, thiserror::Error)]
pub enum EntityError {
    #[error("invalid entity index configuration: {0}")]
    InvalidConfig(String),
    #[error(
        "unknown entity field '{field}' (configured: {})",
        configured.join(", ")
    )]
    UnknownField {
        field: String,
        configured: Vec<String>,
    },
    #[error("entity query parse error: {0}")]
    QueryParse(String),
    #[error("unsupported entity index format version {found} (supported versions: {supported:?})")]
    UnsupportedFormatVersion {
        found: u64,
        supported: &'static [u32],
    },
    #[error("corrupt entity index metadata: {0}")]
    CorruptMetadata(String),
    #[error(
        "installed dictionary for analyzer '{analyzer}' changed (recorded {recorded}, installed {installed}); rebuild required"
    )]
    DictionaryChanged {
        analyzer: String,
        recorded: String,
        installed: String,
    },
    #[error("invalid pending write state: {0}")]
    InvalidState(String),
    #[error("entity memory budget exceeded ({used_bytes} > limit {limit_bytes})")]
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
    /// Term-frequency saturation parameter `0.0 <= k1 <= MAX_BM25F_K1` (default `1.2`).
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
        if !self.k1.is_finite() || self.k1 < 0.0 || self.k1 > MAX_BM25F_K1 {
            return Err(EntityError::InvalidConfig(format!(
                "bm25f.k1 must be finite and in 0.0..={MAX_BM25F_K1}, got {}",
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
    /// BM25F field boost weight `0.0 < w_f <= MAX_FIELD_BOOST` (default `1.0`).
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
    /// Maximum UTF-8 bytes analyzed per field value (truncated on a char boundary;
    /// lossless original values remain stored for exact incremental removal).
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
            if !f.boost.is_finite() || f.boost <= 0.0 || f.boost > MAX_FIELD_BOOST {
                return Err(EntityError::InvalidConfig(format!(
                    "field {:?}: boost must be finite and in (0.0, {MAX_FIELD_BOOST}], got {}",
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
            "entity field name {name:?} is reserved"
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
    /// Maximum uncommitted delete operations queued in the Tantivy writer (default 16,384).
    pub max_pending_deletes: usize,
    /// Maximum hits collected by an unlimited search (or a search with `limit > max_hits`)
    /// before returning [`EntityError::HitLimitExceeded`].
    pub max_hits: usize,
}

impl Default for EntityMemoryBudget {
    fn default() -> Self {
        Self {
            writer_heap_bytes: DEFAULT_WRITER_HEAP_BYTES,
            max_staging_bytes: DEFAULT_MAX_STAGING_BYTES,
            max_pending_deletes: DEFAULT_MAX_PENDING_DELETES,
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
        if self.max_pending_deletes == 0 {
            return Err(EntityError::InvalidConfig(
                "max_pending_deletes must be > 0".into(),
            ));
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
    /// Field name -> list of literal text values (may include empty strings `""`).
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
    /// Restrict the search to the bound subjects of a join before enforcing the hit cap.
    pub subjects: Option<Vec<String>>,
    /// Top-`k` hit cap (`None` or a limit greater than `max_hits` enforces `max_hits`
    /// and returns [`EntityError::HitLimitExceeded`] on overflow).
    pub limit: Option<usize>,
    /// Override for unlimited search hit cap (defaults to index [`EntityMemoryBudget::max_hits`]).
    pub max_hits: Option<usize>,
    /// Load lossless stored per-field text values into each [`EntityHit`] (default `false`,
    /// reading fast fields only with zero doc-store decompression).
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

/// One ranked entity search result (or one matching literal hit on a legacy v1/v2 index).
#[derive(Clone, Debug, PartialEq)]
pub struct EntityHit {
    pub id: EntityId,
    pub score: f32,
    /// 1-based competition rank (equal scores share a rank; `0` for unordered streaming hits).
    pub rank: usize,
    /// Lossless stored field values when [`EntitySearchOptions::include_fields`] is `true`.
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

/// Encodes `entity.meta` bytes for a supported format version (`1`, `2`, or `3`) with no
/// pinned dictionary fingerprints.
pub fn encode_meta(version: u32, config: &EntityConfig) -> Result<Vec<u8>> {
    encode_meta_with_dictionaries(version, config, &BTreeMap::new())
}

/// Encodes `entity.meta` bytes including pinned dictionary fingerprints (format version 3).
pub fn encode_meta_with_dictionaries(
    version: u32,
    config: &EntityConfig,
    dictionaries: &BTreeMap<String, String>,
) -> Result<Vec<u8>> {
    if !SUPPORTED_FORMAT_VERSIONS.contains(&version) {
        return Err(EntityError::UnsupportedFormatVersion {
            found: u64::from(version),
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
            let dcount = u32::try_from(dictionaries.len())
                .map_err(|_| EntityError::InvalidConfig("too many dictionaries".into()))?;
            out.extend_from_slice(&dcount.to_le_bytes());
            for (name, fp) in dictionaries {
                push_str(&mut out, name)?;
                push_str(&mut out, fp)?;
            }
        }
        _ => unreachable!(),
    }

    let sum = crc32(&out);
    out.extend_from_slice(&sum.to_le_bytes());
    Ok(out)
}

/// Decodes and validates `entity.meta` bytes, returning `(format_version, config)`.
pub fn decode_meta(bytes: &[u8]) -> Result<(u32, EntityConfig)> {
    let (ver, cfg, _) = decode_meta_with_dictionaries(bytes)?;
    Ok((ver, cfg))
}

/// Decodes and validates `entity.meta` bytes including any pinned dictionary fingerprints.
pub fn decode_meta_with_dictionaries(
    bytes: &[u8],
) -> Result<(u32, EntityConfig, BTreeMap<String, String>)> {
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
            found: u64::from(version),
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
    let mut dictionaries = BTreeMap::new();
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
            let dcount = cur.read_u32()? as usize;
            for _ in 0..dcount {
                let name = cur.read_str()?;
                let fp = cur.read_str()?;
                dictionaries.insert(name, fp);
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
    Ok((version, config, dictionaries))
}

// -------------------------------------------------- structural JSON payload parser --

/// Result of structurally parsing a Tantivy commit payload's top-level `"format"` field.
#[derive(Debug, PartialEq, Eq)]
#[cfg(any(feature = "text", test))]
pub(crate) enum PayloadFormat {
    /// No payload was present, or the JSON object had no top-level `"format"` field.
    Absent,
    /// Top-level `"format"` was a valid non-negative integer fitting in `u32`.
    Version(u32),
    /// Top-level `"format"` was a valid non-negative integer exceeding `u32::MAX`.
    OutOfRange(String),
    /// Payload was not valid JSON or `"format"` was malformed / duplicated / non-integer.
    Malformed(String),
}

/// Structurally parses the top-level `"format"` member of a JSON commit payload without
/// failing open on malformed JSON, nested keys, negative numbers, or integers wider than
/// `u32::MAX`.
#[cfg(any(feature = "text", test))]
pub(crate) fn parse_payload_format(payload: &str) -> PayloadFormat {
    struct Json<'a> {
        bytes: &'a [u8],
        pos: usize,
    }

    impl<'a> Json<'a> {
        fn skip_ws(&mut self) {
            while let Some(&b) = self.bytes.get(self.pos) {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        fn peek(&self) -> Option<u8> {
            self.bytes.get(self.pos).copied()
        }

        fn expect(&mut self, ch: u8) -> std::result::Result<(), String> {
            if self.peek() == Some(ch) {
                self.pos += 1;
                Ok(())
            } else {
                Err(format!("expected '{}' at byte {}", ch as char, self.pos))
            }
        }

        fn parse_string(&mut self) -> std::result::Result<String, String> {
            self.expect(b'"')?;
            let mut out = String::new();
            while let Some(&b) = self.bytes.get(self.pos) {
                self.pos += 1;
                match b {
                    b'"' => return Ok(out),
                    b'\\' => {
                        let Some(&esc) = self.bytes.get(self.pos) else {
                            return Err("unterminated escape in JSON string".into());
                        };
                        self.pos += 1;
                        match esc {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'/' => out.push('/'),
                            b'b' => out.push('\u{0008}'),
                            b'f' => out.push('\u{000C}'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => {
                                if self.pos + 4 > self.bytes.len() {
                                    return Err("truncated \\u escape".into());
                                }
                                let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
                                    .map_err(|_| "invalid \\u escape".to_owned())?;
                                let code = u32::from_str_radix(hex, 16)
                                    .map_err(|_| "invalid hex in \\u escape".to_owned())?;
                                self.pos += 4;
                                if let Some(c) = char::from_u32(code) {
                                    out.push(c);
                                } else {
                                    out.push('\u{FFFD}');
                                }
                            }
                            _ => return Err(format!("invalid escape '\\{}'", esc as char)),
                        }
                    }
                    0x00..=0x1F => return Err("unescaped control character in JSON string".into()),
                    _ => {
                        // Back up one byte and decode full UTF-8 char
                        let start = self.pos - 1;
                        let rest = std::str::from_utf8(&self.bytes[start..])
                            .map_err(|_| "invalid UTF-8 in JSON string".to_owned())?;
                        let ch = rest.chars().next().unwrap();
                        out.push(ch);
                        self.pos = start + ch.len_utf8();
                    }
                }
            }
            Err("unterminated JSON string".into())
        }

        fn parse_number_token(&mut self) -> std::result::Result<&'a str, String> {
            let start = self.pos;
            if self.peek() == Some(b'-') {
                self.pos += 1;
            }
            match self.peek() {
                Some(b'0') => self.pos += 1,
                Some(b'1'..=b'9') => {
                    self.pos += 1;
                    while matches!(self.peek(), Some(b'0'..=b'9')) {
                        self.pos += 1;
                    }
                }
                _ => return Err(format!("invalid JSON number at byte {start}")),
            }
            if self.peek() == Some(b'.') {
                self.pos += 1;
                let frac_start = self.pos;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
                if self.pos == frac_start {
                    return Err("missing digits after decimal point".into());
                }
            }
            if matches!(self.peek(), Some(b'e' | b'E')) {
                self.pos += 1;
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    self.pos += 1;
                }
                let exp_start = self.pos;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
                if self.pos == exp_start {
                    return Err("missing exponent digits".into());
                }
            }
            Ok(std::str::from_utf8(&self.bytes[start..self.pos]).unwrap())
        }

        fn skip_value(&mut self, depth: usize) -> std::result::Result<(), String> {
            if depth > 64 {
                return Err("JSON nesting depth exceeded".into());
            }
            self.skip_ws();
            match self.peek() {
                Some(b'"') => {
                    self.parse_string()?;
                    Ok(())
                }
                Some(b'{') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        return Ok(());
                    }
                    loop {
                        self.skip_ws();
                        self.parse_string()?;
                        self.skip_ws();
                        self.expect(b':')?;
                        self.skip_value(depth + 1)?;
                        self.skip_ws();
                        match self.peek() {
                            Some(b',') => self.pos += 1,
                            Some(b'}') => {
                                self.pos += 1;
                                return Ok(());
                            }
                            _ => return Err("expected ',' or '}' in JSON object".into()),
                        }
                    }
                }
                Some(b'[') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        return Ok(());
                    }
                    loop {
                        self.skip_value(depth + 1)?;
                        self.skip_ws();
                        match self.peek() {
                            Some(b',') => self.pos += 1,
                            Some(b']') => {
                                self.pos += 1;
                                return Ok(());
                            }
                            _ => return Err("expected ',' or ']' in JSON array".into()),
                        }
                    }
                }
                Some(b't') if self.bytes[self.pos..].starts_with(b"true") => {
                    self.pos += 4;
                    Ok(())
                }
                Some(b'f') if self.bytes[self.pos..].starts_with(b"false") => {
                    self.pos += 5;
                    Ok(())
                }
                Some(b'n') if self.bytes[self.pos..].starts_with(b"null") => {
                    self.pos += 4;
                    Ok(())
                }
                Some(b'-' | b'0'..=b'9') => {
                    self.parse_number_token()?;
                    Ok(())
                }
                _ => Err(format!("unexpected token at byte {}", self.pos)),
            }
        }
    }

    let mut j = Json {
        bytes: payload.as_bytes(),
        pos: 0,
    };
    j.skip_ws();
    if let Err(e) = j.expect(b'{') {
        return PayloadFormat::Malformed(format!("commit payload is not a JSON object: {e}"));
    }
    j.skip_ws();
    let mut found: Option<PayloadFormat> = None;
    if j.peek() != Some(b'}') {
        loop {
            j.skip_ws();
            let key = match j.parse_string() {
                Ok(k) => k,
                Err(e) => return PayloadFormat::Malformed(e),
            };
            j.skip_ws();
            if let Err(e) = j.expect(b':') {
                return PayloadFormat::Malformed(e);
            }
            j.skip_ws();
            if key == "format" {
                if found.is_some() {
                    return PayloadFormat::Malformed(
                        "duplicate top-level 'format' field in commit payload".into(),
                    );
                }
                let raw = match j.parse_number_token() {
                    Ok(n) => n,
                    Err(_) => {
                        return PayloadFormat::Malformed(
                            "commit payload 'format' must be a non-negative integer".into(),
                        );
                    }
                };
                if !raw.bytes().all(|b| b.is_ascii_digit()) {
                    return PayloadFormat::Malformed(format!(
                        "commit payload 'format' must be a non-negative integer, got {raw:?}"
                    ));
                }
                found = Some(match raw.parse::<u32>() {
                    Ok(v) => PayloadFormat::Version(v),
                    Err(_) => PayloadFormat::OutOfRange(raw.to_owned()),
                });
            } else if let Err(e) = j.skip_value(1) {
                return PayloadFormat::Malformed(e);
            }
            j.skip_ws();
            match j.peek() {
                Some(b',') => j.pos += 1,
                Some(b'}') => break,
                _ => {
                    return PayloadFormat::Malformed(
                        "expected ',' or '}' in commit payload JSON".into(),
                    );
                }
            }
        }
    }
    j.pos += 1; // consume '}'
    j.skip_ws();
    if j.pos != j.bytes.len() {
        return PayloadFormat::Malformed("trailing bytes after commit payload JSON object".into());
    }
    found.unwrap_or(PayloadFormat::Absent)
}

// -------------------------------------------------- lossless raw fields encoding --

#[cfg(any(feature = "text", test))]
fn encode_raw_fields(fields: &BTreeMap<String, Vec<String>>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for (name, vals) in fields {
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&(vals.len() as u32).to_le_bytes());
        for v in vals {
            out.extend_from_slice(&(v.len() as u32).to_le_bytes());
            out.extend_from_slice(v.as_bytes());
        }
    }
    out
}

#[cfg(any(feature = "text", test))]
fn decode_raw_fields(bytes: &[u8]) -> Result<BTreeMap<String, Vec<String>>> {
    let mut cur = Cursor::new(bytes);
    let field_count = cur.read_u32()? as usize;
    let mut out = BTreeMap::new();
    for _ in 0..field_count {
        let name = cur.read_str()?;
        let val_count = cur.read_u32()? as usize;
        let mut vals = Vec::with_capacity(val_count.min(1024));
        for _ in 0..val_count {
            vals.push(cur.read_str()?);
        }
        out.insert(name, vals);
    }
    if cur.pos != cur.buf.len() {
        return Err(EntityError::CorruptMetadata(
            "unexpected trailing bytes in stored entity fields".into(),
        ));
    }
    Ok(out)
}

// -------------------------------------------------- legacy F03 subject key codec --

#[cfg(any(feature = "text", test))]
const RAW_KEY_PREFIX: &str = "urn:x-sparkles:rawkey:";

#[cfg(any(feature = "text", test))]
fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

#[cfg(any(feature = "text", test))]
fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    let (chunks, rem) = bytes.as_chunks::<2>();
    if !rem.is_empty() {
        return None;
    }
    for &[hi_b, lo_b] in chunks {
        let hi = (hi_b as char).to_digit(16)?;
        let lo = (lo_b as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

/// Decodes a legacy F03 v1/v2 `s` term key losslessly:
/// * `b"<" + utf8_iri` -> `utf8_iri`
/// * `b"_" + u64_be` (9 bytes) -> `_:b<hex>` (matching Sparkles' canonical blank-node label)
/// * valid plain UTF-8 bytes -> as-is
/// * any other binary key -> `urn:x-sparkles:rawkey:<hex>` (zero lossy UTF-8 collapse)
#[cfg(any(feature = "text", test))]
pub(crate) fn decode_legacy_subject_key(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(b"<")
        && let Ok(iri) = std::str::from_utf8(rest)
    {
        return iri.to_owned();
    }
    if bytes.len() == 9 && bytes[0] == b'_' {
        let id = u64::from_be_bytes(bytes[1..9].try_into().unwrap());
        return format!("_:b{id:x}");
    }
    if let Ok(plain) = std::str::from_utf8(bytes) {
        return plain.to_owned();
    }
    format!("{RAW_KEY_PREFIX}{}", hex_encode(bytes))
}

/// Returns `true` iff `bytes` would be encoded with [`RAW_KEY_PREFIX`] by
/// [`decode_legacy_subject_key`] (i.e. neither a canonical `<iri`, nor a canonical 9-byte
/// `_[u64-be]` blank node, nor valid UTF-8).
#[cfg(any(feature = "text", test))]
fn is_noncanonical_raw_key(bytes: &[u8]) -> bool {
    if let Some(rest) = bytes.strip_prefix(b"<")
        && std::str::from_utf8(rest).is_ok()
    {
        return false;
    }
    if bytes.len() == 9 && bytes[0] == b'_' {
        return false;
    }
    std::str::from_utf8(bytes).is_err()
}

/// Produces the candidate legacy `s` term-key byte encodings matching `subject`.
///
/// Always includes the real Sparkles NamedNode encoding (`b"<" + subject`) so IRIs such as
/// `urn:x-sparkles:rawkey:61` or `urn:x-sparkles:rawkey:5f0000000000000080` match
/// unambiguously, and only adds raw-decoded binary keys when [`is_noncanonical_raw_key`]
/// holds (excluding valid UTF-8 and canonical 9-byte blank-node keys).
#[cfg(any(feature = "text", test))]
pub(crate) fn encode_legacy_subject_keys(subject: &str) -> Vec<Vec<u8>> {
    let mut iri_key = Vec::with_capacity(1 + subject.len());
    iri_key.push(b'<');
    iri_key.extend_from_slice(subject.as_bytes());
    let mut keys = vec![iri_key, subject.as_bytes().to_vec()];

    if let Some(hex) = subject.strip_prefix("_:b")
        && let Ok(id) = u64::from_str_radix(hex, 16)
    {
        let mut bn_key = Vec::with_capacity(9);
        bn_key.push(b'_');
        bn_key.extend_from_slice(&id.to_be_bytes());
        keys.push(bn_key);
    } else if let Some(hex) = subject.strip_prefix(RAW_KEY_PREFIX)
        && let Some(raw) = hex_decode(hex)
        && is_noncanonical_raw_key(&raw)
    {
        keys.push(raw);
    }
    keys
}

/// Decodes a legacy F03 literal vocabulary key (`b'"' || lex_utf8 || 0xFF || suffix`)
/// into its lexical string form.
#[cfg(any(feature = "text", test))]
pub(crate) fn decode_legacy_literal_key(bytes: &[u8]) -> Option<String> {
    let rest = bytes.strip_prefix(b"\"")?;
    let lex = match rest.iter().position(|&b| b == 0xFF) {
        Some(i) => &rest[..i],
        None => rest,
    };
    std::str::from_utf8(lex).ok().map(str::to_owned)
}

// ------------------------------------------------------------ Tantivy backend --

#[cfg(feature = "text")]
mod index_impl {
    use super::*;
    use crate::bm25f::{
        Bm25fCacheStats, Bm25fDisjunctionQuery, Bm25fStatsCache, Bm25fTermQuery, PruneError,
    };
    use crate::entity_control;
    use crate::lucene::{MultiFieldQueryConfig, QueryField, parse_multi_field_with_cache};
    use rustc_hash::FxHashMap;
    use std::cmp::Ordering;
    use std::collections::BinaryHeap;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
    use tantivy::collector::TopDocs;
    use tantivy::columnar::BytesColumn;
    use tantivy::query::{
        AllQuery, BooleanQuery, ConstScoreQuery, EnableScoring, Occur, Query, TermQuery,
        TermSetQuery,
    };
    use tantivy::schema::{
        BytesOptions, Field, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing,
        TextOptions, Value,
    };
    use tantivy::{
        DocAddress, DocSet, Index, IndexReader, IndexWriter, ReloadPolicy, Searcher,
        SegmentOrdinal, TERMINATED, TantivyDocument, Term,
    };

    const STANDARD_TOKENIZER: &str = "sparkles_standard";
    const DOC_KIND_ENTITY: &str = "entity";

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

    /// Fixed-size 16 KiB bloom filter (131,072 bits, 2 hash probes, zero false negatives)
    /// tracking keys written in the current uncommitted streaming batch so brand-new
    /// streamed keys skip redundant `writer.delete_term` queueing without O(N) RAM.
    struct StreamBloom {
        bits: Box<[u64; 2048]>,
        any_set: bool,
    }

    impl StreamBloom {
        fn new() -> Self {
            Self {
                bits: Box::new([0u64; 2048]),
                any_set: false,
            }
        }

        fn clear(&mut self) {
            if self.any_set {
                self.bits.fill(0);
                self.any_set = false;
            }
        }

        fn hashes(key: &[u8]) -> (usize, usize) {
            // FNV-1a 64-bit with two distinct seeds/mixes
            let mut h1 = 0xcbf2_9ce4_8422_2325u64;
            let mut h2 = 0x9e37_79b9_7f4a_7c15u64;
            for &b in key {
                h1 ^= u64::from(b);
                h1 = h1.wrapping_mul(0x0100_0000_01b3);
                h2 = h2.wrapping_mul(0x517c_c1b7_2722_0a95) ^ u64::from(b);
            }
            h2 ^= h2 >> 33;
            const MASK: usize = (2048 * 64) - 1;
            ((h1 as usize) & MASK, (h2 as usize) & MASK)
        }

        fn test_and_set(&mut self, key: &[u8]) -> bool {
            let (b1, b2) = Self::hashes(key);
            let m1 = 1u64 << (b1 & 63);
            let m2 = 1u64 << (b2 & 63);
            let seen = (self.bits[b1 >> 6] & m1) != 0 && (self.bits[b2 >> 6] & m2) != 0;
            self.bits[b1 >> 6] |= m1;
            self.bits[b2 >> 6] |= m2;
            self.any_set = true;
            seen
        }
    }

    const STAGED_META_FILE_NAME: &str = ".entity.meta.staged";
    const INIT_LOCK_FILE_NAME: &str = ".entity.init.lock";
    const INIT_OWNED_FILES: &[&str] = &[
        "meta.json",
        ".managed.json",
        STAGED_META_FILE_NAME,
        INIT_LOCK_FILE_NAME,
        ".tantivy-meta.lock",
        ".tantivy-writer.lock",
    ];

    #[cfg(test)]
    thread_local! {
        pub(super) static TEST_FAIL_STAGE_META: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        pub(super) static TEST_FAIL_AFTER_PUBLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        #[allow(clippy::type_complexity)]
        pub(super) static TEST_ON_RECOVERY_LOCK_OPEN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
        #[cfg(windows)]
        #[allow(clippy::type_complexity)]
        pub(super) static TEST_ON_ROLLBACK_LOCK_REMOVE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
        #[cfg(windows)]
        #[allow(clippy::type_complexity)]
        pub(super) static TEST_ON_ROLLBACK_LOCK_POST_UNLINK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    struct CreateTarget {
        path: PathBuf,
        existed_as_empty_dir: bool,
    }

    /// Verifies that the locked open file descriptor still refers to the current directory
    /// entry at `lock_path` without reading locked bytes through a second handle
    /// (preventing recovery from acting on an unlinked lock inode after another creator
    /// already recovered and replaced `.entity.init.lock`).
    #[cfg(unix)]
    fn same_lock_file(locked: &std::fs::File, lock_path: &Path) -> Result<bool> {
        use std::os::unix::fs::MetadataExt;
        let fd_meta = locked.metadata()?;
        let path_meta = match std::fs::symlink_metadata(lock_path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(EntityError::Io(e)),
        };
        Ok(fd_meta.dev() == path_meta.dev() && fd_meta.ino() == path_meta.ino())
    }

    #[cfg(windows)]
    fn same_lock_file(locked: &std::fs::File, lock_path: &Path) -> Result<bool> {
        use std::os::windows::fs::MetadataExt;
        // On Windows `recover_abandoned_init` opens `lock_path` with `FILE_SHARE_DELETE`
        // only (no read/write sharing), so no concurrent creator or recoverer can open
        // `lock_path` while `locked` is held; compare handle and path metadata without
        // reading locked bytes through a second handle.
        let fd_meta = locked.metadata()?;
        let path_meta = match std::fs::symlink_metadata(lock_path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(EntityError::Io(e)),
        };
        Ok(fd_meta.file_size() == path_meta.file_size()
            && fd_meta.creation_time() == path_meta.creation_time()
            && fd_meta.last_write_time() == path_meta.last_write_time())
    }

    #[cfg(not(any(unix, windows)))]
    fn same_lock_file(locked: &std::fs::File, lock_path: &Path) -> Result<bool> {
        // Fallback for non-Unix, non-Windows targets without `(dev, ino)` or Windows
        // sharing-mode primitives: verify path presence and length via metadata only so
        // locked bytes are never read through a second handle.
        let fd_meta = locked.metadata()?;
        let path_meta = match std::fs::symlink_metadata(lock_path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(EntityError::Io(e)),
        };
        Ok(fd_meta.len() == path_meta.len())
    }

    /// Cleans up an abandoned `create` directory left behind by an abrupt process exit
    /// between directory publication and the final `entity.meta` rename.
    ///
    /// Returns `Ok(true)` only when:
    /// 1. `entity.meta` does not exist (never touches a committed index),
    /// 2. `.entity.init.lock` exists, is unlocked, and the locked descriptor still matches
    ///    the current path entry (never interferes with a live or replacement creator),
    /// 3. every entry in `dir` belongs to `INIT_OWNED_FILES` (never deletes unrelated files).
    fn recover_abandoned_init(dir: &Path) -> Result<bool> {
        if dir.join(META_FILE_NAME).exists() {
            return Ok(false);
        }
        let lock_path = dir.join(INIT_LOCK_FILE_NAME);
        if !lock_path.exists() {
            return Ok(false);
        }
        let all_entries_owned = |d: &Path| -> Result<bool> {
            for entry in std::fs::read_dir(d)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(s) = name.to_str() else {
                    return Ok(false);
                };
                if !INIT_OWNED_FILES.contains(&s) || !entry.file_type()?.is_file() {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        if !all_entries_owned(dir)? {
            return Ok(false);
        }

        #[cfg(windows)]
        let lock_file = {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_DELETE: u32 = 0x4;
            // Open with `FILE_SHARE_DELETE` only (no read/write sharing): any live creator
            // or competing recoverer (both holding `FILE_SHARE_DELETE` without read/write
            // sharing) rejects this open with ERROR_SHARING_VIOLATION, while
            // `remove_file(&lock_path)` below can mark this exact open file object
            // delete-on-close BEFORE `lock_file` is dropped.
            match OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(FILE_SHARE_DELETE)
                .open(&lock_path)
            {
                Ok(f) => f,
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        || e.kind() == std::io::ErrorKind::PermissionDenied
                        || e.raw_os_error() == Some(32) =>
                {
                    return Ok(false);
                }
                Err(e) => return Err(EntityError::Io(e)),
            }
        };
        #[cfg(not(windows))]
        let lock_file = match OpenOptions::new().read(true).write(true).open(&lock_path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(EntityError::Io(e)),
        };

        #[cfg(test)]
        if let Some(hook) = TEST_ON_RECOVERY_LOCK_OPEN.with(|h| h.borrow_mut().take()) {
            hook();
        }

        match lock_file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(e)) => return Err(EntityError::Io(e)),
        }

        // Re-verify lock identity and directory invariants while holding the exclusive lock
        // to rule out races with a creator that completed or replaced `.entity.init.lock`
        // between `open` and `try_lock`.
        if !same_lock_file(&lock_file, &lock_path)?
            || dir.join(META_FILE_NAME).exists()
            || !all_entries_owned(dir)?
        {
            return Ok(false);
        }
        for &name in INIT_OWNED_FILES {
            if name != INIT_LOCK_FILE_NAME {
                let _ = std::fs::remove_file(dir.join(name));
            }
        }
        // Unlink `lock_path` while still holding the exclusive handle so on both Unix and
        // Windows (`FILE_SHARE_DELETE`) deletion targets this exact file object and can
        // never delete a replacement created after release.
        #[cfg(all(test, windows))]
        if let Some(hook) = TEST_ON_ROLLBACK_LOCK_REMOVE.with(|h| h.borrow_mut().take()) {
            hook();
        }
        let _ = std::fs::remove_file(&lock_path);
        #[cfg(all(test, windows))]
        if let Some(hook) = TEST_ON_ROLLBACK_LOCK_POST_UNLINK.with(|h| h.borrow_mut().take()) {
            hook();
        }
        drop(lock_file);
        Ok(true)
    }

    /// Resolves `dir` into an absolute byte-preserving path with no trailing `.`
    /// components, verifying that an existing target is an empty directory (or an
    /// abandoned partial init left by an abrupt process exit).
    fn resolve_create_target(dir: &Path) -> Result<CreateTarget> {
        if dir.exists() {
            if !dir.is_dir() {
                return Err(EntityError::Index(format!(
                    "target path {} exists and is not a directory",
                    dir.display()
                )));
            }
            if std::fs::read_dir(dir)?.next().is_some() {
                let recovered = recover_abandoned_init(dir)?;
                if !recovered || std::fs::read_dir(dir)?.next().is_some() {
                    return Err(EntityError::Index(format!(
                        "target directory {} is not empty",
                        dir.display()
                    )));
                }
            }
            return Ok(CreateTarget {
                path: std::fs::canonicalize(dir)?,
                existed_as_empty_dir: true,
            });
        }

        // Normalize away `.` components without requiring the leaf directory to exist yet
        // and without requiring UTF-8 directory names.
        let mut norm = PathBuf::new();
        for comp in dir.components() {
            if comp != std::path::Component::CurDir {
                norm.push(comp.as_os_str());
            }
        }
        let Some(leaf) = norm.file_name().map(std::ffi::OsStr::to_os_string) else {
            return Err(EntityError::Index(format!(
                "invalid target directory path {}",
                dir.display()
            )));
        };
        let parent = match norm.parent() {
            Some(p) if !p.as_os_str().is_empty() => {
                std::fs::create_dir_all(p)?;
                std::fs::canonicalize(p)?
            }
            _ => std::fs::canonicalize(std::env::current_dir()?)?,
        };
        Ok(CreateTarget {
            path: parent.join(leaf),
            existed_as_empty_dir: false,
        })
    }

    /// RAII guard owning an isolated sibling staging directory used during `create`.
    /// Preserves non-UTF-8 Unix path bytes, retries sequence numbers on `AlreadyExists`
    /// (handling stale orphans across PID reuse), and never modifies or deletes anything
    /// inside the caller's target directory.
    struct StageDirGuard {
        stage_dir: PathBuf,
        active: bool,
    }

    impl StageDirGuard {
        fn create_sibling(resolved_target: &Path) -> Result<Self> {
            let base_name = resolved_target.file_name().ok_or_else(|| {
                EntityError::Index(format!(
                    "cannot allocate staging directory for target {}",
                    resolved_target.display()
                ))
            })?;
            let parent = resolved_target.parent().ok_or_else(|| {
                EntityError::Index(format!(
                    "target directory {} has no parent directory",
                    resolved_target.display()
                ))
            })?;
            let pid = std::process::id();
            let use_base = base_name.len() <= 200;
            for _ in 0..10_000 {
                let seq = TMP_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
                let mut name = std::ffi::OsString::from(".");
                if use_base {
                    name.push(base_name);
                } else {
                    name.push("sparkles-text");
                }
                name.push(format!(".init.{pid}.{seq}"));
                let stage_dir = parent.join(name);
                match std::fs::create_dir(&stage_dir) {
                    Ok(()) => {
                        return Ok(Self {
                            stage_dir,
                            active: true,
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(EntityError::Io(e)),
                }
            }
            Err(EntityError::Index(format!(
                "exhausted staging directory attempts beside {}",
                resolved_target.display()
            )))
        }

        fn path(&self) -> &Path {
            &self.stage_dir
        }

        fn disarm(&mut self) {
            self.active = false;
        }
    }

    impl Drop for StageDirGuard {
        fn drop(&mut self) {
            if self.active {
                let _ = std::fs::remove_dir_all(&self.stage_dir);
            }
        }
    }

    /// RAII rollback guard for files published into the target directory during `create`.
    /// Removes only the exact init-owned files created by this invocation (never unrelated
    /// files) and removes the target directory itself (non-recursively) only when `create`
    /// created it.
    struct PublishedRollbackGuard {
        dir: PathBuf,
        remove_dir_on_rollback: bool,
        files: Vec<PathBuf>,
        init_lock_file: Option<std::fs::File>,
        active: bool,
    }

    impl PublishedRollbackGuard {
        fn new(dir: PathBuf, remove_dir_on_rollback: bool, init_lock_file: std::fs::File) -> Self {
            Self {
                dir,
                remove_dir_on_rollback,
                files: Vec::new(),
                init_lock_file: Some(init_lock_file),
                active: false,
            }
        }

        fn arm_owned_files(&mut self) {
            self.files.clear();
            // Track `.entity.init.lock` first so reverse-order drop removes it last
            // (keeping the init lock file in place while other init files are unlinked).
            self.files.push(self.dir.join(INIT_LOCK_FILE_NAME));
            for &name in INIT_OWNED_FILES {
                if name != INIT_LOCK_FILE_NAME {
                    self.files.push(self.dir.join(name));
                }
            }
            self.active = true;
        }

        fn track_file(&mut self, path: PathBuf) {
            self.active = true;
            self.files.push(path);
        }

        #[cfg(windows)]
        fn init_lock_mut(&mut self) -> Option<&mut std::fs::File> {
            self.init_lock_file.as_mut()
        }

        /// Disarms rollback after `entity.meta` has been published, then unlinks
        /// `.entity.init.lock` BEFORE releasing the exclusive init lock handle.
        fn finish_and_remove_lock(mut self) {
            self.active = false;
            let lock_path = self.dir.join(INIT_LOCK_FILE_NAME);
            // Unlink while our exclusive handle is still open (Unix unlink / Windows
            // `FILE_SHARE_DELETE` delete-on-close) so deletion targets this exact file
            // object and never races with a replacement creator.
            let _ = std::fs::remove_file(&lock_path);
            drop(self.init_lock_file.take());
        }
    }

    impl Drop for PublishedRollbackGuard {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            let lock_path = self.dir.join(INIT_LOCK_FILE_NAME);
            for path in self.files.iter().rev() {
                if path != &lock_path {
                    let _ = std::fs::remove_file(path);
                }
            }
            if self.files.iter().any(|p| p == &lock_path) {
                #[cfg(all(test, windows))]
                if let Some(hook) = TEST_ON_ROLLBACK_LOCK_REMOVE.with(|h| h.borrow_mut().take()) {
                    hook();
                }
                // Always unlink BEFORE dropping `init_lock_file` (never close-then-delete)
                // so on both Unix and Windows (`FILE_SHARE_DELETE`) deletion targets this
                // exact open file object and cannot delete a replacement marker.
                let _ = std::fs::remove_file(&lock_path);
                #[cfg(all(test, windows))]
                if let Some(hook) =
                    TEST_ON_ROLLBACK_LOCK_POST_UNLINK.with(|h| h.borrow_mut().take())
                {
                    hook();
                }
            }
            drop(self.init_lock_file.take());
            if self.remove_dir_on_rollback {
                let _ = std::fs::remove_dir(&self.dir);
            }
        }
    }

    /// Atomic no-clobber same-volume move fallback for Windows filesystems without hard
    /// links (e.g. exFAT / FAT32).
    ///
    /// Calls Win32 `MoveFileExW` with `dwFlags = 0` (no `MOVEFILE_REPLACE_EXISTING`, no
    /// `MOVEFILE_COPY_ALLOWED`), which fails atomically with `AlreadyExists` if `dst`
    /// already exists and never leaves a partial destination file.
    #[cfg(windows)]
    pub(super) fn move_file_no_clobber_windows(src: &Path, dst: &Path) -> std::io::Result<()> {
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileExW(
                existing_file_name: *const u16,
                new_file_name: *const u16,
                flags: u32,
            ) -> i32;
        }

        let to_wide = |p: &Path| -> std::io::Result<Vec<u16>> {
            let mut w = Vec::new();
            for unit in p.as_os_str().encode_wide() {
                if unit == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "path contains interior NUL byte",
                    ));
                }
                w.push(unit);
            }
            w.push(0);
            Ok(w)
        };
        let src_wide = to_wide(src)?;
        let dst_wide = to_wide(dst)?;

        // SAFETY: `src_wide` and `dst_wide` are valid, NUL-terminated UTF-16 buffers
        // that remain live for the duration of the Win32 `MoveFileExW` call; `flags = 0`
        // forbids replacing an existing file and forbids cross-volume copying.
        let ok = unsafe { MoveFileExW(src_wide.as_ptr(), dst_wide.as_ptr(), 0) };
        if ok != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    /// Publishes a single staged file `src` into locked destination `dst` on Windows
    /// without clobbering any existing file.
    ///
    /// Prefers `hard_link` on NTFS. When hard links are unsupported (e.g. exFAT / FAT32,
    /// returning `Unsupported`, `ERROR_INVALID_FUNCTION` (1), or `ERROR_NOT_SUPPORTED` (50)),
    /// falls back directly to [`move_file_no_clobber_windows`].
    #[cfg(windows)]
    fn publish_staged_file_windows(src: &Path, dst: &Path) -> std::io::Result<()> {
        match std::fs::hard_link(src, dst) {
            Ok(()) => Ok(()),
            Err(e)
                if e.kind() == std::io::ErrorKind::Unsupported
                    || matches!(e.raw_os_error(), Some(1 | 50)) =>
            {
                move_file_no_clobber_windows(src, dst)
            }
            Err(e) => Err(e),
        }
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
        /// Lossless stored binary map of original field values (`_raw_fields` in v3).
        raw_fields: Option<Field>,
        /// Legacy F03 v1/v2 object literal key field (`o`), fast on v2 and stored on v1.
        legacy_object: Option<Field>,
        legacy_object_is_fast: bool,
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
        let raw_fields = b.add_bytes_field("_raw_fields", BytesOptions::default().set_stored());

        let mut text_fields = Vec::with_capacity(config.fields.len());
        for fcfg in &config.fields {
            let tok = tokenizer_name(fcfg.analyzer);
            let opts = TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(&tok)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions)
                    .set_fieldnorms(true),
            );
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
            raw_fields: Some(raw_fields),
            legacy_object: None,
            legacy_object_is_fast: false,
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
        let raw_fields = get("_raw_fields")?;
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
            raw_fields: Some(raw_fields),
            legacy_object: None,
            legacy_object_is_fast: false,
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
        let legacy_object = schema.get_field("o").ok();
        let legacy_object_is_fast =
            legacy_object.is_some_and(|f| schema.get_field_entry(f).is_fast());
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
            raw_fields: None,
            legacy_object,
            legacy_object_is_fast,
            text_fields: vec![(fcfg, text)],
        })
    }

    struct ResolvedDictionaries {
        fingerprints: BTreeMap<String, String>,
        tokenizers: Vec<(String, tantivy::tokenizer::TextAnalyzer)>,
    }

    /// Pre-loads any dictionary analyzers required by `config`, verifying against
    /// `expected` fingerprints when opening an existing index, and returning the resolved
    /// fingerprints + tokenizers before touching disk.
    #[cfg(feature = "cjk-dict")]
    fn resolve_dictionaries(
        config: &EntityConfig,
        expected: Option<&BTreeMap<String, String>>,
    ) -> Result<ResolvedDictionaries> {
        let mut fingerprints = BTreeMap::new();
        let mut tokenizers = Vec::new();
        for f in &config.fields {
            if let Some(a) = f.analyzer
                && a.needs_dictionary()
            {
                let name = a.name();
                if fingerprints.contains_key(name) {
                    continue;
                }
                let dict = crate::dict::load(name)?;
                let fp = dict.fingerprint();
                if let Some(exp_map) = expected {
                    match exp_map.get(name) {
                        Some(recorded) if recorded == &fp => {}
                        Some(recorded) => {
                            return Err(EntityError::DictionaryChanged {
                                analyzer: name.to_owned(),
                                recorded: recorded.clone(),
                                installed: fp,
                            });
                        }
                        None => {
                            return Err(EntityError::CorruptMetadata(format!(
                                "missing pinned dictionary fingerprint for analyzer {name:?}"
                            )));
                        }
                    }
                }
                let analyzer =
                    tantivy::tokenizer::TextAnalyzer::builder(crate::dict::DictTokenizer(dict))
                        .filter(crate::filters::MapFilter(crate::filters::lowercase))
                        .build();
                fingerprints.insert(name.to_owned(), fp);
                tokenizers.push((tokenizer_name(Some(a)), analyzer));
            }
        }
        Ok(ResolvedDictionaries {
            fingerprints,
            tokenizers,
        })
    }

    #[cfg(not(feature = "cjk-dict"))]
    fn resolve_dictionaries(
        config: &EntityConfig,
        _expected: Option<&BTreeMap<String, String>>,
    ) -> Result<ResolvedDictionaries> {
        for f in &config.fields {
            if let Some(a) = f.analyzer
                && a.needs_dictionary()
            {
                return Err(EntityError::InvalidConfig(format!(
                    "analyzer {:?} requires the 'cjk-dict' cargo feature",
                    a.name()
                )));
            }
        }
        Ok(ResolvedDictionaries {
            fingerprints: BTreeMap::new(),
            tokenizers: Vec::new(),
        })
    }

    fn register_tokenizers(
        index: &Index,
        dict_tokenizers: Vec<(String, tantivy::tokenizer::TextAnalyzer)>,
    ) {
        index
            .tokenizers()
            .register(STANDARD_TOKENIZER, crate::standard_analyzer());
        for a in Analyzer::every().filter(|a| !a.needs_dictionary()) {
            index
                .tokenizers()
                .register(&tokenizer_name(Some(a)), crate::language_analyzer(a));
        }
        for (name, analyzer) in dict_tokenizers {
            index.tokenizers().register(&name, analyzer);
        }
    }

    fn write_staged_meta(
        stage_dir: &Path,
        version: u32,
        config: &EntityConfig,
        dictionaries: &BTreeMap<String, String>,
    ) -> Result<()> {
        #[cfg(test)]
        if TEST_FAIL_STAGE_META.with(|f| f.replace(false)) {
            return Err(EntityError::Io(std::io::Error::other(
                "injected pre-publish metadata write failure",
            )));
        }
        let bytes = encode_meta_with_dictionaries(version, config, dictionaries)?;
        let staged = stage_dir.join(STAGED_META_FILE_NAME);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    }

    /// Checks whether `key` exists in any committed segment via O(segments) FST lookup.
    fn committed_contains_key(
        searcher: &Searcher,
        entity_key_field: Field,
        key: &[u8],
    ) -> Result<bool> {
        let term = Term::from_field_bytes(entity_key_field, key);
        for seg in searcher.segment_readers() {
            let inv = seg.inverted_index(entity_key_field).map_err(tantivy_err)?;
            if inv.doc_freq(&term)? > 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Entry stored in the bounded top-`k` max-heap; orders the *worst* retained hit
    /// (`score ASC, id DESC`) as `Ordering::Greater` so `BinaryHeap::peek()` always exposes
    /// the eviction threshold.
    struct TopKEntry {
        score: f32,
        id: EntityId,
        addr: DocAddress,
    }

    impl PartialEq for TopKEntry {
        fn eq(&self, other: &Self) -> bool {
            self.score.to_bits() == other.score.to_bits() && self.id == other.id
        }
    }

    impl Eq for TopKEntry {}

    impl PartialOrd for TopKEntry {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for TopKEntry {
        fn cmp(&self, other: &Self) -> Ordering {
            other
                .score
                .total_cmp(&self.score)
                .then_with(|| self.id.cmp(&other.id))
        }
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

    /// Filter clauses applied alongside a parsed entity query.
    type FilterClauses = Vec<(Occur, Box<dyn Query>)>;

    /// Multi-field full-text entity index backed by Tantivy with BM25F scoring,
    /// incremental per-field updates, streaming execution, and versioned persistence.
    pub struct EntityIndex {
        dir: Option<PathBuf>,
        format_version: u32,
        config: EntityConfig,
        dictionaries: BTreeMap<String, String>,
        budgets: EntityMemoryBudget,
        index: Index,
        reader: IndexReader,
        writer: Option<IndexWriter>,
        fields: SchemaFields,
        bm25f_cache: Arc<Bm25fStatsCache>,
        staging: FxHashMap<Vec<u8>, StagedEntity>,
        staging_bytes: usize,
        has_uncommitted_stream: bool,
        stream_bloom: StreamBloom,
        pending_deletes: usize,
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
            let ResolvedDictionaries {
                fingerprints: dictionaries,
                tokenizers: dict_tokenizers,
            } = resolve_dictionaries(&config, None)?;
            let (schema, fields) = build_v3_schema(&config);
            let index = Index::create_in_ram(schema);
            register_tokenizers(&index, dict_tokenizers);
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
                dictionaries,
                budgets,
                index,
                reader,
                writer: Some(writer),
                fields,
                bm25f_cache: Arc::new(Bm25fStatsCache::new()),
                staging: FxHashMap::default(),
                staging_bytes: 0,
                has_uncommitted_stream: false,
                stream_bloom: StreamBloom::new(),
                pending_deletes: 0,
            })
        }

        /// Creates a new persistent multi-field entity index at `dir` (format version 3).
        ///
        /// Stages the initial Tantivy metadata and `.entity.meta.staged` inside an isolated
        /// sibling directory, then moves them into `dir` (which must not exist or must be
        /// empty): on Unix, ordinary targets use an atomic directory rename while a `dir`
        /// resolving to the current working directory hard-links the staged files one by one
        /// to preserve the working directory inode; on Windows, `.entity.init.lock` is
        /// created directly in `dir` and the staged files are hard-linked into place without
        /// renaming a directory containing an open handle. After opening the published index
        /// and acquiring exclusive writer ownership, the final `entity.meta` rename makes the
        /// index visible to Sparkles readers. Never deletes unrelated entries inside `dir`.
        /// An abrupt exit between publication and that final `entity.meta` rename may leave
        /// init-owned files including `.entity.init.lock`, which a subsequent `create`
        /// safely recovers once the OS releases the lock.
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
            // Validate/load required dictionaries once before touching the filesystem.
            let ResolvedDictionaries {
                fingerprints: dictionaries,
                tokenizers: dict_tokenizers,
            } = resolve_dictionaries(&config, None)?;

            let target = resolve_create_target(dir.as_ref())?;
            let resolved_dir = target.path;
            let is_cwd = std::env::current_dir()
                .and_then(std::fs::canonicalize)
                .ok()
                .as_deref()
                == Some(resolved_dir.as_path());

            // Build the initial Tantivy metadata, format-3 commit, and full synced
            // `.entity.meta.staged` payload inside an owned sibling staging directory.
            // Any I/O error (including EFBIG/ENOSPC writing `entity.meta`) fails here
            // before touching `resolved_dir`.
            #[cfg_attr(windows, allow(unused_mut))]
            let mut stage = StageDirGuard::create_sibling(&resolved_dir)?;

            // On non-Windows platforms, create and OS-lock `.entity.init.lock` inside
            // `stage` so it travels atomically with `rename(stage, resolved_dir)` (or via
            // `hard_link` for `is_cwd`). On Windows, NTFS forbids renaming a directory
            // that contains an open descendant handle, so `.entity.init.lock` is created
            // directly in `resolved_dir` after staging completes below.
            #[cfg(not(windows))]
            let init_lock_file = {
                let mut f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(stage.path().join(INIT_LOCK_FILE_NAME))?;
                f.try_lock().map_err(|e| {
                    EntityError::Index(format!("failed to lock staging init file: {e}"))
                })?;
                let lock_nonce = format!(
                    "{}:{}",
                    std::process::id(),
                    TMP_SEQ.fetch_add(1, AtomicOrdering::Relaxed)
                );
                f.write_all(lock_nonce.as_bytes())?;
                f
            };

            {
                let (schema, _) = build_v3_schema(&config);
                let stage_index =
                    Index::create_in_dir(stage.path(), schema).map_err(tantivy_err)?;
                register_tokenizers(&stage_index, dict_tokenizers.clone());
                let mut stage_writer: IndexWriter = stage_index
                    .writer_with_num_threads(1, budgets.writer_heap_bytes)
                    .map_err(tantivy_err)?;
                let mut prepared = stage_writer.prepare_commit().map_err(tantivy_err)?;
                prepared.set_payload(&v3_payload(&config));
                prepared.commit().map_err(tantivy_err)?;
                drop(stage_writer);
                write_staged_meta(stage.path(), ENTITY_FORMAT_VERSION, &config, &dictionaries)?;
            }

            // Publish staged files into `resolved_dir` and arm `rollback` (which owns
            // `init_lock_file` and is declared BEFORE `index`/`writer`/`reader` so on any
            // post-publish error the Tantivy handles drop first, rollback unlinks all
            // init-owned files including `.entity.init.lock` BEFORE dropping the lock
            // handle, and finally removes an empty newly-created target directory).
            #[cfg(windows)]
            let rollback = {
                use std::os::windows::fs::OpenOptionsExt;
                const FILE_SHARE_DELETE: u32 = 0x4;

                if !target.existed_as_empty_dir {
                    std::fs::create_dir(&resolved_dir).map_err(|e| {
                        EntityError::Index(format!(
                            "failed to create target directory {} (concurrent creation or existing target): {e}",
                            resolved_dir.display()
                        ))
                    })?;
                }
                let lock_path = resolved_dir.join(INIT_LOCK_FILE_NAME);
                let init_lock_file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .share_mode(FILE_SHARE_DELETE)
                    .open(&lock_path)
                    .map_err(|e| {
                        if !target.existed_as_empty_dir {
                            let _ = std::fs::remove_dir(&resolved_dir);
                        }
                        EntityError::Index(format!(
                            "failed to claim entity index at {} (concurrent creation or existing lock): {e}",
                            resolved_dir.display()
                        ))
                    })?;

                let mut rb = PublishedRollbackGuard::new(
                    resolved_dir.clone(),
                    !is_cwd && !target.existed_as_empty_dir,
                    init_lock_file,
                );
                rb.track_file(lock_path);
                if let Some(lock_f) = rb.init_lock_mut() {
                    lock_f.try_lock().map_err(|e| {
                        EntityError::Index(format!("failed to lock destination init file: {e}"))
                    })?;
                    let lock_nonce = format!(
                        "{}:{}",
                        std::process::id(),
                        TMP_SEQ.fetch_add(1, AtomicOrdering::Relaxed)
                    );
                    lock_f.write_all(lock_nonce.as_bytes())?;
                }

                // Verify no unrelated files appeared in a pre-existing target directory
                // before linking staged files into `resolved_dir`.
                for entry in std::fs::read_dir(&resolved_dir)? {
                    let entry = entry?;
                    if entry.file_name().to_str() != Some(INIT_LOCK_FILE_NAME) {
                        return Err(EntityError::Index(format!(
                            "target directory {} is not empty",
                            resolved_dir.display()
                        )));
                    }
                }

                let dst_meta = resolved_dir.join("meta.json");
                publish_staged_file_windows(&stage.path().join("meta.json"), &dst_meta).map_err(
                    |e| {
                        EntityError::Index(format!(
                            "failed to publish entity index at {} (concurrent creation or existing index): {e}",
                            resolved_dir.display()
                        ))
                    },
                )?;
                rb.track_file(dst_meta);

                for entry in std::fs::read_dir(stage.path())? {
                    let entry = entry?;
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    if name_str == "meta.json" || name_str.ends_with(".lock") {
                        continue;
                    }
                    if entry.file_type()?.is_file() {
                        let dst = resolved_dir.join(&name);
                        publish_staged_file_windows(&entry.path(), &dst).map_err(|e| {
                            EntityError::Index(format!(
                                "failed to publish {} into {}: {e}",
                                name_str,
                                resolved_dir.display()
                            ))
                        })?;
                        rb.track_file(dst);
                    }
                }
                rb.track_file(resolved_dir.join(".tantivy-meta.lock"));
                rb.track_file(resolved_dir.join(".tantivy-writer.lock"));
                rb
            };

            #[cfg(not(windows))]
            let rollback = {
                let mut rb = PublishedRollbackGuard::new(
                    resolved_dir.clone(),
                    !is_cwd && !target.existed_as_empty_dir,
                    init_lock_file,
                );
                if is_cwd {
                    // Replacing the current working directory via `rename` would unlink the
                    // cwd inode so subsequent relative `.` lookups fail. Preserve the cwd
                    // inode by claiming `.entity.init.lock` and `meta.json` with no-clobber
                    // `hard_link` and linking the remaining staged metadata files.
                    let dst_lock = resolved_dir.join(INIT_LOCK_FILE_NAME);
                    std::fs::hard_link(stage.path().join(INIT_LOCK_FILE_NAME), &dst_lock).map_err(
                        |e| {
                            EntityError::Index(format!(
                                "failed to publish entity index at {} (concurrent creation or existing index): {e}",
                                resolved_dir.display()
                            ))
                        },
                    )?;
                    rb.track_file(dst_lock);

                    let dst_meta = resolved_dir.join("meta.json");
                    std::fs::hard_link(stage.path().join("meta.json"), &dst_meta).map_err(|e| {
                        EntityError::Index(format!(
                            "failed to publish entity index at {} (concurrent creation or existing index): {e}",
                            resolved_dir.display()
                        ))
                    })?;
                    rb.track_file(dst_meta);

                    for entry in std::fs::read_dir(stage.path())? {
                        let entry = entry?;
                        let name = entry.file_name();
                        let name_str = name.to_string_lossy();
                        if name_str == "meta.json"
                            || name_str == INIT_LOCK_FILE_NAME
                            || name_str.ends_with(".lock")
                        {
                            continue;
                        }
                        if entry.file_type()?.is_file() {
                            let dst = resolved_dir.join(&name);
                            std::fs::hard_link(entry.path(), &dst).map_err(|e| {
                                EntityError::Index(format!(
                                    "failed to publish {} into {}: {e}",
                                    name_str,
                                    resolved_dir.display()
                                ))
                            })?;
                            rb.track_file(dst);
                        }
                    }
                    rb.track_file(resolved_dir.join(".tantivy-meta.lock"));
                    rb.track_file(resolved_dir.join(".tantivy-writer.lock"));
                } else {
                    // Atomically publish `stage` into `resolved_dir`. On POSIX this fails with
                    // ENOTEMPTY / EEXIST if a concurrent creator or unrelated file populated
                    // `resolved_dir` in the meantime, leaving it untouched while `stage`
                    // cleans up only itself.
                    if let Err(e) = std::fs::rename(stage.path(), &resolved_dir) {
                        return Err(EntityError::Index(format!(
                            "failed to publish entity index at {} (concurrent creation or non-empty target): {e}",
                            resolved_dir.display()
                        )));
                    }
                    stage.disarm();
                    rb.arm_owned_files();
                }
                rb
            };

            // Open the published Tantivy index using the already-validated tokenizer
            // instances and acquire exclusive writer + reader ownership BEFORE publishing
            // `entity.meta`. Until `entity.meta` exists, any concurrent `EntityIndex::open`
            // fails closed on the format-3 commit payload check without ever attempting
            // to lock `.tantivy-writer.lock`.
            let index = Index::open_in_dir(&resolved_dir).map_err(tantivy_err)?;
            let fields = resolve_v3_schema(&index.schema(), &config)?;
            register_tokenizers(&index, dict_tokenizers);
            let writer = index
                .writer_with_num_threads(1, budgets.writer_heap_bytes)
                .map_err(tantivy_err)?;
            let reader = index
                .reader_builder()
                .reload_policy(ReloadPolicy::Manual)
                .try_into()
                .map_err(tantivy_err)?;

            #[cfg(test)]
            if TEST_FAIL_AFTER_PUBLISH.with(|f| f.replace(false)) {
                return Err(EntityError::Io(std::io::Error::other(
                    "injected post-publish create failure",
                )));
            }

            std::fs::rename(
                resolved_dir.join(STAGED_META_FILE_NAME),
                resolved_dir.join(META_FILE_NAME),
            )?;
            rollback.finish_and_remove_lock();

            Ok(Self {
                dir: Some(resolved_dir),
                format_version: ENTITY_FORMAT_VERSION,
                config,
                dictionaries,
                budgets,
                index,
                reader,
                writer: Some(writer),
                fields,
                bm25f_cache: Arc::new(Bm25fStatsCache::new()),
                staging: FxHashMap::default(),
                staging_bytes: 0,
                has_uncommitted_stream: false,
                stream_bloom: StreamBloom::new(),
                pending_deletes: 0,
            })
        }

        /// Opens an existing persistent index at `dir`.
        ///
        /// Format version 3 opens writable and verifies pinned dictionary fingerprints and
        /// the committed format payload. Legacy single-field format versions 1 and 2 open
        /// in read-only compatibility mode (returning quad/literal-level hits with lossless
        /// Sparkles term-key decoding). Unknown, out-of-range, or malformed format versions
        /// are refused.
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
                Some(decode_meta_with_dictionaries(&bytes)?)
            } else {
                None
            };

            let index = Index::open_in_dir(dir).map_err(tantivy_err)?;
            let metas = index.load_metas().map_err(tantivy_err)?;
            let payload_fmt = match metas.payload.as_deref() {
                None => PayloadFormat::Absent,
                Some(p) => parse_payload_format(p),
            };
            let payload_version = match payload_fmt {
                PayloadFormat::Absent => None,
                PayloadFormat::Version(v) => {
                    if !SUPPORTED_FORMAT_VERSIONS.contains(&v) {
                        return Err(EntityError::UnsupportedFormatVersion {
                            found: u64::from(v),
                            supported: SUPPORTED_FORMAT_VERSIONS,
                        });
                    }
                    Some(v)
                }
                PayloadFormat::OutOfRange(raw) => {
                    if let Ok(v) = raw.parse::<u64>() {
                        return Err(EntityError::UnsupportedFormatVersion {
                            found: v,
                            supported: SUPPORTED_FORMAT_VERSIONS,
                        });
                    }
                    return Err(EntityError::CorruptMetadata(format!(
                        "commit payload format version {raw:?} overflows u64"
                    )));
                }
                PayloadFormat::Malformed(reason) => {
                    return Err(EntityError::CorruptMetadata(reason));
                }
            };

            let (format_version, config, dictionaries, fields) = match decoded_meta {
                Some((ver, cfg, dicts)) => {
                    match payload_version {
                        Some(pv) if pv != ver => {
                            return Err(EntityError::CorruptMetadata(format!(
                                "entity.meta format version {ver} disagrees with commit payload format {pv}"
                            )));
                        }
                        None if ver == ENTITY_FORMAT_VERSION => {
                            return Err(EntityError::CorruptMetadata(
                                "format version 3 index is missing commit payload 'format' marker"
                                    .into(),
                            ));
                        }
                        _ => {}
                    }
                    let fields = if ver == ENTITY_FORMAT_VERSION {
                        resolve_v3_schema(&index.schema(), &cfg)?
                    } else {
                        resolve_legacy_schema(&index.schema(), &cfg)?
                    };
                    (ver, cfg, dicts, fields)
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
                                found: u64::from(other),
                                supported: SUPPORTED_FORMAT_VERSIONS,
                            });
                        }
                        None => LEGACY_FORMAT_VERSION_V1,
                    };
                    let cfg = EntityConfig::single_field(None);
                    let fields = resolve_legacy_schema(&index.schema(), &cfg)?;
                    (ver, cfg, BTreeMap::new(), fields)
                }
            };

            let expected_dicts = (format_version == ENTITY_FORMAT_VERSION).then_some(&dictionaries);
            let resolved_dicts = resolve_dictionaries(&config, expected_dicts)?;
            register_tokenizers(&index, resolved_dicts.tokenizers);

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
                dictionaries,
                budgets,
                index,
                reader,
                writer,
                fields,
                bm25f_cache: Arc::new(Bm25fStatsCache::new()),
                staging: FxHashMap::default(),
                staging_bytes: 0,
                has_uncommitted_stream: false,
                stream_bloom: StreamBloom::new(),
                pending_deletes: 0,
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

        /// Pinned dictionary fingerprints recorded for dictionary-backed analyzers.
        pub fn dictionaries(&self) -> &BTreeMap<String, String> {
            &self.dictionaries
        }

        /// Underlying Tantivy [`Index`] handle.
        pub fn index(&self) -> &Index {
            &self.index
        }

        /// Active memory and hit budgets.
        pub fn budgets(&self) -> EntityMemoryBudget {
            self.budgets
        }

        /// Snapshot of BM25F union-DF cache and Block-Max WAND pruning counters.
        pub fn bm25f_cache_stats(&self) -> Bm25fCacheStats {
            self.bm25f_cache.stats()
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

        /// Number of uncommitted delete operations currently queued in the Tantivy writer.
        pub fn pending_deletes(&self) -> usize {
            self.pending_deletes
        }

        /// Cheap upper bound for sizing the result heap without a marker scan.
        pub fn document_upper_bound(&self) -> u64 {
            self.reader.searcher().num_docs()
        }

        /// Search with a request callback. Zero bytes polls for cancellation.
        /// Positive values reserve additional scratch bytes for the duration
        /// of the call. The outer result preserves the caller's original error.
        pub fn search_controlled<E>(
            &self,
            query: &str,
            opts: &EntitySearchOptions,
            control: impl FnMut(usize) -> std::result::Result<(), E>,
        ) -> std::result::Result<Result<Vec<EntityHit>>, E> {
            entity_control::run(control, || self.search(query, opts))
        }

        /// Number of committed live documents currently visible to searchers (entity
        /// documents on format version 3; quad/literal documents on legacy v1/v2 indexes).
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
            let total_tokens =
                crate::bm25f::live_field_length(&searcher, field, Some(&self.bm25f_cache))
                    .map_err(tantivy_err)?;
            let (entity_docs, _) = crate::bm25f::collection_doc_counts(
                &searcher,
                &searcher,
                self.fields.doc_count_term().as_ref(),
                Some(&self.bm25f_cache),
            )
            .map_err(tantivy_err)?;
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

        /// Reads an entity's lossless field values (consulting staged uncommitted changes
        /// before falling back to the committed index). Returns [`EntityError::InvalidState`]
        /// if uncommitted streamed writes are pending.
        pub fn get_entity(&self, id: &EntityId) -> Result<Option<EntityDocument>> {
            if self.has_uncommitted_stream {
                return Err(EntityError::InvalidState(
                    "cannot read pending entity state while streamed writes are uncommitted; call commit() or rollback() first"
                        .into(),
                ));
            }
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
            Ok(Some(self.extract_stored_entity(id.clone(), &tdoc)?))
        }

        fn load_hit_fields(
            &self,
            searcher: &Searcher,
            addr: DocAddress,
            id: &EntityId,
        ) -> Result<BTreeMap<String, Vec<String>>> {
            // Format 3: read lossless `_raw_fields` from the doc store.
            if self.fields.raw_fields.is_some() {
                let tdoc: TantivyDocument = searcher.doc(addr).map_err(tantivy_err)?;
                return Ok(self.extract_stored_entity(id.clone(), &tdoc)?.fields);
            }
            // Legacy F03 v2: `text` is indexed without storing, while the original literal
            // vocabulary key lives in fast column `o`.
            if self.fields.legacy_object_is_fast {
                let seg = searcher.segment_reader(addr.segment_ord);
                if let Some(o_col) = seg.fast_fields().bytes("o").map_err(tantivy_err)? {
                    let mut buf = Vec::new();
                    if let Some(ord) = o_col.term_ords(addr.doc_id).next() {
                        o_col.ord_to_bytes(ord, &mut buf)?;
                        if let Some(lex) = decode_legacy_literal_key(&buf) {
                            let mut fields = BTreeMap::new();
                            fields.insert("text".into(), vec![lex]);
                            return Ok(fields);
                        }
                    }
                }
            }
            // Legacy F03 v1 (stored `o` bytes) or stored `text` fallback.
            let tdoc: TantivyDocument = searcher.doc(addr).map_err(tantivy_err)?;
            if let Some(o_field) = self.fields.legacy_object
                && let Some(bytes) = tdoc.get_first(o_field).and_then(|v| v.as_bytes())
                && let Some(lex) = decode_legacy_literal_key(bytes)
            {
                let mut fields = BTreeMap::new();
                fields.insert("text".into(), vec![lex]);
                return Ok(fields);
            }
            Ok(self.extract_stored_entity(id.clone(), &tdoc)?.fields)
        }

        fn extract_stored_entity(
            &self,
            id: EntityId,
            tdoc: &TantivyDocument,
        ) -> Result<EntityDocument> {
            if let Some(raw_field) = self.fields.raw_fields
                && let Some(bytes) = tdoc.get_first(raw_field).and_then(|v| v.as_bytes())
            {
                let fields = decode_raw_fields(bytes)?;
                return Ok(EntityDocument { id, fields });
            }
            // Fallback for legacy single-field indexes without `_raw_fields`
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
            Ok(doc)
        }

        fn require_writable(&self) -> Result<()> {
            if self.writer.is_none() {
                return Err(EntityError::ReadOnlyFormat {
                    version: self.format_version,
                });
            }
            Ok(())
        }

        fn require_no_uncommitted_stream(&self) -> Result<()> {
            if self.has_uncommitted_stream {
                return Err(EntityError::InvalidState(
                    "cannot mix incremental writes with uncommitted streamed writes; call commit() or rollback() first"
                        .into(),
                ));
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
        /// If `doc` has no field values, stages deletion of `doc.id`.
        pub fn upsert_entity(&mut self, mut doc: EntityDocument) -> Result<()> {
            self.require_writable()?;
            self.require_no_uncommitted_stream()?;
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
            self.require_no_uncommitted_stream()?;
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
            self.require_no_uncommitted_stream()?;
            self.require_field(field)?;
            let key = id.encode_key();
            let mut doc = self
                .get_entity(id)?
                .unwrap_or_else(|| EntityDocument::new(id.clone()));
            doc.add_value(field.to_owned(), value);
            self.stage_entry(key, StagedEntity::Upsert(doc))
        }

        /// Incrementally removes one exact matching occurrence of `value` from `field` on
        /// entity `id` (matching the lossless original literal even if analyzed text was
        /// truncated or empty). Returns `true` if a value was removed, and deletes the
        /// entity document if no values remain.
        pub fn remove_field_value(
            &mut self,
            id: &EntityId,
            field: &str,
            value: &str,
        ) -> Result<bool> {
            self.require_writable()?;
            self.require_no_uncommitted_stream()?;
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
            self.require_no_uncommitted_stream()?;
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
            self.require_no_uncommitted_stream()?;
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
            self.require_no_uncommitted_stream()?;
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
            self.require_no_uncommitted_stream()?;
            let key = id.encode_key();
            self.stage_entry(key, StagedEntity::Deleted)
        }

        /// Streams complete [`EntityDocument`]s directly into the Tantivy writer without
        /// materializing the iterator or retaining documents in the staging overlay.
        ///
        /// Rejects calls while uncommitted incremental staged mutations are present
        /// (preserving a single consistent pending-state view; call [`EntityIndex::commit`]
        /// or [`EntityIndex::rollback`] between incremental and streamed phases).
        ///
        /// Only queues Tantivy delete operations for keys that already exist in committed
        /// segments or appeared earlier in the uncommitted stream, and enforces
        /// [`EntityMemoryBudget::max_pending_deletes`] so the uncommitted delete queue
        /// stays strictly bounded.
        pub fn index_entities_streaming<I>(&mut self, docs: I) -> Result<usize>
        where
            I: IntoIterator<Item = EntityDocument>,
        {
            self.require_writable()?;
            if !self.staging.is_empty() {
                return Err(EntityError::InvalidState(
                    "cannot mix streamed writes with uncommitted incremental staged mutations; call commit() or rollback() first"
                        .into(),
                ));
            }
            let entity_key_field = self.fields.entity_key.expect("v3 entity_key");
            let searcher = self.reader.searcher();
            let mut count = 0usize;
            for mut doc in docs {
                for name in doc.fields.keys() {
                    self.require_field(name)?;
                }
                doc.fields.retain(|_, v| !v.is_empty());
                let key = doc.id.encode_key();
                let in_committed = committed_contains_key(&searcher, entity_key_field, &key)?;
                let in_stream = if doc.fields.is_empty() {
                    // Check without polluting bloom if this is a delete of a nonexistent key
                    let (b1, b2) = StreamBloom::hashes(&key);
                    (self.stream_bloom.bits[b1 >> 6] & (1u64 << (b1 & 63))) != 0
                        && (self.stream_bloom.bits[b2 >> 6] & (1u64 << (b2 & 63))) != 0
                } else {
                    self.stream_bloom.test_and_set(&key)
                };

                let needs_delete = in_committed || in_stream;
                if needs_delete && self.pending_deletes >= self.budgets.max_pending_deletes {
                    return Err(EntityError::MemoryBudgetExceeded {
                        used_bytes: self.pending_deletes + 1,
                        limit_bytes: self.budgets.max_pending_deletes,
                    });
                }

                let writer = self.writer.as_mut().expect("writable");
                if needs_delete {
                    writer.delete_term(Term::from_field_bytes(entity_key_field, &key));
                    self.pending_deletes += 1;
                    self.has_uncommitted_stream = true;
                }
                if !doc.fields.is_empty() {
                    let tdoc = build_tantivy_doc(&self.fields, &self.config, &key, &doc);
                    writer.add_document(tdoc).map_err(tantivy_err)?;
                    self.has_uncommitted_stream = true;
                }
                count += 1;
            }
            Ok(count)
        }

        /// Sets Tantivy's segment merge policy on this writable index (e.g., `NoMergePolicy`
        /// during online rebuild catch-up or controlled segment testing).
        pub fn set_merge_policy(
            &mut self,
            policy: Box<dyn tantivy::merge_policy::MergePolicy>,
        ) -> Result<()> {
            self.require_writable()?;
            self.writer
                .as_mut()
                .expect("writable")
                .set_merge_policy(policy);
            Ok(())
        }

        fn flush_staging_to_writer(&mut self) -> Result<()> {
            if self.staging.is_empty() {
                return Ok(());
            }
            let entity_key_field = self.fields.entity_key.expect("v3 entity_key");
            let searcher = self.reader.searcher();
            // Enforce `max_pending_deletes` BEFORE draining `self.staging` or mutating
            // the writer so rejection preserves staged mutations intact.
            let mut committed_keys: Vec<Vec<u8>> = Vec::new();
            for key in self.staging.keys() {
                if committed_contains_key(&searcher, entity_key_field, key)? {
                    committed_keys.push(key.clone());
                    if self.pending_deletes + committed_keys.len()
                        > self.budgets.max_pending_deletes
                    {
                        return Err(EntityError::MemoryBudgetExceeded {
                            used_bytes: self.pending_deletes + committed_keys.len(),
                            limit_bytes: self.budgets.max_pending_deletes,
                        });
                    }
                }
            }
            let staging = std::mem::take(&mut self.staging);
            self.staging_bytes = 0;
            let writer = self.writer.as_mut().expect("writable");
            for key in committed_keys {
                writer.delete_term(Term::from_field_bytes(entity_key_field, &key));
                self.pending_deletes += 1;
            }
            for (key, entry) in staging {
                if let StagedEntity::Upsert(doc) = entry {
                    let tdoc = build_tantivy_doc(&self.fields, &self.config, &key, &doc);
                    writer.add_document(tdoc).map_err(tantivy_err)?;
                }
            }
            Ok(())
        }

        /// Commits all staged or streamed writes, attaches the versioned payload, clears
        /// pending-state trackers, and reloads the reader so searches see updates immediately.
        pub fn commit(&mut self) -> Result<u64> {
            self.require_writable()?;
            self.flush_staging_to_writer()?;
            let payload = v3_payload(&self.config);
            let writer = self.writer.as_mut().expect("writable");
            let mut prepared = writer.prepare_commit().map_err(tantivy_err)?;
            prepared.set_payload(&payload);
            let opstamp = prepared.commit().map_err(tantivy_err)?;
            self.has_uncommitted_stream = false;
            self.stream_bloom.clear();
            self.pending_deletes = 0;
            self.reader.reload().map_err(tantivy_err)?;
            Ok(opstamp)
        }

        /// Discards all uncommitted staged or streamed writes.
        pub fn rollback(&mut self) -> Result<()> {
            self.require_writable()?;
            self.staging.clear();
            self.staging_bytes = 0;
            self.has_uncommitted_stream = false;
            self.stream_bloom.clear();
            self.pending_deletes = 0;
            let writer = self.writer.as_mut().expect("writable");
            writer.rollback().map_err(tantivy_err)?;
            self.reader.reload().map_err(tantivy_err)?;
            Ok(())
        }

        /// Executes a ranked BM25F multi-field search and returns hits ordered by
        /// descending score (breaking ties deterministically by [`EntityId`]) with 1-based
        /// competition ranks.
        ///
        /// * With `opts.limit == Some(k)` where `k <= max_hits`: maintains a single global
        ///   lazy-growing bounded heap of at most `k` entries across all segments, ordering
        ///   by `(score DESC, EntityId ASC)` during selection so tie boundaries are exact
        ///   and large limits never pre-allocate `2 * k`. Uses tie-preserving Block-Max WAND
        ///   for single-term and multi-term BM25F queries.
        /// * With `opts.limit == None` or `opts.limit > Some(max_hits)`: enforces a strict
        ///   global `max_hits` cap across all segments, failing immediately with
        ///   [`EntityError::HitLimitExceeded`] as soon as a `(max_hits + 1)`-th match arrives.
        pub fn search(&self, query: &str, opts: &EntitySearchOptions) -> Result<Vec<EntityHit>> {
            let searcher = self.reader.searcher();
            let (parsed_query, filter_clauses) =
                self.build_search_plan(&searcher, query, opts, true)?;

            if opts.limit == Some(0) {
                return Ok(Vec::new());
            }
            // A TermSetQuery builds an automaton bitset even for one graph
            // and LIMIT 1. Reserve all such filters before either the pruning
            // or exhaustive path constructs its first segment scorer.
            for (_, filter) in &filter_clauses {
                if filter.is::<TermSetQuery>() {
                    entity_control::admit_bitset(&searcher).map_err(tantivy_err)?;
                }
            }
            let max_hits = opts.max_hits.unwrap_or(self.budgets.max_hits);
            if max_hits == 0 {
                return Err(EntityError::InvalidConfig("max_hits must be > 0".into()));
            }
            let bounded_k = opts.limit.filter(|&k| k <= max_hits);

            let mut s_buf = Vec::new();
            let mut g_buf = Vec::new();

            let selected: Vec<TopKEntry> = if let Some(k) = bounded_k {
                if let Some(bm25f_term) = parsed_query.downcast_ref::<Bm25fTermQuery>() {
                    let weight = bm25f_term
                        .build_typed_weight(&searcher, &searcher)
                        .map_err(tantivy_err)?;
                    self.search_top_k_pruning(
                        &searcher,
                        k,
                        opts,
                        filter_clauses,
                        &mut s_buf,
                        &mut g_buf,
                        |threshold, seg, alive, filter, cb| {
                            weight.for_each_pruning_ge(threshold, seg, alive, filter, cb)
                        },
                    )?
                } else if let Some(bm25f_or) = parsed_query.downcast_ref::<Bm25fDisjunctionQuery>()
                {
                    let weight = bm25f_or
                        .build_typed_weight(&searcher, &searcher)
                        .map_err(tantivy_err)?;
                    self.search_top_k_pruning(
                        &searcher,
                        k,
                        opts,
                        filter_clauses,
                        &mut s_buf,
                        &mut g_buf,
                        |threshold, seg, alive, filter, cb| {
                            weight.for_each_pruning_ge(threshold, seg, alive, filter, cb)
                        },
                    )?
                } else {
                    let final_query = Self::combine_query_and_filters(parsed_query, filter_clauses);
                    self.search_top_k_exhaustive(
                        &searcher,
                        &*final_query,
                        k,
                        &mut s_buf,
                        &mut g_buf,
                    )?
                }
            } else {
                let final_query = Self::combine_query_and_filters(parsed_query, filter_clauses);
                self.search_all_exhaustive(
                    &searcher,
                    &*final_query,
                    max_hits,
                    &mut s_buf,
                    &mut g_buf,
                )?
            };

            self.finalize_hits(&searcher, selected, opts.include_fields)
        }

        #[cfg(test)]
        pub(crate) fn segment_count(&self) -> usize {
            self.reader.searcher().segment_readers().len()
        }

        #[cfg(test)]
        pub(crate) fn merge_all_segments(&mut self) -> Result<()> {
            self.require_writable()?;
            let seg_ids: Vec<_> = self
                .reader
                .searcher()
                .segment_readers()
                .iter()
                .map(|s| s.segment_id())
                .collect();
            if seg_ids.len() > 1 {
                let writer = self.writer.as_mut().expect("writable index has writer");
                writer.merge(&seg_ids).wait().map_err(tantivy_err)?;
                self.reader.reload().map_err(tantivy_err)?;
            }
            Ok(())
        }

        #[cfg(test)]
        pub(crate) fn set_bm25f_cache(&mut self, cache: Arc<Bm25fStatsCache>) {
            self.bm25f_cache = cache;
        }

        #[cfg(test)]
        pub(crate) fn search_exhaustive_uncached(
            &self,
            query: &str,
            opts: &EntitySearchOptions,
        ) -> Result<Vec<EntityHit>> {
            let searcher = self.reader.searcher();
            let (parsed_query, filter_clauses) =
                self.build_search_plan_legacy(&searcher, query, opts)?;

            if opts.limit == Some(0) {
                return Ok(Vec::new());
            }
            let max_hits = opts.max_hits.unwrap_or(self.budgets.max_hits);
            if max_hits == 0 {
                return Err(EntityError::InvalidConfig("max_hits must be > 0".into()));
            }
            let bounded_k = opts.limit.filter(|&k| k <= max_hits);
            let final_query = Self::combine_query_and_filters(parsed_query, filter_clauses);

            let mut s_buf = Vec::new();
            let mut g_buf = Vec::new();

            let selected = if let Some(k) = bounded_k {
                self.search_top_k_exhaustive(&searcher, &*final_query, k, &mut s_buf, &mut g_buf)?
            } else {
                self.search_all_exhaustive(
                    &searcher,
                    &*final_query,
                    max_hits,
                    &mut s_buf,
                    &mut g_buf,
                )?
            };
            self.finalize_hits(&searcher, selected, opts.include_fields)
        }

        #[allow(clippy::too_many_arguments, clippy::type_complexity)]
        fn search_top_k_pruning<F>(
            &self,
            searcher: &Searcher,
            k: usize,
            opts: &EntitySearchOptions,
            filter_clauses: Vec<(Occur, Box<dyn Query>)>,
            s_buf: &mut Vec<u8>,
            g_buf: &mut Vec<u8>,
            run_segment: F,
        ) -> Result<Vec<TopKEntry>>
        where
            F: Fn(
                tantivy::Score,
                &tantivy::SegmentReader,
                Option<&tantivy::fastfield::AliveBitSet>,
                Option<&mut Box<dyn tantivy::query::Scorer>>,
                &mut dyn FnMut(tantivy::DocId, tantivy::Score) -> Result<tantivy::Score>,
            ) -> std::result::Result<tantivy::Score, PruneError<EntityError>>,
        {
            let has_explicit_filter = opts.subject.is_some()
                || opts.subjects.is_some()
                || !matches!(opts.graph, GraphFilter::All);
            let doc_count_term = self.fields.doc_count_term();
            let explicit_filter_weight = if has_explicit_filter {
                let mut clauses = filter_clauses;
                if !clauses.iter().any(|(o, _)| *o == Occur::Must) {
                    clauses.push((Occur::Must, Box::new(AllQuery)));
                }
                let fq = BooleanQuery::new(clauses);
                Some(
                    fq.weight(EnableScoring::disabled_from_schema(searcher.schema()))
                        .map_err(tantivy_err)?,
                )
            } else {
                None
            };
            let marker_filter_weight =
                if !has_explicit_filter && let Some(ref marker) = doc_count_term {
                    let tq = TermQuery::new(marker.clone(), IndexRecordOption::Basic);
                    Some(
                        tq.weight(EnableScoring::disabled_from_schema(searcher.schema()))
                            .map_err(tantivy_err)?,
                    )
                } else {
                    None
                };

            let mut heap: BinaryHeap<TopKEntry> = BinaryHeap::new();
            let mut threshold: tantivy::Score = f32::NEG_INFINITY;

            for (seg_ord, seg) in searcher.segment_readers().iter().enumerate() {
                entity_control::check().map_err(tantivy_err)?;
                if seg.num_docs() == 0 {
                    continue;
                }
                let alive = seg.alive_bitset();
                let (s_col, g_col) = self.open_segment_id_cols(seg)?;

                let mut filter_scorer = if let Some(ref fw) = explicit_filter_weight {
                    Some(fw.scorer(seg, 1.0).map_err(tantivy_err)?)
                } else if let (Some(marker), Some(mw)) = (&doc_count_term, &marker_filter_weight) {
                    let df = seg
                        .inverted_index(marker.field())
                        .map_err(tantivy_err)?
                        .doc_freq(marker)?;
                    if df == seg.max_doc() {
                        None
                    } else {
                        Some(mw.scorer(seg, 1.0).map_err(tantivy_err)?)
                    }
                } else {
                    None
                };

                let filter_ref = filter_scorer.as_mut();

                let mut on_candidate =
                    |doc: tantivy::DocId, score: tantivy::Score| -> Result<tantivy::Score> {
                        let addr = DocAddress::new(seg_ord as SegmentOrdinal, doc);
                        if heap.len() < k {
                            let id = self.read_entity_id_streaming(
                                searcher,
                                addr,
                                s_col.as_ref(),
                                g_col.as_ref(),
                                s_buf,
                                g_buf,
                            )?;
                            heap.push(TopKEntry { score, id, addr });
                            return Ok(if heap.len() == k {
                                heap.peek().unwrap().score
                            } else {
                                f32::NEG_INFINITY
                            });
                        }
                        let Some(worst) = heap.peek() else {
                            return Ok(f32::NEG_INFINITY);
                        };
                        match score.total_cmp(&worst.score) {
                            Ordering::Less => Ok(worst.score),
                            Ordering::Greater => {
                                let id = self.read_entity_id_streaming(
                                    searcher,
                                    addr,
                                    s_col.as_ref(),
                                    g_col.as_ref(),
                                    s_buf,
                                    g_buf,
                                )?;
                                heap.pop();
                                heap.push(TopKEntry { score, id, addr });
                                Ok(heap.peek().unwrap().score)
                            }
                            Ordering::Equal => {
                                let id = self.read_entity_id_streaming(
                                    searcher,
                                    addr,
                                    s_col.as_ref(),
                                    g_col.as_ref(),
                                    s_buf,
                                    g_buf,
                                )?;
                                if id < worst.id {
                                    heap.pop();
                                    heap.push(TopKEntry { score, id, addr });
                                }
                                Ok(heap.peek().unwrap().score)
                            }
                        }
                    };

                threshold = match run_segment(threshold, seg, alive, filter_ref, &mut on_candidate)
                {
                    Ok(next) => next,
                    Err(PruneError::Tantivy(e)) => return Err(tantivy_err(e)),
                    Err(PruneError::Callback(e)) => return Err(e),
                };
            }

            Ok(heap.into_vec())
        }

        fn search_top_k_exhaustive(
            &self,
            searcher: &Searcher,
            final_query: &dyn Query,
            k: usize,
            s_buf: &mut Vec<u8>,
            g_buf: &mut Vec<u8>,
        ) -> Result<Vec<TopKEntry>> {
            let weight = final_query
                .weight(EnableScoring::enabled_from_searcher(searcher))
                .map_err(tantivy_err)?;
            let mut heap: BinaryHeap<TopKEntry> = BinaryHeap::new();
            for (seg_ord, seg) in searcher.segment_readers().iter().enumerate() {
                entity_control::check().map_err(tantivy_err)?;
                let mut scorer = weight.scorer(seg, 1.0).map_err(tantivy_err)?;
                let alive = seg.alive_bitset();
                let (s_col, g_col) = self.open_segment_id_cols(seg)?;
                let mut doc = scorer.doc();
                while doc != TERMINATED {
                    entity_control::poll().map_err(tantivy_err)?;
                    if alive.is_none_or(|a| a.is_alive(doc)) {
                        let score = scorer.score();
                        let addr = DocAddress::new(seg_ord as SegmentOrdinal, doc);
                        if heap.len() < k {
                            let id = self.read_entity_id_streaming(
                                searcher,
                                addr,
                                s_col.as_ref(),
                                g_col.as_ref(),
                                s_buf,
                                g_buf,
                            )?;
                            heap.push(TopKEntry { score, id, addr });
                        } else if let Some(worst) = heap.peek() {
                            match score.total_cmp(&worst.score) {
                                Ordering::Less => {}
                                Ordering::Greater => {
                                    let id = self.read_entity_id_streaming(
                                        searcher,
                                        addr,
                                        s_col.as_ref(),
                                        g_col.as_ref(),
                                        s_buf,
                                        g_buf,
                                    )?;
                                    heap.pop();
                                    heap.push(TopKEntry { score, id, addr });
                                }
                                Ordering::Equal => {
                                    let id = self.read_entity_id_streaming(
                                        searcher,
                                        addr,
                                        s_col.as_ref(),
                                        g_col.as_ref(),
                                        s_buf,
                                        g_buf,
                                    )?;
                                    if id < worst.id {
                                        heap.pop();
                                        heap.push(TopKEntry { score, id, addr });
                                    }
                                }
                            }
                        }
                    }
                    doc = scorer.advance();
                }
            }
            Ok(heap.into_vec())
        }

        fn search_all_exhaustive(
            &self,
            searcher: &Searcher,
            final_query: &dyn Query,
            max_hits: usize,
            s_buf: &mut Vec<u8>,
            g_buf: &mut Vec<u8>,
        ) -> Result<Vec<TopKEntry>> {
            let weight = final_query
                .weight(EnableScoring::enabled_from_searcher(searcher))
                .map_err(tantivy_err)?;
            let mut all: Vec<TopKEntry> = Vec::new();
            for (seg_ord, seg) in searcher.segment_readers().iter().enumerate() {
                entity_control::check().map_err(tantivy_err)?;
                let mut scorer = weight.scorer(seg, 1.0).map_err(tantivy_err)?;
                let alive = seg.alive_bitset();
                let (s_col, g_col) = self.open_segment_id_cols(seg)?;
                let mut doc = scorer.doc();
                while doc != TERMINATED {
                    entity_control::poll().map_err(tantivy_err)?;
                    if alive.is_none_or(|a| a.is_alive(doc)) {
                        if all.len() >= max_hits {
                            return Err(EntityError::HitLimitExceeded { limit: max_hits });
                        }
                        let score = scorer.score();
                        let addr = DocAddress::new(seg_ord as SegmentOrdinal, doc);
                        let id = self.read_entity_id_streaming(
                            searcher,
                            addr,
                            s_col.as_ref(),
                            g_col.as_ref(),
                            s_buf,
                            g_buf,
                        )?;
                        all.push(TopKEntry { score, id, addr });
                    }
                    doc = scorer.advance();
                }
            }
            Ok(all)
        }

        fn finalize_hits(
            &self,
            searcher: &Searcher,
            selected: Vec<TopKEntry>,
            include_fields: bool,
        ) -> Result<Vec<EntityHit>> {
            let mut hits = Vec::with_capacity(selected.len());
            for entry in selected {
                entity_control::poll().map_err(tantivy_err)?;
                let fields = if include_fields {
                    Some(self.load_hit_fields(searcher, entry.addr, &entry.id)?)
                } else {
                    None
                };
                hits.push(EntityHit {
                    id: entry.id,
                    score: entry.score,
                    rank: 0,
                    fields,
                });
            }

            hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));

            let mut prev_score: Option<f32> = None;
            let mut rank = 0usize;
            for (idx, hit) in hits.iter_mut().enumerate() {
                entity_control::poll().map_err(tantivy_err)?;
                if prev_score != Some(hit.score) {
                    rank = idx + 1;
                    prev_score = Some(hit.score);
                }
                hit.rank = rank;
            }
            Ok(hits)
        }

        /// Streams matching entities directly from segment scorers without materializing
        /// a hit vector.
        ///
        /// Term and phrase BM25F scorers stream postings without allocating document
        /// bitsets; regex, wildcard, and range queries construct Tantivy's per-segment
        /// match bitset (`ceil(max_doc / 8)` bytes) lazily as each segment is entered,
        /// so early termination skips unvisited segments.
        ///
        /// Invokes `on_hit` for each matching entity with its BM25F score (`rank == 0`).
        /// Returning `Ok(false)` stops iteration immediately. Enforces `opts.limit` and a
        /// global `max_hits` cap across all segments.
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
            if max_hits == 0 {
                return Err(EntityError::InvalidConfig("max_hits must be > 0".into()));
            }
            let effective_limit = opts.limit.filter(|&k| k <= max_hits);
            let weight = final_query
                .weight(EnableScoring::enabled_from_searcher(&searcher))
                .map_err(tantivy_err)?;

            let mut emitted = 0usize;
            let mut s_buf = Vec::new();
            let mut g_buf = Vec::new();

            for (seg_ord, seg) in searcher.segment_readers().iter().enumerate() {
                entity_control::check().map_err(tantivy_err)?;
                let mut scorer = weight.scorer(seg, 1.0).map_err(tantivy_err)?;
                let alive = seg.alive_bitset();
                let (s_col, g_col) = self.open_segment_id_cols(seg)?;

                let mut doc = scorer.doc();
                while doc != TERMINATED {
                    entity_control::poll().map_err(tantivy_err)?;
                    if alive.is_none_or(|a| a.is_alive(doc)) {
                        if let Some(lim) = effective_limit {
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
                            Some(self.load_hit_fields(&searcher, addr, &id)?)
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

        fn open_segment_id_cols(
            &self,
            seg: &tantivy::SegmentReader,
        ) -> Result<(Option<BytesColumn>, Option<BytesColumn>)> {
            if self.fields.use_fast_id_fields {
                let sc = seg
                    .fast_fields()
                    .bytes(self.fields.subject_name)
                    .map_err(tantivy_err)?;
                let gc: Option<BytesColumn> = seg
                    .fast_fields()
                    .str(self.fields.graph_name)
                    .map_err(tantivy_err)?
                    .map(Into::into);
                Ok((sc, gc))
            } else {
                Ok((None, None))
            }
        }

        #[cfg(test)]
        fn build_search_plan_legacy(
            &self,
            searcher: &Searcher,
            query: &str,
            opts: &EntitySearchOptions,
        ) -> Result<(Box<dyn Query>, FilterClauses)> {
            let active_fields = self.resolve_query_fields(opts.fields.as_deref())?;
            let mf_cfg = MultiFieldQueryConfig {
                fields: &active_fields,
                k1: self.config.bm25f.k1,
                doc_count_term: self.fields.doc_count_term(),
                present_field: self.fields.present,
            };
            let parsed = crate::lucene::parse_multi_field_legacy(query, searcher, &mf_cfg)
                .map_err(EntityError::QueryParse)?;
            let filters = self.build_filter_clauses(opts)?;
            Ok((parsed.query, filters))
        }

        fn build_search_plan(
            &self,
            searcher: &Searcher,
            query: &str,
            opts: &EntitySearchOptions,
            use_cache: bool,
        ) -> Result<(Box<dyn Query>, FilterClauses)> {
            let active_fields = self.resolve_query_fields(opts.fields.as_deref())?;
            let mf_cfg = MultiFieldQueryConfig {
                fields: &active_fields,
                k1: self.config.bm25f.k1,
                doc_count_term: self.fields.doc_count_term(),
                present_field: self.fields.present,
            };
            let cache = use_cache.then(|| Arc::clone(&self.bm25f_cache));
            let check = || entity_control::check().map_err(|e| e.to_string());
            check().map_err(EntityError::QueryParse)?;
            let parsed =
                parse_multi_field_with_cache(query, searcher, &mf_cfg, None, Some(&check), cache)
                    .map_err(EntityError::QueryParse)?;
            let filters = self.build_filter_clauses(opts)?;
            Ok((parsed.query, filters))
        }

        fn build_filter_clauses(&self, opts: &EntitySearchOptions) -> Result<FilterClauses> {
            let mut filters: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            if let Some(marker) = self.fields.doc_count_term() {
                filters.push((
                    Occur::Must,
                    Box::new(TermQuery::new(marker, IndexRecordOption::Basic)),
                ));
            }
            if let Some(subj) = &opts.subject {
                if self.format_version == ENTITY_FORMAT_VERSION {
                    filters.push((
                        Occur::Must,
                        Box::new(TermQuery::new(
                            Term::from_field_bytes(self.fields.subject, subj.as_bytes()),
                            IndexRecordOption::Basic,
                        )),
                    ));
                } else {
                    let terms: Vec<Term> = encode_legacy_subject_keys(subj)
                        .into_iter()
                        .map(|k| Term::from_field_bytes(self.fields.subject, &k))
                        .collect();
                    filters.push((Occur::Must, Box::new(TermSetQuery::new(terms))));
                }
            }
            if let Some(subjects) = &opts.subjects {
                let mut terms = Vec::with_capacity(subjects.len());
                for subject in subjects {
                    if self.format_version == ENTITY_FORMAT_VERSION {
                        terms.push(Term::from_field_bytes(
                            self.fields.subject,
                            subject.as_bytes(),
                        ));
                    } else {
                        terms.extend(
                            encode_legacy_subject_keys(subject)
                                .into_iter()
                                .map(|key| Term::from_field_bytes(self.fields.subject, &key)),
                        );
                    }
                }
                filters.push((Occur::Must, Box::new(TermSetQuery::new(terms))));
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

            Ok(filters)
        }

        fn combine_query_and_filters(
            parsed_query: Box<dyn Query>,
            filters: FilterClauses,
        ) -> Box<dyn Query> {
            if filters.is_empty() {
                return parsed_query;
            }
            let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::with_capacity(1 + filters.len());
            clauses.push((Occur::Must, parsed_query));
            for (occur, f) in filters {
                let unscored: Box<dyn Query> = match occur {
                    Occur::Must => Box::new(ConstScoreQuery::new(f, 0.0)),
                    _ => f,
                };
                clauses.push((occur, unscored));
            }
            Box::new(BooleanQuery::new(clauses))
        }

        fn build_search_query(
            &self,
            searcher: &Searcher,
            query: &str,
            opts: &EntitySearchOptions,
        ) -> Result<Box<dyn Query>> {
            let (parsed_query, filters) = self.build_search_plan(searcher, query, opts, true)?;
            Ok(Self::combine_query_and_filters(parsed_query, filters))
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

        fn decode_subject_bytes(&self, bytes: &[u8]) -> String {
            if self.format_version == ENTITY_FORMAT_VERSION {
                String::from_utf8_lossy(bytes).into_owned()
            } else {
                decode_legacy_subject_key(bytes)
            }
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
                let subject = self.decode_subject_bytes(s_buf);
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
                        .map(|b| self.decode_subject_bytes(b))
                        .or_else(|| v.as_str().map(str::to_owned))
                })
                .unwrap_or_default();
            let graph = tdoc
                .get_first(self.fields.graph)
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| DEFAULT_GRAPH_IRI.to_owned());
            Ok(EntityId { subject, graph })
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
        if let Some(raw_field) = fields.raw_fields {
            let encoded = encode_raw_fields(&doc.fields);
            tdoc.add_bytes(raw_field, &encoded);
        }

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

        // Extreme legal bounds validate cleanly
        let extreme = EntityConfig::new(vec![
            EntityFieldConfig::new("title", ["p1"]).with_boost(MAX_FIELD_BOOST),
        ])
        .with_bm25f(Bm25fParams {
            k1: MAX_BM25F_K1,
            b: 1.0,
        });
        assert!(extreme.validate().is_ok());

        // Empty fields
        assert!(EntityConfig::new(vec![]).validate().is_err());

        // Duplicate field names
        let dup = EntityConfig::new(vec![
            EntityFieldConfig::new("title", ["p1"]),
            EntityFieldConfig::new("title", ["p2"]),
        ]);
        assert!(dup.validate().is_err());

        // Reserved, boolean-keyword, and malformed field names
        for bad in [
            "", "1abc", "_s", "key", "a:b", "a b", "AND", "OR", "NOT", "TO",
        ] {
            let cfg = EntityConfig::new(vec![EntityFieldConfig::new(bad, ["p1"])]);
            assert!(cfg.validate().is_err(), "expected {bad:?} to be rejected");
        }

        // Invalid boosts and BM25F parameters (including f32::MAX overflow range)
        for bad_boost in [
            0.0,
            -1.0,
            f32::NAN,
            f32::INFINITY,
            f32::MAX,
            MAX_FIELD_BOOST * 2.0,
        ] {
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
        for bad_k1 in [-0.1, f32::NAN, f32::INFINITY, f32::MAX, MAX_BM25F_K1 * 2.0] {
            assert!(
                EntityConfig::single_field(None)
                    .with_bm25f(Bm25fParams {
                        k1: bad_k1,
                        b: 0.75,
                    })
                    .validate()
                    .is_err()
            );
        }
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
                max_pending_deletes: 0,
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

        let mut dicts = BTreeMap::new();
        dicts.insert("ja-dict".into(), "deadbeef".into());

        let bytes = encode_meta_with_dictionaries(ENTITY_FORMAT_VERSION, &cfg, &dicts).unwrap();
        let (ver, decoded, decoded_dicts) = decode_meta_with_dictionaries(&bytes).unwrap();
        assert_eq!(ver, ENTITY_FORMAT_VERSION);
        assert_eq!(decoded, cfg);
        assert_eq!(decoded_dicts, dicts);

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
                Err(EntityError::UnsupportedFormatVersion { found, .. }) if found == u64::from(unknown)
            ));
            let mut fake = Vec::new();
            fake.extend_from_slice(META_MAGIC);
            fake.extend_from_slice(&unknown.to_le_bytes());
            fake.extend_from_slice(&[0u8; 8]);
            let sum = crc32(&fake);
            fake.extend_from_slice(&sum.to_le_bytes());
            assert!(matches!(
                decode_meta(&fake),
                Err(EntityError::UnsupportedFormatVersion { found, .. }) if found == u64::from(unknown)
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
    fn routes_predicates_and_parses_payload_format_structurally() {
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

        assert_eq!(
            parse_payload_format(r#"{"format":2,"seq":42}"#),
            PayloadFormat::Version(2)
        );
        assert_eq!(
            parse_payload_format(r#"{"nested":{"format":99},"format":3}"#),
            PayloadFormat::Version(3)
        );
        assert_eq!(
            parse_payload_format(r#"{"note":"\"format\":99","seq":1}"#),
            PayloadFormat::Absent
        );
        assert_eq!(
            parse_payload_format(r#"{"format":4294967296}"#),
            PayloadFormat::OutOfRange("4294967296".into())
        );
        assert!(matches!(
            parse_payload_format(r#"{"format":-1}"#),
            PayloadFormat::Malformed(_)
        ));
        assert!(matches!(
            parse_payload_format(r#"{"format":"3"}"#),
            PayloadFormat::Malformed(_)
        ));
        assert!(matches!(
            parse_payload_format(r#"{"format":3.5}"#),
            PayloadFormat::Malformed(_)
        ));
        assert!(matches!(
            parse_payload_format(r#"not json"#),
            PayloadFormat::Malformed(_)
        ));
        assert!(matches!(
            parse_payload_format(r#"{"format":3,"format":3}"#),
            PayloadFormat::Malformed(_)
        ));
        assert!(matches!(
            parse_payload_format(r#"{"format":3} trailing"#),
            PayloadFormat::Malformed(_)
        ));
    }

    #[test]
    fn lossless_raw_fields_and_legacy_subject_key_round_trip() {
        let mut fields = BTreeMap::new();
        fields.insert(
            "title".into(),
            vec!["quokka_alpha".into(), "quokka_beta".into(), String::new()],
        );
        let bytes = encode_raw_fields(&fields);
        assert_eq!(decode_raw_fields(&bytes).unwrap(), fields);

        // NamedNode term key
        assert_eq!(
            decode_legacy_subject_key(b"<http://example.org/item"),
            "http://example.org/item"
        );
        // Binary blank node keys with non-UTF-8 bytes remain distinct and lossless
        let bn1 = [b'_', 0xFF, 0xFE, 0x00, 0x01, 0x80, 0x81, 0x82, 0x83];
        let bn2 = [b'_', 0xFF, 0xFD, 0x00, 0x01, 0x80, 0x81, 0x82, 0x83];
        let d1 = decode_legacy_subject_key(&bn1);
        let d2 = decode_legacy_subject_key(&bn2);
        assert_ne!(d1, d2);
        assert_eq!(d1, "_:bfffe000180818283");
        assert!(encode_legacy_subject_keys(&d1).contains(&bn1.to_vec()));
        assert!(encode_legacy_subject_keys(&d2).contains(&bn2.to_vec()));

        // Real IRI colliding with the rawkey prefix still round-trips unambiguously to `<iri`
        let raw_iri = "urn:x-sparkles:rawkey:61";
        assert_eq!(
            decode_legacy_subject_key(b"<urn:x-sparkles:rawkey:61"),
            raw_iri
        );
        let cands = encode_legacy_subject_keys(raw_iri);
        assert!(cands.contains(&b"<urn:x-sparkles:rawkey:61".to_vec()));
        assert!(!cands.contains(&b"a".to_vec()));

        // Real IRI whose hex payload matches a canonical blank-node key (`_:b80`) must NOT
        // match the blank node's raw bytes (`0x5f || u64_be(0x80)`).
        let bn80 = [b'_', 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80];
        let bn80_iri = "urn:x-sparkles:rawkey:5f0000000000000080";
        assert_eq!(decode_legacy_subject_key(&bn80), "_:b80");
        let bn80_iri_cands = encode_legacy_subject_keys(bn80_iri);
        assert!(bn80_iri_cands.contains(&format!("<{bn80_iri}").into_bytes()));
        assert!(!bn80_iri_cands.contains(&bn80.to_vec()));

        // Non-canonical raw binary key still round-trips via `urn:x-sparkles:rawkey:...`
        let non_canonical = [b'(', 0xFF, 0xFE];
        let encoded_nc = decode_legacy_subject_key(&non_canonical);
        assert_eq!(encoded_nc, "urn:x-sparkles:rawkey:28fffe");
        assert!(encode_legacy_subject_keys(&encoded_nc).contains(&non_canonical.to_vec()));

        // Legacy F03 literal vocabulary key decoding (`"lex\xFF@lang`)
        assert_eq!(
            decode_legacy_literal_key(b"\"Brown Bears\xFF@en"),
            Some("Brown Bears".into())
        );
        assert_eq!(
            decode_legacy_literal_key(b"\"Plain String\xFF"),
            Some("Plain String".into())
        );
    }

    /// R4 P2 #1: Both pre-publish (`write_staged_meta`) and post-publish (after `rename`
    /// or `hard_link`) failures leave regular targets and `"."` clean and retryable.
    #[cfg(feature = "text")]
    #[test]
    fn create_failure_injection_leaves_target_retryable_for_regular_and_cwd() {
        const CHILD_ENV: &str = "SPARKLES_TEXT_ENTITY_CWD_RETRY_CHILD";
        let budget = EntityMemoryBudget {
            writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
            ..EntityMemoryBudget::default()
        };
        let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);

        if std::env::var_os(CHILD_ENV).is_some() {
            // Running inside a fresh empty working directory: inject both pre-publish
            // and post-publish failures on `create(".")`, verifying `.` is left empty
            // and an immediate retry succeeds and reopens via `"."`.
            for (fail_stage, fail_post) in [(true, false), (false, true)] {
                index_impl::TEST_FAIL_STAGE_META.with(|f| f.set(fail_stage));
                index_impl::TEST_FAIL_AFTER_PUBLISH.with(|f| f.set(fail_post));
                assert!(EntityIndex::create_with_budget(".", cfg.clone(), budget).is_err());
                assert!(
                    std::fs::read_dir(".").unwrap().next().is_none(),
                    "failed create(\".\") must leave cwd empty (stage={fail_stage}, post={fail_post})"
                );
            }
            {
                let mut idx = EntityIndex::create_with_budget(".", cfg, budget).unwrap();
                idx.upsert_entity(
                    EntityDocument::new(EntityId::new("ex:cwd_retry")).with_field("title", "ok"),
                )
                .unwrap();
                idx.commit().unwrap();
            }
            let reopened = EntityIndex::open(".").unwrap();
            assert_eq!(reopened.num_entities().unwrap(), 1);
            return;
        }

        let pid = std::process::id();
        let base = std::env::temp_dir().join(format!("sparkles-text-fail-inject-{pid}"));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        // 1. Existing empty directory: both pre-publish and post-publish failures leave
        //    the directory empty and immediately retryable.
        let existing = base.join("existing");
        std::fs::create_dir(&existing).unwrap();
        for (fail_stage, fail_post) in [(true, false), (false, true)] {
            index_impl::TEST_FAIL_STAGE_META.with(|f| f.set(fail_stage));
            index_impl::TEST_FAIL_AFTER_PUBLISH.with(|f| f.set(fail_post));
            assert!(EntityIndex::create_with_budget(&existing, cfg.clone(), budget).is_err());
            assert!(existing.is_dir());
            assert!(std::fs::read_dir(&existing).unwrap().next().is_none());
        }
        {
            let mut idx = EntityIndex::create_with_budget(&existing, cfg.clone(), budget).unwrap();
            idx.upsert_entity(
                EntityDocument::new(EntityId::new("ex:existing")).with_field("title", "retry"),
            )
            .unwrap();
            idx.commit().unwrap();
        }
        assert_eq!(
            EntityIndex::open_read_only(&existing)
                .unwrap()
                .num_entities()
                .unwrap(),
            1
        );

        // 2. Non-existent target directory: both pre-publish and post-publish failures
        //    restore target to non-existent and immediate retry succeeds.
        let missing = base.join("missing");
        for (fail_stage, fail_post) in [(true, false), (false, true)] {
            index_impl::TEST_FAIL_STAGE_META.with(|f| f.set(fail_stage));
            index_impl::TEST_FAIL_AFTER_PUBLISH.with(|f| f.set(fail_post));
            assert!(EntityIndex::create_with_budget(&missing, cfg.clone(), budget).is_err());
            assert!(
                !missing.exists(),
                "non-existent target must be restored on failure (stage={fail_stage}, post={fail_post})"
            );
        }
        {
            let mut idx = EntityIndex::create_with_budget(&missing, cfg, budget).unwrap();
            idx.upsert_entity(
                EntityDocument::new(EntityId::new("ex:missing")).with_field("title", "retry"),
            )
            .unwrap();
            idx.commit().unwrap();
        }
        assert_eq!(
            EntityIndex::open_read_only(&missing)
                .unwrap()
                .num_entities()
                .unwrap(),
            1
        );

        // 3. Isolated child process tests `create(".")` failure + retry in its own cwd.
        let cwd_dir = base.join("cwd");
        std::fs::create_dir(&cwd_dir).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "entity::tests::create_failure_injection_leaves_target_retryable_for_regular_and_cwd",
                "--nocapture",
                "--test-threads=1",
            ])
            .current_dir(&cwd_dir)
            .env(CHILD_ENV, "1")
            .status()
            .unwrap();
        let _ = std::fs::remove_dir_all(&base);
        assert!(status.success(), "cwd retry child failed with {status}");
    }

    /// R5 P2 (Unix): If retry A opens an abandoned `.entity.init.lock` and pauses while
    /// retry B unlinks and replaces it with a new lock inode, retry A must detect the
    /// `(dev, ino)` mismatch after `try_lock()` and abort without deleting B's live files.
    #[cfg(all(feature = "text", unix))]
    #[test]
    fn recovery_aborts_when_lock_inode_is_replaced_by_another_creator() {
        use std::io::Write;
        use std::sync::{Arc, Barrier};

        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("sparkles-text-lock-race-{pid}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Populate abandoned init (inode 1)
        std::fs::write(dir.join("meta.json"), b"abandoned-meta").unwrap();
        std::fs::write(dir.join(".entity.meta.staged"), b"abandoned-staged").unwrap();
        std::fs::write(dir.join(".entity.init.lock"), b"abandoned-nonce").unwrap();

        let opened_old = Arc::new(Barrier::new(2));
        let replaced = Arc::new(Barrier::new(2));

        let dir_a = dir.clone();
        let opened_a = Arc::clone(&opened_old);
        let replaced_a = Arc::clone(&replaced);
        let handle_a = std::thread::spawn(move || {
            index_impl::TEST_ON_RECOVERY_LOCK_OPEN.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    opened_a.wait();
                    replaced_a.wait();
                }));
            });
            let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);
            let budget = EntityMemoryBudget {
                writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
                ..EntityMemoryBudget::default()
            };
            EntityIndex::create_with_budget(&dir_a, cfg, budget)
        });

        // Wait until retry A has opened inode 1, then simulate retry B recovering the dir
        // and holding a fresh replacement lock (inode 2) with B's in-flight files.
        opened_old.wait();
        std::fs::remove_file(dir.join("meta.json")).unwrap();
        std::fs::remove_file(dir.join(".entity.meta.staged")).unwrap();
        std::fs::remove_file(dir.join(".entity.init.lock")).unwrap();

        let mut lock_b = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.join(".entity.init.lock"))
            .unwrap();
        lock_b.try_lock().unwrap();
        lock_b.write_all(b"live-b-nonce").unwrap();
        std::fs::write(dir.join("meta.json"), b"live-b-meta").unwrap();
        std::fs::write(dir.join(".entity.meta.staged"), b"live-b-staged").unwrap();

        // Resume retry A: its `try_lock()` succeeds on unlinked inode 1, but `same_lock_file`
        // detects the mismatch against inode 2 and aborts cleanly.
        replaced.wait();
        let res_a = handle_a.join().unwrap();
        assert!(
            res_a.is_err(),
            "retry A must abort when `.entity.init.lock` was replaced"
        );

        // Verify all of retry B's live files are completely untouched
        assert_eq!(
            std::fs::read(dir.join("meta.json")).unwrap(),
            b"live-b-meta"
        );
        assert_eq!(
            std::fs::read(dir.join(".entity.meta.staged")).unwrap(),
            b"live-b-staged"
        );
        assert_eq!(
            std::fs::read(dir.join(".entity.init.lock")).unwrap(),
            b"live-b-nonce"
        );

        drop(lock_b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R8 P2/P3 (Windows): Verifies missing and existing empty destinations (including
    /// post-publish rollback without close-then-delete), nonempty abandoned marker recovery,
    /// live `FILE_SHARE_DELETE` lock exclusion, and recovery after a replacement creator
    /// abandons its marker.
    #[cfg(all(feature = "text", windows))]
    #[test]
    fn windows_recovery_handles_nonempty_marker_live_lock_and_replacement() {
        use std::io::Write;
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_SHARE_DELETE: u32 = 0x4;
        let pid = std::process::id();
        let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);
        let budget = EntityMemoryBudget {
            writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
            ..EntityMemoryBudget::default()
        };

        // 1. Missing and existing empty destinations: post-publish rollback unlinks
        //    `.entity.init.lock` before closing its handle and leaves target retryable,
        //    and successful creation removes `.entity.init.lock`.
        let base = std::env::temp_dir().join(format!("sparkles-text-win-create-{pid}"));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let missing = base.join("missing");
        index_impl::TEST_FAIL_AFTER_PUBLISH.with(|f| f.set(true));
        assert!(EntityIndex::create_with_budget(&missing, cfg.clone(), budget).is_err());
        assert!(!missing.exists());
        {
            let mut idx = EntityIndex::create_with_budget(&missing, cfg.clone(), budget).unwrap();
            assert!(!missing.join(".entity.init.lock").exists());
            idx.upsert_entity(
                EntityDocument::new(EntityId::new("ex:win-missing")).with_field("title", "ok"),
            )
            .unwrap();
            idx.commit().unwrap();
        }
        assert_eq!(
            EntityIndex::open_read_only(&missing)
                .unwrap()
                .num_entities()
                .unwrap(),
            1
        );

        let existing = base.join("existing");
        std::fs::create_dir(&existing).unwrap();
        index_impl::TEST_FAIL_AFTER_PUBLISH.with(|f| f.set(true));
        assert!(EntityIndex::create_with_budget(&existing, cfg.clone(), budget).is_err());
        assert!(existing.is_dir());
        assert!(std::fs::read_dir(&existing).unwrap().next().is_none());
        {
            let mut idx = EntityIndex::create_with_budget(&existing, cfg.clone(), budget).unwrap();
            assert!(!existing.join(".entity.init.lock").exists());
            idx.upsert_entity(
                EntityDocument::new(EntityId::new("ex:win-existing")).with_field("title", "ok"),
            )
            .unwrap();
            idx.commit().unwrap();
        }
        assert_eq!(
            EntityIndex::open_read_only(&existing)
                .unwrap()
                .num_entities()
                .unwrap(),
            1
        );

        // 2. Nonempty abandoned marker is cleanly recovered (unlinked before handle close)
        let abandoned = base.join("abandoned");
        std::fs::create_dir(&abandoned).unwrap();
        std::fs::write(abandoned.join("meta.json"), b"abandoned-meta").unwrap();
        std::fs::write(abandoned.join(".entity.meta.staged"), b"abandoned-staged").unwrap();
        std::fs::write(abandoned.join(".entity.init.lock"), b"abandoned-nonce-123").unwrap();
        {
            let mut idx = EntityIndex::create_with_budget(&abandoned, cfg.clone(), budget).unwrap();
            assert!(!abandoned.join(".entity.init.lock").exists());
            idx.upsert_entity(
                EntityDocument::new(EntityId::new("ex:win")).with_field("title", "recovered"),
            )
            .unwrap();
            idx.commit().unwrap();
        }
        assert_eq!(
            EntityIndex::open_read_only(&abandoned)
                .unwrap()
                .num_entities()
                .unwrap(),
            1
        );

        // 3. Live creator holding `FILE_SHARE_DELETE` lock blocks concurrent recovery
        //    without deleting its files; once it drops without publishing `entity.meta`
        //    (simulated crash), the abandoned replacement marker remains recoverable.
        let live = base.join("live");
        std::fs::create_dir(&live).unwrap();
        let lock_path = live.join(".entity.init.lock");
        let mut live_lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_DELETE)
            .open(&lock_path)
            .unwrap();
        live_lock.try_lock().unwrap();
        live_lock.write_all(b"live-b-nonce-456").unwrap();
        std::fs::write(live.join("meta.json"), b"live-b-meta").unwrap();
        std::fs::write(live.join(".entity.meta.staged"), b"live-b-staged").unwrap();

        assert!(EntityIndex::create_with_budget(&live, cfg.clone(), budget).is_err());
        assert_eq!(
            std::fs::read(live.join("meta.json")).unwrap(),
            b"live-b-meta"
        );
        assert_eq!(
            std::fs::read(live.join(".entity.meta.staged")).unwrap(),
            b"live-b-staged"
        );
        assert!(lock_path.exists());

        // Simulate abrupt exit of replacement creator: lock closes while marker remains
        // on disk, and a subsequent create recovers it cleanly.
        drop(live_lock);
        assert!(lock_path.exists());
        {
            let mut idx = EntityIndex::create_with_budget(&live, cfg.clone(), budget).unwrap();
            assert!(!lock_path.exists());
            idx.upsert_entity(
                EntityDocument::new(EntityId::new("ex:win-after-crash")).with_field("title", "ok"),
            )
            .unwrap();
            idx.commit().unwrap();
        }
        assert_eq!(
            EntityIndex::open_read_only(&live)
                .unwrap()
                .num_entities()
                .unwrap(),
            1
        );

        // 4. Pause rollback right BEFORE `remove_file(.entity.init.lock)` (live lock
        //    exclusion) AND right AFTER `remove_file` / BEFORE `drop(init_lock_file)`
        //    (post-unlink / pre-close window): a competing replacement created during
        //    POSIX-delete name reuse survives old handle close, and under classic
        //    delete-pending semantics creation succeeds cleanly once the handle closes.
        let timeout = std::time::Duration::from_secs(5);
        let interleave = base.join("interleave");
        std::fs::create_dir(&interleave).unwrap();
        let (paused_tx, paused_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let (rb_post_tx, rb_post_rx) = std::sync::mpsc::channel();
        let (rb_post_resume_tx, rb_post_resume_rx) = std::sync::mpsc::channel();
        let dir_a = interleave.clone();
        let cfg_a = cfg.clone();
        let handle_a = std::thread::spawn(move || {
            index_impl::TEST_FAIL_AFTER_PUBLISH.with(|f| f.set(true));
            index_impl::TEST_ON_ROLLBACK_LOCK_REMOVE.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    let _ = paused_tx.send(());
                    resume_rx
                        .recv_timeout(timeout)
                        .expect("timed out waiting to resume rollback unlink");
                }));
            });
            index_impl::TEST_ON_ROLLBACK_LOCK_POST_UNLINK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    let _ = rb_post_tx.send(());
                    rb_post_resume_rx
                        .recv_timeout(timeout)
                        .expect("timed out waiting to resume rollback close");
                }));
            });
            EntityIndex::create_with_budget(&dir_a, cfg_a, budget)
        });

        paused_rx
            .recv_timeout(timeout)
            .expect("rollback pre-unlink pause hook did not fire");
        assert!(
            EntityIndex::create_with_budget(&interleave, cfg.clone(), budget).is_err(),
            "competing creator must not claim destination while rollback holds live lock"
        );
        resume_tx.send(()).unwrap();

        rb_post_rx
            .recv_timeout(timeout)
            .expect("rollback post-unlink pause hook did not fire");
        let early_rb_repl = EntityIndex::create_with_budget(&interleave, cfg.clone(), budget);
        rb_post_resume_tx.send(()).unwrap();

        let err_a = match handle_a.join().unwrap() {
            Err(e) => e,
            Ok(_) => panic!("expected injected post-publish error"),
        };
        assert!(
            matches!(err_a, EntityError::Io(ref e) if e.to_string().contains("injected post-publish create failure")),
            "expected injected post-publish error, got {err_a:?}"
        );

        {
            let mut idx = match early_rb_repl {
                Ok(idx) => idx,
                Err(_) => {
                    EntityIndex::create_with_budget(&interleave, cfg.clone(), budget).unwrap()
                }
            };
            assert!(!interleave.join(".entity.init.lock").exists());
            idx.upsert_entity(
                EntityDocument::new(EntityId::new("ex:win-interleave")).with_field("title", "ok"),
            )
            .unwrap();
            idx.commit().unwrap();
        }
        assert_eq!(
            EntityIndex::open_read_only(&interleave)
                .unwrap()
                .num_entities()
                .unwrap(),
            1
        );

        // 5. Pause `recover_abandoned_init` right BEFORE `remove_file(.entity.init.lock)`
        //    while the live recovery handle is open, AND right AFTER `remove_file` /
        //    BEFORE `drop(lock_file)` to verify both Windows POSIX-delete replacement
        //    survival and classic delete-pending abandoned-marker recovery.
        let rec_interleave = base.join("rec-interleave");
        std::fs::create_dir(&rec_interleave).unwrap();
        std::fs::write(rec_interleave.join("meta.json"), b"old-abandoned-meta").unwrap();
        std::fs::write(
            rec_interleave.join(".entity.meta.staged"),
            b"old-abandoned-staged",
        )
        .unwrap();
        std::fs::write(rec_interleave.join(".entity.init.lock"), b"old-abandoned-a").unwrap();

        let (rec_paused_tx, rec_paused_rx) = std::sync::mpsc::channel();
        let (rec_resume_tx, rec_resume_rx) = std::sync::mpsc::channel();
        let (post_unlink_tx, post_unlink_rx) = std::sync::mpsc::channel();
        let (post_resume_tx, post_resume_rx) = std::sync::mpsc::channel();
        let dir_rec = rec_interleave.clone();
        let cfg_rec = cfg.clone();
        let handle_rec = std::thread::spawn(move || {
            index_impl::TEST_ON_ROLLBACK_LOCK_REMOVE.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    let _ = rec_paused_tx.send(());
                    rec_resume_rx
                        .recv_timeout(timeout)
                        .expect("timed out waiting to resume recovery unlink");
                }));
            });
            index_impl::TEST_ON_ROLLBACK_LOCK_POST_UNLINK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    let _ = post_unlink_tx.send(());
                    post_resume_rx
                        .recv_timeout(timeout)
                        .expect("timed out waiting to resume recovery close");
                }));
            });
            // Stop after recovery during staging if no early replacement claimed the dir.
            index_impl::TEST_FAIL_STAGE_META.with(|f| f.set(true));
            EntityIndex::create_with_budget(&dir_rec, cfg_rec, budget)
        });

        rec_paused_rx
            .recv_timeout(timeout)
            .expect("recovery pre-unlink pause hook did not fire");
        assert!(
            EntityIndex::create_with_budget(&rec_interleave, cfg.clone(), budget).is_err(),
            "competing creator must not claim destination while recovery holds live lock"
        );
        rec_resume_tx.send(()).unwrap();

        // Post-unlink / pre-close window: under Windows POSIX-delete semantics a
        // replacement creator may already reuse the name and must survive `drop(lock_file)`;
        // under classic delete-pending semantics creation fails until `drop(lock_file)`.
        post_unlink_rx
            .recv_timeout(timeout)
            .expect("recovery post-unlink pause hook did not fire");
        let early_repl = EntityIndex::create_with_budget(&rec_interleave, cfg.clone(), budget);
        post_resume_tx.send(()).unwrap();

        let err_rec = match handle_rec.join().unwrap() {
            Err(e) => e,
            Ok(_) => panic!("expected old recovery worker to fail"),
        };

        match early_repl {
            Ok(mut idx) => {
                // Early replacement claimed `rec_interleave` before `handle_rec` re-checked
                // emptiness, so `handle_rec` legitimately returns a non-empty target error
                // before reaching `TEST_FAIL_STAGE_META`, and `idx` survives handle close.
                assert!(
                    matches!(err_rec, EntityError::Index(ref msg) if msg.contains("is not empty")),
                    "expected non-empty target error after early replacement, got {err_rec:?}"
                );
                assert!(!rec_interleave.join(".entity.init.lock").exists());
                idx.upsert_entity(
                    EntityDocument::new(EntityId::new("ex:win-rec-posix"))
                        .with_field("title", "ok"),
                )
                .unwrap();
                idx.commit().unwrap();
                assert_eq!(
                    EntityIndex::open_read_only(&rec_interleave)
                        .unwrap()
                        .num_entities()
                        .unwrap(),
                    1
                );
            }
            Err(_) => {
                // Classic delete-pending blocked early replacement until `drop(lock_file)`,
                // so `handle_rec` proceeded to staging and hit the injected metadata error.
                assert!(
                    matches!(err_rec, EntityError::Io(ref e) if e.to_string().contains("injected pre-publish metadata write failure")),
                    "expected injected pre-publish metadata error, got {err_rec:?}"
                );
                assert!(std::fs::read_dir(&rec_interleave).unwrap().next().is_none());
                // Replacement creator abandons a fresh nonempty marker; subsequent create recovers it
                let repl_lock_path = rec_interleave.join(".entity.init.lock");
                let mut repl_lock = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .share_mode(FILE_SHARE_DELETE)
                    .open(&repl_lock_path)
                    .unwrap();
                repl_lock.try_lock().unwrap();
                repl_lock.write_all(b"replacement-abandoned-b").unwrap();
                std::fs::write(rec_interleave.join("meta.json"), b"repl-meta").unwrap();
                std::fs::write(rec_interleave.join(".entity.meta.staged"), b"repl-staged").unwrap();
                drop(repl_lock);
                assert!(repl_lock_path.exists());

                {
                    let mut idx =
                        EntityIndex::create_with_budget(&rec_interleave, cfg, budget).unwrap();
                    assert!(!repl_lock_path.exists());
                    idx.upsert_entity(
                        EntityDocument::new(EntityId::new("ex:win-rec-repl"))
                            .with_field("title", "ok"),
                    )
                    .unwrap();
                    idx.commit().unwrap();
                }
                assert_eq!(
                    EntityIndex::open_read_only(&rec_interleave)
                        .unwrap()
                        .num_entities()
                        .unwrap(),
                    1
                );
            }
        }

        // 6. `move_file_no_clobber_windows` (`MoveFileExW` with `dwFlags = 0`) moves cleanly
        //    into a fresh path and returns `AlreadyExists` preserving sentinel bytes on collision.
        let move_dir = base.join("move-fallback");
        std::fs::create_dir(&move_dir).unwrap();
        let src_fresh = move_dir.join("src-fresh.bin");
        let fresh_dst = move_dir.join("fresh.bin");
        let src_collide = move_dir.join("src-collide.bin");
        let existing_dst = move_dir.join("existing.bin");
        std::fs::write(&src_fresh, b"new-staged-bytes").unwrap();
        std::fs::write(&src_collide, b"collision-bytes").unwrap();
        std::fs::write(&existing_dst, b"do-not-overwrite").unwrap();

        index_impl::move_file_no_clobber_windows(&src_fresh, &fresh_dst).unwrap();
        assert!(!src_fresh.exists());
        assert_eq!(std::fs::read(&fresh_dst).unwrap(), b"new-staged-bytes");

        let err =
            index_impl::move_file_no_clobber_windows(&src_collide, &existing_dst).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&existing_dst).unwrap(), b"do-not-overwrite");
        assert_eq!(std::fs::read(&src_collide).unwrap(), b"collision-bytes");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(feature = "text")]
    #[test]
    fn cancelled_union_df_never_changes_the_next_search_score() {
        fn build() -> EntityIndex {
            let cfg = EntityConfig::new(vec![
                EntityFieldConfig::new("title", ["ex:title"]),
                EntityFieldConfig::new("summary", ["ex:summary"]),
                EntityFieldConfig::new("body", ["ex:body"]),
            ]);
            let mut index = EntityIndex::in_ram(cfg).unwrap();
            // "common" uses the full heap union. "skew" uses inclusion-exclusion,
            // with two smaller posting lists outside the largest list.
            let docs = (0..1600).map(|i| {
                EntityDocument::new(EntityId::new(format!("ex:s{i}")))
                    .with_field("title", if i < 1320 { "common skew" } else { "common" })
                    .with_field(
                        "summary",
                        if (1320..1460).contains(&i) {
                            "common skew"
                        } else {
                            "common"
                        },
                    )
                    .with_field("body", if i >= 1460 { "common skew" } else { "common" })
            });
            index.index_entities_streaming(docs).unwrap();
            index.commit().unwrap();
            assert_eq!(index.segment_count(), 1);
            index
        }

        let opts = EntitySearchOptions::new().with_limit(3);
        let mut index = build();
        let scores = |hits: Vec<EntityHit>| {
            hits.into_iter()
                .map(|h| (h.id, h.score.to_bits()))
                .collect::<Vec<_>>()
        };
        for term in ["common", "skew"] {
            let mut polls = 0;
            let fresh = build();
            let reference = fresh
                .search_controlled(term, &opts, |_| {
                    polls += 1;
                    Ok::<_, ()>(())
                })
                .unwrap()
                .unwrap();
            let expected = scores(reference);
            assert_eq!(expected.len(), 3);
            assert!(fresh.bm25f_cache_stats().union_df_misses > 0);
            for cancel_at in 1..=polls {
                index.set_bm25f_cache(std::sync::Arc::new(crate::bm25f::Bm25fStatsCache::new()));
                let mut step = 0;
                let interrupted = index.search_controlled(term, &opts, |_| {
                    step += 1;
                    if step == cancel_at {
                        Err("cancelled")
                    } else {
                        Ok(())
                    }
                });
                assert_eq!(interrupted.unwrap_err(), "cancelled");
                // Retain both cache levels across the cancellation and retry.
                let actual = scores(index.search(term, &opts).unwrap());
                assert_eq!(
                    actual, expected,
                    "{term} cancelled at poll {cancel_at}/{polls}"
                );
            }
        }
    }

    #[cfg(feature = "text")]
    #[test]
    fn warm_entity_filter_reserves_one_bitset_per_term_set_before_scoring() {
        let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["ex:title"])]);
        let mut index = EntityIndex::in_ram(cfg).unwrap();
        let docs = (0..1025).map(|i| {
            EntityDocument::new(EntityId::in_graph(format!("ex:s{i}"), "ex:g"))
                .with_field("title", "common")
        });
        index.index_entities_streaming(docs).unwrap();
        index.commit().unwrap();
        let mut opts = EntitySearchOptions::new().with_limit(1);
        opts.graph = GraphFilter::Only(vec!["ex:g".into()]);
        let bytes = 1025usize.div_ceil(64) * size_of::<u64>();
        for sets in [1, 2] {
            if sets == 2 {
                opts.subjects = Some(vec!["ex:s0".into()]);
            }
            let warm = index.search("common", &opts).unwrap();
            assert_eq!(warm.len(), 1);
            let mut remaining = sets * bytes - 1;
            let refused = index.search_controlled("common", &opts, |n| {
                remaining = remaining.checked_sub(n).ok_or("memory")?;
                Ok::<_, &str>(())
            });
            assert_eq!(refused.unwrap_err(), "memory");
            let mut charged = 0;
            let hits = index
                .search_controlled("common", &opts, |n| {
                    charged += n;
                    Ok::<_, ()>(())
                })
                .unwrap()
                .unwrap();
            assert_eq!(charged, sets * bytes);
            assert_eq!(hits, warm);
        }
    }

    /// R2-P3: Differential parity between exact-signature cached BM25F union DF +
    /// tie-preserving Block-Max WAND and the uncached exhaustive reference across
    /// multi-field subsets, mixed analyzers, exact tie-breaking at cutoff across blocks,
    /// deletions, graph/subject filters, and segment merge.
    #[cfg(feature = "text")]
    #[test]
    fn bm25f_wand_and_exact_signature_cache_match_exhaustive_through_deletes_and_merge() {
        let budget = EntityMemoryBudget {
            writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
            ..EntityMemoryBudget::default()
        };
        let cfg = EntityConfig::new(vec![
            EntityFieldConfig::new("title", ["ex:title"])
                .with_analyzer(Analyzer::EnglishLucene)
                .with_boost(3.0)
                .with_b(0.5),
            EntityFieldConfig::new("summary", ["ex:summary"])
                .with_boost(1.5)
                .with_b(0.75),
            EntityFieldConfig::new("body", ["ex:body"])
                .with_boost(1.0)
                .with_b(0.8),
        ]);
        let mut idx = EntityIndex::in_ram_with_budget(cfg, budget).unwrap();
        idx.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy))
            .unwrap();

        // Build 3 segments totaling 600 entities (>4 Tantivy blocks of 128 docs) so
        // Block-Max WAND crosses multiple blocks and multiple segments.
        for seg in 0..3usize {
            let mut batch = Vec::with_capacity(200);
            for local in 0..200usize {
                let i = seg * 200 + local;
                let graph = if i % 7 == 0 {
                    "ex:g1"
                } else if i % 11 == 0 {
                    "ex:g2"
                } else {
                    DEFAULT_GRAPH_IRI
                };
                // Place deliberately smaller EntityIds (`ex:a_tie_...`) in the FINAL
                // segment/block with identical scores to `ex:z_tie_...` in segment 0 so
                // any tie-pruning bug at equality would drop them!
                let (subj, title, summary, body) = if i < 20 {
                    (
                        format!("ex:z_tie_{i:04}"),
                        "running quantum".to_owned(),
                        "quantum".to_owned(),
                        "common".to_owned(),
                    )
                } else if i >= 580 {
                    (
                        format!("ex:a_tie_{i:04}"),
                        "running quantum".to_owned(),
                        "quantum".to_owned(),
                        "common".to_owned(),
                    )
                } else if i % 40 == 5 {
                    (
                        format!("ex:hi_{i:04}"),
                        "running quantum quokka quokka".to_owned(),
                        "quantum rare".to_owned(),
                        "common rare filler".to_owned(),
                    )
                } else if i % 5 == 0 {
                    (
                        format!("ex:mid_{i:04}"),
                        "running".to_owned(),
                        "quantum".to_owned(),
                        "common alpha beta gamma delta epsilon".to_owned(),
                    )
                } else {
                    (
                        format!("ex:low_{i:04}"),
                        "filler".to_owned(),
                        "other".to_owned(),
                        "common filler one two three four five six seven eight nine ten".to_owned(),
                    )
                };
                batch.push(
                    EntityDocument::new(EntityId::in_graph(subj, graph))
                        .with_field("title", title)
                        .with_field("summary", summary)
                        .with_field("body", body),
                );
            }
            idx.index_entities_streaming(batch).unwrap();
            idx.commit().unwrap();
        }

        let assert_parity = |index: &EntityIndex, label: &str| {
            let queries = [
                "common",
                "quantum",
                "running",
                "common rare",
                "running quantum rare",
                "running^2.5 quantum^0.5 rare",
                "title:running body:common",
                "quantum^0",
            ];
            let field_subsets: [Option<Vec<String>>; 5] = [
                None,
                Some(vec!["title".into()]),
                Some(vec!["title".into(), "summary".into()]),
                Some(vec!["summary".into(), "body".into()]),
                Some(vec!["body".into(), "title".into()]),
            ];
            let graphs = [
                GraphFilter::All,
                GraphFilter::Default,
                GraphFilter::NamedOnly,
                GraphFilter::Only(vec!["ex:g1".into()]),
            ];
            for q in queries {
                for fields in &field_subsets {
                    if q.contains(':')
                        && let Some(fs) = fields
                        && !(fs.iter().any(|f| f == "title") && fs.iter().any(|f| f == "body"))
                    {
                        continue;
                    }
                    for limit in [1usize, 5, 12, 30] {
                        let mut opts = EntitySearchOptions::new().with_limit(limit);
                        opts.fields = fields.clone();
                        // Run twice to exercise both cold and warm cached Block-Max WAND paths.
                        for pass in 0..2 {
                            let got = index.search(q, &opts).unwrap();
                            let expected = index.search_exhaustive_uncached(q, &opts).unwrap();
                            assert_eq!(
                                got.len(),
                                expected.len(),
                                "{label} pass={pass} q={q:?} fields={fields:?} k={limit}: len mismatch"
                            );
                            for (g, e) in got.iter().zip(&expected) {
                                assert_eq!(
                                    g.id, e.id,
                                    "{label} pass={pass} q={q:?} fields={fields:?} k={limit}: id mismatch"
                                );
                                assert_eq!(
                                    g.score.to_bits(),
                                    e.score.to_bits(),
                                    "{label} pass={pass} q={q:?} fields={fields:?} k={limit}: score mismatch ({} vs {})",
                                    g.score,
                                    e.score
                                );
                                assert_eq!(
                                    g.rank, e.rank,
                                    "{label} pass={pass} q={q:?} fields={fields:?} k={limit}: rank mismatch"
                                );
                            }
                        }
                    }
                }
                for graph in &graphs {
                    let opts = EntitySearchOptions::new()
                        .with_limit(10)
                        .with_graph(graph.clone());
                    let got = index.search(q, &opts).unwrap();
                    let expected = index.search_exhaustive_uncached(q, &opts).unwrap();
                    assert_eq!(got, expected, "{label} q={q:?} graph={graph:?}");
                }
            }

            // Explicit subject filter parity.
            let subj_opts = EntitySearchOptions::new()
                .with_limit(5)
                .with_subject("ex:a_tie_0585");
            assert_eq!(
                index.search("running quantum", &subj_opts).unwrap(),
                index
                    .search_exhaustive_uncached("running quantum", &subj_opts)
                    .unwrap()
            );
        };

        // Phase 1: 3 segments, no deletes.
        assert_eq!(idx.segment_count(), 3);
        let setup = EntitySearchOptions::new().with_limit(5);
        let cold = idx.search("running quantum rare", &setup).unwrap();
        let cold_stats = idx.bm25f_cache_stats();
        assert_eq!(
            cold,
            idx.search_exhaustive_uncached("running quantum rare", &setup)
                .unwrap()
        );
        let warm = idx.search("running quantum rare", &setup).unwrap();
        let warm_stats = idx.bm25f_cache_stats();
        assert_eq!(cold, warm);
        assert_eq!(cold_stats.union_df_misses, warm_stats.union_df_misses);
        assert!(warm_stats.union_df_searcher_hits > cold_stats.union_df_searcher_hits);
        eprintln!("BM25F 600 documents, 3 segments, cold {cold_stats:?}, warm {warm_stats:?}");
        assert_parity(&idx, "3-seg-live");
        let stats_live = idx.bm25f_cache_stats();
        assert!(
            stats_live.union_df_searcher_hits > 0,
            "expected exact-signature union DF cache hits: {stats_live:?}"
        );
        assert!(
            stats_live.block_max_builds > 0 && stats_live.block_max_hits > 0,
            "expected Block-Max summaries to be built and reused: {stats_live:?}"
        );
        assert!(
            stats_live.pruned_blocks > 0,
            "expected Block-Max WAND to prune low-scoring blocks: {stats_live:?}"
        );

        // Verify the smaller EntityIds (`ex:a_tie_0580..`) from the final segment/block beat
        // the identically-scored `ex:z_tie_0000..` docs from segment 0 at the cutoff!
        let tie_opts = EntitySearchOptions::new().with_limit(15);
        let tie_top = idx.search("running quantum", &tie_opts).unwrap();
        assert_eq!(
            tie_top,
            idx.search_exhaustive_uncached("running quantum", &tie_opts)
                .unwrap()
        );
        assert!(
            tie_top.iter().any(|h| h.id.subject == "ex:a_tie_0580"),
            "late-block smaller EntityId tied at cutoff must be preserved: {tie_top:?}"
        );
        assert!(
            !tie_top
                .iter()
                .any(|h| h.id.subject.starts_with("ex:z_tie_")),
            "larger tied EntityIds from segment 0 must be evicted by smaller late-block ties: {tie_top:?}"
        );

        // Phase 2: Clean 3-segment -> 1-segment merge (no deletes) on an identical index
        // must produce bit-for-bit identical scores, IDs, ties, and ranks pre- vs post-merge.
        {
            let pre_all = idx
                .search("running quantum rare", &EntitySearchOptions::new())
                .unwrap();
            let pre_top15 = idx
                .search(
                    "running quantum rare",
                    &EntitySearchOptions::new().with_limit(15),
                )
                .unwrap();
            let pre_subset = idx
                .search(
                    "quantum",
                    &EntitySearchOptions::new()
                        .with_fields(["title", "summary"])
                        .with_limit(20),
                )
                .unwrap();
            let pre_ties = tie_top.clone();

            // Merge the 3 segments cleanly into 1 segment.
            let misses_before_merge = idx.bm25f_cache_stats().union_df_misses;
            idx.merge_all_segments().unwrap();
            assert_eq!(idx.segment_count(), 1);
            assert_parity(&idx, "1-seg-clean-merge");
            assert!(
                idx.bm25f_cache_stats().union_df_misses > misses_before_merge,
                "segment merge must advance generation and recompute union DF"
            );

            let post_all = idx
                .search("running quantum rare", &EntitySearchOptions::new())
                .unwrap();
            let post_top15 = idx
                .search(
                    "running quantum rare",
                    &EntitySearchOptions::new().with_limit(15),
                )
                .unwrap();
            let post_subset = idx
                .search(
                    "quantum",
                    &EntitySearchOptions::new()
                        .with_fields(["title", "summary"])
                        .with_limit(20),
                )
                .unwrap();
            let post_ties = idx.search("running quantum", &tie_opts).unwrap();

            assert_eq!(pre_all, post_all, "clean merge must preserve all hits");
            assert_eq!(pre_top15, post_top15, "clean merge must preserve top-15");
            assert_eq!(
                pre_subset, post_subset,
                "clean merge must preserve field-subset top-20"
            );
            assert_eq!(pre_ties, post_ties, "clean merge must preserve exact ties");
        }

        // Phase 3: Add a second segment, delete top scorers and a slice of mid-tier docs
        // across segments, verify live generation invalidation + exact parity before AND
        // after merging out tombstones.
        let extra_batch = (600..740usize).map(|i| {
            EntityDocument::new(EntityId::new(format!("ex:extra_{i:04}")))
                .with_field(
                    "title",
                    if i % 10 == 0 {
                        "running quantum"
                    } else {
                        "filler"
                    },
                )
                .with_field("summary", "quantum")
                .with_field("body", "common extra")
        });
        idx.index_entities_streaming(extra_batch).unwrap();
        idx.commit().unwrap();
        assert_eq!(idx.segment_count(), 2);

        let misses_before_del = idx.bm25f_cache_stats().union_df_misses;
        for i in (5..600).step_by(40) {
            let graph = if i % 7 == 0 {
                "ex:g1"
            } else if i % 11 == 0 {
                "ex:g2"
            } else {
                DEFAULT_GRAPH_IRI
            };
            idx.delete_entity(&EntityId::in_graph(format!("ex:hi_{i:04}"), graph))
                .unwrap();
        }
        for i in 200..300 {
            if i % 5 == 0 {
                let graph = if i % 7 == 0 {
                    "ex:g1"
                } else if i % 11 == 0 {
                    "ex:g2"
                } else {
                    DEFAULT_GRAPH_IRI
                };
                idx.delete_entity(&EntityId::in_graph(format!("ex:mid_{i:04}"), graph))
                    .unwrap();
            }
        }
        idx.commit().unwrap();

        assert_parity(&idx, "2-seg-after-deletes");
        assert!(
            idx.bm25f_cache_stats().union_df_misses > misses_before_del,
            "deletions must invalidate stale union DF cache entries"
        );

        let misses_before_post_del_merge = idx.bm25f_cache_stats().union_df_misses;
        idx.merge_all_segments().unwrap();
        assert_eq!(idx.segment_count(), 1);
        assert_parity(&idx, "1-seg-post-delete-merge");
        assert!(
            idx.bm25f_cache_stats().union_df_misses > misses_before_post_del_merge,
            "post-delete merge must invalidate stale union DF cache entries"
        );
    }

    /// R2-P3: Verify `k1 = 0.0` (every matching entity ties with identical score) never
    /// prunes at equality and returns the exact `k` smallest `EntityId`s across multiple blocks.
    #[cfg(feature = "text")]
    #[test]
    fn bm25f_wand_k1_zero_preserves_exact_entity_id_ties_across_blocks() {
        let budget = EntityMemoryBudget {
            writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
            ..EntityMemoryBudget::default()
        };
        let cfg = EntityConfig::new(vec![
            EntityFieldConfig::new("title", ["ex:title"]).with_boost(2.0),
            EntityFieldConfig::new("body", ["ex:body"]).with_boost(1.0),
        ])
        .with_bm25f(Bm25fParams { k1: 0.0, b: 0.75 });
        let mut idx = EntityIndex::in_ram_with_budget(cfg, budget).unwrap();

        // Insert 300 docs in REVERSE EntityId order so the smallest EntityIds sit in block 2!
        let docs = (0..300usize).rev().map(|i| {
            EntityDocument::new(EntityId::new(format!("ex:e{i:04}")))
                .with_field("title", "equal")
                .with_field("body", "equal term")
        });
        idx.index_entities_streaming(docs).unwrap();
        idx.commit().unwrap();

        for q in ["equal", "equal term"] {
            let opts = EntitySearchOptions::new().with_limit(10);
            for _ in 0..2 {
                let got = idx.search(q, &opts).unwrap();
                let expected = idx.search_exhaustive_uncached(q, &opts).unwrap();
                assert_eq!(got, expected);
                let got_ids: Vec<&str> = got.iter().map(|h| h.id.subject.as_str()).collect();
                assert_eq!(
                    got_ids,
                    vec![
                        "ex:e0000", "ex:e0001", "ex:e0002", "ex:e0003", "ex:e0004", "ex:e0005",
                        "ex:e0006", "ex:e0007", "ex:e0008", "ex:e0009",
                    ]
                );
                assert!(got.iter().all(|h| h.rank == 1));
            }
        }
    }

    /// R2-P3: Regression test for Block-Max WAND when a cached multi-block posting ends
    /// strictly before a later cursor's pivot doc (both single-term multi-field and
    /// multi-term disjunction).
    #[cfg(feature = "text")]
    #[test]
    fn bm25f_wand_cached_early_exhausted_term_matches_exhaustive() {
        let budget = EntityMemoryBudget {
            writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
            ..EntityMemoryBudget::default()
        };
        let cfg = EntityConfig::new(vec![
            EntityFieldConfig::new("title", ["ex:title"]).with_boost(1.0),
            EntityFieldConfig::new("body", ["ex:body"]).with_boost(4.0),
        ]);
        let mut idx = EntityIndex::in_ram_with_budget(cfg, budget).unwrap();

        let docs = (0..400usize).map(|i| {
            let mut doc = EntityDocument::new(EntityId::new(format!("ex:skew_{i:04}")));
            if i < 150 {
                // df = 150 > 128 (cached multi-block), last_doc = 149.
                doc = doc.with_field("title", "early skewterm");
            } else {
                doc = doc.with_field("title", "filler");
            }
            if i >= 260 {
                doc = doc.with_field("body", "late late late skewterm skewterm skewterm");
            } else if i % 2 == 0 {
                doc = doc.with_field("body", "late skewterm filler filler filler filler");
            } else {
                doc = doc.with_field("body", "late filler filler filler filler filler");
            }
            doc
        });
        idx.index_entities_streaming(docs).unwrap();
        idx.commit().unwrap();

        for q in ["skewterm", "early late", "early late skewterm"] {
            let opts = EntitySearchOptions::new().with_limit(5);
            for pass in 0..3 {
                let got = idx.search(q, &opts).unwrap();
                let expected = idx.search_exhaustive_uncached(q, &opts).unwrap();
                assert_eq!(got, expected, "q={q:?} pass={pass}");
            }
        }
    }

    /// P1 #1 regression: Multi-clause OR disjunctions must preserve Tantivy 0.26.2's exact
    /// `BufferedUnionScorer` f32 addition order bit-for-bit (including `swap_remove` during
    /// refill when an early clause exhausts).
    #[cfg(feature = "text")]
    #[test]
    fn bm25f_disjunction_preserves_tantivy_buffered_union_addition_order() {
        let budget = EntityMemoryBudget {
            writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
            ..EntityMemoryBudget::default()
        };
        let cfg = EntityConfig::new(vec![
            EntityFieldConfig::new("body", ["ex:body"]).with_boost(1.0),
        ])
        .with_bm25f(Bm25fParams { k1: 0.0, b: 0.75 });
        let mut idx = EntityIndex::in_ram_with_budget(cfg, budget).unwrap();

        idx.index_entities_streaming([
            EntityDocument::new(EntityId::new("ex:doc0")).with_field("body", "anchor"),
            EntityDocument::new(EntityId::new("ex:doc1"))
                .with_field("body", "quokka wombat badger"),
        ])
        .unwrap();
        idx.commit().unwrap();

        let queries = [
            "anchor OR quokka OR wombat OR badger^16777216",
            "quokka OR badger^16777216",
            "anchor OR quokka OR badger^16777216",
            "(anchor OR quokka OR wombat OR badger^16777216)^1.0",
        ];
        for q in queries {
            for limit in [None, Some(1), Some(2)] {
                let mut opts = EntitySearchOptions::new();
                opts.limit = limit;
                let got = idx.search(q, &opts).unwrap();
                let expected = idx.search_exhaustive_uncached(q, &opts).unwrap();
                assert_eq!(got.len(), expected.len(), "q={q:?} limit={limit:?}");
                for (g, e) in got.iter().zip(&expected) {
                    assert_eq!(g.id, e.id, "q={q:?} limit={limit:?}");
                    assert_eq!(
                        g.score.to_bits(),
                        e.score.to_bits(),
                        "q={q:?} limit={limit:?}: {} vs {}",
                        g.score,
                        e.score
                    );
                    assert_eq!(g.rank, e.rank, "q={q:?} limit={limit:?}");
                }
            }
        }
    }

    /// P1 #2 regression: Nested and grouped boosts must multiply outside-in in `f32`,
    /// matching Tantivy's `BoostQuery` / `BoostWeight::scorer` bit-for-bit across repeated
    /// fractional, extreme overflowing, zero+overflowing, and grouped boosts.
    #[cfg(feature = "text")]
    #[test]
    fn bm25f_nested_and_group_boosts_match_legacy_boost_query_outside_in_order() {
        let budget = EntityMemoryBudget {
            writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
            ..EntityMemoryBudget::default()
        };
        let cfg = EntityConfig::new(vec![
            EntityFieldConfig::new("title", ["ex:title"]).with_boost(2.0),
            EntityFieldConfig::new("body", ["ex:body"]).with_boost(1.0),
        ]);
        let mut idx = EntityIndex::in_ram_with_budget(cfg, budget).unwrap();

        let docs = (0..180usize).map(|i| {
            let mut doc = EntityDocument::new(EntityId::new(format!("ex:b_{i:04}")));
            if i % 3 == 0 {
                doc = doc.with_field("title", "quokka");
            } else {
                doc = doc.with_field("title", "wombat");
            }
            doc.with_field(
                "body",
                if i % 5 == 0 {
                    "quokka wombat badger"
                } else {
                    "quokka filler filler"
                },
            )
        });
        idx.index_entities_streaming(docs).unwrap();
        idx.commit().unwrap();

        let boost_queries = [
            "((quokka^0.0000000001)^100000000000000000000)^100000000000000000000",
            "(((quokka^0.1)^0.2)^0.3)^0.7",
            "(quokka^1000000000000000000000000000000)^1000000000000000000000000000000",
            "((quokka^0.0)^100000000000000000000)^100000000000000000000",
            "((quokka^100000000000000000000)^100000000000000000000)^0.0",
            "((quokka^0.3 OR wombat^0.7)^0.3)^2.5",
            "((quokka^0.0000000001 OR wombat^0.0000000001)^100000000000000000000)^100000000000000000000",
            "((quokka^0.0 OR wombat^0.0)^100000000000000000000)^100000000000000000000",
            "((quokka^0.3 OR wombat^0.7 OR badger^1.1)^0.3)^2.5",
            "((quokka^0.0000000001 OR wombat^0.0000000001 OR badger^0.0000000001)^100000000000000000000)^100000000000000000000",
        ];

        for q in boost_queries {
            for limit in [None, Some(5), Some(20)] {
                let mut opts = EntitySearchOptions::new();
                opts.limit = limit;
                for pass in 0..2 {
                    let got = idx.search(q, &opts).unwrap();
                    let expected = idx.search_exhaustive_uncached(q, &opts).unwrap();
                    assert_eq!(
                        got.len(),
                        expected.len(),
                        "q={q:?} limit={limit:?} pass={pass}"
                    );
                    for (g, e) in got.iter().zip(&expected) {
                        assert_eq!(g.id, e.id, "q={q:?} limit={limit:?} pass={pass}");
                        assert_eq!(
                            g.score.to_bits(),
                            e.score.to_bits(),
                            "q={q:?} limit={limit:?} pass={pass}: {} vs {}",
                            g.score,
                            e.score
                        );
                        assert_eq!(g.rank, e.rank, "q={q:?} limit={limit:?} pass={pass}");
                    }
                }
            }
        }

        // Explicitly confirm Sol's outside-in overflow saturation case produces `f32::MAX`.
        let sat = idx
            .search(
                "((quokka^0.0000000001)^100000000000000000000)^100000000000000000000",
                &EntitySearchOptions::new().with_limit(1),
            )
            .unwrap();
        assert_eq!(sat.len(), 1);
        assert_eq!(sat[0].score, f32::MAX);
    }

    /// P2 #4 regression: Small cache budgets must refuse oversized Block-Max summaries and
    /// union-DF signatures *before* allocation without repeated full scans, and a 2-clause
    /// disjunction with 1 active clause must reuse its already-open cursor without a double scan.
    #[cfg(feature = "text")]
    #[test]
    fn bm25f_small_budget_refuses_before_allocation_without_repeated_scans() {
        let budget = EntityMemoryBudget {
            writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
            ..EntityMemoryBudget::default()
        };
        let cfg = EntityConfig::new(vec![
            EntityFieldConfig::new("title", ["ex:title"]).with_boost(2.0),
            EntityFieldConfig::new("body", ["ex:body"]).with_boost(1.0),
        ]);
        let mut idx = EntityIndex::in_ram_with_budget(cfg, budget).unwrap();

        let docs = (0..400usize).map(|i| {
            EntityDocument::new(EntityId::new(format!("ex:cap_{i:04}")))
                .with_field("title", if i % 2 == 0 { "common" } else { "filler" })
                .with_field(
                    "body",
                    if i >= 350 {
                        "common common common"
                    } else {
                        "common filler one two three"
                    },
                )
        });
        idx.index_entities_streaming(docs).unwrap();
        idx.commit().unwrap();

        // Tiny budget (64 bytes): too small for any multi-block summary or multi-field union DF key.
        idx.set_bm25f_cache(std::sync::Arc::new(
            crate::bm25f::Bm25fStatsCache::with_budgets(64, 64),
        ));
        let opts = EntitySearchOptions::new().with_limit(5);
        for pass in 0..4 {
            let got = idx.search("common", &opts).unwrap();
            let expected = idx.search_exhaustive_uncached("common", &opts).unwrap();
            assert_eq!(got, expected, "small-budget pass={pass}");
        }
        let stats = idx.bm25f_cache_stats();
        assert_eq!(
            stats.block_max_builds, 0,
            "oversized summary must never be built: {stats:?}"
        );
        assert_eq!(
            stats.block_max_scans, 0,
            "oversized summary must never trigger full scans: {stats:?}"
        );
        assert!(
            stats.block_max_refusals >= 4,
            "every query must refuse upfront before allocation: {stats:?}"
        );
        assert!(
            stats.union_df_refusals >= 4,
            "oversized union DF signature must be refused before caching: {stats:?}"
        );

        // Fresh generous cache: a 2-clause disjunction where only 1 clause exists in the
        // index must NOT drop & reopen cursors on pass 0 (which would otherwise trigger an
        // immediate promotion scan on pass 0!).
        idx.set_bm25f_cache(std::sync::Arc::new(crate::bm25f::Bm25fStatsCache::new()));
        let got = idx.search("common nonexistent_xyz", &opts).unwrap();
        let expected = idx
            .search_exhaustive_uncached("common nonexistent_xyz", &opts)
            .unwrap();
        assert_eq!(got, expected);
        let single_clause_stats = idx.bm25f_cache_stats();
        assert_eq!(
            single_clause_stats.block_max_scans, 0,
            "single-active-clause disjunction must reuse already-open cursors on pass 0: {single_clause_stats:?}"
        );
    }
}

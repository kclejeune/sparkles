//! Full-text search over string literals (cargo feature `text`, backed by Tantivy).
//!
//! One document per quad `(s, p, o, g)` whose object is a string or language-tagged
//! literal (and whose predicate and graph are in the configured scope). Documents are
//! keyed by a hash of the four terms' vocabulary keys, so the index does not depend on
//! generation-specific ids and survives compaction untouched.
//!
//! The index is derived data kept consistent with the store inside the commit path:
//! every snapshot carries a [`TextView`] whose `seq` is the commit it reflects, and a
//! search runs only when that equals the snapshot's commit. `<root>/text.json` holds the
//! configuration; `<root>/text/` the Tantivy index.
//!
//! A write only stages its documents in the Tantivy writer; the Tantivy commit, which
//! flushes a segment and costs more than the indexing, is deferred: the views of the
//! commits in between share a slot that the next search needing one of them fills (read
//! your writes), as do a background tick about once a second, compaction and close. A
//! view may so search a later state than its own: documents of quads its commit does not
//! have are filtered out against the snapshot, and documents of removed quads stay until
//! their batch is sealed, so every view still finds all of its own. Commits write
//! without fsync (see `lazydir`): the WAL is the durable record, the index is
//! checkpointed about once a second, and on open an index that may hold unsynced data is
//! verified, then caught up from the WAL (which also covers what was only staged). It is
//! rebuilt from RDF only when it is missing, damaged, or behind the WAL.
//!
//! Persistent [`crate::store::Store::open`] queues that RDF rebuild on a bounded
//! background worker. RDF snapshots remain usable; configured text searches return
//! [`crate::Error::TextUnavailable`] while recovering or after a failed attempt.
//! An unavailable view stays unavailable even after a newer view becomes ready.
//! A reusable index is still verified and caught up synchronously before open returns.
//! Explicit enable/reconfigure builds synchronously; explicit rebuild either builds
//! online or joins/retries startup recovery before returning.

use crate::error::{Error, Result};

#[cfg(feature = "text")]
mod entities;
#[cfg(feature = "text")]
mod lazydir;
#[cfg(feature = "text")]
mod search;

use serde::{Deserialize, Serialize};
pub use sparkles_text::entity::{Bm25fParams, EntityConfig, EntityFieldConfig};
#[cfg(feature = "text-cjk-dict")]
use sparkles_text::filters;
pub use sparkles_text::{Analyzer, HighlightOpts};
#[cfg(feature = "text")]
use sparkles_text::{highlight, lucene};

/// Compiled dictionaries for CJK dictionary analyzers (`ja-dict`, `zh-dict`, `ko-dict`).
#[cfg(feature = "text-cjk-dict")]
pub mod dict {
    use crate::error::Result;
    use std::path::Path;
    use std::sync::Arc;

    pub use sparkles_text::dict::{
        FORMAT_VERSION, Layout, dir, install_user, path_of, set_dir, user_dict_path_of,
    };

    /// A compiled dictionary in memory.
    pub struct Dictionary {
        inner: Arc<sparkles_text::dict::Dictionary>,
        /// the SHA-256 of the compiled file, hex
        pub sha256: String,
    }

    impl Dictionary {
        fn from_arc(inner: Arc<sparkles_text::dict::Dictionary>) -> Self {
            let sha256 = inner.sha256.clone();
            Self { inner, sha256 }
        }

        /// Reads a compiled dictionary, checking its magic number, version and hash.
        pub fn from_bytes(bytes: &[u8]) -> Result<Dictionary> {
            let inner = sparkles_text::dict::Dictionary::from_bytes(bytes)?;
            Ok(Self::from_arc(Arc::new(inner)))
        }

        pub fn layout(&self) -> Layout {
            self.inner.layout()
        }

        pub fn words(&self) -> usize {
            self.inner.words()
        }

        pub fn fingerprint(&self) -> String {
            self.inner.fingerprint()
        }

        pub(super) fn matches_legacy_morph_v1(&self, recorded: Option<&str>) -> bool {
            self.inner.matches_legacy_morph_v1(recorded)
        }

        pub(super) fn tokenizer(&self) -> sparkles_text::dict::DictTokenizer {
            sparkles_text::dict::DictTokenizer(self.inner.clone())
        }

        pub(super) fn legacy_morph_v1_tokenizer(&self) -> sparkles_text::dict::DictTokenizer {
            sparkles_text::dict::DictTokenizer(Arc::new(self.inner.with_legacy_morph_v1()))
        }
    }

    /// Compiles a dictionary source into Sparkles' format.
    pub fn compile(source: &Path, layout: Layout) -> Result<Vec<u8>> {
        Ok(sparkles_text::dict::compile(source, layout)?)
    }

    /// The installed dictionary of an analyzer (`ja-dict`, …), read once per file version.
    pub fn load(name: &str) -> Result<Arc<Dictionary>> {
        Ok(sparkles_text::dict::load_with_wrapper(name, |inner| {
            Arc::new(Dictionary::from_arc(inner))
        })?)
    }

    /// Loads only the installed base `.sdict` for `name` without reading any sidecar user
    /// dictionary (used by pre-upgrade v1 immutable snapshot pins).
    pub(super) fn load_base(name: &str) -> Result<Arc<Dictionary>> {
        Ok(Arc::new(Dictionary::from_arc(
            sparkles_text::dict::load_base(name)?,
        )))
    }

    /// Writes a compiled dictionary as an analyzer's installed one, replacing any, and
    /// returns its SHA-256.
    pub fn install(name: &str, bytes: &[u8]) -> Result<String> {
        Ok(sparkles_text::dict::install(name, bytes)?)
    }

    #[cfg(test)]
    pub(super) struct DirGuard {
        prev: std::path::PathBuf,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    #[cfg(test)]
    impl Drop for DirGuard {
        fn drop(&mut self) {
            set_dir(&self.prev);
        }
    }

    /// Serializes process-wide dictionary directory overrides across `sparkles-core` unit
    /// tests and restores the previous directory before releasing the lock.
    #[cfg(test)]
    pub(super) fn override_dir(new_dir: &Path) -> DirGuard {
        static TEST_DIR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let lock = TEST_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = dir();
        set_dir(new_dir);
        DirGuard { prev, _lock: lock }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs::{File, FileTimes};
        use std::time::{Duration, UNIX_EPOCH};

        #[test]
        fn reload_releases_wrapper_and_inner_when_pinned_tokenizer_drops() {
            let tmp = tempfile::tempdir().unwrap();
            let dicts = tmp.path().join("dicts");
            let _restore = override_dir(&dicts);

            let source = tmp.path().join("dict.txt");
            std::fs::write(&source, "研究 100\n生命 100\n").unwrap();
            let bytes = compile(&source, Layout::Frequency).unwrap();

            install("zh-dict", &bytes).unwrap();
            File::open(path_of("zh-dict"))
                .unwrap()
                .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1)))
                .unwrap();

            let old = load("zh-dict").unwrap();
            let weak_old = Arc::downgrade(&old);
            let old_inner = sparkles_text::dict::load("zh-dict").unwrap();
            let weak_old_inner = Arc::downgrade(&old_inner);
            drop(old);

            // External replacement without install() exercises mtime-driven eviction.
            std::fs::write(path_of("zh-dict"), &bytes).unwrap();
            File::open(path_of("zh-dict"))
                .unwrap()
                .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(2)))
                .unwrap();

            let current = load("zh-dict").unwrap();
            assert!(weak_old.upgrade().is_none());
            assert!(weak_old_inner.upgrade().is_some());

            drop(old_inner);
            let hit = load("zh-dict").unwrap();
            assert!(Arc::ptr_eq(&current, &hit));
            assert!(weak_old.upgrade().is_none());
            assert!(weak_old_inner.upgrade().is_none());
        }
    }
}

/// Which predicates are indexed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PredicateSet {
    /// every predicate
    #[default]
    All,
    Only(Vec<String>),
}

impl Serialize for PredicateSet {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            PredicateSet::All => s.serialize_str("all"),
            PredicateSet::Only(v) => v.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for PredicateSet {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Word(String),
            List(Vec<String>),
        }
        match Repr::deserialize(d)? {
            Repr::Word(w) if w == "all" => Ok(PredicateSet::All),
            Repr::Word(w) => Err(serde::de::Error::custom(format!(
                "predicates: expected \"all\" or a list of IRIs, got {w:?}"
            ))),
            Repr::List(v) => Ok(PredicateSet::Only(v)),
        }
    }
}

impl PredicateSet {
    pub fn contains(&self, iri: &str) -> bool {
        match self {
            PredicateSet::All => true,
            PredicateSet::Only(v) => v.iter().any(|p| p == iri),
        }
    }
}

/// Graphs whose quads are indexed (IRIs; `urn:x-arq:DefaultGraph` for the default graph).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphScope {
    #[serde(default)]
    pub include: PredicateSet,
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// Validated BM25F entity settings. Validation excludes non-finite floats,
/// so equality remains reflexive for index configuration comparisons.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "sparkles_text::entity::EntityConfig")]
pub struct Entities(sparkles_text::entity::EntityConfig);

impl Eq for Entities {}

impl TryFrom<sparkles_text::entity::EntityConfig> for Entities {
    type Error = String;

    fn try_from(config: sparkles_text::entity::EntityConfig) -> std::result::Result<Self, String> {
        config.validate().map_err(|e| e.to_string())?;
        for field in &config.fields {
            if field.predicates.is_empty()
                || field
                    .predicates
                    .iter()
                    .any(|iri| oxrdf::NamedNodeRef::new(iri).is_err())
            {
                return Err(format!(
                    "entity field {} requires predicate IRIs",
                    field.name
                ));
            }
        }
        Ok(Self(config))
    }
}

/// Full-text configuration of a dataset (`text.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextConfig {
    /// Optional additional per-subject, per-graph index for `text:entity`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entities: Option<Entities>,
    #[serde(default)]
    pub predicates: PredicateSet,
    #[serde(default)]
    pub graphs: GraphScope,
    /// longer literals are indexed truncated (the documents keep the full term)
    #[serde(default = "default_max_text_bytes")]
    pub max_text_bytes: usize,
    /// hits one `text:query` without a limit may return
    #[serde(default = "default_max_hits")]
    pub max_hits: usize,
    /// compression of the stored documents: `zstd` (the default when built with zstd),
    /// `lz4` or `none`; changing it rebuilds the index
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docstore_compression: Option<DocstoreCompression>,
    /// per-language analyzers: a literal whose language tag has one is also indexed
    /// stemmed, and a search with that language searches the stemmed text
    #[serde(default, skip_serializing_if = "Languages::is_none")]
    pub languages: Languages,
    /// the SHA-256 of the installed dictionary of each dictionary analyzer the index
    /// uses (`ja-dict`, …), which [`TextConfig::with_dictionaries`] fills in
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dictionaries: std::collections::BTreeMap<String, String>,
}

/// Durable intent of an online configuration. Bind it to the last active settings
/// so an intervening change by another program cannot be silently undone.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingTextConfig {
    pub base: Option<String>,
    pub config: TextConfig,
}

#[cfg(feature = "text")]
impl PendingTextConfig {
    pub(crate) fn applies_to(&self, active: Option<&TextConfig>) -> bool {
        active == Some(&self.config) || self.base == active.map(config_hash)
    }
}

pub(crate) fn read_pending_config(root: &std::path::Path) -> Result<Option<PendingTextConfig>> {
    const NAME: &str = "text.pending.json";
    match std::fs::read(root.join(NAME)) {
        Ok(bytes) => crate::formats::settings_from_slice(NAME, &bytes).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl TextConfig {
    /// The configuration with `dictionaries` naming the installed dictionary of each
    /// dictionary analyzer its languages use. Fails when one is missing or this build
    /// has no `text-cjk-dict` feature.
    pub fn with_dictionaries(mut self) -> Result<TextConfig> {
        let names: std::collections::BTreeSet<&'static str> = self
            .languages
            .resolve()
            .into_iter()
            .map(|(_, a)| a)
            .chain(
                self.entities
                    .iter()
                    .flat_map(|e| e.0.fields.iter().filter_map(|f| f.analyzer)),
            )
            .filter(|a| a.needs_dictionary())
            .map(|a| a.name())
            .collect();
        #[cfg(not(feature = "text-cjk-dict"))]
        if let Some(name) = names.first() {
            return Err(Error::Unsupported(format!(
                "the {name} analyzer needs a build with the text-cjk-dict feature"
            )));
        }
        #[cfg(feature = "text-cjk-dict")]
        let used = names
            .into_iter()
            .map(|name| Ok((name.to_string(), dict::load(name)?.fingerprint())))
            .collect::<Result<_>>()?;
        #[cfg(not(feature = "text-cjk-dict"))]
        let used = Default::default();
        self.dictionaries = used;
        Ok(self)
    }
}

/// The per-language analyzers of an index (`languages` in `text.json`): none, `"all"`
/// (every language Tantivy has a stemmer for, by its tag), a list of language tags, or
/// a map from a language tag to an analyzer name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Languages {
    #[default]
    None,
    All,
    /// primary language tag (lowercase) → analyzer
    Only(std::collections::BTreeMap<String, Analyzer>),
}

impl Languages {
    pub fn is_none(&self) -> bool {
        match self {
            Languages::None => true,
            Languages::All => false,
            Languages::Only(m) => m.is_empty(),
        }
    }

    /// The analyzed languages: each primary tag with its analyzer, by tag.
    pub fn resolve(&self) -> Vec<(String, Analyzer)> {
        match self {
            Languages::None => Vec::new(),
            Languages::All => {
                let mut v: Vec<(String, Analyzer)> = Analyzer::ALL
                    .iter()
                    .map(|(t, a)| (t.to_string(), *a))
                    .collect();
                v.extend(["nb", "nn"].map(|t| (t.to_string(), Analyzer::Norwegian)));
                v.sort();
                v
            }
            Languages::Only(m) => m.iter().map(|(t, a)| (t.clone(), *a)).collect(),
        }
    }

    /// Languages from tags (`all`, or tags each with its default analyzer).
    pub fn from_tags<S: AsRef<str>>(tags: &[S]) -> std::result::Result<Languages, String> {
        if tags.iter().any(|t| t.as_ref().eq_ignore_ascii_case("all")) {
            return Ok(Languages::All);
        }
        let mut m = std::collections::BTreeMap::new();
        for t in tags {
            let tag = primary_tag(t.as_ref())?;
            let a = Analyzer::for_tag(&tag).ok_or_else(|| {
                format!(
                    "languages: no analyzer for {tag:?}; name one, as in {{\"{tag}\": \"english\"}}"
                )
            })?;
            m.insert(tag, a);
        }
        Ok(Languages::Only(m))
    }
}

impl Languages {
    /// Languages from command line arguments: `all`, tags each with its default
    /// analyzer, or `tag=analyzer` (`fr=french-light`).
    pub fn from_args<S: AsRef<str>>(args: &[S]) -> std::result::Result<Languages, String> {
        let (named, tags): (Vec<&str>, Vec<&str>) = args
            .iter()
            .map(|a| a.as_ref())
            .partition(|a| a.contains('='));
        let mut langs = Languages::from_tags(&tags)?;
        if named.is_empty() {
            return Ok(langs);
        }
        let mut m = match langs {
            Languages::All => {
                return Err("languages: \"all\" cannot be combined with tag=analyzer".into());
            }
            Languages::None => Default::default(),
            Languages::Only(m) => m,
        };
        for a in named {
            let (t, name) = a.split_once('=').expect("partitioned on '='");
            let tag = primary_tag(t)?;
            let analyzer = Analyzer::named(name.trim()).ok_or_else(|| {
                format!(
                    "languages: unknown analyzer {name:?} (one of {})",
                    Analyzer::every()
                        .map(|a| a.name())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
            m.insert(tag, analyzer);
        }
        langs = Languages::Only(m);
        Ok(langs)
    }
}

/// A primary language subtag, lowercased: 2 to 8 ASCII letters.
fn primary_tag(t: &str) -> std::result::Result<String, String> {
    let tag = t.trim().to_ascii_lowercase();
    if (2..=8).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_lowercase()) {
        Ok(tag)
    } else {
        Err(format!(
            "languages: {t:?} is not a primary language tag such as \"en\" (2 to 8 letters)"
        ))
    }
}

impl Serialize for Languages {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Languages::None => s.serialize_none(),
            Languages::All => s.serialize_str("all"),
            Languages::Only(m) => m.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Languages {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Word(String),
            List(Vec<String>),
            Map(std::collections::BTreeMap<String, String>),
        }
        let err = serde::de::Error::custom;
        match Option::<Repr>::deserialize(d)? {
            None => Ok(Languages::None),
            Some(Repr::Word(w)) if w == "all" => Ok(Languages::All),
            Some(Repr::Word(w)) => Err(err(format!(
                "languages: expected \"all\", a list of language tags or a map of tags to analyzers, got {w:?}"
            ))),
            Some(Repr::List(v)) => Languages::from_tags(&v).map_err(err),
            Some(Repr::Map(m)) => {
                let mut out = std::collections::BTreeMap::new();
                for (t, a) in m {
                    let tag = primary_tag(&t).map_err(err)?;
                    let a = Analyzer::named(&a).ok_or_else(|| {
                        err(format!(
                            "languages: unknown analyzer {a:?} (one of {})",
                            Analyzer::every()
                                .map(|a| a.name())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ))
                    })?;
                    out.insert(tag, a);
                }
                Ok(Languages::Only(out))
            }
        }
    }
}

/// Compression of the full-text index's document store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocstoreCompression {
    Zstd,
    Lz4,
    None,
}

impl DocstoreCompression {
    /// The effective choice: the configured one, else zstd when this build has it.
    pub fn effective(c: Option<DocstoreCompression>) -> DocstoreCompression {
        c.unwrap_or(if cfg!(feature = "zstd") {
            DocstoreCompression::Zstd
        } else {
            DocstoreCompression::Lz4
        })
    }
}

fn default_max_text_bytes() -> usize {
    256 << 10
}
fn default_max_hits() -> usize {
    1_000_000
}

impl Default for TextConfig {
    fn default() -> Self {
        TextConfig {
            entities: None,
            predicates: PredicateSet::All,
            graphs: GraphScope::default(),
            max_text_bytes: default_max_text_bytes(),
            max_hits: default_max_hits(),
            docstore_compression: None,
            languages: Languages::None,
            dictionaries: Default::default(),
        }
    }
}

/// The IRI naming the default graph in text documents (`?g` of a default-graph hit).
pub const DEFAULT_GRAPH_IRI: &str = "urn:x-arq:DefaultGraph";

/// State of a dataset's full-text index.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextStatus {
    pub enabled: bool,
    /// `ready`, `stale` (behind the store after a failed update) or `failed`
    pub state: String,
    pub docs: u64,
    pub seq: u64,
    pub store_seq: u64,
    pub epoch: u64,
    pub disk_bytes: u64,
    pub segments: usize,
    pub config: TextConfig,
    /// Configuration being built alongside the active index.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_config: Option<TextConfig>,
    pub format_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_rebuild: Option<RebuildInfo>,
    /// `index-failed` when an update or a build of the index failed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// why the index is not ready, without the cause of a failure, which the log holds
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RebuildInfo {
    pub at: String,
    pub ms: f64,
    pub docs: u64,
}

/// The text state retained by a cached triple mask. The surrounding RDF count
/// cache already identifies the commit and generation being masked.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(crate) enum MaskTextIdentity {
    #[default]
    None,
    #[cfg(feature = "text")]
    Direct(usize),
    #[cfg(feature = "text")]
    Historical(usize),
    #[cfg(feature = "text")]
    Pin(uuid::Uuid),
}

impl MaskTextIdentity {
    pub(crate) fn of(
        #[cfg_attr(not(feature = "text"), allow(unused_variables))] snap: &crate::store::Snapshot,
    ) -> Self {
        #[cfg(feature = "text")]
        if let Some(view) = &snap.text {
            // Pin and historical wrappers are allocated anew on each read. Any
            // live cached mask keeps its direct view or historical base alive.
            if let ViewSource::Pin(pin) = &view.source {
                return Self::Pin(pin.id);
            }
            if !view.uncommitted
                && let Some(base) = &view.overlay_base
            {
                return Self::Historical(std::sync::Arc::as_ptr(base).addr());
            }
            return Self::Direct(std::sync::Arc::as_ptr(view).addr());
        }
        Self::None
    }
}

/// The search state a snapshot sees.
pub struct TextView {
    /// the commit the view reflects
    pub seq: u64,
    /// +1 per rebuild (part of result-cache keys)
    pub epoch: u64,
    /// Unique configured owner, including replacements at the same RDF head.
    #[cfg(feature = "text")]
    pub(crate) owner: u64,
    #[cfg(feature = "text")]
    source: ViewSource,
    /// the view of a write transaction that has changed data since `seq`, which the
    /// index does not cover: searches are refused
    #[cfg_attr(not(feature = "text"), allow(dead_code))]
    pub(crate) uncommitted: bool,
    /// RDF state represented by this searcher, when the text call must apply its delta.
    #[cfg(feature = "text")]
    pub(crate) overlay_base: Option<std::sync::Arc<crate::store::Snapshot>>,
}

#[cfg(feature = "text")]
#[derive(Clone)]
enum ViewSource {
    Ready(ReadyView),
    Unavailable(UnavailableState),
    Pin(std::sync::Arc<crate::store::text_pins::LazyTextPin>),
    /// The view of a grouped commit whose fence has not published it yet. Its changes
    /// wait in a [`Staged`] and reach the live index only at publication, so a search
    /// waits for that and then uses the view the publication made (X09 section 17.2).
    Pending(std::sync::Arc<imp::Outcome>),
}

#[cfg(feature = "text")]
#[derive(Clone)]
struct ReadyView {
    /// The batch's searcher, once its commits are sealed.
    slot: std::sync::Arc<imp::Slot>,
    index: std::sync::Arc<imp::Shared>,
    /// The index that seals the batch on demand.
    owner: std::sync::Weak<imp::Inner>,
}

/// Immutable snapshot availability, independent of a future replacement index.
#[cfg(feature = "text")]
#[derive(Clone, Copy, Debug)]
enum UnavailableState {
    Rebuilding,
    Failed,
}

#[cfg(feature = "text")]
impl UnavailableState {
    fn name(self) -> &'static str {
        match self {
            Self::Rebuilding => "rebuilding",
            Self::Failed => "failed",
        }
    }
}

impl TextView {
    /// How many grouped commits' outcomes a search on this view may go through before
    /// it reaches a ready or unavailable view.
    #[cfg(all(test, feature = "text"))]
    pub(crate) fn pending_depth(&self) -> usize {
        let mut depth = 0;
        let mut view = self;
        while let ViewSource::Pending(p) = &view.source {
            depth += 1;
            match p.get() {
                Some(Some(next)) => view = next,
                _ => break,
            }
        }
        depth
    }

    #[cfg(feature = "text")]
    pub(crate) fn is_available(&self) -> bool {
        match &self.source {
            ViewSource::Ready(_) => true,
            ViewSource::Unavailable(_) | ViewSource::Pin(_) => false,
            // not published yet: it will be ready unless its fence fails
            ViewSource::Pending(p) => match p.get() {
                None => true,
                Some(Some(v)) => v.seq == self.seq && v.is_available(),
                Some(None) => false,
            },
        }
    }

    #[cfg(feature = "text")]
    fn unavailable(seq: u64, epoch: u64, state: UnavailableState) -> Self {
        Self {
            seq,
            epoch,
            owner: 0,
            source: ViewSource::Unavailable(state),
            uncommitted: false,
            overlay_base: None,
        }
    }

    #[cfg(feature = "text")]
    pub(crate) fn recovering(seq: u64, owner: u64, failed: bool) -> std::sync::Arc<Self> {
        let mut view = Self::unavailable(
            seq,
            0,
            if failed {
                UnavailableState::Failed
            } else {
                UnavailableState::Rebuilding
            },
        );
        view.owner = owner;
        std::sync::Arc::new(view)
    }

    #[cfg(feature = "text")]
    fn ready(&self, data_seq: u64) -> Result<&ReadyView> {
        match &self.source {
            ViewSource::Ready(ready) => Ok(ready),
            ViewSource::Unavailable(state) => {
                Err(unavailable("dataset", state.name(), self.seq, data_seq))
            }
            ViewSource::Pending(p) => p.published(self.seq, data_seq)?.ready(data_seq),
            ViewSource::Pin(_) => Err(unavailable("snapshot", "unopened", self.seq, data_seq)),
        }
    }

    #[cfg(feature = "text")]
    pub(crate) fn pinned(seq: u64, pin: crate::store::text_pins::LazyTextPin) -> Self {
        Self {
            seq,
            epoch: 0,
            owner: next_owner(),
            source: ViewSource::Pin(std::sync::Arc::new(pin)),
            uncommitted: false,
            overlay_base: None,
        }
    }

    /// This view for a write transaction with uncommitted changes.
    pub(crate) fn with_uncommitted_changes(
        &self,
        #[cfg_attr(not(feature = "text"), allow(unused_variables))] base: Option<
            std::sync::Arc<crate::store::Snapshot>,
        >,
    ) -> TextView {
        TextView {
            seq: self.seq,
            epoch: self.epoch,
            #[cfg(feature = "text")]
            owner: self.owner,
            #[cfg(feature = "text")]
            source: self.source.clone(),
            uncommitted: true,
            #[cfg(feature = "text")]
            overlay_base: base,
        }
    }

    #[cfg(feature = "text")]
    pub(crate) fn with_historical_changes(
        &self,
        seq: u64,
        base: std::sync::Arc<crate::store::Snapshot>,
    ) -> TextView {
        TextView {
            seq,
            epoch: self.epoch,
            owner: self.owner,
            source: self.source.clone(),
            uncommitted: false,
            overlay_base: Some(base),
        }
    }
}

/// The error of a search in a write transaction after it changed data.
#[cfg_attr(not(feature = "text"), allow(dead_code))]
pub(crate) fn uncommitted_changes() -> Error {
    Error::Unsupported(
        "text:query cannot index these uncommitted changes: the transaction has a staged \
         bulk write or more than 10000 newly indexed literals"
            .into(),
    )
}

impl std::fmt::Debug for TextView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut view = f.debug_struct("TextView");
        view.field("seq", &self.seq).field("epoch", &self.epoch);
        #[cfg(feature = "text")]
        if let ViewSource::Unavailable(state) = &self.source {
            view.field("unavailable", state);
        }
        view.finish()
    }
}

#[cfg_attr(not(feature = "text"), allow(dead_code))]
pub(crate) fn unavailable(name: &str, state: &str, index_seq: u64, data_seq: u64) -> Error {
    Error::TextUnavailable(format!(
        "full-text index of '{name}' is {state} (index seq {index_seq}, data seq {data_seq}); retry later or rebuild it"
    ))
}

/// Error for a build without the `text` feature.
pub fn not_built() -> Error {
    Error::Unsupported("built without full-text search (cargo feature \"text\")".into())
}

/// What [`probe`] found in a dataset's full-text index (read only, for `sparkles check`).
#[derive(Debug, Default)]
pub(crate) struct TextProbe {
    /// `text.json` exists
    pub configured: bool,
    /// `text.json` does not parse
    pub config_error: Option<String>,
    /// an online configuration is pending
    pub pending: bool,
    /// The installed index already matches the pending configuration.
    pub pending_installed: bool,
    pub pending_error: Option<String>,
    /// this build has no full-text support: only the configuration was read
    pub unsupported: bool,
    /// `<root>/text/` exists
    pub index_dir: bool,
    /// `text.dirty` exists: the index may hold unsynced writes
    pub dirty: bool,
    /// the index could not be opened (or has another schema)
    pub open_error: Option<String>,
    /// The committed files changed throughout the bounded inspection attempts.
    pub changed: bool,
    pub payload: Option<ProbePayload>,
    pub payload_error: Option<String>,
    pub segments: usize,
    pub docs: u64,
    /// segment files looked at
    pub files: usize,
    /// (file relative to `text/`, problem)
    pub damaged: Vec<(String, String)>,
}

impl TextProbe {
    fn check_pending(&mut self, root: &std::path::Path) -> Option<PendingTextConfig> {
        match read_pending_config(root) {
            Ok(intent) => {
                self.pending = intent.is_some();
                self.configured |= self.pending;
                intent
            }
            Err(error) => {
                self.configured = true;
                self.pending_error = Some(error.to_string());
                None
            }
        }
    }
}

/// The commit payload of the index's `meta.json`.
#[derive(Debug)]
pub(crate) struct ProbePayload {
    pub format_ok: bool,
    pub seq: u64,
    pub config_matches: bool,
}

#[cfg(feature = "text")]
pub(crate) use imp::probe;

/// Without full-text support only the configuration can be checked.
#[cfg(not(feature = "text"))]
pub(crate) fn probe(root: &std::path::Path, _checksums: bool) -> TextProbe {
    let mut p = TextProbe::default();
    let _ = p.check_pending(root);
    p.unsupported = p.configured;
    match std::fs::read(root.join("text.json")) {
        Ok(b) => {
            p.configured = true;
            p.unsupported = true;
            if let Err(e) = crate::formats::settings_from_slice::<TextConfig>("text.json", &b) {
                p.config_error = Some(e.to_string());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            p.configured = true;
            p.config_error = Some(e.to_string());
        }
    }
    p
}

/// The longest prefix of `text` that fits in `max_bytes` on a UTF-8 character boundary,
/// matching the literal prefix the full-text index analyzes.
pub fn truncate_text(text: &str, max_bytes: usize) -> &str {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The default full-text analyzer (`SimpleTokenizer`, `RemoveLongFilter(40)`,
/// `LowerCaser`, `AsciiFoldingFilter`), matching the index's `text` field.
#[cfg(feature = "text")]
pub struct StandardAnalyzer(tantivy::tokenizer::TextAnalyzer);

#[cfg(feature = "text")]
impl Default for StandardAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "text")]
impl StandardAnalyzer {
    pub fn new() -> Self {
        Self(imp::standard_analyzer())
    }

    /// Stream every analyzed token of `text` to `each` without allocating per token.
    pub fn for_each_token(&mut self, text: &str, mut each: impl FnMut(&str)) {
        let mut stream = self.0.token_stream(text);
        while let Some(tok) = stream.next() {
            each(&tok.text);
        }
    }
}

/// Placeholder when the `text` feature is disabled.
#[cfg(not(feature = "text"))]
#[derive(Default)]
pub struct StandardAnalyzer;

#[cfg(not(feature = "text"))]
impl StandardAnalyzer {
    pub fn new() -> Self {
        Self
    }

    pub fn for_each_token(&mut self, _text: &str, _each: impl FnMut(&str)) {}
}

#[cfg(feature = "text")]
pub(crate) use imp::{FORMAT as TEXT_INDEX_FORMAT, config_hash, read_config as imp_read_config};
#[cfg(feature = "text")]
pub use imp::{Staged, TextIndex};
#[cfg(feature = "text")]
pub(crate) use imp::{cleanup_staging, next_owner, seed_branch};
#[cfg(feature = "text")]
pub(crate) use search::{QueryOverlay, Reader, Visible, count_documents};
#[cfg(feature = "text")]
pub use search::{search, search_in};

#[cfg(not(feature = "text"))]
/// Placeholder: full-text search is not compiled in.
pub struct TextIndex;

#[cfg(not(feature = "text"))]
pub fn search(
    _ctx: &crate::sparql::ctx::Ctx,
    _spec: &crate::sparql::plan::TextSpec,
    _vars: &[crate::sparql::table::VarId],
) -> Result<crate::sparql::table::Table> {
    Err(not_built())
}

#[cfg(not(feature = "text"))]
pub fn search_in(
    _ctx: &crate::sparql::ctx::Ctx,
    _spec: &crate::sparql::plan::TextSpec,
    _vars: &[crate::sparql::table::VarId],
    _subjects: Option<&[crate::id::Id]>,
    _lenient: bool,
) -> Result<crate::sparql::table::Table> {
    Err(not_built())
}

#[cfg(feature = "text")]
mod imp {
    use super::lazydir::LazySyncDir;
    use super::*;
    use crate::id::{Id, Tag};
    use crate::store::Snapshot;
    use parking_lot::Mutex;
    use rustc_hash::{FxHashMap, FxHashSet};
    use sha2::Digest;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};
    use tantivy::schema::{
        BytesOptions, FAST, Field, IndexRecordOption, STRING, Schema, TextFieldIndexing,
        TextOptions,
    };
    use tantivy::tokenizer::{
        AsciiFoldingFilter, LowerCaser, RemoveLongFilter, SimpleTokenizer, TextAnalyzer,
    };
    use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term};

    /// A bulk commit is applied to the index document by document when it adds at most
    /// one document per `BULK_SHARE` the index holds, or `BULK_MIN`; more are faster to
    /// index by a rebuild, which runs several writer threads.
    const BULK_SHARE: usize = 8;
    const BULK_MIN: usize = 20_000;

    /// The index format. Format 2 keeps each document's terms in columns (fast fields),
    /// where format 1 kept them in the doc store. An index of another format is rebuilt
    /// on open.
    pub(crate) const FORMAT: u32 = 2;
    const TOKENIZER: &str = "sparkles_standard";

    #[derive(Clone)]
    pub(crate) struct Fields {
        key: Field,
        pub(super) s: Field,
        pub(super) p: Field,
        o: Field,
        pub(super) g: Field,
        pub(super) lang: Field,
        pub(super) text: Field,
        /// the stemmed text of each analyzed language (`text_<tag>`), by primary tag
        stemmed: Vec<(String, Field, Analyzer)>,
    }

    impl Fields {
        /// The stemmed field of a language tag's primary subtag and its analyzer, if it
        /// has one.
        fn stemmed_for(&self, tag: &str) -> Option<(Field, Analyzer)> {
            let primary = tag.split('-').next().unwrap_or(tag);
            self.stemmed
                .binary_search_by(|(t, ..)| t.as_str().cmp(primary))
                .ok()
                .map(|i| (self.stemmed[i].1, self.stemmed[i].2))
        }

        /// The field a search with language `lang` searches: the language's stemmed
        /// text when it has an analyzer, else the standard text (`None`).
        pub(super) fn text_for(&self, lang: Option<&str>) -> (Field, Option<Analyzer>) {
            match lang.and_then(|l| self.stemmed_for(l)) {
                Some((f, a)) => (f, Some(a)),
                None => (self.text, None),
            }
        }
    }

    fn schema(config: &TextConfig) -> (Schema, Fields) {
        let mut b = Schema::builder();
        let bytes_indexed = BytesOptions::default().set_indexed();
        let text = |tokenizer: &str| {
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(tokenizer)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
        };
        // A hit's terms are read from columns (fast fields), not from stored documents:
        // a column read costs far less than decompressing a doc store block.
        let fields = Fields {
            key: b.add_bytes_field("key", bytes_indexed.clone()),
            s: b.add_bytes_field("s", bytes_indexed.set_fast()),
            p: b.add_text_field("p", STRING | FAST),
            o: b.add_bytes_field("o", BytesOptions::default().set_fast()),
            g: b.add_text_field("g", STRING | FAST),
            lang: b.add_text_field("lang", STRING),
            text: b.add_text_field("text", text(TOKENIZER)),
            stemmed: config
                .languages
                .resolve()
                .into_iter()
                .map(|(tag, a)| {
                    let f = b.add_text_field(&format!("text_{tag}"), text(&tokenizer_name(a)));
                    (tag, f, a)
                })
                .collect(),
        };
        (b.build(), fields)
    }

    /// The longest token the text field indexes, in bytes.
    pub(super) const MAX_TOKEN: usize = 40;

    fn tokenizer_name(a: Analyzer) -> String {
        format!("sparkles_{}", a.name())
    }

    pub(super) fn standard_analyzer() -> TextAnalyzer {
        TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(RemoveLongFilter::limit(MAX_TOKEN))
            .filter(LowerCaser)
            .filter(AsciiFoldingFilter)
            .build()
    }

    fn register_tokenizer(
        index: &Index,
        config: &TextConfig,
        allow_legacy_morph_v1: bool,
    ) -> Result<()> {
        index.tokenizers().register(TOKENIZER, standard_analyzer());
        for a in Analyzer::every().filter(|a| !a.needs_dictionary()) {
            index
                .tokenizers()
                .register(&tokenizer_name(a), language_analyzer(a));
        }
        for (_, a) in config.languages.resolve() {
            if a.needs_dictionary() {
                index.tokenizers().register(
                    &tokenizer_name(a),
                    dictionary_analyzer(a, config, allow_legacy_morph_v1)?,
                );
            }
        }
        Ok(())
    }

    /// A dictionary analyzer: the installed dictionary, which must match the analysis
    /// fingerprint the configuration recorded (or, for immutable pre-upgrade snapshot
    /// pins, the raw v1 `.sdict` SHA-256), then lowercasing.
    #[cfg(feature = "text-cjk-dict")]
    fn dictionary_analyzer(
        a: Analyzer,
        config: &TextConfig,
        allow_legacy_morph_v1: bool,
    ) -> Result<TextAnalyzer> {
        let recorded = config.dictionaries.get(a.name()).map(String::as_str);
        let tokenizer = match super::dict::load(a.name()) {
            Ok(d) => {
                if recorded == Some(d.fingerprint().as_str()) {
                    d.tokenizer()
                } else if allow_legacy_morph_v1 && d.matches_legacy_morph_v1(recorded) {
                    d.legacy_morph_v1_tokenizer()
                } else {
                    return Err(Error::Invalid(format!(
                        "full-text index: the installed {} dictionary is not the one this index was \
                         configured with; the index adopts it when the store next opens, or when it is \
                         configured again",
                        a.name()
                    )));
                }
            }
            Err(load_err) => {
                // Pre-upgrade named snapshot pins recorded only the raw v1 `.sdict`
                // SHA-256 without a sidecar user dictionary. Open the base `.sdict`
                // directly so a malformed sidecar cannot prevent an unchanged historical
                // pin from opening, while active and current-fingerprint opens still
                // surface the sidecar validation error.
                if allow_legacy_morph_v1
                    && let Ok(base) = super::dict::load_base(a.name())
                    && base.matches_legacy_morph_v1(recorded)
                {
                    base.legacy_morph_v1_tokenizer()
                } else {
                    return Err(load_err);
                }
            }
        };
        Ok(TextAnalyzer::builder(tokenizer)
            .filter(super::filters::MapFilter(super::filters::lowercase))
            .build())
    }

    #[cfg(not(feature = "text-cjk-dict"))]
    fn dictionary_analyzer(
        a: Analyzer,
        _config: &TextConfig,
        _allow_legacy_morph_v1: bool,
    ) -> Result<TextAnalyzer> {
        Err(Error::Unsupported(format!(
            "the {} analyzer needs a build with the text-cjk-dict feature",
            a.name()
        )))
    }

    pub(super) use sparkles_text::language_analyzer;

    /// What every view of one index generation shares.
    pub(crate) struct Shared {
        pub(super) entities: super::entities::Cache,
        pub(crate) fields: Fields,
        pub(crate) config: TextConfig,
        /// ids of terms the searches of this index have looked up
        pub(crate) ids: super::search::IdCache,
    }

    #[derive(serde::Serialize, serde::Deserialize)]
    struct Payload {
        format: u32,
        seq: u64,
        epoch: u64,
        config: String,
    }

    /// What the views of one batch search: a searcher at or after their commits, and
    /// the documents in it that may not match a view's commit (hashes of their subject
    /// and object keys), which are checked against the snapshot.
    #[derive(Clone)]
    pub(crate) struct Resolved {
        pub(crate) searcher: tantivy::Searcher,
        pub(super) overlay: Option<tantivy::Searcher>,
        pub(super) adjusted: bool,
        pub(super) uncertain: Arc<FxHashSet<u64>>,
    }

    impl Resolved {
        pub(super) fn segment(&self, ord: u32) -> &tantivy::SegmentReader {
            let base_segments = self.searcher.segment_readers().len();
            if (ord as usize) >= base_segments
                && let Some(overlay) = &self.overlay
            {
                &overlay.segment_readers()[ord as usize - base_segments]
            } else {
                self.searcher.segment_reader(ord)
            }
        }
    }

    /// The views of the commits applied between two seals share a slot, set when the
    /// batch is sealed (to `None` if the index failed first).
    #[derive(Default)]
    pub(crate) struct Slot(OnceLock<Option<Resolved>>);

    impl Slot {
        fn sealed(searcher: tantivy::Searcher, uncertain: Arc<FxHashSet<u64>>) -> Arc<Slot> {
            let slot = Slot::default();
            let _ = slot.0.set(Some(Resolved {
                searcher,
                overlay: None,
                adjusted: false,
                uncertain,
            }));
            Arc::new(slot)
        }
    }

    /// How long a search on a speculative view waits for its commit's publication.
    const PUBLISH_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

    /// Where a grouped commit's view learns how its publication ended: the view the
    /// live index gave the commit, or `None` when its fence failed and the commit was
    /// never published.
    #[derive(Default)]
    pub(crate) struct Outcome {
        view: OnceLock<Option<Arc<super::TextView>>>,
        lock: Mutex<()>,
        set: parking_lot::Condvar,
    }

    impl Outcome {
        pub(super) fn get(&self) -> Option<&Option<Arc<super::TextView>>> {
            self.view.get()
        }

        fn finish(&self, view: Option<Arc<super::TextView>>) {
            let _g = self.lock.lock();
            let _ = self.view.set(view);
            self.set.notify_all();
        }

        /// The view of commit `seq` once it is published. Only a transaction that starts
        /// from the speculative head of a group searches before that, and every commit in
        /// flight is published or failed by the thread that queued it, so the wait ends
        /// with the commit's fence. A view that the live index could not bring to `seq`
        /// is stale, as on the ordinary path. The wait is bounded by [`PUBLISH_WAIT`]: a
        /// commit whose thread panicked after queueing it waits for the next writer to
        /// lead its fence, and the searching transaction may be that writer, holding the
        /// writer lock. The search then fails with a timeout instead of hanging.
        pub(super) fn published(&self, seq: u64, data_seq: u64) -> Result<&super::TextView> {
            if self.view.get().is_none() {
                let deadline = std::time::Instant::now() + PUBLISH_WAIT;
                let mut g = self.lock.lock();
                while self.view.get().is_none() {
                    if self.set.wait_until(&mut g, deadline).timed_out()
                        && self.view.get().is_none()
                    {
                        return Err(Error::Timeout);
                    }
                }
            }
            match self.view.get() {
                Some(Some(v)) if v.seq == seq => Ok(v),
                Some(Some(v)) => Err(unavailable("dataset", "stale", v.seq, data_seq)),
                _ => Err(Error::Poisoned),
            }
        }
    }

    /// `view` without a link through another commit's [`Outcome`]. A commit that keeps
    /// its base's view, because the index is stale or its apply failed, must not keep
    /// the base's pending view: that view holds the base's outcome, which holds the view
    /// before it, and a stale index would grow the chain by one link per commit until
    /// dropping it overflows the stack. Every view an outcome holds is settled, so one
    /// step suffices. The base of a commit being published was published before it, so
    /// its outcome is set.
    pub(super) fn settled(view: Option<Arc<super::TextView>>) -> Option<Arc<super::TextView>> {
        let v = view?;
        if let super::ViewSource::Pending(p) = &v.source
            && let Some(Some(published)) = p.get()
        {
            return Some(published.clone());
        }
        Some(v)
    }

    /// One document change of a staged commit: the document of a quad the commit
    /// leaves present, or `None` for one it removed.
    struct StagedDoc {
        key: [u8; 16],
        hash: u64,
        doc: Option<TantivyDocument>,
        /// whether a document of the quad may exist from before the commit
        indexed: bool,
    }

    /// A grouped commit's full-text changes (X09 section 17.2). They are computed from
    /// the commit's speculative snapshot under the writer lock, when the commit is
    /// queued, and reach the live index writer only when the commit's fence has made it
    /// durable and the leader publishes it, through [`Staged::apply`]. The live writer, and
    /// so every checkpoint of the index, therefore holds only commits at or below the
    /// durable head of the log. Dropping a `Staged` that was never applied, as a failed
    /// fence does, tells the commit's speculative view that it will not be published.
    pub struct Staged {
        inner: Arc<Inner>,
        seq: u64,
        shared: Arc<Shared>,
        touched: Vec<([Id; 4], bool)>,
        docs: Option<Result<Vec<StagedDoc>>>,
        /// the view of the commit's base, which the commit keeps if the index fails
        prev: Option<Arc<super::TextView>>,
        outcome: Arc<Outcome>,
    }

    impl Staged {
        /// The heap the staged documents hold, which counts against the group commit
        /// queue's limit (X09 item 447): each document's serialized fields, its literal
        /// among them, at their allocated size.
        pub fn bytes(&self) -> u64 {
            let docs = match &self.docs {
                Some(Ok(docs)) => docs,
                _ => return 0,
            };
            docs.iter()
                .map(|d| std::mem::size_of::<StagedDoc>() + d.doc.as_ref().map_or(0, doc_buffer))
                .sum::<usize>() as u64
        }

        /// Apply the commit's changes to the live index, as the ordinary path does for a
        /// commit it has synchronized, and return its view. `snap` is the commit's
        /// snapshot, from which the documents are made again if the index was replaced
        /// since they were staged.
        pub fn apply(mut self, snap: &Snapshot) -> Option<Arc<super::TextView>> {
            let inner = self.inner.clone();
            if let Some(j) = inner.journal.lock().as_mut() {
                j.extend(self.touched.iter().map(|(q, _)| *q));
            }
            let view = if !inner.healthy() {
                settled(self.prev.take())
            } else {
                let current = inner.live.lock().shared.clone();
                let docs = match self.docs.take() {
                    Some(d) if Arc::ptr_eq(&current, &self.shared) => d,
                    _ => inner.documents(snap, &current, &self.touched),
                };
                match docs.and_then(|d| inner.apply_docs(self.seq, d)) {
                    Ok(v) => {
                        if current.config.entities.is_some() {
                            current.entities.update(snap, &self.touched);
                        }
                        Some(v)
                    }
                    Err(e) => {
                        inner.fail_locked(&mut inner.live.lock(), &e);
                        settled(self.prev.take())
                    }
                }
            };
            self.outcome.finish(view.clone());
            view
        }
    }

    impl Drop for Staged {
        fn drop(&mut self) {
            if self.outcome.get().is_none() {
                self.outcome.finish(None);
            }
        }
    }

    impl super::TextView {
        /// The searcher of this view, sealing its batch first if needed.
        pub(crate) fn resolved(&self) -> Result<&Resolved> {
            if let ViewSource::Pending(p) = &self.source {
                return p.published(self.seq, self.seq)?.resolved();
            }
            let ready = self.ready(self.seq)?;
            if ready.slot.0.get().is_none() {
                match ready.owner.upgrade() {
                    Some(owner) => owner.seal_for(&ready.slot),
                    None => {
                        let _ = ready.slot.0.set(None);
                    }
                }
            }
            match ready.slot.0.get() {
                Some(Some(r)) => Ok(r),
                _ => Err(unavailable("dataset", "stale", self.seq, self.seq)),
            }
        }
    }

    impl Live {
        fn writer(&mut self) -> Result<&mut IndexWriter<TantivyDocument>> {
            self.writer
                .as_mut()
                .ok_or_else(|| text_err("the index is closed"))
        }
    }

    struct Live {
        shared: Arc<Shared>,
        /// `None` only once the index is closing
        writer: Option<IndexWriter<TantivyDocument>>,
        reader: IndexReader,
        /// the on-disk directory (`None` in memory or while an index is being built)
        dir: Option<LazySyncDir>,
        /// the first commit since the last checkpoint
        dirty_since: Option<Instant>,
        /// the commit the index reflects (staged or committed), and the one its on-disk
        /// payload names (behind after commits that changed no document, while documents
        /// of removed quads are kept, and until the next Tantivy commit)
        applied: u64,
        committed: u64,
        /// successful Tantivy commits of this live directory, including repeated RDF heads
        commit_generation: u64,
        /// operations (additions and deletions) no Tantivy commit has made visible yet
        staged: usize,
        /// the batch of the views handed out since the last seal, if any
        open: Option<Arc<Slot>>,
        /// the last sealed batch: views of later commits share it while they change
        /// no document
        last: Arc<Slot>,
        /// documents the searcher of the next seal may hold for quads some view of it
        /// does not have (see [`Resolved`])
        uncertain: FxHashSet<u64>,
        /// documents of quads removed since the last seal (key → hash), deleted once it
        /// is sealed: views of the batch from before the removal still find them
        removed: FxHashMap<[u8; 16], u64>,
        /// the first commit that removed one of them
        removed_since: Option<u64>,
        /// background checkpoints in a row that a write raced, so that they kept the
        /// marker (see [`RACED_BEFORE_LOCKED`])
        raced: u32,
    }

    /// The index shared by its [`TextIndex`], the commit tick and the views (which seal
    /// their batch on demand).
    pub(crate) struct Inner {
        root: Option<PathBuf>,
        config: TextConfig,
        owner: u64,
        live: Mutex<Live>,
        epoch: AtomicU64,
        /// set when an update's text maintenance failed: queries get 503 until a rebuild
        stale: Mutex<Option<&'static str>>,
        last_rebuild: Mutex<Option<RebuildInfo>>,
        fail_next_commit: AtomicBool,
        /// the tick seals and checkpoints (off only in tests)
        ticks: AtomicBool,
        retirement_failed: AtomicBool,
        #[cfg(test)]
        after_checkpoint_io: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        /// background checkpoint passes that held live, those of them that cleared the
        /// marker, and background passes of any kind that cleared it, for the crash tests
        #[cfg(feature = "failpoints")]
        background_passes: [AtomicU64; 3],
        #[cfg(feature = "failpoints")]
        before_unlocked_checkpoint: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
        /// Drain timer work admitted before a crash test paused it.
        #[cfg(feature = "failpoints")]
        timer_tick: Mutex<()>,
        #[cfg(test)]
        before_install_checkpoint: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        /// the quads of the commits since an online rebuild's snapshot, while one runs
        journal: Mutex<Option<Vec<[Id; 4]>>>,
        /// held for the whole of a rebuild, so that two never build at once
        rebuilding: Mutex<()>,
        /// the part of the running or last build that is done, as `f32` bits
        progress: AtomicU32,
    }

    /// An online rebuild in progress: other rebuilds wait, and commits are kept in the
    /// journal until it is installed or dropped.
    pub struct RebuildGuard<'a> {
        inner: &'a Arc<Inner>,
        _guard: parking_lot::MutexGuard<'a, ()>,
    }

    impl RebuildGuard<'_> {
        fn take(&self) -> Vec<[Id; 4]> {
            self.inner.journal.lock().take().unwrap_or_default()
        }
    }

    impl Drop for RebuildGuard<'_> {
        fn drop(&mut self) {
            *self.inner.journal.lock() = None;
        }
    }

    /// An index built from a snapshot, not yet in use (see [`TextIndex::build`]).
    pub struct Built {
        index: Index,
        fields: Fields,
        dir: Option<PathBuf>,
        /// the epoch the index gets once installed
        epoch: u64,
        docs: u64,
        started: Instant,
    }

    /// A ready dataset full-text index, including its checkpoint worker.
    ///
    /// Missing or damaged configured indexes on persistent Store open are represented
    /// by unavailable [`TextView`]s until background recovery publishes a ready index.
    /// No placeholder `TextIndex` is exposed during that recovery. Explicit
    /// [`TextIndex::open`] remains synchronous, including its RDF rebuild fallback.
    pub struct TextIndex {
        inner: Arc<Inner>,
        /// the commit tick: dropping the sender stops it
        ticker: Option<(std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>)>,
    }

    /// The hash that stands for a document in [`Resolved::uncertain`].
    pub(super) fn doc_hash(s: &[u8], o: &[u8]) -> u64 {
        key_hash(s) ^ key_hash(o).rotate_left(32)
    }

    /// One term's part of [`doc_hash`] (a search hashes each distinct term once).
    pub(super) fn key_hash(k: &[u8]) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        k.hash(&mut h);
        h.finish()
    }

    pub(crate) fn config_hash(c: &TextConfig) -> String {
        let bytes = serde_json::to_vec(c).unwrap();
        let d = sha2::Sha256::digest(&bytes);
        d.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub(super) fn text_err(e: impl std::fmt::Display) -> Error {
        Error::Invalid(format!("full-text index: {e}"))
    }

    /// `<root>/text.json`, if the dataset has full-text search enabled.
    pub(crate) fn read_config(root: &Path) -> Result<Option<TextConfig>> {
        match std::fs::read(root.join("text.json")) {
            Ok(b) => crate::formats::settings_from_slice("text.json", &b).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// A new, empty index (in `dir`, replacing anything there, or in memory).
    fn new_index(dir: Option<&Path>, config: &TextConfig) -> Result<(Index, Fields)> {
        let (schema, fields) = schema(config);
        let docstore_compression = match DocstoreCompression::effective(config.docstore_compression)
        {
            #[cfg(feature = "zstd")]
            DocstoreCompression::Zstd => {
                tantivy::store::Compressor::Zstd(tantivy::store::ZstdCompressor {
                    compression_level: Some(3),
                })
            }
            #[cfg(not(feature = "zstd"))]
            DocstoreCompression::Zstd => {
                return Err(Error::Unsupported(
                    "full-text index: docstoreCompression zstd needs a build with zstd".into(),
                ));
            }
            DocstoreCompression::Lz4 => tantivy::store::Compressor::Lz4,
            DocstoreCompression::None => tantivy::store::Compressor::None,
        };
        let builder = Index::builder()
            .schema(schema)
            .settings(tantivy::IndexSettings {
                docstore_compression,
                ..Default::default()
            });
        let index = match dir {
            None => builder.create_in_ram().map_err(text_err)?,
            Some(d) => {
                if d.exists() {
                    std::fs::remove_dir_all(d)?;
                }
                std::fs::create_dir_all(d)?;
                builder.create_in_dir(d).map_err(text_err)?
            }
        };
        register_tokenizer(&index, config, false)?;
        Ok((index, fields))
    }

    /// Marker of an index that may hold unsynced writes (next to `<root>/text/`).
    fn marker(root: &Path) -> PathBuf {
        root.join("text.dirty")
    }

    /// Open the index in `<root>/text/` for maintenance without per-commit fsync.
    fn open_index(root: &Path, config: &TextConfig) -> Result<(Index, Fields, LazySyncDir)> {
        open_index_with_mode(root, config, false)
    }

    fn open_index_with_mode(
        root: &Path,
        config: &TextConfig,
        allow_legacy_morph_v1: bool,
    ) -> Result<(Index, Fields, LazySyncDir)> {
        let dir = LazySyncDir::open(&root.join("text"), marker(root))?;
        let index = Index::open(dir.clone()).map_err(text_err)?;
        register_tokenizer(&index, config, allow_legacy_morph_v1)?;
        let (expected, fields) = schema(config);
        if index.schema() != expected {
            return Err(text_err("unexpected index schema"));
        }
        Ok((index, fields, dir))
    }

    /// The bytes at the end of every Tantivy file after its footer's JSON: the JSON's
    /// length and a magic number, both `u32`.
    const FOOTER_TRAILER: u64 = 8;

    /// What is wrong with the file `f` of a committed segment in the index directory
    /// `root`, opened as `d`, or `None` when it exists (and, with `checksums`, matches its
    /// checksum). A crash can leave a file torn to any length. Tantivy's footer parser
    /// rejects a file shorter than 4 bytes but subtracts the 8-byte trailer from the
    /// length of a file of 4 to 7 bytes, which panics, so such a file is reported here
    /// before Tantivy reads it. Any other panic inside the checksum check is reported as
    /// damage too, so that a damaged index is rebuilt rather than failing the open.
    fn file_problem(
        d: &tantivy::directory::ManagedDirectory,
        root: &Path,
        f: &Path,
        checksums: bool,
    ) -> Option<String> {
        match tantivy::directory::Directory::exists(d, f) {
            Ok(true) => {}
            Ok(false) => return Some("missing".into()),
            Err(e) => return Some(e.to_string()),
        }
        if !checksums {
            return None;
        }
        match std::fs::metadata(root.join(f)) {
            Ok(m) if m.len() < FOOTER_TRAILER => {
                return Some(format!("truncated to {} bytes", m.len()));
            }
            Ok(_) => {}
            Err(e) => return Some(e.to_string()),
        }
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| d.validate_checksum(f))) {
            Ok(Ok(true)) => None,
            Ok(Ok(false)) => Some("checksum mismatch".into()),
            Ok(Err(e)) => Some(e.to_string()),
            Err(_) => Some("unreadable footer".into()),
        }
    }

    /// The files of a committed segment, with its deletes file when it has one.
    fn segment_files(meta: &tantivy::SegmentMeta) -> impl Iterator<Item = PathBuf> + '_ {
        use tantivy::index::SegmentComponent as C;
        [
            C::Postings,
            C::Positions,
            C::Terms,
            C::Store,
            C::FastFields,
            C::FieldNorms,
        ]
        .into_iter()
        .chain(meta.delete_opstamp().map(|_| C::Delete))
        .map(|component| meta.relative_path(component))
    }

    /// Check an index in the directory `root` that may hold unsynced writes: every file
    /// of the committed segments must exist and match its checksum.
    fn verify(index: &Index, root: &Path) -> Result<()> {
        let d = index.directory();
        for meta in index.searchable_segment_metas().map_err(text_err)? {
            for f in segment_files(&meta) {
                if let Some(problem) = file_problem(d, root, &f, true) {
                    return Err(text_err(format!(
                        "{} is missing or damaged ({problem})",
                        f.display()
                    )));
                }
            }
        }
        Ok(())
    }

    /// Inspect `<root>/text` without writing anything: the configuration, the commit
    /// payload, and that every file of the committed segments exists (and, with
    /// `checksums`, matches its checksum). A server may commit and merge meanwhile, so
    /// damage is re-checked against a fresh `meta.json` before it is reported.
    pub(crate) fn probe(root: &Path, checksums: bool) -> super::TextProbe {
        probe_with_snapshot(root, checksums, |_| {})
    }

    fn probe_with_snapshot(
        root: &Path,
        checksums: bool,
        mut after_snapshot: impl FnMut(&tantivy::IndexMeta),
    ) -> super::TextProbe {
        let mut p = super::TextProbe::default();
        let pending = p.check_pending(root);
        let active = match read_config(root) {
            Ok(config) => config,
            Err(e) => {
                p.configured = true;
                p.config_error = Some(e.to_string());
                return p;
            }
        };
        let pending = pending.filter(|intent| intent.applies_to(active.as_ref()));
        let pending = pending.as_ref().map(|intent| &intent.config);
        let Some(config) = active.as_ref().or(pending) else {
            return p;
        };
        p.configured = true;
        p.dirty = marker(root).exists();
        let dir = root.join("text");
        p.index_dir = dir.is_dir();
        if !p.index_dir {
            return p;
        }
        for attempt in 0..3 {
            // opening reads `meta.json` and the managed file list; nothing is written
            let index = match Index::open_in_dir(&dir) {
                Ok(i) => i,
                Err(e) => {
                    p.open_error = Some(e.to_string());
                    return p;
                }
            };
            let meta = match index.load_metas() {
                Ok(m) => m,
                Err(e) => {
                    p.open_error = Some(e.to_string());
                    return p;
                }
            };
            p.payload = None;
            p.payload_error = None;
            let payload = meta.payload.as_deref().map(serde_json::from_str::<Payload>);
            let pending_installed = pending.filter(|cfg| {
                matches!(&payload, Some(Ok(pl)) if pl.format == FORMAT && pl.config == config_hash(cfg))
                    && meta.schema == schema(cfg).0
            });
            p.pending_installed = pending_installed.is_some();
            let config = pending_installed.unwrap_or(config);
            if meta.schema != schema(config).0 {
                p.open_error = Some("unexpected index schema".into());
                return p;
            }
            match payload {
                Some(Ok(pl)) => {
                    p.payload = Some(super::ProbePayload {
                        format_ok: pl.format == FORMAT,
                        seq: pl.seq,
                        config_matches: pl.config == config_hash(config),
                    })
                }
                Some(Err(e)) => p.payload_error = Some(e.to_string()),
                None => p.payload_error = Some("no commit payload".into()),
            }
            p.segments = meta.segments.len();
            p.docs = meta.segments.iter().map(|s| s.num_docs() as u64).sum();
            p.files = 0;
            p.damaged.clear();
            after_snapshot(&meta);
            let d = index.directory();
            for m in &meta.segments {
                for f in segment_files(m) {
                    p.files += 1;
                    if let Some(problem) = file_problem(d, &dir, &f, checksums) {
                        p.damaged.push((f.display().to_string(), problem));
                    }
                }
            }
            if p.damaged.is_empty() {
                break;
            }
            // damage is reported only against the latest committed state
            match index.load_metas() {
                Ok(m) if metas_differ(&m, &meta) => {
                    if attempt == 2 {
                        p.changed = true;
                        p.damaged.clear();
                    } else {
                        continue;
                    }
                }
                Err(e) => {
                    p.open_error = Some(e.to_string());
                    break;
                }
                _ => break,
            }
        }
        p
    }

    /// Whether `meta.json` names another set of files than before. A merge replaces
    /// segments and deletes their files, but keeps the opstamp, so the opstamp alone
    /// does not show that a live index moved on.
    fn metas_differ(a: &tantivy::IndexMeta, b: &tantivy::IndexMeta) -> bool {
        a.opstamp != b.opstamp
            || !a
                .segments
                .iter()
                .map(|s| (s.id(), s.delete_opstamp()))
                .eq(b.segments.iter().map(|s| (s.id(), s.delete_opstamp())))
    }

    /// How long the index may hold unsynced commits before a checkpoint, and the period
    /// of the tick that seals batches.
    const CHECKPOINT_AFTER: Duration = Duration::from_secs(1);

    /// Background checkpoints in a row that a write may race before the next raced tick
    /// runs a second pass that holds the live writer lock. A checkpoint that a write
    /// raced keeps the marker. Under commits more frequent than a checkpoint's
    /// synchronization every unlocked attempt would race, the marker would never clear,
    /// and every crash would pay verification at open. The locked pass follows an
    /// unlocked one and synchronizes only the files written during it, so it blocks text
    /// publication for a few file synchronizations, and it runs at most once in this
    /// many ticks plus one.
    const RACED_BEFORE_LOCKED: u32 = 3;

    /// Files a locked checkpoint pass may find left to synchronize. A raced tick that
    /// is due a locked pass first repeats its unlocked pass, each time synchronizing only
    /// what was written during the one before, until at most this many files are left.
    /// Under steady commits each repetition takes a fraction of the one before, because
    /// it has only the files of a shorter interval to synchronize, and one that no commit
    /// races clears the marker without holding live at all.
    const LOCKED_FILES: usize = 0;

    /// Unlocked passes a raced tick may repeat before its locked pass, so that commits
    /// written faster than they can be synchronized still end in a locked pass, which
    /// then has the files of one short repetition left.
    const CATCH_UP_PASSES: u32 = 4;

    /// Record one background checkpoint at debug level under the target
    /// `sparkles::text::checkpoint`: how long the tick held the live writer lock before
    /// its file synchronization, how long the synchronization took, and how long text
    /// publication was kept out in all.
    fn note_checkpoint(
        mode: &'static str,
        before_io: Duration,
        io: Duration,
        live_held: Duration,
        outcome: &std::io::Result<bool>,
    ) {
        tracing::debug!(
            target: "sparkles::text::checkpoint",
            mode,
            before_io_us = before_io.as_micros() as u64,
            io_us = io.as_micros() as u64,
            live_held_us = live_held.as_micros() as u64,
            cleared = matches!(outcome, Ok(true)),
            failed = outcome.is_err(),
            "full-text background checkpoint"
        );
    }

    /// Staged operations at which a write seals its batch itself. Commit time grows with
    /// the batch (roughly 20 ms for 10k operations, 55 ms for 40k, measured on 1k-triple
    /// updates), and the first search after a burst would pay it.
    const STAGED_MAX: usize = 16_384;

    /// The single-threaded writer and the reader used between rebuilds.
    fn live_of(
        index: Index,
        fields: Fields,
        config: &TextConfig,
        dir: Option<LazySyncDir>,
        seq: u64,
    ) -> Result<Live> {
        // the writer starts Tantivy's workers from this thread
        crate::threads::spawning();
        let writer = index
            .writer_with_num_threads(1, 32 << 20)
            .map_err(text_err)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(text_err)?;
        Ok(Live {
            shared: Arc::new(Shared {
                entities: Default::default(),
                fields,
                config: config.clone(),
                ids: Default::default(),
            }),
            writer: Some(writer),
            last: Slot::sealed(reader.searcher(), Default::default()),
            reader,
            dir,
            dirty_since: None,
            applied: seq,
            committed: seq,
            commit_generation: 0,
            staged: 0,
            open: None,
            uncertain: Default::default(),
            removed: Default::default(),
            removed_since: None,
            raced: 0,
        })
    }

    /// Document key: a hash of the length-prefixed vocabulary keys of s, p, o, g.
    fn doc_key(keys: [&[u8]; 4]) -> [u8; 16] {
        let mut h = sha2::Sha256::new();
        for k in keys {
            hash_document_term(&mut h, k);
        }
        h.finalize()[..16].try_into().unwrap()
    }

    pub(super) fn hash_document_term(h: &mut sha2::Sha256, k: &[u8]) {
        let mut buf = [0u8; 10];
        let mut v = k.len() as u64;
        let mut n = 0usize;
        while v >= 0x80 {
            buf[n] = (v as u8) | 0x80;
            n += 1;
            v >>= 7;
        }
        buf[n] = v as u8;
        h.update(&buf[..=n]);
        h.update(k);
    }

    /// The lexical form and language tag of a string literal key; `None` for any other
    /// term (IRIs, typed literals, blank nodes, triple terms).
    pub(super) fn string_literal(key: &[u8]) -> Option<(&str, Option<&str>)> {
        let rest = key.strip_prefix(b"\"")?;
        let sep = rest.iter().rposition(|&b| b == 0xFF)?;
        let lex = std::str::from_utf8(&rest[..sep]).ok()?;
        match &rest[sep + 1..] {
            [] => Some((lex, None)),
            [b'@', tag @ ..] => {
                let tag = std::str::from_utf8(tag).ok()?;
                // drop a base direction (`en--ltr`)
                Some((lex, Some(tag.split("--").next().unwrap_or(tag))))
            }
            _ => None,
        }
    }

    /// Key bytes of an id for documents (`_` + big-endian id for blank nodes).
    pub(super) fn term_key(snap: &Snapshot, id: Id) -> Option<Vec<u8>> {
        match id.tag() {
            Tag::BNode => {
                let mut k = vec![b'_'];
                k.extend_from_slice(&id.payload().to_be_bytes());
                Some(k)
            }
            Tag::Vocab | Tag::Delta => snap.key(id).map(|k| k.into_owned()),
            _ => None,
        }
    }

    pub(super) fn graph_name(snap: &Snapshot, g: Id) -> Option<String> {
        if g == Id::DEFAULT_GRAPH {
            return Some(DEFAULT_GRAPH_IRI.to_string());
        }
        match snap.term(g)? {
            oxrdf::Term::NamedNode(n) => Some(n.into_string()),
            oxrdf::Term::BlankNode(b) => Some(format!("_:{}", b.as_str())),
            _ => None,
        }
    }

    /// The quads of `snap` that can be documents under `cfg`: those of the configured
    /// predicates, or with every predicate those whose object is a literal.
    fn for_each_candidate(
        snap: &Snapshot,
        cfg: &TextConfig,
        mut f: impl FnMut(&[Id; 4]) -> Result<()>,
    ) -> Result<()> {
        use crate::index::Perm;
        match &cfg.predicates {
            PredicateSet::Only(ps) => {
                for p in ps {
                    let Some(pid) = snap.lookup_iri(p) else {
                        continue;
                    };
                    snap.scan(Perm::Pso, &[pid.0], |c| {
                        match c {
                            crate::store::Chunk::Block(b, s, e) => {
                                for i in s..e {
                                    f(&Perm::Pso.to_quad(&b.key(i)))?;
                                }
                            }
                            crate::store::Chunk::Row(k) => f(&Perm::Pso.to_quad(&k))?,
                        }
                        Ok(true)
                    })?;
                }
                Ok(())
            }
            PredicateSet::All => for_each_literal_quad(snap, f),
        }
    }

    /// The quads whose object is a literal of the vocabulary, the only ones that can be
    /// documents, in OPS order: the base vocabulary's keys that start with `"`, then
    /// every delta id (the delta vocabulary is not sorted, so its IRIs are read too).
    fn for_each_literal_quad(
        snap: &Snapshot,
        mut f: impl FnMut(&[Id; 4]) -> Result<()>,
    ) -> Result<()> {
        use crate::index::Perm;
        for (from, to) in literal_ranges(snap) {
            snap.scan_between(Perm::Ops, from, to, |c| {
                match c {
                    crate::store::Chunk::Block(b, s, e) => {
                        for i in s..e {
                            f(&Perm::Ops.to_quad(&b.key(i)))?;
                        }
                    }
                    crate::store::Chunk::Row(k) => f(&Perm::Ops.to_quad(&k))?,
                }
                Ok(true)
            })?;
        }
        Ok(())
    }

    /// The ranges of OPS keys that [`for_each_literal_quad`] reads.
    fn literal_ranges(snap: &Snapshot) -> Vec<([u64; 4], [u64; 4])> {
        let mut ranges = Vec::with_capacity(2);
        if let Some((lo, hi)) = snap.generation.vocab.prefix_ids(b"\"") {
            ranges.push((lo.0, hi.0));
        }
        ranges.push((Id::delta(0).0, Id::local(0).0 - 1));
        ranges
            .into_iter()
            .map(|(a, b)| ([a, 0, 0, 0], [b, u64::MAX, u64::MAX, u64::MAX]))
            .collect()
    }

    /// The number of quads that [`for_each_candidate`] visits, for the progress of a
    /// build. The counts come from the block metadata and the blocks at both ends.
    fn candidates(snap: &Snapshot, cfg: &TextConfig) -> Result<u64> {
        use crate::index::Perm;
        let mut n = 0;
        match &cfg.predicates {
            PredicateSet::Only(ps) => {
                for p in ps {
                    if let Some(pid) = snap.lookup_iri(p) {
                        n += snap.count(Perm::Pso, &[pid.0])?;
                    }
                }
            }
            PredicateSet::All => {
                for (from, to) in literal_ranges(snap) {
                    n += snap.count_between(Perm::Ops, from, to)?;
                }
            }
        }
        Ok(n)
    }

    struct Doc {
        key: [u8; 16],
        /// see [`doc_hash`]
        hash: u64,
        doc: Option<TantivyDocument>,
    }

    /// Entries a [`Terms`] memo holds before it starts over (graphs can be many).
    const MEMO_MAX: usize = 1 << 16;
    /// Largest object key cached in [`Terms::last_o`]. Larger literals are not retained
    /// in per-worker memo state so blocked workers do not pin multi-MiB keys.
    const LAST_O_MAX_BYTES: usize = 64 << 10;
    /// Minimum estimated `TantivyDocument` buffer size (`TantivyDocument::default()`
    /// starts with a 1 KiB backing buffer).
    const MIN_DOC_ESTIMATE_BYTES: usize = 1024;
    /// What a document's buffer holds beside the bytes of its values: a length of at most
    /// five bytes before each of them.
    const DOC_OVERHEAD_BYTES: usize = 128;

    /// The bytes of a document's buffer, for memory charges. Tantivy does not show the
    /// capacity, so this is what [`Terms::document`] allocates for these values.
    fn doc_buffer(doc: &TantivyDocument) -> usize {
        use tantivy::schema::Value;
        let values: usize = doc
            .field_values()
            .map(|(_, v)| {
                v.as_str()
                    .map(str::len)
                    .or_else(|| v.as_bytes().map(<[u8]>::len))
                    .unwrap_or(0)
            })
            .sum();
        values
            .saturating_add(DOC_OVERHEAD_BYTES)
            .max(MIN_DOC_ESTIMATE_BYTES)
    }

    /// What documents need of predicates and graphs, decoded once per batch: the IRI (or
    /// graph name), its key, and whether it is in scope.
    struct Terms {
        preds: rustc_hash::FxHashMap<Id, Option<(String, Vec<u8>, bool)>>,
        graphs: rustc_hash::FxHashMap<Id, Option<(String, Vec<u8>, bool)>>,
        /// the last object and its key: a rebuild reads quads in object order
        last_o: Option<(Id, Option<Arc<[u8]>>)>,
        memo_max: usize,
    }

    impl Default for Terms {
        fn default() -> Self {
            Self::with_memo_max(MEMO_MAX)
        }
    }

    impl Terms {
        fn with_memo_max(memo_max: usize) -> Self {
            Self {
                preds: rustc_hash::FxHashMap::default(),
                graphs: rustc_hash::FxHashMap::default(),
                last_o: None,
                memo_max: memo_max.max(1),
            }
        }

        /// The document for a quad (`doc: None` when the quad is out of scope: then only
        /// its key matters, for deletion).
        fn document(
            &mut self,
            snap: &Snapshot,
            f: &Fields,
            cfg: &TextConfig,
            q: &[Id; 4],
        ) -> Option<Doc> {
            self.document_or_key(snap, f, cfg, q, true)
        }

        /// [`document`](Self::document), or with `build` false only the key and hash: an
        /// in-scope quad then gets an empty document.
        fn document_or_key(
            &mut self,
            snap: &Snapshot,
            f: &Fields,
            cfg: &TextConfig,
            q: &[Id; 4],
            build: bool,
        ) -> Option<Doc> {
            self.document_inner::<fn(usize) -> bool>(snap, f, cfg, q, build, None)
        }

        /// Decode and materialize a document for bulk parallel indexing, calling
        /// `admit(estimated_doc_bytes)` before allocating `TantivyDocument`. Returning
        /// `false` from `admit` stops without allocating the document.
        fn document_budgeted(
            &mut self,
            snap: &Snapshot,
            f: &Fields,
            cfg: &TextConfig,
            q: &[Id; 4],
            admit: impl FnMut(usize) -> bool,
        ) -> Option<TantivyDocument> {
            self.document_inner(snap, f, cfg, q, true, Some(admit))
                .and_then(|d| d.doc)
        }

        fn document_inner<A>(
            &mut self,
            snap: &Snapshot,
            f: &Fields,
            cfg: &TextConfig,
            q: &[Id; 4],
            build: bool,
            mut admit: Option<A>,
        ) -> Option<Doc>
        where
            A: FnMut(usize) -> bool,
        {
            if !matches!(q[2].tag(), Tag::Vocab | Tag::Delta) {
                return None;
            }
            let cached_o = match &self.last_o {
                Some((id, o)) if *id == q[2] => Some(o.clone()?),
                _ => None,
            };
            let mut o_small: Option<Arc<[u8]>> = None;
            let mut o_large: Option<std::borrow::Cow<'_, [u8]>> = None;
            let o: &[u8] = if let Some(arc) = cached_o {
                o_small = Some(arc);
                o_small.as_deref().unwrap()
            } else {
                match snap.key(q[2]) {
                    Some(k) if k.len() <= LAST_O_MAX_BYTES => {
                        let arc: Arc<[u8]> = Arc::from(&*k);
                        self.last_o = Some((q[2], Some(arc.clone())));
                        o_small = Some(arc);
                        o_small.as_deref().unwrap()
                    }
                    Some(k) => {
                        // Never retain oversized keys in `last_o`.
                        o_large = Some(k);
                        o_large.as_deref().unwrap()
                    }
                    None => {
                        self.last_o = Some((q[2], None));
                        return None;
                    }
                }
            };
            let (lex, lang) = string_literal(o)?;
            if self.preds.len() >= self.memo_max {
                self.preds.clear();
            }
            if self.graphs.len() >= self.memo_max {
                self.graphs.clear();
            }
            let (p, pk, p_in) = self
                .preds
                .entry(q[1])
                .or_insert_with(|| match snap.term(q[1])? {
                    oxrdf::Term::NamedNode(n) => {
                        let p = n.into_string();
                        let pk = crate::id::iri_key(&p);
                        let p_in = cfg.predicates.contains(&p);
                        Some((p, pk, p_in))
                    }
                    _ => None,
                })
                .as_ref()?;
            let (g, gk, g_in) = self
                .graphs
                .entry(q[3])
                .or_insert_with(|| {
                    let gk = if q[3] == Id::DEFAULT_GRAPH {
                        Vec::new()
                    } else {
                        term_key(snap, q[3])?
                    };
                    let g = graph_name(snap, q[3])?;
                    let g_in = cfg.graphs.include.contains(&g) && !cfg.graphs.exclude.contains(&g);
                    Some((g, gk, g_in))
                })
                .as_ref()?;
            let s = term_key(snap, q[0])?;
            if !(*p_in && *g_in) {
                let key = doc_key([&s, pk, o, gk]);
                let hash = doc_hash(&s, o);
                return Some(Doc {
                    key,
                    hash,
                    doc: None,
                });
            }
            if !build {
                let key = doc_key([&s, pk, o, gk]);
                let hash = doc_hash(&s, o);
                return Some(Doc {
                    key,
                    hash,
                    doc: Some(TantivyDocument::default()),
                });
            }
            let lang_lower = lang.map(str::to_ascii_lowercase);
            let prefix_len = super::truncate_text(lex, cfg.max_text_bytes).len();
            let stemmed = lang_lower.as_deref().and_then(|t| f.stemmed_for(t));
            let o_len = o.len();

            // the values added below, so that the buffer is allocated once at its final
            // size and [`doc_buffer`] can tell that size from the document
            let buffer = 16usize
                .saturating_add(s.len())
                .saturating_add(p.len())
                .saturating_add(o_len)
                .saturating_add(g.len())
                .saturating_add(lang_lower.as_deref().map_or(0, |tag| {
                    tag.len() + tag.split_once('-').map_or(0, |(primary, _)| primary.len())
                }))
                .saturating_add(prefix_len)
                .saturating_add(if stemmed.is_some() { prefix_len } else { 0 })
                .saturating_add(DOC_OVERHEAD_BYTES)
                .max(MIN_DOC_ESTIMATE_BYTES);
            if let Some(admit) = admit.as_mut() {
                let doc_est = std::mem::size_of::<TantivyDocument>().saturating_add(buffer);
                let refetch_large = o_large.is_some();
                if refetch_large {
                    // Drop any multi-MiB key allocation before potentially blocking in
                    // `acquire_bytes`, and reload it only after admission succeeds.
                    drop(o_large.take());
                    if !admit(doc_est) {
                        return None;
                    }
                    o_large = Some(snap.key(q[2])?);
                } else if !admit(doc_est) {
                    return None;
                }
            }

            let o: &[u8] = o_small
                .as_deref()
                .or(o_large.as_deref())
                .expect("object key available after admission");
            let (lex, _) = string_literal(o)?;
            let prefix = super::truncate_text(lex, cfg.max_text_bytes);
            let key = doc_key([&s, pk, o, gk]);
            let hash = doc_hash(&s, o);
            let mut d = TantivyDocument::with_capacity(buffer);
            d.add_bytes(f.key, &key);
            d.add_bytes(f.s, &s);
            d.add_text(f.p, p);
            d.add_bytes(f.o, o);
            d.add_text(f.g, g);
            if let Some(tag) = lang_lower.as_deref() {
                if let Some((primary, _)) = tag.split_once('-') {
                    d.add_text(f.lang, primary);
                }
                d.add_text(f.lang, tag);
            }
            d.add_text(f.text, prefix);
            // a language with an analyzer: the stemmed text too
            if let Some((field, _)) = stemmed {
                d.add_text(field, prefix);
            }
            Some(Doc {
                key,
                hash,
                doc: Some(d),
            })
        }
    }

    /// Build only the literals added by the adjusted view. The caller holds the
    /// memory charge for the writer arena, documents and resulting RAM files.
    pub(super) fn build_overlay(
        ctx: &crate::sparql::ctx::Ctx,
        base: &Snapshot,
        shared: &Shared,
        committed: &tantivy::Searcher,
        charge: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Option<tantivy::Searcher>> {
        let snap = &ctx.snap;
        let config = &shared.config;
        let mut writer = None;
        const DOCS: u64 = 10_000;
        const BYTES: u64 = 128 << 20;
        const ARENA: u64 = 2 << 20;
        let over_budget = |requested| {
            Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Memory,
                limit: BYTES,
                requested,
            })
        };
        let mut documents = 0u64;
        let mut historical_changes = 0u64;
        let mut bytes = 0u64;
        let mut build = |q: &[Id; 4]| -> Result<()> {
            ctx.check()?;
            if snap.historical {
                historical_changes += 1;
                if historical_changes > DOCS {
                    return Err(Error::HistoryUnsupported(
                        "historical full-text search spans more than 10000 changed quads".into(),
                    ));
                }
            }
            if !matches!(q[2].tag(), Tag::Vocab | Tag::Delta)
                || snap
                    .mask
                    .as_ref()
                    .is_some_and(|mask| mask.hides(&q.map(|id| id.0)))
                || base.contains(q)?
                || !snap.contains(q)?
                || !ctx
                    .with_controlled_key(q[2], |key| Ok(string_literal(key).is_some()))?
                    .unwrap_or(false)
            {
                return Ok(());
            }

            // Admission precedes copying RDF keys. Cover the document, analyzer,
            // postings and fast fields while the writer and RAM files overlap.
            let key_cost = |id| {
                ctx.with_controlled_key(id, |key| {
                    (key.len() as u64)
                        .checked_mul(32)
                        .ok_or_else(|| over_budget(u64::MAX))
                })
                .map(|n| n.unwrap_or(0))
            };
            let mut growth = 4096u64;
            for id in q {
                growth = growth
                    .checked_add(key_cost(*id)?)
                    .ok_or_else(|| over_budget(u64::MAX))?;
            }
            let requested = bytes
                .checked_add(growth)
                .ok_or_else(|| over_budget(u64::MAX))?;
            if requested > BYTES {
                return Err(over_budget(requested));
            }
            charge(requested)?;
            // Ineligible documents need only transient state. A fresh Terms keeps
            // predicate/graph keys from accumulating when many are out of scope.
            let Some(Doc { doc: Some(doc), .. }) =
                Terms::default().document(snap, &shared.fields, config, q)
            else {
                return Ok(());
            };
            documents += 1;
            if documents > DOCS {
                return Err(super::uncommitted_changes());
            }
            bytes = requested;
            if writer.is_none() {
                bytes = bytes
                    .checked_add(ARENA)
                    .ok_or_else(|| over_budget(u64::MAX))?;
                if bytes > BYTES {
                    return Err(over_budget(bytes));
                }
                charge(bytes)?;
                let source = committed.index();
                writer = Some(
                    Index::builder()
                        .schema(source.schema())
                        .tokenizers(source.tokenizers().clone())
                        .fast_field_tokenizers(source.fast_field_tokenizer().clone())
                        .single_segment_index_writer(
                            tantivy::directory::RamDirectory::create(),
                            1 << 20,
                        )
                        .map_err(text_err)?,
                );
            }
            ctx.check()?;
            writer
                .as_mut()
                .expect("opened above")
                .add_document(doc)
                .map_err(text_err)
        };
        let mut result = Ok(());
        let target_keys = snap
            .mask
            .as_ref()
            .and_then(|mask| mask.text_delta.as_ref())
            .map_or_else(|| snap.delta.change_keys(), |[ins, del]| [ins, del]);
        crate::store::Delta::changes_between(target_keys, base.delta.change_keys(), |q| {
            result = build(q);
            result.is_ok()
        });
        result?;
        ctx.check()?;
        charge(bytes)?;
        let Some(writer) = writer else {
            return Ok(None);
        };
        let index = writer.finalize().map_err(text_err)?;
        ctx.check()?;
        let reader = index.reader().map_err(text_err)?;
        Ok(Some(reader.searcher()))
    }

    /// Copy a pinned committed Tantivy checkpoint into a branch-owned directory.
    /// Segment metadata is kept alive throughout copying, so upstream merges cannot
    /// garbage-collect its files. A checkpoint after the fork cannot seed that fork.
    pub(crate) fn seed_branch(
        view: &super::TextView,
        root: &Path,
        config: &TextConfig,
        seq: u64,
    ) -> Result<bool> {
        let Ok(ready) = view.ready(seq) else {
            return Ok(false);
        };
        let Some(owner) = ready.owner.upgrade() else {
            return Ok(false);
        };
        let Some(source) = owner.root.as_ref() else {
            return Ok(false);
        };
        let (index, meta) = {
            let live = owner.live.lock();
            let Some(writer) = live.writer.as_ref() else {
                return Ok(false);
            };
            let index = writer.index().clone();
            let meta = index.load_metas().map_err(text_err)?;
            (index, meta)
        };
        let Some(payload) = meta
            .payload
            .as_deref()
            .and_then(|p| serde_json::from_str::<Payload>(p).ok())
        else {
            return Ok(false);
        };
        if payload.format != FORMAT || payload.seq > seq || payload.config != config_hash(config) {
            return Ok(false);
        }
        verify(&index, &source.join("text"))?;
        let tmp = tempfile::Builder::new()
            .prefix(".text-seed-")
            .tempdir_in(root)?;
        let mut files = std::collections::HashSet::new();
        for segment in &meta.segments {
            for file in segment_files(segment) {
                if files.insert(file.clone()) {
                    std::fs::copy(source.join("text").join(&file), tmp.path().join(&file))?;
                    crate::fsutil::sync_file(&tmp.path().join(&file))?;
                }
            }
        }
        files.insert(std::path::PathBuf::from("meta.json"));
        crate::store::write_synced(
            &tmp.path().join("meta.json"),
            &serde_json::to_vec(&meta).map_err(text_err)?,
        )?;
        crate::store::write_synced(
            &tmp.path().join(".managed.json"),
            &serde_json::to_vec(&files).map_err(text_err)?,
        )?;
        // Verify the exact checkpoint being published, rather than whichever
        // checkpoint the upstream has advanced to during copying.
        verify(
            &Index::open_in_dir(tmp.path()).map_err(text_err)?,
            tmp.path(),
        )?;
        crate::store::sync_dir(tmp.path())?;
        std::fs::rename(tmp.path(), root.join("text"))?;
        crate::store::sync_dir(root)?;
        Ok(true)
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum RecoveryReason {
        InMemory,
        Missing,
        Unreadable,
        Metadata,
        Format,
        Configuration,
        Ahead,
        WalCoverage,
        Initialization,
        CatchUp,
    }

    /// Read-only evidence, before any writer or rebuild admission.
    struct ExistingIndex {
        index: Index,
        fields: Fields,
        dir: LazySyncDir,
        payload: Payload,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum OpenClassification {
        Ready { seq: u64, epoch: u64 },
        NeedsRecovery(RecoveryReason),
    }

    /// Pure classification: no filesystem access, writer creation, WAL expansion or
    /// cleanup. A later recovery worker can consume the same decision after admission.
    fn classify_open(
        payload: std::result::Result<&Payload, RecoveryReason>,
        expected_config: &str,
        head: u64,
        first_wal: Option<u64>,
    ) -> OpenClassification {
        let p = match payload {
            Ok(p) => p,
            Err(reason) => return OpenClassification::NeedsRecovery(reason),
        };
        let reason = if p.format != FORMAT {
            Some(RecoveryReason::Format)
        } else if p.config != expected_config {
            Some(RecoveryReason::Configuration)
        } else if p.seq > head {
            Some(RecoveryReason::Ahead)
        } else if p.seq < head && first_wal.is_none_or(|first| first > p.seq + 1) {
            Some(RecoveryReason::WalCoverage)
        } else {
            None
        };
        match reason {
            Some(reason) => OpenClassification::NeedsRecovery(reason),
            None => OpenClassification::Ready {
                seq: p.seq,
                epoch: p.epoch,
            },
        }
    }

    fn inspect_existing(
        root: Option<&Path>,
        config: &TextConfig,
    ) -> std::result::Result<ExistingIndex, RecoveryReason> {
        inspect_existing_with_mode(root, config, false)
    }

    fn inspect_existing_with_mode(
        root: Option<&Path>,
        config: &TextConfig,
        allow_legacy_morph_v1: bool,
    ) -> std::result::Result<ExistingIndex, RecoveryReason> {
        let root = root.ok_or(RecoveryReason::InMemory)?;
        if !root.join("text").exists() {
            return Err(RecoveryReason::Missing);
        }
        let (index, fields, dir) = open_index_with_mode(root, config, allow_legacy_morph_v1)
            .inspect_err(|e| tracing::warn!(target: "sparkles::text::imp", "{e}; rebuilding"))
            .map_err(|_| RecoveryReason::Unreadable)?;
        if dir.is_marked() {
            verify(&index, &root.join("text"))
                .inspect_err(|e| tracing::warn!(target: "sparkles::text::imp", "{e}; rebuilding"))
                .map_err(|_| RecoveryReason::Unreadable)?;
        }
        let meta = index.load_metas().map_err(|_| RecoveryReason::Metadata)?;
        let payload = meta.payload.as_deref().ok_or(RecoveryReason::Metadata)?;
        let payload = serde_json::from_str(payload).map_err(|_| RecoveryReason::Metadata)?;
        Ok(ExistingIndex {
            index,
            fields,
            dir,
            payload,
        })
    }

    impl RecoveryReason {
        fn view(self, seq: u64) -> TextView {
            let state = match self {
                Self::Initialization | Self::CatchUp => UnavailableState::Failed,
                _ => UnavailableState::Rebuilding,
            };
            TextView::unavailable(seq, 0, state)
        }
    }

    pub(crate) fn next_owner() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .expect("text owner identity exhausted")
    }

    fn inner_of(root: Option<&Path>, config: TextConfig, live: Live, epoch: u64) -> Arc<Inner> {
        Arc::new(Inner {
            root: root.map(Path::to_path_buf),
            config,
            owner: next_owner(),
            live: Mutex::new(live),
            epoch: AtomicU64::new(epoch),
            stale: Mutex::new(None),
            last_rebuild: Mutex::new(None),
            fail_next_commit: Default::default(),
            ticks: AtomicBool::new(true),
            retirement_failed: AtomicBool::new(false),
            #[cfg(test)]
            after_checkpoint_io: Mutex::new(None),
            #[cfg(feature = "failpoints")]
            background_passes: Default::default(),
            #[cfg(feature = "failpoints")]
            before_unlocked_checkpoint: Mutex::new(None),
            #[cfg(feature = "failpoints")]
            timer_tick: Mutex::new(()),
            #[cfg(test)]
            before_install_checkpoint: Mutex::new(None),
            journal: Default::default(),
            rebuilding: Default::default(),
            progress: Default::default(),
        })
    }

    type WalChanges = [(u64, Vec<[Id; 4]>)];

    impl TextIndex {
        /// Reuse/verify/catch up an existing persistent index synchronously. `None`
        /// requests background RDF recovery without allocating a placeholder writer.
        pub(crate) fn open_ready<'a>(
            root: &Path,
            config: TextConfig,
            snap: &Snapshot,
            first_wal_seq: Option<u64>,
            load_wal: impl FnOnce() -> Result<std::borrow::Cow<'a, WalChanges>>,
        ) -> Result<Option<(TextIndex, Arc<TextView>)>> {
            Self::open_inner(Some(root), config, snap, first_wal_seq, load_wal, true)
        }

        /// Open the index of a store at its current state `snap` (`root` = `None` for an
        /// in-memory store). An index on disk with the same configuration is reused:
        /// verified first when it may hold unsynced writes, then caught up from `wal` when
        /// it is behind. `wal` holds the quads each commit of the WAL changed, oldest
        /// first, by commit. Otherwise the index is rebuilt. Returns the index and `snap`'s
        /// view. This method completes that fallback synchronously; persistent
        /// [`crate::store::Store::open`] instead queues missing/damaged-index recovery.
        pub fn open(
            root: Option<&Path>,
            config: TextConfig,
            snap: &Snapshot,
            wal: &[(u64, Vec<[Id; 4]>)],
        ) -> Result<(TextIndex, Arc<TextView>)> {
            Ok(Self::open_inner(
                root,
                config,
                snap,
                wal.first().map(|(seq, _)| *seq),
                || Ok(std::borrow::Cow::Borrowed(wal)),
                false,
            )?
            .expect("synchronous text open builds on fallback"))
        }

        fn open_inner<'a>(
            root: Option<&Path>,
            config: TextConfig,
            snap: &Snapshot,
            first_wal_seq: Option<u64>,
            load_wal: impl FnOnce() -> Result<std::borrow::Cow<'a, WalChanges>>,
            background: bool,
        ) -> Result<Option<(TextIndex, Arc<TextView>)>> {
            let hash = config_hash(&config);
            // Verification never hands Tantivy a file too short for its footer, and a
            // panic elsewhere in reading a damaged index means the same as damage.
            let existing = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                inspect_existing(root, &config)
            }))
            .unwrap_or(Err(RecoveryReason::Unreadable));
            let mut classification = classify_open(
                existing.as_ref().map(|e| &e.payload).map_err(|r| *r),
                &hash,
                snap.commit,
                first_wal_seq,
            );
            let ti = |live: Live, epoch: u64| inner_of(root, config.clone(), live, epoch);
            if let OpenClassification::Ready { seq, epoch } = classification {
                if let Some(root) = root {
                    cleanup_staging(root)?;
                }
                let ExistingIndex {
                    index, fields, dir, ..
                } = existing.expect("ready classification has existing index evidence");
                let live = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    live_of(index, fields, &config, Some(dir), seq)
                }))
                .unwrap_or_else(|_| Err(text_err("reading the index panicked")));
                match live {
                    Ok(live) => {
                        let t = ti(live, epoch);
                        let mut touched = Vec::new();
                        if seq < snap.commit {
                            tracing::info!(
                                target: "sparkles::text::imp",
                                "full-text index is at commit {seq}, the data at {}: catching up from the WAL",
                                snap.commit
                            );
                            // Inherited linked-branch changes are materialized only
                            // after reusable metadata proves covered catch-up necessary.
                            let wal = load_wal()?;
                            for (_, qs) in wal.iter().filter(|(s, _)| *s > seq) {
                                touched.extend(qs.iter().map(|q| (*q, true)));
                            }
                        }
                        // A verified or caught-up index is durable before it is used.
                        match t
                            .apply(snap, &touched)
                            .and_then(|v| t.checkpoint().map(|()| v))
                        {
                            Ok(view) => return Ok(Some((TextIndex::start(t), view))),
                            Err(e) => {
                                tracing::warn!(target: "sparkles::text::imp", "full-text index: {e}; rebuilding");
                                classification =
                                    OpenClassification::NeedsRecovery(RecoveryReason::CatchUp);
                            }
                        }
                    }
                    Err(_) => {
                        classification =
                            OpenClassification::NeedsRecovery(RecoveryReason::Initialization);
                    }
                }
            }
            if let OpenClassification::NeedsRecovery(reason) = classification {
                // Classify before allocating a placeholder. Persistent Store open
                // publishes a recovery view; explicit open builds before returning.
                tracing::debug!(target: "sparkles::text::imp", ?reason, view = ?reason.view(snap.commit), "full-text index needs recovery");
                if root.is_some_and(|r| r.join("text").exists()) {
                    tracing::info!(target: "sparkles::text::imp", "full-text index is missing, damaged or behind the WAL; rebuilding");
                }
            }
            if background {
                return Ok(None);
            }
            if let Some(root) = root {
                cleanup_staging(root)?;
            }
            // an empty placeholder until the rebuild below swaps the real one in
            let (index, fields) = new_index(None, &config)?;
            let t = ti(live_of(index, fields, &config, None, 0)?, 0);
            let built = t.build(snap)?;
            let view = t.install(built, snap, &[])?;
            Ok(Some((TextIndex::start(t), view)))
        }

        /// Start the tick that seals batches and checkpoints the index about once a
        /// second. Without it (if the thread cannot start) searches, compaction and close
        /// still seal.
        fn start(inner: Arc<Inner>) -> TextIndex {
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            let weak = Arc::downgrade(&inner);
            let ticker = std::thread::Builder::new()
                .name("sparkles-text".into())
                .spawn(move || {
                    crate::threads::started();
                    while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                        rx.recv_timeout(CHECKPOINT_AFTER)
                    {
                        match weak.upgrade() {
                            Some(inner) => {
                                inner.tick();
                            }
                            None => break,
                        }
                    }
                })
                .inspect_err(
                    |e| tracing::warn!(target: "sparkles::text::imp", "full-text commit tick: {e}"),
                )
                .ok();
            TextIndex {
                inner,
                ticker: ticker.map(|h| (tx, h)),
            }
        }

        pub fn config(&self) -> &TextConfig {
            &self.inner.config
        }

        /// Whether updates are still applied (not stale after a failure).
        pub fn healthy(&self) -> bool {
            self.inner.healthy()
        }

        /// Apply a commit: `log` holds the transaction's effective inserts and deletes
        /// (WAL records) and `snap` the state after it (commit `snap.commit`). The
        /// documents are staged, not committed. Returns the new view, or `None` (the
        /// index is marked stale) on failure.
        pub fn apply_commit(
            &self,
            snap: &Snapshot,
            log: &[(u8, [Id; 4])],
            prev: Option<&Arc<TextView>>,
        ) -> Option<Arc<TextView>> {
            let inner = &self.inner;
            if let Some(j) = inner.journal.lock().as_mut() {
                j.extend(log.iter().map(|(_, q)| *q));
            }
            if !inner.healthy() {
                return settled(prev.cloned());
            }
            let touched = touched_of(log);
            match inner.apply(snap, &touched) {
                Ok(v) => Some(v),
                Err(e) => {
                    inner.fail_locked(&mut inner.live.lock(), &e);
                    settled(prev.cloned())
                }
            }
        }

        /// Stage a grouped commit: compute the documents its changes (`log`) make in
        /// `snap`, the commit's speculative snapshot, without touching the live index.
        /// Returns the staged changes, which [`Staged::apply`] applies when the commit is
        /// published, and the commit's view, which a search waits on until then. `prev`
        /// is the view of the commit's base.
        pub fn stage(
            &self,
            snap: &Snapshot,
            log: &[(u8, [Id; 4])],
            prev: Option<&Arc<super::TextView>>,
        ) -> (Staged, Arc<super::TextView>) {
            let inner = &self.inner;
            let touched = touched_of(log);
            let shared = inner.live.lock().shared.clone();
            // an index that is stale keeps the base's view at publication
            let docs = inner
                .healthy()
                .then(|| inner.documents(snap, &shared, &touched));
            let outcome = Arc::new(Outcome::default());
            let view = Arc::new(super::TextView {
                seq: snap.commit,
                epoch: inner.epoch.load(Ordering::SeqCst),
                owner: inner.owner,
                source: ViewSource::Pending(outcome.clone()),
                uncommitted: false,
                overlay_base: None,
            });
            let staged = Staged {
                inner: inner.clone(),
                seq: snap.commit,
                shared,
                touched,
                docs: Some(docs.unwrap_or(Ok(Vec::new()))),
                prev: prev.cloned(),
                outcome,
            };
            (staged, view)
        }

        /// Whether an online rebuild runs, between [`start_journal`](Self::start_journal)
        /// and the end of its [`install`](Self::install).
        pub fn rebuilding(&self) -> bool {
            self.inner.journal.lock().is_some()
        }

        /// The part of the online rebuild that is done, in `[0, 1]`, while one runs.
        pub(crate) fn rebuild_progress(&self) -> Option<f32> {
            self.rebuilding()
                .then(|| f32::from_bits(self.inner.progress.load(Ordering::Relaxed)))
        }

        /// The commit the live index has applied (staged or committed). It is never above
        /// the store's published head.
        pub fn applied(&self) -> u64 {
            self.inner.live.lock().applied
        }

        /// Make the on-disk index durable, with a payload naming the last applied commit:
        /// reopening it then needs neither verification nor WAL catch-up. Runs about once
        /// a second after writes, before compaction, and on drop.
        pub fn checkpoint(&self) -> Result<()> {
            self.inner.checkpoint()
        }

        /// Drive the real background checkpoint even with its timer paused. This
        /// only ages existing dirty work; it does not stage or publish documents.
        #[cfg(feature = "failpoints")]
        pub(crate) fn checkpoint_background_for_test(&self) -> bool {
            {
                let mut live = self.inner.live.lock();
                if live.dirty_since.is_some() {
                    live.dirty_since = Some(Instant::now() - CHECKPOINT_AFTER);
                }
            }
            self.inner.tick_due()
        }

        /// Race the next unlocked checkpoint passes after their snapshots, without
        /// holding live. The test must pause the timer and run only one checkpoint
        /// driver, because its callback can acquire live while holding the path lease.
        #[cfg(feature = "failpoints")]
        pub(crate) fn set_checkpoint_hook_for_test(
            &self,
            hook: Option<Arc<dyn Fn() + Send + Sync>>,
        ) {
            // A tick that read the enabled flag before the pause must finish before
            // publication can acquire live while holding a checkpoint's path lease.
            let _timer_tick = self.inner.timer_tick.lock();
            assert!(
                !self.inner.ticks.load(Ordering::SeqCst),
                "pause the timer first"
            );
            *self.inner.before_unlocked_checkpoint.lock() = hook;
        }

        /// Stop the live writer's segment merges. Queued indexing work can still race
        /// a locked pass until the test commits it.
        #[cfg(feature = "failpoints")]
        pub(crate) fn stop_merges_for_test(&self) {
            if let Some(writer) = self.inner.live.lock().writer.as_ref() {
                writer.set_merge_policy(Box::new(tantivy::indexer::NoMergePolicy));
            }
        }

        /// The background checkpoint passes that held the live writer lock, those of
        /// them that cleared the marker, and the background passes of any kind that
        /// cleared it.
        #[cfg(feature = "failpoints")]
        pub(crate) fn background_checkpoints_for_test(&self) -> [u64; 3] {
            self.inner
                .background_passes
                .each_ref()
                .map(|n| n.load(Ordering::Relaxed))
        }

        /// Stop maintenance before the store deletes or reuses this index's path.
        /// Old sealed views can keep their searchers, but no writer may touch that path.
        /// The caller owns the store's lifecycle lock and drained writer admission.
        pub(crate) fn retire(&self) -> Result<()> {
            if self.retirement_failed() {
                return Err(text_err(
                    "a failed full-text retirement must be rebuilt or reopened",
                ));
            }
            self.inner.ticks.store(false, Ordering::SeqCst);
            let result = self.inner.close().map(|()| {
                // Stale or already-closed writers can still have background I/O.
                // Drain its pathname lease before the store may reuse the directory.
                let live = self.inner.live.lock();
                let _checkpoint = live.dir.as_ref().map(LazySyncDir::checkpoint_lease);
            });
            if let Err(error) = &result {
                self.inner.retirement_failed.store(true, Ordering::SeqCst);
                self.inner.fail_locked(&mut self.inner.live.lock(), error);
            }
            result
        }

        pub(crate) fn retirement_failed(&self) -> bool {
            self.inner.retirement_failed.load(Ordering::SeqCst)
        }

        /// Rebuild the whole index from `snap` and return its view. On disk, the new
        /// index is built in `text.new/` and swapped in.
        pub fn rebuild(&self, snap: &Snapshot) -> Result<Arc<TextView>> {
            let _one = self.inner.rebuilding.lock();
            let built = self.inner.build(snap)?;
            self.inner.install(built, snap, &[])
        }

        /// Wait for any other rebuild of the index to finish, then hold off others until
        /// the returned guard is dropped. Take it before the store's writer lock: a
        /// rebuild holds it while it waits for that lock.
        pub fn lock_rebuild(&self) -> RebuildGuard<'_> {
            RebuildGuard {
                inner: &self.inner,
                _guard: self.inner.rebuilding.lock(),
            }
        }

        /// [`rebuild`](Self::rebuild), unless another rebuild runs (`None`): for callers
        /// that hold the store's writer lock.
        pub fn try_rebuild(&self, snap: &Snapshot) -> Result<Option<Arc<TextView>>> {
            let Some(_one) = self.inner.rebuilding.try_lock() else {
                return Ok(None);
            };
            let built = self.inner.build(snap)?;
            self.inner.install(built, snap, &[]).map(Some)
        }

        /// The first step of an online rebuild, under the store's writer lock: from now
        /// on the quads of each commit are kept, for [`install`](Self::install).
        pub fn start_journal(&self, _guard: &RebuildGuard<'_>) {
            self.inner.progress.store(0, Ordering::Relaxed);
            *self.inner.journal.lock() = Some(Vec::new());
        }

        /// Build an index from `snap`, while writes go on and the current index serves
        /// searches.
        pub fn build(&self, _guard: &RebuildGuard<'_>, snap: &Snapshot) -> Result<Built> {
            self.inner.build(snap)
        }

        /// Finish an online rebuild under the store's writer lock: bring the built index
        /// from its snapshot to `head` by the quads the commits since then changed, both
        /// of one generation, and put it in place of the current index. Returns `head`'s
        /// view.
        pub fn install(
            &self,
            guard: &RebuildGuard<'_>,
            built: Built,
            head: &Snapshot,
        ) -> Result<Arc<TextView>> {
            let journal = guard.take();
            self.inner.install(built, head, &journal)
        }

        /// Rebuild from `snap` with the guard of a rebuild already held.
        pub fn rebuild_held(
            &self,
            _guard: &RebuildGuard<'_>,
            snap: &Snapshot,
        ) -> Result<Arc<TextView>> {
            let built = self.inner.build(snap)?;
            self.inner.install(built, snap, &[])
        }

        /// After a bulk commit from `old` to `new` (states of different generations):
        /// bring the index to `new` by the documents that differ, and return `new`'s
        /// view. `None` when that would not pay: the index does not reflect `old`, or
        /// the commit adds too many documents for one writer thread, and a rebuild is
        /// then cheaper. Nothing has changed in that case.
        pub fn apply_bulk(&self, old: &Snapshot, new: &Snapshot) -> Result<Option<Arc<TextView>>> {
            if !self.inner.healthy() {
                return Ok(None);
            }
            self.inner.apply_bulk(old, new)
        }

        pub fn status(&self, view: Option<&TextView>, store_seq: u64) -> TextStatus {
            self.inner.status(view, store_seq)
        }

        /// Test hook: make the next update fail.
        #[cfg(any(test, feature = "failpoints"))]
        #[doc(hidden)]
        pub fn fail_next_commit(&self) {
            self.inner.fail_next_commit.store(true, Ordering::SeqCst);
        }

        /// Test hook: pause (or resume) the tick, so staged documents stay uncommitted
        /// until a search, compaction or close.
        #[cfg(any(test, feature = "failpoints"))]
        #[doc(hidden)]
        pub fn set_ticks(&self, on: bool) {
            self.inner.ticks.store(on, Ordering::SeqCst);
        }
    }

    /// The quads a commit's `log` changed, each with whether a document of it may exist
    /// from before the commit. A quad the transaction inserted first was absent before
    /// it, so no document of it can exist yet.
    fn touched_of(log: &[(u8, [Id; 4])]) -> Vec<([Id; 4], bool)> {
        let mut first = FxHashSet::default();
        log.iter()
            .filter(|(_, q)| first.insert(*q))
            .map(|(op, q)| (*q, *op != crate::store::WAL_INSERT))
            .collect()
    }

    fn payload(config: &TextConfig, seq: u64, epoch: u64) -> String {
        serde_json::to_string(&Payload {
            format: FORMAT,
            seq,
            epoch,
            config: config_hash(config),
        })
        .unwrap()
    }

    pub(crate) fn cleanup_staging(root: &Path) -> Result<()> {
        for name in ["text.new", "text.old", "text.configure"] {
            match std::fs::remove_dir_all(root.join(name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        // A branch seed copy interrupted by a crash leaves its temporary directory.
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".text-seed-")
            {
                std::fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    /// Number of candidate quads grouped into one producer work batch. Keeps object
    /// locality in OPS scans and amortizes queue synchronization.
    const BULK_BATCH_QUADS: usize = 1024;
    /// Corpus sizes up to this many candidate quads stay on the single-threaded fast
    /// path without spawning producer or submitter threads.
    const BULK_SMALL_CORPUS_QUADS: usize = BULK_BATCH_QUADS * 2;
    /// Maximum number of parallel document producer workers for one bulk build.
    const BULK_MAX_PRODUCER_WORKERS: usize = 8;
    /// Bounds for decoded document heap bytes held in flight across non-head workers
    /// and the ordered submitter queue.
    const BULK_MIN_INFLIGHT_BYTES: usize = 1 << 20;
    const BULK_MAX_INFLIGHT_BYTES: usize = 16 << 20;
    /// Soft byte cap per emitted sub-batch part so batches with large literals stream
    /// to the writer without accumulating unbounded per-worker buffers.
    const BULK_PART_MAX_BYTES: usize = 512 << 10;
    const BULK_PART_MIN_BYTES: usize = 64 << 10;
    /// Interval for re-checking `check()` while waiting on backpressure or drain.
    const BULK_CHECK_WAIT: Duration = Duration::from_millis(5);

    #[derive(Clone, Copy, Debug)]
    struct BulkBuildLimits {
        /// Number of parallel producer workers (`<= 1` takes the single-threaded fast path).
        producer_workers: usize,
        /// Maximum candidate quads per work batch.
        batch_quads: usize,
        /// Candidate quad count up to which no worker or submitter threads are spawned.
        small_corpus_quads: usize,
        /// Maximum batches in flight (queued + decoding + awaiting ordered submission).
        max_inflight_batches: usize,
        /// Cap on decoded document heap bytes held in flight across non-head workers and
        /// the ordered submitter queue.
        max_inflight_bytes: usize,
        /// Soft byte cap per streamed sub-batch part emitted by a worker.
        part_max_bytes: usize,
        /// Test hook: inject a producer panic when decoding the given batch sequence.
        #[cfg(test)]
        panic_worker_on_seq: Option<u64>,
    }

    impl BulkBuildLimits {
        fn for_build(threads: usize, memory_budget: usize) -> Self {
            if threads <= 1 {
                return Self {
                    producer_workers: 0,
                    batch_quads: BULK_BATCH_QUADS,
                    small_corpus_quads: usize::MAX,
                    max_inflight_batches: 1,
                    max_inflight_bytes: BULK_MIN_INFLIGHT_BYTES,
                    part_max_bytes: BULK_PART_MAX_BYTES,
                    #[cfg(test)]
                    panic_worker_on_seq: None,
                };
            }
            let producer_workers = threads.min(BULK_MAX_PRODUCER_WORKERS);
            let max_inflight_batches = (producer_workers * 2).clamp(4, 16);
            let max_inflight_bytes =
                (memory_budget / 8).clamp(BULK_MIN_INFLIGHT_BYTES, BULK_MAX_INFLIGHT_BYTES);
            let part_max_bytes = (max_inflight_bytes / (producer_workers * 2))
                .clamp(BULK_PART_MIN_BYTES, BULK_PART_MAX_BYTES)
                .min(max_inflight_bytes);
            Self {
                producer_workers,
                batch_quads: BULK_BATCH_QUADS,
                small_corpus_quads: BULK_SMALL_CORPUS_QUADS,
                max_inflight_batches,
                max_inflight_bytes,
                part_max_bytes,
                #[cfg(test)]
                panic_worker_on_seq: None,
            }
        }
    }

    #[cfg(test)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct BulkBuildStats {
        used_parallel: bool,
        workers_spawned: usize,
        batches_enqueued: u64,
        peak_inflight_batches: usize,
        peak_inflight_bytes: usize,
    }

    fn doc_bytes(doc: &TantivyDocument) -> usize {
        std::mem::size_of::<TantivyDocument>() + doc_buffer(doc)
    }

    struct WorkBatch {
        seq: u64,
        quads: Vec<[Id; 4]>,
    }

    struct ReadyPart {
        is_last: bool,
        docs: Vec<TantivyDocument>,
        bytes: usize,
    }

    struct PipelineState {
        /// FIFO queue of raw quad batches awaiting a producer worker.
        work: std::collections::VecDeque<WorkBatch>,
        /// True once the scanner has enqueued its final batch.
        scanner_done: bool,
        /// Batches currently in flight (queued, being decoded, or awaiting final submission).
        inflight_batches: usize,
        /// Heap bytes of decoded documents in `ready` plus bytes reserved by active workers.
        inflight_bytes: usize,
        /// Head-of-line batch sequence number that the submitter is consuming.
        next_seq: u64,
        /// Batch sequence number whose part is currently being submitted, if any.
        submitting_seq: Option<u64>,
        /// Decoded sub-batch parts per `seq`, in emit order (one worker owns each `seq`).
        ready: FxHashMap<u64, std::collections::VecDeque<ReadyPart>>,
        /// Set when cancellation, writer failure, or a worker/scanner error stops the build.
        aborted: bool,
        /// First error reported by the submitter/writer or a panicked worker.
        error: Option<Error>,
        /// Total documents accepted by the submitter.
        docs_submitted: u64,
        #[cfg(test)]
        peak_inflight_batches: usize,
        #[cfg(test)]
        peak_inflight_bytes: usize,
    }

    struct BulkPipeline {
        limits: BulkBuildLimits,
        aborted: AtomicBool,
        state: Mutex<PipelineState>,
        work_cv: parking_lot::Condvar,
        ready_cv: parking_lot::Condvar,
        space_cv: parking_lot::Condvar,
    }

    impl BulkPipeline {
        fn new(limits: BulkBuildLimits) -> Self {
            Self {
                limits,
                aborted: AtomicBool::new(false),
                state: Mutex::new(PipelineState {
                    work: std::collections::VecDeque::new(),
                    scanner_done: false,
                    inflight_batches: 0,
                    inflight_bytes: 0,
                    next_seq: 0,
                    submitting_seq: None,
                    ready: FxHashMap::default(),
                    aborted: false,
                    error: None,
                    docs_submitted: 0,
                    #[cfg(test)]
                    peak_inflight_batches: 0,
                    #[cfg(test)]
                    peak_inflight_bytes: 0,
                }),
                work_cv: parking_lot::Condvar::new(),
                ready_cv: parking_lot::Condvar::new(),
                space_cv: parking_lot::Condvar::new(),
            }
        }

        #[inline]
        fn is_aborted(&self) -> bool {
            self.aborted.load(Ordering::Acquire)
        }

        fn reserve_unit(&self) -> usize {
            self.limits
                .part_max_bytes
                .min(self.limits.max_inflight_bytes)
                .max(1)
        }

        fn abort(&self, err: Option<Error>) {
            let (dropped_work, dropped_ready) = {
                let mut st = self.state.lock();
                st.aborted = true;
                if st.error.is_none() {
                    st.error = err;
                }
                self.aborted.store(true, Ordering::Release);
                let work = std::mem::take(&mut st.work);
                let ready = std::mem::take(&mut st.ready);
                st.inflight_bytes = 0;
                st.submitting_seq = None;
                self.work_cv.notify_all();
                self.ready_cv.notify_all();
                self.space_cv.notify_all();
                (work, ready)
            };
            drop(dropped_work);
            drop(dropped_ready);
        }

        fn take_error(&self) -> Error {
            self.state
                .lock()
                .error
                .take()
                .unwrap_or_else(|| text_err("full-text bulk build aborted"))
        }

        fn enqueue_batch(
            &self,
            seq: u64,
            quads: Vec<[Id; 4]>,
            check: &dyn Fn() -> Result<()>,
        ) -> Result<()> {
            let mut st = self.state.lock();
            loop {
                if st.aborted {
                    let err = st
                        .error
                        .take()
                        .unwrap_or_else(|| text_err("full-text bulk build aborted"));
                    return Err(err);
                }
                if st.inflight_batches < self.limits.max_inflight_batches {
                    st.work.push_back(WorkBatch { seq, quads });
                    st.inflight_batches += 1;
                    #[cfg(test)]
                    {
                        st.peak_inflight_batches =
                            st.peak_inflight_batches.max(st.inflight_batches);
                    }
                    self.work_cv.notify_one();
                    return Ok(());
                }
                self.space_cv.wait_for(&mut st, BULK_CHECK_WAIT);
                if st.aborted {
                    let err = st
                        .error
                        .take()
                        .unwrap_or_else(|| text_err("full-text bulk build aborted"));
                    return Err(err);
                }
                drop(st);
                if let Err(e) = check() {
                    self.abort(None);
                    return Err(e);
                }
                st = self.state.lock();
            }
        }

        fn finish_and_drain(&self, check: &dyn Fn() -> Result<()>) -> Result<u64> {
            let mut st = self.state.lock();
            st.scanner_done = true;
            self.work_cv.notify_all();
            self.ready_cv.notify_all();
            loop {
                if st.aborted {
                    let err = st
                        .error
                        .take()
                        .unwrap_or_else(|| text_err("full-text bulk build aborted"));
                    return Err(err);
                }
                if st.inflight_batches == 0 {
                    debug_assert!(st.ready.is_empty());
                    debug_assert_eq!(st.inflight_bytes, 0);
                    return Ok(st.docs_submitted);
                }
                self.space_cv.wait_for(&mut st, BULK_CHECK_WAIT);
                if st.aborted {
                    let err = st
                        .error
                        .take()
                        .unwrap_or_else(|| text_err("full-text bulk build aborted"));
                    return Err(err);
                }
                if st.inflight_batches == 0 {
                    debug_assert!(st.ready.is_empty());
                    debug_assert_eq!(st.inflight_bytes, 0);
                    return Ok(st.docs_submitted);
                }
                drop(st);
                if let Err(e) = check() {
                    self.abort(None);
                    return Err(e);
                }
                st = self.state.lock();
            }
        }

        fn pop_work(&self) -> Option<WorkBatch> {
            let mut st = self.state.lock();
            loop {
                if st.aborted {
                    return None;
                }
                if let Some(front) = st.work.front() {
                    if front.seq == st.next_seq
                        || st.inflight_bytes < self.limits.max_inflight_bytes
                    {
                        return st.work.pop_front();
                    }
                    self.work_cv.wait(&mut st);
                    continue;
                }
                if st.scanner_done {
                    return None;
                }
                self.work_cv.wait(&mut st);
            }
        }

        /// Reserve `need` bytes for `seq` before materializing a document. Caller must
        /// have flushed any buffered documents (`docs.is_empty()`) before calling when
        /// `need > current_reserved`.
        ///
        /// Non-head workers block until `inflight_bytes + extra <= max_inflight_bytes`,
        /// releasing any held reservation while waiting. The head-of-line worker
        /// (`seq == next_seq`) may proceed once no earlier part of `seq` is still queued
        /// or submitting (`!head_in_flight`), ensuring deadlock-free progress for a single
        /// oversized document while keeping non-head workers locked out until it drains.
        fn acquire_bytes(
            &self,
            seq: u64,
            mut current_reserved: usize,
            need: usize,
        ) -> Option<usize> {
            if need <= current_reserved {
                return Some(current_reserved);
            }
            let mut st = self.state.lock();
            loop {
                if st.aborted {
                    return None;
                }
                let extra = need - current_reserved;
                if st.inflight_bytes.saturating_add(extra) <= self.limits.max_inflight_bytes {
                    st.inflight_bytes = st.inflight_bytes.saturating_add(extra);
                    #[cfg(test)]
                    {
                        st.peak_inflight_bytes = st.peak_inflight_bytes.max(st.inflight_bytes);
                    }
                    return Some(need);
                }

                let head_in_flight = st.submitting_seq == Some(seq)
                    || st.ready.get(&seq).is_some_and(|q| !q.is_empty());
                if seq == st.next_seq && !head_in_flight {
                    st.inflight_bytes = st.inflight_bytes.saturating_add(extra);
                    #[cfg(test)]
                    {
                        st.peak_inflight_bytes = st.peak_inflight_bytes.max(st.inflight_bytes);
                    }
                    return Some(need);
                }

                if current_reserved > 0 {
                    st.inflight_bytes = st.inflight_bytes.saturating_sub(current_reserved);
                    current_reserved = 0;
                    self.work_cv.notify_all();
                }
                self.work_cv.wait(&mut st);
            }
        }

        fn push_part(
            &self,
            seq: u64,
            is_last: bool,
            docs: Vec<TantivyDocument>,
            actual_bytes: usize,
            reserved: usize,
        ) -> bool {
            let mut st = self.state.lock();
            if st.aborted {
                return false;
            }
            st.inflight_bytes = st
                .inflight_bytes
                .saturating_sub(reserved)
                .saturating_add(actual_bytes);
            #[cfg(test)]
            {
                st.peak_inflight_bytes = st.peak_inflight_bytes.max(st.inflight_bytes);
            }
            st.ready.entry(seq).or_default().push_back(ReadyPart {
                is_last,
                docs,
                bytes: actual_bytes,
            });
            if seq == st.next_seq {
                self.ready_cv.notify_one();
            }
            if actual_bytes < reserved {
                self.work_cv.notify_all();
            }
            true
        }

        fn worker_loop(
            &self,
            snap: &Snapshot,
            fields: &Fields,
            config: &TextConfig,
            memo_max: usize,
        ) {
            let mut terms = Terms::with_memo_max(memo_max);
            while let Some(batch) = self.pop_work() {
                #[cfg(test)]
                if self.limits.panic_worker_on_seq == Some(batch.seq) {
                    panic!("injected producer panic on seq {}", batch.seq);
                }
                let mut docs = Vec::new();
                let mut part_bytes = 0usize;
                let mut reserved = 0usize;
                let last_idx = batch.quads.len().saturating_sub(1);
                for (i, q) in batch.quads.iter().enumerate() {
                    if i & 63 == 0 && self.is_aborted() {
                        return;
                    }
                    let mut aborted = false;
                    let doc = terms.document_budgeted(snap, fields, config, q, |est| {
                        if part_bytes.saturating_add(est) <= reserved {
                            return true;
                        }
                        if !docs.is_empty() {
                            if !self.push_part(
                                batch.seq,
                                false,
                                std::mem::take(&mut docs),
                                part_bytes,
                                reserved,
                            ) {
                                aborted = true;
                                return false;
                            }
                            part_bytes = 0;
                            reserved = 0;
                        }
                        let need = est.max(self.reserve_unit());
                        match self.acquire_bytes(batch.seq, reserved, need) {
                            Some(r) => {
                                reserved = r;
                                true
                            }
                            None => {
                                aborted = true;
                                false
                            }
                        }
                    });
                    if aborted {
                        return;
                    }
                    if let Some(d) = doc {
                        let bytes = doc_bytes(&d);
                        docs.push(d);
                        part_bytes = part_bytes.saturating_add(bytes);
                        if part_bytes >= self.limits.part_max_bytes && i < last_idx {
                            if !self.push_part(
                                batch.seq,
                                false,
                                std::mem::take(&mut docs),
                                part_bytes,
                                reserved,
                            ) {
                                return;
                            }
                            part_bytes = 0;
                            reserved = 0;
                        }
                    }
                }
                if !self.push_part(batch.seq, true, docs, part_bytes, reserved) {
                    return;
                }
            }
        }

        fn submitter_loop<S>(&self, mut submit: S)
        where
            S: FnMut(TantivyDocument) -> Result<()>,
        {
            loop {
                let part = {
                    let mut st = self.state.lock();
                    loop {
                        if st.aborted {
                            return;
                        }
                        let next = st.next_seq;
                        if let Some(queue) = st.ready.get_mut(&next)
                            && let Some(part) = queue.pop_front()
                        {
                            if part.is_last {
                                st.ready.remove(&next);
                            }
                            st.submitting_seq = Some(next);
                            break part;
                        }
                        if st.scanner_done && st.inflight_batches == 0 {
                            return;
                        }
                        self.ready_cv.wait(&mut st);
                    }
                };

                let mut submitted = 0u64;
                for (i, d) in part.docs.into_iter().enumerate() {
                    if i & 63 == 0 && self.is_aborted() {
                        return;
                    }
                    if let Err(e) = submit(d) {
                        self.abort(Some(e));
                        return;
                    }
                    submitted += 1;
                }

                {
                    let mut st = self.state.lock();
                    if st.aborted {
                        return;
                    }
                    st.docs_submitted += submitted;
                    st.inflight_bytes = st.inflight_bytes.saturating_sub(part.bytes);
                    st.submitting_seq = None;
                    if part.is_last {
                        st.next_seq += 1;
                        st.inflight_batches -= 1;
                        self.space_cv.notify_one();
                    }
                    self.work_cv.notify_all();
                }
            }
        }
    }

    fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
        if let Some(s) = payload.downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = payload.downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic".to_string()
        }
    }

    fn abort_on_child_panic(
        pipeline: &BulkPipeline,
        role: &str,
        payload: Box<dyn std::any::Any + Send>,
    ) {
        let msg = panic_payload_message(&*payload);
        pipeline.abort(Some(text_err(format!("{role} panicked: {msg}"))));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(payload)));
    }

    struct AbortOnDrop<'a> {
        pipeline: &'a BulkPipeline,
        armed: bool,
        panic_msg: Option<&'static str>,
    }

    impl Drop for AbortOnDrop<'_> {
        fn drop(&mut self) {
            if self.armed {
                self.pipeline.abort(self.panic_msg.map(text_err));
            }
        }
    }

    /// [`populate_writer_with`] without progress.
    #[cfg(test)]
    fn populate_writer<S>(
        snap: &Snapshot,
        fields: &Fields,
        config: &TextConfig,
        limits: BulkBuildLimits,
        check: &dyn Fn() -> Result<()>,
        submit: S,
        stats: Option<&mut BulkBuildStats>,
    ) -> Result<u64>
    where
        S: FnMut(TantivyDocument) -> Result<()> + Send,
    {
        populate_writer_with(snap, fields, config, limits, check, &|_| {}, submit, stats)
    }

    /// Submit the documents of `snap` in scan order, and return their number. `scanned`
    /// hears now and then how many candidate quads were read.
    #[cfg_attr(test, allow(clippy::too_many_arguments))]
    fn populate_writer_with<S>(
        snap: &Snapshot,
        fields: &Fields,
        config: &TextConfig,
        limits: BulkBuildLimits,
        check: &dyn Fn() -> Result<()>,
        scanned: &dyn Fn(usize),
        mut submit: S,
        #[cfg(test)] mut stats: Option<&mut BulkBuildStats>,
    ) -> Result<u64>
    where
        S: FnMut(TantivyDocument) -> Result<()> + Send,
    {
        // Single-threaded fast path (e.g. pinned builds, single-CPU hosts).
        if limits.producer_workers <= 1 {
            let mut terms = Terms::default();
            let mut visits = 0usize;
            let mut docs = 0u64;
            for_each_candidate(snap, config, |q| {
                if visits.is_multiple_of(1024) {
                    check()?;
                    scanned(visits);
                }
                visits += 1;
                if let Some(Doc { doc: Some(d), .. }) = terms.document(snap, fields, config, q) {
                    submit(d)?;
                    docs += 1;
                }
                Ok(())
            })?;
            return Ok(docs);
        }

        let batch_quads = limits.batch_quads.max(1);
        let small_corpus_quads = limits.small_corpus_quads;
        let pipeline = BulkPipeline::new(limits);
        let submit_slot = Mutex::new(Some(submit));

        let result = std::thread::scope(|scope| -> Result<u64> {
            let mut main_guard = AbortOnDrop {
                pipeline: &pipeline,
                armed: false,
                panic_msg: None,
            };
            let mut parallel_active = false;
            let mut fallback_sequential = false;
            let mut fallback_terms = Terms::default();
            let mut fallback_docs = 0u64;
            let mut pending: Vec<[Id; 4]> = Vec::new();
            let mut current_batch: Vec<[Id; 4]> = Vec::new();
            let mut next_batch_seq = 0u64;
            let mut visits = 0usize;

            let scan_res = for_each_candidate(snap, config, |q| {
                if visits.is_multiple_of(1024) {
                    check()?;
                    scanned(visits);
                }
                if parallel_active && visits & 63 == 0 && pipeline.is_aborted() {
                    return Err(pipeline.take_error());
                }
                visits += 1;
                if !matches!(q[2].tag(), Tag::Vocab | Tag::Delta) {
                    return Ok(());
                }

                if fallback_sequential {
                    if let Some(Doc { doc: Some(d), .. }) =
                        fallback_terms.document(snap, fields, config, q)
                    {
                        let mut guard = submit_slot.lock();
                        let sub = guard.as_mut().expect("submitter available in fallback");
                        sub(d)?;
                        fallback_docs += 1;
                    }
                    return Ok(());
                }

                if !parallel_active {
                    if pending.len() < small_corpus_quads {
                        pending.push(*q);
                        return Ok(());
                    }
                    // Corpus exceeded the small-corpus threshold: lazily start the bounded
                    // parallel producer pipeline.
                    let memo_max = (MEMO_MAX / limits.producer_workers).max(1024);
                    let mut spawned_workers = 0usize;
                    for _ in 0..limits.producer_workers {
                        let p = &pipeline;
                        let spawned = std::thread::Builder::new()
                            .name("sparkles-text-prod".into())
                            .spawn_scoped(scope, move || {
                                if let Err(payload) =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        p.worker_loop(snap, fields, config, memo_max);
                                    }))
                                {
                                    abort_on_child_panic(p, "document producer", payload);
                                }
                            });
                        if spawned.is_ok() {
                            spawned_workers += 1;
                        } else {
                            break;
                        }
                    }
                    let submitter_spawned = if spawned_workers > 0 {
                        let p = &pipeline;
                        let slot = &submit_slot;
                        std::thread::Builder::new()
                            .name("sparkles-text-sub".into())
                            .spawn_scoped(scope, move || {
                                if let Err(payload) =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        let sub = slot.lock().take().expect("submitter present");
                                        p.submitter_loop(sub);
                                    }))
                                {
                                    abort_on_child_panic(p, "document submitter", payload);
                                }
                            })
                            .is_ok()
                    } else {
                        false
                    };

                    if spawned_workers == 0 || !submitter_spawned {
                        if spawned_workers > 0 {
                            pipeline.abort(None);
                        }
                        fallback_sequential = true;
                        let mut guard = submit_slot.lock();
                        let sub = guard.as_mut().expect("submitter available in fallback");
                        for (i, pq) in std::mem::take(&mut pending).iter().enumerate() {
                            if i.is_multiple_of(1024) {
                                check()?;
                            }
                            if let Some(Doc { doc: Some(d), .. }) =
                                fallback_terms.document(snap, fields, config, pq)
                            {
                                sub(d)?;
                                fallback_docs += 1;
                            }
                        }
                        if let Some(Doc { doc: Some(d), .. }) =
                            fallback_terms.document(snap, fields, config, q)
                        {
                            sub(d)?;
                            fallback_docs += 1;
                        }
                        return Ok(());
                    }

                    parallel_active = true;
                    main_guard.armed = true;
                    #[cfg(test)]
                    if let Some(s) = stats.as_deref_mut() {
                        s.used_parallel = true;
                        s.workers_spawned = spawned_workers;
                    }

                    // Flush the buffered prefix in exact scan order.
                    let buffered = std::mem::take(&mut pending);
                    let mut idx = 0usize;
                    while idx < buffered.len() {
                        let end = (idx + batch_quads).min(buffered.len());
                        let chunk = buffered[idx..end].to_vec();
                        pipeline.enqueue_batch(next_batch_seq, chunk, check)?;
                        next_batch_seq += 1;
                        idx = end;
                    }
                    current_batch = Vec::with_capacity(batch_quads);
                    current_batch.push(*q);
                    return Ok(());
                }

                current_batch.push(*q);
                if current_batch.len() >= batch_quads {
                    let batch =
                        std::mem::replace(&mut current_batch, Vec::with_capacity(batch_quads));
                    pipeline.enqueue_batch(next_batch_seq, batch, check)?;
                    next_batch_seq += 1;
                }
                Ok(())
            });

            if let Err(e) = scan_res {
                if parallel_active {
                    pipeline.abort(None);
                    main_guard.armed = false;
                }
                return Err(e);
            }

            if fallback_sequential {
                return Ok(fallback_docs);
            }

            if !parallel_active {
                // Small-corpus fast path: zero threads were spawned.
                let mut terms = Terms::default();
                let mut docs = 0u64;
                let mut guard = submit_slot.lock();
                let sub = guard.as_mut().expect("submitter available on fast path");
                for (i, q) in pending.iter().enumerate() {
                    if i.is_multiple_of(1024) {
                        check()?;
                    }
                    if let Some(Doc { doc: Some(d), .. }) = terms.document(snap, fields, config, q)
                    {
                        sub(d)?;
                        docs += 1;
                    }
                }
                return Ok(docs);
            }

            if !current_batch.is_empty() {
                if let Err(e) = pipeline.enqueue_batch(next_batch_seq, current_batch, check) {
                    pipeline.abort(None);
                    main_guard.armed = false;
                    return Err(e);
                }
                #[cfg(test)]
                {
                    next_batch_seq += 1;
                }
            }
            #[cfg(test)]
            if let Some(s) = stats.as_deref_mut() {
                s.batches_enqueued = next_batch_seq;
            }
            let docs = match pipeline.finish_and_drain(check) {
                Ok(docs) => docs,
                Err(e) => {
                    pipeline.abort(None);
                    main_guard.armed = false;
                    return Err(e);
                }
            };
            main_guard.armed = false;
            Ok(docs)
        });

        #[cfg(test)]
        if let Some(s) = stats {
            let st = pipeline.state.lock();
            s.peak_inflight_batches = st.peak_inflight_batches;
            s.peak_inflight_bytes = st.peak_inflight_bytes;
        }

        result
    }

    #[allow(clippy::too_many_arguments)]
    fn build_index(
        root: Option<&Path>,
        config: &TextConfig,
        epoch: u64,
        snap: &Snapshot,
        threads: usize,
        memory_budget: usize,
        check: &dyn Fn() -> Result<()>,
        progress: &dyn Fn(f32),
    ) -> Result<Built> {
        let new_dir = root.map(|r| r.join("text.new"));
        build_in_with(
            new_dir,
            config,
            epoch,
            snap,
            threads,
            memory_budget,
            check,
            progress,
        )
    }

    /// [`build_in_with`] without progress.
    fn build_in(
        new_dir: Option<PathBuf>,
        config: &TextConfig,
        epoch: u64,
        snap: &Snapshot,
        threads: usize,
        memory_budget: usize,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Built> {
        build_in_with(
            new_dir,
            config,
            epoch,
            snap,
            threads,
            memory_budget,
            check,
            &|_| {},
        )
    }

    /// The part of a build's progress that the scan of the quads covers. The index
    /// writer's commit and its merges follow, and report nothing.
    const SCAN_SHARE: f32 = crate::task::TEXT_INDEX_COUNTED.end;

    /// Build the index of `snap`. `progress` hears the part done, from 0 to
    /// [`SCAN_SHARE`].
    #[allow(clippy::too_many_arguments)]
    fn build_in_with(
        new_dir: Option<PathBuf>,
        config: &TextConfig,
        epoch: u64,
        snap: &Snapshot,
        threads: usize,
        memory_budget: usize,
        check: &dyn Fn() -> Result<()>,
        progress: &dyn Fn(f32),
    ) -> Result<Built> {
        let t0 = std::time::Instant::now();
        // The scan reports an unreadable block, so a failed count only loses the progress.
        let total = candidates(snap, config).unwrap_or(0);
        progress(0.0);
        let (index, fields) = new_index(new_dir.as_deref(), config)?;
        let docs = {
            crate::threads::spawning();
            let mut writer: IndexWriter<TantivyDocument> = index
                .writer_with_num_threads(threads, memory_budget)
                .map_err(text_err)?;
            let limits = BulkBuildLimits::for_build(threads, memory_budget);
            let docs = populate_writer_with(
                snap,
                &fields,
                config,
                limits,
                check,
                &|n| {
                    if total > 0 {
                        progress(SCAN_SHARE * (n as f32 / total as f32).min(1.0));
                    }
                },
                |d| {
                    writer.add_document(d).map_err(text_err)?;
                    Ok(())
                },
                #[cfg(test)]
                None,
            )?;
            check()?;
            let payload = payload(config, snap.commit, epoch);
            // a commit starts new Tantivy workers from this thread
            crate::threads::spawning();
            let mut prepared = writer.prepare_commit().map_err(text_err)?;
            prepared.set_payload(&payload);
            prepared.commit().map_err(text_err)?;
            check()?;
            writer.wait_merging_threads().map_err(text_err)?;
            docs
        };
        Ok(Built {
            index,
            fields,
            dir: new_dir,
            epoch,
            docs,
            started: t0,
        })
    }

    impl TextIndex {
        pub(crate) fn build_pin(
            root: &Path,
            config: &TextConfig,
            snap: &Snapshot,
            check: &dyn Fn() -> Result<()>,
        ) -> Result<()> {
            let built = build_in(Some(root.join("text")), config, 1, snap, 1, 32 << 20, check)?;
            crate::store::sync_dir(&root.join("text"))?;
            drop(built);
            Ok(())
        }

        pub(crate) fn probe_pin(
            root: &Path,
            config: &TextConfig,
            seq: u64,
            full: bool,
        ) -> Result<()> {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let existing = Self::inspect_pin(root, config, seq)?;
                if full {
                    verify(&existing.index, &root.join("text"))?;
                }
                Ok(())
            }))
            .unwrap_or_else(|_| Err(text_err("reading the snapshot text index panicked")))
        }

        fn inspect_pin(root: &Path, config: &TextConfig, seq: u64) -> Result<ExistingIndex> {
            let existing = inspect_existing_with_mode(Some(root), config, true)
                .map_err(|reason| text_err(format!("snapshot text index: {reason:?}")))?;
            if existing.payload.format != FORMAT
                || existing.payload.seq != seq
                || existing.payload.config != config_hash(config)
            {
                return Err(text_err(
                    "snapshot text index has the wrong format, commit or configuration",
                ));
            }
            Ok(existing)
        }

        pub(crate) fn open_pin(root: &Path, config: TextConfig, seq: u64) -> Result<Arc<TextView>> {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let ExistingIndex {
                    index,
                    fields,
                    payload,
                    ..
                } = Self::inspect_pin(root, &config, seq)?;
                let reader: tantivy::IndexReader = index
                    .reader_builder()
                    .reload_policy(ReloadPolicy::Manual)
                    .try_into()
                    .map_err(text_err)?;
                Ok(Arc::new(TextView {
                    seq,
                    epoch: payload.epoch,
                    owner: next_owner(),
                    source: ViewSource::Ready(ReadyView {
                        slot: Slot::sealed(reader.searcher(), Default::default()),
                        index: Arc::new(Shared {
                            entities: Default::default(),
                            fields,
                            config,
                            ids: Default::default(),
                        }),
                        owner: std::sync::Weak::new(),
                    }),
                    uncommitted: false,
                    overlay_base: None,
                }))
            }));
            result.unwrap_or_else(|_| Err(text_err("reading the snapshot text index panicked")))
        }

        pub(crate) fn recovery_build(
            staging: Option<PathBuf>,
            config: &TextConfig,
            epoch: u64,
            snap: &Snapshot,
            check: &dyn Fn() -> Result<()>,
            progress: &dyn Fn(f32),
        ) -> Result<Built> {
            check()?;
            // Bound automatic recovery to two writer threads within the existing
            // 64 MiB total arena budget. Single-CPU hosts keep one writer.
            let threads = std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(2);
            build_in_with(
                staging,
                config,
                epoch,
                snap,
                threads,
                64 << 20,
                check,
                progress,
            )
        }

        /// Build the index of `snap` into `root/text` for a store that is not open yet,
        /// such as a new clone, and return the number of documents. The index is
        /// committed at `snap.commit`, so opening the store reuses it. The build uses
        /// the threads and memory of a manual rebuild, because the caller waits for it,
        /// and `check` can stop it between documents.
        pub(crate) fn build_unopened(
            root: &Path,
            config: &TextConfig,
            snap: &Snapshot,
            check: &dyn Fn() -> Result<()>,
        ) -> Result<u64> {
            check()?;
            cleanup_staging(root)?;
            let threads = std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(8);
            let Built {
                index,
                fields,
                dir,
                docs,
                ..
            } = build_index(
                Some(root),
                config,
                1,
                snap,
                threads,
                threads * (64 << 20),
                check,
                &|_| {},
            )?;
            publish_built(Some(root), config, index, fields, dir)?;
            Ok(docs)
        }

        pub(crate) fn recovery_catch_up(
            built: &mut Built,
            config: &TextConfig,
            head: &Snapshot,
            journal: &[[Id; 4]],
            check: &dyn Fn() -> Result<()>,
        ) -> Result<()> {
            catch_up(
                &built.index,
                &built.fields,
                config,
                head,
                journal,
                built.epoch,
                check,
            )
        }

        /// Caller owns final writer admission and completes this durability fence even
        /// if cancellation arrives after admission. No detached worker publishes.
        pub(crate) fn recovery_install(
            root: Option<&Path>,
            config: TextConfig,
            built: Built,
            head: &Snapshot,
        ) -> Result<(Self, Arc<TextView>)> {
            let Built {
                index,
                fields,
                dir,
                epoch,
                docs,
                started,
            } = built;
            let (index, fields, dir) = publish_built(root, &config, index, fields, dir)?;
            let live = live_of(index, fields, &config, dir, head.commit)?;
            let inner = inner_of(root, config, live, epoch);
            *inner.last_rebuild.lock() = Some(RebuildInfo {
                at: crate::commit::rfc3339_ms(crate::commit::now_ms()),
                ms: started.elapsed().as_secs_f64() * 1000.,
                docs,
            });
            let view = {
                let live = inner.live.lock();
                inner.view_in(&live, head.commit, live.last.clone())
            };
            Ok((Self::start(inner), view))
        }
    }

    fn catch_up(
        index: &Index,
        fields: &Fields,
        config: &TextConfig,
        head: &Snapshot,
        journal: &[[Id; 4]],
        epoch: u64,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        crate::threads::spawning();
        let mut writer: IndexWriter<TantivyDocument> = index
            .writer_with_num_threads(1, 32 << 20)
            .map_err(text_err)?;
        writer.set_merge_policy(Box::new(tantivy::indexer::NoMergePolicy));
        let mut terms = Terms::default();
        let mut seen = FxHashSet::default();
        for (i, q) in journal.iter().enumerate() {
            if i % 1024 == 0 {
                check()?;
            }
            if !seen.insert(*q) {
                continue;
            }
            let Some(Doc {
                key,
                doc: Some(doc),
                ..
            }) = terms.document(head, fields, config, q)
            else {
                continue;
            };
            writer.delete_term(Term::from_field_bytes(fields.key, &key));
            if head.contains(q)? {
                writer.add_document(doc).map_err(text_err)?;
            }
        }
        check()?;
        // a commit starts new Tantivy workers from this thread
        crate::threads::spawning();
        let mut prepared = writer.prepare_commit().map_err(text_err)?;
        prepared.set_payload(&payload(config, head.commit, epoch));
        prepared.commit().map_err(text_err)?;
        writer.wait_merging_threads().map_err(text_err)?;
        Ok(())
    }

    fn publish_built(
        root: Option<&Path>,
        config: &TextConfig,
        index: Index,
        fields: Fields,
        new_dir: Option<PathBuf>,
    ) -> Result<(Index, Fields, Option<LazySyncDir>)> {
        match (root, new_dir) {
            (Some(root), Some(new_dir)) => {
                drop(index);
                crate::store::sync_dir(&new_dir)?;
                let cur = root.join("text");
                let old = root.join("text.old");
                if cur.exists() {
                    // An interrupted replacement can leave a directory here. Anything else
                    // is refused, because a rename on Windows would replace a file.
                    match std::fs::remove_dir_all(&old) {
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                        _ => {}
                    }
                    crate::fsutil::set_aside_index(&cur, &old)?;
                    #[cfg(test)]
                    crate::store::text_recovery::hook(root, "old-renamed");
                }
                std::fs::rename(&new_dir, &cur)?;
                #[cfg(test)]
                crate::store::text_recovery::hook(root, "current-renamed");
                crate::store::sync_dir(root)?;
                match std::fs::remove_file(marker(root)) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
                crate::store::sync_dir(root)?;
                let (index, fields, dir) = open_index(root, config)?;
                let _ = std::fs::remove_dir_all(old);
                Ok((index, fields, Some(dir)))
            }
            _ => Ok((index, fields, None)),
        }
    }

    impl Inner {
        /// A view of commit `seq` in `slot`.
        fn view_in(self: &Arc<Self>, live: &Live, seq: u64, slot: Arc<Slot>) -> Arc<TextView> {
            Arc::new(TextView {
                seq,
                epoch: self.epoch.load(Ordering::SeqCst),
                owner: self.owner,
                source: ViewSource::Ready(ReadyView {
                    slot,
                    index: live.shared.clone(),
                    owner: Arc::downgrade(self),
                }),
                uncommitted: false,
                overlay_base: None,
            })
        }

        fn payload(&self, seq: u64) -> String {
            self.payload_with(seq, self.epoch.load(Ordering::SeqCst))
        }

        fn payload_with(&self, seq: u64, epoch: u64) -> String {
            serde_json::to_string(&Payload {
                format: FORMAT,
                seq,
                epoch,
                config: config_hash(&self.config),
            })
            .unwrap()
        }

        fn healthy(&self) -> bool {
            self.stale.lock().is_none()
        }

        /// Mark the index stale after a failure: staged operations are dropped, and the
        /// views of the open batch cannot search.
        fn fail_locked(&self, live: &mut Live, e: &Error) {
            tracing::error!(target: "sparkles::text::imp", "{e}; the full-text index is stale until it is rebuilt");
            if let Ok(w) = live.writer() {
                let _ = w.rollback();
            }
            if let Some(slot) = live.open.take() {
                let _ = slot.0.set(None);
            }
            live.staged = 0;
            live.removed.clear();
            live.removed_since = None;
            *self.stale.lock() = Some(crate::store::index_health::INDEX_UPDATE_FAILED);
        }

        /// Bring the index to `snap` given the quads changed since its commit, each with
        /// whether a document of it may exist, and return the view of `snap`. A present
        /// quad's document is (re-)added and a removed one's kept until the batch is
        /// sealed, so the result depends only on the final state. Nothing is committed.
        fn apply(
            self: &Arc<Self>,
            snap: &Snapshot,
            touched: &[([Id; 4], bool)],
        ) -> Result<Arc<TextView>> {
            let shared = self.live.lock().shared.clone();
            let docs = self.documents(snap, &shared, touched)?;
            let view = self.apply_docs(snap.commit, docs)?;
            if shared.config.entities.is_some() {
                shared.entities.update(snap, touched);
            }
            Ok(view)
        }

        /// The document changes of the quads `touched` in `snap`: the first half of
        /// [`apply`](Self::apply), which reads only the snapshot, so a grouped commit
        /// computes it when it is queued.
        fn documents(
            &self,
            snap: &Snapshot,
            shared: &Shared,
            touched: &[([Id; 4], bool)],
        ) -> Result<Vec<StagedDoc>> {
            let fields = &shared.fields;
            let mut terms = Terms::default();
            let mut seen = FxHashSet::default();
            let mut out = Vec::new();
            for (q, indexed) in touched {
                if !seen.insert(*q) {
                    continue;
                }
                // out of scope: no document can exist (the configuration is the index's)
                let Some(Doc {
                    key,
                    hash,
                    doc: Some(doc),
                }) = terms.document(snap, fields, &self.config, q)
                else {
                    continue;
                };
                let present = snap.contains(q)?;
                if !indexed && !present {
                    // inserted and removed again by the same transaction
                    continue;
                }
                out.push(StagedDoc {
                    key,
                    hash,
                    doc: present.then_some(doc),
                    indexed: *indexed,
                });
            }
            Ok(out)
        }

        /// Apply the document changes of commit `seq` to the live index and return the
        /// commit's view: the second half of [`apply`](Self::apply).
        fn apply_docs(self: &Arc<Self>, seq: u64, docs: Vec<StagedDoc>) -> Result<Arc<TextView>> {
            let mut live = self.live.lock();
            let live = &mut *live;
            let key_field = live.shared.fields.key;
            let changed = !docs.is_empty();
            for StagedDoc {
                key,
                hash,
                doc,
                indexed,
            } in docs
            {
                live.uncertain.insert(hash);
                if let Some(doc) = doc {
                    // deleting is not free even when nothing matches (every commit with
                    // deletes opens each segment to apply them): a fresh quad has no
                    // document unless one was kept for its removal earlier in the batch
                    if live.removed.remove(&key).is_some() || indexed {
                        live.writer()?
                            .delete_term(Term::from_field_bytes(key_field, &key));
                        live.staged += 1;
                    }
                    live.writer()?.add_document(doc).map_err(text_err)?;
                    live.staged += 1;
                } else {
                    live.removed.insert(key, hash);
                    // reopening catches up from the first commit that may have
                    // removed it
                    let since = live.applied + 1;
                    live.removed_since.get_or_insert(since);
                }
            }
            if changed && self.fail_next_commit.swap(false, Ordering::SeqCst) {
                return Err(text_err("injected failure"));
            }
            debug_assert!(
                seq >= live.applied,
                "full-text commits are applied in commit order"
            );
            live.applied = seq;
            let slot = if changed || live.open.is_some() {
                live.open.get_or_insert_with(Default::default).clone()
            } else {
                live.last.clone()
            };
            // a large batch is sealed right away: the search that would seal it pays
            // about as much as the commit costs
            if live.staged + live.removed.len() >= STAGED_MAX {
                self.seal_locked(live)?;
            }
            Ok(self.view_in(live, seq, slot))
        }

        /// See [`TextIndex::apply_bulk`]. The documents of `old` are known by their keys,
        /// and `new`'s candidates are compared against them: a document of `new` whose
        /// key is not among them is added, and the keys of `old` that `new` does not
        /// have are deleted. The change is committed and synced at once, because the
        /// write-ahead log of the new generation does not hold it.
        fn apply_bulk(
            self: &Arc<Self>,
            old: &Snapshot,
            new: &Snapshot,
        ) -> Result<Option<Arc<TextView>>> {
            let t0 = Instant::now();
            let mut live = self.live.lock();
            let live = &mut *live;
            self.settle_locked(live)?;
            if live.applied != old.commit {
                return Ok(None);
            }
            let fields = live.shared.fields.clone();
            let cfg = &self.config;
            let mut keys: Vec<[u8; 16]> = Vec::new();
            let mut terms = Terms::default();
            for_each_candidate(old, cfg, |q| {
                if let Some(Doc {
                    key, doc: Some(_), ..
                }) = terms.document_or_key(old, &fields, cfg, q, false)
                {
                    keys.push(key);
                }
                Ok(())
            })?;
            keys.sort_unstable();
            keys.dedup();
            // past this many additions one writer thread is slower than a rebuild
            let most = (keys.len() / BULK_SHARE).max(BULK_MIN);
            let mut kept = vec![false; keys.len()];
            let mut terms = Terms::default();
            let (mut added, mut too_many) = (0usize, false);
            let writer = live.writer()?;
            for_each_candidate(new, cfg, |q| {
                if too_many {
                    return Ok(());
                }
                let Some(Doc {
                    key, doc: Some(_), ..
                }) = terms.document_or_key(new, &fields, cfg, q, false)
                else {
                    return Ok(());
                };
                match keys.binary_search(&key) {
                    Ok(i) => kept[i] = true,
                    Err(_) => {
                        if added == most {
                            too_many = true;
                            return Ok(());
                        }
                        if let Some(Doc { doc: Some(d), .. }) = terms.document(new, &fields, cfg, q)
                        {
                            writer.add_document(d).map_err(text_err)?;
                            added += 1;
                        }
                    }
                }
                Ok(())
            })?;
            if too_many {
                writer.rollback().map_err(text_err)?;
                return Ok(None);
            }
            let mut deleted = 0usize;
            for (key, _) in keys.iter().zip(&kept).filter(|(_, k)| !**k) {
                writer.delete_term(Term::from_field_bytes(fields.key, key));
                deleted += 1;
            }
            live.applied = new.commit;
            live.staged = added + deleted;
            self.commit_locked(live)?;
            live.uncertain.clear();
            live.last = Slot::sealed(live.reader.searcher(), Default::default());
            self.checkpoint_locked(live)?;
            tracing::info!(
                target: "sparkles::text::imp",
                "full-text index after a bulk commit: {added} documents added and {deleted} removed in {:?}",
                t0.elapsed()
            );
            Ok(Some(self.view_in(live, new.commit, live.last.clone())))
        }

        /// Commit the writer and reload the reader. The payload names the applied commit,
        /// or the one before the first removal whose document is still kept (reopening
        /// catches up from there).
        fn commit_locked(&self, live: &mut Live) -> Result<()> {
            let seq = live.removed_since.map_or(live.applied, |s| s - 1);
            let payload = self.payload(seq);
            // a commit starts new Tantivy workers from this thread
            crate::threads::spawning();
            let mut prepared = live.writer()?.prepare_commit().map_err(text_err)?;
            prepared.set_payload(&payload);
            prepared.commit().map_err(text_err)?;
            live.reader.reload().map_err(text_err)?;
            live.commit_generation = live
                .commit_generation
                .checked_add(1)
                .ok_or_else(|| text_err("full-text commit generation exhausted"))?;
            live.committed = seq;
            live.staged = 0;
            if live.dir.is_some() && live.dirty_since.is_none() {
                live.dirty_since = Some(Instant::now());
            }
            Ok(())
        }

        /// Seal the open batch: commit what is staged (or reuse the searcher when only
        /// removals happened) and give the batch's views their searcher. The documents
        /// of removed quads are then deleted, with the next commit.
        fn seal_locked(&self, live: &mut Live) -> Result<()> {
            let Some(slot) = live.open.clone() else {
                return Ok(());
            };
            let committed = live.staged > 0;
            if committed {
                self.commit_locked(live)?;
            }
            let _ = slot.0.set(Some(Resolved {
                searcher: live.reader.searcher(),
                overlay: None,
                adjusted: false,
                uncertain: Arc::new(live.uncertain.clone()),
            }));
            live.open = None;
            live.last = slot;
            let removed = std::mem::take(&mut live.removed);
            if committed {
                // what later views may still disagree with: the kept documents
                live.uncertain = removed.values().copied().collect();
            }
            let field = live.shared.fields.key;
            for key in removed.keys() {
                live.writer()?
                    .delete_term(Term::from_field_bytes(field, key));
                live.staged += 1;
            }
            live.removed_since = None;
            Ok(())
        }

        /// Seal, then commit the deletions of removed quads' documents: the searcher
        /// then holds exactly the applied state.
        fn settle_locked(&self, live: &mut Live) -> Result<()> {
            self.seal_locked(live)?;
            if live.staged > 0 {
                self.commit_locked(live)?;
                live.uncertain.clear();
                live.last = Slot::sealed(live.reader.searcher(), Default::default());
            }
            Ok(())
        }

        /// Seal the batch of `slot` for a search (read your writes).
        fn seal_for(&self, slot: &Arc<Slot>) {
            let mut live = self.live.lock();
            if slot.0.get().is_some() {
                return;
            }
            if live.open.as_ref().is_some_and(|o| Arc::ptr_eq(o, slot)) {
                if let Err(e) = self.seal_locked(&mut live) {
                    self.fail_locked(&mut live, &e);
                }
            } else {
                // not open any more and never sealed: abandoned by a failure
                let _ = slot.0.set(None);
            }
        }

        /// The tick: seal and settle what the last second staged, and checkpoint an
        /// index that has held unsynced commits for a second.
        fn tick(&self) -> bool {
            #[cfg(feature = "failpoints")]
            let _timer_tick = self.timer_tick.lock();
            self.ticks.load(Ordering::SeqCst) && self.tick_due()
        }

        /// The due checkpoint body, also driven explicitly with the timer paused by
        /// the crash fixture. Both drivers use the same pass and publication logic.
        fn tick_due(&self) -> bool {
            if !self.healthy() {
                return false;
            }
            let mut live = self.live.lock();
            let held = Instant::now();
            if live.writer.is_none() || !self.healthy() {
                return false;
            }
            if let Err(e) = self.settle_locked(&mut live) {
                self.fail_locked(&mut live, &e);
                return false;
            }
            if !live
                .dirty_since
                .is_some_and(|t| t.elapsed() >= CHECKPOINT_AFTER)
            {
                return false;
            }
            if live.committed != live.applied
                && let Err(e) = self.commit_locked(&mut live)
            {
                self.fail_locked(&mut live, &e);
                return false;
            }
            let Some(dir) = live.dir.clone() else {
                return false;
            };
            let generation = live.commit_generation;
            let checkpoint = dir.prepare_checkpoint();
            let before_io = held.elapsed();
            drop(live);
            // File syncing can wait for many journal commits. Publication needs live,
            // so keep only the pathname lease during this background I/O.
            #[cfg(feature = "failpoints")]
            let checkpoint = checkpoint.on_sync(self.before_unlocked_checkpoint.lock().clone());
            let io = Instant::now();
            let result = checkpoint.run();
            let io = io.elapsed();
            #[cfg(test)]
            {
                let hook = self.after_checkpoint_io.lock().take();
                if let Some(hook) = hook {
                    hook();
                }
                if let Some(root) = &self.root {
                    crate::store::text_recovery::hook(root, "text-checkpoint-completed");
                }
            }
            let mut live = self.live.lock();
            if live.writer.is_none() || !live.dir.as_ref().is_some_and(|d| d.same_directory(&dir)) {
                return true;
            }
            note_checkpoint("unlocked", before_io, io, before_io, &result);
            #[cfg(feature = "failpoints")]
            if matches!(result, Ok(true)) {
                self.background_passes[2].fetch_add(1, Ordering::Relaxed);
            }
            match result {
                Ok(true) => {
                    live.raced = 0;
                    if live.commit_generation == generation {
                        live.dirty_since = None;
                    }
                }
                Ok(false) if live.raced >= RACED_BEFORE_LOCKED && self.healthy() => {
                    // Writes raced this attempt and the ones before it. A pass that
                    // holds live keeps text publication out, so only writes that Tantivy
                    // makes from its own threads, such as a merge's, can still race it.
                    // Unlocked passes first catch up on what was written during the one
                    // before, so that the locked pass finds only a few files, which
                    // bounds the stall to a few file synchronizations. The count starts
                    // again either way, so a merge that races the locked pass does not
                    // make the next ticks hold live.
                    live.raced = 0;
                    let mut passes = 0;
                    while passes < CATCH_UP_PASSES
                        && dir.unsynced_files().is_none_or(|n| n > LOCKED_FILES)
                    {
                        passes += 1;
                        let generation = live.commit_generation;
                        let checkpoint = dir.prepare_checkpoint();
                        drop(live);
                        #[cfg(feature = "failpoints")]
                        let checkpoint =
                            checkpoint.on_sync(self.before_unlocked_checkpoint.lock().clone());
                        let io = Instant::now();
                        let result = checkpoint.run();
                        let io = io.elapsed();
                        live = self.live.lock();
                        if live.writer.is_none()
                            || !live.dir.as_ref().is_some_and(|d| d.same_directory(&dir))
                            || !self.healthy()
                        {
                            return true;
                        }
                        note_checkpoint("catch-up", Duration::ZERO, io, Duration::ZERO, &result);
                        #[cfg(feature = "failpoints")]
                        if matches!(result, Ok(true)) {
                            self.background_passes[2].fetch_add(1, Ordering::Relaxed);
                        }
                        match result {
                            Ok(true) => {
                                if live.commit_generation == generation {
                                    live.dirty_since = None;
                                }
                                return true;
                            }
                            Ok(false) => {}
                            Err(e) => {
                                self.fail_locked(&mut live, &e.into());
                                return true;
                            }
                        }
                    }
                    let held = Instant::now();
                    let result = dir.prepare_checkpoint().run();
                    let io = held.elapsed();
                    note_checkpoint("locked", Duration::ZERO, io, io, &result);
                    #[cfg(feature = "failpoints")]
                    if matches!(result, Ok(true)) {
                        self.background_passes[2].fetch_add(1, Ordering::Relaxed);
                    }
                    #[cfg(feature = "failpoints")]
                    {
                        self.background_passes[0].fetch_add(1, Ordering::Relaxed);
                        if matches!(result, Ok(true)) {
                            self.background_passes[1].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    match result {
                        Ok(true) => live.dirty_since = None,
                        Ok(false) => {}
                        Err(e) => self.fail_locked(&mut live, &e.into()),
                    }
                }
                Ok(false) => live.raced = live.raced.saturating_add(1),
                Err(e) => self.fail_locked(&mut live, &e.into()),
            }
            true
        }

        fn checkpoint_locked(&self, live: &mut Live) -> Result<()> {
            self.settle_locked(live)?;
            let Some(dir) = live.dir.clone() else {
                return Ok(());
            };
            if live.committed != live.applied {
                self.commit_locked(live)?;
            }
            if dir.prepare_checkpoint().run()? {
                live.dirty_since = None;
                live.raced = 0;
            }
            Ok(())
        }

        fn checkpoint(&self) -> Result<()> {
            if !self.healthy() {
                return Ok(());
            }
            let mut live = self.live.lock();
            if live.writer.is_none() || !self.healthy() {
                return Ok(());
            }
            self.checkpoint_locked(&mut live)
        }

        /// Build the index of `snap` in `text.new/` (in memory for an in-memory store),
        /// with several writer threads, and commit it. The current index is not touched.
        fn build(self: &Arc<Self>, snap: &Snapshot) -> Result<Built> {
            let threads = std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(8);
            build_index(
                self.root.as_deref(),
                &self.config,
                self.epoch.load(Ordering::SeqCst) + 1,
                snap,
                threads,
                threads * (64 << 20),
                &|| Ok(()),
                &|p| self.progress.store(p.to_bits(), Ordering::Relaxed),
            )
        }

        /// Put a built index in place of the current one, after bringing it from its
        /// snapshot to `head` by the quads in `journal` (ids of `head`'s generation):
        /// each document of such a quad is replaced, or removed when `head` does not
        /// have the quad.
        fn install(
            self: &Arc<Self>,
            built: Built,
            head: &Snapshot,
            journal: &[[Id; 4]],
        ) -> Result<Arc<TextView>> {
            let Built {
                index,
                fields,
                dir: new_dir,
                epoch,
                docs,
                started: t0,
            } = built;
            if !journal.is_empty() {
                catch_up(&index, &fields, &self.config, head, journal, epoch, &|| {
                    Ok(())
                })?;
            }
            let snap = head;
            let mut live = self.live.lock();
            // the views of the old index's open batch get its searcher
            if let Err(e) = self.seal_locked(&mut live) {
                tracing::warn!(target: "sparkles::text::imp", "full-text index: {e}; replaced by the rebuild");
                if let Some(slot) = live.open.take() {
                    let _ = slot.0.set(None);
                }
            }
            // Merge workers also write through the old pathname. Stop them before
            // publishing another index there, while old views retain their searchers.
            if let Some(writer) = live.writer.take()
                && let Err(error) = writer.wait_merging_threads()
            {
                let error = text_err(error);
                self.fail_locked(&mut live, &error);
                return Err(error);
            }
            let old_dir = live.dir.clone();
            #[cfg(test)]
            {
                let hook = self.before_install_checkpoint.lock().take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            let _checkpoint = old_dir.as_ref().map(LazySyncDir::checkpoint_lease);
            let replacement =
                publish_built(self.root.as_deref(), &self.config, index, fields, new_dir).and_then(
                    |(index, fields, dir)| live_of(index, fields, &self.config, dir, snap.commit),
                );
            *live = match replacement {
                Ok(replacement) => replacement,
                Err(error) => {
                    self.fail_locked(&mut live, &error);
                    return Err(error);
                }
            };
            self.epoch.store(epoch, Ordering::SeqCst);
            if self.retirement_failed.swap(false, Ordering::SeqCst) {
                self.ticks.store(true, Ordering::SeqCst);
            }
            let view = self.view_in(&live, snap.commit, live.last.clone());
            drop(live);
            *self.stale.lock() = None;
            *self.last_rebuild.lock() = Some(RebuildInfo {
                at: crate::commit::rfc3339_ms(crate::commit::now_ms()),
                ms: t0.elapsed().as_secs_f64() * 1000.0,
                docs,
            });
            tracing::info!(
                target: "sparkles::text::imp",
                "full-text index rebuilt: {docs} documents in {:?}",
                t0.elapsed()
            );
            Ok(view)
        }

        fn status(&self, view: Option<&TextView>, store_seq: u64) -> TextStatus {
            let mut live = self.live.lock();
            // counts without staged or kept documents
            if self.healthy()
                && let Err(e) = self.settle_locked(&mut live)
            {
                self.fail_locked(&mut live, &e);
            }
            let searcher = live.reader.searcher();
            let stale = *self.stale.lock();
            let seq = view.map_or(0, |v| v.seq);
            let state = match view.map(|v| &v.source) {
                Some(ViewSource::Unavailable(state)) => state.name(),
                _ if stale.is_some() || seq != store_seq => "stale",
                _ => "ready",
            };
            TextStatus {
                enabled: true,
                state: state.into(),
                docs: searcher.num_docs(),
                seq,
                store_seq,
                epoch: self.epoch.load(Ordering::SeqCst),
                disk_bytes: self
                    .root
                    .as_ref()
                    .map_or(0, |r| crate::store::dir_size(&r.join("text"))),
                segments: searcher.segment_readers().len(),
                config: self.config.clone(),
                pending_config: None,
                format_version: FORMAT,
                last_rebuild: self.last_rebuild.lock().clone(),
                code: stale.map(|_| crate::store::index_health::INDEX_FAILED_CODE.into()),
                message: stale.map(str::to_owned),
            }
        }

        /// Seal and commit, let running merges finish (they write metadata too), then
        /// sync.
        fn close(&self) -> Result<()> {
            let mut live = self.live.lock();
            if live.writer.is_none() {
                return Ok(());
            }
            let healthy = self.healthy();
            let settled = if healthy {
                self.settle_locked(&mut live).and_then(|()| {
                    if live.committed != live.applied {
                        self.commit_locked(&mut live)
                    } else {
                        Ok(())
                    }
                })
            } else {
                Ok(())
            };
            // Even a stale or failed index must stop its writer before path reuse.
            let joined = live
                .writer
                .take()
                .expect("the writer was checked above")
                .wait_merging_threads()
                .map_err(text_err);
            settled?;
            joined?;
            if !healthy {
                return Ok(());
            }
            match live.dir.clone() {
                Some(dir) => Ok(dir.checkpoint()?),
                None => Ok(()),
            }
        }
    }

    impl Drop for TextIndex {
        fn drop(&mut self) {
            if let Some((tx, ticker)) = self.ticker.take() {
                drop(tx);
                let _ = ticker.join();
            }
            if let Err(e) = self.inner.close() {
                tracing::warn!(target: "sparkles::text::imp", "full-text index checkpoint on close: {e}");
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn probe_merge_fixture(segments: usize) -> (tempfile::TempDir, IndexWriter) {
            let root = tempfile::tempdir().unwrap();
            let config = TextConfig::default();
            std::fs::write(
                root.path().join("text.json"),
                serde_json::to_vec(&config).unwrap(),
            )
            .unwrap();
            let (index, fields) = new_index(Some(&root.path().join("text")), &config).unwrap();
            let mut writer: IndexWriter = index.writer_with_num_threads(1, 15_000_000).unwrap();
            writer.set_merge_policy(Box::new(tantivy::indexer::NoMergePolicy));
            for seq in 1..=segments {
                writer
                    .add_document(tantivy::doc!(fields.text => "probe"))
                    .unwrap();
                let mut commit = writer.prepare_commit().unwrap();
                commit.set_payload(&payload(&config, seq as u64, 0));
                commit.commit().unwrap();
            }
            assert_eq!(index.load_metas().unwrap().segments.len(), segments);
            (root, writer)
        }

        /// Replace the first two segments without changing the opstamp. The probe's
        /// metadata belongs to a separately opened index, so it cannot pin these files.
        fn merge_probed_segments(root: &Path, writer: &mut IndexWriter, meta: &tantivy::IndexMeta) {
            let old = meta.segments[0].relative_path(tantivy::index::SegmentComponent::Postings);
            let ids: Vec<_> = meta.segments[..2].iter().map(|s| s.id()).collect();
            writer.merge(&ids).wait().unwrap();
            writer.garbage_collect_files().wait().unwrap();
            let after = Index::open_in_dir(root.join("text"))
                .unwrap()
                .load_metas()
                .unwrap();
            assert_eq!(after.opstamp, meta.opstamp, "a merge keeps the opstamp");
            assert!(
                !root.join("text").join(old).exists(),
                "the old file must be gone"
            );
        }

        #[test]
        fn a_probe_retries_a_merge_that_keeps_the_opstamp() {
            let (root, mut writer) = probe_merge_fixture(2);
            let mut snapshots = 0;
            let p = probe_with_snapshot(root.path(), true, |meta| {
                snapshots += 1;
                if snapshots == 1 {
                    merge_probed_segments(root.path(), &mut writer, meta);
                }
            });
            assert_eq!(snapshots, 2, "the probe must inspect the merged metadata");
            assert!(!p.changed);
            assert!(p.open_error.is_none(), "{p:?}");
            assert!(p.damaged.is_empty(), "{p:?}");
            assert_eq!(p.segments, 1);
            assert_eq!(p.docs, 2);
        }

        #[test]
        fn a_probe_never_reports_damage_from_superseded_metadata() {
            let (root, mut writer) = probe_merge_fixture(4);
            let mut snapshots = 0;
            let p = probe_with_snapshot(root.path(), true, |meta| {
                snapshots += 1;
                merge_probed_segments(root.path(), &mut writer, meta);
            });
            assert_eq!(snapshots, 3, "inspection must stay bounded");
            assert!(p.changed, "{p:?}");
            assert!(p.damaged.is_empty(), "{p:?}");
            // Once writes stop, the same probe checks the surviving segment normally.
            let p = probe(root.path(), true);
            assert!(!p.changed);
            assert!(p.open_error.is_none(), "{p:?}");
            assert!(p.damaged.is_empty(), "{p:?}");
            assert_eq!(p.segments, 1);
            assert_eq!(p.docs, 4);
        }

        #[test]
        fn a_background_checkpoint_allows_text_publication() {
            use std::sync::mpsc;
            use tantivy::directory::Directory;

            let root = tempfile::tempdir().unwrap();
            let config = TextConfig::default();
            let (index, _) = new_index(Some(&root.path().join("text")), &config).unwrap();
            drop(index);
            let (index, fields, dir) = open_index(root.path(), &config).unwrap();
            let mut document = TantivyDocument::default();
            document.add_bytes(fields.key, &[1; 16]);
            document.add_text(fields.text, "checkpoint publication probe");
            dir.atomic_write(Path::new("checkpoint-probe"), b"dirty")
                .unwrap();
            let live = live_of(index, fields, &config, Some(dir.clone()), 0).unwrap();
            let inner = inner_of(Some(root.path()), config, live, 0);
            inner.live.lock().dirty_since = Some(Instant::now() - CHECKPOINT_AFTER);

            let (entered_tx, entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let (released_tx, released_rx) = mpsc::channel();
            dir.before_checkpoint_file_sync(move || {
                let _ = entered_tx.send(());
                let released = release_rx.recv_timeout(Duration::from_secs(20));
                let _ = released_tx.send(released.is_ok());
            });
            let tick_inner = inner.clone();
            let tick = std::thread::spawn(move || tick_inner.tick());
            let entered = entered_rx.recv_timeout(Duration::from_secs(5));
            if let Err(error) = entered {
                let _ = release_tx.send(());
                tick.join().unwrap();
                panic!("the real checkpoint did not reach its file sync: {error}");
            }

            let (published_tx, published_rx) = mpsc::channel();
            let publisher_inner = inner.clone();
            let publisher = std::thread::spawn(move || -> Result<()> {
                let view = publisher_inner.apply_docs(
                    1,
                    vec![StagedDoc {
                        key: [1; 16],
                        hash: 1,
                        doc: Some(document),
                        indexed: false,
                    }],
                )?;
                let docs = view.resolved()?.searcher.num_docs();
                let _ = published_tx.send((view.seq, docs));
                Result::Ok(())
            });
            let published = published_rx.recv_timeout(Duration::from_secs(5));
            // Release and join both owned threads before the expected pre-fix assertion.
            let _ = release_tx.send(());
            tick.join().unwrap();
            publisher.join().unwrap().unwrap();
            assert!(released_rx.recv().unwrap(), "the checkpoint latch expired");
            assert_eq!(
                published,
                Ok((1, 1)),
                "an independent background file sync blocked text publication"
            );
        }

        fn checkpoint_fixture() -> (tempfile::TempDir, Arc<Inner>, LazySyncDir) {
            let root = tempfile::tempdir().unwrap();
            let config = TextConfig::default();
            let (index, _) = new_index(Some(&root.path().join("text")), &config).unwrap();
            drop(index);
            let (index, fields, dir) = open_index(root.path(), &config).unwrap();
            let live = live_of(index, fields, &config, Some(dir.clone()), 0).unwrap();
            let inner = inner_of(Some(root.path()), config, live, 0);
            (root, inner, dir)
        }

        #[cfg(feature = "failpoints")]
        #[test]
        fn arming_checkpoint_publication_drains_an_admitted_timer_tick() {
            use std::sync::mpsc;
            let (_root, inner, dir) = checkpoint_fixture();
            publish_checkpoint_document(&inner, 1).unwrap();
            inner.live.lock().dirty_since = Some(Instant::now() - CHECKPOINT_AFTER);
            let (entered_tx, entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            dir.before_checkpoint_file_sync(move || {
                entered_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            });
            let timer_inner = inner.clone();
            let timer = std::thread::spawn(move || timer_inner.tick());
            entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            inner.ticks.store(false, Ordering::SeqCst);
            let (started_tx, started_rx) = mpsc::channel();
            let (armed_tx, armed_rx) = mpsc::channel();
            let hook_inner = inner.clone();
            let armer = std::thread::spawn(move || {
                let index = TextIndex {
                    inner: hook_inner,
                    ticker: None,
                };
                started_tx.send(()).unwrap();
                index.set_checkpoint_hook_for_test(Some(Arc::new(|| {})));
                armed_tx.send(()).unwrap();
                // Avoid close racing the assertions on the admitted checkpoint.
                index.set_checkpoint_hook_for_test(None);
            });
            started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let early = armed_rx.recv_timeout(Duration::from_millis(100));
            // Always release and join owned threads before asserting the regression.
            release_tx.send(()).unwrap();
            assert!(timer.join().unwrap());
            armer.join().unwrap();
            assert!(
                early.is_err(),
                "publication was armed before the admitted timer drained"
            );
            armed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(!inner.tick(), "a later natural tick must remain paused");
        }

        fn publish_checkpoint_document(inner: &Arc<Inner>, seq: u64) -> Result<(u64, u64)> {
            let fields = inner.live.lock().shared.fields.clone();
            let mut document = TantivyDocument::default();
            let mut key = [0; 16];
            key[..8].copy_from_slice(&seq.to_le_bytes());
            document.add_bytes(fields.key, &key);
            document.add_text(fields.text, "checkpoint publication probe");
            let view = inner.apply_docs(
                seq,
                vec![StagedDoc {
                    key,
                    hash: seq,
                    doc: Some(document),
                    indexed: false,
                }],
            )?;
            let documents = view.resolved()?.searcher.num_docs();
            Ok((view.seq, documents))
        }

        fn pause_checkpoint_completion(
            inner: &Inner,
        ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
            use std::sync::mpsc;
            let (entered_tx, entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            *inner.after_checkpoint_io.lock() = Some(Box::new(move || {
                let _ = entered_tx.send(());
                release_rx
                    .recv_timeout(Duration::from_secs(20))
                    .expect("checkpoint completion latch expired");
            }));
            (entered_rx, release_tx)
        }

        #[cfg(feature = "failpoints")]
        #[test]
        fn a_late_timer_completion_is_drained_before_the_forced_baseline() {
            use std::sync::mpsc;
            let (_root, inner, dir) = checkpoint_fixture();
            publish_checkpoint_document(&inner, 1).unwrap();
            inner.live.lock().dirty_since = Some(Instant::now() - CHECKPOINT_AFTER);
            let publishing = inner.clone();
            dir.before_checkpoint_file_sync(move || {
                publish_checkpoint_document(&publishing, 2).unwrap();
            });
            let (entered, release) = pause_checkpoint_completion(&inner);
            let timer_inner = inner.clone();
            let timer = std::thread::spawn(move || timer_inner.tick());
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            inner.ticks.store(false, Ordering::SeqCst);
            let (started_tx, started_rx) = mpsc::channel();
            let (baseline_tx, baseline_rx) = mpsc::channel();
            let phase_inner = inner.clone();
            let phase = std::thread::spawn(move || {
                let index = TextIndex {
                    inner: phase_inner,
                    ticker: None,
                };
                started_tx.send(()).unwrap();
                index.set_checkpoint_hook_for_test(None);
                assert!(index.checkpoint_background_for_test());
                baseline_tx.send(index.inner.live.lock().raced).unwrap();
            });
            started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let early = baseline_rx.recv_timeout(Duration::from_millis(100));
            release.send(()).unwrap();
            assert!(timer.join().unwrap());
            phase.join().unwrap();
            assert!(
                early.is_err(),
                "the forced baseline overtook an old timer completion"
            );
            assert_eq!(baseline_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 0);
        }

        #[test]
        fn a_completed_background_checkpoint_cannot_clear_a_newer_commit() {
            let (root, inner, dir) = checkpoint_fixture();
            publish_checkpoint_document(&inner, 1).unwrap();
            inner.live.lock().dirty_since = Some(Instant::now() - CHECKPOINT_AFTER);
            let (entered, release) = pause_checkpoint_completion(&inner);
            let tick_inner = inner.clone();
            let tick = std::thread::spawn(move || tick_inner.tick());
            let reached = entered.recv_timeout(Duration::from_secs(5));
            let publication = reached
                .as_ref()
                .ok()
                .map(|_| publish_checkpoint_document(&inner, 2));
            let _ = release.send(());
            tick.join().unwrap();
            reached.unwrap();
            assert_eq!(publication.unwrap().unwrap(), (2, 2));
            assert!(inner.live.lock().dirty_since.is_some());
            assert!(dir.is_marked());
            inner.close().unwrap();
            assert!(!dir.is_marked());
            let (index, _, _) = open_index(root.path(), &inner.config).unwrap();
            assert_eq!(index.reader().unwrap().searcher().num_docs(), 2);
        }

        /// Arm a hook at the start of each later pass of a tick: one that finds live free
        /// publishes a document, which races it, and arms the next; the one that holds
        /// live reports it and, in the merge round, writes as a merge does.
        fn later_passes(
            inner: Arc<Inner>,
            dir: LazySyncDir,
            seq: Arc<AtomicU64>,
            merge: bool,
            held_tx: std::sync::mpsc::Sender<bool>,
            depth: u32,
        ) {
            use super::super::lazydir::TestPoint;
            let hook_dir = dir.clone();
            hook_dir.test_hook(TestPoint::CheckpointPassStart, move || {
                let held = inner.live.try_lock().is_none();
                let _ = held_tx.send(held);
                if held {
                    if merge {
                        tantivy::directory::Directory::atomic_write(
                            &dir,
                            Path::new("merge-probe"),
                            b"merge",
                        )?;
                    }
                } else if depth < 2 * CATCH_UP_PASSES {
                    let next = seq.fetch_add(1, Ordering::SeqCst) + 1;
                    publish_checkpoint_document(&inner, next).map_err(std::io::Error::other)?;
                    later_passes(inner, dir, seq, merge, held_tx, depth + 1);
                }
                Ok(())
            });
        }

        /// A publication races every unlocked background checkpoint, inside its file
        /// synchronization. The tick after `RACED_BEFORE_LOCKED` such ticks repeats its
        /// raced unlocked pass, which a publication races again, and then runs a pass
        /// that holds live, so the publication cannot race it, and the marker clears.
        /// When a merge's write races the locked pass instead, the count starts again, so
        /// the following ticks release live and at most one tick in four holds it.
        #[test]
        fn steady_publication_cannot_starve_the_background_checkpoint() {
            use super::super::lazydir::TestPoint;
            let (root, inner, dir) = checkpoint_fixture();
            // a merge could race the locked attempt too
            if let Some(writer) = inner.live.lock().writer.as_ref() {
                writer.set_merge_policy(Box::new(tantivy::indexer::NoMergePolicy));
            }
            publish_checkpoint_document(&inner, 1).unwrap();
            let seq = Arc::new(AtomicU64::new(1));
            for round in 0..3 {
                // the locked pass of this round meets a merge's write
                let merge = round == 1;
                for attempt in 0..=RACED_BEFORE_LOCKED {
                    let locked = attempt == RACED_BEFORE_LOCKED;
                    inner.live.lock().dirty_since = Some(Instant::now() - CHECKPOINT_AFTER);
                    let (hook_inner, hook_seq) = (inner.clone(), seq.clone());
                    let (raced_tx, raced_rx) = std::sync::mpsc::channel();
                    let (held_tx, held_rx) = std::sync::mpsc::channel();
                    dir.test_hook(TestPoint::CheckpointFileSync, move || {
                        // The unlocked pass has released live, so the publication runs
                        // here, between the checkpoint's snapshot and its marker check.
                        let free = hook_inner.live.try_lock().is_some();
                        if free {
                            let next = hook_seq.fetch_add(1, Ordering::SeqCst) + 1;
                            publish_checkpoint_document(&hook_inner, next)
                                .map_err(std::io::Error::other)?;
                        }
                        let _ = raced_tx.send(free);
                        Ok(())
                    });
                    if locked {
                        // Armed once the unlocked pass has finished its I/O, so that only
                        // a later pass of the tick can meet it. A publication races each
                        // repetition of the unlocked pass, and the pass that holds live
                        // meets a merge's write in the merge round.
                        let (hook_inner, hook_dir, hook_seq) =
                            (inner.clone(), dir.clone(), seq.clone());
                        *inner.after_checkpoint_io.lock() = Some(Box::new(move || {
                            later_passes(hook_inner, hook_dir, hook_seq, merge, held_tx, 0);
                        }));
                    }
                    assert!(inner.tick(), "round {round}, attempt {attempt}");
                    dir.clear_test_hooks();
                    let raced = raced_rx
                        .recv_timeout(Duration::from_secs(5))
                        .expect("the checkpoint synchronized no file");
                    assert!(raced, "round {round}, attempt {attempt}: live was held");
                    if locked {
                        let passes: Vec<bool> = held_rx.try_iter().collect();
                        assert!(
                            passes.len() >= 2 && passes[..passes.len() - 1].iter().all(|h| !h),
                            "round {round}: a repetition of the unlocked pass held live: {passes:?}"
                        );
                        assert_eq!(
                            passes.last(),
                            Some(&true),
                            "round {round}: no pass held live: {passes:?}"
                        );
                    }
                    assert!(inner.healthy());
                    let live = inner.live.lock();
                    if locked && merge {
                        assert!(dir.is_marked(), "round {round}: a raced checkpoint cleared");
                        assert!(live.dirty_since.is_some());
                        assert_eq!(live.raced, 0, "the next tick would hold live again");
                    } else if locked {
                        assert!(!dir.is_marked(), "round {round}: the marker never cleared");
                        assert!(live.dirty_since.is_none());
                        assert_eq!(live.raced, 0);
                    } else {
                        assert!(dir.is_marked(), "round {round}, attempt {attempt}");
                        assert!(live.dirty_since.is_some());
                        assert_eq!(live.raced, attempt + 1);
                    }
                }
                // the next round starts from a marked index again
                let next = seq.fetch_add(1, Ordering::SeqCst) + 1;
                publish_checkpoint_document(&inner, next).unwrap();
                assert!(dir.is_marked());
            }
            let published = seq.load(Ordering::SeqCst);
            inner.close().unwrap();
            assert!(!dir.is_marked());
            let (index, _, _) = open_index(root.path(), &inner.config).unwrap();
            assert_eq!(index.reader().unwrap().searcher().num_docs(), published);
        }

        /// When the commits written during the unlocked pass of a tick due a locked
        /// pass leave more than `LOCKED_FILES` files, the tick repeats the unlocked pass
        /// for them first, without live. Nothing races that repetition here, so it clears
        /// the marker and the tick never holds live for its I/O.
        #[test]
        fn a_locked_pass_first_catches_up_without_live() {
            use super::super::lazydir::TestPoint;
            let (_root, inner, dir) = checkpoint_fixture();
            if let Some(writer) = inner.live.lock().writer.as_ref() {
                writer.set_merge_policy(Box::new(tantivy::indexer::NoMergePolicy));
            }
            publish_checkpoint_document(&inner, 1).unwrap();
            inner.live.lock().raced = RACED_BEFORE_LOCKED;
            inner.live.lock().dirty_since = Some(Instant::now() - CHECKPOINT_AFTER);
            let hook_inner = inner.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            dir.test_hook(TestPoint::CheckpointFileSync, move || {
                // commits during the unlocked pass leave many files behind it
                for seq in 2..=6 {
                    publish_checkpoint_document(&hook_inner, seq).map_err(std::io::Error::other)?;
                }
                Ok(())
            });
            // armed once the unlocked pass has finished its I/O, so that only a later
            // pass of the tick can meet it
            let (hook_inner, hook_dir) = (inner.clone(), dir.clone());
            *inner.after_checkpoint_io.lock() = Some(Box::new(move || {
                let left = hook_dir.unsynced_files();
                let _ = tx.send(("left", left.is_some_and(|n| n > LOCKED_FILES)));
                hook_dir.test_hook(TestPoint::CheckpointFileSync, move || {
                    // the catch-up pass runs without live
                    let _ = tx.send(("catch-up", hook_inner.live.try_lock().is_some()));
                    Ok(())
                });
            }));
            assert!(inner.tick());
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                ("left", true)
            );
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                ("catch-up", true),
                "the catch-up pass held live"
            );
            assert!(
                !dir.is_marked(),
                "the catch-up pass did not clear the marker"
            );
            assert_eq!(dir.unsynced_files(), Some(0));
            let live = inner.live.lock();
            assert_eq!(live.raced, 0);
            assert!(live.dirty_since.is_none());
        }

        #[test]
        fn a_background_checkpoint_cannot_touch_a_replacement_index() {
            use super::super::lazydir::TestPoint;
            use std::sync::mpsc;
            for failed_io in [false, true] {
                let (root, inner, dir) = checkpoint_fixture();
                publish_checkpoint_document(&inner, 1).unwrap();
                let store = crate::store::Store::in_memory(crate::store::StoreOptions::default());
                let head = store.snapshot();
                let built = inner.build(&head).unwrap();
                inner.live.lock().dirty_since = Some(Instant::now() - CHECKPOINT_AFTER);
                let (sync_tx, sync_rx) = mpsc::channel();
                let (sync_release_tx, sync_release_rx) = mpsc::channel();
                dir.test_hook(TestPoint::CheckpointFileSync, move || {
                    let _ = sync_tx.send(());
                    sync_release_rx
                        .recv_timeout(Duration::from_secs(20))
                        .map_err(std::io::Error::other)?;
                    if failed_io {
                        Err(std::io::Error::other("old directory sync probe"))
                    } else {
                        Ok(())
                    }
                });
                let (completed, finish) = pause_checkpoint_completion(&inner);
                let tick_inner = inner.clone();
                let tick = std::thread::spawn(move || tick_inner.tick());
                let reached_sync = sync_rx.recv_timeout(Duration::from_secs(5));
                let (install_tx, install_rx) = mpsc::channel();
                *inner.before_install_checkpoint.lock() = Some(Box::new(move || {
                    let _ = install_tx.send(());
                }));
                let installer_inner = inner.clone();
                let installer =
                    std::thread::spawn(move || installer_inner.install(built, &head, &[]));
                let installing = install_rx.recv_timeout(Duration::from_secs(5));
                // The installer has reached the lease while holding live. The original
                // index cannot be renamed while its file-sync hook is still paused.
                let old_payload = std::fs::read(root.path().join("text/meta.json"));
                let _ = sync_release_tx.send(());
                let reached_completion = completed.recv_timeout(Duration::from_secs(5));
                let installed = installer.join().unwrap();
                let publication = if installed.is_ok() && reached_completion.is_ok() {
                    Some(publish_checkpoint_document(&inner, 1))
                } else {
                    None
                };
                let _ = finish.send(());
                tick.join().unwrap();
                reached_sync.unwrap();
                installing.unwrap();
                reached_completion.unwrap();
                installed.unwrap();
                assert_eq!(publication.unwrap().unwrap(), (1, 1));
                let meta: serde_json::Value =
                    serde_json::from_slice(&old_payload.unwrap()).unwrap();
                let payload: serde_json::Value =
                    serde_json::from_str(meta["payload"].as_str().unwrap()).unwrap();
                assert_eq!(
                    payload["epoch"], 0,
                    "the old path was replaced before its lease ended"
                );
                assert!(
                    inner.healthy(),
                    "an obsolete checkpoint failed its replacement"
                );
                let live = inner.live.lock();
                assert!(!live.dir.as_ref().unwrap().same_directory(&dir));
                assert_eq!(
                    live.commit_generation, 1,
                    "same generation in a new directory"
                );
                assert!(live.dirty_since.is_some());
                let current = live.dir.clone().unwrap();
                drop(live);
                assert!(current.is_marked());
                inner.close().unwrap();
                assert!(!current.is_marked());
                let (index, _, _) = open_index(root.path(), &inner.config).unwrap();
                assert_eq!(index.reader().unwrap().searcher().num_docs(), 1);
            }
        }

        #[test]
        fn close_can_finish_while_an_old_checkpoint_awaits_live() {
            use super::super::lazydir::TestPoint;
            for failed_io in [false, true] {
                let (_root, inner, dir) = checkpoint_fixture();
                publish_checkpoint_document(&inner, 1).unwrap();
                inner.live.lock().dirty_since = Some(Instant::now() - CHECKPOINT_AFTER);
                if failed_io {
                    dir.test_hook(TestPoint::CheckpointFileSync, || {
                        Err(std::io::Error::other("old sync probe"))
                    });
                }
                let (completed, release) = pause_checkpoint_completion(&inner);
                let tick_inner = inner.clone();
                let tick = std::thread::spawn(move || tick_inner.tick());
                let reached = completed.recv_timeout(Duration::from_secs(5));
                let close = reached.as_ref().ok().map(|_| inner.close());
                let _ = release.send(());
                tick.join().unwrap();
                reached.unwrap();
                close.unwrap().unwrap();
                assert!(inner.live.lock().writer.is_none());
                assert!(inner.healthy());
                assert!(!dir.is_marked());
            }
        }

        #[test]
        fn a_background_sync_error_still_marks_its_current_index_stale() {
            use super::super::lazydir::TestPoint;
            let (_root, inner, dir) = checkpoint_fixture();
            publish_checkpoint_document(&inner, 1).unwrap();
            inner.live.lock().dirty_since = Some(Instant::now() - CHECKPOINT_AFTER);
            dir.test_hook(TestPoint::CheckpointFileSync, || {
                Err(std::io::Error::other("sync probe"))
            });
            inner.tick();
            assert!(!inner.healthy());
            assert!(dir.is_marked());
        }

        #[test]
        fn a_failed_retirement_cannot_retry_against_a_reused_path() {
            use super::super::lazydir::TestPoint;
            use tantivy::directory::Directory;
            let (_root, inner, dir) = checkpoint_fixture();
            publish_checkpoint_document(&inner, 1).unwrap();
            dir.test_hook(TestPoint::CheckpointParentSync, || {
                Err(std::io::Error::other("retirement sync probe"))
            });
            let index = TextIndex {
                inner: inner.clone(),
                ticker: None,
            };
            assert!(index.retire().is_err());
            assert!(inner.live.lock().writer.is_none());
            assert!(!inner.healthy());
            dir.atomic_write(Path::new("new-owner-probe"), b"new owner content")
                .unwrap();
            assert!(index.retire().is_err());
            index.checkpoint().unwrap();
            drop(index);
            assert!(
                dir.is_marked(),
                "obsolete retirement cleared a later marker"
            );
            assert_eq!(
                dir.atomic_read(Path::new("new-owner-probe")).unwrap(),
                b"new owner content"
            );
        }

        #[test]
        fn retiring_an_already_closed_stale_writer_drains_its_checkpoint() {
            use std::sync::mpsc;
            let (_root, inner, dir) = checkpoint_fixture();
            publish_checkpoint_document(&inner, 1).unwrap();
            inner.live.lock().dirty_since = Some(Instant::now() - CHECKPOINT_AFTER);
            let (sync_tx, sync_rx) = mpsc::channel();
            let (resume_tx, resume_rx) = mpsc::channel();
            dir.before_checkpoint_file_sync(move || {
                let _ = sync_tx.send(());
                resume_rx
                    .recv_timeout(Duration::from_secs(20))
                    .expect("checkpoint file-sync latch expired");
            });
            let tick_inner = inner.clone();
            let tick = std::thread::spawn(move || tick_inner.tick());
            let reached = sync_rx.recv_timeout(Duration::from_secs(5));
            if let Err(error) = reached {
                let _ = resume_tx.send(());
                tick.join().unwrap();
                panic!("checkpoint never reached file synchronization: {error}");
            }
            inner.fail_locked(&mut inner.live.lock(), &text_err("stale writer probe"));
            inner.close().unwrap();
            assert!(inner.live.lock().writer.is_none());
            let index = TextIndex {
                inner: inner.clone(),
                ticker: None,
            };
            let (retired_tx, retired_rx) = mpsc::channel();
            let retiring = std::thread::spawn(move || {
                let result = index.retire();
                let _ = retired_tx.send(result);
            });
            let early = retired_rx.recv_timeout(Duration::from_millis(100));
            let prematurely_retired = early.is_ok();
            let _ = resume_tx.send(());
            tick.join().unwrap();
            let result = match early {
                Ok(result) => result,
                Err(_) => retired_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            };
            retiring.join().unwrap();
            result.unwrap();
            assert!(
                !prematurely_retired,
                "closed stale retirement returned while its checkpoint still held the pathname"
            );
        }

        #[test]
        fn retiring_a_stale_index_stops_its_writer_without_clearing_the_marker() {
            let (_root, inner, dir) = checkpoint_fixture();
            publish_checkpoint_document(&inner, 1).unwrap();
            inner.fail_locked(&mut inner.live.lock(), &text_err("stale index probe"));
            let index = TextIndex {
                inner: inner.clone(),
                ticker: None,
            };
            index.retire().unwrap();
            index.retire().unwrap();
            assert!(inner.live.lock().writer.is_none());
            assert!(dir.is_marked());
            drop(index);
            assert!(dir.is_marked());
        }

        #[test]
        fn rebuilding_after_failed_retirement_restores_the_store_lifecycle() {
            use super::super::lazydir::TestPoint;
            let root = tempfile::tempdir().unwrap();
            let store = crate::store::Store::open(root.path(), Default::default()).unwrap();
            store.enable_text(Default::default()).unwrap();
            crate::sparql::update::update(&store,
                r#"INSERT DATA { <urn:probe> <http://www.w3.org/2000/01/rdf-schema#label> "checkpoint repair probe" }"#,
                &Default::default()).unwrap();
            let snapshot = store.snapshot();
            let view = snapshot.text.as_ref().unwrap();
            view.resolved().unwrap();
            let inner = view.ready(view.seq).unwrap().owner.upgrade().unwrap();
            let dir = inner.live.lock().dir.clone().unwrap();
            dir.test_hook(TestPoint::CheckpointParentSync, || {
                Err(std::io::Error::other("retirement repair probe"))
            });
            assert!(
                store
                    .enable_text(TextConfig {
                        max_hits: 7,
                        ..Default::default()
                    })
                    .is_err()
            );
            assert!(inner.retirement_failed.load(Ordering::SeqCst));
            assert!(store.text_needs_direct_maintain());
            assert!(!root.path().join("text.pending.json").exists());
            let status = store.text_status().unwrap();
            assert_eq!(status.state, "stale");
            assert_eq!(status.code.as_deref(), Some("index-failed"));
            assert_eq!(
                status.message.as_deref(),
                Some(crate::store::index_health::INDEX_UPDATE_FAILED),
                "the cause is only in the log"
            );
            crate::sparql::update::update(
                &store,
                r#"INSERT DATA { <urn:after> <urn:p> "repair after retirement" }"#,
                &Default::default(),
            )
            .unwrap();
            store.rebuild_text().unwrap();
            assert!(!store.text_needs_direct_maintain());
            assert!(!inner.retirement_failed.load(Ordering::SeqCst));
            assert!(inner.ticks.load(Ordering::SeqCst));
            let query = crate::sparql::query(
                store.snapshot(),
                r#"PREFIX text:<http://jena.apache.org/text#> SELECT ?s { ?s text:query "repair" }"#,
                &Default::default(),
            )
            .unwrap();
            assert_eq!(query.len(), 2);
            store.disable_text().unwrap();
            assert!(!root.path().join("text").exists());
        }

        #[test]
        fn text_overlay_checks_cancellation_after_admitting_a_document() {
            use crate::sparql::ctx::Ctx;
            let store = crate::store::Store::in_memory(Default::default());
            store.enable_text(Default::default()).unwrap();
            let mut tx = store.write();
            let quad = oxrdf::Quad::new(
                oxrdf::NamedNode::new_unchecked("urn:overlay"),
                oxrdf::NamedNode::new_unchecked("urn:label"),
                oxrdf::Literal::from("quokka"),
                oxrdf::GraphName::DefaultGraph,
            );
            let id = tx.encode_quad(&quad, &mut Default::default()).unwrap();
            assert!(tx.insert(id).unwrap());
            let ctx = Ctx::new(Arc::new(tx.view()));
            let base = tx.base();
            let view = base.text.as_ref().unwrap();
            let shared = &view.ready(base.commit).unwrap().index;
            let committed = &view.resolved().unwrap().searcher;
            assert!(
                build_overlay(&ctx, base, shared, committed, &mut |_| Ok(()))
                    .unwrap()
                    .is_some()
            );
            let mut admitted = 0;
            let stopped = build_overlay(&ctx, base, shared, committed, &mut |bytes| {
                admitted += 1;
                assert!(bytes > 0);
                ctx.cancel.store(true, Ordering::Relaxed);
                Ok(())
            });
            assert!(matches!(stopped, Err(Error::Cancelled)));
            assert!(admitted > 0);
        }

        #[test]
        fn a_newer_text_config_is_refused() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("text.json");
            let newer = crate::formats::settings_file("text.json").unwrap().writes + 1;
            std::fs::write(&path, format!(r#"{{"format": {newer}, "maxHits": 5}}"#)).unwrap();
            assert!(matches!(
                read_config(dir.path()),
                Err(Error::Unsupported(_))
            ));
            std::fs::write(&path, r#"{"maxHits": 5}"#).unwrap();
            assert_eq!(read_config(dir.path()).unwrap().unwrap().max_hits, 5);
        }

        #[test]
        fn open_classification_is_metadata_only() {
            let mut p = Payload {
                format: FORMAT,
                seq: 10,
                epoch: 7,
                config: "matching".into(),
            };
            assert_eq!(
                classify_open(Ok(&p), "matching", 12, Some(11)),
                OpenClassification::Ready { seq: 10, epoch: 7 }
            );
            assert_eq!(
                classify_open(Ok(&p), "matching", 10, None),
                OpenClassification::Ready { seq: 10, epoch: 7 }
            );
            for reason in [
                RecoveryReason::Missing,
                RecoveryReason::Unreadable,
                RecoveryReason::Metadata,
            ] {
                assert_eq!(
                    classify_open(Err(reason), "matching", 12, Some(11)),
                    OpenClassification::NeedsRecovery(reason)
                );
            }
            for first in [None, Some(12)] {
                assert_eq!(
                    classify_open(Ok(&p), "matching", 12, first),
                    OpenClassification::NeedsRecovery(RecoveryReason::WalCoverage)
                );
            }
            assert_eq!(
                classify_open(Ok(&p), "matching", 9, None),
                OpenClassification::NeedsRecovery(RecoveryReason::Ahead)
            );
            assert_eq!(
                classify_open(Ok(&p), "different", 10, None),
                OpenClassification::NeedsRecovery(RecoveryReason::Configuration)
            );
            p.format = FORMAT + 1;
            assert_eq!(
                classify_open(Ok(&p), "matching", 10, None),
                OpenClassification::NeedsRecovery(RecoveryReason::Format)
            );
        }

        #[test]
        fn inspection_does_not_admit_a_writer_or_cleanup_staging() {
            fn files(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
                fn visit(
                    root: &Path,
                    path: &Path,
                    result: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>,
                ) {
                    for entry in std::fs::read_dir(path).unwrap() {
                        let path = entry.unwrap().path();
                        if path.is_dir() {
                            result
                                .insert(path.strip_prefix(root).unwrap().to_path_buf(), Vec::new());
                            visit(root, &path, result);
                        } else {
                            result.insert(
                                path.strip_prefix(root).unwrap().to_path_buf(),
                                std::fs::read(path).unwrap(),
                            );
                        }
                    }
                }
                let mut result = Default::default();
                visit(root, root, &mut result);
                result
            }
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("db");
            let store =
                crate::store::Store::open(&root, crate::store::StoreOptions::default()).unwrap();
            let cfg = TextConfig::default();
            store.enable_text(cfg.clone()).unwrap();
            let seq = store.snapshot().commit;
            drop(store);
            for stage in ["text.new", "text.old"] {
                std::fs::create_dir(root.join(stage)).unwrap();
                std::fs::write(root.join(stage).join("retained"), stage).unwrap();
            }
            let before = files(&root);
            let evidence = inspect_existing(Some(&root), &cfg).unwrap_or_else(|r| panic!("{r:?}"));
            assert!(matches!(
                classify_open(Ok(&evidence.payload), &config_hash(&cfg), seq, None),
                OpenClassification::Ready { .. }
            ));
            assert_eq!(files(&root), before);
            // Evidence opens only a read-only directory, leaving writer admission free.
            let writer: IndexWriter<TantivyDocument> = evidence.index.writer(32 << 20).unwrap();
            drop(writer);
            // Acquiring a writer above may create locks: take a fresh image to test the
            // next inspection rather than attribute those explicit writes to inspection.
            drop(evidence);
            let after_writer = files(&root);
            let evidence = inspect_existing(Some(&root), &cfg).unwrap_or_else(|r| panic!("{r:?}"));
            assert_eq!(files(&root), after_writer);
            assert_eq!(
                before.get(Path::new("text.new/retained")),
                files(&root).get(Path::new("text.new/retained"))
            );
            drop(evidence);
            std::fs::remove_dir_all(root.join("text")).unwrap();
            let before = files(&root);
            assert!(matches!(
                inspect_existing(Some(&root), &cfg),
                Err(RecoveryReason::Missing)
            ));
            assert_eq!(files(&root), before);
        }

        #[test]
        fn unavailable_snapshots_never_search_or_reuse_ready_results() {
            use crate::sparql::{QueryOptions, query};
            let store = crate::store::Store::in_memory(crate::store::StoreOptions {
                result_cache_bytes: 1 << 20,
                result_cache_min_ms: 0.0,
                ..Default::default()
            });
            store
                .load(&[crate::io::Source::from_bytes(
                    b"<urn:s> <urn:p> \"fox\" .".to_vec(),
                    crate::io::RdfFormat::NTriples,
                    None,
                )])
                .unwrap();
            let q = "SELECT ?s { ?s <http://jena.apache.org/text#query> \"fox\" }";
            assert!(matches!(
                query(store.snapshot(), q, &QueryOptions::default()),
                Err(Error::Invalid(_))
            ));
            store.enable_text(TextConfig::default()).unwrap();
            let ready = store.snapshot();
            for _ in 0..2 {
                assert_eq!(
                    query(ready.clone(), q, &QueryOptions::default())
                        .unwrap()
                        .len(),
                    1
                );
            }
            assert!(
                ready.results.hits() > 0,
                "fixture must have a ready cache hit"
            );
            for state in [UnavailableState::Rebuilding, UnavailableState::Failed] {
                let mut held = (*ready).clone();
                held.text = Some(Arc::new(TextView::unavailable(
                    held.commit,
                    ready.text.as_ref().unwrap().epoch,
                    state,
                )));
                let held = Arc::new(held);
                let hits = held.results.hits();
                for _ in 0..2 {
                    assert!(
                        matches!(query(held.clone(), q, &QueryOptions::default()), Err(Error::TextUnavailable(m)) if m.contains(state.name()))
                    );
                    // A newer ready publication cannot make the retained view searchable.
                    assert_eq!(
                        query(ready.clone(), q, &QueryOptions::default())
                            .unwrap()
                            .len(),
                        1
                    );
                }
                assert_eq!(
                    held.results.hits(),
                    hits + 2,
                    "only the two ready queries may hit the cache"
                );
                assert!(held.text.as_ref().unwrap().resolved().is_err());
                let plain = query(
                    held.clone(),
                    "ASK { <urn:s> <urn:p> \"fox\" }",
                    &QueryOptions::default(),
                )
                .unwrap();
                assert!(plain.boolean);
                let changed = held.text.as_ref().unwrap().with_uncommitted_changes(None);
                assert!(!changed.is_available());
                assert!(changed.uncommitted);
                let mut historical = (*held).clone();
                historical.historical = true;
                historical.text = None;
                assert!(matches!(
                    query(Arc::new(historical), q, &QueryOptions::default()),
                    Err(Error::HistoryUnsupported(_))
                ));
            }
        }

        fn tokens(a: Analyzer, text: &str) -> Vec<(usize, String)> {
            #[cfg(feature = "text-cjk-dict")]
            let mut an = if a.needs_dictionary() {
                // the installed dictionary, whichever it is
                let mut config = TextConfig::default();
                config.dictionaries.insert(
                    a.name().to_string(),
                    super::super::dict::load(a.name()).unwrap().fingerprint(),
                );
                dictionary_analyzer(a, &config, false).unwrap()
            } else {
                language_analyzer(a)
            };
            #[cfg(not(feature = "text-cjk-dict"))]
            let mut an = language_analyzer(a);
            let mut st = an.token_stream(text);
            let mut out = Vec::new();
            while let Some(t) = st.next() {
                out.push((t.position, t.text.clone()));
            }
            out
        }

        #[test]
        fn language_analyzers_stem_and_drop_stop_words() {
            let words =
                |a, t| -> Vec<String> { tokens(a, t).into_iter().map(|(_, w)| w).collect() };
            assert_eq!(
                words(Analyzer::English, "The theories of running foxes"),
                ["theori", "run", "fox"]
            );
            // stop words leave gaps in the positions, as in Lucene
            assert_eq!(
                tokens(Analyzer::English, "Ada and the fox"),
                [(0, "ada".to_string()), (3, "fox".to_string())]
            );
            assert_eq!(words(Analyzer::French, "Les chevaux"), ["cheval"]);
            // the German stemmer removes the umlaut itself
            assert_eq!(words(Analyzer::German, "die Häuser"), ["haus"]);
            // stems are not folded: Swedish keeps städer (städ) apart from stad
            assert_eq!(words(Analyzer::Swedish, "städer stad"), ["städ", "stad"]);
            assert_eq!(words(Analyzer::Spanish, "las canciones"), ["cancion"]);
            // a language without a stop word list in Tantivy still stems
            assert_eq!(words(Analyzer::Turkish, "kitaplar"), ["kitap"]);
        }

        /// One line per input line: its tokens, separated by spaces, each preceded by
        /// `+N:` when its position does not follow the last one's (the format of the
        /// Lucene side of `scripts/text-lucene-compare`).
        fn analyzed_lines(a: Analyzer, input: &str) -> String {
            let mut out = String::new();
            for line in input.lines() {
                let mut last: Option<usize> = None;
                let mut words = Vec::new();
                for (pos, w) in tokens(a, line) {
                    let inc = match last {
                        Some(l) => pos - l,
                        None => pos + 1,
                    };
                    last = Some(pos);
                    words.push(if inc == 1 { w } else { format!("+{inc}:{w}") });
                }
                out.push_str(&words.join(" "));
                out.push('\n');
            }
            out
        }

        /// The analyzers that follow Lucene's against the tokens Lucene 9.11 made of
        /// the same lines (`tests/data/lucene-analyzers/`, made by
        /// `scripts/text-lucene-compare/tokens.sh`).
        #[test]
        fn lucene_analyzers_agree_with_lucene() {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/data/lucene-analyzers");
            let mut failures = Vec::new();
            let mut checked = 0;
            for a in Analyzer::every() {
                let Ok(input) = std::fs::read_to_string(dir.join(format!("{}.in", a.name())))
                else {
                    continue;
                };
                let expected = std::fs::read_to_string(dir.join(format!("{}.out", a.name())))
                    .expect("expected tokens");
                let got = analyzed_lines(a, &input);
                for ((line, e), g) in input.lines().zip(expected.lines()).zip(got.lines()) {
                    checked += 1;
                    if e != g {
                        failures.push(format!(
                            "{}: {line:?}: lucene {e:?}, sparkles {g:?}",
                            a.name()
                        ));
                    }
                }
            }
            assert!(checked > 0, "no fixtures in {}", dir.display());
            assert!(
                failures.is_empty(),
                "{} of {checked} lines differ:\n{}",
                failures.len(),
                failures.join("\n")
            );
        }

        /// Pre-upgrade active indexes and named snapshot text pins saved the raw v1 `.sdict`
        /// SHA-256 in `TextConfig.dictionaries`. After the UTF-16 lattice revision, active
        /// `with_dictionaries()` refreshes to `Dictionary::fingerprint()` (forcing active
        /// rebuild), while immutable pre-upgrade pins open via `legacy_morph_v1` and remain
        /// searchable against their v1 postings (even with a malformed sidecar user dictionary)
        /// until explicitly rebuilt.
        #[cfg(feature = "text-cjk-dict")]
        #[test]
        fn morph_v1_upgrade_rebuilds_active_and_keeps_pins_searchable() {
            let tmp = tempfile::tempdir().unwrap();
            let dicts = tmp.path().join("dicts");
            let _restore = super::super::dict::override_dir(&dicts);

            // Compile and install an IPADIC dictionary whose `char.def` classifies `0xD840`
            // (the high surrogate of U+20000) as KANJI while low surrogates stay DEFAULT,
            // with `𠀀` at cost 1000 and `𠀀𠀀` at cost 0. Pre-upgrade v1 applies a 6,000
            // search-mode compound penalty and indexes `𠀀𠀀` as two `𠀀` tokens, whereas
            // UTF-16 v2 applies no penalty and emits one `𠀀𠀀` token.
            let src = tmp.path().join("ja");
            std::fs::create_dir(&src).unwrap();
            std::fs::write(
                src.join("char.def"),
                "DEFAULT 0 1 0\nKANJI 0 0 2\n0x4E00..0x9FFF KANJI\n0xD840 KANJI\n",
            )
            .unwrap();
            std::fs::write(src.join("matrix.def"), "2 2\n0 0 0\n0 1 0\n1 0 0\n1 1 0\n").unwrap();
            std::fs::write(
                src.join("lex.csv"),
                "東京,1,1,100,名詞,固有名詞,地域,一般,*,*,東京,トウキョウ,トーキョー\n\
                 \u{20000},1,1,1000,名詞,一般,*,*,*,*,*,*,*\n\
                 \u{20000}\u{20000},1,1,0,名詞,一般,*,*,*,*,*,*,*\n",
            )
            .unwrap();
            std::fs::write(
                src.join("unk.def"),
                "DEFAULT,1,1,9000,名詞,一般,*,*,*,*,*\n\
                 KANJI,1,1,9000,名詞,一般,*,*,*,*,*\n",
            )
            .unwrap();
            let bytes =
                super::super::dict::compile(&src, super::super::dict::Layout::Ipadic).unwrap();
            let raw_sha = super::super::dict::install("ja-dict", &bytes).unwrap();
            let loaded = super::super::dict::load("ja-dict").unwrap();
            assert_eq!(loaded.sha256, raw_sha);
            assert_ne!(loaded.fingerprint(), raw_sha);

            // Build a pre-upgrade TextConfig whose `dictionaries["ja-dict"]` holds the raw
            // v1 `.sdict` SHA-256 (what `3fa5d1103` wrote into `text.json` and pin metadata).
            let mut legacy_cfg = TextConfig {
                languages: Languages::from_args(&["ja=ja-dict"]).unwrap(),
                ..TextConfig::default()
            };
            legacy_cfg
                .dictionaries
                .insert("ja-dict".to_string(), raw_sha.clone());

            // 1. Active index refresh sees `refreshed != legacy_cfg` (triggers rebuild on open)
            //    and strict active `dictionary_analyzer(..., false)` refuses the stale raw digest.
            let refreshed = legacy_cfg.clone().with_dictionaries().unwrap();
            assert_ne!(refreshed, legacy_cfg);
            assert_eq!(
                refreshed.dictionaries.get("ja-dict").map(String::as_str),
                Some(loaded.fingerprint().as_str())
            );
            assert!(dictionary_analyzer(Analyzer::JaDict, &legacy_cfg, false).is_err());

            // 2. Build an immutable pin directory containing explicit pre-upgrade v1 postings
            //    oracles (using `PreTokenizedString` so queries are checked against the actual
            //    pre-upgrade token sequences rather than circularly against the query analyzer):
            //    - doc A: pre-upgrade v1 postings for `𠀀𠀀` => `["𠀀", "𠀀"]` at positions 0, 1
            //    - doc B: pre-upgrade v1 postings for `U+0530 + 512 * U+20001` (where `0xD840`
            //      is KANJI and `U+0530` is DEFAULT, or 512 * U+24000 whose high surrogate
            //      `0xD850` is DEFAULT) => token 0 (1023 UTF-16 units) + token 1 (`"\u{24000}"`)
            let mut boundary_prefix = String::from("\u{0530}");
            for _ in 0..511 {
                boundary_prefix.push('\u{24000}');
            }
            let boundary_full = format!("{boundary_prefix}\u{24000}");
            let boundary_oracle = tantivy::tokenizer::PreTokenizedString {
                text: boundary_full.clone(),
                tokens: vec![
                    tantivy::tokenizer::Token {
                        offset_from: 0,
                        offset_to: boundary_prefix.len(),
                        position: 0,
                        text: boundary_prefix.clone(),
                        position_length: 1,
                    },
                    tantivy::tokenizer::Token {
                        offset_from: boundary_prefix.len(),
                        offset_to: boundary_full.len(),
                        position: 1,
                        text: "\u{24000}".to_string(),
                        position_length: 1,
                    },
                ],
            };
            let compound_oracle = tantivy::tokenizer::PreTokenizedString {
                text: "\u{20000}\u{20000}".to_string(),
                tokens: vec![
                    tantivy::tokenizer::Token {
                        offset_from: 0,
                        offset_to: 4,
                        position: 0,
                        text: "\u{20000}".to_string(),
                        position_length: 1,
                    },
                    tantivy::tokenizer::Token {
                        offset_from: 4,
                        offset_to: 8,
                        position: 1,
                        text: "\u{20000}".to_string(),
                        position_length: 1,
                    },
                ],
            };
            let pin_root = tmp.path().join("pin");
            std::fs::create_dir_all(pin_root.join("text")).unwrap();
            let (schema, fields) = schema(&legacy_cfg);
            let idx = Index::create_in_dir(pin_root.join("text"), schema).unwrap();
            register_tokenizer(&idx, &legacy_cfg, true).unwrap();
            let (lang_field, _) = fields.text_for(Some("ja"));
            let mut w = idx.writer_with_num_threads(1, 15_000_000).unwrap();
            w.add_document(tantivy::doc!(lang_field => compound_oracle))
                .unwrap();
            w.add_document(tantivy::doc!(lang_field => boundary_oracle))
                .unwrap();
            let payload = serde_json::to_string(&Payload {
                format: FORMAT,
                config: config_hash(&legacy_cfg),
                seq: 7,
                epoch: 1,
            })
            .unwrap();
            let mut prep = w.prepare_commit().unwrap();
            prep.set_payload(&payload);
            prep.commit().unwrap();
            drop(w);
            drop(idx);

            let check_pin_queries = |view: &TextView| {
                let resolved = view.resolved().unwrap();
                let searcher = &resolved.searcher;
                // Compound phrase query `"\u{20000}\u{20000}"` must analyze via legacy v1
                // search-mode penalty into `["𠀀", "𠀀"]` and hit the pre-upgrade posting.
                let q_compound = super::super::lucene::parse(
                    "\"\u{20000}\u{20000}\"",
                    searcher,
                    lang_field,
                    Some(Analyzer::JaDict),
                )
                .unwrap();
                assert_eq!(
                    searcher
                        .search(&q_compound.query, &tantivy::collector::Count)
                        .unwrap(),
                    1
                );
                // Boundary query on the full 1025-unit literal must cut before the crossing
                // surrogate pair and match the pre-upgrade posting.
                let q_boundary = super::super::lucene::parse(
                    &format!("\"{boundary_full}\""),
                    searcher,
                    lang_field,
                    Some(Analyzer::JaDict),
                )
                .unwrap();
                assert_eq!(
                    searcher
                        .search(&q_boundary.query, &tantivy::collector::Count)
                        .unwrap(),
                    1
                );
            };

            // Opening the pre-upgrade pin succeeds with unchanged v1 `.sdict` bytes and
            // matches both pre-upgrade postings oracles.
            let view = TextIndex::open_pin(&pin_root, legacy_cfg.clone(), 7).unwrap();
            check_pin_queries(&view);
            drop(view);

            // 3. A malformed sidecar (`ja-dict.user.txt` with invalid UTF-8) must NOT block
            //    opening the matching pre-upgrade raw-digest pin, while active and
            //    current-fingerprint opens still fail sidecar validation.
            std::fs::write(
                sparkles_text::dict::user_dict_path_of("ja-dict"),
                [0xA4, 0xA2, 0x0A],
            )
            .unwrap();
            assert!(legacy_cfg.clone().with_dictionaries().is_err());
            assert!(dictionary_analyzer(Analyzer::JaDict, &refreshed, false).is_err());
            assert!(dictionary_analyzer(Analyzer::JaDict, &refreshed, true).is_err());
            let view_with_bad_sidecar =
                TextIndex::open_pin(&pin_root, legacy_cfg.clone(), 7).unwrap();
            check_pin_queries(&view_with_bad_sidecar);
            drop(view_with_bad_sidecar);

            // 4. Replacing `ja-dict.sdict` with a different dictionary still refuses the pin,
            //    both with the malformed sidecar present and after removing it.
            std::fs::write(
                src.join("lex.csv"),
                "東京,1,1,100,名詞,固有名詞,地域,一般,*,*,東京,トウキョウ,トーキョー\n\
                 京都,1,1,100,名詞,固有名詞,地域,一般,*,*,京都,キョウト,キョート\n",
            )
            .unwrap();
            let other_bytes =
                super::super::dict::compile(&src, super::super::dict::Layout::Ipadic).unwrap();
            super::super::dict::install("ja-dict", &other_bytes).unwrap();
            assert!(TextIndex::open_pin(&pin_root, legacy_cfg.clone(), 7).is_err());
            std::fs::remove_file(sparkles_text::dict::user_dict_path_of("ja-dict")).unwrap();
            assert!(TextIndex::open_pin(&pin_root, legacy_cfg, 7).is_err());
        }

        /// `ja-dict` and `ko-dict` against the tokens Kuromoji and Nori 9.11 made of the
        /// same lines (`tests/data/lucene-dict-analyzers/`, made by
        /// `scripts/text-lucene-compare/tokens.sh`). It needs the dictionaries that
        /// `sparkles text-dict fetch` installs, in `$SPARKLES_TEXT_DICTS`.
        #[cfg(feature = "text-cjk-dict")]
        #[test]
        #[ignore]
        fn dictionary_analyzers_agree_with_lucene() {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/data/lucene-dict-analyzers");
            let mut failures = Vec::new();
            let mut checked = 0;
            for a in [Analyzer::JaDict, Analyzer::KoDict] {
                let read =
                    |ext| std::fs::read_to_string(dir.join(format!("{}.{ext}", a.name()))).unwrap();
                let (input, expected) = (read("in"), read("out"));
                let got = analyzed_lines(a, &input);
                for ((line, e), g) in input.lines().zip(expected.lines()).zip(got.lines()) {
                    checked += 1;
                    if e != g {
                        failures.push(format!(
                            "{}: {line:?}: lucene {e:?}, sparkles {g:?}",
                            a.name()
                        ));
                    }
                }
            }
            assert!(
                failures.is_empty(),
                "{} of {checked} lines differ:\n{}",
                failures.len(),
                failures.join("\n")
            );
        }

        /// Analyzes the lines of `$SPARKLES_ANALYZE_IN` with `$SPARKLES_ANALYZER` and
        /// writes them to `$SPARKLES_ANALYZE_OUT` (for comparing analyzers by hand).
        #[test]
        #[ignore]
        fn analyze_file() {
            let a = Analyzer::named(&std::env::var("SPARKLES_ANALYZER").unwrap()).unwrap();
            let input =
                std::fs::read_to_string(std::env::var("SPARKLES_ANALYZE_IN").unwrap()).unwrap();
            std::fs::write(
                std::env::var("SPARKLES_ANALYZE_OUT").unwrap(),
                analyzed_lines(a, &input),
            )
            .unwrap();
        }

        #[test]
        fn doc_key_stack_varint_matches_vocab_write_varint() {
            fn reference_doc_key(keys: [&[u8]; 4]) -> [u8; 16] {
                let mut h = sha2::Sha256::new();
                for k in keys {
                    let mut len = Vec::new();
                    crate::vocab::write_varint(&mut len, k.len() as u64);
                    h.update(&len);
                    h.update(k);
                }
                h.finalize()[..16].try_into().unwrap()
            }
            for &sz in &[0usize, 1, 127, 128, 255, 16_383, 16_384] {
                let buf = vec![b'x'; sz];
                let keys = [buf.as_slice(), b"p", b"\"hello\"\xff", b""];
                assert_eq!(doc_key(keys), reference_doc_key(keys), "size {sz}");
            }
        }

        fn build_test_store_quads(store: &crate::store::Store, quads: Vec<oxrdf::Quad>) {
            let mut tx = store.write();
            let mut memo = Default::default();
            for q in quads {
                let id = tx.encode_quad(&q, &mut memo).unwrap();
                tx.insert(id).unwrap();
            }
            tx.commit().unwrap();
        }

        fn rich_bulk_corpus(count: usize) -> Vec<oxrdf::Quad> {
            use oxrdf::{BlankNode, GraphName, Literal, NamedNode, NamedOrBlankNode, Quad};
            let p_label = NamedNode::new_unchecked("http://example.org/label");
            let p_desc = NamedNode::new_unchecked("http://example.org/desc");
            let p_skip = NamedNode::new_unchecked("http://example.org/skip");
            let g1 = GraphName::NamedNode(NamedNode::new_unchecked("http://example.org/g1"));
            let g2 = GraphName::NamedNode(NamedNode::new_unchecked("http://example.org/g2"));
            let g_excl =
                GraphName::NamedNode(NamedNode::new_unchecked("http://example.org/excluded"));
            let mut quads = Vec::with_capacity(count);
            for i in 0..count {
                let s: NamedOrBlankNode = if i % 11 == 0 {
                    BlankNode::new_unchecked(format!("b{i}")).into()
                } else {
                    NamedNode::new_unchecked(format!("http://example.org/s/{i}")).into()
                };
                let p = match i % 5 {
                    0..=2 => p_label.clone(),
                    3 => p_desc.clone(),
                    _ => p_skip.clone(),
                };
                let g = match i % 7 {
                    0..=2 => GraphName::DefaultGraph,
                    3 | 4 => g1.clone(),
                    5 => g2.clone(),
                    _ => g_excl.clone(),
                };
                // Mix repeated objects (object locality), language tags, non-string
                // literals, IRIs, and long literals to exercise every code path.
                let o: oxrdf::Term = match i % 10 {
                    0 => Literal::from("shared alpine meadow fox").into(),
                    1 => Literal::new_language_tagged_literal_unchecked(
                        format!("running foxes in valley {}", i % 17),
                        "en-US",
                    )
                    .into(),
                    2 => Literal::new_language_tagged_literal_unchecked(
                        format!("les renards courent vite {}", i % 13),
                        "FR",
                    )
                    .into(),
                    3 => Literal::new_language_tagged_literal_unchecked(
                        format!("schneller fuchs {}", i % 19),
                        "de-DE--ltr",
                    )
                    .into(),
                    4 => Literal::from(i as i64).into(),
                    5 => NamedNode::new_unchecked(format!("http://example.org/ref/{i}")).into(),
                    6 => Literal::from(format!("{} tail_{i}", "aurora ".repeat(40))).into(),
                    _ => Literal::from(format!(
                        "river stone {} {} {}",
                        if i % 3 == 0 { "quartz" } else { "granite" },
                        if i % 4 == 0 { "quartz" } else { "slate" },
                        i % 23
                    ))
                    .into(),
                };
                quads.push(Quad::new(s, p, o, g));
            }
            quads
        }

        /// The size admitted before a document is built is the size charged for it after.
        #[test]
        fn a_document_is_charged_what_was_admitted() {
            use oxrdf::{GraphName, Literal, NamedNode, Quad};
            let store = crate::store::Store::in_memory(Default::default());
            let mut corpus = rich_bulk_corpus(64);
            corpus.push(Quad::new(
                NamedNode::new_unchecked("http://example.org/long"),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::new_language_tagged_literal_unchecked("long ".repeat(4096), "en-US"),
                GraphName::DefaultGraph,
            ));
            build_test_store_quads(&store, corpus);
            let snap = store.snapshot();
            let config = TextConfig {
                languages: Languages::from_tags(&["en"]).unwrap(),
                ..Default::default()
            };
            let (_, fields) = schema(&config);
            let mut terms = Terms::default();
            let (mut seen, mut large) = (0, 0);
            for_each_literal_quad(&snap, |q| {
                let mut admitted = 0;
                let doc = terms.document_budgeted(&snap, &fields, &config, q, |n| {
                    admitted = n;
                    true
                });
                if let Some(d) = doc {
                    assert_eq!(doc_bytes(&d), admitted);
                    seen += 1;
                    large += usize::from(admitted > 2 * MIN_DOC_ESTIMATE_BYTES);
                }
                Ok(())
            })
            .unwrap();
            assert!(seen > 32 && large == 1, "{seen} documents, {large} large");
        }

        #[test]
        fn bulk_build_small_corpus_and_single_thread_use_fast_path() {
            let store = crate::store::Store::in_memory(Default::default());
            build_test_store_quads(&store, rich_bulk_corpus(400));
            let snap = store.snapshot();
            let config = TextConfig::default();
            let (_, fields) = schema(&config);

            // Small corpus with multi-thread limits stays on the single-threaded fast path.
            let mut stats_small = BulkBuildStats::default();
            let mut docs_small = Vec::new();
            let n_small = populate_writer(
                &snap,
                &fields,
                &config,
                BulkBuildLimits::for_build(4, 256 << 20),
                &|| Ok(()),
                |d| {
                    docs_small.push(d);
                    Ok(())
                },
                Some(&mut stats_small),
            )
            .unwrap();
            assert!(!stats_small.used_parallel);
            assert_eq!(stats_small.workers_spawned, 0);
            assert_eq!(n_small as usize, docs_small.len());
            assert!(n_small > 0);

            // Larger corpus with `threads = 1` (as `build_pin` passes) also stays single-threaded.
            let large_store = crate::store::Store::in_memory(Default::default());
            build_test_store_quads(
                &large_store,
                rich_bulk_corpus(BULK_SMALL_CORPUS_QUADS + 600),
            );
            let large_snap = large_store.snapshot();
            let mut stats_single = BulkBuildStats::default();
            let mut count_single = 0u64;
            let n_single = populate_writer(
                &large_snap,
                &fields,
                &config,
                BulkBuildLimits::for_build(1, 32 << 20),
                &|| Ok(()),
                |_| {
                    count_single += 1;
                    Ok(())
                },
                Some(&mut stats_single),
            )
            .unwrap();
            assert!(!stats_single.used_parallel);
            assert_eq!(stats_single.workers_spawned, 0);
            assert_eq!(n_single, count_single);
            assert!(n_single > BULK_SMALL_CORPUS_QUADS as u64 / 2);
        }

        #[test]
        fn bulk_build_parallel_matches_sequential_documents_exactly() {
            let store = crate::store::Store::in_memory(Default::default());
            // Split across a compacted base generation and a live delta to exercise both
            // base vocabulary and delta vocabulary decoding under parallel producers.
            let all_quads = rich_bulk_corpus(3_400);
            let split = 2_600;
            build_test_store_quads(&store, all_quads[..split].to_vec());
            store.compact().unwrap();
            build_test_store_quads(&store, all_quads[split..].to_vec());
            let snap = store.snapshot();

            let configs = [
                TextConfig {
                    max_text_bytes: 96,
                    languages: Languages::from_tags(&["en", "fr"]).unwrap(),
                    graphs: GraphScope {
                        include: PredicateSet::All,
                        exclude: vec!["http://example.org/excluded".into()],
                    },
                    ..TextConfig::default()
                },
                TextConfig {
                    predicates: PredicateSet::Only(vec![
                        "http://example.org/label".into(),
                        "http://example.org/desc".into(),
                    ]),
                    max_text_bytes: 128,
                    languages: Languages::from_tags(&["en"]).unwrap(),
                    ..TextConfig::default()
                },
            ];

            for config in configs {
                let (_, fields) = schema(&config);

                let mut seq_docs = Vec::new();
                let seq_n = populate_writer(
                    &snap,
                    &fields,
                    &config,
                    BulkBuildLimits::for_build(1, 64 << 20),
                    &|| Ok(()),
                    |d| {
                        seq_docs.push(d);
                        Ok(())
                    },
                    None,
                )
                .unwrap();

                let mut par_docs = Vec::new();
                let mut stats = BulkBuildStats::default();
                let par_n = populate_writer(
                    &snap,
                    &fields,
                    &config,
                    BulkBuildLimits {
                        producer_workers: 4,
                        batch_quads: 128,
                        small_corpus_quads: 256,
                        max_inflight_batches: 8,
                        max_inflight_bytes: 2 << 20,
                        part_max_bytes: 128 << 10,
                        panic_worker_on_seq: None,
                    },
                    &|| Ok(()),
                    |d| {
                        par_docs.push(d);
                        Ok(())
                    },
                    Some(&mut stats),
                )
                .unwrap();

                assert!(stats.used_parallel);
                assert_eq!(stats.workers_spawned, 4);
                assert!(stats.batches_enqueued > 4);
                assert!(stats.peak_inflight_batches <= 8);
                assert_eq!(par_n, seq_n);
                assert_eq!(par_docs.len(), seq_docs.len());
                assert_eq!(
                    par_docs, seq_docs,
                    "parallel producer documents must match sequential scan order and bytes"
                );
            }
        }

        #[test]
        fn bulk_build_parallel_preserves_exact_search_results_bm25_ranks_and_ties() {
            use oxrdf::{GraphName, Literal, NamedNode, Quad};
            let store = crate::store::Store::in_memory(Default::default());
            let p_title = NamedNode::new_unchecked("http://example.org/title");
            let p_body = NamedNode::new_unchecked("http://example.org/body");
            let mut quads = Vec::new();
            // Include > BULK_SMALL_CORPUS_QUADS documents with deliberate score tiers,
            // exact score ties, and language-stemmed variants.
            for i in 0..2_600usize {
                let s = NamedNode::new_unchecked(format!("http://example.org/doc/{i:04}"));
                let text = match i % 20 {
                    0 => "cobalt cobalt cobalt signal".to_string(),
                    1 => "cobalt cobalt signal noise".to_string(),
                    2 => "cobalt signal alpha beta gamma".to_string(),
                    3 => "cobalt".to_string(),
                    4 => "running runners ran fast".to_string(),
                    _ => format!("background filler entry number {i}"),
                };
                let lit = if i % 20 == 4 {
                    Literal::new_language_tagged_literal_unchecked(text, "en")
                } else {
                    Literal::from(text)
                };
                let p = if i % 2 == 0 {
                    p_title.clone()
                } else {
                    p_body.clone()
                };
                quads.push(Quad::new(s, p, lit, GraphName::DefaultGraph));
            }
            build_test_store_quads(&store, quads);
            let snap = store.snapshot();

            let config = TextConfig {
                languages: Languages::from_tags(&["en"]).unwrap(),
                ..TextConfig::default()
            };

            let make_view = |built: Built| -> Arc<TextView> {
                let reader = built
                    .index
                    .reader_builder()
                    .reload_policy(ReloadPolicy::Manual)
                    .try_into()
                    .unwrap();
                Arc::new(TextView {
                    seq: snap.commit,
                    epoch: built.epoch,
                    owner: next_owner(),
                    source: ViewSource::Ready(ReadyView {
                        slot: Slot::sealed(reader.searcher(), Default::default()),
                        index: Arc::new(Shared {
                            entities: Default::default(),
                            fields: built.fields,
                            config: config.clone(),
                            ids: Default::default(),
                        }),
                        owner: std::sync::Weak::new(),
                    }),
                    uncommitted: false,
                    overlay_base: None,
                })
            };

            // 1. Compare full `build_in` with 1 thread vs 4 threads: identical doc counts,
            //    identical matching hit sets, bit-for-bit identical BM25 scores per hit.
            let built_seq = build_in(None, &config, 1, &snap, 1, 64 << 20, &|| Ok(())).unwrap();
            let built_par = build_in(None, &config, 1, &snap, 4, 256 << 20, &|| Ok(())).unwrap();
            assert_eq!(built_par.docs, built_seq.docs);
            assert_eq!(built_par.docs, 2_600);

            // The progress follows the scan, whose length is known before it starts.
            assert_eq!(candidates(&snap, &config).unwrap(), 2_600);
            for threads in [1, 4] {
                let seen = std::cell::RefCell::new(Vec::new());
                let progress = |p: f32| seen.borrow_mut().push(p);
                let check = || Ok(());
                build_in_with(
                    None,
                    &config,
                    1,
                    &snap,
                    threads,
                    256 << 20,
                    &check,
                    &progress,
                )
                .unwrap();
                let seen = seen.into_inner();
                assert!(seen.is_sorted(), "{seen:?}");
                assert_eq!(seen[0], 0.0);
                let last = *seen.last().unwrap();
                assert!(last > 0.5 && last <= SCAN_SHARE, "{seen:?}");
            }

            let run_ranked = |view: Arc<TextView>, q: &str| -> Vec<(String, u32, String)> {
                let mut s = (*snap).clone();
                s.text = Some(view);
                let table = crate::sparql::query(Arc::new(s), q, &Default::default()).unwrap();
                table
                    .rows()
                    .unwrap()
                    .iter()
                    .map(|row| {
                        let vals = row.values();
                        let subj = vals[0].as_ref().unwrap().to_string();
                        let score_f: f32 = match vals[1].as_ref().unwrap() {
                            oxrdf::Term::Literal(l) => l.value().parse().unwrap(),
                            other => panic!("unexpected score term {other}"),
                        };
                        let lit = vals[2].as_ref().unwrap().to_string();
                        (subj, score_f.to_bits(), lit)
                    })
                    .collect()
            };

            let v_seq = make_view(built_seq);
            let v_par = make_view(built_par);

            let unlimited_queries = [
                r#"PREFIX text:<http://jena.apache.org/text#>
                   SELECT ?s ?score ?lit { (?s ?score ?lit) text:query "cobalt" }"#,
                r#"PREFIX text:<http://jena.apache.org/text#>
                   SELECT ?s ?score ?lit { (?s ?score ?lit) text:query "cobalt signal" }"#,
                r#"PREFIX text:<http://jena.apache.org/text#>
                   SELECT ?s ?score ?lit { (?s ?score ?lit) text:query (<http://example.org/title> "cobalt") }"#,
                r#"PREFIX text:<http://jena.apache.org/text#>
                   SELECT ?s ?score ?lit { (?s ?score ?lit) text:query ("run" "lang:en") }"#,
            ];
            let limited_query = r#"PREFIX text:<http://jena.apache.org/text#>
                   SELECT ?s ?score ?lit { (?s ?score ?lit) text:query ("cobalt signal" 50) }"#;
            for q in unlimited_queries {
                let mut r_seq = run_ranked(v_seq.clone(), q);
                let mut r_par = run_ranked(v_par.clone(), q);
                assert_eq!(r_par.len(), r_seq.len(), "hit count mismatch for {q}");
                // Verify scores are non-increasing in both results.
                for w in r_par.windows(2) {
                    assert!(
                        f32::from_bits(w[0].1) >= f32::from_bits(w[1].1),
                        "scores not sorted descending for {q}"
                    );
                }
                // Verify exact hit multiset + bit-for-bit BM25 scores per document.
                r_seq.sort();
                r_par.sort();
                assert_eq!(r_par, r_seq, "BM25 scores or hits diverged for {q}");
            }
            // Top-k cutting across a multi-segment tie yields the exact same top-k score
            // profile when comparing 1-thread vs 4-thread Tantivy writers.
            let r_lim_seq = run_ranked(v_seq.clone(), limited_query);
            let r_lim_par = run_ranked(v_par.clone(), limited_query);
            assert_eq!(r_lim_par.len(), 50);
            assert_eq!(
                r_lim_par.iter().map(|r| r.1).collect::<Vec<_>>(),
                r_lim_seq.iter().map(|r| r.1).collect::<Vec<_>>(),
                "top-k BM25 score profile diverged"
            );

            // 2. Compare sequential vs parallel document producers feeding identical 1-thread
            //    Tantivy writers: verifies exact DocAddress and exact tie-breaking order!
            let build_with_limits = |limits: BulkBuildLimits| -> Arc<TextView> {
                let (index, fields) = new_index(None, &config).unwrap();
                let mut writer: IndexWriter<TantivyDocument> =
                    index.writer_with_num_threads(1, 64 << 20).unwrap();
                populate_writer(
                    &snap,
                    &fields,
                    &config,
                    limits,
                    &|| Ok(()),
                    |d| {
                        writer.add_document(d).map_err(text_err)?;
                        Ok(())
                    },
                    None,
                )
                .unwrap();
                let mut prepared = writer.prepare_commit().unwrap();
                prepared.set_payload(&payload(&config, snap.commit, 1));
                prepared.commit().unwrap();
                writer.wait_merging_threads().unwrap();
                make_view(Built {
                    index,
                    fields,
                    dir: None,
                    epoch: 1,
                    docs: 2_600,
                    started: Instant::now(),
                })
            };

            let v_det_seq = build_with_limits(BulkBuildLimits::for_build(1, 64 << 20));
            let v_det_par = build_with_limits(BulkBuildLimits {
                producer_workers: 4,
                batch_quads: 128,
                small_corpus_quads: 256,
                max_inflight_batches: 8,
                max_inflight_bytes: 2 << 20,
                part_max_bytes: 128 << 10,
                panic_worker_on_seq: None,
            });
            for q in unlimited_queries
                .into_iter()
                .chain(std::iter::once(limited_query))
            {
                let r_seq = run_ranked(v_det_seq.clone(), q);
                let r_par = run_ranked(v_det_par.clone(), q);
                assert_eq!(
                    r_par, r_seq,
                    "exact rank and tie-breaking order must match for {q}"
                );
            }
        }

        #[test]
        fn bulk_build_respects_bounded_inflight_batches_and_bytes_with_large_literals() {
            use oxrdf::{GraphName, Literal, NamedNode, Quad};
            let store = crate::store::Store::in_memory(Default::default());
            let pred = NamedNode::new_unchecked("http://example.org/big");
            // 512 documents of ~8 KiB each (~4 MiB total). A single batch of 64 docs is
            // ~512 KiB, which intentionally exceeds `max_inflight_bytes = 256 KiB` to prove
            // sub-batch streaming and head-of-line progress never deadlock.
            let payload_unit =
                "lorem ipsum dolor sit amet consectetur adipiscing elit ".repeat(145);
            let mut quads = Vec::with_capacity(512);
            for i in 0..512usize {
                let s = NamedNode::new_unchecked(format!("http://example.org/big/{i:04}"));
                let lit = Literal::from(format!("doc_{i:04} {payload_unit}"));
                quads.push(Quad::new(s, pred.clone(), lit, GraphName::DefaultGraph));
            }
            build_test_store_quads(&store, quads);
            let snap = store.snapshot();
            let config = TextConfig::default();
            let (_, fields) = schema(&config);

            let mut seq_docs = Vec::new();
            populate_writer(
                &snap,
                &fields,
                &config,
                BulkBuildLimits::for_build(1, 64 << 20),
                &|| Ok(()),
                |d| {
                    seq_docs.push(d);
                    Ok(())
                },
                None,
            )
            .unwrap();

            let limits = BulkBuildLimits {
                producer_workers: 4,
                batch_quads: 64,
                small_corpus_quads: 64,
                max_inflight_batches: 4,
                max_inflight_bytes: 256 << 10,
                part_max_bytes: 64 << 10,
                panic_worker_on_seq: None,
            };
            let mut par_docs = Vec::new();
            let mut stats = BulkBuildStats::default();
            let mut submitted = 0usize;
            let count = populate_writer(
                &snap,
                &fields,
                &config,
                limits,
                &|| Ok(()),
                |d| {
                    submitted += 1;
                    if submitted.is_multiple_of(16) {
                        std::thread::sleep(Duration::from_micros(200));
                    }
                    par_docs.push(d);
                    Ok(())
                },
                Some(&mut stats),
            )
            .unwrap();

            assert!(stats.used_parallel);
            assert_eq!(count, 512);
            assert_eq!(par_docs, seq_docs);
            assert!(
                stats.peak_inflight_batches <= limits.max_inflight_batches,
                "peak_inflight_batches {} exceeded cap {}",
                stats.peak_inflight_batches,
                limits.max_inflight_batches
            );
            // Total in-flight bytes stays bounded near `max_inflight_bytes` (plus at most
            // one head-of-line streaming part and single-doc overshoot), far below the
            // ~4 MiB total corpus.
            let upper_bound = limits.max_inflight_bytes + limits.part_max_bytes * 4;
            assert!(
                stats.peak_inflight_bytes <= upper_bound,
                "peak_inflight_bytes {} exceeded strict bound {upper_bound}",
                stats.peak_inflight_bytes
            );
        }

        #[test]
        fn bulk_build_pinned_rebuilds_and_snapshot_visibility() {
            use crate::history::At;
            use oxrdf::{GraphName, Literal, NamedNode, Quad};

            let dir = tempfile::tempdir().unwrap();
            let store = crate::store::Store::open(dir.path(), Default::default()).unwrap();
            let p = NamedNode::new_unchecked("http://example.org/label");

            // Commit 1: > BULK_SMALL_CORPUS_QUADS documents so `rebuild_text` runs parallel
            // producers while `rebuild_snapshot_text` (`build_pin`) stays single-threaded.
            let mut commit1 = Vec::with_capacity(2_400);
            for i in 0..2_400usize {
                let s = NamedNode::new_unchecked(format!("http://example.org/item/{i:04}"));
                let text = if i < 10 {
                    format!("ephemeral beacon tier {}", i % 3)
                } else {
                    format!("steady archive record {i}")
                };
                commit1.push(Quad::new(
                    s,
                    p.clone(),
                    Literal::from(text),
                    GraphName::DefaultGraph,
                ));
            }
            build_test_store_quads(&store, commit1);
            store.enable_text(Default::default()).unwrap();

            let (pin, created) = store
                .create_snapshot_with_text("v1", &At::Head, &Default::default())
                .unwrap();
            assert!(created);

            // Commit 2: remove the first 5 commit-1 documents and add commit-2-only documents.
            crate::sparql::update::update(
                &store,
                r#"DELETE {
                     ?s <http://example.org/label> ?o .
                   } WHERE {
                     VALUES ?s {
                       <http://example.org/item/0000>
                       <http://example.org/item/0001>
                       <http://example.org/item/0002>
                       <http://example.org/item/0003>
                       <http://example.org/item/0004>
                     }
                     ?s <http://example.org/label> ?o .
                   } ;
                   INSERT DATA {
                     <http://example.org/new/1> <http://example.org/label> "horizon beacon fresh" .
                     <http://example.org/new/2> <http://example.org/label> "horizon beacon beacon" .
                   }"#,
                &Default::default(),
            )
            .unwrap();

            // Rebuild active index (parallel) and pinned snapshot index (`build_pin`).
            store.rebuild_text().unwrap();
            let rebuilt_pin = store
                .rebuild_snapshot_text("v1", &Default::default())
                .unwrap();
            assert_eq!(rebuilt_pin.seq, pin.seq);

            let q = r#"PREFIX text:<http://jena.apache.org/text#>
                       SELECT ?s ?score { (?s ?score) text:query "beacon" }"#;

            // Live head sees the 5 surviving commit-1 beacons + 2 new commit-2 beacons = 7.
            let live_res = crate::sparql::query(store.snapshot(), q, &Default::default()).unwrap();
            assert_eq!(live_res.len(), 7);
            let live_subjects: Vec<String> = live_res
                .rows()
                .unwrap()
                .iter()
                .map(|r| r.values()[0].as_ref().unwrap().to_string())
                .collect();
            assert!(live_subjects.contains(&"<http://example.org/new/1>".to_string()));
            assert!(live_subjects.contains(&"<http://example.org/new/2>".to_string()));
            assert!(!live_subjects.contains(&"<http://example.org/item/0000>".to_string()));
            // Higher TF doc ranks first.
            assert_eq!(live_subjects[0], "<http://example.org/new/2>");

            // Pinned snapshot `v1` sees all 10 commit-1 beacons and neither commit-2 doc.
            let (pinned_snap, _) = store
                .snapshot_at(&At::Snapshot("v1".into()), &Default::default())
                .unwrap();
            let pin_res = crate::sparql::query(pinned_snap, q, &Default::default()).unwrap();
            assert_eq!(pin_res.len(), 10);
            let pin_subjects: Vec<String> = pin_res
                .rows()
                .unwrap()
                .iter()
                .map(|r| r.values()[0].as_ref().unwrap().to_string())
                .collect();
            assert!(pin_subjects.contains(&"<http://example.org/item/0000>".to_string()));
            assert!(!pin_subjects.contains(&"<http://example.org/new/1>".to_string()));
        }

        #[test]
        fn bulk_build_cancellation_and_writer_error_cleanup() {
            let store = crate::store::Store::in_memory(Default::default());
            build_test_store_quads(&store, rich_bulk_corpus(3_200));
            let snap = store.snapshot();
            let config = TextConfig::default();
            let (_, fields) = schema(&config);

            let par_limits = BulkBuildLimits {
                producer_workers: 4,
                batch_quads: 128,
                small_corpus_quads: 256,
                max_inflight_batches: 4,
                max_inflight_bytes: 512 << 10,
                part_max_bytes: 64 << 10,
                panic_worker_on_seq: None,
            };

            // (a) Early cancellation on small-corpus path spawns zero threads.
            let mut stats_early = BulkBuildStats::default();
            let res_early = populate_writer(
                &snap,
                &fields,
                &config,
                par_limits,
                &|| Err(Error::Cancelled),
                |_| Ok(()),
                Some(&mut stats_early),
            );
            assert!(matches!(res_early, Err(Error::Cancelled)));
            assert!(!stats_early.used_parallel);

            // (b) Cancellation mid-scan during parallel build exits cleanly.
            let check_calls = std::cell::Cell::new(0usize);
            let res_mid = populate_writer(
                &snap,
                &fields,
                &config,
                par_limits,
                &|| {
                    let n = check_calls.get() + 1;
                    check_calls.set(n);
                    if n >= 2 {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                },
                |_| Ok(()),
                None,
            );
            assert!(matches!(res_mid, Err(Error::Cancelled)));

            // (c) Cancellation while blocked on backpressure cancels promptly without hanging.
            let cancel_flag = Arc::new(AtomicBool::new(false));
            let cancel_flag_sub = cancel_flag.clone();
            let seen_sub = Arc::new(AtomicU64::new(0));
            let seen_sub_c = seen_sub.clone();
            let t0 = Instant::now();
            let res_bp = populate_writer(
                &snap,
                &fields,
                &config,
                par_limits,
                &|| {
                    if cancel_flag.load(Ordering::Acquire) {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                },
                move |_| {
                    let n = seen_sub_c.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 16 {
                        cancel_flag_sub.store(true, Ordering::Release);
                    }
                    // Slow submitter forces backpressure on the scanner.
                    std::thread::sleep(Duration::from_millis(2));
                    Ok(())
                },
                None,
            );
            assert!(matches!(res_bp, Err(Error::Cancelled)));
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "backpressured cancellation took too long: {:?}",
                t0.elapsed()
            );

            // (d) Cancellation during final drain (after scan finishes).
            let drain_store = crate::store::Store::in_memory(Default::default());
            build_test_store_quads(&drain_store, rich_bulk_corpus(600));
            let drain_snap = drain_store.snapshot();
            let drain_cancel = Arc::new(AtomicBool::new(false));
            let drain_cancel_sub = drain_cancel.clone();
            let drain_seen = Arc::new(AtomicU64::new(0));
            let res_drain = populate_writer(
                &drain_snap,
                &fields,
                &config,
                BulkBuildLimits {
                    producer_workers: 3,
                    batch_quads: 64,
                    small_corpus_quads: 64,
                    max_inflight_batches: 16,
                    max_inflight_bytes: 2 << 20,
                    part_max_bytes: 64 << 10,
                    panic_worker_on_seq: None,
                },
                &|| {
                    if drain_cancel.load(Ordering::Acquire) {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                },
                move |_| {
                    let n = drain_seen.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 5 {
                        drain_cancel_sub.store(true, Ordering::Release);
                    }
                    std::thread::sleep(Duration::from_millis(2));
                    Ok(())
                },
                None,
            );
            assert!(matches!(res_drain, Err(Error::Cancelled)));

            // (e) Writer (`submit`) error propagates exact error and cleans up all threads.
            let mut emitted = 0usize;
            let res_err = populate_writer(
                &snap,
                &fields,
                &config,
                par_limits,
                &|| Ok(()),
                move |_| {
                    emitted += 1;
                    if emitted == 200 {
                        return Err(text_err("injected writer failure"));
                    }
                    Ok(())
                },
                None,
            );
            match res_err {
                Err(Error::Invalid(msg)) => {
                    assert!(
                        msg.contains("injected writer failure"),
                        "unexpected error message: {msg}"
                    );
                }
                other => panic!("expected injected writer failure, got {other:?}"),
            }

            // (f) End-to-end `build_in` cancellation propagates cleanly.
            let checks = std::cell::Cell::new(0usize);
            let res_build = build_in(None, &config, 1, &snap, 4, 256 << 20, &|| {
                let n = checks.get() + 1;
                checks.set(n);
                if n >= 2 {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            });
            assert!(matches!(res_build, Err(Error::Cancelled)));
        }

        #[test]
        fn bulk_build_bounds_inflight_bytes_for_oversized_multi_mib_literals() {
            use oxrdf::{GraphName, Literal, NamedNode, Quad};

            // 1. Pure oversized workload: 12 literals of ~2 MiB each (~24 MiB total)
            //    against a 512 KiB in-flight cap with 4 workers. Non-head workers must
            //    block before materializing a multi-MiB TantivyDocument so at most one
            //    head-of-line oversized document is ever in flight at once.
            let store = crate::store::Store::in_memory(Default::default());
            let pred = NamedNode::new_unchecked("http://example.org/huge");
            let big_body = "x".repeat(2 << 20);
            let mut quads = Vec::with_capacity(12);
            for i in 0..12usize {
                let s = NamedNode::new_unchecked(format!("http://example.org/huge/{i:02}"));
                let lit = Literal::from(format!("huge_{i:02} {big_body}"));
                quads.push(Quad::new(s, pred.clone(), lit, GraphName::DefaultGraph));
            }
            build_test_store_quads(&store, quads);
            let snap = store.snapshot();
            let config = TextConfig::default();
            let (_, fields) = schema(&config);

            let mut seq_docs = Vec::new();
            let mut single_doc_bytes = 0usize;
            populate_writer(
                &snap,
                &fields,
                &config,
                BulkBuildLimits::for_build(1, 64 << 20),
                &|| Ok(()),
                |d| {
                    single_doc_bytes = single_doc_bytes.max(doc_bytes(&d));
                    seq_docs.push(d);
                    Ok(())
                },
                None,
            )
            .unwrap();
            assert!(single_doc_bytes > (2 << 20));

            let limits = BulkBuildLimits {
                producer_workers: 4,
                batch_quads: 2,
                small_corpus_quads: 2,
                max_inflight_batches: 6,
                max_inflight_bytes: 512 << 10,
                part_max_bytes: 128 << 10,
                panic_worker_on_seq: None,
            };
            let mut par_docs = Vec::new();
            let mut stats = BulkBuildStats::default();
            let count = populate_writer(
                &snap,
                &fields,
                &config,
                limits,
                &|| Ok(()),
                |d| {
                    // Slow submitter forces all 4 workers to race on oversized docs.
                    std::thread::sleep(Duration::from_millis(5));
                    par_docs.push(d);
                    Ok(())
                },
                Some(&mut stats),
            )
            .unwrap();

            assert!(stats.used_parallel);
            assert_eq!(stats.workers_spawned, 4);
            assert_eq!(count, 12);
            assert_eq!(par_docs, seq_docs);
            // Strictly at most one oversized head-of-line document in flight (plus small
            // per-doc framing margin), never 4x concurrent multi-MiB documents.
            let pure_upper = single_doc_bytes + (64 << 10);
            assert!(
                stats.peak_inflight_bytes <= pure_upper,
                "peak_inflight_bytes {} exceeded single-oversized-doc bound {pure_upper} (single_doc_bytes={single_doc_bytes})",
                stats.peak_inflight_bytes
            );

            // 2. Mixed workload: small non-head batches can fill `st.ready` up to
            //    `max_inflight_bytes` while head-of-line encounters multi-MiB literals.
            //    Must make deadlock-free progress and stay within `cap + single_doc_bytes`.
            let mixed_store = crate::store::Store::in_memory(Default::default());
            let mut mixed_quads = Vec::new();
            for i in 0..80usize {
                let s = NamedNode::new_unchecked(format!("http://example.org/mix/{i:03}"));
                let lit = if i % 20 == 1 {
                    Literal::from(format!("aaa_huge_{i:03} {big_body}"))
                } else {
                    Literal::from(format!("zzz_small_{i:03} {}", "word ".repeat(80)))
                };
                mixed_quads.push(Quad::new(s, pred.clone(), lit, GraphName::DefaultGraph));
            }
            build_test_store_quads(&mixed_store, mixed_quads);
            let mixed_snap = mixed_store.snapshot();

            let mut mixed_seq = Vec::new();
            populate_writer(
                &mixed_snap,
                &fields,
                &config,
                BulkBuildLimits::for_build(1, 64 << 20),
                &|| Ok(()),
                |d| {
                    mixed_seq.push(d);
                    Ok(())
                },
                None,
            )
            .unwrap();

            let mixed_limits = BulkBuildLimits {
                producer_workers: 4,
                batch_quads: 8,
                small_corpus_quads: 8,
                max_inflight_batches: 8,
                max_inflight_bytes: 512 << 10,
                part_max_bytes: 128 << 10,
                panic_worker_on_seq: None,
            };
            let mut mixed_par = Vec::new();
            let mut mixed_stats = BulkBuildStats::default();
            let mixed_count = populate_writer(
                &mixed_snap,
                &fields,
                &config,
                mixed_limits,
                &|| Ok(()),
                |d| {
                    std::thread::sleep(Duration::from_millis(1));
                    mixed_par.push(d);
                    Ok(())
                },
                Some(&mut mixed_stats),
            )
            .unwrap();

            assert!(mixed_stats.used_parallel);
            assert_eq!(mixed_count, 80);
            assert_eq!(mixed_par, mixed_seq);
            let mixed_upper = mixed_limits.max_inflight_bytes + single_doc_bytes + (64 << 10);
            assert!(
                mixed_stats.peak_inflight_bytes <= mixed_upper,
                "mixed peak_inflight_bytes {} exceeded bound {mixed_upper}",
                mixed_stats.peak_inflight_bytes
            );

            // 3. Verify `Terms::last_o` never caches oversized keys (> LAST_O_MAX_BYTES).
            let mut terms = Terms::default();
            for_each_candidate(&snap, &config, |q| {
                let _ = terms.document(&snap, &fields, &config, q);
                assert!(
                    terms.last_o.is_none(),
                    "oversized literal key must not be retained in Terms::last_o"
                );
                Ok(())
            })
            .unwrap();
        }

        #[test]
        fn bulk_build_child_panics_return_error_cleanly() {
            let store = crate::store::Store::in_memory(Default::default());
            build_test_store_quads(&store, rich_bulk_corpus(1_200));
            let snap = store.snapshot();
            let config = TextConfig::default();
            let (_, fields) = schema(&config);

            // (a) Submitter panic is caught and returned as Err without escaping thread::scope.
            let mut seen = 0usize;
            let res_sub = populate_writer(
                &snap,
                &fields,
                &config,
                BulkBuildLimits {
                    producer_workers: 4,
                    batch_quads: 64,
                    small_corpus_quads: 128,
                    max_inflight_batches: 8,
                    max_inflight_bytes: 1 << 20,
                    part_max_bytes: 64 << 10,
                    panic_worker_on_seq: None,
                },
                &|| Ok(()),
                move |_| {
                    seen += 1;
                    if seen == 100 {
                        panic!("injected submitter panic");
                    }
                    Ok(())
                },
                None,
            );
            match res_sub {
                Err(Error::Invalid(msg)) => {
                    assert!(
                        msg.contains("document submitter panicked")
                            && msg.contains("injected submitter panic"),
                        "unexpected submitter panic error: {msg}"
                    );
                }
                other => panic!("expected submitter panic error, got {other:?}"),
            }

            // (b) Producer worker panic is caught and returned as Err without escaping thread::scope.
            let res_prod = populate_writer(
                &snap,
                &fields,
                &config,
                BulkBuildLimits {
                    producer_workers: 4,
                    batch_quads: 64,
                    small_corpus_quads: 128,
                    max_inflight_batches: 8,
                    max_inflight_bytes: 1 << 20,
                    part_max_bytes: 64 << 10,
                    panic_worker_on_seq: Some(2),
                },
                &|| Ok(()),
                |_| Ok(()),
                None,
            );
            match res_prod {
                Err(Error::Invalid(msg)) => {
                    assert!(
                        msg.contains("document producer panicked")
                            && msg.contains("injected producer panic on seq 2"),
                        "unexpected producer panic error: {msg}"
                    );
                }
                other => panic!("expected producer panic error, got {other:?}"),
            }

            // (c) Custom panic payload whose Drop itself panics still aborts cleanly and
            //     never escapes `thread::scope`.
            struct PanickingDropPayload;
            impl Drop for PanickingDropPayload {
                fn drop(&mut self) {
                    panic!("panic inside payload drop");
                }
            }
            let mut seen_drop = 0usize;
            let res_drop = populate_writer(
                &snap,
                &fields,
                &config,
                BulkBuildLimits {
                    producer_workers: 4,
                    batch_quads: 64,
                    small_corpus_quads: 128,
                    max_inflight_batches: 8,
                    max_inflight_bytes: 1 << 20,
                    part_max_bytes: 64 << 10,
                    panic_worker_on_seq: None,
                },
                &|| Ok(()),
                move |_| {
                    seen_drop += 1;
                    if seen_drop == 50 {
                        std::panic::panic_any(PanickingDropPayload);
                    }
                    Ok(())
                },
                None,
            );
            match res_drop {
                Err(Error::Invalid(msg)) => {
                    assert!(
                        msg.contains("document submitter panicked: unknown panic"),
                        "unexpected panicking-drop error: {msg}"
                    );
                }
                other => panic!("expected panicking-drop error, got {other:?}"),
            }
        }
    }
}

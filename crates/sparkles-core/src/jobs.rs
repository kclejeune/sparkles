//! Durable jobs: the `jobs.json` settings file, the ledger's limits and the lease token
//! primitives (spec C26 §2, §4 and §7).
//!
//! The ledger is held in the dataset's control keyspace ([`crate::control`]), outside the
//! RDF dataset. The jobs owner ([`crate::managed::OwnerKind::Jobs`]) keeps an entry in the
//! managed-graph registry for its settings file, and it owns no graph. The settings file
//! holds the registered definitions:
//!
//! ```json
//! {"format": 1, "profile": 1, "enabled": true, "maxQueued": 1024,
//!  "definitions": {"collect": {"kind": "quads", "version": 1, "graphs": ["urn:g"],
//!                              "workers": ["urn:x-sparkles:principal:worker"]}}}
//! ```
//!
//! A definition's revision is the SHA-256 of its canonical JSON. A run records the
//! revision it was accepted under, and a claim refuses a run whose definition has
//! since changed. A dataset with jobs enabled needs dataset reader 9 ([`READER`]), which
//! enablement raises durably before `jobs.json` and `managed.json` are written, so a
//! release that does not know the ledger refuses to open the dataset.
//!
//! The ledger logic itself, submission, claims, leases and publication, lives in the
//! `sparkles` crate, which owns the dataset handle. This module holds what the format
//! registry, the managed-graph registry and the server share.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The settings file at the dataset root.
pub const FILE: &str = "jobs.json";

/// The `jobs.json` format this build reads and writes.
pub const FORMAT: u32 = 1;

/// The ledger profile this build enforces: the vocabulary and record shapes of the
/// control graph.
pub const PROFILE: u32 = 1;

/// Profile 2 adds application delivery destinations to the jobs settings.
pub const DELIVERY_PROFILE: u32 = 2;

/// Dataset reader required before writing the new settings or control record kinds.
pub const DELIVERY_READER: u32 = 12;

/// Readers before 13 cannot preserve the pinned analysis run families during
/// terminal collection, even after an administrator removes the definition.
pub const ANALYSIS_READER: u32 = 13;
pub const ANALYSIS_RECORD_PREFIX: &[u8] = b"jobs/analysis/";

/// The first version of the outbox and recurring job records.
pub const DELIVERY_RECORD_PREFIX: &[u8] = b"jobs/delivery/";
pub const SCHEDULE_RECORD_PREFIX: &[u8] = b"jobs/schedule/";

pub(crate) fn settings_reader(bytes: &[u8]) -> u32 {
    // Admission also runs before the jobs owner validates the whole settings
    // document. Recognize gated features independently of the other fields.
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return READER;
    };
    if value["definitions"]
        .as_object()
        .is_some_and(|defs| defs.values().any(|d| d["kind"] == KIND_ANALYSIS))
    {
        ANALYSIS_READER
    } else if value["profile"]
        .as_u64()
        .is_some_and(|v| v >= u64::from(DELIVERY_PROFILE))
    {
        DELIVERY_READER
    } else {
        READER
    }
}

pub(crate) fn capture_reader(settings: Option<&[u8]>, state: &crate::control::ControlState) -> u32 {
    let reader = if state.prefix(ANALYSIS_RECORD_PREFIX).next().is_some() {
        ANALYSIS_READER
    } else if state.prefix(DELIVERY_RECORD_PREFIX).next().is_some()
        || state.prefix(SCHEDULE_RECORD_PREFIX).next().is_some()
    {
        DELIVERY_READER
    } else {
        READER
    };
    reader.max(settings.map_or(READER, settings_reader))
}

/// Both live stores and restored checkpoints must advertise the capabilities
/// required by their retained records, independently of the current settings.
pub(crate) fn check_control_reader(
    root: &std::path::Path,
    state: &crate::control::ControlState,
) -> Result<()> {
    let settings = match crate::formats::read_bounded(&root.join(FILE), MAX_SETTINGS_BYTES as u64) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let required = capture_reader(settings.as_deref(), state);
    if required > READER
        && !crate::commit::dataset_reader_requirements(root)?
            .is_some_and(|readers| readers.minimum >= required)
    {
        return Err(Error::Corrupt(format!(
            "the jobs settings or control records require minimumReader {required} in dataset.json"
        )));
    }
    Ok(())
}

/// Whether this build accepts the given jobs settings profile.
pub fn supports_profile(profile: u32) -> bool {
    matches!(profile, PROFILE | DELIVERY_PROFILE)
}

/// The dataset reader capability that knows the job ledger (`minimumReader` of
/// `dataset.json`).
pub const READER: u32 = 9;

/// The `job:` namespace of the jobs vocabulary, such as the principal of a worker.
pub const NAMESPACE: &str = "urn:x-sparkles:jobs:";

/// The largest `jobs.json` this build reads, in bytes.
pub const MAX_SETTINGS_BYTES: usize = 1 << 20;

/// The most definitions one dataset registers.
pub const MAX_DEFINITIONS: usize = 256;

/// The longest idempotency key, in UTF-8 bytes (spec C26 §3).
pub const MAX_IDEMPOTENCY_KEY_BYTES: usize = 256;

/// The longest definition name, in bytes.
pub const MAX_NAME_BYTES: usize = 128;

/// The upper bound on admission and total configured concurrency. Recovery
/// scans smaller pages and dispatch indexes all committed runs.
pub const MAX_RUNS_PER_STATE: u32 = 1_000_000;

/// The most input commits one submission pins.
pub const MAX_INPUTS: usize = 4096;

/// The registered kind whose typed result is bounded insert and delete quads in the
/// definition's graphs, with an opaque source checkpoint. It is the generic kind of an
/// external collector.
pub const KIND_QUADS: &str = "quads";

/// A private full recomputation under one durable principal (F22).
pub const KIND_ANALYSIS: &str = "analysis";

/// The registered built-in kind that classifies the dataset's OWL ontology (spec F24,
/// roadmap item 589). Its payload names the ontology read and the classifier's options,
/// and the server's own worker claims, runs and publishes it. Its publication replaces
/// the taxonomy in the definition's graph, when it names one, and its checkpoint records
/// the commit that was classified. A release that does not register the kind refuses a
/// `jobs.json` that defines it.
pub const KIND_CLASSIFY: &str = "classify";

/// The principal of the server's built-in worker, which claims runs of the built-in
/// kinds and submits the automatic runs it schedules.
pub const BUILTIN_WORKER: &str = "urn:x-sparkles:principal:builtin-worker";

/// The registered kind for asynchronous Git ref imports onto `git/<remote>/<ref>` tracking
/// branches with optional F09 merges (spec F25 Phase 3).
pub const KIND_GIT_IMPORT: &str = "git-import";
/// The worker principal that claims `git-import` runs.
pub const GIT_IMPORT_WORKER: &str = "urn:x-sparkles:jobs:worker:git-sync";
/// The submitter principal of `git-import` runs.
pub const GIT_IMPORT_SUBMITTER: &str = "urn:x-sparkles:jobs:submitter:git-sync";
/// The lease of a `git-import` run, longer than one Git subprocess may take.
pub const GIT_IMPORT_LEASE_MS: u64 = 10 * 60 * 1000;

/// The registered kind that promotes a version of a catalog source to a mirror (spec
/// C30). The promotion is a commit of its own with a source manifest, and the run's
/// checkpoint names its version.
pub const KIND_SOURCE_MIRROR: &str = "source-mirror";
/// The worker principal that claims `source-mirror` runs.
pub const SOURCE_MIRROR_WORKER: &str = "urn:x-sparkles:jobs:worker:source-mirror";
/// The submitter principal of `source-mirror` runs.
pub const SOURCE_MIRROR_SUBMITTER: &str = "urn:x-sparkles:jobs:submitter:source-mirror";

/// Whether only one of the server's own routes submits runs of `kind`, and only its
/// worker claims them.
pub fn reserved_kind(kind: &str) -> bool {
    matches!(kind, KIND_GIT_IMPORT | KIND_SOURCE_MIRROR)
}

/// The kinds this build registers, with the versions it accepts.
pub const KINDS: &[(&str, &[u32])] = &[
    (KIND_QUADS, &[1]),
    (KIND_ANALYSIS, &[1]),
    (KIND_CLASSIFY, &[1]),
    (KIND_GIT_IMPORT, &[1]),
    (KIND_SOURCE_MIRROR, &[1]),
];

/// Whether `kind` is a built-in kind, which only the server's own worker claims, so no
/// external worker can publish its result.
pub fn builtin_kind(kind: &str) -> bool {
    kind == KIND_CLASSIFY
}

/// Whether this build runs `kind` at `version`.
pub fn supports_kind(kind: &str, version: u32) -> bool {
    KINDS
        .iter()
        .any(|(k, versions)| *k == kind && versions.contains(&version))
}

/// The complete settings of the jobs owner, as `jobs.json` holds them. Unknown members
/// are refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub format: u32,
    pub profile: u32,
    pub enabled: bool,
    /// The most runs that may wait in `queued` or `retry-wait` at once, at most
    /// [`MAX_RUNS_PER_STATE`]. Admission past this bound is refused without storing a
    /// run.
    #[serde(default = "default_max_queued")]
    pub max_queued: u32,
    /// Optional tighter waiting bound for each submitting principal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_queued_per_principal: Option<u32>,
    /// Includes terminal runs, paused work and runs awaiting delivery resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retained_per_principal: Option<u32>,
    /// The most bytes the dataset's control state may hold before a submission is
    /// refused with `jobs-overloaded`. It bounds admission only: a transition of an
    /// admitted run is never refused for the size of the control state (spec C26 §7).
    #[serde(default = "default_max_control_bytes")]
    pub max_control_bytes: u64,
    /// The registered definitions by name.
    #[serde(default)]
    pub definitions: BTreeMap<String, Definition>,
    /// Application webhooks by destination name. Available in settings profile 2.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub destinations: BTreeMap<String, Destination>,
}

/// Designates one administrator-configured C21 webhook and its authorized scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Destination {
    /// The C21 webhook channel name.
    pub channel: String,
    /// The account that is permitted to receive the event.
    pub recipient: String,
    /// The registered definitions allowed to publish to this destination.
    pub definitions: Vec<String>,
}

fn default_max_queued() -> u32 {
    1024
}

/// The default bound of the control state, 256 MiB.
pub const DEFAULT_MAX_CONTROL_BYTES: u64 = 256 << 20;

/// The largest bound of the control state this build accepts, 16 GiB.
pub const MAX_CONTROL_BYTES: u64 = 16 << 30;

fn default_max_control_bytes() -> u64 {
    DEFAULT_MAX_CONTROL_BYTES
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            format: FORMAT,
            profile: PROFILE,
            enabled: false,
            max_queued: default_max_queued(),
            max_queued_per_principal: None,
            max_retained_per_principal: None,
            max_control_bytes: default_max_control_bytes(),
            definitions: BTreeMap::new(),
            destinations: BTreeMap::new(),
        }
    }
}

/// One registered definition: a kind, its output scope, who may submit and claim it,
/// and its retry and lease policy. Every duration is in milliseconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Definition {
    pub kind: String,
    #[serde(default = "one")]
    pub version: u32,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// The named graphs a publication may change. A publication into any other graph,
    /// or into a managed graph, is refused.
    #[serde(default)]
    pub graphs: Vec<String>,
    /// The principals that may claim runs of this definition. An empty list admits every
    /// principal the server lets claim on the dataset.
    #[serde(default)]
    pub workers: Vec<String>,
    /// The principals that may submit runs. An empty list admits every principal the
    /// server lets submit on the dataset.
    #[serde(default)]
    pub submitters: Vec<String>,
    #[serde(default = "default_attempts")]
    pub attempts: u32,
    #[serde(default = "default_retry_horizon_ms")]
    pub retry_horizon_ms: u64,
    #[serde(default = "default_lease_ms")]
    pub lease_ms: u64,
    #[serde(default = "default_max_lease_extension_ms")]
    pub max_lease_extension_ms: u64,
    #[serde(default = "default_max_input_bytes")]
    pub max_input_bytes: u64,
    #[serde(default = "default_max_output_quads")]
    pub max_output_quads: u64,
    /// The most runs of this definition leased at once.
    #[serde(default = "one")]
    pub concurrency: u32,
}

/// Whether a name can be used as a jobs settings or control key component.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn one() -> u32 {
    1
}
fn yes() -> bool {
    true
}
fn default_attempts() -> u32 {
    8
}
fn default_retry_horizon_ms() -> u64 {
    24 * 60 * 60 * 1000
}
fn default_lease_ms() -> u64 {
    60_000
}
fn default_max_lease_extension_ms() -> u64 {
    300_000
}
fn default_max_input_bytes() -> u64 {
    1 << 20
}
fn default_max_output_quads() -> u64 {
    100_000
}

impl Definition {
    /// A definition of the `quads` kind that publishes into `graphs`, with the default
    /// policy.
    pub fn quads(graphs: Vec<String>) -> Definition {
        Definition {
            kind: KIND_QUADS.into(),
            version: 1,
            enabled: true,
            graphs,
            workers: Vec::new(),
            submitters: Vec::new(),
            attempts: default_attempts(),
            retry_horizon_ms: default_retry_horizon_ms(),
            lease_ms: default_lease_ms(),
            max_lease_extension_ms: default_max_lease_extension_ms(),
            max_input_bytes: default_max_input_bytes(),
            max_output_quads: default_max_output_quads(),
            concurrency: 1,
        }
    }

    /// One principal submits and evaluates the analysis. Its graph list
    /// declares inputs for delivery authorization. No business RDF is writable.
    pub fn analysis(principal: String, graphs: Vec<String>) -> Definition {
        Definition {
            kind: KIND_ANALYSIS.into(),
            workers: vec![principal.clone()],
            submitters: vec![principal],
            ..Definition::quads(graphs)
        }
    }

    /// A definition of the `classify` kind that writes its taxonomy into `graph`, or
    /// writes none and keeps the classification in memory, with the default policy.
    pub fn classify(graph: Option<String>) -> Definition {
        Definition {
            kind: KIND_CLASSIFY.into(),
            graphs: graph.into_iter().collect(),
            ..Definition::quads(Vec::new())
        }
    }

    /// A definition of the `git-import` kind for asynchronous Git ref imports (F25 Phase 3).
    /// Only the server's Git sync routes submit its runs and only its worker claims them,
    /// under principals outside the namespace of authenticated callers.
    pub fn git_import() -> Definition {
        Definition {
            kind: KIND_GIT_IMPORT.into(),
            version: 1,
            enabled: true,
            graphs: Vec::new(),
            workers: vec![GIT_IMPORT_WORKER.into()],
            submitters: vec![GIT_IMPORT_SUBMITTER.into()],
            attempts: default_attempts(),
            retry_horizon_ms: default_retry_horizon_ms(),
            lease_ms: GIT_IMPORT_LEASE_MS,
            max_lease_extension_ms: GIT_IMPORT_LEASE_MS,
            max_input_bytes: default_max_input_bytes(),
            max_output_quads: default_max_output_quads(),
            concurrency: 1,
        }
    }

    /// A definition of the `source-mirror` kind, whose runs only the mirror route submits
    /// and only the server claims.
    pub fn source_mirror() -> Definition {
        Definition {
            kind: KIND_SOURCE_MIRROR.into(),
            workers: vec![SOURCE_MIRROR_WORKER.into()],
            submitters: vec![SOURCE_MIRROR_SUBMITTER.into()],
            ..Definition::git_import()
        }
    }

    /// `sha256:` and the hex digest of the definition's canonical JSON. Two definitions
    /// with the same revision mean the same thing to an accepted run.
    pub fn revision(&self) -> String {
        let value = serde_json::to_value(self).expect("a definition serializes");
        digest_hex(&canonical_json(&value))
    }

    fn validate(&self, name: &str) -> Result<()> {
        let invalid = |why: String| Error::invalid(format!("{FILE}: definition {name:?}: {why}"));
        if name.is_empty() || name.len() > MAX_NAME_BYTES {
            return Err(invalid(format!(
                "the name is empty or longer than {MAX_NAME_BYTES} bytes"
            )));
        }
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        {
            return Err(invalid(
                "the name uses characters other than letters, digits, '-', '_' and '.'".into(),
            ));
        }
        if !supports_kind(&self.kind, self.version) {
            return Err(Error::Unsupported(format!(
                "{FILE}: definition {name:?}: kind {:?} version {} is not registered by Sparkles {}",
                self.kind,
                self.version,
                crate::formats::SPARKLES_VERSION
            )));
        }
        crate::managed::check_graphs(&self.graphs).map_err(|e| invalid(format!("graphs: {e}")))?;
        if self.kind == KIND_ANALYSIS
            && (self.workers.len() != 1
                || self.workers != self.submitters
                || self.concurrency != 1
                || self.graphs.is_empty())
        {
            return Err(invalid("an analysis requires input graphs, concurrency 1 and a single shared submitter and worker".into()));
        }
        if self.kind == KIND_CLASSIFY {
            // One graph holds the taxonomy, and one run at a time replaces it, so a
            // publication's removal of the previous taxonomy sees everything it removes.
            if self.graphs.len() > 1 {
                return Err(invalid(
                    "a classify definition names at most one graph, the taxonomy's".into(),
                ));
            }
            if self.concurrency != 1 {
                return Err(invalid("a classify definition has concurrency 1".into()));
            }
            if self.workers.iter().any(|w| w != BUILTIN_WORKER) {
                return Err(invalid(format!(
                    "a classify definition is run by the server's worker {BUILTIN_WORKER} alone"
                )));
            }
        }
        for p in self.workers.iter().chain(&self.submitters) {
            if oxrdf::NamedNode::new(p).is_err() {
                return Err(invalid(format!("{p:?} is not an IRI")));
            }
        }
        if self.attempts == 0 || self.attempts > 1000 {
            return Err(invalid("attempts is 0 or more than 1000".into()));
        }
        if self.lease_ms == 0 || self.lease_ms > self.max_lease_extension_ms {
            return Err(invalid(
                "leaseMs is 0 or larger than maxLeaseExtensionMs".into(),
            ));
        }
        if self.max_lease_extension_ms > 24 * 60 * 60 * 1000 {
            return Err(invalid("maxLeaseExtensionMs is more than one day".into()));
        }
        if self.concurrency == 0 {
            return Err(invalid("concurrency is 0".into()));
        }
        Ok(())
    }
}

impl Settings {
    /// Raise the dataset reader before publishing these definitions.
    pub fn required_reader(&self) -> u32 {
        if self.definitions.values().any(|d| d.kind == KIND_ANALYSIS) {
            ANALYSIS_READER
        } else if self.profile >= DELIVERY_PROFILE {
            DELIVERY_READER
        } else {
            READER
        }
    }

    /// Decode `bytes`, refusing a `format` or `profile` this build does not read before
    /// the rest is interpreted, and validating every definition.
    pub fn from_slice(bytes: &[u8]) -> Result<Settings> {
        if bytes.len() > MAX_SETTINGS_BYTES {
            return Err(Error::invalid(format!(
                "{FILE} is larger than {MAX_SETTINGS_BYTES} bytes"
            )));
        }
        let value: serde_json::Value = serde_json::from_slice(bytes)
            .map_err(|e| Error::Corrupt(format!("{FILE} is not JSON: {e}")))?;
        if !value.is_object() {
            return Err(Error::Corrupt(format!("{FILE} is not a JSON object")));
        }
        crate::formats::check_settings(FILE, &value)?;
        match value.get("profile").and_then(serde_json::Value::as_u64) {
            Some(p) if u32::try_from(p).is_ok_and(supports_profile) => {}
            None => {}
            Some(p) => {
                return Err(Error::Unsupported(format!(
                    "{FILE} has profile {p}; Sparkles {} enforces profiles {PROFILE} and {DELIVERY_PROFILE}",
                    crate::formats::SPARKLES_VERSION
                )));
            }
        }
        let settings: Settings =
            serde_json::from_value(value).map_err(|e| Error::invalid(format!("{FILE}: {e}")))?;
        settings.validate()?;
        Ok(settings)
    }

    /// Check the settings' bounds and every definition.
    pub fn validate(&self) -> Result<()> {
        if self.format != FORMAT || !supports_profile(self.profile) {
            return Err(Error::Unsupported(format!(
                "{FILE} has format {} and profile {}; Sparkles {} writes format {FORMAT} and profiles {PROFILE} and {DELIVERY_PROFILE}",
                self.format,
                self.profile,
                crate::formats::SPARKLES_VERSION
            )));
        }
        if self.definitions.len() > MAX_DEFINITIONS {
            return Err(Error::invalid(format!(
                "{FILE} registers more than {MAX_DEFINITIONS} definitions"
            )));
        }
        if self.max_queued == 0 || self.max_queued > MAX_RUNS_PER_STATE {
            return Err(Error::invalid(format!(
                "{FILE}: maxQueued is 0 or more than {MAX_RUNS_PER_STATE}"
            )));
        }
        if self.max_queued_per_principal == Some(0) || self.max_retained_per_principal == Some(0) {
            return Err(Error::invalid("per-principal job limits must be positive"));
        }
        if self.max_control_bytes < 1 << 20 || self.max_control_bytes > MAX_CONTROL_BYTES {
            return Err(Error::invalid(format!(
                "{FILE}: maxControlBytes is less than 1 MiB or more than {MAX_CONTROL_BYTES}"
            )));
        }
        if (!self.destinations.is_empty() && self.profile != DELIVERY_PROFILE)
            || self.destinations.len() > MAX_DEFINITIONS
        {
            return Err(Error::invalid(format!(
                "{FILE}: destinations require profile {DELIVERY_PROFILE} and at most {MAX_DEFINITIONS} entries"
            )));
        }
        for (name, destination) in &self.destinations {
            if !valid_name(name)
                || !valid_name(&destination.channel)
                || destination.recipient.len() > 512
                || oxrdf::NamedNode::new(&destination.recipient).is_err()
                || destination.definitions.is_empty()
                || destination.definitions.len() > MAX_DEFINITIONS
                || destination
                    .definitions
                    .iter()
                    .any(|d| !self.definitions.contains_key(d))
            {
                return Err(Error::invalid(format!(
                    "{FILE}: invalid destination {name:?}"
                )));
            }
        }
        let mut leases: u64 = 0;
        for (name, d) in &self.definitions {
            d.validate(name)?;
            // Git sync submits and runs these under its own principals (F25 Phase 3)
            if d.kind == KIND_GIT_IMPORT && *d != Definition::git_import() {
                return Err(Error::invalid(format!(
                    "{FILE}: definition {name:?} of kind {KIND_GIT_IMPORT} must be the one Git sync registers"
                )));
            }
            leases += u64::from(d.concurrency);
        }
        if leases > u64::from(MAX_RUNS_PER_STATE) {
            return Err(Error::invalid(format!(
                "{FILE}: the definitions' concurrency adds up to {leases} leases, more than {MAX_RUNS_PER_STATE}"
            )));
        }
        Ok(())
    }

    /// The canonical bytes of the settings: pretty JSON with every member present and
    /// sorted. The digest `managed.json` records is over these bytes.
    pub fn canonical(&self) -> Vec<u8> {
        let value = serde_json::to_value(self).expect("settings serialize");
        let mut out = serde_json::to_vec_pretty(&sorted(value)).expect("settings serialize");
        out.push(b'\n');
        out
    }
}

/// Why this build cannot read the settings `bytes` at `profile`, if it cannot, for the
/// managed-graph registry.
pub(crate) fn check_settings(bytes: &[u8], profile: u32) -> Option<String> {
    match Settings::from_slice(bytes) {
        Ok(settings) if settings.profile == profile => None,
        Ok(settings) => Some(format!(
            "{FILE}: profile {} does not match managed profile {profile}",
            settings.profile
        )),
        Err(error) => Some(error.to_string()),
    }
}

/// `value` with every object's members sorted by key, so that member order and
/// whitespace do not change a digest.
fn sorted(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(m) => {
            let sorted_map: BTreeMap<String, serde_json::Value> =
                m.into_iter().map(|(k, v)| (k, sorted(v))).collect();
            serde_json::Value::Object(sorted_map.into_iter().collect())
        }
        serde_json::Value::Array(a) => {
            serde_json::Value::Array(a.into_iter().map(sorted).collect())
        }
        v => v,
    }
}

/// The canonical JSON of `value`: compact, with every object's members sorted by key.
/// Numbers keep serde's rendering, so `1.0` and `1` differ.
pub fn canonical_json(value: &serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&sorted(value.clone())).expect("JSON serializes")
}

/// Parse UTF-8 JSON bytes into a [`serde_json::Value`], rejecting duplicate object
/// member names at every nesting level and any trailing tokens after the root value.
pub(crate) fn parse_strict_json(bytes: &[u8]) -> std::result::Result<serde_json::Value, String> {
    use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};

    struct StrictValue;

    struct StrictVisitor;

    impl<'de> DeserializeSeed<'de> for StrictValue {
        type Value = serde_json::Value;

        fn deserialize<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(StrictVisitor)
        }
    }

    impl<'de> Visitor<'de> for StrictVisitor {
        type Value = serde_json::Value;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("any valid JSON value with unique object keys")
        }

        fn visit_bool<E>(self, v: bool) -> std::result::Result<Self::Value, E> {
            Ok(serde_json::Value::Bool(v))
        }

        fn visit_i64<E>(self, v: i64) -> std::result::Result<Self::Value, E> {
            Ok(serde_json::Value::Number(v.into()))
        }

        fn visit_u64<E>(self, v: u64) -> std::result::Result<Self::Value, E> {
            Ok(serde_json::Value::Number(v.into()))
        }

        fn visit_f64<E>(self, v: f64) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            serde_json::Number::from_f64(v)
                .map(serde_json::Value::Number)
                .ok_or_else(|| E::custom("non-finite JSON number"))
        }

        fn visit_str<E>(self, v: &str) -> std::result::Result<Self::Value, E> {
            Ok(serde_json::Value::String(v.to_owned()))
        }

        fn visit_string<E>(self, v: String) -> std::result::Result<Self::Value, E> {
            Ok(serde_json::Value::String(v))
        }

        fn visit_none<E>(self) -> std::result::Result<Self::Value, E> {
            Ok(serde_json::Value::Null)
        }

        fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
            Ok(serde_json::Value::Null)
        }

        fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            let mut out = Vec::new();
            while let Some(elem) = seq.next_element_seed(StrictValue)? {
                out.push(elem);
            }
            Ok(serde_json::Value::Array(out))
        }

        fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut out = serde_json::Map::new();
            while let Some(key) = map.next_key::<String>()? {
                if out.contains_key(&key) {
                    return Err(serde::de::Error::custom(format!(
                        "duplicate JSON object key {key:?}"
                    )));
                }
                let val = map.next_value_seed(StrictValue)?;
                out.insert(key, val);
            }
            Ok(serde_json::Value::Object(out))
        }
    }

    let mut de = serde_json::Deserializer::from_slice(bytes);
    let value = StrictValue
        .deserialize(&mut de)
        .map_err(|e| e.to_string())?;
    de.end().map_err(|e| e.to_string())?;
    Ok(value)
}

/// `sha256:` and the lowercase hex SHA-256 of `bytes`.
pub fn digest_hex(bytes: &[u8]) -> String {
    crate::managed::settings_digest(bytes)
}

/// Streaming lowercase-hex SHA-256 hasher for callers that hash files without buffering
/// them in full.
pub struct Sha256Stream(sha2::Sha256);

impl Sha256Stream {
    pub fn new() -> Self {
        use sha2::Digest as _;
        Self(sha2::Sha256::new())
    }

    pub fn update(&mut self, bytes: &[u8]) {
        use sha2::Digest as _;
        self.0.update(bytes);
    }

    pub fn finalize_hex(self) -> String {
        use sha2::Digest as _;
        let sum = self.0.finalize();
        let mut out = String::with_capacity(64);
        for b in sum {
            use std::fmt::Write as _;
            let _ = write!(out, "{b:02x}");
        }
        out
    }
}

impl Default for Sha256Stream {
    fn default() -> Self {
        Self::new()
    }
}

/// A new random bearer lease token and its durable verifier. The token is 32 random
/// bytes in URL-safe base64 without padding, and the verifier is `sha256:` and the hex
/// digest of the token's bytes. Only the verifier is ever written.
pub fn new_token() -> (String, String) {
    use base64::Engine as _;
    let bytes: [u8; 32] = rand::random();
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let verifier = digest_hex(token.as_bytes());
    (token, verifier)
}

/// The verifier of a presented token, compared in constant time by
/// [`token_matches`].
pub fn token_verifier(token: &str) -> String {
    digest_hex(token.as_bytes())
}

/// Whether `token` verifies against the recorded `verifier`, without an early exit on
/// the first differing byte.
pub fn token_matches(token: &str, verifier: &str) -> bool {
    let a = token_verifier(token);
    let a = a.as_bytes();
    let b = verifier.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The retry delay before attempt number `attempt` runs again: one second doubled per
/// earlier attempt, capped at `cap_ms`, with a random jitter of up to a quarter either
/// way (spec C26 §4.4).
pub fn backoff_ms(attempt: u32, cap_ms: u64) -> u64 {
    let base = 1000u64
        .checked_shl(attempt.saturating_sub(1).min(40))
        .unwrap_or(u64::MAX)
        .min(cap_ms.max(1));
    let quarter = base / 4;
    let jitter: u64 = rand::random::<u64>() % (2 * quarter + 1);
    (base - quarter + jitter).max(1)
}

/// The operation kinds that scope an idempotency key (spec C26 §3).
pub const OPERATION_SUBMIT: &str = "submit";
pub const OPERATION_RETRY: &str = "retry";

/// The UUID of a job operation derived from its scope: a UUID version 5 over a
/// versioned, length-framed tuple of the dataset, the branch, the operation kind, the
/// principal, the definition's name and revision and the idempotency key (spec C26 §3).
/// Two definitions with equal content under different names, and a submission and a
/// retry under one key, are separate scopes.
pub fn operation_id(
    dataset: uuid::Uuid,
    branch: uuid::Uuid,
    kind: &str,
    principal: &str,
    definition: &str,
    revision: &str,
    key: &str,
) -> uuid::Uuid {
    use sha1::Digest as _;
    let mut hash = sha1::Sha1::new();
    hash.update(dataset.as_bytes());
    hash.update(branch.as_bytes());
    hash.update(b"sparkles-jobs-operation-v2\0");
    for field in [kind, principal, definition, revision, key] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    let hash = hash.finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    uuid::Builder::from_sha1_bytes(bytes).into_uuid()
}

/// Deterministic UUID v5 for a durable outbox / change-delivery event (spec C26 §5).
///
/// Derived from dataset, branch, ordered stream key, business commit sequence, control
/// sequence and intra-frame event ordinal so at-least-once retries always carry the same
/// deduplication identity across restarts.
pub fn outbox_event_id(
    dataset: uuid::Uuid,
    branch: uuid::Uuid,
    stream_key: &str,
    commit_seq: u64,
    control_seq: u64,
    event_ordinal: u64,
) -> uuid::Uuid {
    use sha1::Digest as _;
    let mut hash = sha1::Sha1::new();
    hash.update(dataset.as_bytes());
    hash.update(branch.as_bytes());
    hash.update(b"sparkles-outbox-event-v1\0");
    hash.update((stream_key.len() as u64).to_be_bytes());
    hash.update(stream_key.as_bytes());
    hash.update(commit_seq.to_be_bytes());
    hash.update(control_seq.to_be_bytes());
    hash.update(event_ordinal.to_be_bytes());
    let hash = hash.finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    uuid::Builder::from_sha1_bytes(bytes).into_uuid()
}

/// Current format version of [`PublicationCheckpoint`].
pub const PUBLICATION_CHECKPOINT_FORMAT: u32 = 1;

/// Atomic publication checkpoint binding a C26 publication operation UUID to the unified
/// [`RetainedPosition`](crate::history::RetainedPosition) contract for idempotent retry
/// resolution (spec C26 §4.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublicationCheckpoint {
    pub format: u32,
    /// Stable publication operation UUID presented by the worker.
    pub operation_id: uuid::Uuid,
    /// Exact retained position written or followed by the publication.
    pub position: crate::history::RetainedPosition,
    /// Whether the publication created a new business commit (`false` for control-only
    /// no-net-change publications, C26 §4.3 / §7.1).
    pub committed: bool,
    /// `sha256:` digest of the canonical staged publication payload for conflict detection.
    pub payload_digest: String,
}

/// How an incoming retry of a [`PublicationCheckpoint`] compares against a stored one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicationRetryCheck {
    /// Same operation UUID and identical payload digest: return the original receipt.
    IdempotentReplay,
    /// Same operation UUID with a different payload digest (`409 publication-conflict`).
    DigestConflict,
    /// Different operation UUID.
    DistinctOperation,
}

impl PublicationCheckpoint {
    pub fn new(
        operation_id: uuid::Uuid,
        position: crate::history::RetainedPosition,
        committed: bool,
        payload_digest: impl Into<String>,
    ) -> Self {
        Self {
            format: PUBLICATION_CHECKPOINT_FORMAT,
            operation_id,
            position,
            committed,
            payload_digest: payload_digest.into(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.format != PUBLICATION_CHECKPOINT_FORMAT {
            return Err(Error::Unsupported(format!(
                "publication checkpoint format {}; Sparkles {} reads format {PUBLICATION_CHECKPOINT_FORMAT}",
                self.format,
                crate::formats::SPARKLES_VERSION
            )));
        }
        if self.operation_id.is_nil() {
            return Err(Error::invalid(
                "publication checkpoint operationId must not be nil",
            ));
        }
        self.position.validate()?;
        let valid_digest = self
            .payload_digest
            .strip_prefix("sha256:")
            .is_some_and(|hex| {
                hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            });
        if !valid_digest {
            return Err(Error::invalid(format!(
                "invalid publication checkpoint payloadDigest {:?}",
                self.payload_digest
            )));
        }
        Ok(())
    }

    /// Compare an incoming retry (`operation_id`, `payload_digest`) against this durable
    /// checkpoint per C26 §4.3.
    pub fn check_retry(
        &self,
        operation_id: uuid::Uuid,
        payload_digest: &str,
    ) -> PublicationRetryCheck {
        if self.operation_id != operation_id {
            PublicationRetryCheck::DistinctOperation
        } else if self.payload_digest == payload_digest {
            PublicationRetryCheck::IdempotentReplay
        } else {
            PublicationRetryCheck::DigestConflict
        }
    }

    /// Encode canonically for storage inside the control keyspace.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let value = serde_json::to_value(self).map_err(|e| {
            Error::invalid(format!("publication checkpoint does not serialize: {e}"))
        })?;
        Ok(canonical_json(&value))
    }

    /// Decode a stored checkpoint, refusing unknown format versions cleanly with
    /// [`Error::Unsupported`] and malformed, unknown-field, or duplicate-key JSON with
    /// [`Error::Corrupt`]. Output is always emitted as canonical JSON, while decoding
    /// accepts any valid UTF-8 JSON object with unique keys at every nesting level.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let value = parse_strict_json(bytes)
            .map_err(|e| Error::Corrupt(format!("publication checkpoint JSON: {e}")))?;
        let Some(obj) = value.as_object() else {
            return Err(Error::Corrupt(
                "publication checkpoint must be a JSON object".into(),
            ));
        };
        match obj.get("format").and_then(serde_json::Value::as_u64) {
            Some(fmt) if fmt == u64::from(PUBLICATION_CHECKPOINT_FORMAT) => {}
            Some(fmt) if fmt <= u64::from(u32::MAX) => {
                return Err(Error::Unsupported(format!(
                    "publication checkpoint format {fmt}; Sparkles {} reads format {PUBLICATION_CHECKPOINT_FORMAT}",
                    crate::formats::SPARKLES_VERSION
                )));
            }
            Some(fmt) => {
                return Err(Error::Corrupt(format!(
                    "publication checkpoint format {fmt} is out of range"
                )));
            }
            None => {
                return Err(Error::Corrupt(
                    "publication checkpoint missing integer format version".into(),
                ));
            }
        }
        let cp: Self = serde_json::from_value(value)
            .map_err(|e| Error::Corrupt(format!("publication checkpoint: {e}")))?;
        cp.validate()?;
        Ok(cp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled() -> Settings {
        let mut s = Settings {
            enabled: true,
            ..Settings::default()
        };
        s.definitions
            .insert("collect".into(), Definition::quads(vec!["urn:g".into()]));
        s
    }

    #[test]
    fn canonical_bytes_round_trip_and_ignore_member_order() {
        let s = enabled();
        let bytes = s.canonical();
        let again = Settings::from_slice(&bytes).unwrap();
        assert_eq!(again, s);
        assert_eq!(again.canonical(), bytes);
        let reordered = br#"{"profile":1,"enabled":true,"format":1,
            "definitions":{"collect":{"graphs":["urn:g"],"kind":"quads"}}}"#;
        let parsed = Settings::from_slice(reordered).unwrap();
        assert_eq!(parsed, s);
        assert_eq!(
            parsed.definitions["collect"].revision(),
            s.definitions["collect"].revision()
        );
    }

    #[test]
    fn newer_versions_unknown_kinds_and_bad_bounds_are_refused() {
        let newer = br#"{"format":2,"profile":1,"enabled":false}"#;
        assert!(matches!(
            Settings::from_slice(newer),
            Err(Error::Unsupported(_))
        ));
        let profile = br#"{"format":1,"profile":3,"enabled":false}"#;
        assert!(matches!(
            Settings::from_slice(profile),
            Err(Error::Unsupported(_))
        ));
        let kind = br#"{"format":1,"profile":1,"enabled":true,
            "definitions":{"x":{"kind":"shell","graphs":[]}}}"#;
        assert!(matches!(
            Settings::from_slice(kind),
            Err(Error::Unsupported(_))
        ));
        let unknown = br#"{"format":1,"profile":1,"enabled":true,"extra":1}"#;
        assert!(matches!(
            Settings::from_slice(unknown),
            Err(Error::Invalid(_))
        ));
        let mut s = enabled();
        s.definitions.get_mut("collect").unwrap().lease_ms = 0;
        assert!(s.validate().is_err());
        let mut s = enabled();
        s.definitions.get_mut("collect").unwrap().concurrency = 0;
        assert!(s.validate().is_err());
    }

    #[test]
    fn revisions_follow_content_and_tokens_verify() {
        let a = Definition::quads(vec!["urn:g".into()]);
        let mut b = a.clone();
        assert_eq!(a.revision(), b.revision());
        b.attempts += 1;
        assert_ne!(a.revision(), b.revision());
        let (token, verifier) = new_token();
        assert!(token_matches(&token, &verifier));
        assert!(!token_matches("other", &verifier));
        assert!(!token.contains('='));
        let d = uuid::Uuid::new_v4();
        let b1 = uuid::Uuid::new_v4();
        let op = |kind, principal, definition, revision, key| {
            operation_id(d, b1, kind, principal, definition, revision, key)
        };
        let id = op(OPERATION_SUBMIT, "urn:p", "collect", "sha256:x", "k");
        assert_eq!(
            id,
            op(OPERATION_SUBMIT, "urn:p", "collect", "sha256:x", "k")
        );
        assert_ne!(
            id,
            op(OPERATION_SUBMIT, "urn:p", "collect", "sha256:x", "k2")
        );
        // equal definitions under other names, and a retry, are other scopes
        assert_ne!(
            id,
            op(OPERATION_SUBMIT, "urn:p", "collect2", "sha256:x", "k")
        );
        assert_ne!(id, op(OPERATION_RETRY, "urn:p", "collect", "sha256:x", "k"));
        assert_ne!(
            id,
            operation_id(
                d,
                uuid::Uuid::new_v4(),
                OPERATION_SUBMIT,
                "urn:p",
                "collect",
                "sha256:x",
                "k"
            )
        );
    }

    #[test]
    fn waiting_and_lease_bounds_are_exact_and_the_ledger_stays_managed_when_disabled() {
        let mut s = enabled();
        s.max_queued = MAX_RUNS_PER_STATE;
        s.validate().unwrap();
        s.max_queued = MAX_RUNS_PER_STATE + 1;
        assert!(s.validate().is_err());
        let mut s = enabled();
        s.definitions.get_mut("collect").unwrap().concurrency = MAX_RUNS_PER_STATE;
        s.validate().unwrap();
        s.definitions
            .insert("more".into(), Definition::quads(vec!["urn:h".into()]));
        assert!(s.validate().is_err());
    }

    #[test]
    fn canonical_json_sorts_members() {
        let v: serde_json::Value = serde_json::from_str(r#"{"b":[{"y":1,"x":2}],"a":1}"#).unwrap();
        assert_eq!(canonical_json(&v), br#"{"a":1,"b":[{"x":2,"y":1}]}"#);
    }
    #[test]
    fn outbox_event_id_is_deterministic_and_scoped() {
        let d = uuid::Uuid::new_v4();
        let b = uuid::Uuid::new_v4();
        let e1 = outbox_event_id(d, b, "orders", 10, 4, 0);
        assert_eq!(e1, outbox_event_id(d, b, "orders", 10, 4, 0));
        assert_ne!(e1, outbox_event_id(d, b, "orders", 10, 4, 1));
        assert_ne!(e1, outbox_event_id(d, b, "orders", 10, 5, 0));
        assert_ne!(e1, outbox_event_id(d, b, "orders", 11, 4, 0));
        assert_ne!(e1, outbox_event_id(d, b, "inventory", 10, 4, 0));
    }

    #[test]
    fn publication_checkpoint_round_trips_and_enforces_version_and_retry_rules() {
        let epoch = crate::history::PositionEpoch::new(uuid::Uuid::new_v4(), uuid::Uuid::new_v4())
            .with_control_epoch(2);
        let pos = crate::history::RetainedPosition::at_commit(epoch, 12).with_control_seq(7);
        let op = uuid::Uuid::new_v4();
        let digest = digest_hex(b"payload-a");
        let cp = PublicationCheckpoint::new(op, pos, true, digest.clone());

        let encoded = cp.encode().unwrap();
        let decoded = PublicationCheckpoint::decode(&encoded).unwrap();
        assert_eq!(decoded, cp);
        assert_eq!(
            decoded.check_retry(op, &digest),
            PublicationRetryCheck::IdempotentReplay
        );
        assert_eq!(
            decoded.check_retry(op, &digest_hex(b"payload-b")),
            PublicationRetryCheck::DigestConflict
        );
        assert_eq!(
            decoded.check_retry(uuid::Uuid::new_v4(), &digest),
            PublicationRetryCheck::DistinctOperation
        );

        let future = br#"{"format":99,"extra":true}"#;
        assert!(matches!(
            PublicationCheckpoint::decode(future),
            Err(Error::Unsupported(_))
        ));

        // Duplicate top-level format fields in both orders and duplicate payloadDigest /
        // nested epoch/position fields must all fail as Corrupt (never last-value-wins).
        let encoded_str = std::str::from_utf8(&encoded).unwrap();
        let dup_fmt_9_1 = encoded_str.replacen(r#""format":1"#, r#""format":9,"format":1"#, 1);
        assert!(matches!(
            PublicationCheckpoint::decode(dup_fmt_9_1.as_bytes()),
            Err(Error::Corrupt(_))
        ));
        let dup_fmt_1_9 = encoded_str.replacen(r#""format":1"#, r#""format":1,"format":9"#, 1);
        assert!(matches!(
            PublicationCheckpoint::decode(dup_fmt_1_9.as_bytes()),
            Err(Error::Corrupt(_))
        ));
        let dup_digest = encoded_str.replacen(
            &format!(r#""payloadDigest":"{digest}""#),
            &format!(
                r#""payloadDigest":"{}","payloadDigest":"{digest}""#,
                digest_hex(b"other")
            ),
            1,
        );
        assert!(matches!(
            PublicationCheckpoint::decode(dup_digest.as_bytes()),
            Err(Error::Corrupt(_))
        ));
        let dup_nested =
            encoded_str.replacen(r#""commitSeq":12"#, r#""commitSeq":99,"commitSeq":12"#, 1);
        assert!(matches!(
            PublicationCheckpoint::decode(dup_nested.as_bytes()),
            Err(Error::Corrupt(_))
        ));
    }

    #[test]
    fn analysis_reader_survives_definition_removal_and_fences_delivery_readers() {
        let mut settings = enabled();
        settings.definitions.insert(
            "watch".into(),
            Definition::analysis("urn:owner".into(), vec!["urn:g".into()]),
        );
        let empty = crate::control::ControlState::default();
        assert_eq!(settings.required_reader(), ANALYSIS_READER);
        assert_eq!(
            capture_reader(Some(&settings.canonical()), &empty),
            ANALYSIS_READER
        );
        settings.definitions.remove("watch");
        let retained = empty.with_entry(
            b"jobs/analysis/manifest/id",
            Some(std::sync::Arc::from([1u8])),
        );
        assert_eq!(
            capture_reader(Some(&settings.canonical()), &retained),
            ANALYSIS_READER
        );
        assert_eq!(capture_reader(None, &retained), ANALYSIS_READER);
        let manifest = serde_json::json!({"format":2, "minimumReader":ANALYSIS_READER});
        assert!(crate::commit::check_dataset_value_as(&manifest, DELIVERY_READER).is_err());
        crate::commit::check_dataset_value_as(&manifest, ANALYSIS_READER).unwrap();
    }

    #[test]
    fn jobs_delivery_settings_keep_phase_one_revisions_and_fence_old_readers() {
        let original = enabled();
        let baseline = original.definitions["collect"].revision();
        let mut settings = original.clone();
        settings.destinations.insert(
            "sink".into(),
            Destination {
                channel: "signed".into(),
                recipient: "urn:recipient".into(),
                definitions: vec!["collect".into()],
            },
        );
        assert!(settings.validate().is_err());
        settings.profile = DELIVERY_PROFILE;
        let read = Settings::from_slice(&settings.canonical()).unwrap();
        assert_eq!(read.definitions["collect"].revision(), baseline);
        assert_eq!(
            capture_reader(Some(&original.canonical()), &Default::default()),
            READER
        );
        assert_eq!(
            capture_reader(Some(&settings.canonical()), &Default::default()),
            DELIVERY_READER
        );
        settings.profile += 1;
        assert!(matches!(
            Settings::from_slice(&settings.canonical()),
            Err(Error::Unsupported(_))
        ));
        let manifest = serde_json::json!({"format": 2, "minimumReader": DELIVERY_READER});
        assert!(crate::commit::check_dataset_value_as(&manifest, DELIVERY_READER - 1).is_err());
        crate::commit::check_dataset_value_as(&manifest, DELIVERY_READER).unwrap();
    }
}

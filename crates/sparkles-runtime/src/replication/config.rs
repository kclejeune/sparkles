//! Replication configuration: CLI flags, TOML file, static mTLS peer roster and
//! transport security validation (spec F10 §2.8, §7, §13.1, §13.3).

use anyhow::{Context, Result, bail};
use arc_swap::ArcSwap;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// Default `minCommit` wait duration (`--min-commit-wait`, spec F10 §2.5, §2.8).
pub const DEFAULT_MIN_COMMIT_WAIT: Duration = Duration::from_secs(10);
/// Hard cap on `minCommitWait` (spec F10 §2.5).
pub const MAX_MIN_COMMIT_WAIT: Duration = Duration::from_secs(60);
/// Default follower hold TTL (`--replication-hold-ttl`, spec F10 §2.8).
pub const DEFAULT_HOLD_TTL: Duration = Duration::from_secs(3600);
/// Default idle capture TTL (`--replication-capture-ttl`, spec F10 §2.8).
pub const DEFAULT_CAPTURE_TTL: Duration = Duration::from_secs(3600);
/// Default max open captures per dataset (`--replication-max-captures`, spec F10 §2.8).
pub const DEFAULT_MAX_CAPTURES: usize = 4;
/// Default `max_contact_age` when `max_lag_seconds` is unset (spec F10 §13.3, §13.5).
pub const DEFAULT_MAX_CONTACT_AGE_SECS: u64 = 15;
/// Default long-poll wait seconds on the follower stream.
pub const DEFAULT_WAIT_SECS: u64 = 30;
/// Default apply batch size per WAL fsync.
pub const DEFAULT_APPLY_BATCH: usize = 256;

/// How a follower handles bulk commits from its primary (spec F10 §2.8, §4.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BulkMode {
    /// Copy a consistent generation from the primary and adopt it online.
    #[default]
    Copy,
    /// Ask the primary to stream the bulk commit's net changes (`bulkChanges=true`).
    Stream,
}

/// How an empty replica bootstraps its initial state (spec F10 §2.8, §4.3).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BootstrapSource {
    /// Bootstrap from a live capture on the primary.
    #[default]
    Primary,
    /// Bootstrap from a named F05 backup repository (with `identity = keep`), then catch up
    /// from the primary. `backup == "latest"` picks the newest backup of the primary's id.
    Backup { repository: String, backup: String },
}

/// One static peer entry in `--peer-roster-file` or `[[peers]]` (spec F10 §13.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StaticPeer {
    #[serde(alias = "node_id")]
    pub node_id: String,
    /// `"replica"` or `"promotable"`
    pub role: String,
    /// Lowercase hex SHA-256 of the peer leaf certificate's DER SubjectPublicKeyInfo.
    #[serde(alias = "leaf_spki_sha256")]
    pub leaf_spki_sha256: String,
    /// Optional dataset name or glob allowlist (empty means all datasets).
    #[serde(default)]
    pub datasets: Vec<String>,
}

impl StaticPeer {
    pub fn validate(&self) -> Result<()> {
        if self.node_id.trim().is_empty() {
            bail!("peer roster entry has empty nodeId");
        }
        if !matches!(self.role.as_str(), "replica" | "promotable") {
            bail!(
                "peer '{}' has unsupported role '{}' (expected 'replica' or 'promotable')",
                self.node_id,
                self.role
            );
        }
        let hex = self.leaf_spki_sha256.trim();
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!(
                "peer '{}' leafSpkiSha256 must be a 64-character hex SHA-256 digest",
                self.node_id
            );
        }
        Ok(())
    }
}

/// Raw TOML/JSON peer roster file (`--peer-roster-file`).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerRosterFile {
    #[serde(default)]
    peers: Vec<StaticPeer>,
}

/// Hot-reloadable static peer allowlist for Phase 2a mutual TLS authentication (spec F10 §13.1).
#[derive(Debug)]
pub struct PeerRoster {
    path: Option<PathBuf>,
    /// Lookup map: lowercase `leafSpkiSha256` -> `StaticPeer`.
    by_spki: ArcSwap<BTreeMap<String, StaticPeer>>,
    stamp: Mutex<Option<SystemTime>>,
}

impl PeerRoster {
    pub fn empty() -> Arc<Self> {
        Arc::new(Self {
            path: None,
            by_spki: ArcSwap::from_pointee(BTreeMap::new()),
            stamp: Mutex::new(None),
        })
    }

    pub fn from_peers(peers: Vec<StaticPeer>, path: Option<PathBuf>) -> Result<Arc<Self>> {
        let map = build_peer_map(peers)?;
        let stamp = path.as_deref().and_then(file_mtime);
        Ok(Arc::new(Self {
            path,
            by_spki: ArcSwap::from_pointee(map),
            stamp: Mutex::new(stamp),
        }))
    }

    pub fn open(path: &Path) -> Result<Arc<Self>> {
        let peers = load_peer_roster_file(path)?;
        Self::from_peers(peers, Some(path.to_path_buf()))
    }

    /// Look up an authenticated peer by its leaf certificate's SPKI SHA-256 hex digest.
    pub fn lookup(&self, leaf_spki_sha256: &str) -> Option<StaticPeer> {
        self.by_spki
            .load()
            .get(&leaf_spki_sha256.to_ascii_lowercase())
            .cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.by_spki.load().is_empty()
    }

    pub(super) fn install(&self, candidate: &Self) {
        self.by_spki.store(candidate.by_spki.load_full());
        *self.stamp.lock() = *candidate.stamp.lock();
    }

    pub fn reload(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let peers = load_peer_roster_file(path)?;
        let map = build_peer_map(peers)?;
        self.by_spki.store(Arc::new(map));
        *self.stamp.lock() = file_mtime(path);
        Ok(())
    }

    pub fn reload_if_changed(&self) -> Option<Result<()>> {
        let path = self.path.as_ref()?;
        let now = file_mtime(path);
        if *self.stamp.lock() == now {
            return None;
        }
        let r = self.reload();
        if r.is_err() {
            *self.stamp.lock() = now;
        }
        Some(r)
    }

    /// Replace the in-memory peer map from a reloaded replication TOML config.
    pub fn replace_inline(&self, peers: Vec<StaticPeer>) -> Result<()> {
        if self.path.is_some() {
            return self.reload();
        }
        let map = build_peer_map(peers)?;
        self.by_spki.store(Arc::new(map));
        Ok(())
    }
}

fn build_peer_map(peers: Vec<StaticPeer>) -> Result<BTreeMap<String, StaticPeer>> {
    let mut map = BTreeMap::new();
    for mut p in peers {
        p.validate()?;
        p.leaf_spki_sha256 = p.leaf_spki_sha256.trim().to_ascii_lowercase();
        anyhow::ensure!(
            map.insert(p.leaf_spki_sha256.clone(), p).is_none(),
            "duplicate peer certificate"
        );
    }
    Ok(map)
}

fn load_peer_roster_file(path: &Path) -> Result<Vec<StaticPeer>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading peer roster {}", path.display()))?;
    let trimmed = raw.trim_start();
    let parsed: PeerRosterFile = if trimmed.starts_with('{') {
        serde_json::from_str(&raw)
            .with_context(|| format!("parsing JSON peer roster {}", path.display()))?
    } else {
        toml::from_str(&raw)
            .with_context(|| format!("parsing TOML peer roster {}", path.display()))?
    };
    Ok(parsed.peers)
}

fn file_mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Resolved replication settings for one local replica dataset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicaSpec {
    /// Local dataset name.
    pub dataset: String,
    /// Dataset name on the primary.
    pub remote: String,
    /// Follower name reported to the primary in `replica=NAME`.
    pub name: String,
    /// Base URL of the primary server.
    pub primary: String,
    /// Path to file containing bearer token (re-read on every request).
    pub token_file: Option<PathBuf>,
    /// Optional custom CA bundle PEM file.
    pub ca_file: Option<PathBuf>,
    /// Optional client certificate PEM file for static mTLS.
    pub client_cert_file: Option<PathBuf>,
    /// Optional client private key PEM file for static mTLS.
    pub client_key_file: Option<PathBuf>,
    pub bootstrap: BootstrapSource,
    pub wait_seconds: u64,
    pub apply_batch: usize,
    pub bulk: BulkMode,
    /// Whether `403 read-replica` responses include the primary URL.
    pub advertise: bool,
    /// Allow plain `http://` for non-loopback targets (loopback is always allowed).
    pub allow_http: bool,
    /// Enforce the server's `OutboundPolicy` on every connection (set true for
    /// HTTP-admin-configured `follow` specs; P2-3).
    pub enforce_outbound: bool,
    /// Readiness threshold: max lag in commits (None = off).
    pub max_lag_commits: Option<u64>,
    /// Readiness threshold: max lag in seconds (None = off).
    pub max_lag_seconds: Option<u64>,
    /// Explicit override for `max_contact_age` in seconds (None = spec default).
    pub max_contact_age_seconds: Option<u64>,
}

impl ReplicaSpec {
    /// Effective `max_contact_age` per spec F10 §13.3 & §13.5:
    /// defaults to 15 s when `max_lag_seconds` is unset, or `max(max_lag_seconds, 15 s)`
    /// when `max_lag_seconds` is configured (unless explicitly overridden).
    pub fn effective_max_contact_age_ms(&self) -> u64 {
        let secs = match self.max_contact_age_seconds {
            Some(s) => s,
            None => match self.max_lag_seconds {
                Some(lag) => lag.max(DEFAULT_MAX_CONTACT_AGE_SECS),
                None => DEFAULT_MAX_CONTACT_AGE_SECS,
            },
        };
        secs.saturating_mul(1000)
    }

    pub fn primary_ref(&self) -> sparkles::replication::PrimaryRef {
        sparkles::replication::PrimaryRef {
            url: self.primary.clone(),
            dataset: self.remote.clone(),
        }
    }

    pub fn primary_dataset<'a>(&'a self, _local: &'a str) -> &'a str {
        &self.remote
    }

    pub fn from_primary_url(dataset: String, primary: String) -> Self {
        let name = default_replica_name(&dataset);
        let remote = dataset.clone();
        Self {
            dataset,
            remote,
            name,
            primary: primary.trim_end_matches('/').to_string(),
            token_file: None,
            ca_file: None,
            client_cert_file: None,
            client_key_file: None,
            bootstrap: BootstrapSource::Primary,
            wait_seconds: DEFAULT_WAIT_SECS,
            apply_batch: DEFAULT_APPLY_BATCH,
            bulk: BulkMode::Copy,
            advertise: false,
            allow_http: false,
            enforce_outbound: false,
            max_lag_commits: None,
            max_lag_seconds: None,
            max_contact_age_seconds: None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if !sparkles::catalog::valid_name(&self.dataset) {
            bail!("invalid replica dataset name '{}'", self.dataset);
        }
        if self.remote.is_empty() {
            bail!(
                "replica '{}' remote dataset name must not be empty",
                self.dataset
            );
        }
        validate_primary_url(&self.primary, self.allow_http)?;
        for (field, seconds) in [
            ("max_lag_seconds", self.max_lag_seconds),
            ("max_contact_age_seconds", self.max_contact_age_seconds),
        ] {
            if seconds.is_some_and(|n| n.checked_mul(1000).is_none()) {
                bail!("replica '{}': {field} overflows milliseconds", self.dataset);
            }
        }
        if self.client_cert_file.is_some() != self.client_key_file.is_some() {
            bail!(
                "replica '{}': client_cert_file and client_key_file must both be set or both omitted",
                self.dataset
            );
        }
        Ok(())
    }
}

/// Complete server-wide replication configuration.
#[derive(Clone, Debug)]
pub struct ReplicationConfig {
    pub config_file: Option<PathBuf>,
    pub peer_roster_file: Option<PathBuf>,
    pub default_token_file: Option<PathBuf>,
    pub min_commit_wait: Duration,
    pub hold_ttl: Duration,
    pub capture_ttl: Duration,
    pub max_captures: usize,
    pub replicas: Vec<ReplicaSpec>,
    pub peers: Vec<StaticPeer>,
}

impl Default for ReplicationConfig {
    fn default() -> Self {
        Self {
            config_file: None,
            peer_roster_file: None,
            default_token_file: None,
            min_commit_wait: DEFAULT_MIN_COMMIT_WAIT,
            hold_ttl: DEFAULT_HOLD_TTL,
            capture_ttl: DEFAULT_CAPTURE_TTL,
            max_captures: DEFAULT_MAX_CAPTURES,
            replicas: Vec::new(),
            peers: Vec::new(),
        }
    }
}

/// CLI flag inputs for `sparkles serve`.
#[derive(Clone, Debug, Default)]
pub struct ReplicationCliArgs {
    pub replica_of: Option<String>,
    pub replicate: Vec<String>,
    pub token_file: Option<PathBuf>,
    pub config_file: Option<PathBuf>,
    pub peer_roster_file: Option<PathBuf>,
    pub min_commit_wait_secs: Option<u64>,
    pub hold_ttl: Option<Duration>,
    pub capture_ttl: Option<Duration>,
    pub max_captures: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlConfigFile {
    #[serde(default)]
    defaults: TomlDefaults,
    #[serde(default)]
    replica: Vec<TomlReplica>,
    #[serde(default)]
    peers: Vec<StaticPeer>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlDefaults {
    primary: Option<String>,
    token_file: Option<PathBuf>,
    ca_file: Option<PathBuf>,
    client_cert_file: Option<PathBuf>,
    client_key_file: Option<PathBuf>,
    wait_seconds: Option<u64>,
    apply_batch: Option<usize>,
    bulk: Option<BulkMode>,
    advertise: Option<bool>,
    allow_http: Option<bool>,
    max_lag_commits: Option<u64>,
    max_lag_seconds: Option<u64>,
    max_contact_age_seconds: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum TomlBootstrap {
    Kind(String),
    Backup { repository: String, backup: String },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlReplica {
    dataset: String,
    remote: Option<String>,
    name: Option<String>,
    primary: Option<String>,
    token_file: Option<PathBuf>,
    ca_file: Option<PathBuf>,
    client_cert_file: Option<PathBuf>,
    client_key_file: Option<PathBuf>,
    bootstrap: Option<TomlBootstrap>,
    wait_seconds: Option<u64>,
    apply_batch: Option<usize>,
    bulk: Option<BulkMode>,
    advertise: Option<bool>,
    allow_http: Option<bool>,
    max_lag_commits: Option<u64>,
    max_lag_seconds: Option<u64>,
    max_contact_age_seconds: Option<u64>,
}

impl ReplicationConfig {
    /// Build a validated [`ReplicationConfig`] from CLI flags and optional TOML file.
    pub fn from_cli(args: &ReplicationCliArgs) -> Result<Self> {
        let mut cfg = ReplicationConfig {
            config_file: args.config_file.clone(),
            peer_roster_file: args.peer_roster_file.clone(),
            default_token_file: args.token_file.clone(),
            min_commit_wait: args
                .min_commit_wait_secs
                .map(Duration::from_secs)
                .unwrap_or(DEFAULT_MIN_COMMIT_WAIT)
                .min(MAX_MIN_COMMIT_WAIT),
            hold_ttl: args.hold_ttl.unwrap_or(DEFAULT_HOLD_TTL),
            capture_ttl: args.capture_ttl.unwrap_or(DEFAULT_CAPTURE_TTL),
            max_captures: args.max_captures.unwrap_or(DEFAULT_MAX_CAPTURES).max(1),
            replicas: Vec::new(),
            peers: Vec::new(),
        };

        if let Some(path) = &args.config_file {
            let loaded = load_toml_config(path)?;
            cfg.replicas.extend(loaded.0);
            cfg.peers.extend(loaded.1);
        }

        if !args.replicate.is_empty() {
            let primary = args
                .replica_of
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("--replicate requires --replica-of URL"))?;
            for entry in &args.replicate {
                let (local, remote) = match entry.split_once('=') {
                    Some((l, r)) => (l.trim().to_string(), r.trim().to_string()),
                    None => (entry.trim().to_string(), entry.trim().to_string()),
                };
                let spec = ReplicaSpec {
                    name: default_replica_name(&local),
                    dataset: local,
                    remote,
                    primary: primary.trim_end_matches('/').to_string(),
                    token_file: args.token_file.clone(),
                    ca_file: None,
                    client_cert_file: None,
                    client_key_file: None,
                    bootstrap: BootstrapSource::Primary,
                    wait_seconds: DEFAULT_WAIT_SECS,
                    apply_batch: DEFAULT_APPLY_BATCH,
                    bulk: BulkMode::Copy,
                    advertise: false,
                    allow_http: false,
                    enforce_outbound: false,
                    max_lag_commits: None,
                    max_lag_seconds: None,
                    max_contact_age_seconds: None,
                };
                spec.validate()?;
                cfg.replicas.push(spec);
            }
        }

        // Check for duplicate local dataset names.
        let mut seen = HashSet::new();
        for r in &cfg.replicas {
            if !seen.insert(r.dataset.clone()) {
                bail!(
                    "duplicate replica configuration for dataset '{}'",
                    r.dataset
                );
            }
        }
        Ok(cfg)
    }

    /// Re-read the TOML config file (for SIGHUP reload, spec F10 §2.8).
    pub fn reload_file(&self) -> Result<(Vec<ReplicaSpec>, Vec<StaticPeer>)> {
        let Some(path) = &self.config_file else {
            return Ok((self.replicas.clone(), self.peers.clone()));
        };
        load_toml_config(path)
    }
}

pub fn load_toml_config(path: &Path) -> Result<(Vec<ReplicaSpec>, Vec<StaticPeer>)> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading replication config {}", path.display()))?;
    let parsed: TomlConfigFile = toml::from_str(&raw)
        .with_context(|| format!("parsing replication config {}", path.display()))?;

    let d = &parsed.defaults;
    let mut specs = Vec::with_capacity(parsed.replica.len());
    for r in parsed.replica {
        let primary = r
            .primary
            .or_else(|| d.primary.clone())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "replica '{}' has no primary URL and [defaults].primary is unset",
                    r.dataset
                )
            })?
            .trim_end_matches('/')
            .to_string();
        let remote = r.remote.unwrap_or_else(|| r.dataset.clone());
        let name = r.name.unwrap_or_else(|| default_replica_name(&r.dataset));
        let bootstrap = match r.bootstrap {
            None => BootstrapSource::Primary,
            Some(TomlBootstrap::Kind(s)) if s == "primary" => BootstrapSource::Primary,
            Some(TomlBootstrap::Kind(other)) => {
                bail!(
                    "replica '{}': unsupported bootstrap '{other}' (expected 'primary' or {{ repository, backup }})",
                    r.dataset
                );
            }
            Some(TomlBootstrap::Backup { repository, backup }) => {
                BootstrapSource::Backup { repository, backup }
            }
        };
        let spec = ReplicaSpec {
            dataset: r.dataset,
            remote,
            name,
            primary,
            token_file: r.token_file.or_else(|| d.token_file.clone()),
            ca_file: r.ca_file.or_else(|| d.ca_file.clone()),
            client_cert_file: r.client_cert_file.or_else(|| d.client_cert_file.clone()),
            client_key_file: r.client_key_file.or_else(|| d.client_key_file.clone()),
            bootstrap,
            wait_seconds: r
                .wait_seconds
                .or(d.wait_seconds)
                .unwrap_or(DEFAULT_WAIT_SECS)
                .clamp(1, 60),
            apply_batch: r
                .apply_batch
                .or(d.apply_batch)
                .unwrap_or(DEFAULT_APPLY_BATCH)
                .max(1),
            bulk: r.bulk.or(d.bulk).unwrap_or(BulkMode::Copy),
            advertise: r.advertise.or(d.advertise).unwrap_or(false),
            allow_http: r.allow_http.or(d.allow_http).unwrap_or(false),
            enforce_outbound: false,
            max_lag_commits: r.max_lag_commits.or(d.max_lag_commits),
            max_lag_seconds: r.max_lag_seconds.or(d.max_lag_seconds),
            max_contact_age_seconds: r.max_contact_age_seconds.or(d.max_contact_age_seconds),
        };
        spec.validate()?;
        specs.push(spec);
    }
    for p in &parsed.peers {
        p.validate()?;
    }
    Ok((specs, parsed.peers))
}

fn default_replica_name(dataset: &str) -> String {
    let host = std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "replica".to_string());
    format!("{host}-{dataset}")
}

/// Validate primary URL transport policy (spec F10 §7):
/// must be `https://`, unless loopback (`127.0.0.1`, `::1`, `localhost`) or `allow_http` is set.
pub fn validate_primary_url(raw: &str, allow_http: bool) -> Result<url::Url> {
    let parsed =
        url::Url::parse(raw).with_context(|| format!("invalid replication primary URL '{raw}'"))?;
    if parsed.cannot_be_a_base() || parsed.host_str().is_none() {
        bail!("invalid replication primary URL '{raw}': missing host");
    }
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" => {
            if allow_http || is_loopback_host(&parsed) {
                Ok(parsed)
            } else {
                bail!(
                    "replication primary URL '{raw}' uses plain HTTP; use HTTPS or set allow_http = true for non-loopback targets"
                );
            }
        }
        other => bail!("unsupported replication primary URL scheme '{other}' (expected https)"),
    }
}

/// Replication control and transfer resources share a dataset base. The peer
/// settings snapshot is a separate, authenticated settings resource.
pub fn replication_url(
    base: &str,
    dataset: &str,
    suffix: &[&str],
    query: &[(&str, String)],
) -> Result<url::Url> {
    dataset_url(
        base,
        dataset,
        std::iter::once("replication").chain(suffix.iter().copied()),
        query,
    )
}

pub(super) fn settings_url(base: &str, dataset: &str) -> Result<url::Url> {
    dataset_url(base, dataset, ["settings", "replication"], &[])
}

fn dataset_url<'a>(
    base: &str,
    dataset: &'a str,
    suffix: impl IntoIterator<Item = &'a str>,
    query: &[(&str, String)],
) -> Result<url::Url> {
    url_from_segments(
        base,
        ["api", "v1", "datasets", dataset].into_iter().chain(suffix),
        query,
    )
}

/// Build an upstream replication URL from a validated base URL, appending percent-encoded
/// path segments and query parameters safely (never via raw string concatenation).
pub fn build_replication_url(
    base: &str,
    segments: &[&str],
    query: &[(&str, String)],
) -> Result<url::Url> {
    url_from_segments(base, segments.iter().copied(), query)
}

fn url_from_segments<'a>(
    base: &str,
    segments: impl IntoIterator<Item = &'a str>,
    query: &[(&str, String)],
) -> Result<url::Url> {
    let mut url =
        url::Url::parse(base).with_context(|| format!("invalid replication base URL '{base}'"))?;
    {
        let mut segs = url.path_segments_mut().map_err(|()| {
            anyhow::anyhow!("replication base URL '{base}' cannot carry path segments")
        })?;
        segs.pop_if_empty();
        for seg in segments {
            segs.push(seg);
        }
    }
    if !query.is_empty() {
        let mut qp = url.query_pairs_mut();
        for (k, v) in query {
            qp.append_pair(k, v);
        }
    }
    Ok(url)
}

/// Parse a CLI duration flag accepting either bare integer seconds (`"0"`, `"3600"`) or
/// suffixed duration strings (`"30s"`, `"15m"`, `"1h"`, `"1h30m"`, `"2d"`; spec F10 §2.8).
pub fn parse_duration_or_secs(raw: &str) -> std::result::Result<Duration, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("duration must not be empty".into());
    }
    if let Ok(secs) = s.parse::<u64>() {
        return Ok(Duration::from_secs(secs));
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut total_secs: u64 = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return Err(format!(
                "invalid duration '{raw}': expected digits before unit"
            ));
        }
        let num: u64 = s[start..i]
            .parse()
            .map_err(|_| format!("invalid number in duration '{raw}'"))?;
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let mult: u64 = match &s[unit_start..i] {
            "s" | "sec" | "secs" => 1,
            "m" | "min" | "mins" => 60,
            "h" | "hr" | "hrs" => 3600,
            "d" | "day" | "days" => 86_400,
            other => {
                return Err(format!(
                    "unsupported duration unit '{other}' in '{raw}' (expected s, m, h, or d)"
                ));
            }
        };
        let add = num
            .checked_mul(mult)
            .ok_or_else(|| format!("duration '{raw}' overflows seconds"))?;
        total_secs = total_secs
            .checked_add(add)
            .ok_or_else(|| format!("duration '{raw}' overflows seconds"))?;
    }
    Ok(Duration::from_secs(total_secs))
}

fn is_loopback_host(u: &url::Url) -> bool {
    match u.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Read the bearer token from `path` on each request, warning once if group/world-readable
/// (spec F10 §7). Never logs the token value.
pub fn read_token_file(path: &Path) -> Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        static WARNED: std::sync::LazyLock<Mutex<HashSet<PathBuf>>> =
            std::sync::LazyLock::new(|| Mutex::new(HashSet::new()));
        if let Ok(md) = std::fs::metadata(path) {
            let mode = md.permissions().mode();
            if mode & 0o077 != 0 && WARNED.lock().insert(path.to_path_buf()) {
                tracing::warn!(
                    target: "sparkles::replication",
                    file = %path.display(),
                    mode = format!("{:o}", mode & 0o777),
                    "replication token file is group- or world-readable; restrict permissions to 0600"
                );
            }
        }
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading replication token file {}", path.display()))?;
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        bail!("replication token file {} is empty", path.display());
    }
    Ok(trimmed)
}

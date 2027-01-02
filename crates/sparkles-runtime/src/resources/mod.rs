//! The resource catalog of spec C30, phase 1: a server-level catalog of versioned
//! sources, vocabularies and datasets, kept in `<dataDir>/resources.json`.
//!
//! A resource has a kind, an ownership policy, a licence and versions. A version cannot
//! change once it is added, and its imports and graph sources pin versions that already
//! exist, so references never form a cycle and a pin always names the same record.
//! Removing a referenced version or resource is refused. Every write checks the whole
//! catalog and writes the file atomically. A file of a format this build does not read,
//! or one that does not parse, is never rewritten: every operation reports it instead.
//!
//! [`grants`] decides what each caller sees and changes. [`Resources::acting`] applies that
//! decision to every write. [`license`] classifies licences, [`report`] propagates their obligations and writes
//! the NOTICE, [`rdf`] describes the catalog in DCAT 3, PROV-O, SPDX, VANN and VoID, and
//! [`http`] serves the routes.

pub mod export;
pub mod grants;
pub mod harvest;
pub mod http;
pub mod license;
pub mod load;
pub mod manager;
pub mod mint;
pub mod mirror;
pub mod monitor;
pub mod rdf;
pub mod recipe;
pub mod report;
pub mod search;
pub mod task;
pub mod usage;

use license::Class;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

/// The catalog's file in the data directory.
pub const FILE: &str = "resources.json";

/// The most resources a catalog holds.
pub const MAX_RESOURCES: usize = 4096;
/// The most versions of one resource.
pub const MAX_VERSIONS: usize = 1000;
/// The most namespaces, graph locations, distributions, imports, graphs or graph sources
/// of one record.
pub const MAX_LIST: usize = 256;
/// The largest catalog file.
pub const MAX_FILE_BYTES: usize = 16 << 20;

/// What a resource is.
#[derive(schemars::JsonSchema, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Source,
    Vocabulary,
    Dataset,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Source => "source",
            Kind::Vocabulary => "vocabulary",
            Kind::Dataset => "dataset",
        }
    }
}

/// Who may change a resource's data. This build keeps owned resources only.
#[derive(
    schemars::JsonSchema, Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Ownership {
    #[default]
    Owned,
    Mirrored,
    Synced,
}

/// Who did something, and when (RFC 3339, milliseconds, UTC).
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stamp {
    pub by: String,
    pub at: String,
}

impl Stamp {
    pub fn now(by: &str) -> Stamp {
        Stamp {
            by: by.to_string(),
            at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        }
    }
}

/// An administrator's acceptance of a resource's restricted terms.
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Acceptance {
    pub by: String,
    pub at: String,
    /// the licences of the resource and its versions when they were accepted
    pub licenses: Vec<String>,
}

/// A namespace that a vocabulary owns.
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Namespace {
    pub prefix: String,
    pub iri: String,
}

/// A graph of a server dataset.
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Location {
    pub dataset: String,
    pub graph: String,
}

/// A pinned reference to a version of a resource.
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    pub resource: String,
    pub version: String,
}

/// A file a version is published as.
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Distribution {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_size: Option<u64>,
    /// the SHA-256 digest of the file, in lowercase hexadecimal
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// A graph of a dataset version and the source versions it was built from.
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphRecord {
    pub graph: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<Pin>,
}

/// The members of a version that its writer gives.
#[derive(schemars::JsonSchema, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionInput {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_iri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_class: Option<Class>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub distributions: Vec<Distribution>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<Pin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphs: Vec<GraphRecord>,
}

/// A version as the catalog keeps it.
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    #[serde(flatten)]
    pub input: VersionInput,
    pub added: Stamp,
    /// Since when new loads cannot use the version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired: Option<Stamp>,
}

/// The descriptive members of a resource that its writer gives.
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceInput {
    pub kind: Kind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default)]
    pub ownership: Ownership,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_class: Option<Class>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_url: Option<String>,
    /// the attribution text the licence asks for, written into the NOTICE
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    /// the namespaces a vocabulary owns
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub namespaces: Vec<Namespace>,
    /// the dataset graphs that hold a vocabulary
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphs: Vec<Location>,
    /// the server dataset a dataset resource describes
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iri_policy: Option<mint::Policy>,
}

/// A resource as the catalog keeps it.
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resource {
    pub id: String,
    #[serde(flatten)]
    pub input: ResourceInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<Acceptance>,
    #[serde(default)]
    pub versions: Vec<Version>,
    pub created: Stamp,
    pub modified: Stamp,
}

impl Resource {
    pub fn version(&self, v: &str) -> Option<&Version> {
        self.versions.iter().find(|x| x.input.version == v)
    }

    /// The version added last among those that are not retired, or the last one when all
    /// are.
    pub fn current(&self) -> Option<&Version> {
        self.versions
            .iter()
            .rev()
            .find(|v| v.retired.is_none())
            .or(self.versions.last())
    }

    /// The licence of a version: its own, else the resource's.
    pub fn licence_of<'a>(&'a self, v: Option<&'a Version>) -> license::Licence<'a> {
        match v {
            Some(v) if v.input.license.is_some() || v.input.license_class.is_some() => {
                license::Licence {
                    expression: v.input.license.as_deref(),
                    class: v.input.license_class,
                    url: v.input.license_url.as_deref(),
                }
            }
            _ => license::Licence {
                expression: self.input.license.as_deref(),
                class: self.input.license_class,
                url: self.input.license_url.as_deref(),
            },
        }
    }

    /// The licences of the resource and its versions, as an acceptance records them.
    pub fn licences(&self) -> Vec<String> {
        let show = |l: license::Licence| {
            format!(
                "{} [{}]",
                l.expression.unwrap_or("NOASSERTION"),
                l.class().map_or("unknown", Class::as_str)
            )
        };
        let mut set = BTreeSet::new();
        set.insert(show(self.licence_of(None)));
        for v in &self.versions {
            set.insert(show(self.licence_of(Some(v))));
        }
        set.into_iter().collect()
    }

    /// Whether the resource or one of its versions has restricted terms.
    pub fn restricted(&self) -> bool {
        std::iter::once(None)
            .chain(self.versions.iter().map(Some))
            .any(|v| self.licence_of(v).class() == Ok(Class::Restricted))
    }

    /// Whether an administrator accepted the resource's current terms.
    pub fn accepted(&self) -> bool {
        self.acceptance
            .as_ref()
            .is_some_and(|a| a.licenses == self.licences())
    }

    /// The entity tag of the resource's JSON.
    pub fn etag(&self) -> String {
        use sha2::Digest;
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        let d = sha2::Sha256::digest(&bytes);
        let hex: String = d[..12].iter().map(|b| format!("{b:02x}")).collect();
        format!("\"{hex}\"")
    }

    /// The pins of a version: its imports and its graphs' sources.
    pub fn pins(v: &Version) -> impl Iterator<Item = &Pin> {
        v.input
            .imports
            .iter()
            .chain(v.input.graphs.iter().flat_map(|g| g.sources.iter()))
    }
}

/// The catalog file. Its records flatten their writers' members, so serde cannot deny
/// unknown members in them. The routes check request bodies member by member instead.
#[derive(schemars::JsonSchema, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogFile {
    #[serde(default)]
    pub resources: Vec<Resource>,
    /// Registry declarations belong to root configuration only. Neither the
    /// on-disk catalog nor its public export contains service endpoints.
    #[serde(skip)]
    pub registries: BTreeMap<String, harvest::Registry>,
}

/// Why a catalog operation failed.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// the file has a format this build does not read, or does not parse
    Unreadable(String),
    /// the same for the file of the upstream state
    StateUnreadable(String),
    /// no such resource or version
    NotFound(&'static str, String),
    /// the request breaks a rule of the catalog
    Invalid(String),
    /// the request conflicts with the catalog's state
    Conflict(&'static str, String),
    /// `If-Match` names another state of the resource
    Precondition(String),
    /// a limit of the catalog
    Limit(String),
    /// the file could not be written
    Io(String),
    /// the caller's grants show the resource and do not allow the operation
    Forbidden(String),
}

pub type Result<T> = std::result::Result<T, Error>;

fn invalid(m: impl Into<String>) -> Error {
    Error::Invalid(m.into())
}

// -------------------------------------------------------------------- checks ------

/// A resource id: 1 to 64 letters, digits, `.`, `_` and `-`, starting with a letter or
/// digit.
pub fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A version string: 1 to 64 letters, digits, `.`, `_`, `+` and `-`.
pub fn valid_version(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

fn text(what: &str, s: &str, max: usize, required: bool) -> Result<()> {
    if required && s.trim().is_empty() {
        return Err(invalid(format!("{what} is empty")));
    }
    if s.len() > max {
        return Err(invalid(format!("{what} is longer than {max} bytes")));
    }
    if let Some(c) = s
        .chars()
        .find(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(invalid(format!(
            "{what} contains the control character U+{:04X}",
            c as u32
        )));
    }
    Ok(())
}

fn iri(what: &str, s: &str) -> Result<()> {
    if s.len() > 4096 || oxrdf::NamedNode::new(s).is_err() {
        return Err(invalid(format!("{what}: {s:?} is not an absolute IRI")));
    }
    Ok(())
}

fn list<T>(what: &str, v: &[T]) -> Result<()> {
    if v.len() > MAX_LIST {
        return Err(Error::Limit(format!(
            "{what} has {} entries, more than the {MAX_LIST} allowed",
            v.len()
        )));
    }
    Ok(())
}

fn licence(what: &str, l: &license::Licence) -> Result<()> {
    if let Some(u) = l.url {
        iri(&format!("{what}Url"), u)?;
    }
    if l.expression.is_none() && l.class.is_some() {
        return Err(invalid(format!(
            "{what}Class needs {what}, the licence it classifies"
        )));
    }
    l.class()
        .map(|_| ())
        .map_err(|e| invalid(format!("{what}: {e}")))
}

fn media_type(s: &str) -> bool {
    let token = |t: &str| {
        !t.is_empty()
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&b))
    };
    s.len() <= 255 && s.split_once('/').is_some_and(|(a, b)| token(a) && token(b))
}

fn date(s: &str) -> bool {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
        || chrono::DateTime::parse_from_rfc3339(s).is_ok()
}

/// Check the descriptive members of a resource.
pub fn check_input(r: &ResourceInput) -> Result<()> {
    text("title", &r.title, 512, true)?;
    if let Some(d) = &r.description {
        text("description", d, 8192, false)?;
    }
    if let Some(h) = &r.homepage {
        iri("homepage", h)?;
    }
    if let Some(a) = &r.attribution {
        text("attribution", a, 2048, false)?;
    }
    match r.ownership {
        Ownership::Owned => {}
        Ownership::Mirrored => {
            return Err(invalid(
                "ownership mirrored needs the immutable mirrors of spec C30, which build on the managed graphs of item 81; this build keeps owned resources",
            ));
        }
        Ownership::Synced => {
            return Err(invalid(
                "ownership synced needs the source update monitoring of spec C30, which depends on the durable jobs of item 339; this build keeps owned resources",
            ));
        }
    }
    licence(
        "license",
        &license::Licence {
            expression: r.license.as_deref(),
            class: r.license_class,
            url: r.license_url.as_deref(),
        },
    )?;
    list("namespaces", &r.namespaces)?;
    list("graphs", &r.graphs)?;
    if r.kind != Kind::Vocabulary && !r.namespaces.is_empty() {
        return Err(invalid(format!(
            "namespaces belong to vocabulary resources, not to a {}",
            r.kind.as_str()
        )));
    }
    if r.kind != Kind::Vocabulary && !r.graphs.is_empty() {
        return Err(invalid(format!(
            "graphs lists where a vocabulary is kept; a {} lists its graphs in its versions",
            r.kind.as_str()
        )));
    }
    if r.kind != Kind::Dataset && r.dataset.is_some() {
        return Err(invalid("dataset names the dataset of a dataset resource"));
    }
    if let Some(d) = &r.dataset
        && !sparkles::catalog::valid_name(d)
    {
        return Err(invalid(format!("dataset: {d:?} is not a dataset name")));
    }
    let mut prefixes = BTreeSet::new();
    let mut iris = BTreeSet::new();
    for n in &r.namespaces {
        if !crate::settings::prefixes::valid_name(&n.prefix) {
            return Err(invalid(format!(
                "namespaces: {:?} is not a prefix name",
                n.prefix
            )));
        }
        sparkles::store::check_prefix(&n.prefix, &n.iri)
            .map_err(|e| invalid(format!("namespaces: {e}")))?;
        if !prefixes.insert(&n.prefix) || !iris.insert(&n.iri) {
            return Err(invalid(format!(
                "namespaces: {} or {} is listed twice",
                n.prefix, n.iri
            )));
        }
    }
    if let Some(policy) = &r.iri_policy {
        mint::validate(r, policy)?;
    }
    let mut locations = BTreeSet::new();
    for l in &r.graphs {
        if !sparkles::catalog::valid_name(&l.dataset) {
            return Err(invalid(format!(
                "graphs: {:?} is not a dataset name",
                l.dataset
            )));
        }
        iri("graphs", &l.graph)?;
        if !locations.insert((&l.dataset, &l.graph)) {
            return Err(invalid(format!(
                "graphs: {} of {} is listed twice",
                l.graph, l.dataset
            )));
        }
    }
    Ok(())
}

/// Check a version's own members, without its references.
pub fn check_version(kind: Kind, v: &VersionInput) -> Result<()> {
    if !valid_version(&v.version) {
        return Err(invalid(format!(
            "version: {:?} is not a version (1 to 64 letters, digits, '.', '_', '+' and '-')",
            v.version
        )));
    }
    if let Some(vi) = &v.version_iri {
        iri("versionIri", vi)?;
    }
    if let Some(snap) = &v.snapshot {
        text("snapshot", snap, 256, true)?;
        snap.parse::<sparkles::history::At>()
            .map_err(|e| invalid(format!("snapshot: {e}")))?;
    }
    if let Some(d) = &v.issued
        && !date(d)
    {
        return Err(invalid(format!(
            "issued: {d:?} is not a date (YYYY-MM-DD) or an RFC 3339 time"
        )));
    }
    if let Some(n) = &v.notes {
        text("notes", n, 8192, false)?;
    }
    licence(
        "license",
        &license::Licence {
            expression: v.license.as_deref(),
            class: v.license_class,
            url: v.license_url.as_deref(),
        },
    )?;
    list("distributions", &v.distributions)?;
    list("imports", &v.imports)?;
    list("graphs", &v.graphs)?;
    for d in &v.distributions {
        iri("distributions.url", &d.url)?;
        if let Some(m) = &d.media_type
            && !media_type(m)
        {
            return Err(invalid(format!(
                "distributions.mediaType: {m:?} is not a media type"
            )));
        }
        if let Some(h) = &d.sha256
            && !(h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(invalid(format!(
                "distributions.sha256: {h:?} is not a SHA-256 digest in hexadecimal"
            )));
        }
    }
    if kind != Kind::Dataset && !v.graphs.is_empty() {
        return Err(invalid(
            "graphs of a version belong to dataset resources; a vocabulary lists the graphs that hold it on the resource",
        ));
    }
    let mut pins = BTreeSet::new();
    for p in &v.imports {
        if !pins.insert(p) {
            return Err(invalid(format!(
                "imports: {} {} is listed twice",
                p.resource, p.version
            )));
        }
    }
    let mut seen = BTreeSet::new();
    for g in &v.graphs {
        iri("graphs.graph", &g.graph)?;
        list("graphs.sources", &g.sources)?;
        let mut sources = BTreeSet::new();
        if let Some(p) = g.sources.iter().find(|p| !sources.insert(*p)) {
            return Err(invalid(format!(
                "graphs.sources of {}: {} {} is listed twice",
                g.graph, p.resource, p.version
            )));
        }
        if !seen.insert(&g.graph) {
            return Err(invalid(format!("graphs: {} is listed twice", g.graph)));
        }
    }
    Ok(())
}

/// Normalize what a check accepts in more than one spelling.
fn normalize_version(v: &mut VersionInput) {
    for d in &mut v.distributions {
        if let Some(h) = &mut d.sha256 {
            h.make_ascii_lowercase();
        }
    }
}

/// Check the whole catalog: each resource, unique ids, namespaces owned once, pins that
/// resolve, and the limits.
pub fn check(c: &CatalogFile) -> Result<()> {
    if c.resources.len() > MAX_RESOURCES {
        return Err(Error::Limit(format!(
            "the catalog would hold {} resources, more than the {MAX_RESOURCES} allowed",
            c.resources.len()
        )));
    }
    let mut ids = BTreeSet::new();
    let mut prefixes = std::collections::BTreeMap::new();
    let mut iris = std::collections::BTreeMap::new();
    let mut version_iris = std::collections::BTreeMap::new();
    for r in &c.resources {
        if !valid_id(&r.id) {
            return Err(invalid(format!(
                "{:?} is not a resource id (1 to 64 letters, digits, '.', '_' and '-', starting with a letter or digit)",
                r.id
            )));
        }
        if !ids.insert(r.id.as_str()) {
            return Err(Error::Conflict(
                "resource-exists",
                format!("the resource {} exists", r.id),
            ));
        }
        check_input(&r.input).map_err(|e| prefix_error(&r.id, e))?;
        if r.versions.len() > MAX_VERSIONS {
            return Err(Error::Limit(format!(
                "{} has {} versions, more than the {MAX_VERSIONS} allowed",
                r.id,
                r.versions.len()
            )));
        }
        let mut versions = BTreeSet::new();
        for v in &r.versions {
            check_version(r.input.kind, &v.input).map_err(|e| prefix_error(&r.id, e))?;
            if !versions.insert(v.input.version.as_str()) {
                return Err(Error::Conflict(
                    "version-exists",
                    format!("{} has the version {} twice", r.id, v.input.version),
                ));
            }
            if let Some(vi) = v.input.version_iri.as_deref()
                && let Some((o_id, o_ver)) =
                    version_iris.insert(vi, (r.id.as_str(), v.input.version.as_str()))
            {
                return Err(Error::Conflict(
                    "version-iri-owned",
                    format!(
                        "{o_id} {o_ver} and {} {} both claim version IRI {vi}; a version IRI belongs to one resource version",
                        r.id, v.input.version
                    ),
                ));
            }
        }
        for n in &r.input.namespaces {
            if let Some(o) = prefixes.insert(n.prefix.as_str(), r.id.as_str()) {
                return Err(Error::Conflict(
                    "namespace-owned",
                    format!(
                        "the vocabularies {o} and {} both claim the prefix {}; a prefix belongs to one vocabulary of the server",
                        r.id, n.prefix
                    ),
                ));
            }
            if let Some(o) = iris.insert(n.iri.as_str(), r.id.as_str()) {
                return Err(Error::Conflict(
                    "namespace-owned",
                    format!(
                        "the vocabularies {o} and {} both claim the namespace {}; a namespace belongs to one vocabulary of the server",
                        r.id, n.iri
                    ),
                ));
            }
        }
    }
    for r in &c.resources {
        for v in &r.versions {
            for p in Resource::pins(v) {
                if find(c, &p.resource)
                    .and_then(|t| t.version(&p.version))
                    .is_none()
                {
                    return Err(Error::NotFound(
                        "no-such-version",
                        format!(
                            "{} {} references {} {}, which the catalog does not hold",
                            r.id, v.input.version, p.resource, p.version
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn prefix_error(id: &str, e: Error) -> Error {
    match e {
        Error::Invalid(m) => Error::Invalid(format!("{id}: {m}")),
        Error::Limit(m) => Error::Limit(format!("{id}: {m}")),
        e => e,
    }
}

pub fn find<'a>(c: &'a CatalogFile, id: &str) -> Option<&'a Resource> {
    c.resources.iter().find(|r| r.id == id)
}

fn find_mut<'a>(c: &'a mut CatalogFile, id: &str) -> Result<&'a mut Resource> {
    c.resources
        .iter_mut()
        .find(|r| r.id == id)
        .ok_or_else(|| no_such(id))
}

pub fn no_such(id: &str) -> Error {
    Error::NotFound(
        "no-such-resource",
        format!("the catalog holds no resource {id}"),
    )
}

/// The versions of other records that reference a version of `id` (or `version` alone).
fn references(c: &CatalogFile, id: &str, version: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    for r in &c.resources {
        for v in &r.versions {
            let hit = Resource::pins(v).any(|p| {
                p.resource == id
                    && version.is_none_or(|x| x == p.version)
                    && !(r.id == id && version.is_none())
            });
            if hit {
                out.push(format!("{} {}", r.id, v.input.version));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn check_match(r: &Resource, if_match: Option<&str>) -> Result<()> {
    match if_match {
        Some(t) if t.trim() != "*" && t.split(',').all(|x| x.trim() != r.etag()) => Err(
            Error::Precondition(format!("{} has changed; read it again", r.id)),
        ),
        _ => Ok(()),
    }
}

// --------------------------------------------------------------------- store ------

/// Whether a raw JSON catalog object contains any format-2 version members (`versionIri`
/// or `snapshot`), including explicit `null` values.
fn raw_has_format_2_members(v: &serde_json::Value) -> bool {
    v.get("resources")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|resources| {
            resources.iter().any(|r| {
                r.get("versions")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|versions| {
                        versions.iter().any(|ver| {
                            ver.as_object().is_some_and(|o| {
                                o.contains_key("versionIri") || o.contains_key("snapshot")
                            })
                        })
                    })
            })
        })
}

/// Whether a raw catalog holds a retired version, which format 4 introduced.
fn raw_has_retired(v: &serde_json::Value) -> bool {
    v["resources"].as_array().is_some_and(|resources| {
        resources.iter().any(|r| {
            r["versions"]
                .as_array()
                .is_some_and(|versions| versions.iter().any(|v| v.get("retired").is_some()))
        })
    })
}

/// Whether any record in `c` uses fields introduced in `resources.json` format 2
/// (`versionIri` or `snapshot` on a version).
fn uses_format_2(c: &CatalogFile) -> bool {
    c.resources.iter().any(|r| {
        r.versions
            .iter()
            .any(|v| v.input.version_iri.is_some() || v.input.snapshot.is_some())
    })
}

// Atomic replacements have a new inode. The change time also detects edits in
// place and replacements that preserve the original modification time.
fn same_catalog_file(a: &Metadata, b: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev()
            && a.ino() == b.ino()
            && a.len() == b.len()
            && a.mtime() == b.mtime()
            && a.mtime_nsec() == b.mtime_nsec()
            && a.ctime() == b.ctime()
            && a.ctime_nsec() == b.ctime_nsec()
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        false
    }
}

/// The catalog of a server: its file, or memory for a server without a data directory.
pub struct Resources {
    declared: arc_swap::ArcSwapOption<CatalogFile>,
    loads: load::MemoryManifests,
    transfers: load::Transfers,
    manifest_cache: Mutex<load::ExportManifestCache>,
    pub stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    path: Option<PathBuf>,
    /// the catalog in memory without a file; with one, the lock of read-modify-write
    mem: Mutex<CatalogFile>,
    export_cache: Mutex<Option<(Metadata, Arc<CatalogFile>)>>,
    pub grants: grants::Store,
    pub monitor: monitor::Store,
    pub mirrors: mirror::Running,
}

impl Resources {
    /// The catalog of a data directory, or one in memory when `dir` is empty.
    pub fn in_dir(dir: &Path) -> Resources {
        if !dir.as_os_str().is_empty()
            && let Err(e) = load::clean_staging(dir)
        {
            tracing::warn!(target: "sparkles::resources", error = %e, "cannot clean source load staging");
        }
        Self::at_dir(dir)
    }

    /// A read-only catalog lookup does not own the server's staging area.
    pub fn at_dir(dir: &Path) -> Resources {
        Resources {
            declared: Default::default(),
            loads: Default::default(),
            transfers: Default::default(),
            manifest_cache: Mutex::new(load::ExportManifestCache::default()),
            stop: Default::default(),
            path: (!dir.as_os_str().is_empty()).then(|| dir.join(FILE)),
            mem: Mutex::new(CatalogFile::default()),
            export_cache: Mutex::new(None),
            grants: grants::Store::open(dir),
            monitor: monitor::Store::open(dir),
            mirrors: Default::default(),
        }
    }

    pub(crate) fn set_declared(&self, catalog: Option<Arc<CatalogFile>>) {
        let _guard = self.mem.lock();
        self.declared.store(catalog);
    }

    pub(crate) fn live_catalog(&self) -> Option<Arc<CatalogFile>> {
        self.declared.load_full()
    }

    fn configured_catalog(&self) -> Option<Arc<CatalogFile>> {
        crate::reload::request_catalog(self).unwrap_or_else(|| self.live_catalog())
    }

    fn load(&self, mem: &CatalogFile) -> Result<CatalogFile> {
        match self.configured_catalog() {
            Some(c) => Ok((*c).clone()),
            None => self.load_runtime(mem),
        }
    }

    fn load_runtime(&self, mem: &CatalogFile) -> Result<CatalogFile> {
        let Some(path) = &self.path else {
            return Ok(mem.clone());
        };
        Self::load_file(path)
    }

    fn load_file(path: &Path) -> Result<CatalogFile> {
        let file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(CatalogFile::default());
            }
            Err(e) => return Err(Error::Unreadable(format!("{}: {e}", path.display()))),
        };
        Self::read_file(path, file)
    }

    fn read_file(path: &Path, file: std::fs::File) -> Result<CatalogFile> {
        // read at most one byte past the limit, so an oversized file is refused without
        // reading it whole
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(
            &mut std::io::Read::take(file, MAX_FILE_BYTES as u64 + 1),
            &mut bytes,
        )
        .map_err(|e| Error::Unreadable(format!("{}: {e}", path.display())))?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(Error::Unreadable(format!(
                "{} is larger than the {MAX_FILE_BYTES} bytes a catalog may take",
                path.display()
            )));
        }
        let raw: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| Error::Unreadable(format!("{}: {e}", path.display())))?;
        Self::decode(path, raw)
    }

    /// Apply the catalog's format gates and invariants to a declaration.
    pub fn configured(mut raw: serde_json::Value) -> anyhow::Result<Arc<CatalogFile>> {
        use anyhow::ensure;
        // Check the raw values before decoding. Neither parser errors nor
        // effective configuration output may echo URL credentials.
        fn url(value: &serde_json::Value, field: &str) -> anyhow::Result<()> {
            let raw = value.as_str().unwrap_or_default();
            ensure!(
                load::Location::parse(raw).is_ok() && !raw.contains('?'),
                "invalid configured {field} URL"
            );
            Ok(())
        }
        fn metadata_url(record: &serde_json::Value, field: &str) -> anyhow::Result<()> {
            if !record[field].is_null() {
                url(&record[field], field)?;
            }
            Ok(())
        }
        let known = |v: &serde_json::Value, fields: &[&str], extra: &[&str]| {
            v.as_object().is_some_and(|m| {
                m.keys()
                    .all(|k| fields.contains(&k.as_str()) || extra.contains(&k.as_str()))
            })
        };
        ensure!(
            known(&raw, &["format", "resources", "registries"], &[]),
            "invalid sources document"
        );
        ensure!(
            serde_json::to_vec(&raw)?.len() <= MAX_FILE_BYTES,
            "oversized sources document"
        );
        let registries: BTreeMap<String, harvest::Registry> = raw
            .as_object_mut()
            .and_then(|m| m.remove("registries"))
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| anyhow::anyhow!("invalid source registry declaration"))?
            .unwrap_or_default();
        for (name, registry) in &registries {
            ensure!(valid_id(name), "invalid registry name");
            registry.validate(name)?;
        }
        for record in raw["resources"].as_array().into_iter().flatten() {
            ensure!(
                known(
                    record,
                    http::RESOURCE_MEMBERS,
                    &["id", "created", "modified", "versions", "acceptance"]
                ),
                "unknown resource field"
            );
            metadata_url(record, "homepage")?;
            metadata_url(record, "licenseUrl")?;
            for version in record["versions"].as_array().into_iter().flatten() {
                ensure!(
                    known(version, http::VERSION_MEMBERS, &["added", "retired"]),
                    "unknown resource version field"
                );
                metadata_url(version, "licenseUrl")?;
                for distribution in version["distributions"].as_array().into_iter().flatten() {
                    url(&distribution["url"], "distribution")?;
                }
            }
        }
        let mut catalog =
            Self::decode(Path::new(FILE), raw).map_err(|e| anyhow::anyhow!("{}", message(&e)))?;
        catalog.registries = registries;
        Ok(Arc::new(catalog))
    }

    fn decode(path: &Path, mut raw: serde_json::Value) -> Result<CatalogFile> {
        let found = sparkles::formats::check_settings(FILE, &raw)
            .map_err(|e| Error::Unreadable(format!("{}: {e}", path.display())))?;
        if found < 4 && raw_has_retired(&raw) {
            return Err(Error::Unreadable(format!(
                "{}: a retired version requires format 4",
                path.display()
            )));
        }
        if found < 3
            && raw["resources"].as_array().is_some_and(|resources| {
                resources
                    .iter()
                    .any(|resource| resource.get("iriPolicy").is_some())
            })
        {
            return Err(Error::Unreadable(format!(
                "{}: iriPolicy requires format 3",
                path.display()
            )));
        }
        if found == 1 && raw_has_format_2_members(&raw) {
            return Err(Error::Unreadable(format!(
                "{}: versionIri and snapshot require format 2",
                path.display()
            )));
        }
        if let Some(o) = raw.as_object_mut() {
            o.remove("format");
        }
        let c: CatalogFile = serde_json::from_value(raw)
            .map_err(|e| Error::Unreadable(format!("{}: {e}", path.display())))?;
        if found == 1 && uses_format_2(&c) {
            return Err(Error::Unreadable(format!(
                "{}: versionIri and snapshot require format 2",
                path.display()
            )));
        }
        check(&c).map_err(|e| Error::Unreadable(format!("{}: {}", path.display(), message(&e))))?;
        Ok(c)
    }

    /// Read the catalog.
    pub fn read(&self) -> Result<CatalogFile> {
        let mem = self.mem.lock();
        self.load(&mem)
    }

    #[doc(hidden)]
    pub fn read_for_export(&self) -> Result<Arc<CatalogFile>> {
        if let Some(c) = self.configured_catalog() {
            return Ok(c);
        }
        static EMPTY: LazyLock<Arc<CatalogFile>> = LazyLock::new(Arc::default);
        let Some(path) = &self.path else {
            let mem = self.mem.lock();
            return if mem.resources.is_empty() {
                Ok(EMPTY.clone())
            } else {
                Ok(Arc::new(mem.clone()))
            };
        };
        let mut cache = self.export_cache.lock();
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *cache = None;
                return Ok(EMPTY.clone());
            }
            Err(e) => return Err(Error::Unreadable(format!("{}: {e}", path.display()))),
        };
        if let Some((previous, catalog)) = &*cache
            && same_catalog_file(previous, &metadata)
        {
            return Ok(catalog.clone());
        }
        let catalog = Arc::new(Self::load_file(path)?);
        *cache = Some((metadata, catalog.clone()));
        Ok(catalog)
    }

    /// Change the catalog: `f` changes a copy, which is checked whole and written.
    pub fn update<T>(&self, f: impl FnOnce(&mut CatalogFile) -> Result<T>) -> Result<T> {
        self.update_after(f, || Ok(()))
    }

    /// [`update`](Self::update) that runs `prepare` right before the write, once the
    /// change is known to be valid.
    fn update_after<T>(
        &self,
        f: impl FnOnce(&mut CatalogFile) -> Result<T>,
        prepare: impl FnOnce() -> Result<()>,
    ) -> Result<T> {
        let mut mem = self.mem.lock();
        self.changeable()?;
        let mut c = self.load_runtime(&mem)?;
        let out = f(&mut c)?;
        c.resources.sort_by(|a, b| a.id.cmp(&b.id));
        check(&c)?;
        let retired = |r: &Resource| r.versions.iter().any(|v| v.retired.is_some());
        let format = if c.resources.iter().any(retired) {
            4
        } else if c.resources.iter().any(|r| r.input.iri_policy.is_some()) {
            3
        } else if uses_format_2(&c) {
            2
        } else {
            1
        };
        let bytes = sparkles::formats::settings_to_vec_at(FILE, &c, format)
            .map_err(|e| Error::Io(e.to_string()))?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(Error::Limit(format!(
                "the catalog would take {} bytes, more than the {MAX_FILE_BYTES} allowed",
                bytes.len()
            )));
        }
        prepare()?;
        match &self.path {
            Some(path) => sparkles::fsutil::write_atomic(path, &bytes)
                .map_err(|e| Error::Io(format!("writing {}: {e}", path.display())))?,
            None => *mem = c,
        }
        Ok(out)
    }

    /// Refuse a change of a catalog that the configuration declares.
    fn changeable(&self) -> Result<()> {
        if self.declared.load().is_some() || self.configured_catalog().is_some() {
            return Err(Error::Conflict(
                "locked-by-config",
                "sources are declared in the server configuration".into(),
            ));
        }
        Ok(())
    }

    /// The catalog's writes as the caller of `view` may make them.
    pub fn acting(&self, view: grants::View) -> Acting<'_> {
        Acting { store: self, view }
    }

    /// The catalog's writes without a limit, for the server's own work.
    pub fn admin(&self) -> Acting<'_> {
        self.acting(grants::View::admin())
    }

    /// The data directory, which a server in memory does not have.
    fn data_dir(&self) -> Option<&Path> {
        self.path.as_deref().and_then(Path::parent)
    }
}

/// The writes of one caller. A resource that is hidden from the caller answers as one
/// that does not exist, and no message names or counts it.
pub struct Acting<'a> {
    store: &'a Resources,
    view: grants::View,
}

impl Acting<'_> {
    /// [`Resources::update`] over the resources that the caller sees. The others are put
    /// back before the whole catalog is checked.
    fn update<T>(&self, f: impl FnOnce(&mut CatalogFile) -> Result<T>) -> Result<T> {
        self.update_after(f, || Ok(()))
    }

    /// [`Resources::update_after`] over the resources that the caller sees.
    fn update_after<T>(
        &self,
        f: impl FnOnce(&mut CatalogFile) -> Result<T>,
        prepare: impl FnOnce() -> Result<()>,
    ) -> Result<T> {
        if self.view.is_admin() {
            return self.store.update_after(f, prepare);
        }
        let mut limited = false;
        self.store
            .update_after(
                |c| {
                    let (seen, hidden): (Vec<_>, Vec<_>) = std::mem::take(&mut c.resources)
                        .into_iter()
                        .partition(|r| self.view.sees(&r.id));
                    c.resources = seen;
                    let out = f(c)?;
                    let visible = check(c);
                    c.resources.extend(hidden);
                    check(c).map_err(|e| self.view.veil(e, visible))?;
                    limited = true;
                    Ok(out)
                },
                prepare,
            )
            // past `f`, a limit can only be the size of the whole file
            .map_err(|e| match e {
                Error::Limit(_) if limited => grants::full(),
                e => e,
            })
    }

    /// Add a resource, with any initial versions, which may reference each other in
    /// order.
    pub fn create(
        &self,
        id: &str,
        input: ResourceInput,
        versions: Vec<VersionInput>,
        by: &str,
    ) -> Result<Resource> {
        if !valid_id(id) {
            return Err(invalid(format!(
                "{id:?} is not a resource id (1 to 64 letters, digits, '.', '_' and '-', starting with a letter or digit)"
            )));
        }
        self.view.creates(id)?;
        check_input(&input)?;
        self.view.names_datasets(None, &input)?;
        for v in &versions {
            self.view.registers(self.store.data_dir(), v)?;
        }
        let added = |c: &mut CatalogFile| {
            if find(c, id).is_some() {
                return Err(Error::Conflict(
                    "resource-exists",
                    format!("the resource {id} exists"),
                ));
            }
            let stamp = Stamp::now(by);
            c.resources.push(Resource {
                id: id.to_string(),
                input,
                acceptance: None,
                versions: Vec::new(),
                created: stamp.clone(),
                modified: stamp.clone(),
            });
            for v in versions {
                add_version(c, id, v, &stamp)?;
            }
            Ok(find(c, id).cloned().expect("just added"))
        };
        self.store
            .monitor
            .creating(id, |begin| self.update_after(added, begin))
    }

    /// Replace a resource's descriptive members. A change of its licence withdraws the
    /// acceptance of its terms.
    pub fn replace(
        &self,
        id: &str,
        mut input: ResourceInput,
        if_match: Option<&str>,
        by: &str,
    ) -> Result<Resource> {
        self.view.changes(id)?;
        check_input(&input)?;
        self.update(|c| {
            let r = find_mut(c, id)?;
            check_match(r, if_match)?;
            if r.input.kind != input.kind {
                return Err(invalid(format!(
                    "{id} is a {}; a resource keeps its kind",
                    r.input.kind.as_str()
                )));
            }
            self.view.keep_unseen(&r.input, &mut input);
            self.view.names_datasets(Some(&r.input), &input)?;
            let before = r.licences();
            r.input = input;
            if r.licences() != before {
                r.acceptance = None;
            }
            r.modified = Stamp::now(by);
            Ok(r.clone())
        })
    }

    /// Remove a resource that no other resource references.
    pub fn delete(&self, id: &str, if_match: Option<&str>) -> Result<()> {
        self.view.changes(id)?;
        self.update(|c| {
            let r = find(c, id).ok_or_else(|| no_such(id))?;
            check_match(r, if_match)?;
            let refs = references(c, id, None);
            if !refs.is_empty() {
                return Err(Error::Conflict(
                    "resource-in-use",
                    format!("{id} is referenced by {}", refs.join(", ")),
                ));
            }
            c.resources.retain(|r| r.id != id);
            Ok(())
        })?;
        self.store.monitor.forget(self.store, id);
        Ok(())
    }

    /// Record the digests and sizes of files that had none, which is the one change that a
    /// version takes. It applies only while the version still lists these files without a
    /// digest, so a digest is never replaced. `prepare` runs right before the write, once
    /// the catalog is locked and the change is valid, and its error leaves the catalog as
    /// it was.
    pub(crate) fn pin(
        &self,
        pin: &Pin,
        found: &[Distribution],
        by: &str,
        prepare: impl FnOnce() -> Result<()>,
    ) -> Result<Resource> {
        self.view.changes(&pin.resource)?;
        let record = |c: &mut CatalogFile| {
            let r = find_mut(c, &pin.resource)?;
            let v = r
                .versions
                .iter_mut()
                .find(|v| v.input.version == pin.version)
                .ok_or_else(|| no_such_version(&pin.resource, &pin.version))?;
            if v.retired.is_some() {
                return Err(Error::Conflict(
                    "version-retired",
                    format!("{} {} is retired", pin.resource, pin.version),
                ));
            }
            for file in found {
                let unpinned = |d: &&mut Distribution| {
                    d.url == file.url
                        && d.media_type == file.media_type
                        && d.sha256.is_none()
                        && d.byte_size.is_none_or(|n| Some(n) == file.byte_size)
                };
                let d = v
                    .input
                    .distributions
                    .iter_mut()
                    .find(unpinned)
                    .ok_or_else(|| {
                        Error::Conflict(
                            "version-changed",
                            format!(
                                "{} {} changed during the download",
                                pin.resource, pin.version
                            ),
                        )
                    })?;
                d.byte_size = file.byte_size;
                d.sha256.clone_from(&file.sha256);
            }
            r.modified = Stamp::now(by);
            Ok(r.clone())
        };
        self.update_after(record, prepare)
    }

    /// Add a version to a resource.
    pub fn add_version(&self, id: &str, v: VersionInput, by: &str) -> Result<Resource> {
        self.view.changes(id)?;
        self.view.registers(self.store.data_dir(), &v)?;
        self.update(|c| {
            add_version(c, id, v, &Stamp::now(by))?;
            Ok(find(c, id).cloned().expect("exists"))
        })
    }

    /// Add a version unless the resource changed since `seen` was read, which is `None`.
    fn add_version_to(&self, seen: &Resource, v: VersionInput, by: &str) -> Result<Option<()>> {
        self.view.changes(&seen.id)?;
        self.view.registers(self.store.data_dir(), &v)?;
        let mut same = true;
        let added = self.update(|c| {
            same = find(c, &seen.id) == Some(seen);
            if !same {
                return Err(Error::Conflict("resource-changed", String::new()));
            }
            add_version(c, &seen.id, v, &Stamp::now(by))
        });
        if same { added.map(Some) } else { Ok(None) }
    }

    /// Keep a version and its provenance, and refuse new loads of it. Retiring it again
    /// changes nothing.
    pub fn retire(&self, id: &str, version: &str, by: &str) -> Result<Resource> {
        self.view.changes(id)?;
        self.update(|c| {
            let r = find_mut(c, id)?;
            let v = r
                .versions
                .iter_mut()
                .find(|v| v.input.version == version)
                .ok_or_else(|| no_such_version(id, version))?;
            if v.retired.is_none() {
                let now = Stamp::now(by);
                v.retired = Some(now.clone());
                r.modified = now;
            }
            Ok(r.clone())
        })
    }

    /// Remove a version that nothing references.
    pub fn delete_version(&self, id: &str, version: &str, by: &str) -> Result<()> {
        self.view.changes(id)?;
        self.update(|c| {
            let r = find(c, id).ok_or_else(|| no_such(id))?;
            if r.version(version).is_none() {
                return Err(no_such_version(id, version));
            }
            let refs = references(c, id, Some(version));
            if !refs.is_empty() {
                return Err(Error::Conflict(
                    "resource-in-use",
                    format!("{id} {version} is referenced by {}", refs.join(", ")),
                ));
            }
            let r = find_mut(c, id)?;
            r.versions.retain(|v| v.input.version != version);
            r.modified = Stamp::now(by);
            Ok(())
        })
    }

    /// Record an administrator's acceptance of a resource's restricted terms.
    pub fn accept(&self, id: &str, by: &str) -> Result<Resource> {
        self.terms(id)?;
        self.update(|c| {
            let r = find_mut(c, id)?;
            if !r.restricted() {
                return Err(Error::Conflict(
                    "not-restricted",
                    format!("{id} has no restricted terms to accept"),
                ));
            }
            let s = Stamp::now(by);
            r.acceptance = Some(Acceptance {
                by: s.by,
                at: s.at,
                licenses: r.licences(),
            });
            r.modified = Stamp::now(by);
            Ok(r.clone())
        })
    }

    /// Withdraw the acceptance of a resource's terms.
    pub fn withdraw(&self, id: &str, by: &str) -> Result<Resource> {
        self.terms(id)?;
        self.update(|c| {
            let r = find_mut(c, id)?;
            if r.acceptance.take().is_some() {
                r.modified = Stamp::now(by);
            }
            Ok(r.clone())
        })
    }

    /// Restricted terms are accepted for the server, so a catalog grant is not enough.
    fn terms(&self, id: &str) -> Result<()> {
        self.view.reads(id)?;
        if self.view.is_admin() {
            Ok(())
        } else {
            Err(Error::Forbidden(
                "accepting or withdrawing restricted terms needs server admin".into(),
            ))
        }
    }
}

pub fn no_such_version(id: &str, version: &str) -> Error {
    Error::NotFound("no-such-version", format!("{id} has no version {version}"))
}

fn add_version(c: &mut CatalogFile, id: &str, mut v: VersionInput, now: &Stamp) -> Result<()> {
    let kind = find(c, id).ok_or_else(|| no_such(id))?.input.kind;
    for d in &v.distributions {
        if let Some((scheme, _)) = d.url.split_once(':')
            && matches!(
                scheme.to_ascii_lowercase().as_str(),
                "file" | "s3" | "http" | "https"
            )
        {
            load::Location::parse(&d.url)?;
        }
    }
    check_version(kind, &v)?;
    normalize_version(&mut v);
    let r = find(c, id).expect("exists");
    if r.version(&v.version).is_some() {
        return Err(Error::Conflict(
            "version-exists",
            format!(
                "{id} has the version {}; a version does not change once it is added",
                v.version
            ),
        ));
    }
    if r.versions.len() >= MAX_VERSIONS {
        return Err(Error::Limit(format!(
            "{id} has {MAX_VERSIONS} versions, the most allowed"
        )));
    }
    for p in v
        .imports
        .iter()
        .chain(v.graphs.iter().flat_map(|g| g.sources.iter()))
    {
        let t = find(c, &p.resource).ok_or_else(|| no_such(&p.resource))?;
        if t.version(&p.version).is_none() {
            return Err(no_such_version(&p.resource, &p.version));
        }
    }
    let r = find_mut(c, id)?;
    r.versions.push(Version {
        input: v,
        added: now.clone(),
        retired: None,
    });
    r.modified = now.clone();
    Ok(())
}

/// The message of an error, for a report.
pub fn message(e: &Error) -> String {
    match e {
        Error::Unreadable(m)
        | Error::StateUnreadable(m)
        | Error::NotFound(_, m)
        | Error::Invalid(m)
        | Error::Conflict(_, m)
        | Error::Precondition(m)
        | Error::Limit(m)
        | Error::Io(m)
        | Error::Forbidden(m) => m.clone(),
    }
}

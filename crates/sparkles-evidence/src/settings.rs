//! Pure C19 evidence settings data. This module does not admit a profile, choose
//! an authoritative configuration revision or grant managed graph ownership.

use super::{ClaimKind, Sha256Digest};
use crate::{Budget, BudgetKind, ControlCheck, Error, Result};
use serde::{Deserialize, Deserializer, Serialize, de};
use sparkles_io::nesting;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

/// The current required-manifest graph bound. Other owners share the same capacity;
/// only the admission factory can determine the remaining dataset capacity.
pub const MAX_SETTINGS_GRAPHS: usize = 1024;
pub const MAX_SETTINGS_GRAPH_IRI_BYTES: usize = 4096;
pub const MAX_SETTINGS_BYTES: usize = 16 * 1024 * 1024;
/// The most named review policies one settings object declares.
pub const MAX_POLICIES: usize = 64;
/// The longest policy name, in bytes of `[a-z0-9-]`.
pub const MAX_POLICY_NAME_BYTES: usize = 64;
/// The most scope predicates one policy requires.
pub const MAX_POLICY_SCOPE: usize = 64;

// One decoded UTF-8 byte takes at most six raw JSON bytes (\u00xx).
// Surrogate pairs take twelve raw bytes for four decoded bytes. This therefore
// preserves every supported IRI while bounding Serde scratch before any visitor.
const MAX_RAW_STRING_BYTES: usize = 6 * MAX_SETTINGS_GRAPH_IRI_BYTES;

/// Complete effective settings of the evidence profile, as `evidence.json` holds them.
/// Unknown fields are refused even while disabled. The roles added after the first
/// two default to empty, so an object that names only `sourceRecords` and `proposals`
/// still reads. Canonical bytes always name every field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub format: u32,
    pub profile: u32,
    pub enabled: bool,
    /// Graphs of source revisions, renditions and passages.
    #[serde(deserialize_with = "graphs")]
    pub source_records: Vec<String>,
    /// Graphs of claim occurrences, evidence references and evidence links.
    #[serde(deserialize_with = "graphs")]
    pub proposals: Vec<String>,
    /// Graphs of review decisions.
    #[serde(default, deserialize_with = "graphs")]
    pub decisions: Vec<String>,
    /// Graphs of acceptance supports, which own projected triples.
    #[serde(default, deserialize_with = "graphs")]
    pub supports: Vec<String>,
    /// Graphs of identity proposals and resolution maps.
    #[serde(default, deserialize_with = "graphs")]
    pub identity: Vec<String>,
    /// Dedicated graphs of accepted projections. A projection graph has no other role.
    #[serde(default, deserialize_with = "graphs")]
    pub projections: Vec<String>,
    /// Named review policies of claims and assessments.
    #[serde(default, deserialize_with = "policies")]
    pub policies: BTreeMap<String, Policy>,
    /// Named matching policies of identity proposals. Their names share one namespace
    /// and one bound with `policies`.
    #[serde(default, deserialize_with = "policies")]
    pub matching_policies: BTreeMap<String, MatchingPolicy>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            format: 1,
            profile: 1,
            enabled: false,
            source_records: Vec::new(),
            proposals: Vec::new(),
            decisions: Vec::new(),
            supports: Vec::new(),
            identity: Vec::new(),
            projections: Vec::new(),
            policies: BTreeMap::new(),
            matching_policies: BTreeMap::new(),
        }
    }
}

/// What a projection does with two admitted positive claims that a policy records as
/// conflicting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictMode {
    /// Refuse the admission that would make the projection inconsistent.
    Refuse,
    /// Admit both, in a projection labelled as holding recorded conflicts.
    AdmitLabelled,
}

impl ConflictMode {
    fn as_str(self) -> &'static str {
        match self {
            ConflictMode::Refuse => "refuse",
            ConflictMode::AdmitLabelled => "admitLabelled",
        }
    }
}

/// One named review policy. A review request names the policy and its `version`, and a
/// changed version refuses a stale request. The policy admits positive claims of its
/// kinds only. Negative and uncertain claims never enter a projection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    /// Raised by the administrator whenever the policy's meaning changes.
    pub version: u32,
    /// The claim kinds the policy can admit.
    pub admitted_kinds: Vec<ClaimKind>,
    /// Scope predicates an admitted claim must carry. Empty requires none.
    #[serde(default, deserialize_with = "graphs")]
    pub required_scope: Vec<String>,
    pub conflicts: ConflictMode,
    /// The evidence boundary: the source-record and proposal graphs whose records the
    /// policy's reviews may use. The projection is built inside this boundary.
    #[serde(deserialize_with = "graphs")]
    pub boundary: Vec<String>,
    /// The decisions graph the policy's reviews append to.
    pub decisions: String,
    /// The supports graph that owns the policy's projected triples.
    pub supports: String,
    /// The projection graph the policy writes. Each projection graph has one policy.
    pub output: String,
}

/// One named matching policy. A review of identity proposals names the policy and its
/// `version`, as a claim review does. The policy's accepted `possibleMatch` proposals
/// form clusters of entities, and its output graph holds the current resolution map.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MatchingPolicy {
    /// Raised by the administrator whenever the policy's meaning changes.
    pub version: u32,
    /// The identity, source-record and proposal graphs whose records the policy's
    /// reviews may use. It holds at least one identity graph, where the proposals are.
    #[serde(deserialize_with = "graphs")]
    pub boundary: Vec<String>,
    /// The decisions graph the policy's reviews append to.
    pub decisions: String,
    /// The identity graph that holds the policy's resolution map revisions.
    pub maps: String,
    /// The projection graph that holds the current resolution map. Each projection graph
    /// has one policy of either kind.
    pub output: String,
}

fn kind_name(kind: ClaimKind) -> &'static str {
    match kind {
        ClaimKind::Reported => "reported",
        ClaimKind::Observation => "observation",
        ClaimKind::Hypothesis => "hypothesis",
        ClaimKind::Preference => "preference",
    }
}

fn policy_name(name: &str) -> std::result::Result<(), &'static str> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_POLICY_NAME_BYTES {
        return Err("a policy name has 1 to 64 bytes");
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        || bytes[0] == b'-'
    {
        return Err("a policy name uses a-z, 0-9 and '-' and starts with a letter or digit");
    }
    Ok(())
}

/// Canonical settings data, never an authenticated configuration or owner token.
/// Private fields keep the exact bytes, JSON value and digest consistent.
#[derive(Clone, Debug)]
pub struct CanonicalSettings {
    value: serde_json::Value,
    bytes: Vec<u8>,
    digest: Sha256Digest,
}

impl CanonicalSettings {
    pub fn value(&self) -> &serde_json::Value {
        &self.value
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn digest(&self) -> Sha256Digest {
        self.digest
    }
}

/// Borrowed view of [`Settings`] fields so host crates can validate, canonicalize, and
/// plan without cloning.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct SettingsRef<'a> {
    pub format: u32,
    pub profile: u32,
    pub enabled: bool,
    pub source_records: &'a [String],
    pub proposals: &'a [String],
    pub decisions: &'a [String],
    pub supports: &'a [String],
    pub identity: &'a [String],
    pub projections: &'a [String],
    pub policies: &'a BTreeMap<String, Policy>,
    pub matching_policies: &'a BTreeMap<String, MatchingPolicy>,
}

impl Settings {
    #[doc(hidden)]
    pub fn as_ref(&self) -> SettingsRef<'_> {
        SettingsRef {
            format: self.format,
            profile: self.profile,
            enabled: self.enabled,
            source_records: &self.source_records,
            proposals: &self.proposals,
            decisions: &self.decisions,
            supports: &self.supports,
            identity: &self.identity,
            projections: &self.projections,
            policies: &self.policies,
            matching_policies: &self.matching_policies,
        }
    }

    /// Decode a complete effective object with a version preflight, preserving
    /// duplicate-field refusal rather than first collapsing it into a JSON map.
    pub fn from_slice(bytes: &[u8], control: &dyn ControlCheck) -> Result<Self> {
        control.check()?;
        input_bound(bytes.len())?;
        let mut scanner = nesting::Scanner::new(nesting::Syntax::Json, nesting::MAX_ELEMENTS);
        let mut strings = StringBounds::default();
        for chunk in bytes.chunks(64 * 1024) {
            control.check()?;
            scanner
                .feed(chunk)
                .map_err(|_| Error::invalid("evidence settings exceed the JSON nesting bound"))?;
            strings.feed(chunk)?;
        }
        #[derive(Deserialize)]
        struct Header {
            format: u32,
            profile: u32,
        }
        let header: Header = serde_json::from_slice(bytes).map_err(|error| {
            Error::invalid(format!("invalid evidence settings header: {error}"))
        })?;
        versions(header.format, header.profile)?;
        control.check()?;
        let settings: Self = serde_json::from_slice(bytes)
            .map_err(|error| Error::invalid(format!("invalid evidence settings: {error}")))?;
        settings.validate(control)?;
        Ok(settings)
    }

    /// Validate syntax, roles and policies. Collision with another owner, branch
    /// origins, caller grants and admission are deliberately not proved here.
    pub fn validate(&self, control: &dyn ControlCheck) -> Result<()> {
        self.as_ref().validate(control)
    }

    /// Every graph of every role, sorted and without duplicates: the graphs the
    /// profile manages while it is enabled.
    pub fn managed_graphs(&self) -> Vec<String> {
        self.as_ref().managed_graphs()
    }

    /// Version 1 uses sorted graph sets and lexically ordered JSON object keys.
    /// Every field is explicit, including disabled/empty settings. IRI lexical
    /// values are preserved; cross-role overlap does not duplicate ownership.
    pub fn canonical(&self, control: &dyn ControlCheck) -> Result<CanonicalSettings> {
        self.as_ref().canonical(control)
    }
}

impl SettingsRef<'_> {
    pub fn validate(&self, control: &dyn ControlCheck) -> Result<()> {
        control.check()?;
        versions(self.format, self.profile)?;
        if self.enabled && (self.source_records.is_empty() || self.proposals.is_empty()) {
            return Err(Error::invalid(
                "enabled evidence needs sourceRecords and proposals graphs",
            ));
        }
        let mut unique = BTreeSet::new();
        for (role, graphs) in self.roles() {
            if graphs.len() > MAX_SETTINGS_GRAPHS {
                return Err(Error::invalid(format!(
                    "{role} exceeds the managed graph count bound"
                )));
            }
            let mut seen = BTreeSet::new();
            for graph in graphs {
                control.check()?;
                graph_iri(graph).map_err(|message| Error::invalid(format!("{role}: {message}")))?;
                if !seen.insert(graph.as_str()) {
                    return Err(Error::invalid(format!("{role} contains a duplicate graph")));
                }
                unique.insert(graph.as_str());
                if unique.len() > MAX_SETTINGS_GRAPHS {
                    return Err(Error::invalid(
                        "evidence settings exceed the unique managed graph bound",
                    ));
                }
            }
        }
        let projections: BTreeSet<&str> = self.projections.iter().map(String::as_str).collect();
        for (role, graphs) in self.roles() {
            if role == "projections" {
                continue;
            }
            if let Some(graph) = graphs.iter().find(|g| projections.contains(g.as_str())) {
                return Err(Error::invalid(format!(
                    "projections: <{graph}> also has the role {role}; a projection graph is dedicated"
                )));
            }
        }
        if self.policies.len() > MAX_POLICIES {
            return Err(Error::invalid(format!(
                "more than {MAX_POLICIES} review policies"
            )));
        }
        let boundary: BTreeSet<&str> = self
            .source_records
            .iter()
            .chain(self.proposals)
            .map(String::as_str)
            .collect();
        let mut outputs = BTreeMap::new();
        for (name, policy) in self.policies {
            control.check()?;
            let invalid = |message: String| Error::invalid(format!("policies.{name}: {message}"));
            policy_name(name).map_err(|m| invalid(m.to_string()))?;
            if policy.version == 0 {
                return Err(invalid("version starts at 1".into()));
            }
            if policy.admitted_kinds.is_empty() {
                return Err(invalid("admittedKinds names no claim kind".into()));
            }
            let mut kinds = BTreeSet::new();
            if !policy
                .admitted_kinds
                .iter()
                .all(|k| kinds.insert(kind_name(*k)))
            {
                return Err(invalid("admittedKinds names a kind twice".into()));
            }
            if policy.required_scope.len() > MAX_POLICY_SCOPE {
                return Err(invalid(format!(
                    "requiredScope names more than {MAX_POLICY_SCOPE} predicates"
                )));
            }
            let mut seen = BTreeSet::new();
            for predicate in &policy.required_scope {
                graph_iri(predicate)
                    .map_err(|_| invalid("requiredScope needs absolute IRIs".into()))?;
                if !seen.insert(predicate.as_str()) {
                    return Err(invalid("requiredScope names a predicate twice".into()));
                }
            }
            if policy.boundary.is_empty() {
                return Err(invalid("boundary names no graph".into()));
            }
            let mut seen = BTreeSet::new();
            for graph in &policy.boundary {
                if !seen.insert(graph.as_str()) {
                    return Err(invalid("boundary names a graph twice".into()));
                }
                if !boundary.contains(graph.as_str()) {
                    return Err(invalid(format!(
                        "boundary graph <{graph}> is not a sourceRecords or proposals graph"
                    )));
                }
            }
            for (field, graph, role) in [
                ("decisions", &policy.decisions, self.decisions),
                ("supports", &policy.supports, self.supports),
                ("output", &policy.output, self.projections),
            ] {
                graph_iri(graph).map_err(|m| invalid(format!("{field}: {m}")))?;
                if !role.contains(graph) {
                    let named = if field == "output" {
                        "projections"
                    } else {
                        field
                    };
                    return Err(invalid(format!(
                        "{field} graph <{graph}> is not one of the {named} graphs"
                    )));
                }
            }
            if let Some(other) = outputs.insert(policy.output.as_str(), name.as_str()) {
                return Err(invalid(format!(
                    "output graph <{}> is already the output of policy {other}",
                    policy.output
                )));
            }
        }
        if self.policies.len() + self.matching_policies.len() > MAX_POLICIES {
            return Err(Error::invalid(format!(
                "more than {MAX_POLICIES} review and matching policies"
            )));
        }
        let identity_boundary: BTreeSet<&str> = boundary
            .iter()
            .copied()
            .chain(self.identity.iter().map(String::as_str))
            .collect();
        for (name, policy) in self.matching_policies {
            control.check()?;
            let invalid =
                |message: String| Error::invalid(format!("matchingPolicies.{name}: {message}"));
            policy_name(name).map_err(|m| invalid(m.to_string()))?;
            if self.policies.contains_key(name) {
                return Err(invalid(
                    "a review policy has the same name; policy names are shared".into(),
                ));
            }
            if policy.version == 0 {
                return Err(invalid("version starts at 1".into()));
            }
            let mut seen = BTreeSet::new();
            for graph in &policy.boundary {
                if !seen.insert(graph.as_str()) {
                    return Err(invalid("boundary names a graph twice".into()));
                }
                if !identity_boundary.contains(graph.as_str()) {
                    return Err(invalid(format!(
                        "boundary graph <{graph}> is not an identity, sourceRecords or proposals graph"
                    )));
                }
            }
            if !policy.boundary.iter().any(|g| self.identity.contains(g)) {
                return Err(invalid("boundary names no identity graph".into()));
            }
            for (field, graph, role, named) in [
                ("decisions", &policy.decisions, self.decisions, "decisions"),
                ("maps", &policy.maps, self.identity, "identity"),
                ("output", &policy.output, self.projections, "projections"),
            ] {
                graph_iri(graph).map_err(|m| invalid(format!("{field}: {m}")))?;
                if !role.contains(graph) {
                    return Err(invalid(format!(
                        "{field} graph <{graph}> is not one of the {named} graphs"
                    )));
                }
            }
            if let Some(other) = outputs.insert(policy.output.as_str(), name.as_str()) {
                return Err(invalid(format!(
                    "output graph <{}> is already the output of policy {other}",
                    policy.output
                )));
            }
        }
        if let Some(graph) = self
            .projections
            .iter()
            .find(|g| !outputs.contains_key(g.as_str()))
        {
            return Err(Error::invalid(format!(
                "projections: <{graph}> is not the output of any policy"
            )));
        }
        control.check()
    }

    fn roles(&self) -> [(&'static str, &[String]); 6] {
        [
            ("sourceRecords", self.source_records),
            ("proposals", self.proposals),
            ("decisions", self.decisions),
            ("supports", self.supports),
            ("identity", self.identity),
            ("projections", self.projections),
        ]
    }

    pub fn managed_graphs(&self) -> Vec<String> {
        let all: BTreeSet<&str> = self
            .roles()
            .into_iter()
            .flat_map(|(_, graphs)| graphs.iter().map(String::as_str))
            .collect();
        all.into_iter().map(str::to_owned).collect()
    }

    pub fn canonical(&self, control: &dyn ControlCheck) -> Result<CanonicalSettings> {
        self.validate(control)?;
        fn sorted(graphs: &[String]) -> Vec<&str> {
            let mut out: Vec<_> = graphs.iter().map(String::as_str).collect();
            out.sort_unstable();
            out
        }
        // Wire-key declaration order is lexical even if serde_json later enables
        // insertion-ordered maps. A generic sorted-key envelope gets identical bytes.
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct PolicyBody<'a> {
            admitted_kinds: Vec<&'static str>,
            boundary: Vec<&'a str>,
            conflicts: &'static str,
            decisions: &'a str,
            output: &'a str,
            required_scope: Vec<&'a str>,
            supports: &'a str,
            version: u32,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct MatchingBody<'a> {
            boundary: Vec<&'a str>,
            decisions: &'a str,
            maps: &'a str,
            output: &'a str,
            version: u32,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body<'a> {
            decisions: Vec<&'a str>,
            enabled: bool,
            format: u32,
            identity: Vec<&'a str>,
            matching_policies: BTreeMap<&'a str, MatchingBody<'a>>,
            policies: BTreeMap<&'a str, PolicyBody<'a>>,
            profile: u32,
            projections: Vec<&'a str>,
            proposals: Vec<&'a str>,
            source_records: Vec<&'a str>,
            supports: Vec<&'a str>,
        }
        control.check()?;
        let policies = self
            .policies
            .iter()
            .map(|(name, p)| {
                let mut kinds: Vec<_> = p.admitted_kinds.iter().map(|k| kind_name(*k)).collect();
                kinds.sort_unstable();
                (
                    name.as_str(),
                    PolicyBody {
                        admitted_kinds: kinds,
                        boundary: sorted(&p.boundary),
                        conflicts: p.conflicts.as_str(),
                        decisions: &p.decisions,
                        output: &p.output,
                        required_scope: sorted(&p.required_scope),
                        supports: &p.supports,
                        version: p.version,
                    },
                )
            })
            .collect();
        let bytes = serde_json::to_vec(&Body {
            decisions: sorted(self.decisions),
            enabled: self.enabled,
            format: self.format,
            identity: sorted(self.identity),
            matching_policies: self
                .matching_policies
                .iter()
                .map(|(name, p)| {
                    (
                        name.as_str(),
                        MatchingBody {
                            boundary: sorted(&p.boundary),
                            decisions: &p.decisions,
                            maps: &p.maps,
                            output: &p.output,
                            version: p.version,
                        },
                    )
                })
                .collect(),
            policies,
            profile: self.profile,
            projections: sorted(self.projections),
            proposals: sorted(self.proposals),
            source_records: sorted(self.source_records),
            supports: sorted(self.supports),
        })
        .map_err(|error| Error::invalid(format!("cannot encode evidence settings: {error}")))?;
        input_bound(bytes.len())?;
        let digest = Sha256Digest::of_bytes(&bytes, control)?;
        let value = serde_json::from_slice(&bytes).map_err(|error| {
            Error::invalid(format!(
                "cannot decode canonical evidence settings: {error}"
            ))
        })?;
        control.check()?;
        Ok(CanonicalSettings {
            value,
            bytes,
            digest,
        })
    }
}

/// No decoding, allocation or semantic interpretation. Full JSON/Unicode and
/// duplicate-field validation still belongs to Serde after universal input bounds.
#[derive(Default)]
struct StringBounds {
    quoted: bool,
    escaped: bool,
    bytes: usize,
}

impl StringBounds {
    fn feed(&mut self, bytes: &[u8]) -> Result<()> {
        for byte in bytes {
            if !self.quoted {
                if *byte == b'"' {
                    self.quoted = true;
                    self.escaped = false;
                    self.bytes = 0;
                }
            } else if *byte == b'"' && !self.escaped {
                self.quoted = false;
            } else {
                self.bytes += 1;
                if self.bytes > MAX_RAW_STRING_BYTES {
                    return Err(Error::BudgetExceeded(Budget {
                        kind: BudgetKind::DecompressedBytes,
                        limit: MAX_RAW_STRING_BYTES as u64,
                        requested: self.bytes as u64,
                    }));
                }
                self.escaped = !self.escaped && *byte == b'\\';
            }
        }
        Ok(())
    }
}

fn versions(format: u32, profile: u32) -> Result<()> {
    if format != 1 || profile != 1 {
        return Err(Error::Unsupported(format!(
            "unsupported-profile: evidence settings format {format}, profile {profile}"
        )));
    }
    Ok(())
}

fn input_bound(bytes: usize) -> Result<()> {
    if bytes > MAX_SETTINGS_BYTES {
        return Err(Error::BudgetExceeded(Budget {
            kind: BudgetKind::DecompressedBytes,
            limit: MAX_SETTINGS_BYTES as u64,
            requested: bytes as u64,
        }));
    }
    Ok(())
}

fn graph_iri(graph: &str) -> std::result::Result<(), &'static str> {
    if graph.len() > MAX_SETTINGS_GRAPH_IRI_BYTES {
        return Err("graph IRI exceeds the required-manifest byte bound");
    }
    oxiri::Iri::parse(graph).map_err(|_| "graph requires an absolute IRI")?;
    Ok(())
}

#[doc(hidden)]
pub fn graphs<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<String>, D::Error> {
    struct Graph(String);
    impl<'de> Deserialize<'de> for Graph {
        fn deserialize<D: Deserializer<'de>>(
            deserializer: D,
        ) -> std::result::Result<Self, D::Error> {
            struct Iri;
            impl<'de> de::Visitor<'de> for Iri {
                type Value = Graph;
                fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                    formatter.write_str("an absolute graph IRI within the format byte bound")
                }
                fn visit_str<E: de::Error>(self, graph: &str) -> std::result::Result<Graph, E> {
                    graph_iri(graph).map_err(E::custom)?;
                    Ok(Graph(graph.to_owned()))
                }
            }
            deserializer.deserialize_str(Iri)
        }
    }
    struct Graphs;
    impl<'de> de::Visitor<'de> for Graphs {
        type Value = Vec<String>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a bounded array of absolute graph IRIs")
        }
        fn visit_seq<A: de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> std::result::Result<Vec<String>, A::Error> {
            let mut values = Vec::new();
            loop {
                if values.len() == MAX_SETTINGS_GRAPHS {
                    return if sequence.next_element::<de::IgnoredAny>()?.is_some() {
                        Err(de::Error::custom(
                            "graph role exceeds the managed graph count bound",
                        ))
                    } else {
                        Ok(values)
                    };
                }
                match sequence.next_element::<Graph>()? {
                    Some(Graph(graph)) => values.push(graph),
                    None => return Ok(values),
                }
            }
        }
    }
    deserializer.deserialize_seq(Graphs)
}

/// A bounded object of named policies that refuses a name given twice, which a plain
/// map would silently collapse.
#[doc(hidden)]
pub fn policies<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, T>, D::Error> {
    struct Policies<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Policies<T> {
        type Value = BTreeMap<String, T>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an object of at most 64 named review policies")
        }
        fn visit_map<A: de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut out = BTreeMap::new();
            while let Some(name) = map.next_key::<String>()? {
                if out.len() == MAX_POLICIES {
                    return Err(de::Error::custom(format!(
                        "more than {MAX_POLICIES} review policies"
                    )));
                }
                policy_name(&name).map_err(de::Error::custom)?;
                if out.contains_key(&name) {
                    return Err(de::Error::custom(format!("policy {name} is defined twice")));
                }
                let policy = map.next_value::<T>()?;
                out.insert(name, policy);
            }
            Ok(out)
        }
    }
    deserializer.deserialize_map(Policies(std::marker::PhantomData))
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;

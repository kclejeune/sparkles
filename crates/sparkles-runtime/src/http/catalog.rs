//! HTTP v1 bindings and their shared action policies. The wire description and
//! authorization use the same method index, including explicit wildcard methods.
use crate::auth::{Endpoint, Level, Need, ServerPerm};
use axum::http::{Method, Uri};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::LazyLock,
};

pub const SETTINGS: &str = "/api/v1/datasets/{ds}/settings/{kind}";
const PREFIX: &str = "/api/v1/datasets/{ds}/settings/";

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub bindings: Vec<Binding>,
    pub actions: BTreeMap<String, Action>,
    pub dataset_settings: BTreeMap<String, Setting>,
    pub resolvers: BTreeMap<Resolver, Vec<Case>>,
}
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Setting {
    pub feature_gate: String,
    pub discoverable: bool,
    pub layered: bool,
    pub methods: BTreeMap<String, String>,
    pub wire: Value,
}
#[derive(Deserialize, Debug, PartialEq, Eq)]
pub enum Admission {
    Standard,
    Stream,
}
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Binding {
    pub binding_id: String,
    pub method: String,
    pub template: String,
    pub action_id: String,
    pub operation_id: Option<String>,
    pub source: Option<String>,
    pub openapi_path: Option<String>,
    pub feature_gate: String,
    pub family: String,
    pub tier: String,
    pub representation: Option<Value>,
    pub media: Value,
    pub rate: Option<crate::ratelimit::Class>,
    pub admission: Admission,
    pub csrf: bool,
    pub origin: bool,
}
#[derive(Deserialize, Debug, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "kebab-case")]
pub enum Rule {
    Allow,
    Deny,
    ByCase,
    OptInPreview,
    OptInPreviewOnly,
    RoleTransition,
}
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BranchSelector {
    #[serde(rename = "main")]
    Main,
    #[serde(rename = "named-or-body")]
    NamedOrBody,
    #[serde(rename = "non-main-query")]
    NonMainQuery,
    #[serde(rename = "none")]
    None,
    #[serde(rename = "per-kind")]
    PerKind,
    #[serde(rename = "query")]
    Query,
    #[serde(rename = "query+body+session")]
    QueryBodySession,
    #[serde(rename = "query-read-main-owner")]
    QueryReadMainOwner,
    #[serde(rename = "query-read-main-write")]
    QueryReadMainWrite,
    #[serde(rename = "record-or-body")]
    RecordOrBody,
    #[serde(rename = "target-query")]
    TargetQuery,
    #[serde(rename = "visible-branches")]
    VisibleBranches,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RestoreLease {
    #[serde(rename = "by-case")]
    ByCase,
    #[serde(rename = "destination-reservation")]
    DestinationReservation,
    #[serde(rename = "exclusive")]
    Exclusive,
    #[serde(rename = "none")]
    None,
    #[serde(rename = "probe")]
    Probe,
    #[serde(rename = "resolved-datasets")]
    ResolvedDatasets,
    #[serde(rename = "shared")]
    Shared,
    #[serde(rename = "shared-after-resolution")]
    SharedAfterResolution,
    #[serde(rename = "shared-after-signature")]
    SharedAfterSignature,
    #[serde(rename = "source-shared+destination-reservation")]
    SourceSharedDestinationReservation,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Effect {
    #[serde(rename = "auth")]
    Auth,
    #[serde(rename = "config(dataset.aggregate-errors)")]
    ConfigDatasetAggregateErrors,
    #[serde(rename = "config(dataset.assistant)")]
    ConfigDatasetAssistant,
    #[serde(rename = "config(dataset.backup)")]
    ConfigDatasetBackup,
    #[serde(rename = "config(dataset.branches)")]
    ConfigDatasetBranches,
    #[serde(rename = "config(dataset.compaction)")]
    ConfigDatasetCompaction,
    #[serde(rename = "config(dataset.cypher)")]
    ConfigDatasetCypher,
    #[serde(rename = "config(dataset.definitions)")]
    ConfigDatasetDefinitions,
    #[serde(rename = "config(dataset.describe)")]
    ConfigDatasetDescribe,
    #[serde(rename = "config(dataset.evidence)")]
    ConfigDatasetEvidence,
    #[serde(rename = "config(dataset.forms)")]
    ConfigDatasetForms,
    #[serde(rename = "config(dataset.gate)")]
    ConfigDatasetGate,
    #[serde(rename = "config(dataset.git-sync)")]
    ConfigDatasetGitSync,
    #[serde(rename = "config(dataset.governance)")]
    ConfigDatasetGovernance,
    #[serde(rename = "config(dataset.graphrag)")]
    ConfigDatasetGraphrag,
    #[serde(rename = "config(dataset.index)")]
    ConfigDatasetIndex,
    #[serde(rename = "config(dataset.indexes)")]
    ConfigDatasetIndexes,
    #[serde(rename = "config(dataset.ingest)")]
    ConfigDatasetIngest,
    #[serde(rename = "config(dataset.jobs)")]
    ConfigDatasetJobs,
    #[serde(rename = "config(dataset.memory)")]
    ConfigDatasetMemory,
    #[serde(rename = "config(dataset.ontology)")]
    ConfigDatasetOntology,
    #[serde(rename = "config(dataset.ontology-auto)")]
    ConfigDatasetOntologyAuto,
    #[serde(rename = "config(dataset.paths)")]
    ConfigDatasetPaths,
    #[serde(rename = "config(dataset.prefixes)")]
    ConfigDatasetPrefixes,
    #[serde(rename = "config(dataset.quota)")]
    ConfigDatasetQuota,
    #[serde(rename = "config(dataset.rdfs)")]
    ConfigDatasetRdfs,
    #[serde(rename = "config(dataset.reason-auto)")]
    ConfigDatasetReasonAuto,
    #[serde(rename = "config(dataset.reason-query)")]
    ConfigDatasetReasonQuery,
    #[serde(rename = "config(dataset.replication)")]
    ConfigDatasetReplication,
    #[serde(rename = "config(dataset.retention)")]
    ConfigDatasetRetention,
    #[serde(rename = "config(dataset.service-cache)")]
    ConfigDatasetServiceCache,
    #[serde(rename = "config(dataset.temporal)")]
    ConfigDatasetTemporal,
    #[serde(rename = "config(dataset.validation)")]
    ConfigDatasetValidation,
    #[serde(rename = "config(dataset.views)")]
    ConfigDatasetViews,
    #[serde(rename = "config(server.backups)")]
    ConfigServerBackups,
    #[serde(rename = "config(server.catalog)")]
    ConfigServerCatalog,
    #[serde(rename = "config(server.secrets)")]
    ConfigServerSecrets,
    #[serde(rename = "config(server.settings)")]
    ConfigServerSettings,
    #[serde(rename = "data-write")]
    DataWrite,
    #[serde(rename = "mixed")]
    Mixed,
    #[serde(rename = "operational")]
    Operational,
    #[serde(rename = "preview")]
    Preview,
    #[serde(rename = "read")]
    Read,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Selector {
    #[serde(rename = "acceptDatetime")]
    AcceptDatetime,
    #[serde(rename = "after")]
    After,
    #[serde(rename = "at")]
    At,
    #[serde(rename = "before")]
    Before,
    #[serde(rename = "body:at")]
    BodyAt,
    #[serde(rename = "body:validAt")]
    BodyValidAt,
    #[serde(rename = "body:validBetween")]
    BodyValidBetween,
    #[serde(rename = "from")]
    From,
    #[serde(rename = "path:reference")]
    PathReference,
    #[serde(rename = "pin:at")]
    PinAt,
    #[serde(rename = "to")]
    To,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Resolver {
    #[serde(rename = "algorithm")]
    Algorithm,
    #[serde(rename = "branchPatch")]
    BranchPatch,
    #[serde(rename = "bundle")]
    Bundle,
    #[serde(rename = "classification")]
    Classification,
    #[serde(rename = "create")]
    Create,
    #[serde(rename = "datasetSettings")]
    DatasetSettings,
    #[serde(rename = "graphql")]
    Graphql,
    #[serde(rename = "ingest")]
    Ingest,
    #[serde(rename = "metadata")]
    Metadata,
    #[serde(rename = "provider")]
    Provider,
    #[serde(rename = "publish")]
    Publish,
    #[serde(rename = "retention")]
    Retention,
    #[serde(rename = "root")]
    Root,
    #[serde(rename = "stored")]
    Stored,
    #[serde(rename = "tools")]
    Tools,
}

/// A handler selects the case after parsing its body and authorizing the
/// concrete operation. Delegates re-use the destination's full policy.
#[derive(Deserialize, Debug)]
#[serde(untagged)]
pub enum Case {
    Delegate {
        when: String,
        delegate: String,
    },
    #[serde(rename_all = "camelCase")]
    Resolved {
        when: String,
        effect: Effect,
        grant: String,
        read_only: Rule,
        lock_config: Rule,
        replica_fence: Rule,
        restore_lease: Option<RestoreLease>,
    },
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Action {
    pub auth: Grant,
    pub branch: BranchSelector,
    pub history: Vec<Selector>,
    pub effect: Effect,
    pub read_only: Rule,
    pub lock_config: Rule,
    pub replica_fence: Rule,
    pub restore_lease: RestoreLease,
    pub min_commit: bool,
    pub dry_run: bool,
    pub resolve: Option<Resolver>,
}
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub scope: String,
    pub permission: String,
    pub endpoint: Option<String>,
    pub whole_dataset: bool,
    pub visibility: Option<String>,
    pub checks: Vec<String>,
}
impl Grant {
    pub fn need(&self) -> Need {
        match self.permission.as_str() {
            "public" => Need::Public,
            "any caller" | "by-operation" => Need::Caller,
            "signed in" => Need::Authed,
            "web session" => Need::Interactive,
            "read" => Need::Dataset(Level::Read),
            "write" => Need::Dataset(Level::Write),
            "admin" | "admin-everywhere" | "by-field" => Need::Dataset(Level::Admin),
            "metrics" => Need::Server(ServerPerm::Metrics),
            "server-admin" | "per-kind" => Need::Server(ServerPerm::ServerAdmin),
            _ => panic!("unknown grant {}", self.permission),
        }
    }
    pub fn endpoint(&self) -> Option<Endpoint> {
        let name = self.endpoint.as_deref()?;
        match name {
            "per-kind" | "dispatch" | "resolved-branches" => None,
            _ => Some(
                Endpoint::ALL
                    .into_iter()
                    .find(|e| format!("{e:?}") == name)
                    .expect("known endpoint"),
            ),
        }
    }
}
pub static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!("operations.json")).expect("HTTP v1 catalog")
});
type Index = HashMap<&'static str, HashMap<&'static str, &'static Binding>>;
static INDEX: LazyLock<Index> = LazyLock::new(|| {
    let mut index = Index::new();
    for b in &CATALOG.bindings {
        assert!(CATALOG.actions.contains_key(&b.action_id));
        assert!(
            index
                .entry(&b.template)
                .or_default()
                .insert(&b.method, b)
                .is_none(),
            "duplicate HTTP binding"
        );
    }
    index
});
pub static ROUTES: LazyLock<Vec<(&str, Vec<&str>)>> = LazyLock::new(|| {
    let mut routes = BTreeMap::<_, Vec<_>>::new();
    for b in &CATALOG.bindings {
        routes
            .entry(b.template.as_str())
            .or_default()
            .push(b.method.as_str());
    }
    routes.into_iter().collect()
});
pub fn dataset_settings_route(route: &str) -> bool {
    route.starts_with(PREFIX) && !route.ends_with("/history")
}

pub fn binding(route: &str, method: &Method) -> Option<&'static Binding> {
    let route = if dataset_settings_route(route) {
        SETTINGS
    } else {
        route
    };
    let methods = INDEX.get(route)?;
    methods
        .get(method.as_str())
        .or_else(|| {
            if *method == Method::HEAD {
                methods.get("GET")
            } else {
                None
            }
        })
        .copied()
}
pub fn action(route: &str, method: &Method, uri: &Uri) -> Option<&'static Action> {
    let b = binding(route, method)?;
    if b.template == SETTINGS {
        let kind = if route == SETTINGS {
            uri.path().rsplit('/').next()?
        } else {
            route.strip_prefix(PREFIX)?
        };
        let kind = percent_encoding::percent_decode_str(kind)
            .decode_utf8()
            .ok()?;
        let setting = CATALOG.dataset_settings.get(kind.as_ref())?;
        let id = setting.methods.get(&b.method)?;
        return CATALOG.actions.get(id);
    }
    CATALOG.actions.get(&b.action_id)
}
// All arms fold to true in full builds, but each has a distinct feature predicate.
#[allow(clippy::match_like_matches_macro)]
pub fn enabled(feature: &str) -> bool {
    match feature {
        "cypher" => cfg!(feature = "cypher"),
        "ontology" => cfg!(feature = "ontology"),
        "reasoning" => cfg!(feature = "reasoning"),
        "shacl | shex" => cfg!(any(feature = "shacl", feature = "shex")),
        "shacl" => cfg!(feature = "shacl"),
        "shex" => cfg!(feature = "shex"),
        "mcp" => cfg!(feature = "mcp"),
        "text" => cfg!(feature = "text"),
        "geo" => cfg!(feature = "geo"),
        "backup" => cfg!(feature = "backup"),
        "fmt" => cfg!(feature = "fmt"),
        "auth" => cfg!(feature = "auth"),
        "graphql" => cfg!(feature = "graphql"),
        "always" | "per-kind" => true,
        _ => false,
    }
}

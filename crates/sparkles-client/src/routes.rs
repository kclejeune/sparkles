//! The Sparkles operations the client calls, by the `operationId` of the server's OpenAPI
//! description (`docs/openapi.json`). Every URL to a Sparkles server is built from an
//! entry here, and a request may only carry the query parameters, headers and body media
//! types its entry lists. The test at the end checks each entry against the checked-in
//! description, so a route the server renames or drops fails the client's tests.

use reqwest::Method;

/// One operation of the API.
#[derive(Debug)]
pub struct Op {
    pub id: &'static str,
    pub method: Method,
    /// The path template, with `{name}` parameters.
    pub path: &'static str,
    /// Query parameters the client may send.
    pub query: &'static [&'static str],
    /// Request headers the client may send, beyond the standard ones (`Accept`,
    /// `Content-Type`, `Authorization`, `Content-Encoding`).
    pub headers: &'static [&'static str],
    /// Body media types the client may send.
    pub body: &'static [&'static str],
}

impl Op {
    /// The limiter classes the server may charge a write of this operation to, none when the
    /// operation is not a write the client sends.
    pub fn write_limit_classes(&self) -> &'static [&'static str] {
        if matches!(self.method, Method::GET | Method::HEAD) {
            return &[];
        }
        match self.id {
            "update" | "gspPut" | "gspPost" | "gspDelete" | "nativePatchPost" | "nativeUpload" => {
                &["update"]
            }
            "runStoredQueryPost" => &["query", "update"],
            "sparqlQueryPost"
            | "explainPost"
            | "nativeShacl"
            | "shex"
            | "explainInference"
            | "linkEntities"
            | "recallFacts"
            | "classifyOntology"
            | "justifyFinding"
            | "extractOntologyModule" => &[],
            _ => &["admin"],
        }
    }
}

const QUERY_PARAMS: &[&str] = &[
    "describe",
    "describe-labels",
    "describe-reifiers",
    "describe-max-triples",
    "describe-max-depth",
    "max-result-mb",
    "nocache",
    "receipt",
    "default-graph-uri",
    "named-graph-uri",
    "timeout",
    "reasoning",
    "reasoningProfile",
    "maxDerived",
    "memory-mb",
    "max-rows",
    "max-rows-produced",
    "at",
    "execution",
    "aggregate-errors",
];
const GSP_WRITE_PARAMS: &[&str] = &[
    "graph", "default", "timeout", "dryRun", "receipt", "validate",
];
/// The body of the operations that take a JSON document.
const JSON_BODY: &[&str] = &["application/json"];
const WRITE_HEADERS: &[&str] = &["Sparkles-Commit-Message"];
const GSP_WRITE_HEADERS: &[&str] = &["Sparkles-Commit-Message", "If-Match", "If-None-Match"];

macro_rules! op {
    ($name:ident, $id:literal, $method:ident, $path:literal) => {
        op!($name, $id, $method, $path, &[], &[], &[]);
    };
    ($name:ident, $id:literal, $method:ident, $path:literal, $query:expr) => {
        op!($name, $id, $method, $path, $query, &[], &[]);
    };
    ($name:ident, $id:literal, $method:ident, $path:literal, $query:expr, $headers:expr, $body:expr) => {
        pub const $name: Op = Op {
            id: $id,
            method: Method::$method,
            path: $path,
            query: $query,
            headers: $headers,
            body: $body,
        };
    };
}

// the SPARQL Protocol on a dataset (`query` itself goes in the URL of a GET and in the
// form body of a POST)
op!(
    EXPLAIN,
    "explainPost",
    POST,
    "/api/v1/datasets/{ds}/sparql/plan",
    &[
        "at",
        "reasoning",
        "reasoningProfile",
        "maxDerived",
        "timeout",
        "aggregate-errors"
    ],
    &[],
    &["application/sparql-query"]
);
op!(
    SPARQL_GET,
    "sparqlQueryGet",
    GET,
    "/{ds}/sparql",
    &[
        "query",
        "describe",
        "describe-labels",
        "describe-reifiers",
        "describe-max-triples",
        "describe-max-depth",
        "max-result-mb",
        "nocache",
        "default-graph-uri",
        "named-graph-uri",
        "timeout",
        "reasoning",
        "reasoningProfile",
        "maxDerived",
        "memory-mb",
        "max-rows",
        "max-rows-produced",
        "at",
        "execution",
        "aggregate-errors",
        "receipt"
    ]
);
op!(
    SPARQL_POST,
    "sparqlQueryPost",
    POST,
    "/{ds}/sparql",
    QUERY_PARAMS,
    &[],
    &[
        "application/x-www-form-urlencoded",
        "application/sparql-query"
    ]
);
op!(
    UPDATE,
    "update",
    POST,
    "/{ds}/update",
    &[
        "using-graph-uri",
        "using-named-graph-uri",
        "aggregate-errors",
        "timeout",
        "dryRun",
        "receipt",
        "validate"
    ],
    WRITE_HEADERS,
    &[
        "application/sparql-update",
        "application/x-www-form-urlencoded"
    ]
);

// the Graph Store Protocol
op!(
    GSP_GET,
    "gspGet",
    GET,
    "/{ds}/data",
    &["graph", "default", "at", "reasoning", "receipt"],
    &["If-None-Match"],
    &[]
);
op!(
    GSP_PUT,
    "gspPut",
    PUT,
    "/{ds}/data",
    GSP_WRITE_PARAMS,
    GSP_WRITE_HEADERS,
    RDF_BODIES
);
op!(
    GSP_POST,
    "gspPost",
    POST,
    "/{ds}/data",
    GSP_WRITE_PARAMS,
    GSP_WRITE_HEADERS,
    RDF_BODIES
);
op!(
    GSP_DELETE,
    "gspDelete",
    DELETE,
    "/{ds}/data",
    GSP_WRITE_PARAMS,
    GSP_WRITE_HEADERS,
    &[]
);
op!(OPENAPI, "openapiJson", GET, "/api/v1/openapi.json");
op!(
    PATCH,
    "nativePatchPost",
    POST,
    "/api/v1/datasets/{ds}/patch",
    &["timeout", "receipt", "dryRun"],
    WRITE_HEADERS,
    &["application/rdf-patch", "application/rdf-patch+thrift"]
);
op!(
    UPLOAD,
    "nativeUpload",
    POST,
    "/api/v1/datasets/{ds}/upload",
    &[
        "graph", "base", "key", "timeout", "dryRun", "receipt", "validate"
    ],
    WRITE_HEADERS,
    &["multipart/form-data"]
);

/// The shapes graphs of a SHACL validation, which can also be in the compact syntax.
const SHACL_BODIES: &[&str] = &[
    "application/n-triples",
    "application/n-quads",
    "text/turtle",
    "application/trig",
    "application/rdf+xml",
    "application/ld+json",
    "text/shaclc",
];

/// The RDF syntaxes the client writes Graph Store bodies in.
pub const RDF_BODIES: &[&str] = &[
    "application/n-triples",
    "application/n-quads",
    "text/turtle",
    "application/trig",
    "application/rdf+xml",
    "application/ld+json",
];

// stored queries
op!(
    RUN_STORED,
    "runStoredQueryPost",
    POST,
    "/api/v1/datasets/{ds}/stored-queries/{name}/run",
    &[
        "timeout",
        "reasoning",
        "reasoningProfile",
        "maxDerived",
        "memory-mb",
        "max-rows",
        "max-rows-produced",
        "at",
        "version",
        "receipt"
    ],
    &[],
    &["application/json"]
);
op!(
    LIST_STORED,
    "listStoredQueries",
    GET,
    "/api/v1/datasets/{ds}/stored-queries"
);
op!(
    GET_STORED,
    "getStoredQuery",
    GET,
    "/api/v1/datasets/{ds}/stored-queries/{name}",
    &["version"]
);
op!(
    PUT_STORED,
    "putStoredQuery",
    PUT,
    "/api/v1/datasets/{ds}/stored-queries/{name}",
    &[],
    &["If-Match", "If-None-Match", "Sparkles-Commit-Message"],
    &["application/json"]
);
op!(
    DELETE_STORED,
    "deleteStoredQuery",
    DELETE,
    "/api/v1/datasets/{ds}/stored-queries/{name}",
    &[],
    &["If-Match"],
    &[]
);

// commits, statistics, schema
op!(
    LIST_COMMITS,
    "listCommits",
    GET,
    "/api/v1/datasets/{ds}/commits",
    &["limit", "before", "after"]
);
op!(
    GET_COMMIT,
    "getCommit",
    GET,
    "/api/v1/datasets/{ds}/commits/{reference}"
);
op!(
    DATASET_STATS,
    "nativeGetDatasetStats",
    GET,
    "/api/v1/datasets/{ds}/stats",
    &["at"]
);
op!(
    SERVER_STATS,
    "nativeFusekiStats",
    GET,
    "/api/v1/server/stats"
);
op!(
    SCHEMA,
    "getSchema",
    GET,
    "/api/v1/datasets/{ds}/schema",
    &["at", "reasoning", "limit", "timeout", "graph"]
);

// datasets
op!(LIST_DATASETS, "nativeListDatasets", GET, "/api/v1/datasets");
op!(
    GET_DATASET,
    "nativeGetDataset",
    GET,
    "/api/v1/datasets/{ds}"
);
op!(
    CREATE_DATASET,
    "nativeCreateDataset",
    POST,
    "/api/v1/datasets",
    &["dbName", "dbType"]
);
op!(
    DELETE_DATASET,
    "nativeDeleteDataset",
    DELETE,
    "/api/v1/datasets/{ds}"
);

// backups and tasks
op!(
    BACKUP_NQUADS,
    "nativeBackupNquads",
    POST,
    "/api/v1/datasets/{ds}/dumps",
    &["compression", "level"]
);
op!(
    DATASET_BACKUPS,
    "listDatasetBackups",
    GET,
    "/api/v1/datasets/{ds}/backups",
    &["repository"]
);
op!(
    BACKUP_FILES,
    "nativeListBackupFiles",
    GET,
    "/api/v1/server/dumps"
);
op!(
    COMPACT,
    "nativeCompactDataset",
    POST,
    "/api/v1/datasets/{ds}/compact"
);
op!(
    VECTOR_STATUS,
    "getVectorIndex",
    GET,
    "/api/v1/datasets/{ds}/indexes/vector/{name}"
);
op!(
    GEO_STATUS,
    "getGeoIndex",
    GET,
    "/api/v1/datasets/{ds}/indexes/geo"
);
op!(
    TEXT_STATUS,
    "getTextIndex",
    GET,
    "/api/v1/datasets/{ds}/indexes/text"
);
op!(LIST_TASKS, "nativeListTasks", GET, "/api/v1/server/tasks");
op!(GET_TASK, "nativeGetTask", GET, "/api/v1/server/tasks/{id}");
op!(
    CANCEL_TASK,
    "cancelTask",
    POST,
    "/api/v1/server/tasks/{id}/cancel"
);

// typed retained history operations
op!(
    LIST_SNAPSHOTS,
    "listSnapshots",
    GET,
    "/api/v1/datasets/{ds}/snapshots"
);
op!(
    CREATE_SNAPSHOT,
    "createSnapshot",
    POST,
    "/api/v1/datasets/{ds}/snapshots",
    &[],
    &[],
    &["application/json"]
);
op!(
    DELETE_SNAPSHOT,
    "deleteSnapshot",
    DELETE,
    "/api/v1/datasets/{ds}/snapshots/{name}"
);
op!(
    GET_SNAPSHOT,
    "getSnapshot",
    GET,
    "/api/v1/datasets/{ds}/snapshots/{name}"
);
op!(
    LIST_BRANCHES,
    "listBranches",
    GET,
    "/api/v1/datasets/{ds}/branches"
);
op!(
    CREATE_BRANCH,
    "createBranch",
    POST,
    "/api/v1/datasets/{ds}/branches",
    &[],
    &[],
    &["application/json"]
);
op!(
    DELETE_BRANCH,
    "deleteBranch",
    DELETE,
    "/api/v1/datasets/{ds}/branches/{name}",
    &["force", "reparent", "releaseHolds"]
);
op!(
    GET_BRANCH,
    "getBranch",
    GET,
    "/api/v1/datasets/{ds}/branches/{name}"
);
op!(
    DIFF,
    "diff",
    GET,
    "/api/v1/datasets/{ds}/diff",
    &[
        "from",
        "to",
        "graph",
        "term",
        "quads",
        "group",
        "limit",
        "fromBranch",
        "toBranch"
    ]
);

// change feeds, clones, branches and merges
op!(
    CHANGES,
    "changes",
    GET,
    "/api/v1/datasets/{ds}/change-feed",
    &["after", "limit", "wait"]
);
op!(
    CLONE_DATASET,
    "cloneDataset",
    POST,
    "/api/v1/datasets/{ds}/clone",
    &[],
    &[],
    JSON_BODY
);
op!(
    UPDATE_BRANCH,
    "updateBranch",
    PATCH,
    "/api/v1/datasets/{ds}/branches/{name}",
    &[],
    &[],
    JSON_BODY
);
op!(
    UPDATE_BRANCH_SETTINGS,
    "updateBranchSettings",
    PATCH,
    "/api/v1/datasets/{ds}/branches",
    &[],
    &[],
    JSON_BODY
);
op!(
    MERGE,
    "merge",
    POST,
    "/api/v1/datasets/{ds}/merge",
    &[],
    &["Prefer"],
    JSON_BODY
);
op!(
    CHERRY_PICK,
    "cherryPick",
    POST,
    "/api/v1/datasets/{ds}/cherry-pick",
    &["source", "commit", "branch"],
    &["Prefer"],
    JSON_BODY
);
op!(
    REVERT,
    "revert",
    POST,
    "/api/v1/datasets/{ds}/revert",
    &["branch", "commit"],
    &["Prefer"],
    JSON_BODY
);

// text, entity and vector search
op!(
    TEXT_SEARCH,
    "textSearch",
    GET,
    "/api/v1/datasets/{ds}/search/text",
    &["q", "predicate", "lang", "graph", "limit", "highlight"]
);
op!(
    PUT_TEXT,
    "setTextIndex",
    PUT,
    "/api/v1/datasets/{ds}/indexes/text",
    &[],
    &[],
    JSON_BODY
);
op!(
    DELETE_TEXT,
    "deleteTextIndex",
    DELETE,
    "/api/v1/datasets/{ds}/indexes/text"
);
op!(
    REBUILD_TEXT,
    "rebuildTextIndex",
    POST,
    "/api/v1/datasets/{ds}/indexes/text/rebuild"
);
op!(
    LIST_VECTORS,
    "getVectorIndexes",
    GET,
    "/api/v1/datasets/{ds}/indexes/vector"
);
op!(
    PUT_VECTOR,
    "putVectorIndex",
    PUT,
    "/api/v1/datasets/{ds}/indexes/vector/{name}",
    &[],
    &[],
    JSON_BODY
);
op!(
    DELETE_VECTOR,
    "deleteVectorIndex",
    DELETE,
    "/api/v1/datasets/{ds}/indexes/vector/{name}"
);
op!(
    REBUILD_VECTOR,
    "rebuildVectorIndex",
    POST,
    "/api/v1/datasets/{ds}/indexes/vector/{name}/rebuild"
);
op!(
    LINK_ENTITIES,
    "linkEntities",
    POST,
    "/api/v1/datasets/{ds}/memory/link",
    &[],
    &[],
    JSON_BODY
);
op!(
    RECALL,
    "recallFacts",
    POST,
    "/api/v1/datasets/{ds}/memory/recall",
    &[],
    &[],
    JSON_BODY
);

// reasoning
op!(
    GET_REASONING,
    "getReasoning",
    GET,
    "/api/v1/datasets/{ds}/reasoning"
);
op!(
    REASON,
    "reason",
    POST,
    "/api/v1/datasets/{ds}/reasoning",
    &[],
    &[],
    JSON_BODY
);
op!(
    CLEAR_REASONING,
    "clearReasoning",
    DELETE,
    "/api/v1/datasets/{ds}/reasoning"
);
op!(
    EXPLAIN_INFERENCE,
    "explainInference",
    POST,
    "/api/v1/datasets/{ds}/reasoning/explain",
    &[],
    &[],
    JSON_BODY
);

// validation
op!(
    SHACL,
    "nativeShacl",
    POST,
    "/api/v1/datasets/{ds}/validation/shacl",
    &[
        "graph",
        "target",
        "shapes",
        "reasoning",
        "timeout",
        "at",
        "format"
    ],
    &[],
    SHACL_BODIES
);
op!(
    SHEX,
    "shex",
    POST,
    "/api/v1/datasets/{ds}/validation/shex",
    &[
        "map",
        "schema",
        "graph",
        "reasoning",
        "timeout",
        "at",
        "format"
    ],
    &[],
    JSON_BODY
);

// dataset settings
op!(
    DATASET_SETTINGS,
    "getDatasetSettings",
    GET,
    "/api/v1/datasets/{ds}/settings"
);
op!(
    GET_SETTINGS,
    "getSettings",
    GET,
    "/api/v1/datasets/{ds}/settings/{kind}",
    &["branch"]
);
op!(
    PUT_SETTINGS,
    "putSettings",
    PUT,
    "/api/v1/datasets/{ds}/settings/{kind}",
    &["branch"],
    &["If-Match"],
    JSON_BODY
);
op!(
    PATCH_SETTINGS,
    "patchSettings",
    PATCH,
    "/api/v1/datasets/{ds}/settings/{kind}",
    &["branch"],
    &["If-Match"],
    JSON_BODY
);
op!(
    RESET_SETTINGS,
    "resetSettings",
    DELETE,
    "/api/v1/datasets/{ds}/settings/{kind}",
    &["branch", "field"],
    &["If-Match"],
    &[]
);
op!(
    GET_TIERING,
    "getTiering",
    GET,
    "/api/v1/datasets/{ds}/tiering"
);

// the server
op!(PING, "nativePing", GET, "/api/v1/server/live");
op!(SERVER, "nativeGetServer", GET, "/api/v1/server");
op!(WHOAMI, "whoami", GET, "/api/v1/auth/me");

// Read-only ontology operations.
op!(
    ONTOLOGY_SEARCH,
    "searchOntology",
    GET,
    "/api/v1/datasets/{ds}/ontology/search",
    &[
        "q",
        "graph",
        "imports",
        "mode",
        "at",
        "inferences",
        "lang",
        "kind",
        "fuzzy",
        "definitions",
        "limit",
        "offset"
    ]
);
op!(
    ONTOLOGY_DIFF,
    "diffOntology",
    GET,
    "/api/v1/datasets/{ds}/ontology/diff",
    &[
        "from",
        "to",
        "graph",
        "imports",
        "mode",
        "fromBranch",
        "toBranch",
        "entity",
        "assertions",
        "semantic",
        "limit"
    ]
);
op!(
    ONTOLOGY_CLASSIFY,
    "classifyOntology",
    POST,
    "/api/v1/datasets/{ds}/ontology/classify",
    &[],
    &[],
    JSON_BODY
);
op!(
    JUSTIFY,
    "justifyFinding",
    POST,
    "/api/v1/datasets/{ds}/reasoning/justify",
    &[],
    &[],
    JSON_BODY
);
op!(
    ONTOLOGY_MODULE,
    "extractOntologyModule",
    POST,
    "/api/v1/datasets/{ds}/ontology/module",
    &[],
    &[],
    JSON_BODY
);

op!(
    LIST_RESOURCES,
    "listResources",
    GET,
    "/api/v1/server/catalog/resources",
    &["q", "registry", "license", "limit", "offset"]
);
op!(
    GET_RESOURCE,
    "getResource",
    GET,
    "/api/v1/server/catalog/resources/{id}"
);
op!(
    LIST_SOURCES,
    "listCatalogSources",
    GET,
    "/api/v1/server/catalog/sources",
    &["registries"]
);
op!(
    HARVEST_SOURCES,
    "harvestCatalogSources",
    POST,
    "/api/v1/server/catalog/sources/harvest",
    &[],
    &[],
    JSON_BODY
);
op!(
    PLAN_LOAD,
    "planCatalogLoad",
    POST,
    "/api/v1/server/catalog/sources/plan",
    &[],
    &[],
    JSON_BODY
);
op!(
    GET_RECIPE,
    "getCatalogRecipe",
    GET,
    "/api/v1/server/catalog/resources/{id}/versions/{version}/recipe"
);
op!(
    GET_IMPORT_LOCK,
    "getSourceImportLock",
    GET,
    "/api/v1/server/catalog/resources/{id}/versions/{version}/lock"
);
op!(
    FETCH_VERSION,
    "fetchResourceVersion",
    POST,
    "/api/v1/server/catalog/resources/{id}/versions/{version}/fetch",
    &["async"]
);
op!(
    LOAD_SOURCE,
    "loadCatalogSources",
    POST,
    "/api/v1/datasets/{ds}/catalog/load",
    &["async"],
    &[],
    JSON_BODY
);
op!(
    INSTALL_BUNDLE,
    "installVocabularyBundle",
    POST,
    "/api/v1/datasets/{ds}/catalog/resources/{id}/versions/{version}/bundle",
    &["async"]
);

/// Every operation above, for the contract test.
#[cfg(test)]
pub const ALL: &[&Op] = &[
    &LIST_RESOURCES,
    &GET_RESOURCE,
    &LIST_SOURCES,
    &HARVEST_SOURCES,
    &PLAN_LOAD,
    &GET_RECIPE,
    &GET_IMPORT_LOCK,
    &FETCH_VERSION,
    &LOAD_SOURCE,
    &INSTALL_BUNDLE,
    &EXPLAIN,
    &SPARQL_GET,
    &SPARQL_POST,
    &UPDATE,
    &GSP_GET,
    &GSP_PUT,
    &GSP_POST,
    &GSP_DELETE,
    &UPLOAD,
    &PATCH,
    &OPENAPI,
    &RUN_STORED,
    &LIST_STORED,
    &GET_STORED,
    &PUT_STORED,
    &DELETE_STORED,
    &LIST_COMMITS,
    &GET_COMMIT,
    &DATASET_STATS,
    &SERVER_STATS,
    &SCHEMA,
    &LIST_DATASETS,
    &GET_DATASET,
    &CREATE_DATASET,
    &DELETE_DATASET,
    &BACKUP_NQUADS,
    &DATASET_BACKUPS,
    &BACKUP_FILES,
    &COMPACT,
    &VECTOR_STATUS,
    &GEO_STATUS,
    &TEXT_STATUS,
    &LIST_TASKS,
    &GET_TASK,
    &CANCEL_TASK,
    &PING,
    &SERVER,
    &WHOAMI,
    &LIST_SNAPSHOTS,
    &CREATE_SNAPSHOT,
    &DELETE_SNAPSHOT,
    &GET_SNAPSHOT,
    &LIST_BRANCHES,
    &CREATE_BRANCH,
    &DELETE_BRANCH,
    &GET_BRANCH,
    &DIFF,
    &CHANGES,
    &CLONE_DATASET,
    &UPDATE_BRANCH,
    &UPDATE_BRANCH_SETTINGS,
    &MERGE,
    &CHERRY_PICK,
    &REVERT,
    &TEXT_SEARCH,
    &PUT_TEXT,
    &DELETE_TEXT,
    &REBUILD_TEXT,
    &LIST_VECTORS,
    &PUT_VECTOR,
    &DELETE_VECTOR,
    &REBUILD_VECTOR,
    &LINK_ENTITIES,
    &RECALL,
    &GET_REASONING,
    &REASON,
    &CLEAR_REASONING,
    &EXPLAIN_INFERENCE,
    &SHACL,
    &SHEX,
    &DATASET_SETTINGS,
    &GET_SETTINGS,
    &PUT_SETTINGS,
    &PATCH_SETTINGS,
    &RESET_SETTINGS,
    &GET_TIERING,
    &ONTOLOGY_SEARCH,
    &ONTOLOGY_DIFF,
    &ONTOLOGY_CLASSIFY,
    &JUSTIFY,
    &ONTOLOGY_MODULE,
];

/// Characters escaped in a path segment: everything but RFC 3986's unreserved ones.
const SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

impl Op {
    /// Only operations that select a branch from the query can use a qualified
    /// handle. For instance, merge takes its target from the body, whereas
    /// cherry-pick and revert read their target from the query.
    fn accepts_branch(&self, params: &[(&str, &str)]) -> bool {
        match self.id {
            "getSettings" | "putSettings" | "patchSettings" | "resetSettings" => {
                let kind = params
                    .iter()
                    .find(|(key, _)| *key == "kind")
                    .map(|(_, value)| *value);
                match kind {
                    // The inherited codec is branch-specific, but edits affect the owner.
                    Some("index") => self.method == Method::GET,
                    Some(
                        "compaction" | "describe" | "ontology-auto" | "prefixes" | "rdfs"
                        | "reason-auto" | "reason-query" | "retention" | "validation",
                    ) => true,
                    _ => false,
                }
            }
            "explainPost"
            | "nativePatchPost"
            | "nativeUpload"
            | "runStoredQueryPost"
            | "listCommits"
            | "getCommit"
            | "nativeGetDatasetStats"
            | "getSchema"
            | "nativeBackupNquads"
            | "listDatasetBackups"
            | "nativeCompactDataset"
            | "getVectorIndex"
            | "getGeoIndex"
            | "getTextIndex"
            | "listSnapshots"
            | "createSnapshot"
            | "deleteSnapshot"
            | "getSnapshot"
            | "diff"
            | "changes"
            | "cloneDataset"
            | "cherryPick"
            | "revert"
            | "textSearch"
            | "setTextIndex"
            | "deleteTextIndex"
            | "rebuildTextIndex"
            | "getVectorIndexes"
            | "putVectorIndex"
            | "deleteVectorIndex"
            | "rebuildVectorIndex"
            | "linkEntities"
            | "recallFacts"
            | "getReasoning"
            | "reason"
            | "clearReasoning"
            | "explainInference"
            | "nativeShacl"
            | "shex"
            | "getTiering"
            | "searchOntology"
            | "diffOntology"
            | "classifyOntology"
            | "justifyFinding"
            | "extractOntologyModule" => true,
            _ => false,
        }
    }

    /// Fill each path segment and select the branch in the query on native routes.
    /// The protocol routes accept the entire dataset@branch as their first segment.
    pub fn fill(&self, params: &[(&str, &str)]) -> Result<String, String> {
        let mut out = String::with_capacity(self.path.len() + 16);
        let mut branch = None;
        let mut rest = self.path;
        while let Some(start) = rest.find('{') {
            out.push_str(&rest[..start]);
            let end = rest[start..]
                .find('}')
                .map(|e| start + e)
                .ok_or_else(|| format!("{}: unclosed parameter", self.id))?;
            let name = &rest[start + 1..end];
            let mut value = params
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| *v)
                .ok_or_else(|| format!("{}: no value for path parameter {name}", self.id))?;
            if name == "ds"
                && self.path.starts_with("/api/v1/")
                && let Some((dataset, selected)) = value.split_once('@')
            {
                if dataset.is_empty() || selected.is_empty() || selected.contains('@') {
                    return Err(format!("{}: invalid dataset@branch", self.id));
                }
                if !self.accepts_branch(params) {
                    return Err(format!("{} requires an unqualified dataset name", self.id));
                }
                value = dataset;
                branch = Some(selected);
            }
            if matches!(value, "." | "..") {
                return Err(format!(
                    "{}: dot-only path parameter {name} cannot be represented without URL normalization",
                    self.id
                ));
            }
            out.extend(percent_encoding::utf8_percent_encode(value, SEGMENT));
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        if let Some(branch) = branch {
            out.push_str("?branch=");
            out.extend(percent_encoding::utf8_percent_encode(branch, SEGMENT));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Map, Value, json};
    use std::collections::BTreeSet;

    fn openapi() -> Value {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/openapi.json");
        let text =
            std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("reading {}: {e}", p.display()));
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn qualified_handles_follow_the_server_branch_selectors() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../sparkles-runtime/src/http/operations.json");
        let catalog: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let bindings = catalog["bindings"].as_array().unwrap();
        for op in ALL
            .iter()
            .filter(|op| op.path.starts_with("/api/v1/datasets/{ds}"))
        {
            let binding = bindings.iter().find(|b| b["operationId"] == op.id).unwrap();
            let selector = |id: &Value| {
                catalog["actions"][id.as_str().unwrap()]["branch"]
                    .as_str()
                    .unwrap()
            };
            let check = |kind: &str, scope: &str| {
                let params = [
                    ("ds", "books@review"),
                    ("kind", kind),
                    ("name", "item"),
                    ("reference", "7"),
                ];
                let result = op.fill(&params);
                let selected = matches!(scope, "query" | "target-query")
                    || (scope == "query-read-main-owner" && op.method == Method::GET);
                if selected {
                    assert!(
                        result.unwrap().ends_with("?branch=review"),
                        "{} {kind}",
                        op.id
                    );
                } else {
                    assert!(
                        result.unwrap_err().contains("unqualified dataset"),
                        "{} {kind}",
                        op.id
                    );
                }
            };
            match selector(&binding["actionId"]) {
                "per-kind" => {
                    for (kind, settings) in catalog["datasetSettings"].as_object().unwrap() {
                        if let Some(action) = settings["methods"].get(op.method.as_str()) {
                            check(kind, selector(action));
                        }
                    }
                }
                scope => check("", scope),
            }
        }
    }

    #[test]
    fn native_branch_selection_is_separate_from_path_segments() {
        let params = &[("ds", "my ds@topic/a+b"), ("name", "a@b")];
        assert_eq!(
            GET_SNAPSHOT.fill(params).unwrap(),
            "/api/v1/datasets/my%20ds/snapshots/a%40b?branch=topic%2Fa%2Bb"
        );
        assert_eq!(
            UPDATE.fill(params).unwrap(),
            "/my%20ds%40topic%2Fa%2Bb/update"
        );
        assert!(DELETE_DATASET.fill(params).is_err());
        for invalid in ["@review", "ds@", "ds@a@b", "..@topic"] {
            assert!(UPLOAD.fill(&[("ds", invalid)]).is_err());
        }
    }

    #[test]
    fn history_segments_keep_literal_slashes_and_refuse_dot_only_names() {
        assert_eq!(
            GET_SNAPSHOT
                .fill(&[("ds", "my ds"), ("name", "a/../é%")])
                .unwrap(),
            "/api/v1/datasets/my%20ds/snapshots/a%2F..%2F%C3%A9%25"
        );
        for value in [".", ".."] {
            assert!(GET_SNAPSHOT.fill(&[("ds", "ds"), ("name", value)]).is_err());
            assert!(LIST_BRANCHES.fill(&[("ds", value)]).is_err());
        }
    }

    #[test]
    fn writes_have_the_limiter_class_of_the_server() {
        for op in [&UPDATE, &GSP_PUT, &GSP_POST, &GSP_DELETE, &PATCH, &UPLOAD] {
            assert_eq!(op.write_limit_classes(), ["update"], "{}", op.id);
        }
        for op in [&CREATE_DATASET, &MERGE, &PUT_SETTINGS, &DELETE_STORED] {
            assert_eq!(op.write_limit_classes(), ["admin"], "{}", op.id);
        }
        // reads, by GET or POST
        for op in [
            &SPARQL_POST,
            &SHACL,
            &RECALL,
            &EXPLAIN_INFERENCE,
            &ONTOLOGY_CLASSIFY,
            &JUSTIFY,
            &ONTOLOGY_MODULE,
        ] {
            assert!(op.write_limit_classes().is_empty(), "{}", op.id);
        }
        assert_eq!(RUN_STORED.write_limit_classes(), ["query", "update"]);
    }

    /// Follow a `$ref` within the document.
    fn resolve<'a>(doc: &'a Value, v: &'a Value) -> &'a Value {
        match v.get("$ref").and_then(Value::as_str) {
            Some(r) => {
                let mut cur = doc;
                for part in r.trim_start_matches("#/").split('/') {
                    cur = &cur[part];
                }
                resolve(doc, cur)
            }
            None => v,
        }
    }

    #[test]
    fn every_operation_matches_the_openapi_description() {
        let doc = openapi();
        let mut ids = BTreeSet::new();
        for op in ALL {
            assert!(ids.insert(op.id), "{} is listed twice", op.id);
            let item = &doc["paths"][op.path];
            assert!(
                item.is_object(),
                "{}: path {} is not described",
                op.id,
                op.path
            );
            let o = &item[op.method.as_str().to_ascii_lowercase()];
            assert!(
                o.is_object(),
                "{}: {} {} is not described",
                op.id,
                op.method,
                op.path
            );
            assert_eq!(o["operationId"], op.id, "{} {}", op.method, op.path);
            let mut params = BTreeSet::new();
            for p in o["parameters"].as_array().into_iter().flatten() {
                let p = resolve(&doc, p);
                params.insert((
                    p["in"].as_str().unwrap().to_string(),
                    p["name"].as_str().unwrap().to_ascii_lowercase(),
                ));
            }
            for q in op.query {
                assert!(
                    params.contains(&("query".to_string(), q.to_ascii_lowercase())),
                    "{}: query parameter {q} is not declared",
                    op.id
                );
            }
            for h in op.headers {
                assert!(
                    params.contains(&("header".to_string(), h.to_ascii_lowercase())),
                    "{}: header {h} is not declared",
                    op.id
                );
            }
            // every `{param}` of the template is a declared path parameter
            for seg in op.path.split('/') {
                if let Some(name) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                    assert!(
                        params.contains(&("path".to_string(), name.to_ascii_lowercase())),
                        "{}: path parameter {name} is not declared",
                        op.id
                    );
                }
            }
            if !op.body.is_empty() {
                let body = resolve(&doc, &o["requestBody"]);
                let content = body["content"]
                    .as_object()
                    .unwrap_or_else(|| panic!("{}: no request body", op.id));
                for m in op.body {
                    assert!(
                        content.contains_key(*m),
                        "{}: body media type {m} is not declared ({:?})",
                        op.id,
                        content.keys().collect::<Vec<_>>()
                    );
                }
            }
        }
    }

    /// A value of a JSON schema: the first example or enum value, else a value of its
    /// type, with objects holding `all` members or only the required ones.
    fn sample(doc: &Value, schema: &Value, all: bool, depth: usize) -> Value {
        let s = resolve(doc, schema);
        if let Some(c) = s.get("const") {
            return c.clone();
        }
        if let Some(v) = s["examples"].as_array().and_then(|a| a.first()) {
            return v.clone();
        }
        if let Some(v) = s["enum"].as_array().and_then(|a| a.first()) {
            return v.clone();
        }
        for k in ["oneOf", "anyOf"] {
            if let Some(alts) = s[k].as_array() {
                // prefer the non-null alternative
                let alt = alts
                    .iter()
                    .find(|a| resolve(doc, a)["type"] != "null")
                    .unwrap_or(&alts[0]);
                return sample(doc, alt, all, depth + 1);
            }
        }
        let ty = match &s["type"] {
            Value::Array(ts) => ts
                .iter()
                .find(|t| *t != "null")
                .cloned()
                .unwrap_or(Value::Null),
            t => t.clone(),
        };
        match ty.as_str() {
            Some("string") => json!("x"),
            Some("integer") => json!(1),
            Some("number") => json!(1.5),
            Some("boolean") => json!(true),
            Some("null") => Value::Null,
            Some("array") => {
                if let Some(items) = s["prefixItems"].as_array() {
                    return items
                        .iter()
                        .map(|item| sample(doc, item, all, depth + 1))
                        .collect();
                }
                // Derivation trees nest without end, so deep arrays stay empty.
                if depth > 8 {
                    return json!([]);
                }
                json!([sample(doc, &s["items"], all, depth + 1)])
            }
            _ => {
                let mut m = Map::new();
                if depth > 16 {
                    return Value::Object(m);
                }
                let required: BTreeSet<&str> = s["required"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                for (k, v) in s["properties"].as_object().into_iter().flatten() {
                    if all || required.contains(k.as_str()) {
                        m.insert(k.clone(), sample(doc, v, all, depth + 1));
                    }
                }
                Value::Object(m)
            }
        }
    }

    fn check<T: serde::de::DeserializeOwned>(doc: &Value, name: &str) {
        let schema = &doc["components"]["schemas"][name];
        assert!(schema.is_object(), "schema {name} is not described");
        for all in [false, true] {
            let v = sample(doc, schema, all, 0);
            if let Err(e) = serde_json::from_value::<T>(v.clone()) {
                panic!(
                    "schema {name} ({} members): {e}\n{v:#}",
                    if all { "all" } else { "required" }
                );
            }
        }
    }

    #[test]
    fn typed_bodies_read_the_described_schemas() {
        use crate::types::*;
        let doc = openapi();
        check::<crate::types::Commit>(&doc, "Commit");
        check::<CommitList>(&doc, "CommitList");
        check::<ReceiptBody>(&doc, "Receipt");
        check::<crate::types::Task>(&doc, "Task");
        check::<DatasetInfo>(&doc, "DatasetInfo");
        check::<ServerInfo>(&doc, "ServerInfo");
        check::<Whoami>(&doc, "Whoami");
        check::<CommitResponse>(&doc, "CommitResponse");
        check::<DatasetList>(&doc, "DatasetList");
        use crate::admin_types::*;
        check::<SchemaSummary>(&doc, "SchemaSummary");
        check::<DatasetStats>(&doc, "DatasetStats");
        check::<FusekiStats>(&doc, "FusekiStats");
        check::<StoredQuery>(&doc, "StoredQuery");
        check::<StoredQueryList>(&doc, "StoredQueryList");
        check::<BackupList>(&doc, "BackupList");
        check::<BackupFiles>(&doc, "BackupFiles");
        check::<SnapshotRequest>(&doc, "SnapshotRequest");
        check::<BranchCreate>(&doc, "BranchCreate");
        check::<SnapshotList>(&doc, "SnapshotList");
        check::<NamedSnapshot>(&doc, "NamedSnapshot");
        check::<BranchList>(&doc, "BranchList");
        check::<Branch>(&doc, "Branch");
        check::<Diff>(&doc, "Diff");
        check::<ChangeFeed>(&doc, "ChangeFeed");
        check::<CloneRequest>(&doc, "CloneRequest");
        check::<BranchPatch>(&doc, "BranchPatch");
        check::<BranchSettings>(&doc, "BranchSettings");
        check::<MergeRequest>(&doc, "MergeRequest");
        check::<PickRequest>(&doc, "PickRequest");
        check::<MergeResult>(&doc, "MergeResult");
        check::<ConflictReport>(&doc, "ConflictReport");
        check::<TextHits>(&doc, "TextHits");
        check::<TextStatus>(&doc, "TextStatus");
        check::<TextConfig>(&doc, "TextConfig");
        check::<VectorStatus>(&doc, "VectorStatus");
        check::<VectorIndexStatus>(&doc, "VectorIndexStatus");
        check::<VectorIndexConfig>(&doc, "VectorIndexConfig");
        check::<VectorIndexCreated>(&doc, "VectorIndexCreated");
        check::<LinkEntitiesRequest>(&doc, "LinkEntitiesRequest");
        check::<LinkEntitiesResult>(&doc, "LinkEntitiesResult");
        check::<RecallRequest>(&doc, "RecallRequest");
        check::<RecallResult>(&doc, "RecallResult");
        check::<ReasoningStatus>(&doc, "ReasoningStatus");
        check::<ReasonRequest>(&doc, "ReasonRequest");
        check::<AutoReasonRequest>(&doc, "AutoReasonRequest");
        check::<QueryReasoningSetting>(&doc, "QueryReasoningSetting");
        check::<RdfsStatus>(&doc, "RdfsStatus");
        check::<RdfsRequest>(&doc, "RdfsRequest");
        check::<InferenceExplainRequest>(&doc, "InferenceExplainRequest");
        check::<Explanation>(&doc, "Explanation");
        check::<ValidationStatus>(&doc, "ValidationStatus");
        check::<ValidationConfigRequest>(&doc, "ValidationConfigRequest");
        check::<ShexReport>(&doc, "ShexReport");
        check::<DatasetSettings>(&doc, "DatasetSettings");
        check::<SettingsKind>(&doc, "SettingsKind");
        check::<DatasetQuota>(&doc, "DatasetQuota");
        check::<QuotaRequest>(&doc, "QuotaRequest");
        check::<CompactionStatus>(&doc, "CompactionStatus");
        check::<CompactionPolicy>(&doc, "CompactionPolicy");
        check::<TieringStatus>(&doc, "TieringStatus");
    }

    /// The schema of an operation's first 2xx response, including each settings variant.
    fn response_schemas(doc: &Value, op: &Op) -> Vec<String> {
        let o = &doc["paths"][op.path][op.method.as_str().to_ascii_lowercase()];
        let (_, resp) = o["responses"]
            .as_object()
            .unwrap()
            .iter()
            .find(|(k, _)| k.starts_with('2'))
            .unwrap_or_else(|| panic!("{}: no success response", op.id));
        let resp = resolve(doc, resp);
        let schema = &resp["content"]["application/json"]["schema"];
        let name = |v: &Value| {
            v["$ref"]
                .as_str()
                .and_then(|r| r.rsplit('/').next())
                .unwrap_or("?")
                .to_string()
        };
        if schema["type"] == "array" {
            vec![format!("[{}]", name(&schema["items"]))]
        } else if let Some(variants) = schema["anyOf"].as_array() {
            variants.iter().map(name).collect()
        } else {
            vec![name(schema)]
        }
    }

    #[test]
    fn typed_operations_answer_the_typed_schemas() {
        let doc = openapi();
        for (op, schema) in [
            (&JUSTIFY, "JustificationReport"),
            (&GET_COMMIT, "CommitResponse"),
            (&LIST_COMMITS, "CommitList"),
            (&COMPACT, "Task"),
            (&LIST_TASKS, "[Task]"),
            (&GET_TASK, "Task"),
            (&CANCEL_TASK, "Task"),
            (&BACKUP_NQUADS, "Task"),
            (&GET_DATASET, "DatasetInfo"),
            (&LIST_DATASETS, "DatasetList"),
            (&SERVER, "ServerInfo"),
            (&WHOAMI, "Whoami"),
            (&SCHEMA, "SchemaSummary"),
            (&DATASET_STATS, "DatasetStats"),
            (&SERVER_STATS, "FusekiStats"),
            (&LIST_STORED, "StoredQueryList"),
            (&GET_STORED, "StoredQuery"),
            (&PUT_STORED, "StoredQuery"),
            (&DATASET_BACKUPS, "BackupList"),
            (&BACKUP_FILES, "BackupFiles"),
            (&LIST_SNAPSHOTS, "SnapshotList"),
            (&GET_SNAPSHOT, "NamedSnapshot"),
            (&CREATE_SNAPSHOT, "NamedSnapshot"),
            (&LIST_BRANCHES, "BranchList"),
            (&GET_BRANCH, "Branch"),
            (&CREATE_BRANCH, "Branch"),
            (&DIFF, "Diff"),
            (&CHANGES, "ChangeFeed"),
            (&CLONE_DATASET, "Task"),
            (&UPDATE_BRANCH, "Branch"),
            (&UPDATE_BRANCH_SETTINGS, "BranchSettings"),
            (&MERGE, "MergeResult"),
            (&CHERRY_PICK, "MergeResult"),
            (&REVERT, "MergeResult"),
            (&TEXT_SEARCH, "TextHits"),
            (&TEXT_STATUS, "TextStatus"),
            (&PUT_TEXT, "Task"),
            (&REBUILD_TEXT, "Task"),
            (&LIST_VECTORS, "VectorStatus"),
            (&VECTOR_STATUS, "VectorIndexStatus"),
            (&PUT_VECTOR, "VectorIndexCreated"),
            (&REBUILD_VECTOR, "Task"),
            (&LINK_ENTITIES, "LinkEntitiesResult"),
            (&RECALL, "RecallResult"),
            (&GET_REASONING, "ReasoningStatus"),
            (&EXPLAIN_INFERENCE, "Explanation"),
            (&DATASET_SETTINGS, "DatasetSettings"),
            (&GET_TIERING, "TieringStatus"),
        ] {
            assert!(
                response_schemas(&doc, op).iter().any(|s| s == schema),
                "{}: {schema}",
                op.id
            );
        }
    }

    #[test]
    fn layered_kinds_match_every_settings_method() {
        let doc = openapi();
        let allowed: BTreeSet<_> = crate::settings::LAYERED_KINDS.iter().copied().collect();
        for op in [
            &GET_SETTINGS,
            &PUT_SETTINGS,
            &PATCH_SETTINGS,
            &RESET_SETTINGS,
        ] {
            let operation = &doc["paths"][op.path][op.method.as_str().to_ascii_lowercase()];
            let schemas = response_schemas(&doc, op);
            let kinds = operation["x-sparkles-kinds"].as_object().unwrap();
            let layered: BTreeSet<_> = kinds
                .iter()
                .filter_map(|(name, variant)| {
                    let index = variant["responseVariant"].as_u64()? as usize;
                    (schemas[index] == "SettingsKind").then_some(name.as_str())
                })
                .collect();
            assert_eq!(allowed, layered, "{}", op.id);
        }
    }

    #[test]
    fn settings_variants_match_their_kinds() {
        let doc = openapi();
        for (kind, request, response) in [
            ("quota", "QuotaRequest", "DatasetQuota"),
            ("compaction", "CompactionPolicy", "CompactionStatus"),
            ("rdfs", "RdfsRequest", "RdfsStatus"),
            ("reason-auto", "AutoReasonRequest", "ReasoningStatus"),
            (
                "reason-query",
                "QueryReasoningSetting",
                "QueryReasoningSetting",
            ),
            ("validation", "ValidationConfigRequest", "ValidationStatus"),
            ("index", "", "SettingsKind"),
        ] {
            for op in [
                &GET_SETTINGS,
                &PUT_SETTINGS,
                &RESET_SETTINGS,
                &PATCH_SETTINGS,
            ] {
                if (kind == "reason-auto" && op.method == Method::GET)
                    || (kind != "index" && op.method == Method::PATCH)
                {
                    continue;
                }
                let operation = &doc["paths"][op.path][op.method.as_str().to_ascii_lowercase()];
                let variants = &operation["x-sparkles-kinds"][kind];
                if kind == "validation" && op.method == Method::DELETE {
                    assert!(variants["media"]["response"]["204"].is_array());
                    continue;
                }
                let index = variants["responseVariant"].as_u64().unwrap() as usize;
                assert_eq!(
                    response_schemas(&doc, op)[index],
                    response,
                    "{} {kind}",
                    op.id
                );
                if op.method == Method::PUT && !request.is_empty() {
                    let index = variants["requestVariant"].as_u64().unwrap() as usize;
                    let schema = &operation["requestBody"]["content"]["application/json"]["schema"];
                    assert_eq!(
                        schema["anyOf"][index]["$ref"],
                        format!("#/components/schemas/{request}")
                    );
                }
            }
        }
    }

    #[test]
    fn history_mutation_success_contracts() {
        let doc = openapi();
        for (op, status, schema) in [
            (&CREATE_SNAPSHOT, "200", "NamedSnapshot"),
            (&CREATE_SNAPSHOT, "201", "NamedSnapshot"),
            (&CREATE_BRANCH, "201", "Branch"),
        ] {
            let operation = &doc["paths"][op.path][op.method.as_str().to_ascii_lowercase()];
            let response = resolve(&doc, &operation["responses"][status]);
            assert_eq!(
                response["content"]["application/json"]["schema"]["$ref"],
                format!("#/components/schemas/{schema}"),
                "{} {status}",
                op.id
            );
        }
        for (op, schema) in [
            (&CREATE_SNAPSHOT, "SnapshotRequest"),
            (&CREATE_BRANCH, "BranchCreate"),
        ] {
            let operation = &doc["paths"][op.path][op.method.as_str().to_ascii_lowercase()];
            let body = resolve(&doc, &operation["requestBody"]);
            assert_eq!(
                body["content"]["application/json"]["schema"]["$ref"],
                format!("#/components/schemas/{schema}")
            );
        }
        for op in [&DELETE_SNAPSHOT, &DELETE_BRANCH] {
            let operation = &doc["paths"][op.path][op.method.as_str().to_ascii_lowercase()];
            assert!(operation["responses"]["204"].is_object(), "{}", op.id);
        }
    }

    /// The run answers with its task, and its dry run with a report.
    #[test]
    fn a_reasoning_run_and_its_preview_have_their_own_status() {
        let doc = openapi();
        let operation = &doc["paths"][REASON.path]["post"];
        for (status, schema) in [("200", "DryRunReport"), ("202", "Task")] {
            let response = resolve(&doc, &operation["responses"][status]);
            assert_eq!(
                response["content"]["application/json"]["schema"]["$ref"],
                format!("#/components/schemas/{schema}"),
                "{status}"
            );
        }
    }

    #[test]
    fn typed_requests_send_the_described_bodies() {
        let doc = openapi();
        for (op, schema) in [
            (&JUSTIFY, "JustifyRequest"),
            (&CLONE_DATASET, "CloneRequest"),
            (&UPDATE_BRANCH, "BranchPatch"),
            (&UPDATE_BRANCH_SETTINGS, "BranchSettings"),
            (&MERGE, "MergeRequest"),
            (&CHERRY_PICK, "PickRequest"),
            (&REVERT, "PickRequest"),
            (&PUT_TEXT, "TextConfig"),
            (&PUT_VECTOR, "VectorIndexConfig"),
            (&LINK_ENTITIES, "LinkEntitiesRequest"),
            (&RECALL, "RecallRequest"),
            (&REASON, "ReasonRequest"),
            (&EXPLAIN_INFERENCE, "InferenceExplainRequest"),
        ] {
            let operation = &doc["paths"][op.path][op.method.as_str().to_ascii_lowercase()];
            let body = resolve(&doc, &operation["requestBody"]);
            assert_eq!(
                body["content"]["application/json"]["schema"]["$ref"],
                format!("#/components/schemas/{schema}"),
                "{}",
                op.id
            );
        }
        for op in [&MERGE, &CHERRY_PICK, &REVERT] {
            let operation = &doc["paths"][op.path][op.method.as_str().to_ascii_lowercase()];
            let accepted = resolve(&doc, &operation["responses"]["202"]);
            assert_eq!(
                accepted["content"]["application/json"]["schema"]["$ref"],
                "#/components/schemas/Task",
                "{}",
                op.id
            );
        }
        for op in [&DELETE_TEXT, &DELETE_VECTOR, &RESET_SETTINGS] {
            let operation = &doc["paths"][op.path][op.method.as_str().to_ascii_lowercase()];
            assert!(operation["responses"]["204"].is_object(), "{}", op.id);
        }
    }

    #[test]
    fn generated_admin_models_are_current() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let result = std::process::Command::new("python3")
            .arg(root.join("scripts/client-types.py"))
            .arg("--check")
            .output()
            .expect("checking generated admin models requires Python 3 and rustfmt");
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn paths_fill_and_encode() {
        assert_eq!(GSP_GET.fill(&[("ds", "my ds")]).unwrap(), "/my%20ds/data");
        assert_eq!(
            GET_COMMIT
                .fill(&[("ds", "a/b"), ("reference", "commit:4")])
                .unwrap(),
            "/api/v1/datasets/a%2Fb/commits/commit%3A4"
        );
        assert!(GET_COMMIT.fill(&[("ds", "a")]).is_err());
    }
}

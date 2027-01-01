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
            | "extractOntologyModule"
            | "listCommunityMemberships" => &[],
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
/// The header that proves a worker's lease of a job.
const LEASE_HEADERS: &[&str] = &["Sparkles-Job-Lease"];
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
    &["after", "limit", "wait", "graph"]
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

// durable jobs, their recurring definitions and their deliveries
op!(
    LIST_JOBS,
    "listJobs",
    GET,
    "/api/v1/datasets/{ds}/jobs",
    &["state", "definition", "limit", "cursor"]
);
op!(
    SUBMIT_JOB,
    "submitJob",
    POST,
    "/api/v1/datasets/{ds}/jobs",
    &[],
    &[],
    JSON_BODY
);
op!(
    CLAIM_JOB,
    "claimJob",
    POST,
    "/api/v1/datasets/{ds}/jobs/claim",
    &[],
    &[],
    JSON_BODY
);
op!(
    RECOVER_JOBS,
    "recoverJobs",
    POST,
    "/api/v1/datasets/{ds}/jobs/recover",
    &[],
    &[],
    JSON_BODY
);
op!(
    LIST_JOB_DELIVERIES,
    "listJobDeliveries",
    GET,
    "/api/v1/datasets/{ds}/jobs/deliveries",
    &["after", "limit"]
);
op!(
    RESOLVE_JOB_DELIVERY,
    "resolveJobDelivery",
    POST,
    "/api/v1/datasets/{ds}/jobs/deliveries/{id}",
    &[],
    &[],
    JSON_BODY
);
op!(
    LIST_RECURRING_JOBS,
    "listRecurringJobs",
    GET,
    "/api/v1/datasets/{ds}/jobs/recurring"
);
op!(
    PUT_RECURRING_JOB,
    "putRecurringJob",
    PUT,
    "/api/v1/datasets/{ds}/jobs/recurring/{name}",
    &[],
    &[],
    JSON_BODY
);
op!(
    PAUSE_RECURRING_JOB,
    "pauseRecurringJob",
    POST,
    "/api/v1/datasets/{ds}/jobs/recurring/{name}",
    &[],
    &[],
    JSON_BODY
);
op!(
    DELETE_RECURRING_JOB,
    "deleteRecurringJob",
    DELETE,
    "/api/v1/datasets/{ds}/jobs/recurring/{name}"
);
op!(GET_JOB, "getJob", GET, "/api/v1/datasets/{ds}/jobs/{id}");
op!(
    CANCEL_JOB,
    "cancelJob",
    POST,
    "/api/v1/datasets/{ds}/jobs/{id}/cancel"
);
op!(
    RETRY_JOB,
    "retryJob",
    POST,
    "/api/v1/datasets/{ds}/jobs/{id}/retry",
    &[],
    &[],
    JSON_BODY
);
op!(
    RENEW_JOB,
    "renewJobLease",
    POST,
    "/api/v1/datasets/{ds}/jobs/{id}/renew",
    &[],
    LEASE_HEADERS,
    JSON_BODY
);
op!(
    PUBLISH_JOB,
    "publishJob",
    POST,
    "/api/v1/datasets/{ds}/jobs/{id}/publish",
    &[],
    LEASE_HEADERS,
    JSON_BODY
);
op!(
    FAIL_JOB,
    "failJob",
    POST,
    "/api/v1/datasets/{ds}/jobs/{id}/fail",
    &[],
    LEASE_HEADERS,
    JSON_BODY
);

// GraphRAG: communities and their reports
op!(
    GET_GRAPHRAG,
    "getGraphrag",
    GET,
    "/api/v1/datasets/{ds}/ai/graphrag",
    &["config"]
);
op!(
    BUILD_GRAPHRAG,
    "buildGraphrag",
    POST,
    "/api/v1/datasets/{ds}/ai/graphrag/build",
    &["config"],
    &[],
    JSON_BODY
);
op!(
    REFRESH_GRAPHRAG,
    "refreshGraphrag",
    POST,
    "/api/v1/datasets/{ds}/ai/graphrag/refresh",
    &["config"],
    &[],
    JSON_BODY
);
op!(
    CONFIRM_GRAPHRAG,
    "confirmGraphrag",
    POST,
    "/api/v1/datasets/{ds}/ai/graphrag/confirm",
    &["config"],
    &[],
    JSON_BODY
);
op!(
    MIGRATE_GRAPHRAG,
    "migrateGraphrag",
    POST,
    "/api/v1/datasets/{ds}/ai/graphrag/migrate"
);
op!(
    LIST_COMMUNITIES,
    "listCommunities",
    GET,
    "/api/v1/datasets/{ds}/ai/graphrag/communities",
    &["config"]
);
op!(
    GET_COMMUNITY,
    "getCommunity",
    GET,
    "/api/v1/datasets/{ds}/ai/graphrag/community",
    &["iri", "config"]
);
op!(
    COMMUNITY_MEMBERSHIPS,
    "listCommunityMemberships",
    POST,
    "/api/v1/datasets/{ds}/ai/graphrag/memberships",
    &["config"],
    &[],
    JSON_BODY
);
op!(
    REVIEW_COMMUNITY_REPORT,
    "reviewCommunityReport",
    POST,
    "/api/v1/datasets/{ds}/ai/graphrag/review",
    &["config"],
    &[],
    JSON_BODY
);

// change requests and merge requests
op!(
    LIST_CHANGE_REQUESTS,
    "listChangeRequests",
    GET,
    "/api/v1/datasets/{ds}/change-requests",
    &["vocabulary", "state", "limit", "after"]
);
op!(
    CREATE_CHANGE_REQUEST,
    "createChangeRequest",
    POST,
    "/api/v1/datasets/{ds}/change-requests",
    &[],
    &[],
    JSON_BODY
);
op!(
    GET_CHANGE_REQUEST,
    "getChangeRequest",
    GET,
    "/api/v1/datasets/{ds}/change-requests/{id}"
);
op!(
    UPDATE_CHANGE_REQUEST,
    "updateChangeRequest",
    PATCH,
    "/api/v1/datasets/{ds}/change-requests/{id}",
    &[],
    &[],
    JSON_BODY
);
op!(
    REVIEW_CHANGE_REQUEST,
    "reviewChangeRequest",
    POST,
    "/api/v1/datasets/{ds}/change-requests/{id}/reviews",
    &[],
    &[],
    JSON_BODY
);
op!(
    MERGE_CHANGE_REQUEST,
    "mergeChangeRequest",
    POST,
    "/api/v1/datasets/{ds}/change-requests/{id}/merge",
    &[],
    &[],
    JSON_BODY
);
op!(
    LIST_MERGE_REQUESTS,
    "listMergeRequests",
    GET,
    "/api/v1/datasets/{ds}/merge-requests"
);
op!(
    CREATE_MERGE_REQUEST,
    "createMergeRequest",
    POST,
    "/api/v1/datasets/{ds}/merge-requests",
    &[],
    &[],
    JSON_BODY
);
op!(
    GET_MERGE_REQUEST,
    "getMergeRequest",
    GET,
    "/api/v1/datasets/{ds}/merge-requests/{id}"
);
op!(
    UPDATE_MERGE_REQUEST,
    "updateMergeRequest",
    PATCH,
    "/api/v1/datasets/{ds}/merge-requests/{id}",
    &[],
    &[],
    JSON_BODY
);
op!(
    REVIEW_MERGE_REQUEST,
    "reviewMergeRequest",
    POST,
    "/api/v1/datasets/{ds}/merge-requests/{id}/reviews",
    &[],
    &[],
    JSON_BODY
);
op!(
    MERGE_MERGE_REQUEST,
    "mergeMergeRequest",
    POST,
    "/api/v1/datasets/{ds}/merge-requests/{id}/merge",
    &[],
    &[],
    JSON_BODY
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
    &LIST_JOBS,
    &SUBMIT_JOB,
    &CLAIM_JOB,
    &RECOVER_JOBS,
    &LIST_JOB_DELIVERIES,
    &RESOLVE_JOB_DELIVERY,
    &LIST_RECURRING_JOBS,
    &PUT_RECURRING_JOB,
    &PAUSE_RECURRING_JOB,
    &DELETE_RECURRING_JOB,
    &GET_JOB,
    &CANCEL_JOB,
    &RETRY_JOB,
    &RENEW_JOB,
    &PUBLISH_JOB,
    &FAIL_JOB,
    &GET_GRAPHRAG,
    &BUILD_GRAPHRAG,
    &REFRESH_GRAPHRAG,
    &CONFIRM_GRAPHRAG,
    &MIGRATE_GRAPHRAG,
    &LIST_COMMUNITIES,
    &GET_COMMUNITY,
    &COMMUNITY_MEMBERSHIPS,
    &REVIEW_COMMUNITY_REPORT,
    &LIST_CHANGE_REQUESTS,
    &CREATE_CHANGE_REQUEST,
    &GET_CHANGE_REQUEST,
    &UPDATE_CHANGE_REQUEST,
    &REVIEW_CHANGE_REQUEST,
    &MERGE_CHANGE_REQUEST,
    &LIST_MERGE_REQUESTS,
    &CREATE_MERGE_REQUEST,
    &GET_MERGE_REQUEST,
    &UPDATE_MERGE_REQUEST,
    &REVIEW_MERGE_REQUEST,
    &MERGE_MERGE_REQUEST,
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
            | "extractOntologyModule"
            | "listCommunityMemberships" => true,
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
                    ("id", "item"),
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
            &COMMUNITY_MEMBERSHIPS,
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

    #[test]
    fn handwritten_models_read_the_described_schemas() {
        use crate::{graphrag::*, jobs::*, proposals::*, retention::*};
        let doc = openapi();
        check::<JobSubmitted>(&doc, "JobSubmitted");
        check::<JobRuns>(&doc, "JobRuns");
        check::<JobRun>(&doc, "JobRun");
        check::<JobClaimed>(&doc, "JobClaimed");
        check::<JobRenewed>(&doc, "JobRenewed");
        check::<JobPublished>(&doc, "JobPublished");
        check::<JobRecovery>(&doc, "JobRecovery");
        check::<JobDelivery>(&doc, "JobDelivery");
        check::<Vec<JobDelivery>>(&doc, "JobDeliveries");
        check::<RecurringJob>(&doc, "RecurringJob");
        check::<Vec<RecurringJob>>(&doc, "RecurringJobs");
        check::<GraphragStatus>(&doc, "GraphragStatus");
        check::<GraphragCommunities>(&doc, "GraphragCommunities");
        check::<GraphragCommunity>(&doc, "GraphragCommunity");
        check::<GraphragMemberships>(&doc, "GraphragMemberships");
        check::<GraphragMigration>(&doc, "GraphragMigration");
        check::<ReportReviewed>(&doc, "GraphragReviewResult");
        check::<ChangeRequestList>(&doc, "ChangeRequestList");
        check::<ChangeRequest>(&doc, "ChangeRequest");
        check::<MergeProposalList>(&doc, "MergeProposalList");
        check::<MergeProposal>(&doc, "MergeProposal");
        check::<RetentionStatus>(&doc, "HistoryStatus");
    }

    /// Assert that a request body has the required members of its schema, no member the
    /// schema does not name, and the described types.
    fn fits(doc: &Value, schema: &Value, value: &Value, at: &str) -> Result<(), String> {
        let s = resolve(doc, schema);
        for key in ["oneOf", "anyOf"] {
            if let Some(variants) = s[key].as_array() {
                let fit = variants.iter().any(|v| fits(doc, v, value, at).is_ok());
                return fit
                    .then_some(())
                    .ok_or_else(|| format!("{at}: {value} fits no variant"));
            }
        }
        if let Some(values) = s["enum"].as_array()
            && !values.contains(value)
        {
            return Err(format!("{at}: {value} is not one of {values:?}"));
        }
        let types: Vec<&str> = match &s["type"] {
            Value::String(t) => vec![t],
            Value::Array(ts) => ts.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        let fit = types.is_empty()
            || types.iter().any(|t| match *t {
                "string" => value.is_string(),
                "integer" => value.is_u64() || value.is_i64(),
                "number" => value.is_number(),
                "boolean" => value.is_boolean(),
                "array" => value.is_array(),
                "object" => value.is_object(),
                _ => value.is_null(),
            });
        if !fit {
            return Err(format!("{at}: {value} is not of type {types:?}"));
        }
        for item in value.as_array().into_iter().flatten() {
            fits(doc, &s["items"], item, &format!("{at}[]"))?;
        }
        if let (Some(object), Some(known)) = (value.as_object(), s["properties"].as_object()) {
            for name in s["required"].as_array().into_iter().flatten() {
                if !object.contains_key(name.as_str().unwrap()) {
                    return Err(format!("{at}: {name} is missing"));
                }
            }
            for (name, member) in object {
                let schema = known
                    .get(name)
                    .ok_or_else(|| format!("{at}: {name} is not described"))?;
                fits(doc, schema, member, &format!("{at}.{name}"))?;
            }
        }
        Ok(())
    }

    fn sends(doc: &Value, name: &str, body: &impl serde::Serialize) {
        let schema = &doc["components"]["schemas"][name];
        assert!(schema.is_object(), "schema {name} is not described");
        let value = serde_json::to_value(body).unwrap();
        fits(doc, schema, &value, name).unwrap();
    }

    /// Every member of the handwritten request models, and their least forms.
    #[test]
    fn handwritten_requests_fit_the_described_schemas() {
        use crate::{admin_types::GateOverride, graphrag::*, jobs::*, proposals::*, retention::*};
        let doc = openapi();
        let some = || Some("x".to_string());
        let gate = || Some(GateOverride::new("urgent", vec!["shapes".into()]));

        sends(&doc, "JobSubmission", &JobSubmission::new("d", "k"));
        let job = JobSubmission {
            payload: Some(Map::new()),
            checkpoint: some(),
            inputs: vec![JobInput {
                branch_id: "b".into(),
                seq: 1,
            }],
            expected_revision: some(),
            expected_predecessor: some(),
            message: some(),
            ..JobSubmission::new("d", "k")
        };
        sends(&doc, "JobSubmission", &job);
        sends(&doc, "JobClaim", &JobClaim::default());
        let claim = JobClaim {
            definitions: vec!["d".into()],
        };
        sends(&doc, "JobClaim", &claim);
        sends(&doc, "JobRenew", &JobRenew::default());
        let renew = JobRenew {
            extend_ms: Some(1),
            expected_version: Some(1),
        };
        sends(&doc, "JobRenew", &renew);
        sends(&doc, "JobPublish", &JobPublish::new("u"));
        let publish = JobPublish {
            insert: vec!["q".into()],
            delete: vec!["q".into()],
            checkpoint: some(),
            deliveries: vec![JobEvent {
                destination: "d".into(),
                event_type: "t".into(),
                schema_version: 1,
                payload: json!({}),
                stream: some(),
            }],
            message: some(),
            expected_version: Some(1),
            ..JobPublish::new("u")
        };
        sends(&doc, "JobPublish", &publish);
        sends(&doc, "JobFailure", &JobFailure::default());
        let failure = JobFailure {
            transient: true,
            retry_after_ms: Some(1),
            reason: some(),
            expected_version: Some(1),
        };
        sends(&doc, "JobFailure", &failure);
        for schedule in [
            JobSchedule::Interval { every_ms: 1000 },
            JobSchedule::Cron {
                expression: "0 2 * * *".into(),
            },
        ] {
            let definition = RecurringJobDefinition {
                overlap: Some("skip".into()),
                catch_up: Some(1),
                payload: Some(json!({})),
                ..RecurringJobDefinition::new("d", "p", schedule)
            };
            sends(&doc, "RecurringJobDefinition", &definition);
        }

        sends(&doc, "GraphragReviewRequest", &ReportReview::new("urn:r"));
        let review = ReportReview {
            status: Some("reviewed".into()),
            title: some(),
            summary: some(),
            ..ReportReview::new("urn:r")
        };
        sends(&doc, "GraphragReviewRequest", &review);

        let create = ChangeRequestCreate::new("v", "b", "t");
        sends(&doc, "ChangeRequestCreate", &create);
        let create = ChangeRequestCreate {
            description: some(),
            review: Some(true),
            ..create
        };
        sends(&doc, "ChangeRequestCreate", &create);
        let patch = ChangeRequestPatch {
            title: some(),
            description: some(),
            status: Some("review".into()),
        };
        sends(&doc, "ChangeRequestPatch", &patch);
        for review in [
            ChangeRequestReview::approve(1),
            ChangeRequestReview::request_changes("x"),
            ChangeRequestReview::comment("x"),
        ] {
            sends(&doc, "ChangeRequestReview", &review);
        }
        sends(&doc, "ChangeRequestMerge", &ChangeRequestMerge::default());
        let merge = ChangeRequestMerge {
            message: some(),
            expected_target: Some(1),
            gate_override: gate(),
        };
        sends(&doc, "ChangeRequestMerge", &merge);

        let create = MergeProposalCreate::new("b", "t");
        sends(&doc, "MergeProposalCreate", &create);
        let create = MergeProposalCreate {
            target: some(),
            description: some(),
            review: Some(true),
            ..create
        };
        sends(&doc, "MergeProposalCreate", &create);
        for verdict in ["approve", "changes", "reject", "comment"] {
            let review = MergeProposalReview {
                body: some(),
                ..MergeProposalReview::new(1, verdict)
            };
            sends(&doc, "MergeProposalReview", &review);
        }
        let publish = MergeProposalPublish {
            gate_override: gate(),
            timeout: Some(1.5),
            ..MergeProposalPublish::new(1)
        };
        sends(&doc, "MergeProposalPublish", &publish);

        sends(&doc, "HistoryRequest", &RetentionRequest::default());
        let retention = RetentionRequest {
            window: RetentionWindow {
                keep_commits: Some(1),
                keep_age: Some("7d".into()),
                max_bytes: Some(1.into()),
            },
            schedules: Some(vec![PinSchedule {
                prefix: "p".into(),
                every: "1d".into(),
                keep_last: 1,
            }]),
            catalog: Some(CatalogHorizon {
                keep_commits: Some(1),
                keep_age: Some(1.into()),
            }),
            change_log: Some(ChangeLogSettings {
                enabled: Some(true),
                keep_commits: Some(1),
                keep_age: Some("7d".into()),
                max_bytes: Some("1GiB".into()),
            }),
        };
        sends(&doc, "HistoryRequest", &retention);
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
        } else if let Some(variants) = schema["anyOf"].as_array().or(schema["oneOf"].as_array()) {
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
            (&SUBMIT_JOB, "JobSubmitted"),
            (&LIST_JOBS, "JobRuns"),
            (&GET_JOB, "JobRun"),
            (&CANCEL_JOB, "JobRun"),
            (&RETRY_JOB, "JobSubmitted"),
            (&RECOVER_JOBS, "JobRecovery"),
            (&CLAIM_JOB, "JobClaimed"),
            (&RENEW_JOB, "JobRenewed"),
            (&PUBLISH_JOB, "JobPublished"),
            (&FAIL_JOB, "JobRun"),
            (&LIST_JOB_DELIVERIES, "JobDeliveries"),
            (&RESOLVE_JOB_DELIVERY, "JobDelivery"),
            (&LIST_RECURRING_JOBS, "RecurringJobs"),
            (&PUT_RECURRING_JOB, "RecurringJob"),
            (&PAUSE_RECURRING_JOB, "RecurringJob"),
            (&GET_GRAPHRAG, "GraphragStatus"),
            (&BUILD_GRAPHRAG, "Task"),
            (&REFRESH_GRAPHRAG, "Task"),
            (&MIGRATE_GRAPHRAG, "GraphragMigration"),
            (&LIST_COMMUNITIES, "GraphragCommunities"),
            (&GET_COMMUNITY, "GraphragCommunity"),
            (&COMMUNITY_MEMBERSHIPS, "GraphragMemberships"),
            (&REVIEW_COMMUNITY_REPORT, "GraphragReviewResult"),
            (&LIST_CHANGE_REQUESTS, "ChangeRequestList"),
            (&GET_CHANGE_REQUEST, "ChangeRequest"),
            (&CREATE_CHANGE_REQUEST, "ChangeRequest"),
            (&UPDATE_CHANGE_REQUEST, "ChangeRequest"),
            (&REVIEW_CHANGE_REQUEST, "ChangeRequest"),
            (&MERGE_CHANGE_REQUEST, "MergeResult"),
            (&LIST_MERGE_REQUESTS, "MergeProposalList"),
            (&GET_MERGE_REQUEST, "MergeProposal"),
            (&CREATE_MERGE_REQUEST, "MergeProposal"),
            (&UPDATE_MERGE_REQUEST, "MergeProposal"),
            (&REVIEW_MERGE_REQUEST, "MergeProposal"),
            (&MERGE_MERGE_REQUEST, "MergeResult"),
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
            ("retention", "HistoryRequest", "HistoryStatus"),
        ] {
            for op in [
                &GET_SETTINGS,
                &PUT_SETTINGS,
                &RESET_SETTINGS,
                &PATCH_SETTINGS,
            ] {
                if (kind == "reason-auto" && op.method == Method::GET)
                    || (kind != "index" && op.method == Method::PATCH)
                    || (kind == "retention" && op.method == Method::DELETE)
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
            (&SUBMIT_JOB, "JobSubmission"),
            (&CLAIM_JOB, "JobClaim"),
            (&RENEW_JOB, "JobRenew"),
            (&PUBLISH_JOB, "JobPublish"),
            (&FAIL_JOB, "JobFailure"),
            (&RETRY_JOB, "JobRetry"),
            (&RECOVER_JOBS, "JobRecover"),
            (&RESOLVE_JOB_DELIVERY, "JobDeliveryDecision"),
            (&PUT_RECURRING_JOB, "RecurringJobRequest"),
            (&PAUSE_RECURRING_JOB, "RecurringJobDecision"),
            (&BUILD_GRAPHRAG, "GraphragBuildRequest"),
            (&REFRESH_GRAPHRAG, "GraphragBuildRequest"),
            (&CONFIRM_GRAPHRAG, "GraphragConfirmRequest"),
            (&COMMUNITY_MEMBERSHIPS, "GraphragMembershipsRequest"),
            (&REVIEW_COMMUNITY_REPORT, "GraphragReviewRequest"),
            (&CREATE_CHANGE_REQUEST, "ChangeRequestCreate"),
            (&UPDATE_CHANGE_REQUEST, "ChangeRequestPatch"),
            (&REVIEW_CHANGE_REQUEST, "ChangeRequestReview"),
            (&MERGE_CHANGE_REQUEST, "ChangeRequestMerge"),
            (&CREATE_MERGE_REQUEST, "MergeProposalCreate"),
            (&UPDATE_MERGE_REQUEST, "MergeProposalUpdate"),
            (&REVIEW_MERGE_REQUEST, "MergeProposalReview"),
            (&MERGE_MERGE_REQUEST, "MergeProposalPublish"),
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
        for op in [
            &DELETE_TEXT,
            &DELETE_VECTOR,
            &RESET_SETTINGS,
            &CLAIM_JOB,
            &DELETE_RECURRING_JOB,
        ] {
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

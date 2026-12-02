//! The operations of every API route of `auth::ROUTES`, in the table's order.

use super::{Op, Paths, op, sref};
use axum::http::Method;
use serde_json::{Map, Value as J, json};

const GET: Method = Method::GET;
const HEAD: Method = Method::HEAD;
const POST: Method = Method::POST;
const PUT: Method = Method::PUT;
const DELETE: Method = Method::DELETE;
const PATCH: Method = Method::PATCH;

/// RDF syntaxes the server reads and writes, with whether they are binary.
const RDF: &[(&str, bool)] = &[
    ("text/turtle", false),
    ("application/n-triples", false),
    ("application/n-quads", false),
    ("application/trig", false),
    ("application/ld+json", false),
    ("application/rdf+xml", false),
    ("application/rdf+thrift", true),
    ("application/rdf+protobuf", true),
    ("application/rdf+json", false),
];

/// Result formats of SELECT and ASK beyond the two JSON ones.
const RESULTS: &[(&str, bool)] = &[
    ("application/sparql-results+xml", false),
    ("text/csv", false),
    ("text/tab-separated-values", false),
    ("application/sparql-results+thrift", true),
];

fn text() -> J {
    json!({ "schema": { "type": "string" } })
}

fn binary() -> J {
    json!({ "schema": { "type": "string", "contentMediaType": "application/octet-stream" } })
}

fn media(list: &[(&str, bool)], map: &mut Map<String, J>) {
    for (m, bin) in list {
        map.insert((*m).into(), if *bin { binary() } else { text() });
    }
}

/// RDF documents, as a request or response content map.
fn rdf() -> J {
    let mut m = Map::new();
    media(RDF, &mut m);
    J::Object(m)
}

/// RDF bodies a write reads: the RDF syntaxes and Jena's N3 media types, read as Turtle.
fn rdf_in() -> J {
    let mut m = Map::new();
    media(RDF, &mut m);
    for n3 in ["text/rdf+n3", "text/n3", "application/n3"] {
        m.insert(n3.into(), text());
    }
    J::Object(m)
}

/// Every response format of a SPARQL query: results for SELECT and ASK, RDF for
/// CONSTRUCT and DESCRIBE.
fn query_results() -> J {
    let mut m = Map::new();
    m.insert(
        "application/sparql-results+json".into(),
        json!({ "schema": sref("SparqlResults") }),
    );
    m.insert(
        "application/x-sparkles+json".into(),
        json!({ "schema": sref("SparklesResult") }),
    );
    media(RESULTS, &mut m);
    media(RDF, &mut m);
    J::Object(m)
}

fn s() -> J {
    json!({ "type": "string" })
}

fn str_enum(values: &[&str]) -> J {
    json!({ "type": "string", "enum": values })
}

fn int() -> J {
    json!({ "type": "integer" })
}

fn boolean() -> J {
    json!({ "type": "boolean" })
}

fn commit_headers() -> J {
    json!({
        "Sparkles-Commit": { "description": "The commit a read saw, or a write produced.", "schema": { "type": "integer" } },
        "Sparkles-Dataset-Id": { "description": "The dataset id.", "schema": { "type": "string" } },
        "Sparkles-Branch": { "description": "The branch, when it is not `main`.", "schema": { "type": "string" } },
        "Sparkles-Branch-Id": { "description": "The branch's id, when it is not `main`.", "schema": { "type": "string" } },
    })
}

/// The parameters of a SPARQL query beyond `query`.
fn query_params(o: Op) -> Op {
    o.params(&[
        "defaultGraphUri",
        "namedGraphUri",
        "format",
        "timeout",
        "queryReasoning",
        "reasoningProfile",
        "maxDerived",
        "at",
        "branch",
        "send",
        "execution",
        "profile",
        "nocache",
        "memoryMb",
        "spillMb",
        "maxRows",
        "maxRowsProduced",
        "maxResultMb",
        "describe",
        "describeLabels",
        "describeReifiers",
        "describeMaxTriples",
        "describeMaxDepth",
        "aggregateErrors",
        "minCommit",
        "minCommitWait",
        "sparklesMinCommit",
        "sparklesMinCommitWait",
        "sparklesDatasetId",
    ])
    .query(
        "force-accept",
        s(),
        "Label the response `text/plain` so a browser shows it.",
    )
}

/// A query's success and error responses.
fn query_responses(o: Op) -> Op {
    o.resp_ref("200", "QueryResults")
        .errors(&[400, 408, 410, 413, 501, 503, 507])
}

fn query_form() -> J {
    json!({
        "type": "object",
        "required": ["query"],
        "additionalProperties": true,
        "properties": {
            "query": { "type": "string" },
            "default-graph-uri": { "type": "array", "items": { "type": "string" } },
            "named-graph-uri": { "type": "array", "items": { "type": "string" } },
        },
        "description": "The query and, optionally, any query-string parameter of the operation.",
    })
}

fn update_form() -> J {
    json!({
        "type": "object",
        "required": ["update"],
        "additionalProperties": true,
        "properties": {
            "update": { "type": "string" },
            "using-graph-uri": { "type": "array", "items": { "type": "string" } },
            "using-named-graph-uri": { "type": "array", "items": { "type": "string" } },
        },
        "description": "The update and, optionally, any query-string parameter of the operation.",
    })
}

/// GET of a query endpoint: the query in `query=`, or the service description.
fn query_get(route: &'static str, id: &str) -> Op {
    let o = op(GET, route, id, "SPARQL", "Run a SPARQL query (GET)")
        .doc("The SPARQL 1.1 Query protocol with `query=`. Without `query`, a request that accepts RDF gets the dataset's SPARQL 1.1 Service Description. HEAD works the same way.")
        .see("per-dataset-sparql-protocol-fuseki-compatible")
        .query("query", s(), "The query. Leave it out for the service description.");
    query_responses(query_params(o))
}

/// POST of a query endpoint: the query as the body or a form.
fn query_post(route: &'static str, id: &str) -> Op {
    let o = op(POST, route, id, "SPARQL", "Run a SPARQL query (POST)")
        .doc("The SPARQL 1.1 Query protocol with an `application/sparql-query` body or a form.")
        .see("per-dataset-sparql-protocol-fuseki-compatible")
        .body_ref("SparqlQuery");
    query_responses(query_params(o))
}

/// The parameters of every write.
fn write_params(o: Op) -> Op {
    analysis_params(o.params(&[
        "branch",
        "timeout",
        "dryRun",
        "changes",
        "receipt",
        "validate",
        "commitMessage",
        "dryRunHeader",
    ])
    .query(
        "validationLimit",
        int(),
        "The most validation results reported when a write is rejected.",
    )
    .query("entailments", boolean(), "Include complete candidate entailment changes in a JSON dry run. Requires dryRun=true."))
}

/// Program and memory controls shared by read-only entailment analyses.
fn analysis_params(o: Op) -> Op {
    o.query(
        "profile",
        s(),
        "The shared reasoning profile. Omit it to use the recorded program.",
    )
    .query("rules", s(), "Jena rule text for the rules profile.")
    .query(
        "inputs",
        s(),
        "JSON AnalysisInputs with dataGraphs, ontologyGraphs, imports and locationMapping.",
    )
    .query(
        "vocabularies",
        s(),
        "A JSON array of built-in vocabulary names.",
    )
    .query(
        "geoDefaultGeometry",
        boolean(),
        "Include GeoSPARQL default geometry inference.",
    )
    .query(
        "maxMemory",
        int(),
        "The analysis memory allowance in bytes, capped at the server budget.",
    )
    .query(
        "maxInferred",
        int(),
        "The most inferred triples, capped at the server reasoning limit.",
    )
    .query("threads", int(), "HTTP uses the server reasoning pool.")
}

/// The answer of a Graph Store write or an upload.
fn write_ok(o: Op, status: &str) -> Op {
    o.resp_ref(status, "WriteDone")
}

fn license_warning() -> J {
    json!({
        "description": "Present under the warn policy when the exported data could not be cleared for redistribution.",
        "schema": str_enum(&["license-policy-warning"]),
    })
}

fn license_task(o: Op) -> Op {
    o.resp_h(
        "202",
        "The task was started. Follow it at `/$/tasks/{id}`.",
        Some(json!({ "application/json": { "schema": sref("Task") } })),
        json!({
            "Location": { "description": "Where to follow the result.", "schema": s() },
            "Sparkles-License-Warning": license_warning(),
        }),
    )
    .errors(&[403])
}

/// The shared responses of `components.responses`.
pub(super) fn shared_responses() -> Map<String, J> {
    let mut m = Map::new();
    m.insert(
        "QueryResults".into(),
        json!({
            "description": "The results, negotiated with `Accept` or `format`: results for SELECT and ASK, RDF for CONSTRUCT and DESCRIBE.",
            "headers": commit_headers(),
            "content": query_results(),
        }),
    );
    m.insert(
        "GraphRead".into(),
        json!({
            "description": "The graph, or the whole dataset.",
            "headers": {
                "ETag": { "description": "A weak tag naming the commit and the serialization.", "schema": { "type": "string" } },
                "Sparkles-Commit": { "description": "The commit read.", "schema": { "type": "integer" } },
                "Sparkles-License-Warning": license_warning(),
            },
            "content": rdf(),
        }),
    );
    m.insert(
        "WriteDone".into(),
        json!({
            "description": "The write's count, with a receipt when asked, or a dry run's report. A dry run with `Accept: application/rdf-patch` gets the change as RDF Patch.",
            "headers": commit_headers(),
            "content": {
                "application/json": { "schema": { "anyOf": [sref("WriteCount"), sref("Receipt"), sref("DryRunReport")] } },
                "application/rdf-patch": { "schema": { "type": "string" } },
            },
        }),
    );
    m.insert(
        "TaskStarted".into(),
        json!({
            "description": "The task was started. Follow it at `/$/tasks/{id}`.",
            "headers": {
                "Location": { "description": "Where to follow the result.", "schema": { "type": "string" } },
            },
            "content": { "application/json": { "schema": sref("Task") } },
        }),
    );
    m
}

/// The shared request bodies of `components.requestBodies`.
pub(super) fn shared_bodies() -> Map<String, J> {
    let mut m = Map::new();
    let mut rdf_and_tables = rdf_in();
    if let Some(m) = rdf_and_tables.as_object_mut() {
        m.insert("text/csv".into(), text());
        m.insert("text/tab-separated-values".into(), text());
    }
    m.insert(
        "RdfData".into(),
        json!({
            "required": true,
            "description": "RDF data in the syntax its `Content-Type` names. Jena's N3 media types are read as Turtle. A `text/csv` or `text/tab-separated-values` body is a table that `mapping` or `base` maps into the graph.",
            "content": rdf_and_tables,
        }),
    );
    m.insert(
        "SparqlQuery".into(),
        json!({
            "required": true,
            "description": "The query, as the body or in a form.",
            "content": {
                "application/sparql-query": { "schema": { "type": "string" } },
                "application/x-www-form-urlencoded": { "schema": query_form() },
            },
        }),
    );
    m
}

fn write_errors(o: Op) -> Op {
    o.errors(&[400, 408, 412, 413, 415, 422, 503, 507])
}

/// The parameters of a Graph Store write whose body is a CSV or TSV table (F19 §2.3).
fn table_params(o: Op) -> Op {
    o.query(
        "mapping",
        s(),
        "A CSV or TSV body: the stored mapping that maps it.",
    )
    .query(
        "base",
        s(),
        "A CSV or TSV body: the default mapping's namespace.",
    )
    .query(
        "key",
        s(),
        "A CSV or TSV body: the column that names each row in the default mapping.",
    )
    .query(
        "source",
        s(),
        "A CSV or TSV body: the file name the mapping reads it as, when the mapping reads several.",
    )
    .query(
        "csvwMode",
        str_enum(&["minimal", "standard"]),
        "A CSVW mapping: standard mode adds the table group, table and row descriptions.",
    )
    .query(
        "csvwCheck",
        str_enum(&["keys", "none"]),
        "A CSVW mapping: check primary and foreign keys (the default in standard mode).",
    )
    .query(
        "lookup",
        boolean(),
        "A CONSTRUCT template: read the dataset's head while mapping.",
    )
}

/// The Graph Store operations of one route, with operation ids `{prefix}Get` and so on.
fn graph_store(p: &mut Paths, route: &'static str, prefix: &str, methods: &[Method], direct: bool) {
    let selector = |o: Op| {
        if direct {
            o
        } else {
            o.params(&["gspGraph", "gspDefault"])
        }
    };
    let read = |m: Method, suffix: &str, summary: &str| {
        let o = op(m, route, &format!("{prefix}{suffix}"), "Graph Store", summary)
            .doc("Reads a graph, or the whole dataset as N-Quads or TriG when no graph is named. The `ETag` names the commit read. The licence policy can refuse the read with `403 license-policy-refused`.")
            .see("per-dataset-sparql-protocol-fuseki-compatible");
        selector(o)
            .params(&[
                "format",
                "at",
                "reasoning",
                "ifMatch",
                "ifNoneMatch",
                "acceptDatetime",
                "minCommit",
                "minCommitWait",
                "sparklesMinCommit",
                "sparklesMinCommitWait",
                "sparklesDatasetId",
            ])
            .param("licensePolicy")
            .resp_ref("200", "GraphRead")
            .resp_h(
                "304",
                "Not modified (`If-None-Match`).",
                None,
                json!({
                    "Sparkles-License-Warning": license_warning(),
                }),
            )
            .errors(&[400, 403, 410, 412, 507])
    };
    for m in methods {
        let o = match *m {
            Method::GET => read(GET, "Get", "Read a graph"),
            Method::HEAD => read(HEAD, "Head", "Read a graph's headers"),
            Method::PUT => {
                let o = op(
                    PUT,
                    route,
                    &format!("{prefix}Put"),
                    "Graph Store",
                    "Replace a graph",
                )
                .see("per-dataset-sparql-protocol-fuseki-compatible")
                .params(&["ifMatch", "ifNoneMatch"])
                .body_ref("RdfData");
                let o = table_params(o);
                let o = write_ok(selector(o), "200").resp("201", "The graph was created.", None);
                write_errors(write_params(o))
            }
            Method::POST => {
                let o = op(
                    POST,
                    route,
                    &format!("{prefix}Post"),
                    "Graph Store",
                    "Add to a graph",
                )
                .see("per-dataset-sparql-protocol-fuseki-compatible")
                .params(&["ifMatch", "ifNoneMatch"])
                .body_ref("RdfData");
                let o = table_params(o);
                let o = write_ok(selector(o), "200").resp("201", "The graph was created.", None);
                write_errors(write_params(o))
            }
            Method::DELETE => {
                let o = op(
                    DELETE,
                    route,
                    &format!("{prefix}Delete"),
                    "Graph Store",
                    "Delete a graph",
                )
                .doc("Deletes the graph. With a `text/csv` or `text/tab-separated-values` body and `mapping` or `base`, removes the mapped triples from the graph instead.")
                .see("per-dataset-sparql-protocol-fuseki-compatible")
                .params(&["ifMatch", "ifNoneMatch"])
                .body(
                    false,
                    "A table whose mapped triples are removed.",
                    json!({ "text/csv": text(), "text/tab-separated-values": text() }),
                );
                let o = table_params(o);
                let o = write_ok(selector(o), "200").resp("204", "The graph was deleted.", None);
                write_errors(write_params(o))
            }
            _ => unreachable!(),
        };
        p.add(o);
    }
}

/// An admin route that reads a dataset setting or status (GET), sets it (PUT) and removes
/// it (DELETE).
#[allow(clippy::too_many_arguments)]
fn setting(
    p: &mut Paths,
    route: &'static str,
    tag: &str,
    noun: &str,
    id: &str,
    status: &str,
    body: &str,
    anchor: &str,
) {
    p.add(
        op(
            GET,
            route,
            &format!("get{id}"),
            tag,
            &format!("Get the {noun}"),
        )
        .see(anchor)
        .json("200", &format!("The {noun}."), status),
    );
    p.add(
        op(
            PUT,
            route,
            &format!("set{id}"),
            tag,
            &format!("Set the {noun}"),
        )
        .see(anchor)
        .json_body(true, body)
        .json("200", &format!("The new {noun}."), status)
        .errors(&[400, 409]),
    );
    let delete = op(
        DELETE,
        route,
        &format!("delete{id}"),
        tag,
        &format!("Remove the {noun}"),
    )
    .see(anchor);
    // write-time validation answers 204; the others answer with the status after it
    let delete = if route == "/$/validation/{ds}" {
        delete.no_content("Removed.")
    } else {
        delete.json("200", &format!("The {noun} after the removal."), status)
    };
    p.add(delete);
}

pub(super) fn add_all(p: &mut Paths) {
    server(p);
    replication(p);
    datasets(p);
    fuseki(p);
    schema(p);
    ontology(p);
    forms(p);
    admin(p);
    queries(p);
    mappings(p);
    algorithms(p);
    graphql(p);
    history(p);
    branches(p);
    search(p);
    settings(p);
    resources(p);
    format_and_mcp(p);
    assist(p);
    backups(p);
    auth(p);
    protocol(p);
    openapi(p);
}

/// Source load and vocabulary management from spec C30.
fn source_manager(p: &mut Paths) {
    let tag = "Catalog";
    let base =
        |method, route, id, summary| op(method, route, id, tag, summary).see("source-manager");
    let write = |operation: Op| {
        operation
            .param("ifMatch")
            .errors(&[400, 403, 404, 408, 409, 412, 413, 502, 503, 507])
    };
    let manifest_commit = |operation: Op| operation.param("commit");
    p.add(
        base(
            GET,
            "/$/sources",
            "listCatalogSources",
            "List catalog sources",
        )
        .doc("Lists source resources and their versions. Needs server admin.")
        .json("200", "Catalog sources.", "ResourceList")
        .errors(&[403, 503]),
    );
    p.add(
        base(
            POST,
            "/$/sources/plan",
            "planCatalogLoad",
            "Plan a source load",
        )
        .doc("Resolves pinned single-graph distributions without downloading. Needs server admin.")
        .json_body(true, "SourceRecipe")
        .json("200", "Resolved plan.", "SourceLoadPlan")
        .errors(&[400, 403, 404, 503]),
    );
    p.add(base(POST, "/$/sources/harvest", "harvestCatalogSources", "Preview harvested catalog entries")
        .doc("Reads supplied metadata and returns source candidates or Qleverfile inputs. Needs server admin.")
        .json_body(true, "SourceHarvestRequest").json("200", "Harvest preview.", "SourceHarvestPreview")
        .errors(&[400, 403, 413]));
    p.add(write(base(POST, "/$/sources/{ds}/load", "loadCatalogSources", "Replace graphs from pinned sources")
        .doc("Verifies downloads and atomically replaces the recipe's named graphs on main. Needs server admin, Query access and Upload access to every target graph.")
        .json_body(true, "SourceRecipe").json("200", "Commit and manifest.", "SourceLoadResult")));
    p.add(manifest_commit(base(GET, "/$/sources/{ds}/manifests/{commit}", "getSourceLoadManifest", "Read a source load manifest")
        .doc("Checks the manifest against its commit annotation. Needs server admin and full Query access on main.")
        .json("200", "Recorded provenance.", "SourceLoadManifest").errors(&[400, 403, 404, 503])));
    p.add(write(manifest_commit(base(POST, "/$/sources/{ds}/manifests/{commit}/reload", "reloadCatalogSources", "Reload graphs from a source manifest")
        .doc("Uses the same pins, checksums and graph targets to make a new replacement commit on main. Needs server admin, full Query access and Upload access to every target graph.")
        .json("200", "Commit and manifest.", "SourceLoadResult"))));
    p.add(
        base(
            GET,
            "/$/resources/{id}/versions/{version}/recipe",
            "getCatalogRecipe",
            "Get a dataset version's recipe",
        )
        .doc("Builds a recipe from the version's graph sources. Needs server admin.")
        .json("200", "Dataset recipe.", "SourceRecipe")
        .errors(&[400, 403, 404, 503]),
    );
    p.add(base(GET, "/$/resources/{id}/versions/{version}/lock", "getSourceImportLock", "Export a pinned import lock")
        .doc("Returns transitive imports in stable order with version record digests. Needs server admin.")
        .json("200", "Import lock.", "SourceImportLock").errors(&[400, 403, 404, 409, 503]));
    p.add(base(POST, "/$/resources/{id}/versions/{version}/lock", "checkSourceImportLock", "Verify a pinned import lock")
        .doc("Checks the document version, pins and digests against the current catalog. Needs server admin.")
        .json_body(true, "SourceImportLock").json("200", "Verified import lock.", "SourceImportLock")
        .errors(&[400, 403, 404, 409, 503]));
    p.add(write(base(POST, "/$/resources/{id}/versions/{version}/bundle/{ds}", "installVocabularyBundle", "Install pinned vocabulary graphs and prefixes")
        .doc("Replaces the named graph of each pinned vocabulary in the bundle and installs its prefixes on main. Needs server admin, Query access and Upload access to every target graph.")
        .json("200", "Commit and manifest.", "SourceLoadResult")));
    p.add(write(base(POST, "/$/resources/{id}/mint/{ds}", "mintVocabularyIri", "Mint a vocabulary IRI")
        .doc("Uses the vocabulary's policy and records the reservation in a dedicated graph on main. Needs Query access to the whole dataset and Update access to the reservation graph.")
        .json_body(true, "VocabularyIriMintRequest").json("200", "Reserved IRI and commit.", "VocabularyIriReservation")));
}

/// The resource catalog of spec C30.
fn resources(p: &mut Paths) {
    source_manager(p);
    let tag = "Catalog";
    let rdf_or_json = || {
        let mut m = Map::new();
        m.insert(
            "application/json".into(),
            json!({ "schema": sref("ResourceList") }),
        );
        media(RDF, &mut m);
        J::Object(m)
    };
    let format = json!({ "type": "string", "enum": ["json", "turtle", "ntriples", "nquads", "trig", "rdfxml", "jsonld"] });
    let etag = json!({ "ETag": { "description": "The resource's entity tag.", "schema": s() } });
    p.add(
        op(GET, "/$/resources", "listResources", tag, "List the resource catalog")
            .doc("Every source, vocabulary and dataset resource of the server with its versions, as JSON, or the catalog in DCAT 3 with PROV-O, SPDX, VANN and VoID on `Accept` or `format=`. Needs server `admin`.")
            .see("resource-catalog")
            .query("format", format.clone(), "`json`, or the RDF syntax of the description. `Accept` decides when it is left out.")
            .resp("200", "The catalog.", Some(rdf_or_json()))
            .errors(&[400, 503]),
    );
    p.add(
        op(POST, "/$/resources", "createResource", tag, "Add a resource")
            .doc("Adds a resource with any initial versions, which may reference earlier ones in the list. A `mirrored` or `synced` ownership policy is refused, since this build keeps owned resources. Needs server `admin`.")
            .see("resource-catalog")
            .json_body(true, "ResourceCreate")
            .resp_h("201", "The resource, with `Location`.", Some(json!({ "application/json": { "schema": sref("Resource") } })), json!({
                "ETag": { "description": "The resource's entity tag.", "schema": s() },
                "Location": { "description": "The resource's route.", "schema": s() },
            }))
            .errors(&[400, 403, 404, 409, 503]),
    );
    p.add(
        op(GET, "/$/resources/{id}", "getResource", tag, "Get a resource")
            .doc("The resource with its `ETag`, or its description in DCAT on `Accept` or `format=`. Needs server `admin`.")
            .see("resource-catalog")
            .query("format", format, "`json`, or the RDF syntax of the description.")
            .resp_h("200", "The resource.", Some({
                let mut m = Map::new();
                m.insert("application/json".into(), json!({ "schema": sref("Resource") }));
                media(RDF, &mut m);
                J::Object(m)
            }), etag.clone())
            .errors(&[400, 404, 503]),
    );
    p.add(
        op(PUT, "/$/resources/{id}", "replaceResource", tag, "Replace a resource's description")
            .doc("Replaces the descriptive members. The kind stays, and `versions` is refused, since versions are added and removed on their own routes. A change of the licences withdraws the acceptance of restricted terms. Needs server `admin`.")
            .see("resource-catalog")
            .param("ifMatch")
            .json_body(true, "ResourceUpdate")
            .resp_h("200", "The resource.", Some(json!({ "application/json": { "schema": sref("Resource") } })), etag.clone())
            .errors(&[400, 403, 404, 409, 412, 503]),
    );
    p.add(
        op(DELETE, "/$/resources/{id}", "deleteResource", tag, "Remove a resource")
            .doc("Removes a resource that no version of another resource references (`409 resource-in-use` otherwise). Needs server `admin`.")
            .see("resource-catalog")
            .param("ifMatch")
            .no_content("Removed.")
            .errors(&[403, 404, 409, 412, 503]),
    );
    p.add(
        op(POST, "/$/resources/{id}/versions", "addResourceVersion", tag, "Add a version")
            .doc("Adds a version, which never changes afterwards. Its imports and graph sources pin versions that exist. Needs server `admin`.")
            .see("resource-catalog")
            .json_body(true, "ResourceVersionInput")
            .resp_h("201", "The resource with the new version.", Some(json!({ "application/json": { "schema": sref("Resource") } })), etag.clone())
            .errors(&[400, 403, 404, 409, 503]),
    );
    p.add(
        op(DELETE, "/$/resources/{id}/versions/{version}", "deleteResourceVersion", tag, "Remove a version")
            .doc("Removes a version that nothing references (`409 resource-in-use` otherwise). Needs server `admin`.")
            .see("resource-catalog")
            .no_content("Removed.")
            .errors(&[403, 404, 409, 503]),
    );
    p.add(
        op(POST, "/$/resources/{id}/acceptance", "acceptResourceTerms", tag, "Accept restricted terms")
            .doc("Records the caller's acceptance of the resource's restricted terms, with the licences it accepts. A resource without restricted terms is `409 not-restricted`. Needs server `admin`.")
            .see("resource-licences")
            .resp_h("200", "The resource.", Some(json!({ "application/json": { "schema": sref("Resource") } })), etag.clone())
            .errors(&[403, 404, 409, 503]),
    );
    p.add(
        op(
            DELETE,
            "/$/resources/{id}/acceptance",
            "withdrawResourceTerms",
            tag,
            "Withdraw an acceptance",
        )
        .doc("Withdraws the acceptance of the resource's terms. Needs server `admin`.")
        .see("resource-licences")
        .resp_h(
            "200",
            "The resource.",
            Some(json!({ "application/json": { "schema": sref("Resource") } })),
            etag,
        )
        .errors(&[403, 404, 503]),
    );
    p.add(
        op(GET, "/$/resources/{id}/license", "getResourceLicense", tag, "Get a version's licence obligations")
            .doc("The licences that apply to a version, propagated through its imports and its graphs' sources, the class of each graph, whether the data may be redistributed and the verdict of the licence gate under `serve --license-policy`. Needs server `admin`.")
            .see("resource-licences")
            .query("version", s(), "The version; the current version by default.")
            .json("200", "The report.", "LicenseReport")
            .errors(&[404, 503]),
    );
    p.add(
        op(GET, "/$/resources/{id}/notice", "getResourceNotice", tag, "Get a version's NOTICE")
            .doc("The NOTICE of a version as plain text, with each licence, its attribution, its page and the graphs it covers. Needs server `admin`.")
            .see("resource-licences")
            .query("version", s(), "The version; the current version by default.")
            .resp("200", "The NOTICE.", Some(json!({ "text/plain": { "schema": s() } })))
            .errors(&[404, 503]),
    );
    p.add(
        op(GET, "/$/resources/{id}/header", "getVocabularyHeader", tag, "Read a vocabulary's header")
            .doc("Reads the `owl:Ontology` or `skos:ConceptScheme` header of each graph that holds the vocabulary, under the caller's grants and the server's query timeout and budgets, and lists where it disagrees with the current version's record. Changes nothing. Needs server `admin`.")
            .see("vocabulary-resources")
            .json("200", "The headers.", "VocabularyHeader")
            .errors(&[404, 409, 503]),
    );
    p.add(
        op(GET, "/$/resources/{id}/recipes", "getVocabularyRecipes", tag, "Export PURL or w3id redirection recipes")
            .doc("Generates Apache `.htaccess` rules (for `w3id.org` or a self-hosted domain) or PURL redirection recipes for a vocabulary resource's hosted namespaces and version IRIs. Representation negotiation is delegated to Sparkles. Returns `text/plain` by default or JSON on `Accept: application/json` or `format=json`. Needs server `admin`.")
            .see("linked-data-publishing")
            .query("kind", str_enum(&["w3id", "htaccess", "purl"]), "Recipe target (`w3id` by default).")
            .query("base", s(), "Public `http(s)` base URL of this Sparkles server.")
            .query("mount", s(), "Optional `.htaccess` directory mount to strip from `RewriteRule` patterns (defaults to the shared first path segment for `w3id`, or site root for `htaccess`).")
            .query("format", str_enum(&["text", "json"]), "Response format (`text` by default).")
            .resp_h("200", "The generated recipe.", Some(json!({
                "text/plain": text(),
                "application/json": { "schema": sref("RecipeExport") },
            })), json!({
                "Vary": { "description": "`Accept`.", "schema": s() },
            }))
            .errors(&[400, 404, 409, 503]),
    );
    p.add(
        op(POST, "/$/resources/{id}/install/{ds}", "installVocabularyPrefixes", tag, "Install a vocabulary's prefixes")
            .doc("Binds the namespaces of the vocabulary and of the vocabularies its current version imports as prefixes of the dataset in one settings write, which honours the operator's locks and the prefix limit. A prefix the dataset binds to another IRI is `409 prefix-conflict` unless `replace=true`. Needs `admin` on the dataset.")
            .see("vocabulary-resources")
            .query("replace", boolean(), "Rebind prefixes that the dataset binds to other IRIs.")
            .json("200", "What the write bound.", "PrefixInstall")
            .errors(&[400, 403, 404, 409, 503]),
    );
    let ld_content = || {
        json!({
            "text/html": text(),
            "text/turtle": text(),
            "application/ld+json": text(),
            "application/rdf+xml": text(),
            "application/n-triples": text(),
        })
    };
    let ld_headers = json!({
        "Vary": { "description": "`Accept`.", "schema": s() },
        "Link": { "description": "Alternate representation links (and `rel=\"original\"` for historical snapshots of live IRIs).", "schema": s() },
        "Sparkles-Describe-Truncated": { "description": "`true` when the bounded DESCRIBE reached its triple or term limit.", "schema": s() },
        "Sparkles-At": { "description": "Resolved point-in-time selector when reading a single dataset's pinned snapshot or historical state.", "schema": s() },
        "Sparkles-Head": { "description": "Current head commit sequence of the resolved dataset when reading a historical state.", "schema": s() },
        "Memento-Datetime": { "description": "HTTP-date timestamp of the resolved historical commit (RFC 7089).", "schema": s() },
        "Content-Security-Policy": { "description": "Script-free Content Security Policy sent on `text/html` responses.", "schema": s() },
        "Sparkles-License-Warning": license_warning(),
    });
    let ld_redirect_headers = json!({
        "Location": { "description": "The document URL for the negotiated representation.", "schema": s() },
        "Vary": { "description": "`Accept`.", "schema": s() },
        "Sparkles-License-Warning": license_warning(),
    });
    let ld_format = str_enum(&["html", "turtle", "jsonld", "rdfxml", "ntriples"]);
    let ld_not_acceptable = json!({ "application/json": { "schema": sref("Error") } });
    let ld_vary_header = json!({
        "Vary": { "description": "`Accept`.", "schema": s() },
    });
    let ld_common = |o: Op| {
        o.see("linked-data-publishing")
            .query("format", ld_format.clone(), "Override `Accept` negotiation (`html`, `turtle`, `jsonld`, `rdfxml` or `ntriples`).")
            .query("version", s(), "Catalog version name to resolve against its pinned snapshot.")
            .param("at")
            .param("describe")
            .param("describeLabels")
            .param("describeReifiers")
            .param("describeMaxTriples")
            .param("describeMaxDepth")
            .resp_h("200", "The negotiated HTML or bounded DESCRIBE RDF representation.", Some(ld_content()), ld_headers.clone())
            .resp_h("406", "No supported representation matches `Accept`.", Some(ld_not_acceptable.clone()), ld_vary_header.clone())
            .errors(&[400, 403, 404, 408, 410, 503, 507])
    };
    p.add(
        ld_common(
            op(GET, "/$/ld", "resolveLinkedData", tag, "Resolve a hosted IRI with content negotiation")
                .doc("Resolves an IRI under a hosted vocabulary namespace or configured version IRI. Slash IRIs answer `303 See Other` with `Vary: Accept` to `/$/ld/doc`; hash IRIs answer `200 OK` directly. Shows only data the caller is permitted to read.")
                .query_req("iri", s(), "The absolute IRI to resolve.")
                .resp_h("303", "Redirect from a slash IRI to its negotiated document representation.", None, ld_redirect_headers.clone()),
        ),
    );
    p.add(
        ld_common(
            op(GET, "/$/ld/doc", "getLinkedDataDocument", tag, "Get the document representation of a hosted IRI")
                .doc("Returns the negotiated HTML or bounded `DESCRIBE` RDF representation of a hosted IRI directly with `200 OK` and `Vary: Accept`. Shows only data the caller is permitted to read.")
                .query_req("iri", s(), "The absolute IRI to describe."),
        ),
    );
    p.add(
        ld_common(
            op(GET, "/$/ld/ns/{prefix}", "resolveHostedNamespace", tag, "Resolve a hosted namespace root by prefix")
                .doc("Resolves the namespace IRI owned by `prefix`. Hash namespaces answer `200 OK` directly; slash namespaces answer `303 See Other` with `Vary: Accept`.")
                .resp_h("303", "Redirect from a slash namespace IRI to its negotiated document representation.", None, ld_redirect_headers.clone()),
        ),
    );
    p.add(
        ld_common(
            op(GET, "/$/ld/ns/{prefix}/", "resolveHostedNamespaceSlash", tag, "Resolve a hosted namespace root by prefix with a trailing slash")
                .doc("Resolves the namespace IRI owned by `prefix`, matching PURL partial redirects with an empty suffix. Hash namespaces answer `200 OK` directly; slash namespaces answer `303 See Other` with `Vary: Accept`.")
                .resp_h("303", "Redirect from a slash namespace IRI to its negotiated document representation.", None, ld_redirect_headers.clone()),
        ),
    );
    p.add(
        ld_common(
            op(GET, "/$/ld/ns/{prefix}/{*local}", "resolveHostedTerm", tag, "Resolve a term under a hosted namespace prefix")
                .doc("Resolves `<namespace_iri><local>` for the hosted namespace owned by `prefix`. Slash IRIs answer `303 See Other` with `Vary: Accept`; hash IRIs answer `200 OK` directly.")
                .resp_h("303", "Redirect from a slash IRI to its negotiated document representation.", None, ld_redirect_headers),
        ),
    );
    publication(p);
}

fn publication(p: &mut Paths) {
    let begin = |route, id, title| {
        op(GET, route, id, "Catalog", title)
            .see("linked-data-publishing")
            .errors(&[400, 404, 408, 429, 503, 507])
    };
    let cache = json!({
        "Cache-Control": { "description": "Private, with storage prohibited.", "schema": s() }
    });
    let mut doc_headers = cache.clone();
    doc_headers["Content-Disposition"] = json!({
        "description": "Attachment for a static HTML export when download is true.",
        "schema": s(),
    });
    doc_headers["Content-Security-Policy"] = json!({
        "description": "Script-free Content Security Policy.", "schema": s(),
    });
    doc_headers["Sparkles-License-Warning"] = license_warning();
    for (route, id, title) in [
        (
            "/$/ontology/{ds}/doc",
            "getOntologyDocumentation",
            "Get dataset ontology documentation",
        ),
        (
            "/$/ld/resources/{id}/doc",
            "getCatalogDocumentation",
            "Get catalog resource documentation",
        ),
    ] {
        p.add(
            begin(route, id, title)
                .doc("Generates self-contained HTML from the asserted RDF the caller can query. The licence policy can refuse publication with `403 license-policy-refused`.")
                .query(
                    "iri",
                    s(),
                    "Render one term's documentation instead of the whole scope.",
                )
                .query("download", boolean(), "Download a standalone HTML file.")
                .resp_h(
                    "200",
                    "The generated documentation.",
                    Some(json!({"text/html": text()})),
                    doc_headers.clone(),
                )
                .errors(&[403]),
        );
    }
    let search_schema = json!({
        "type": "object",
        "required": ["total", "hits", "facets"],
        "properties": {
            "total": int(),
            "facets": {"type": "object", "additionalProperties": int()},
            "hits": {"type": "array", "items": {
                "type": "object",
                "required": ["iri", "ontology", "label", "kind", "documentation"],
                "properties": {
                    "iri": s(), "ontology": s(), "label": s(), "documentation": s(),
                    "kind": str_enum(&["class", "property", "individual", "ontology"])
                }
            }}
        }
    });
    p.add(begin("/$/ld/search", "searchCatalogTerms", "Search published terms")
        .doc("Searches the caller's readable catalog terms. Facets count every match in each ontology before paging.")
        .query_req("q", s(), "The search text, at most 1000 bytes.")
        .query("mode", str_enum(&["hybrid", "lexical", "vector", "prefix"]), "Ranking or autocomplete mode. The default is hybrid.")
        .query("ontology", s(), "Repeat or pass comma-separated catalog resource ids.")
        .query("lang", s(), "Preferred label language.")
        .query("limit", int(), "The page size, 1 to 100. The default is 20.")
        .query("offset", int(), "The number of matches to skip. Offset plus limit must be at most 10000.")
        .resp_h("200", "Visible matches and ontology facets.", Some(json!({
            "application/json": { "schema": search_schema }
        })), cache.clone()));

    let ols_reply = |op: Op, description, required: &[&str]| {
        op.resp_h("200", description, Some(json!({
            "application/json": { "schema": { "type": "object", "required": required, "additionalProperties": true } }
        })), cache.clone())
    };
    let ols_page = |op: Op| {
        op.query("page", int(), "The zero-based page number.")
            .query("size", int(), "The page size, 1 to 100. The default is 20.")
            .query("lang", s(), "Preferred label language.")
    };
    p.add(ols_reply(
        begin("/ols4/api", "getOlsIndex", "Discover OLS resources"),
        "Links to the OLS4-compatible endpoints.",
        &["_links"],
    ));
    for (route, id, title) in [
        ("/ols4/api/search", "searchOlsTerms", "Search OLS terms"),
        ("/ols4/api/select", "selectOlsTerms", "Select OLS terms"),
        (
            "/ols4/api/suggest",
            "suggestOlsTerms",
            "Autocomplete OLS labels and synonyms",
        ),
    ] {
        let search = begin(route, id, title)
            .query_req("q", s(), "The search text, at most 1000 bytes.")
            .query("rows", int(), "The page size, 1 to 100. The default is 10.")
            .query(
                "start",
                int(),
                "The number of matches to skip. Start plus rows must be at most 10000.",
            )
            .query(
                "ontology",
                s(),
                "Repeat or pass comma-separated catalog resource ids.",
            )
            .query("type", s(), "Repeat or pass comma-separated entity types.")
            .query("lang", s(), "Preferred label language.")
            .query(
                "queryFields",
                s(),
                "Comma-separated label, synonym, description or identifier fields.",
            )
            .query("obsoletes", boolean(), "Include obsolete terms.");
        let search = if route.ends_with("/suggest") {
            search
        } else {
            search.query("exact", boolean(), "Match complete normalized values only.")
        };
        p.add(ols_reply(
            search,
            "An OLS4 search response.",
            &["response", "responseHeader"],
        ));
    }
    let hal = &["_embedded", "_links", "page"];
    p.add(ols_reply(
        ols_page(begin(
            "/ols4/api/ontologies",
            "listOlsOntologies",
            "List OLS ontologies",
        )),
        "A page of visible catalog ontologies.",
        hal,
    ));
    p.add(ols_reply(
        begin(
            "/ols4/api/ontologies/{id}",
            "getOlsOntology",
            "Get an OLS ontology",
        )
        .query("lang", s(), "Preferred label language."),
        "Visible ontology metadata.",
        &["ontologyId", "config", "_links"],
    ));
    p.add(ols_reply(
        ols_page(begin(
            "/ols4/api/ontologies/{id}/terms",
            "listOlsTerms",
            "List OLS terms",
        ))
        .query("iri", s(), "Filter by an absolute term IRI.")
        .query("short_form", s(), "Filter by the short form.")
        .query("obo_id", s(), "Filter by the OBO identifier."),
        "A page of visible ontology terms.",
        hal,
    ));
    p.add(ols_reply(
        begin(
            "/ols4/api/ontologies/{id}/terms/{iri}",
            "getOlsTerm",
            "Get an OLS term",
        )
        .query("lang", s(), "Preferred label language."),
        "The visible term document.",
        &["iri", "label", "ontology_name", "_links"],
    ));
    p.add(ols_reply(
        ols_page(begin(
            "/ols4/api/ontologies/{id}/terms/{iri}/{relation}",
            "getOlsTermRelations",
            "Browse the asserted OLS hierarchy",
        )),
        "A page of visible parents, children, ancestors or descendants.",
        hal,
    ));
}

/// Editing forms generated from SHACL shapes (U02).
fn ontology(p: &mut Paths) {
    let sel = |o: Op| {
        o.query(
            "graph",
            s(),
            "A graph read: an IRI or `default` (repeatable). The default graph when none is named.",
        )
        .query(
            "imports",
            boolean(),
            "Follow `owl:imports` to graphs of the dataset (the default).",
        )
        .query(
            "mode",
            json!({ "type": "string", "enum": ["lenient", "strict"] }),
            "How the reverse mapping reads the graphs: `lenient` (the default) types undeclared entities from their use, `strict` keeps every triple outside the mapping unmapped.",
        )
    };
    let read = |o: Op| sel(o.param("branch"));
    let object = json!({ "application/json": { "schema": { "type": "object" } } });
    let edited = json!({
        "type": "array",
        "description": "The axioms the edit wrote or removed, at most 10,000, each with its `type`, its functional-style form `ofn` and its JSON form `axiom`, so that a client can undo the edit.",
        "items": { "type": "object", "properties": {
            "type": { "type": "string" }, "ofn": { "type": "string" }, "axiom": { "type": "object" }
        } }
    });
    let selection = json!({
        "graph": { "description": "A graph IRI or `default`, or a list of them." },
        "imports": { "type": "boolean" },
        "mode": { "type": "string", "enum": ["lenient", "strict"] },
    });
    p.add(
        read(op(GET, "/$/ontology/{ds}", "getOntology", "Ontology", "Ontology summary"))
            .doc("The ontology header, the counts of declared entities by kind and of axioms by type in the terminology, the graphs read with the imports that resolved, the triples read, the unmapped triples and the diagnostics of the read. The entity tag names the commit read, and an edit's `If-Match` can name it.")
            .see("ontology")
            .param("at")
            .query("inferences", boolean(), "Also read the materialized inferences while the dataset has them, so that the axioms include the materialized closure. The answer's `inferences` says whether they were read and whether they are stale.")
            .param("ifNoneMatch")
            .query("view", json!({ "type": "string", "enum": ["full", "head"] }), "`full` (the default) or `head`. The head answers the header, the counts of declared entities, the graphs read, the imports and the imports closure from bounded index reads, without mapping the whole graph into axioms, and leaves out `axioms`, `axiomCount`, `triples`, `unmapped`, `diagnostics` and `cached`. Its entity tag also names the commit for an edit's `If-Match`. It refuses `metrics`.")
            .query("metrics", boolean(), "Also stream assertions and return scoped axiom counts, distinct signature entities, a conservative containing DL and bounded EL, QL, RL and DL reports in metrics. Refuses scopes over 1000000 mapped axioms and assertion triples or signature entities. Ordinary summaries omit this work.")
            .resp("200", "The summary.", Some(object.clone()))
            .resp("304", "The summary is still at the tagged commit.", None)
            .errors(&[400, 404, 408]),
    );
    p.add(
        read(op(GET, "/$/ontology/{ds}/axioms", "getOntologyAxioms", "Ontology", "Ontology axioms"))
            .doc("The axioms of the ontology with a type in `type` and mentioning `about`, one page at a time, in functional-style syntax and in their JSON form, or as one functional-style document with `format=ofn`. The assertions the store holds are listed with `assertions=true`. In an asserted listing, `about` an IRI that the ontology neither declares nor uses is `404`. A `classification=kept` listing instead answers `200` with `entity.present: false` and no axioms for a class the kept result does not hold. A kept listing is admitted to the server's query memory pool and counts the rows it builds against the request's memory limit and the pool. A page past the request's limit or the whole pool is `507`, and one that the busy pool cannot take is `503`.")
            .see("ontology")
            .param("at")
            .query("inferences", boolean(), "Also read the materialized inferences while the dataset has them, so that the axioms include the materialized closure. The answer's `inferences` says whether they were read and whether they are stale.")
            .query("type", s(), "Axiom types, comma separated, such as `SubClassOf,EquivalentClasses`.")
            .query("about", s(), "An entity IRI the axioms mention.")
            .query("assertions", boolean(), "Also list the assertions the store holds.")
            .query("format", json!({ "type": "string", "enum": ["json", "ofn"] }), "`json` (the default) or `ofn`.")
            .query("limit", int(), "The most axioms listed, from 1 to 10,000 (100 by default), or to 1,000 with `classification=kept`.")
            .query("offset", int(), "The axioms skipped. With `classification=kept`, a nonzero offset needs `resultId` and `at=commit:N`.")
            .query("classification", json!({ "type": "string", "enum": ["kept"] }), "`kept` lists the axioms that the dataset's kept classification infers instead of the asserted axioms, without classifying on a miss. Each group of several equivalent classes gives an `EquivalentClasses` axiom and each direct parent group a `SubClassOf` axiom between the groups' first classes. The answer has the kept read's `status`, `reason`, `result` and `outcome`, and `axioms` and `total` are null unless the status is `available`. It is `Cache-Control: no-store` and refuses `inferences`, `assertions` and `format=ofn`.")
            .query("elOnly", boolean(), "With `classification=kept`, read the kept EL-only classification.")
            .query("resultId", json!({"type":"string","format":"uuid"}), "With `classification=kept`, the immutable result to read.")
            .resp(
                "200",
                "One page of axioms.",
                Some(json!({
                    "application/json": { "schema": { "type": "object" } },
                    "text/owl-functional": { "schema": { "type": "string" } }
                })),
            )
            .errors(&[400, 404, 408, 503, 507]),
    );
    p.add(
        read(op(GET, "/$/ontology/{ds}/entities", "listOntologyEntities", "Ontology", "Ontology entities"))
            .doc("The entities the ontology declares or, in a lenient read, types by their use, with their kinds, in IRI order and one page at a time.")
            .see("ontology")
            .param("at")
            .query("inferences", boolean(), "Also read the materialized inferences while the dataset has them.")
            .query("kind", s(), "Entity kinds, comma separated, such as `Class,ObjectProperty` (all kinds by default).")
            .query("limit", int(), "The most entities listed, from 1 to 10,000 (100 by default).")
            .query("offset", int(), "The entities skipped.")
            .resp("200", "One page of entities.", Some(object.clone()))
            .errors(&[400, 404, 408]),
    );
    p.add(
        read(op(GET, "/$/ontology/{ds}/entity", "getOntologyEntity", "Ontology", "Ontology entity"))
            .doc("What the ontology says about one entity: its kinds, labels and annotations, and for each kind the superclasses, subclasses, equivalent and disjoint classes, keys and instances of a class, the domains, ranges, hierarchy, inverses and characteristics of a property, the definitions of a datatype, and the types, equalities and property assertions of an individual. Each expression comes in functional-style syntax and in its JSON form. With `assertions=true`, the instances of a class and the types and property assertions of an individual also come from the assertions the store holds, at most `limit` of each. An IRI that the ontology neither declares nor uses as an entity, or as the `kind` asked for, is `404`.")
            .see("ontology")
            .param("at")
            .query("inferences", boolean(), "Also read the materialized inferences while the dataset has them, so that the superclasses include the materialized closure.")
            .query("iri", s(), "The entity's IRI.")
            .query("kind", s(), "The one entity kind answered, such as `Class` (every kind the IRI has by default).")
            .query("assertions", boolean(), "Also read the instances, types and property assertions the store holds.")
            .query("limit", int(), "The most entries of each streamed list, from 1 to 10,000 (100 by default), and of each kept page, from 1 to 1,000, with `classification=kept`.")
            .query("classification", json!({ "type": "string", "enum": ["kept"] }), "`kept` adds a `classification` member read from the dataset's kept classification without classifying on a miss: the read's `status`, `reason`, `result` and `outcome`, the class's `entity` status, and the first pages of its direct `parents`, direct `children` and named `equivalents`, which are null unless the class is present in an available result. It covers named classes only, is `Cache-Control: no-store` and refuses `inferences`.")
            .query("elOnly", boolean(), "With `classification=kept`, read the kept EL-only classification.")
            .query("resultId", json!({"type":"string","format":"uuid"}), "With `classification=kept`, the immutable result to read.")
            .query("lang", s(), "With `classification=kept`, comma-separated preferred label languages of the kept pages, otherwise Accept-Language.")
            .resp("200", "The entity.", Some(object.clone()))
            .errors(&[400, 404, 408]),
    );
    p.add(
        op(POST, "/$/ontology/{ds}/check", "checkOntology", "Ontology", "Check OWL 2 profiles")
            .param("branch")
            .doc("One report per profile in `profiles` (`el`, `ql`, `rl`, `dl` or `all`; `dl` by default), over the terminology and, unless `assertions` is false, the assertions the store holds. Each report lists the violations with the rule of the OWL 2 Profiles or the structural specification that each breaks. The EL, QL and RL reports also list the OWL 2 DL violations.")
            .see("ontology")
            .param("timeout")
            .body(
                false,
                "The ontology and the profiles.",
                json!({ "application/json": { "schema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "graph": selection["graph"],
                        "imports": selection["imports"],
                        "mode": selection["mode"],
                        "inferences": { "type": "boolean", "description": "Also read the materialized inferences while the dataset has them." },
                        "profiles": { "type": "array", "items": { "type": "string", "enum": ["el", "ql", "rl", "dl", "all"] } },
                        "assertions": { "type": "boolean", "description": "Check the assertions the store holds (the default)." },
                        "maxViolations": { "type": "integer", "minimum": 1, "maximum": 10000, "description": "The most violations each report lists (1,000 by default)." }
                    }
                } } }),
            )
            .resp("200", "The reports.", Some(object.clone()))
            .errors(&[400, 404, 408]),
    );
    p.add(
        read(op(GET, "/$/ontology/{ds}/classification", "keptClassification", "Ontology", "Read an existing immutable classification"))
            .doc("Reads kept state only. A miss never maps or classifies an ontology, reserves classifier workers or writes. Status is available, running, mismatch or unavailable. Restricted graph/triple views and synthetic snapshots return unavailable without observing the shared slot. A kept result names its exact store/branch, source commit, input/content/source fingerprints and original producer options. Named-class roots, direct children/parents, equivalents and unsatisfiability are available; property/individual entailments and justifications are not. Outcome distinguishes partial, exclusions and consistency. Nonzero offsets require resultId and at=commit:N. Replacement or eviction refuses a pin instead of switching results. Sources pages include every typed requested graph, resolved graph, import and warning row in digest order. Page output and name buffers are bounded; counts and ordering can scan retained vectors. Historical names use the pinned authorized snapshot and full IRI fallback. Every response is Cache-Control: no-store and bypasses commit-only conditional 304. Unknown selectors, duplicate singleton selectors, inferences (even false), computing options and invalid pins are refused.")
            .see("ontology")
            .param("at")
            .query("part", json!({"type":"string","enum":["status","roots","parents","children","equivalents","sources","excluded"]}), "The bounded portion to read, status by default.")
            .query("about", s(), "An absolute named-class IRI, required for parents/equivalents and optional for status.")
            .query("resultId", json!({"type":"string","format":"uuid"}), "The immutable result to read, required for continuation.")
            .query("offset", json!({"type":"integer","minimum":0}), "The first row, zero by default. Nonzero offsets require an exact commit and resultId.")
            .query("limit", json!({"type":"integer","minimum":1,"maximum":1000}), "At most this many rows, 100 by default.")
            .query("lang", s(), "Comma-separated preferred label languages, otherwise Accept-Language.")
            .query("assertions", boolean(), "Read the kept classification with assertions instead of the terminology-only classification (false by default).")
            .query("elOnly", boolean(), "Read the kept EL-only classification instead of the default classification (false by default).")
            .query("timeout", json!({"type":"number","minimum":0}), "The read deadline in milliseconds.")
            .resp("200", "Availability and an optional bounded page from one immutable result.", Some(json!({"application/json":{"schema":sref("KeptClassification")}})))
            .errors(&[400,403,404,408,410]),
    );
    p.add(
        write_params(op(POST, "/$/ontology/{ds}/classify", "classifyOntology", "Ontology", "Classify an ontology and optionally project a bounded class frame"))
            .doc("Classifies the ontology, its terminology and by default the assertions the store holds, using the OWL 2 EL, Horn or disjunctive rules that the axioms need, and answers whether it is consistent, the unsatisfiable classes, the axioms that the classification left out or used only in part, and the run's statistics. `about` adds one class's direct and inferred superclasses and subclasses, its equivalent classes and whether it is in the incomplete set, which is `404` for a class the ontology does not mention, and `nodes` adds the taxonomy one page of nodes at a time. With `projection` set to `frame`, `about` returns bounded direct parents, equivalents, source samples and exclusion samples instead of the full taxonomy payload. The dataset keeps the last eligible classification and reuses it incrementally when the ontology changes. `target` writes the direct taxonomy into that named graph as one commit with PROV-O provenance on its ontology header, which needs write access, and replaces the taxonomy the graph held. A graph read that changed after the classification is `409`. `format=ofn` answers the direct taxonomy in functional-style syntax. A run past the memory budget is `507` and past its deadline `408`, unless `partial` asks for what the active EL, Horn or disjunctive run proved after saturation began. `complete` is false when the run stopped early, left axioms out or used them only in part, left assertions unread or saw unmapped triples, and `incomplete` lists the classes whose superclasses may be missed while `consistency` is `consistent`, `inconsistent` or `unknown`. A finished run has `partial` false and `completeForTaken` true, and still leaves affected classes in `incomplete` when excluded axioms, unread assertions or unmapped triples could affect them. `tier` names the rules the axioms need, `el`, `horn` or `disjunctive`. `partial` cannot go with `target` or `format=ofn`.")
            .see("ontology")
            .query("format", json!({ "type": "string", "enum": ["json", "ofn"] }), "`json` (the default) or `ofn`.")
            .query("elOnly", boolean(), "Classify by the OWL 2 EL rules alone, as ELK does, leaving out every axiom outside OWL 2 EL. Refused if repeated, malformed, or also set in the JSON body.")
            .query("assertions", json!({ "type": "boolean", "default": true }), "Classify with the assertions the store holds, true by default. `false` classifies the terminology alone, which counts an assertion with logical content as left out. An `assertions` value in the JSON body takes precedence.")
            .body(
                false,
                "The ontology and what to answer.",
                json!({ "application/json": { "schema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "graph": selection["graph"],
                        "imports": selection["imports"],
                        "mode": selection["mode"],
                        "assertions": { "type": "boolean", "default": true, "description": "Classify with the assertions the store holds (the default), which can make the ontology inconsistent. False classifies the terminology alone, which counts an assertion with logical content as left out. The dataset keeps assertion-inclusive classifications separately from terminology-only runs." },
                        "elOnly": { "type": "boolean", "description": "Classify by the OWL 2 EL rules alone, as ELK does, leaving out every axiom outside OWL 2 EL. The dataset keeps EL-only classifications separately from default runs." },
                        "target": { "type": "string", "description": "A named graph outside the graphs read that takes the direct taxonomy." },
                        "message": { "type": "string", "description": "The commit message of the write, also kept as a comment on the header." },
                        "about": { "type": "string", "description": "A class IRI to describe." },
                        "projection": { "type": ["string","null"], "enum": ["frame", null], "description": "With frame, require about and return bounded direct-parent/equivalence/source/exclusion samples with exact source/outcome. Limit is at most 1,000. False nodes, zero/null offset and null target retain their defaults. Effective nodes, offset, target and OFN output are refused before computing. Ineligible results remain local and advertise no shared continuation. Missing/null projection retains legacy output." },
                        "lang": { "oneOf": [{"type":"string"},{"type":"array","items":{"type":"string"}},{"type":"null"}], "description": "Preferred labels for frame projection only." },
                        "nodes": { "type": "boolean", "description": "List the taxonomy's nodes." },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 10000, "description": "The most nodes, unsatisfiable classes, incomplete classes and excluded axioms listed (100 by default)." },
                        "offset": { "type": "integer", "minimum": 0, "description": "The first node listed." },
                        "threads": { "type": "integer", "minimum": 0, "maximum": 1024, "description": "The worker threads, within the algorithm pool's grant (0 for the grant)." },
                        "partial": { "type": "boolean", "description": "Answer what the active EL, Horn or disjunctive run proved when its deadline, cancellation or memory budget stops it after saturation begins, instead of failing." },
                        "strict": { "type": "boolean", "description": "Refuse with `422` and code `classification-incomplete` when the classifier would leave an axiom out or use one only in part, or the run stopped, so that an answer is always complete for the whole ontology, as HermiT refuses what it does not support. The message names the axioms and the rules they break." },
                        "expansion": { "type": "string", "enum": ["cautious", "eager"], "description": "The expansion strategy of the disjunctive rules, `cautious` by default. Both give the same answer." }
                    }
                } } }),
            )
            .resp(
                "200",
                "The classification, or the receipt-bearing classification under `application/x-sparkles+json` when a `target` write asks for a receipt.",
                Some(json!({
                    "application/json": { "schema": { "oneOf": [sref("OntologyClassification"), sref("OntologyFrameClassification")] } },
                    "application/x-sparkles+json": { "schema": sref("OntologyClassificationReceipt") },
                    "text/owl-functional": { "schema": { "type": "string" } }
                })),
            )
            .errors(&[400, 403, 404, 408, 409, 422, 507]),
    );
    p.add(
        op(POST, "/$/ontology/{ds}/parse", "parseManchester", "Ontology", "Read Manchester syntax")
            .param("branch")
            .doc("Reads `text` in OWL 2 Manchester syntax as `as` (`classExpression` by default, or `dataRange`, `individual`, `literal` or `axiom`) and answers its JSON form, its functional-style text and its Manchester rendering. Names are full IRIs in angle brackets, prefixed names with the dataset's prefixes, local names, and labels in single quotes when they hold a space. They resolve against the entities and the `rdfs:label` and `skos:prefLabel` values of the ontology. Text that does not read is `400` with `code` `invalid-manchester`, `reason` (`syntax`, `unknown`, `ambiguous` or `kind`), the span `start` and `end` in UTF-16 code units, and for an ambiguous name the `candidates` with their IRIs, kinds and labels.")
            .see("ontology")
            .body(
                true,
                "The ontology and the text.",
                json!({ "application/json": { "schema": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["text"],
                    "properties": {
                        "graph": selection["graph"],
                        "imports": selection["imports"],
                        "mode": selection["mode"],
                        "text": { "type": "string", "description": "The Manchester text." },
                        "as": { "type": "string", "enum": ["classExpression", "dataRange", "individual", "literal", "axiom"], "description": "What the text is (`classExpression` by default)." }
                    }
                } } }),
            )
            .resp("200", "The value in its JSON form, `ofn` and `manchester`.", Some(object.clone()))
            .errors(&[400, 404, 408]),
    );
    p.add(
        op(POST, "/$/ontology/{ds}/dl-query", "dlQueryOntology", "Ontology", "Answer a DL query")
            .param("branch")
            .doc("Answers the class expression `expression` with its equivalent classes, its direct and inferred superclasses and subclasses, and its instances, as `answers` selects (every one by default). When the expression and every logical axiom of the ontology are in OWL 2 EL, the EL classifier answers it completely by classifying the expression as a fresh class with the dataset's kept classification, incrementally, and leaves the kept taxonomy as it was. Otherwise the OWL 2 RL rules answer it by demand reasoning over a copy of the terminology and the assertions, which can miss class answers. `reasoning` (`auto`, `el` or `rl`) chooses the engine, and `el` keeps to the classifier outside EL, leaving out the axioms it cannot use. The answer's `reasoning` names the engine, why it was chosen, whether the answers are complete, and the axioms outside the profile that can make them incomplete. `syntax` reads a text expression as Manchester syntax (the default) or functional-style syntax, and an object expression is read as the JSON form. A Manchester expression that does not read is `400` as `POST /$/ontology/{ds}/parse` answers it. A caller whose grants limit endpoints needs the `query` endpoint.")
            .see("ontology")
            .param("timeout")
            .body(
                true,
                "The ontology, the expression and the answers.",
                json!({ "application/json": { "schema": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["expression"],
                    "properties": {
                        "graph": selection["graph"],
                        "imports": selection["imports"],
                        "mode": selection["mode"],
                        "expression": { "description": "The class expression: Manchester or functional-style text, or the JSON form." },
                        "syntax": { "type": "string", "enum": ["manchester", "functional"], "description": "The syntax of a text expression (`manchester` by default). An object is read as the JSON form." },
                        "reasoning": { "type": "string", "enum": ["auto", "el", "rl"], "description": "The engine (`auto` by default)." },
                        "elOnly": { "type": "boolean", "description": "Classify by the OWL 2 EL rules alone, as ELK does, leaving out every axiom outside OWL 2 EL and using the dataset's EL-only kept saturation. Refused with `reasoning: \"rl\"` or an expression outside OWL 2 EL." },
                        "answers": { "type": "array", "items": { "type": "string", "enum": ["equivalents", "superclasses", "directSuperclasses", "subclasses", "directSubclasses", "instances"] } },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 10000, "description": "The most IRIs each answer and the gaps list (1,000 by default)." },
                        "threads": { "type": "integer", "minimum": 0, "maximum": 1024, "description": "The worker threads of the EL classifier, within the algorithm pool's grant (0 for the grant)." },
                        "maxDerived": { "type": "integer", "minimum": 1, "description": "The most facts the classifier derives before the run stops with `507`." }
                    }
                } } }),
            )
            .resp("200", "The answers, each a list of IRIs with its count, and the reasoning that found them.", Some(object.clone()))
            .errors(&[400, 404, 408, 507]),
    );
    p.add(
        read(op(GET, "/$/ontology/{ds}/diff", "diffOntology", "Ontology", "Diff the axioms of two commits"))
            .doc("The axioms that differ between the commits `from` and `to` (the head by default), with the graph of each. The terminology of each state is read as the summary reads it, and the two sets of axioms are compared. With `assertions=true`, the assertions that the triples changed between the two commits carry are added and removed too. When no triple of the graphs read changed, the diff is empty. `format=text` answers `+ axiom` and `- axiom` lines in functional-style syntax. With `entity`, only the axioms that mention that IRI are kept, which is how the entity frame's history reads one commit. A caller whose grants limit endpoints needs the `diff` endpoint.")
            .see("ontology")
            .query("from", s(), "The earlier state: a commit number, a timestamp or a named snapshot, as `at` takes them.")
            .query("to", s(), "The later state (the head by default).")
            .query("assertions", boolean(), "Also diff the assertions that the changed triples carry.")
            .query("entity", s(), "An entity IRI. Only the axioms that mention it are listed and counted.")
            .query("format", json!({ "type": "string", "enum": ["json", "text"] }), "`json` (the default) or `text`.")
            .query("limit", int(), "The most axioms listed on each side, from 1 to 10,000 (1,000 by default).")
            .resp(
                "200",
                "The axioms added and removed.",
                Some(json!({
                    "application/json": { "schema": { "type": "object" } },
                    "text/plain": { "schema": { "type": "string" } }
                })),
            )
            .errors(&[400, 404, 408, 410]),
    );
    p.add(
        read(op(GET, "/$/ontology/{ds}/search", "searchOntology", "Ontology", "Search the entities of an ontology"))
            .doc("The entities whose labels, synonyms, short forms, IRIs or definitions match `q`, in any language and with typo tolerance, ranked for a typeahead: a label equal to the query first, then labels that start with it, synonyms, short forms and IRIs equal to it or starting with it, labels and then synonyms that contain its words, matches within a few edits, and definitions that contain its words. Within each tier the order is the edits, the field, entities that are not deprecated first, the caller's language, the length of the matched text, the text and the IRI. The search reads the head of the branch from an entity index that each commit's changes keep current, and the caller sees only the graphs their grants allow. A query of 1 to 3 characters takes no edits as typed, 4 to 7 characters take one and longer queries two. `at` and `inferences` are refused.")
            .see("ontology")
            .query("q", s(), "The text searched for.")
            .query("kind", s(), "Entity kinds, comma separated: `class`, `property` (every kind of property), `objectProperty`, `dataProperty`, `annotationProperty`, `individual`, `datatype`, `concept`, `conceptScheme` or `collection` (all kinds by default).")
            .query("lang", s(), "The caller's languages, comma separated and most preferred first, as BCP 47 tags. `Accept-Language` is read when it is absent. Values in these languages rank first within a tier, then untagged values, then English, then the others.")
            .query("limit", int(), "The most entities listed, from 1 to 100 (10 by default).")
            .query("offset", int(), "The entities skipped. `offset` and `limit` together reach at most 10,000, and `next` is null when no later page fits in that window although `more` is true.")
            .query("fuzzy", boolean(), "Rank the matches within a few edits (true by default).")
            .query("definitions", boolean(), "Rank the matches in definitions (true by default).")
            .resp(
                "200",
                "One page of ranked entities.",
                Some(json!({ "application/json": { "schema": {
                    "type": "object",
                    "properties": {
                        "dataset": { "type": "string" },
                        "commit": { "type": "integer" },
                        "graphs": { "type": "array", "items": { "type": "string" } },
                        "query": { "type": "string" },
                        "results": { "type": "array", "items": {
                            "type": "object",
                            "description": "One entity. `type` is `entity`, so that lists which mix kinds of result tell them apart.",
                            "properties": {
                                "type": { "type": "string", "enum": ["entity"] },
                                "iri": { "type": "string" },
                                "kinds": { "type": "array", "items": { "type": "string" } },
                                "label": { "type": ["string", "null"], "description": "The label in the caller's best language." },
                                "labelLang": { "type": ["string", "null"] },
                                "shortForm": { "type": ["string", "null"], "description": "The `oboInOwl:id`, `skos:notation`, prefixed name or local name." },
                                "deprecated": { "type": "boolean" },
                                "match": { "type": "object", "properties": {
                                    "field": { "type": "string", "enum": ["label", "synonym", "shortForm", "definition"] },
                                    "property": { "type": ["string", "null"], "description": "The property of the value, or null for the IRI and its local name." },
                                    "text": { "type": "string" },
                                    "lang": { "type": ["string", "null"] },
                                    "kind": { "type": "string", "enum": ["exact", "prefix", "words", "fuzzy"] },
                                    "distance": { "type": "integer" },
                                    "tier": { "type": "integer" },
                                    "highlight": { "type": "array", "description": "The matched ranges of `text` as `[start, end]` pairs in UTF-16 code units.", "items": { "type": "array", "items": { "type": "integer" } } }
                                } }
                            }
                        } },
                        "offset": { "type": "integer" },
                        "limit": { "type": "integer" },
                        "more": { "type": "boolean" },
                        "next": { "type": ["integer", "null"] },
                        "index": { "type": "string", "enum": ["current", "updated", "built"], "description": "Whether the index reflected the head, applied the changes of later commits or was built for this search." }
                    }
                } } })),
            )
            .errors(&[400, 404, 408, 409]),
    );
    let name_props = json!({
        "iri": { "type": "string" },
        "label": { "type": ["string", "null"], "description": "The `rdfs:label`, `skos:prefLabel` or SKOS-XL preferred label in the caller's best language." },
        "labelLang": { "type": ["string", "null"] },
        "shortForm": { "type": ["string", "null"], "description": "The `oboInOwl:id`, `skos:notation`, prefixed name or local name." },
        "kinds": { "type": "array", "items": { "type": "string" } },
        "deprecated": { "type": "boolean" }
    });
    let mut node_props = name_props.clone();
    node_props["children"] =
        json!({ "type": "integer", "description": "The number of direct children." });
    node_props["parents"] =
        json!({ "type": "integer", "description": "The number of direct parents." });
    node_props["equivalenceCount"] = json!({"type":"integer","minimum":1});
    let node = json!({ "type": "object", "properties": node_props });
    let name = json!({"type": "object", "properties": name_props.clone()});
    p.add(
        read(op(GET, "/$/ontology/{ds}/individuals", "ontologyIndividuals", "Ontology", "Page named individuals by asserted type"))
            .doc("Without a selector, list asserted named-type buckets and an Untyped bucket whose type is null. With type=IRI, page named members of that asserted class; with untyped=true, page named individuals without an asserted named class. With iri=IRI, locate one named individual and its memberships. These selectors are mutually exclusive. Anonymous individuals are excluded. Multiple types place a named individual once in each bucket, with duplicate memberships across graphs removed. Pages use lexical IRI order and an exclusive after/next cursor. Reuse the response commit as at for every continuation. Labels follow lang or Accept-Language. No classification or materialization runs. With inferences=true, buckets and memberships include all named types in the fresh recorded materialization, including indirect types, and continuation also requires sourceId. The authorized scope and F21 terminology are read on the server; root discovery and Untyped pages scan the scope and typed pages scan that type's membership. A bounded response does not imply bounded server work. Root discovery refuses more than 100,000 type buckets. A typed page refuses more than 1,000 named types on a returned individual. Candidates before the cursor or outside that page do not trigger this type-list cap. Root discovery and Untyped reads apply the cap to every individual examined, and direct lookup applies it to its individual. No type list is truncated.")
            .see("ontology")
            .param("timeout")
            .query("inferences", boolean(), "Strict fresh recorded materialization browsing. Requires an exact at=commit:N and a complete authorized producer input scope. Never computes on a miss. Source replacement, stale/unknown evidence and hidden inputs are refused.")
            .query("sourceId", s(), "Reuse inferenceSource.sourceId with the exact commit for a continuation or a matching frame/tree source.")
            .param("at")
            .query("type", s(), "The asserted named class whose members to list.")
            .query("untyped", boolean(), "List named individuals without an asserted named class.")
            .query("iri", s(), "Locate a named individual and its memberships.")
            .query("after", s(), "The exclusive lexical IRI key from next, including an empty key after Untyped. Continue at the same commit.")
            .query("limit", int(), "The most buckets or members listed, from 1 to 1,000, with 100 by default.")
            .query("lang", s(), "Preferred label languages, comma separated and most preferred first.")
            .resp("200", "One page or one individual's memberships.", Some(json!({ "application/json": { "schema": {
                "type": "object", "properties": {
                        "inferenceSource": sref("OntologyMaterializationSource"),
                        "typeBasis": {"type":"string","const":"materializedNamedTypes"},
                    "dataset": {"type": "string"}, "commit": {"type": "integer"},
                    "order": {"type": "string", "enum": ["iri"]},
                    "groups": {"type": "array", "items": {"type": "object", "properties": {
                        "type": {"oneOf": [name.clone(), {"type": "null"}]}, "total": {"type": ["integer", "null"], "description": "Distinct named members, or null in a direct membership lookup."}
                    }}},
                    "individuals": {"type": "array", "items": {"type": "object", "properties": {
                        "iri": {"type": "string"}, "label": {"type": ["string", "null"]},
                        "labelLang": {"type": ["string", "null"]}, "shortForm": {"type": ["string", "null"]},
                        "kinds": {"type": "array", "items": {"type": "string"}}, "deprecated": {"type": "boolean"},
                        "types": {"type": "array", "items": name.clone()}
                    }}},
                    "total": {"type": "integer"}, "next": {"type": ["string", "null"]},
                    "warnings": {"type": "array", "items": {"type": "string"}}
                }
            }}})))
            .errors(&[400, 403, 404, 408, 409, 507]),
    );
    p.add(
        read(op(GET, "/$/ontology/{ds}/hierarchy", "ontologyHierarchy", "Ontology", "List one level of an entity hierarchy"))
            .doc("One level of the class, object property, data property, annotation property or SKOS concept hierarchy, read from the store's indexes without reading the whole ontology: the direct children of `iri`, or the roots, a page at a time in label order with deprecated entities last, each with the numbers of its own children and parents. Classes follow `rdfs:subClassOf` between named classes, properties `rdfs:subPropertyOf`, and concepts `skos:broader` and `skos:narrower` in either direction. The roots of the class hierarchy are the ontology header's `IAO_0000700` root terms when it names some, and otherwise the classes without a parent; the roots of a scheme are its top concepts with its concepts that have no broader one. `ancestors=true` adds the ancestors of `iri` up to the roots, with the edges between them, at most 2,000. The caller sees only the graphs and triples their grants allow. Materialized reads collapse equivalence groups and reduce transitive edges, use lexical after pages and never classify or materialize.")
            .see("ontology")
            .param("at")
            .param("timeout")
            .query("inferences", boolean(), "Strict fresh recorded materialization browsing. Requires an exact at=commit:N and a complete authorized producer input scope. Never computes on a miss. Source replacement, stale/unknown evidence and hidden inputs are refused.")
            .query("sourceId", s(), "Reuse inferenceSource.sourceId with the exact commit for a continuation or a matching frame/tree source.")
            .query("kind", json!({ "type": "string", "enum": ["class", "objectProperty", "dataProperty", "annotationProperty", "concept"] }), "The hierarchy (`class` by default).")
            .query("iri", s(), "The node whose children to list; the roots when absent.")
            .query("ancestors", boolean(), "Also list the ancestors of `iri`.")
            .query("scheme", s(), "Keep the concepts of this scheme, and start the roots at its top concepts.")
            .query("deprecated", boolean(), "List deprecated children (true by default, after the others).")
            .query("lang", s(), "The caller's languages for labels, comma separated and most preferred first. `Accept-Language` is read when it is absent.")
            .query("limit", int(), "The most children listed, from 1 to 1,000 (100 by default).")
            .query("offset", int(), "The asserted children skipped. Materialized hierarchy pages use after instead and refuse nonzero offset.")
            .query("after", s(), "Exclusive canonical IRI key from nextAfter for a materialized hierarchy. Requires sourceId and the exact commit.")
            .resp(
                "200",
                "The node, a page of its children or of the roots, and its ancestors when asked for.",
                Some(json!({ "application/json": { "schema": {
                    "type": "object",
                    "properties": {
                        "dataset": { "type": "string" },
                        "commit": { "type": "integer" },
                        "graphs": { "type": "array", "items": { "type": "string" } },
                        "kind": { "type": "string" },
                        "node": { "oneOf": [node.clone(), { "type": "null" }] },
                        "children": { "type": "array", "items": node.clone() },
                        "total": { "type": "integer" },
                        "offset": { "type": "integer" },
                        "limit": { "type": "integer" },
                        "next": { "type": ["integer", "null"] },
                        "nextAfter": { "type": ["string", "null"] },
                        "hierarchyBasis": { "type":"string", "const":"directEquivalenceGroups" },
                        "inferenceSource": sref("OntologyMaterializationSource"),
                        "order": { "type": "string", "enum": ["label", "iri"], "description": "`iri` for a node with more than 20,000 children, which are listed in IRI order." },
                        "roots": { "type": "string", "enum": ["ontology", "scheme", "computed"], "description": "Where the roots came from, for a list of roots." },
                        "deprecatedRoots": { "type": "integer", "description": "The deprecated roots `deprecated=false` left out." },
                        "ancestors": { "type": "object", "properties": {
                            "nodes": { "type": "array", "items": node.clone() },
                            "edges": { "type": "array", "description": "`[child, parent]` IRI pairs.", "items": { "type": "array", "items": { "type": "string" } } },
                            "truncated": { "type": "boolean" }
                        } }
                    }
                } } })),
            )
            .errors(&[400, 403, 404, 408, 409, 507]),
    );
    let incoming = json!({ "type": "object", "properties": {
        "property": { "type": "string" },
        "count": { "type": "integer", "description": "The statements counted, at most 10,000." },
        "more": { "type": "boolean" },
        "subjects": { "type": "array", "items": { "type": "string" } }
    } });
    p.add(
        read(op(GET, "/$/ontology/{ds}/term", "ontologyTerm", "Ontology", "Describe one entity"))
            .doc("What the graphs read say about one entity, read from the store's indexes without reading the whole ontology: its triples with a named or literal object and the annotations their reifications give (`statements`), the axioms the triples about it map to by the OWL 2 reverse mapping (`axioms`), the axioms of other entities that hold it inside a class expression (`mentions`), the statements of named subjects that point at it by predicate (`incoming`), the statements that use it as their predicate (`usage`), and the label, short form and kinds of every IRI the answer uses (`names`). `format` downloads the triples about the entity, its blank nodes and the reifications of its annotated triples in Turtle, N-Triples, RDF/XML or JSON-LD, or its axioms in functional-style syntax, as an attachment. The caller sees only the graphs and triples their grants allow. With inferences=true only JSON is supported, the answer carries a strict materialization source and every statement/axiom retains its graph provenance.")
            .see("ontology")
            .param("at")
            .param("timeout")
            .query("inferences", boolean(), "Strict fresh recorded materialization browsing. Requires an exact at=commit:N and a complete authorized producer input scope. Never computes on a miss. Source replacement, stale/unknown evidence and hidden inputs are refused.")
            .query("sourceId", s(), "Reuse inferenceSource.sourceId with the exact commit for a continuation or a matching frame/tree source.")
            .query("iri", s(), "The entity.")
            .query("mentions", int(), "The most axioms of other entities listed, from 0 to 2,000 (200 by default).")
            .query("incoming", int(), "The subjects listed per incoming predicate, from 0 to 200 (20 by default).")
            .query("lang", s(), "The caller's languages for labels, comma separated and most preferred first. `Accept-Language` is read when it is absent.")
            .query("format", json!({ "type": "string", "enum": ["json", "ttl", "nt", "rdfxml", "jsonld", "ofn"] }), "`json` (the default), or a download format.")
            .resp(
                "200",
                "The entity's description, or a download.",
                Some(json!({
                    "application/json": { "schema": {
                        "type": "object",
                        "properties": {
                            "inferenceSource": sref("OntologyMaterializationSource"),
                            "dataset": { "type": "string" },
                            "commit": { "type": "integer" },
                            "graphs": { "type": "array", "items": { "type": "string" } },
                            "iri": { "type": "string" },
                            "label": { "type": ["string", "null"] },
                            "labelLang": { "type": ["string", "null"] },
                            "shortForm": { "type": ["string", "null"] },
                            "kinds": { "type": "array", "items": { "type": "string" } },
                            "deprecated": { "type": "boolean" },
                            "types": { "type": "array", "items": { "type": "string" } },
                            "ontologies": { "type": "array", "items": { "type": "object", "properties": { "graph": { "type": "string" }, "ontology": { "type": ["string", "null"] } } } },
                            "statements": { "type": "array", "items": { "type": "object", "properties": {
                                "property": { "type": "string" },
                                "value": { "description": "An IRI as a string, or a literal as `{\"@value\", \"@language\"?, \"@type\"?}`." },
                                "graph": { "type": "string" },
                                "annotations": { "type": "array", "items": { "type": "object", "properties": { "property": { "type": "string" }, "value": {} } } }
                            } } },
                            "statementsTruncated": { "type": "boolean" },
                            "xlLabels": { "type": "array", "description": "The literal forms of the entity's SKOS-XL labels, with the label property and the graph.", "items": { "type": "object", "properties": {
                                "property": { "type": "string" },
                                "value": { "description": "A literal as `{\"@value\", \"@language\"?, \"@type\"?}`." },
                                "graph": { "type": "string" }
                            } } },
                            "axioms": { "type": "array", "items": { "type": "object", "description": "An axiom with `type`, `ofn`, `axiom` (its JSON form) and `graph`." } },
                            "mentions": { "type": "object", "properties": {
                                "axioms": { "type": "array", "items": { "type": "object" } },
                                "total": { "type": "integer" },
                                "truncated": { "type": "boolean" }
                            } },
                            "incoming": { "type": "array", "items": incoming.clone() },
                            "usage": { "oneOf": [incoming, { "type": "null" }] },
                            "names": { "type": "object", "additionalProperties": { "type": "object", "properties": name_props } }
                        }
                    } },
                    "text/turtle": { "schema": { "type": "string" } },
                    "application/n-triples": { "schema": { "type": "string" } },
                    "application/rdf+xml": { "schema": { "type": "string" } },
                    "application/ld+json": { "schema": { "type": "object" } },
                    "text/owl-functional": { "schema": { "type": "string" } }
                })),
            )
            .errors(&[400, 403, 404, 408, 409, 507]),
    );
    // an axiom an edit takes: its JSON form, or a string in functional-style syntax
    let axiom_in = json!({ "oneOf": [
        { "type": "object", "description": "The axiom's JSON form." },
        { "type": "string", "description": "The axiom in functional-style syntax with the dataset's prefixes." }
    ] });
    p.add(
        write_params(op(POST, "/$/ontology/{ds}/axioms", "editOntology", "Ontology", "Add and remove axioms"))
            .doc("Adds and removes axioms, each in its JSON form or in functional-style syntax with the dataset's prefixes, as one commit. The ontology is read from the head under the writer lock. A removed axiom takes its triples with it, except those another axiom or triple still uses, and removing an axiom the ontology does not hold is not an error. An added axiom goes to `target` (the first graph read by default) with the declarations of the entities it uses that the ontology lacks, unless `declare` is false. An axiom the forward mapping cannot write is `400` with code `invalid-axiom`.")
            .see("ontology")
            .param("ifMatch")
            .body(
                true,
                "The axioms.",
                json!({ "application/json": { "schema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "graph": selection["graph"],
                        "imports": selection["imports"],
                        "mode": selection["mode"],
                        "add": { "type": "array", "items": axiom_in.clone() },
                        "remove": { "type": "array", "items": axiom_in },
                        "declare": { "type": "boolean" },
                        "target": { "type": "string", "description": "The graph that takes the added axioms." },
                        "message": { "type": "string" },
                        "ifHead": { "type": "integer", "minimum": 0, "description": "Base commit sequence for concurrent axiom-level merge when `merge` is true." },
                        "merge": { "type": "boolean", "description": "When true, plan a concurrent axiom-level rebase from `ifHead` (or `If-Match`) onto the published head, verify that the opened head still matches under the writer lock, and commit non-conflicting edits (`merged: true`) or return `409` (`coedit-conflict`) if the same axiom or entity was concurrently modified or removed." },
                        "entity": { "type": "string", "description": "Optional entity IRI being co-edited, used to scope conflict reports and broadcast delta events." }
                    }
                } } }),
            )
            .resp(
                "200",
                "What the edit did, with the receipt when asked for.",
                Some(json!({ "application/json": { "schema": {
                    "type": "object",
                    "properties": {
                        "added": { "type": "integer" },
                        "present": { "type": "integer" },
                        "removed": { "type": "integer" },
                        "absent": { "type": "array", "items": { "type": "string" } },
                        "declared": { "type": "array", "items": { "type": "string" } },
                        "addedAxioms": edited.clone(),
                        "removedAxioms": edited.clone(),
                        "axiomsTruncated": { "type": "boolean", "description": "Whether `addedAxioms` or `removedAxioms` was cut at 10,000." },
                        "inserted": { "type": "integer" },
                        "deleted": { "type": "integer" },
                        "kept": { "type": "integer" },
                        "committed": { "type": "boolean" },
                        "merged": { "type": "boolean", "description": "Whether a concurrent commit was merged under `merge: true`." },
                        "baseCommit": { "type": "integer", "description": "Base commit sequence used for concurrent merge." },
                        "remoteAdded": { "type": "array", "items": { "type": "object", "properties": { "axiom": {}, "ofn": { "type": "string" } } } },
                        "remoteRemoved": { "type": "array", "items": { "type": "object", "properties": { "axiom": {}, "ofn": { "type": "string" } } } },
                        "remoteTruncated": { "type": "boolean", "description": "Whether `remoteAdded` or `remoteRemoved` was capped." }
                    }
                } } })),
            )
            .resp(
                "409",
                "Concurrent merge conflict (`coedit-conflict`), moved head (`head-moved`) or unavailable merge base (`merge-base-unavailable`).",
                Some(json!({ "application/json": { "schema": {
                    "type": "object",
                    "required": ["error", "code"],
                    "properties": {
                        "error": { "type": "string" },
                        "code": { "type": "string" },
                        "baseCommit": { "type": "integer" },
                        "headCommit": { "type": "integer" },
                        "conflicts": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "required": ["kind", "message"],
                                "properties": {
                                    "kind": { "type": "string", "enum": ["axiom-removed-remotely", "axiom-modified-remotely", "entity-removed-remotely"] },
                                    "axiom": {},
                                    "ofn": { "type": "string" },
                                    "message": { "type": "string" }
                                }
                            }
                        },
                        "remoteAdded": { "type": "array", "items": { "type": "object", "properties": { "axiom": {}, "ofn": { "type": "string" } } } },
                        "remoteRemoved": { "type": "array", "items": { "type": "object", "properties": { "axiom": {}, "ofn": { "type": "string" } } } },
                        "remoteTruncated": { "type": "boolean" }
                    }
                } } })),
            )
            .errors(&[400, 403, 404, 408, 412, 422, 507]),
    );
    let import_entry = json!({ "type": "object", "properties": {
        "iri": { "type": "string", "description": "The import IRI or version IRI." },
        "graph": { "type": "string" },
        "source": { "type": "string", "enum": ["manual", "catalog", "fetch"] },
        "file": { "type": "string", "description": "The catalog's path of the file loaded into the graph." },
        "location": { "type": "string", "description": "The URL fetched." },
        "branch": { "type": "string" },
        "commit": { "type": "integer" },
        "etag": { "type": "string" },
        "digest": { "type": "string", "description": "`sha256:` and the hex digest of the bytes loaded." },
        "fetched": { "type": "string", "format": "date-time" }
    } });
    // an entry as PATCH takes it whole: an entry of the map, with or without its `iri`
    let mut set_entry = import_entry.clone();
    set_entry["required"] = json!(["graph", "source"]);
    set_entry["additionalProperties"] = json!(false);
    set_entry["description"] =
        json!("An entry of the map, with or without its `iri`, kept as given.");
    let import_map = json!({ "application/json": { "schema": { "type": "object", "properties": {
        "dataset": { "type": "string" },
        "revision": { "type": "string", "description": "The map's entity tag, which a PATCH's `If-Match` names." },
        "admin": { "type": "boolean", "description": "Whether the caller sees every entry." },
        "maxEntries": { "type": "integer" },
        "entries": { "type": "array", "items": import_entry.clone() }
    } } } });
    p.add(
        read(op(GET, "/$/ontology/{ds}/imports", "getOntologyImportMap", "Ontology", "The import map"))
            .doc("The dataset's import map, which sends an import IRI to a graph of the dataset before a read looks for the graph the IRI names. Every branch shares it. A caller with `admin` sees every entry, and another caller sees the entries whose graph holds triples it can read. The entity tag is the map's revision.")
            .see("ontology")
            .resp("200", "The map.", Some(import_map.clone()))
            .errors(&[404]),
    );
    p.add(
        op(PATCH, "/$/ontology/{ds}/imports", "patchOntologyImportMap", "Ontology", "Change the import map")
            .doc("Sets and removes entries of the import map. A graph given as a string makes a manual entry, and an entry object, such as one that an `import-map-unwritten` answer lists, is kept as given. The map holds at most 4,096 entries, and each IRI and graph is at most 4 KiB. The `If-Match` header must name the map's revision. Without it, or with `*`, the change is `428`, and a stale revision is `412`.")
            .see("ontology")
            .header_req(
                "If-Match",
                json!({ "type": "string" }),
                "The map's revision that the change starts from, as `GET` gives it. `*` is refused.",
            )
            .body(
                true,
                "The change.",
                json!({ "application/json": { "schema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "set": { "type": "object", "additionalProperties": { "oneOf": [
                            { "type": "string", "description": "The graph, for a manual entry." },
                            set_entry
                        ] }, "description": "Import IRI to graph or entry." },
                        "remove": { "type": "array", "items": { "type": "string" } }
                    }
                } } }),
            )
            .resp("200", "The map after the change.", Some(import_map))
            .errors(&[400, 403, 404, 412, 428]),
    );
    p.add(
        read(op(GET, "/$/ontology/{ds}/auto", "getAutoClassification", "Ontology", "The automatic classification"))
            .doc("The dataset's automatic classification and the checkpoint of the latest successful run of its definition. A caller who does not read every graph sees neither the payload nor the checkpoint.")
            .see("automatic-classification")
            .json("200", "The setting.", "AutoClassifyStatus")
            .errors(&[404]),
    );
    p.add(
        op(PUT, "/$/ontology/{ds}/auto", "setAutoClassification", "Ontology", "Set the automatic classification")
            .doc("Turns the automatic classification on or off. While it is on, the server's worker submits a run of the named `classify` definition once the head has not changed for the debounce, or the maximum delay after the classified commit went stale while writes continue. A definition that is not an enabled `classify` definition, or whose submitters leave out the built-in worker, is `409`.")
            .see("automatic-classification")
            .json_body(true, "AutoClassifyRequest")
            .json("200", "The setting.", "AutoClassifyStatus")
            .errors(&[400, 403, 404, 409]),
    );
    p.add(
        op(
            DELETE,
            "/$/ontology/{ds}/auto",
            "clearAutoClassification",
            "Ontology",
            "Turn the automatic classification off",
        )
        .see("automatic-classification")
        .json("200", "The setting.", "AutoClassifyStatus")
        .errors(&[403, 404]),
    );
    let mut o = op(POST, "/$/ontology/{ds}/imports/catalog", "loadOntologyImportCatalog", "Ontology", "Load an XML catalog")
        .doc("Loads an OASIS XML catalog and the files it names in one commit on the branch, and writes its entries to the import map with source `catalog`. Each `uri` entry maps its `name` to a graph. A relative `uri` whose file is a part of the body replaces the graph named by `name`, and an absolute `uri` maps the name to that graph. Other entries, entries under an `xml:base` and missing files are listed in `skipped`. A document type or entity declaration is refused, and nothing outside the body is read. The catalog is at most 1 MiB with 1,000 entries.")
        .see("ontology")
        .params(&["ifMatch"])
        .body(
            true,
            "The `catalog` part, and one part per file, named by the path the catalog gives.",
            json!({ "multipart/form-data": { "schema": {
                "type": "object",
                "additionalProperties": { "type": "string", "contentMediaType": "application/octet-stream" },
                "required": ["catalog"],
                "properties": { "catalog": { "type": "string", "contentMediaType": "application/xml" } },
            } } }),
        )
        .resp(
            "200",
            "What the upload loaded and mapped, with the receipt when asked for.",
            Some(json!({ "application/json": { "schema": { "type": "object", "properties": {
                "loaded": { "type": "array", "items": { "type": "object", "properties": {
                    "graph": { "type": "string" }, "file": { "type": "string" }, "triples": { "type": "integer" }
                } } },
                "entries": { "type": "array", "items": import_entry.clone() },
                "skipped": { "type": "array", "items": { "type": "object", "properties": {
                    "entry": { "type": "string" }, "reason": { "type": "string" }
                } } },
                "changed": { "type": "boolean" },
                "revision": { "type": "string" }
            } } } })),
        );
    o = write_params(o);
    p.add(o.errors(&[400, 403, 404, 412, 415]));
    let o = op(POST, "/$/ontology/{ds}/imports/fetch", "fetchOntologyImport", "Ontology", "Fetch an import into a graph")
        .doc("Fetches an import's document through the server's outbound policy and makes the graph hold it in one commit on the branch, then records the map entry with source `fetch`, the location, the branch and commit, the ETag, the SHA-256 digest and the time. The location defaults to the entry's and then to the IRI, and must be http or https. The graph defaults to the entry's and then to the IRI. A refresh is the same request, and a document without blank nodes that equals the graph makes no commit. A refused destination is `403`, and a document that does not parse is `422`.")
        .see("ontology")
        .params(&["ifMatch"])
        .body(
            true,
            "The import.",
            json!({ "application/json": { "schema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["iri"],
                "properties": {
                    "iri": { "type": "string" },
                    "location": { "type": "string" },
                    "graph": { "type": "string" }
                }
            } } }),
        )
        .resp(
            "200",
            "The entry written, with the receipt when asked for.",
            Some(json!({ "application/json": { "schema": { "type": "object", "properties": {
                "entry": import_entry,
                "triples": { "type": "integer" },
                "changed": { "type": "boolean" },
                "revision": { "type": "string" }
            } } } })),
        );
    p.add(write_params(o).errors(&[400, 403, 404, 408, 412, 422]));
    let pattern_table = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["data"],
        "properties": {
            "data": { "type": "string", "description": "CSV or TSV spreadsheet text (at most 2 MiB and 5,000 data rows)." },
            "format": { "type": "string", "enum": ["auto", "csv", "tsv"], "description": "Delimiter selection (`auto` by default)." }
        }
    });
    let pattern_spec = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["mode"],
        "properties": {
            "mode": { "type": "string", "enum": ["robot", "pattern"], "description": "`robot` for ROBOT-template column directives, or `pattern` for DOSDP/Cellfie-style parameterized axiom rules." },
            "baseIri": { "type": ["string", "null"], "description": "Optional base IRI for resolving bare local names." },
            "prefixes": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Extra prefix bindings merged on top of the dataset's prefixes." },
            "headerTemplateRow": { "type": "boolean", "description": "In `robot` mode, whether row 2 carries the directive strings." },
            "columns": { "type": "array", "items": {
                "type": "object",
                "additionalProperties": false,
                "required": ["column", "directive"],
                "properties": {
                    "column": { "type": "string" },
                    "directive": { "type": "string" },
                    "split": { "type": ["string", "null"] }
                }
            } },
            "rules": { "type": "array", "items": {
                "type": "object",
                "additionalProperties": false,
                "required": ["template"],
                "properties": {
                    "name": { "type": ["string", "null"] },
                    "template": { "type": "string" },
                    "syntax": { "type": "string", "enum": ["manchester", "functional"] },
                    "skipIfEmpty": { "type": "boolean" },
                    "requiredColumns": { "type": "array", "items": { "type": "string" } },
                    "split": { "type": "object", "additionalProperties": { "type": "string" } },
                    "annotations": { "type": "array", "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["property", "value"],
                        "properties": {
                            "property": { "type": "string" },
                            "value": { "type": "string" },
                            "lang": { "type": ["string", "null"] },
                            "datatype": { "type": ["string", "null"] },
                            "iri": { "type": "boolean" }
                        }
                    } }
                }
            } },
            "declarations": { "type": "array", "items": {
                "type": "object",
                "additionalProperties": false,
                "required": ["column", "kind"],
                "properties": {
                    "column": { "type": "string" },
                    "kind": { "type": "string", "enum": ["Class", "ObjectProperty", "DataProperty", "AnnotationProperty", "NamedIndividual", "Datatype"] },
                    "split": { "type": ["string", "null"] }
                }
            } }
        }
    });
    let pattern_diag = json!({
        "type": "object",
        "properties": {
            "row": { "type": "integer", "description": "1-based source line number." },
            "column": { "type": ["string", "null"] },
            "severity": { "type": "string", "enum": ["error", "warning"] },
            "code": { "type": "string" },
            "message": { "type": "string" }
        }
    });
    let mut preview_headers = commit_headers();
    if let Some(m) = preview_headers.as_object_mut() {
        m.insert(
            "ETag".into(),
            json!({ "description": "A weak entity tag naming the commit, ontology import-target digest, and dataset prefix digest, reusable as `If-Match` on apply.", "schema": { "type": "string" } }),
        );
    }
    let mut apply_headers = commit_headers();
    if let Some(m) = apply_headers.as_object_mut() {
        m.insert(
            "Sparkles-Dry-Run".into(),
            json!({ "description": "Present and `true` on dry-run responses.", "schema": { "type": "boolean" } }),
        );
        m.insert(
            "Sparkles-Dry-Run-Outcome".into(),
            json!({ "description": "The dry-run outcome (`commit`, `no-change`, `precondition-failed`, `rejected`, or `storage-refused`), present on dry-run responses.", "schema": { "type": "string", "enum": ["commit", "no-change", "precondition-failed", "rejected", "storage-refused"] } }),
        );
    }
    let dry_run_headers = json!({
        "Sparkles-Dry-Run": { "description": "Present and `true` on dry-run responses.", "schema": { "type": "boolean" } },
        "Sparkles-Dry-Run-Outcome": { "description": "The dry-run outcome (`commit`, `no-change`, `precondition-failed`, `rejected`, or `storage-refused`), present on dry-run responses.", "schema": { "type": "string", "enum": ["commit", "no-change", "precondition-failed", "rejected", "storage-refused"] } }
    });
    let pattern_apply_ok = json!({
        "type": "object",
        "properties": {
            "added": { "type": "integer" },
            "present": { "type": "integer" },
            "removed": { "type": "integer" },
            "absent": { "type": "array", "items": { "type": "string" } },
            "declared": { "type": "array", "items": { "type": "string" } },
            "addedAxioms": edited.clone(),
            "removedAxioms": edited.clone(),
            "axiomsTruncated": { "type": "boolean" },
            "inserted": { "type": "integer" },
            "deleted": { "type": "integer" },
            "kept": { "type": "integer" },
            "committed": { "type": "boolean" },
            "pattern": { "type": "object", "properties": {
                "delimiter": { "type": "string" },
                "headers": { "type": "array", "items": { "type": "string" } },
                "rowsProcessed": { "type": "integer" },
                "rowsSkipped": { "type": "integer" },
                "rowsWithErrors": { "type": "integer" },
                "generated": { "type": "integer" },
                "valid": { "type": "boolean" },
                "diagnostics": { "type": "array", "items": pattern_diag.clone() },
                "diagnosticsTruncated": { "type": "boolean" }
            } }
        }
    });
    let pattern_errors = json!({
        "type": "object",
        "required": ["error", "code", "rowsProcessed", "rowsSkipped", "rowsWithErrors", "diagnostics", "diagnosticsTruncated"],
        "properties": {
            "error": { "type": "string" },
            "code": { "type": "string", "const": "pattern-errors" },
            "rowsProcessed": { "type": "integer" },
            "rowsSkipped": { "type": "integer" },
            "rowsWithErrors": { "type": "integer" },
            "diagnostics": { "type": "array", "items": pattern_diag.clone() },
            "diagnosticsTruncated": { "type": "boolean" }
        }
    });
    p.add(
        read(op(POST, "/$/ontology/{ds}/patterns/preview", "previewOntologyPatterns", "Ontology", "Preview axioms generated from a table"))
            .doc("Evaluates CSV or TSV spreadsheet rows against a ROBOT-template or DOSDP/Cellfie-style parameterized axiom pattern specification using the ontology's vocabulary and prefixes, without modifying the dataset. Returns deduplicated generated axioms (bounded by `limit`, default 200, max 2,000), counts of new and existing axioms matching the store, auto-declarations that `declare=true` would add, estimated RDF triples, and per-row diagnostics. The response carries the pattern preview entity tag (encoding the head commit, import-target digest, and dataset prefix binding digest) and commit headers for `If-Match` on apply.")
            .see("ontology")
            .param("at")
            .param("timeout")
            .body(
                true,
                "The table, pattern specification, and preview options.",
                json!({ "application/json": { "schema": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["table", "spec"],
                    "properties": {
                        "graph": selection["graph"],
                        "imports": selection["imports"],
                        "mode": selection["mode"],
                        "table": pattern_table.clone(),
                        "spec": pattern_spec.clone(),
                        "declare": { "type": "boolean", "description": "Whether missing entity declarations would be added on apply (true by default)." },
                        "target": { "type": "string", "description": "The graph that would take the added axioms." },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 2000, "description": "The most generated axioms listed in `axioms` (200 by default)." }
                    }
                } } }),
            )
            .resp_h(
                "200",
                "The preview of generated axioms, diff summary, and row diagnostics.",
                Some(json!({ "application/json": { "schema": {
                    "type": "object",
                    "properties": {
                        "dataset": { "type": "string" },
                        "commit": { "type": "integer" },
                        "graphs": { "type": "array", "items": { "type": "string" } },
                        "target": { "type": "string" },
                        "delimiter": { "type": "string", "enum": ["csv", "tsv"] },
                        "headers": { "type": "array", "items": { "type": "string" } },
                        "valid": { "type": "boolean" },
                        "rowsProcessed": { "type": "integer" },
                        "rowsSkipped": { "type": "integer" },
                        "rowsWithErrors": { "type": "integer" },
                        "generated": { "type": "integer" },
                        "newAxioms": { "type": "integer" },
                        "existingAxioms": { "type": "integer" },
                        "autoDeclarations": { "type": "array", "items": { "type": "object", "properties": { "iri": { "type": "string" }, "kind": { "type": "string" } } } },
                        "estimatedTriples": { "type": "integer" },
                        "axioms": { "type": "array", "items": {
                            "type": "object",
                            "properties": {
                                "type": { "type": "string" },
                                "ofn": { "type": "string" },
                                "manchester": { "type": ["string", "null"] },
                                "axiom": { "type": "object" },
                                "rows": { "type": "array", "items": { "type": "integer" } },
                                "status": { "type": "string", "enum": ["new", "existing"] }
                            }
                        } },
                        "axiomsTruncated": { "type": "boolean" },
                        "diagnostics": { "type": "array", "items": pattern_diag },
                        "diagnosticsTruncated": { "type": "boolean" }
                    }
                } } })),
                preview_headers,
            )
            .errors(&[400, 403, 404, 408, 413, 507]),
    );
    p.add(
        write_params(op(POST, "/$/ontology/{ds}/patterns/apply", "applyOntologyPatterns", "Ontology", "Generate and commit axioms from a table"))
            .doc("Evaluates CSV or TSV spreadsheet rows against a ROBOT-template or DOSDP/Cellfie-style parameterized axiom pattern specification under the writer lock and commits all generated axioms as one atomic ontology edit. Honors dataset write authorization, protected branches, target graph write grants, `If-Match` preconditions (including import-target and dataset prefix binding digest parity), `receipt=true`, and `dryRun=true` preview parity. With `onError: \"abort\"` (the default), any row diagnostic error refuses the commit with `422` (`pattern-errors`) and writes nothing; `onError: \"skip\"` discards erroneous rows atomically and commits the axioms from valid rows. Request-wide budget and structural specification errors refuse the commit under either policy.")
            .see("ontology")
            .param("ifMatch")
            .body(
                true,
                "The table, pattern specification, and commit options.",
                json!({ "application/json": { "schema": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["table", "spec"],
                    "properties": {
                        "graph": selection["graph"],
                        "imports": selection["imports"],
                        "mode": selection["mode"],
                        "table": pattern_table,
                        "spec": pattern_spec,
                        "declare": { "type": "boolean" },
                        "target": { "type": "string", "description": "The graph that takes the added axioms." },
                        "message": { "type": "string" },
                        "onError": { "type": "string", "enum": ["abort", "skip"], "description": "Whether row errors refuse the commit (`abort`, the default) or skip erroneous rows (`skip`)." }
                    }
                } } }),
            )
            .resp_h(
                "200",
                "What the commit wrote with pattern counts and diagnostics, a receipt-bearing response when `receipt=true` or `Accept: application/x-sparkles+json`, or a dry-run report (JSON, or RDF Patch when `Accept` prefers `application/rdf-patch`, `text/rdf-patch`, or `application/rdf-patch+thrift`) when `dryRun=true`.",
                Some(json!({
                    "application/json": { "schema": { "anyOf": [pattern_apply_ok.clone(), sref("DryRunReport")] } },
                    "application/x-sparkles+json": { "schema": { "allOf": [sref("Receipt"), pattern_apply_ok] } },
                    "application/rdf-patch": text(),
                    "text/rdf-patch": text(),
                    "application/rdf-patch+thrift": binary()
                })),
                apply_headers,
            )
            .errors(&[400, 403, 404, 408, 413])
            .resp_h(
                "412",
                "Precondition failed (`If-Match` did not match the current head, import-target digest, or dataset prefix binding digest), or a dry-run precondition failure report.",
                Some(json!({ "application/json": { "schema": { "anyOf": [sref("DryRunReport"), sref("Error")] } } })),
                dry_run_headers.clone(),
            )
            .resp_h(
                "422",
                "Pattern evaluation errors (`pattern-errors`), write validation refusal, or a dry-run validation rejection report.",
                Some(json!({ "application/json": { "schema": { "anyOf": [pattern_errors, sref("DryRunReport"), sref("Error")] } } })),
                dry_run_headers.clone(),
            )
            .resp_h(
                "507",
                "Projected RDF triple or payload budget refusal (`triple-limit`), storage limit refusal, or a dry-run storage refusal report.",
                Some(json!({ "application/json": { "schema": { "anyOf": [sref("DryRunReport"), sref("Error")] } } })),
                dry_run_headers,
            ),
    );
    let coedit_editor = json!({
        "type": "object",
        "properties": {
            "sessionId": { "type": "string" },
            "user": { "type": "string" },
            "displayName": { "type": "string" },
            "mode": { "type": "string", "enum": ["viewing", "editing"] },
            "joinedAt": { "type": "integer" },
            "lastSeen": { "type": "integer" }
        }
    });
    let coedit_presence_resp = json!({ "application/json": { "schema": {
        "type": "object",
        "properties": {
            "dataset": { "type": "string" },
            "branch": { "type": "string" },
            "graph": { "type": ["string", "null"] },
            "entity": { "type": "string" },
            "sessionId": { "type": "string" },
            "ttlSeconds": { "type": "integer" },
            "editors": { "type": "array", "items": coedit_editor.clone() }
        }
    } } });
    p.add(
        op(GET, "/$/ontology/{ds}/coedit/presence", "getOntologyCoeditPresence", "Ontology", "List active co-editors on an entity")
            .doc("Lists active co-editing sessions for one entity in a dataset, branch and graph. Requires read access to the dataset, branch and graph.")
            .see("ontology")
            .param("ds")
            .query_req("entity", s(), "The entity IRI.")
            .query("graph", s(), "Optional named graph IRI (defaults to the default graph).")
            .resp("200", "Active co-editors and session TTL.", Some(coedit_presence_resp.clone()))
            .errors(&[400, 403, 404]),
    );
    p.add(
        op(POST, "/$/ontology/{ds}/coedit/presence", "updateOntologyCoeditPresence", "Ontology", "Join or refresh co-editing presence on an entity")
            .doc("Registers or refreshes an editor presence session on one entity and broadcasts the update to connected co-editing streams. Setting `mode: \"editing\"` requires write access to the dataset, branch and graph. Presence carries only viewing or editing mode and no axiom text.")
            .see("ontology")
            .param("ds")
            .body(
                true,
                "Presence heartbeat payload.",
                json!({ "application/json": { "schema": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["entity", "sessionId"],
                    "properties": {
                        "entity": { "type": "string" },
                        "graph": { "type": ["string", "null"] },
                        "sessionId": { "type": "string" },
                        "displayName": { "type": "string" },
                        "mode": { "type": "string", "enum": ["viewing", "editing"] }
                    }
                } } }),
            )
            .resp("200", "Updated active co-editors list.", Some(coedit_presence_resp))
            .errors(&[400, 403, 404, 429]),
    );
    p.add(
        op(DELETE, "/$/ontology/{ds}/coedit/presence", "leaveOntologyCoeditPresence", "Ontology", "Leave co-editing presence on an entity")
            .doc("Removes an active presence session owned by the caller (or any session as dataset admin) and broadcasts the departure.")
            .see("ontology")
            .param("ds")
            .query_req("entity", s(), "The entity IRI.")
            .query_req("sessionId", s(), "The session identifier to remove.")
            .query("graph", s(), "Optional named graph IRI.")
            .resp(
                "200",
                "Whether the session was removed and the remaining editors.",
                Some(json!({ "application/json": { "schema": {
                    "type": "object",
                    "properties": {
                        "removed": { "type": "boolean" },
                        "editors": { "type": "array", "items": coedit_editor }
                    }
                } } })),
            )
            .errors(&[400, 403, 404]),
    );
    p.add(
        op(GET, "/$/ontology/{ds}/coedit/stream", "streamOntologyCoedit", "Ontology", "Stream live co-editing presence and entity deltas")
            .doc("Opens a Server-Sent Events stream (`text/event-stream`) delivering `presence`, `delta`, `resync` and `error` events for one entity in a dataset, branch and graph. Enforces read grants, masked delta recomputation under graph, triple and evidence restrictions, global and per-principal capacity limits, access revocation and clean shutdown drain.")
            .see("ontology")
            .param("ds")
            .query_req("entity", s(), "The entity IRI.")
            .query("graph", s(), "Optional named graph IRI.")
            .query("sessionId", s(), "Optional presence session identifier bound to this stream's lifetime.")
            .resp(
                "200",
                "Server-Sent Events stream of co-editing events.",
                Some(json!({ "text/event-stream": { "schema": { "type": "string" } } })),
            )
            .errors(&[400, 403, 404, 429]),
    );
    p.add(
        write_params(sel(op(DELETE, "/$/ontology/{ds}/entity", "removeOntologyEntity", "Ontology", "Remove an entity")))
            .doc("Removes an entity in one commit: its declarations, the axioms of the graphs read that mention it and the assertions about it that the store holds there. The ontology is read from the head under the writer lock. The answer is an edit's, and `removedAxioms` lists what the removal took. An IRI the ontology does not mention removes nothing and makes no commit.")
            .see("ontology")
            .param("ifMatch")
            .query("iri", s(), "The entity's IRI.")
            .query("message", s(), "The commit message, as the `Sparkles-Commit-Message` header gives it.")
            .resp(
                "200",
                "What the removal did, with the receipt when asked for.",
                Some(json!({ "application/json": { "schema": {
                    "type": "object",
                    "properties": {
                        "removed": { "type": "integer" },
                        "removedAxioms": edited.clone(),
                        "axiomsTruncated": { "type": "boolean" },
                        "deleted": { "type": "integer" },
                        "kept": { "type": "integer" },
                        "committed": { "type": "boolean" }
                    }
                } } })),
            )
            .errors(&[400, 403, 404, 408, 412, 422, 507]),
    );
}

fn forms(p: &mut Paths) {
    let term = json!({ "type": "object", "description": "A term in the SPARQL JSON results form: `{\"type\": \"uri\", \"value\": …}` or `{\"type\": \"literal\", \"value\": …, \"datatype\"?: …, \"xml:lang\"?: …}`. A blank node `{\"type\": \"bnode\", \"value\": label}` names a nested child: a stored one by the label the nested model gives it, or a new one that `nested` describes." });
    let field_changes = json!({ "type": "array", "items": { "type": "object", "required": ["field"], "properties": {
        "field": { "type": "string", "description": "The field's id, its path in SPARQL syntax." },
        "remove": { "type": "array", "items": term.clone(), "description": "Values to remove. A stored blank node of a field that declares `sh:node` also removes the child's visible quads when nothing else refers to it." },
        "add": { "type": "array", "items": term.clone(), "description": "Values to add. A blank node is a new child that `nested` describes." },
        "list": { "type": "array", "items": term.clone(), "description": "For a list field, the members its `rdf:List` takes in order, replacing the stored list. `remove` and `add` stay empty." }
    } } });
    let change = json!({ "application/json": { "schema": {
        "type": "object",
        "additionalProperties": false,
        "required": ["changes"],
        "properties": {
            "focus": { "type": "string", "description": "The IRI of the resource. Give either `focus` or `class`." },
            "class": { "type": "string", "description": "The class of a new instance, whose IRI the server mints from the `forms` setting's `newIri`. The change also adds the instance's `rdf:type`." },
            "branch": { "type": "string", "description": "The branch the form was opened on. A form opened on `main` saves where the dataset's `forms` setting says, which may be the caller's session branch." },
            "shapes": { "type": "string", "enum": ["guard", "graphs", "drafted", "skos"], "description": "The shapes the form was built from, when not the setting's. `skos` names the built-in SKOS shapes." },
            "changes": field_changes.clone(),
            "expect": { "type": "object", "additionalProperties": { "type": "array", "items": term.clone() }, "description": "The values the form loaded, by field id, for every changed field, and for a list field the members of its list in order." },
            "nested": { "type": "array", "description": "Changes to nested blank-node children, committed atomically with `changes`. Each entry names its `node`, the `parent` it hangs from (absent for the root, else another entry's node) and the parent's `field`. A stored child must be a visible value of that field now, and every node between it and the root needs an entry.", "items": { "type": "object", "required": ["node", "field"], "additionalProperties": false, "properties": {
                "node": term.clone(),
                "parent": term.clone(),
                "field": { "type": "string", "description": "The parent's field id." },
                "changes": field_changes,
                "expect": { "type": "object", "additionalProperties": { "type": "array", "items": term }, "description": "For a stored child, the values the form loaded for every changed field." }
            } } },
            "message": { "type": "string", "description": "The commit message." }
        }
    } } });
    p.add(
        op(GET, "/$/forms/{ds}", "getForm", "Validation", "The form of a resource")
            .doc("The fields that the property shapes of the node shapes targeting `focus` describe, laid out by `sh:group` and `sh:order` and labelled by `sh:name`, with the resource's values read under the caller's view, the widget of each field, the constraints the browser checks and the triples no property shape covers. Fields the caller's protections hide from reads are absent, and fields it cannot write are read-only with a `reason`. Reads follow the caller's query endpoint grants and writeability its update endpoint grants on the branch saves go to. A focus no shape targets answers `200` with no fields. With `class` instead of `focus`, the form is that of a new instance of the class, with the fields of the node shapes whose class targets select it and no values, and `focus` is `null`. `save` says where a save goes, and `guard` gives the write guard's mode.")
            .see("editing-forms")
            .query("focus", s(), "The IRI of the resource. Give either `focus` or `class`.")
            .query("class", s(), "The class of a new instance.")
            .query("shapes", json!({ "type": "string", "enum": ["guard", "graphs", "drafted", "skos"] }), "Where the shapes come from, when not the dataset's `forms` setting. `skos` names the built-in SKOS shapes of `GET /$/skos/shapes`, which only a request can choose.")
            .query("lang", s(), "The language labels are picked in, then English, then untagged.")
            .query("nested", json!({ "type": "boolean" }), "Also answer the blank-node children that fields declaring `sh:node` reach (`nestedNodes`) and the empty forms of new children (`templates`). A nested model past its allowances answers the flat form with `nested.refused`.")
            .params(&["branch", "at", "timeout"])
            .resp(
                "200",
                "The form model.",
                Some(json!({ "application/json": { "schema": {
                    "type": "object",
                    "required": ["formFormat", "focus", "types", "commit", "branch", "editable", "shapes", "groups", "fields", "other", "graph", "closed", "save"],
                    "properties": {
                        "formFormat": { "type": "integer", "enum": [1] },
                        "focus": { "type": ["string", "null"] },
                        "types": { "type": "array", "items": { "type": "string" } },
                        "commit": { "type": "integer" },
                        "branch": { "type": "string" },
                        "editable": { "type": "boolean", "description": "The caller may save changes through this form." },
                        "shapes": { "type": "object", "description": "`{source, nodeShapes, missing?, unknownHints}`." },
                        "groups": { "type": "array", "items": { "type": "object", "description": "`{iri, label, order}`." } },
                        "fields": { "type": "array", "items": { "type": "object", "description": "`{id, path, inverse, editable, reason?, label, description?, group, order, widget, editor?, viewer?, constraints, sources, values}`, where each value is `{term, graph, label?, readOnly?, items?}` and `items` lists the members of a list field's `rdf:List`. `constraints.list` holds a list field's lengths and member constraints, and `constraints.or` the options of `sh:or` or `sh:xone` over value shapes." } },
                        "other": { "type": "array", "items": { "type": "object", "description": "`{predicate, values}`." } },
                        "graph": { "type": ["string", "null"], "description": "The graph new values go into, `null` for the default graph." },
                        "closed": { "type": "boolean" },
                        "save": { "type": "object", "description": "`{to, branch, exists, mainProtected}`: `to` is `main` or `branch`." },
                        "guard": { "type": ["object", "null"], "description": "`{language, mode}` of the write guard." },
                        "nestedNodes": { "type": "array", "items": { "type": "object" }, "description": "With `nested=true`: `{id, term, anchors, …}` of each stored child, with the fields of a form model. Each anchor is `{parent, field, graph, inverse}`, where `parent` is `root` or another child's `id`." },
                        "templates": { "type": "array", "items": { "type": "object" }, "description": "With `nested=true`: `{node, …}`, the empty form of a new child under a field whose `constraints.node` is `node`." },
                        "nested": { "type": "object", "description": "`{refused}`: why the nested model was refused, when it was." }
                    }
                } } })),
            )
            .errors(&[400, 403, 404, 408, 501]),
    );
    p.add(
        op(GET, "/$/skos/shapes", "getSkosShapes", "Validation", "The built-in SKOS shapes")
            .doc("The SHACL shapes that lay out the forms of concept schemes, concepts, collections, ordered collections and SKOS-XL labels and check the integrity conditions of the SKOS Reference: S9, S13, S14, S27, S37 and S46, with S51, S52 and S58 of SKOS-XL and the literal forms of SKOS-XL labels counted for S13 and S14. Each result's message names its condition. Forms read them with `shapes=skos`, and `POST /{ds}/shacl` and `PUT /$/validation/{ds}` take the text as shapes.")
            .see("skos-shapes")
            .resp("200", "The shapes.", Some(json!({ "text/turtle": text() }))),
    );
    p.add(
        op(POST, "/$/forms/{ds}/check", "checkForm", "Validation", "Check a form's changes")
            .doc("Turns the changes, with those of nested children, into the quads one update deletes and inserts, runs it as a dry run and validates the nodes it touches at the state it would make against the form's shapes, whether or not the dataset has a guard. The answer is `200` with the write preview, the update, the fields another commit changed since the form loaded them (`conflicts`, which a save would refuse), and the validation results, each with the `field` it belongs to or `null`. A check of a session branch that does not exist yet previews its first commit on `main`'s head, which `main`'s protection does not refuse. A caller whose view hides part of the data gets no validation (`withheld`), as the validation routes refuse such callers. It needs write on the branch, through the update endpoint.")
            .see("editing-forms")
            .body(true, "The changes.", change.clone())
            .resp(
                "200",
                "The preview and the validation.",
                Some(json!({ "application/json": { "schema": {
                    "type": "object",
                    "required": ["branch", "preview", "update", "conflicts", "validation"],
                    "properties": {
                        "branch": { "type": "string" },
                        "preview": { "type": "object", "description": "The dry run, as a write preview answers it." },
                        "update": { "type": "string" },
                        "conflicts": { "type": "array", "items": { "type": "object" }, "description": "`{id, node?, now}` of each changed field whose stored values differ from `expect`, with the nested `node` it belongs to, and of each parent field a stored child no longer hangs from." },
                        "validation": { "type": "object", "description": "`{checked, withheld, timedOut, conforms, results}`." }
                    }
                } } })),
            )
            .errors(&[400, 403, 404, 408]),
    );
    p.add(
        op(POST, "/$/forms/{ds}/save", "saveForm", "Validation", "Save a form's changes")
            .doc("Commits the changes, with those of nested children, as one update with the message, when the stored values of every changed field are still those `expect` names and every stored child still hangs from its parent, compared under the writer lock. Otherwise it answers `409` with code `form-conflict` and the fields with their stored values `now` and nested `node`. The write guard runs as for any write. A save of a form opened on `main` while the `forms` setting sends saves to a branch creates the caller's session branch from `main`'s head when it does not exist.")
            .see("editing-forms")
            .body(true, "The changes.", change)
            .resp(
                "200",
                "The commit receipt.",
                Some(json!({ "application/json": { "schema": {
                    "type": "object",
                    "required": ["committed", "commit", "branch", "branchCreated"],
                    "properties": {
                        "committed": { "type": "boolean" },
                        "commit": { "type": "object" },
                        "branch": { "type": "string" },
                        "branchCreated": { "type": "boolean" },
                        "focus": { "type": "string", "description": "The resource saved, which for a new instance is the IRI minted for it." },
                        "dataset": { "type": "string" },
                        "datasetId": { "type": "string" },
                        "validation": { "type": "object" }
                    }
                } } })),
            )
            .errors(&[400, 403, 404, 408, 409, 422, 507]),
    );
}

fn server(p: &mut Paths) {
    p.add(
        op(GET, "/$/ping", "ping", "Server", "Liveness check")
            .doc("Answers `200` with a timestamp whenever the process serves HTTP.")
            .see("server")
            .resp(
                "200",
                "The server's time.",
                Some(json!({ "text/plain": text() })),
            ),
    );
    p.add(
        op(
            POST,
            "/$/ping",
            "pingPost",
            "Server",
            "Liveness check (POST)",
        )
        .see("server")
        .resp(
            "200",
            "The server's time.",
            Some(json!({ "text/plain": text() })),
        ),
    );
    p.add(
        op(
            GET,
            "/$/whoami",
            "whoami",
            "Authentication",
            "The caller and its permissions",
        )
        .doc("Answers `401` only for invalid credentials.")
        .see("whoami")
        .json("200", "The caller.", "Whoami"),
    );
    let resource_metadata = json!({
        "type": "object",
        "required": ["resource", "authorization_servers", "scopes_supported", "bearer_methods_supported"],
        "properties": {
            "resource": { "type": "string", "format": "uri", "description": "The resource identifier of `/$/mcp`: `server.public_url` followed by `/$/mcp`." },
            "authorization_servers": { "type": "array", "items": { "type": "string", "format": "uri" }, "description": "The issuer of the `[oidc]` provider." },
            "scopes_supported": { "type": "array", "items": { "type": "string" } },
            "bearer_methods_supported": { "type": "array", "items": { "type": "string", "enum": ["header"] } },
            "resource_name": { "type": "string" }
        }
    });
    for (path, id, summary) in [
        (
            "/.well-known/oauth-protected-resource",
            "oauthProtectedResource",
            "Protected-resource metadata of the MCP endpoint",
        ),
        (
            "/.well-known/oauth-protected-resource/$/mcp",
            "oauthProtectedResourceMcp",
            "Protected-resource metadata of the MCP endpoint (path-suffixed)",
        ),
    ] {
        p.add(
            op(GET, path, id, "MCP", summary)
                .doc("RFC 9728 metadata that tells MCP clients which authorization server issues tokens for `/$/mcp` and which scopes it takes. Both paths answer the same document. `404` unless the server runs with `--mcp`, an auth configuration and an `[oidc]` provider.")
                .see("oauth-for-the-mcp-endpoint")
                .json_inline("200", "The metadata.", resource_metadata.clone())
                .errors(&[404]),
        );
    }
    for (m, id) in [(GET, "getServer"), (POST, "getServerPost")] {
        p.add(
            op(m, "/$/server", id, "Server", "Server information")
                .doc("The version, uptime, datasets and limits. Anonymous callers get no `version` or `limits` when auth is on.")
                .see("server")
                .json("200", "The server.", "ServerInfo"),
        );
    }
    p.add(
        op(GET, "/$/metrics", "metrics", "Server", "Metrics")
            .doc("Prometheus text format 0.0.4, or a JSON snapshot with `format=json`. `404` with `--no-metrics`.")
            .see("metrics")
            .query("format", json!({ "type": "string", "enum": ["json"] }), "`json` for a `MetricsSnapshot`.")
            .resp(
                "200",
                "The metrics.",
                Some(json!({
                    "text/plain": text(),
                    "application/json": { "schema": sref("MetricsSnapshot") },
                })),
            ),
    );
    p.add(
        op(GET, "/$/server/memory", "serverMemory", "Server", "Server memory")
            .doc("The query memory pool (capacity, bytes granted, requests waiting) and the block, result, SERVICE and history caches, with the bytes each dataset holds in the shared ones.")
            .see("budgets")
            .json("200", "The memory state.", "ServerMemory"),
    );
    p.add(
        op(GET, "/$/ready", "ready", "Server", "Readiness check")
            .doc("`200` when the server is ready and `503` otherwise, both with `ReadyInfo`. The server is `starting` while datasets open and `degraded` when one failed to open, which is not ready unless `--ready-ignore-failed` is set. Without `metrics`, only readable datasets are listed.")
            .see("server")
            .json("200", "Ready.", "ReadyInfo")
            .json("503", "Starting, degraded or draining.", "ReadyInfo"),
    );
    p.add(
        op(
            GET,
            "/$/ready/{ds}",
            "readyDataset",
            "Server",
            "Readiness of one dataset",
        )
        .see("server")
        .json("200", "Ready.", "ReadyInfo")
        .json("503", "Not ready.", "ReadyInfo"),
    );
    p.add(
        op(
            GET,
            "/$/health/primary",
            "healthPrimary",
            "Server",
            "Role-aware readiness for primary datasets",
        )
        .doc("Answers `200` when at least one open dataset has role `primary`, else `503`.")
        .see("replication")
        .json(
            "200",
            "At least one primary dataset is open.",
            "RoleHealthResponse",
        )
        .json("503", "No primary dataset is open.", "RoleHealthResponse"),
    );
    p.add(
        op(
            GET,
            "/$/health/replica",
            "healthReplica",
            "Server",
            "Role-aware readiness for ready replica datasets",
        )
        .doc("Answers `200` when at least one replica dataset is ready within its lag and contact bounds, else `503`.")
        .see("replication")
        .json("200", "At least one replica dataset is ready.", "RoleHealthResponse")
        .json("503", "No replica dataset is ready.", "RoleHealthResponse"),
    );
    p.add(
        op(
            GET,
            "/$/health/read",
            "healthRead",
            "Server",
            "Role-aware readiness for readable datasets",
        )
        .doc("Answers `200` when at least one primary or ready replica dataset can serve reads, else `503`.")
        .see("replication")
        .json("200", "At least one readable dataset is ready.", "RoleHealthResponse")
        .json("503", "No readable dataset is ready.", "RoleHealthResponse"),
    );
}

fn replication(p: &mut Paths) {
    let tag = "Replication";
    p.add(
        op(
            GET,
            "/$/replication/{ds}",
            "getReplicationStatus",
            tag,
            "Get replication status for a dataset",
        )
        .doc("Returns replication role, lineage, known followers or lag state for the dataset.")
        .see("replication")
        .json("200", "Replication status.", "ReplicationStatus")
        .errors(&[503]),
    );
    p.add(
        op(
            GET,
            "/$/replication/{ds}/commits",
            "streamReplicationCommits",
            tag,
            "Long-poll replication commit stream",
        )
        .doc("Streams RDF Patch replication envelopes after `after`. Long-polls up to `wait` seconds when caught up. Answers `409` on lineage mismatch or cursor ahead of head, and `410` when history is no longer retained.")
        .see("replication")
        .query("after", int(), "Last commit sequence applied by the follower.")
        .query("wait", int(), "Long-poll wait in seconds (0 to 60).")
        .query("maxBytes", int(), "Soft response byte budget.")
        .query("bulkChanges", boolean(), "Stream bulk commit net changes instead of emitting BulkCopy.")
        .query("follower", s(), "Follower name recorded for bounded history holds.")
        .param("sparklesDatasetId")
        .header(
            "Sparkles-Replication-Prev-Hash",
            s(),
            "Follower's previous recordHash for observability.",
        )
        .resp_h(
            "200",
            "RDF Patch stream of replication envelopes (empty body when caught up).",
            Some(json!({
                "application/rdf-patch": text(),
                "application/rdf-patch+binary": binary(),
            })),
            json!({
                "Sparkles-Dataset-Id": { "description": "Primary dataset UUID.", "schema": s() },
                "Sparkles-Head": { "description": "Primary head commit sequence.", "schema": int() },
                "Sparkles-Replication-Next": { "description": "Last stream position included in this response.", "schema": int() },
                "Sparkles-Settings-Tag": { "description": "SHA-256 tag of followed settings.", "schema": s() },
            }),
        )
        .errors(&[400, 409, 410, 503]),
    );
    p.add(
        op(
            POST,
            "/$/replication/{ds}/captures",
            "createReplicationCapture",
            tag,
            "Create a consistent replication capture",
        )
        .doc("Creates a bounded snapshot capture lease for replica bootstrap or catch-up. Answers `429` with `Retry-After` when active captures reach the per-dataset limit.")
        .see("replication")
        .json("201", "Capture manifest.", "CaptureManifest")
        .errors(&[429, 503]),
    );
    p.add(
        op(
            GET,
            "/$/replication/{ds}/captures/{id}",
            "getReplicationCapture",
            tag,
            "Inspect an open replication capture",
        )
        .see("replication")
        .json("200", "Capture manifest.", "CaptureManifest")
        .errors(&[503]),
    );
    p.add(
        op(
            DELETE,
            "/$/replication/{ds}/captures/{id}",
            "deleteReplicationCapture",
            tag,
            "Release a replication capture lease",
        )
        .see("replication")
        .no_content("Capture lease released.")
        .errors(&[503]),
    );
    p.add(
        op(
            GET,
            "/$/replication/{ds}/captures/{id}/files/{*path}",
            "downloadReplicationCapturePiece",
            tag,
            "Download one piece of a captured file",
        )
        .doc("Downloads one piece of a file listed in the capture manifest, accompanied by an RFC 9530 `Content-Digest` SHA-256 header.")
        .see("replication")
        .query("piece", int(), "Zero-based piece index.")
        .resp_h(
            "200",
            "Raw bytes of the requested piece.",
            Some(json!({ "application/octet-stream": binary() })),
            json!({
                "Content-Digest": { "description": "RFC 9530 SHA-256 digest of the piece bytes.", "schema": s() },
            }),
        )
        .errors(&[400, 503]),
    );
    p.add(
        op(
            GET,
            "/$/replication/{ds}/settings",
            "getReplicationSettings",
            tag,
            "Get followed dataset settings snapshot",
        )
        .doc("Returns the primary's followed settings on `main` and their SHA-256 tag.")
        .see("replication")
        .resp_h(
            "200",
            "Followed settings payload.",
            Some(json!({ "application/json": { "schema": sref("ReplicationSettingsPayload") } })),
            json!({
                "Sparkles-Settings-Tag": { "description": "SHA-256 tag of followed settings.", "schema": s() },
            }),
        )
        .errors(&[503]),
    );
    p.add(
        op(
            POST,
            "/$/replication/{ds}/promote",
            "promoteReplica",
            tag,
            "Promote a replica to a writable primary",
        )
        .doc("Stops and drains the follower, appends the previous identity to `lineage`, assigns a new dataset UUID and switches the role to `primary`.")
        .see("replication")
        .query("catchUp", int(), "Seconds to wait for replica catch-up before promoting (0 to 60).")
        .json_body(false, "ReplicationPromoteRequest")
        .json("200", "Promoted dataset identity and lineage.", "ReplicationPromoteResponse")
        .errors(&[400, 409, 503]),
    );
    p.add(
        op(
            POST,
            "/$/replication/{ds}/demote",
            "demoteDataset",
            tag,
            "Demote a dataset so it refuses writes",
        )
        .doc("Stops any follower and sets the dataset's durable role to `demoted`.")
        .see("replication")
        .json(
            "200",
            "Demoted dataset status.",
            "ReplicationDemoteResponse",
        )
        .errors(&[503]),
    );
    p.add(
        op(
            POST,
            "/$/replication/{ds}/follow",
            "followPrimary",
            tag,
            "Point a replica or demoted dataset at an upstream primary",
        )
        .doc("Configures or retargets a follower against an upstream primary URL. Refuses writable primaries with `409` and enforces the server's outbound URL policy with `403`.")
        .see("replication")
        .json_body(true, "ReplicationFollowRequest")
        .json("200", "Updated follower target.", "ReplicationFollowResponse")
        .errors(&[400, 409, 503]),
    );
    p.add(
        op(
            POST,
            "/$/replication/{ds}/pause",
            "pauseReplica",
            tag,
            "Pause a replica follower",
        )
        .see("replication")
        .json("200", "Follower paused.", "ReplicationStateResponse"),
    );
    p.add(
        op(
            POST,
            "/$/replication/{ds}/resume",
            "resumeReplica",
            tag,
            "Resume a paused replica follower",
        )
        .see("replication")
        .json("200", "Follower resumed.", "ReplicationStateResponse")
        .errors(&[409]),
    );
    p.add(
        op(
            POST,
            "/$/replication/{ds}/reseed",
            "reseedReplica",
            tag,
            "Reseed a replica from a fresh verified capture",
        )
        .doc("Downloads a verified capture from the primary, replaces the dataset in place while preserving `.kept-*`, clears `diverged` and resumes following.")
        .see("replication")
        .json("200", "Reseeded head commit.", "ReplicationReseedResponse")
        .errors(&[503]),
    );
}

fn datasets(p: &mut Paths) {
    p.add(
        op(
            GET,
            "/$/datasets",
            "listDatasets",
            "Datasets",
            "List datasets",
        )
        .doc("The datasets the caller may read.")
        .see("datasets-admin")
        .json("200", "The datasets.", "DatasetList"),
    );
    p.add(
        op(POST, "/$/datasets", "createDataset", "Datasets", "Create a dataset")
            .doc("The form or JSON body has `dbName` and `dbType`, which may also be query parameters. A body in an RDF syntax is a Fuseki service description (an assembler).")
            .see("datasets-admin")
            .query("dbName", s(), "The dataset name.")
            .query("dbType", s(), "`persistent` (or `tdb2`, `tdb`) or `mem`.")
            .body(
                false,
                "The dataset to create.",
                json!({
                    "application/json": { "schema": sref("CreateDataset") },
                    "application/x-www-form-urlencoded": { "schema": sref("CreateDataset") },
                    "text/turtle": text(),
                    "application/trig": text(),
                    "application/n-triples": text(),
                    "application/n-quads": text(),
                    "application/rdf+xml": text(),
                    "application/ld+json": text(),
                }),
            )
            .json("201", "Created.", "DatasetInfo")
            .errors(&[400, 409, 501]),
    );
    p.add(
        op(
            GET,
            "/$/datasets/{ds}",
            "getDataset",
            "Datasets",
            "Get a dataset",
        )
        .see("datasets-admin")
        .json("200", "The dataset.", "DatasetInfo"),
    );
    p.add(
        op(POST, "/$/datasets/{ds}", "setDatasetState", "Datasets", "Take a dataset offline or bring it back")
            .doc("Fuseki's dataset state. An offline dataset answers `503` on its own endpoints. The state is not persisted.")
            .see("datasets-admin")
            .query_req("state", json!({ "type": "string", "enum": ["offline", "active"] }), "The new state.")
            .resp("200", "The state was set.", None)
            .errors(&[400]),
    );
    p.add(
        op(
            DELETE,
            "/$/datasets/{ds}",
            "deleteDataset",
            "Datasets",
            "Delete a dataset",
        )
        .doc("Removes the dataset and its files.")
        .see("datasets-admin")
        .resp("200", "Deleted.", None),
    );
    p.add(
        op(POST, "/$/datasets/{ds}/rename", "renameDataset", "Datasets", "Rename a dataset")
            .doc("Requires server-admin. Refused while source or destination is covered by a dataset grant, or while persistent dataset handles remain alive. Dataset identity is retained.")
            .body(true, "The new name.", json!({"application/json": {"schema": {
                "type": "object", "required": ["name"], "properties": {"name": {"type": "string"}}
            }}}))
            .json_inline("200", "Renamed.", json!({"type": "object", "required": ["name", "renamedFrom"],
                "properties": {"name": {"type": "string"}, "renamedFrom": {"type": "string"}}}))
            .errors(&[400, 409]),
    );
    p.add(
        op(POST, "/$/datasets/{ds}/clone", "cloneDataset", "Datasets", "Clone a dataset")
            .doc("Copies one consistent snapshot into a new persistent dataset. Parameters come from the query string, a form or a JSON body.")
            .see("clone")
            .query("name", s(), "The new dataset's name.")
            .query("inferences", json!({ "type": "string", "enum": ["copy", "drop"] }), "Copy the inferred graph (default) or drop it.")
            .param("at")
            .body(
                false,
                "The clone's parameters.",
                json!({
                    "application/json": { "schema": sref("CloneRequest") },
                    "application/x-www-form-urlencoded": { "schema": sref("CloneRequest") },
                }),
            )
            .task()
            .errors(&[400, 409]),
    );
    for (m, id) in [(GET, "getDatasetStats"), (POST, "getDatasetStatsPost")] {
        p.add(
            op(m, "/$/stats/{ds}", id, "Datasets", "Dataset statistics")
                .doc("Sizes, graphs, top predicates and classes, caches, reasoning, quota and Fuseki's request counters.")
                .see("datasets-admin")
                .param("at")
                .json("200", "The statistics.", "DatasetStats"),
        );
    }
}

fn fuseki(p: &mut Paths) {
    for (m, id) in [(GET, "fusekiStats"), (POST, "fusekiStatsPost")] {
        p.add(
            op(m, "/$/stats", id, "Fuseki", "Fuseki's statistics")
                .doc("The request counters of every dataset the caller may read.")
                .see("datasets-admin")
                .json("200", "The counters.", "FusekiStats"),
        );
    }
    for (m, id) in [(GET, "listBackupFiles"), (POST, "listBackupFilesPost")] {
        p.add(
            op(m, "/$/backups-list", id, "Fuseki", "List N-Quads backup files")
                .doc("The files in `<data>/backups`. A caller without `server-admin` sees those of the datasets it administers.")
                .see("datasets-admin")
                .json("200", "The file names, sorted.", "BackupFiles"),
        );
    }
    type Fields = &'static [(&'static str, &'static str)];
    const SYNTAX: (&str, &str) = ("languageSyntax", "`SPARQL` (default) or `ARQ`.");
    let validators: [(&'static str, &str, &str, Fields); 5] = [
        (
            "/$/validate/query",
            "Query",
            "Validate a SPARQL query",
            &[("query", "The query."), SYNTAX],
        ),
        (
            "/$/validate/update",
            "Update",
            "Validate a SPARQL update",
            &[("update", "The update."), SYNTAX],
        ),
        (
            "/$/validate/iri",
            "Iri",
            "Validate IRIs",
            &[("iri", "An IRI (repeatable).")],
        ),
        (
            "/$/validate/data",
            "Data",
            "Validate RDF data",
            &[
                ("data", "The data."),
                (
                    "languageSyntax",
                    "Jena's syntax name, `N-Quads` by default.",
                ),
            ],
        ),
        (
            "/$/validate/langtag",
            "Langtag",
            "Validate language tags",
            &[("langtag", "A language tag (repeatable); `lang` works too.")],
        ),
    ];
    for (route, id, summary, params) in validators {
        for (m, suffix) in [(GET, ""), (POST, "Post")] {
            let mut o = op(m.clone(), route, &format!("validate{id}{suffix}"), "Fuseki", summary)
                .doc("Answers in JSON when `Accept` prefers `application/json` to `text/html`, else as an HTML page.")
                .see("validators");
            if m == GET {
                for (q, d) in params {
                    o = o.query(q, s(), d);
                }
            } else {
                let mut props = Map::new();
                for (q, d) in params {
                    props.insert((*q).into(), json!({ "type": "string", "description": d }));
                }
                o = o.body(
                    true,
                    "The input.",
                    json!({ "application/x-www-form-urlencoded": { "schema": { "type": "object", "properties": props } } }),
                );
            }
            p.add(
                o.resp(
                    "200",
                    "The result.",
                    Some(json!({
                        "application/json": { "schema": sref("ValidatorResult") },
                        "text/html": text(),
                    })),
                )
                .errors(&[400]),
            );
        }
    }
}

fn schema(p: &mut Paths) {
    let selection = |o: Op| {
        o.param("graphSel")
            .query(
                "declaredGraph",
                s(),
                "The graphs read for declarations; the same as `graph` by default.",
            )
            .param("reasoning")
            .query(
                "declared",
                json!({ "type": "string", "enum": ["asserted", "all"] }),
                "`all` also reads declarations from the inferred graph.",
            )
            .query(
                "detail",
                json!({ "type": "string", "enum": ["subjectClasses"] }),
                "List the classes of each predicate's subjects.",
            )
            .param("timeout")
            .param("at")
    };
    p.add(
        selection(op(GET, "/$/schema/{ds}", "getSchema", "Schema", "Schema summary"))
            .doc("Classes and predicates with exact counts and their declarations, and the constraints layer. An RDF `Accept` or `format` gets a VoID description.")
            .see("schema-discovery")
            .query("shapes", s(), "The constraints layer's sources: `guard`, `default`, a graph IRI or `none` (repeatable).")
            .param("limit")
            .param("format")
            .query("declarations", boolean(), "VoID: `false` leaves the declarations out.")
            .resp(
                "200",
                "The report, or its VoID description.",
                Some({
                    let mut m = Map::new();
                    m.insert("application/json".into(), json!({ "schema": sref("SchemaSummary") }));
                    media(&RDF[..6], &mut m);
                    J::Object(m)
                }),
            )
            .errors(&[400, 408, 409, 413]),
    );
    for (route, id, summary, page) in [
        (
            "/$/schema/{ds}/classes",
            "listSchemaClasses",
            "List classes",
            "ClassPage",
        ),
        (
            "/$/schema/{ds}/predicates",
            "listSchemaPredicates",
            "List predicates",
            "PredicatePage",
        ),
    ] {
        p.add(
            selection(op(GET, route, id, "Schema", summary))
                .see("schema-discovery")
                .params(&["limit", "cursor"])
                .json("200", "One page.", page)
                .errors(&[400, 408, 409, 413])
                .paginated("cursor", &["limit", "cursor"], "next"),
        );
    }
    p.add(
        op(GET, "/$/schema/{ds}/shapes", "draftShapes", "Schema", "Draft shapes from the data")
            .doc("SHACL shapes and a ShEx schema drafted from the data, as a starting point for write-time validation.")
            .see("drafted-shapes")
            .param("graphSel")
            .param("reasoning")
            .query("support", json!({ "type": "number", "exclusiveMinimum": 0, "maximum": 1 }), "The share of instances a constraint must hold for.")
            .param("format")
            .param("timeout")
            .resp(
                "200",
                "The drafted shapes.",
                Some(json!({
                    "application/json": { "schema": { "type": "object" } },
                    "text/turtle": text(),
                    "text/shex": text(),
                    "text/shaclc": text(),
                })),
            )
            .errors(&[400, 408]),
    );
    p.add(
        op(
            GET,
            "/$/schema/{ds}/constraints",
            "getSchemaConstraints",
            "Schema",
            "The constraints layer",
        )
        .doc("What the dataset's SHACL shapes require of the instances of each class.")
        .see("constraints-layer")
        .query(
            "shapes",
            s(),
            "The sources: `guard`, `default`, a graph IRI or `none` (repeatable).",
        )
        .json("200", "The constraints layer.", "ConstraintsReport")
        .errors(&[400]),
    );
    p.add(
        op(
            GET,
            "/$/schema/{ds}/profiles",
            "getClassProfiles",
            "Schema",
            "Class profiles",
        )
        .doc("For each class with instances, the predicates its instances use, with counts, cardinalities and object kinds, and the predicates that point to them.")
        .see("class-profiles")
        .param("graphSel")
        .param("reasoning")
        .param("at")
        .param("timeout")
        .query("class", s(), "Profile only this class (repeatable).")
        .resp(
            "200",
            "The class profiles.",
            Some(json!({ "application/json": { "schema": { "type": "object" } } })),
        )
        .errors(&[400, 408, 410]),
    );
    p.add(
        op(
            POST,
            "/$/graph/{ds}/groups",
            "getGraphGroups",
            "Schema",
            "Groups of a class or group",
        )
        .doc("Groups the instances of a class, or of a group from an earlier answer, by the communities F14 wrote, by a property's most frequent values or ranges, or into the members themselves, and counts the edges between the groups, to the sibling groups of the path and to the other classes. `by` is `auto` (the default), `members`, `{\"community\": IRI}`, `{\"property\": IRI, \"buckets\": n}` or `{\"reports\": {\"level\": n}}`. The last groups the whole dataset by its GraphRAG community hierarchy, leaves `within` out, reads only main and answers `available: false` with a reason, and nothing from the reports, when the caller's access does not cover the reports graph. Every count comes from queries run under the caller's view, timeout and memory budget, so it needs read through the query endpoint and fails with `507` like a query. Answers hold at most 5,000 groups or members and 20,000 edges, and say when they were cut. An edge's ends are `g:` and a group id, `c:` and a class IRI, or `m:` and a member IRI.")
        .see("graph-overview")
        .param("timeout")
        .param("reasoning")
        .body(
            true,
            "What to group and how.",
            json!({ "application/json": { "schema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "within": { "type": "object", "description": "`{\"class\": IRI}` or `{\"group\": id}`. It is required except with `by: {\"reports\": {}}`." },
                    "by": { "description": "`auto`, `members`, `{\"community\": IRI}`, `{\"property\": IRI, \"buckets\": n}` with 2 to 48 buckets and 12 by default, or `{\"reports\": {\"level\": n, \"graph\": IRI}}` with a level from 0 to 15 and 0 by default." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 5000, "description": "Groups or members at most, and the size under which `auto` lists the members." },
                    "at": { "type": "string", "description": "A commit, time or named snapshot." }
                }
            } } }),
        )
        .resp(
            "200",
            "The groups or members, and the edges.",
            Some(json!({ "application/json": { "schema": {
                "type": "object",
                "required": ["commit", "within", "grouping", "groups", "edges", "truncated"],
                "properties": {
                    "commit": { "type": "integer" },
                    "within": { "type": "object" },
                    "grouping": { "type": "object" },
                    "communities": { "type": "boolean" },
                    "groups": { "type": "array", "items": { "type": "object" } },
                    "members": { "type": "array", "items": { "type": "object" } },
                    "edges": { "type": "array", "items": { "type": "object" } },
                    "truncated": { "type": "boolean" },
                    "note": { "type": "string" },
                    "available": { "type": "boolean", "description": "A GraphRAG grouping only. It is false when the caller may not read the reports graph or the reports hold no communities." },
                    "unavailable": { "type": "string", "enum": ["access", "none"] },
                    "reason": { "type": "string" },
                    "levels": { "type": "array", "items": { "type": "object" }, "description": "A GraphRAG grouping only. The levels of the hierarchy and their community counts." }
                }
            } } })),
        )
        .errors(&[400, 403, 404, 408, 503, 507]),
    );
    p.add(
        op(
            POST,
            "/$/graph/{ds}/facets",
            "getGraphFacets",
            "Schema",
            "Facet histograms of a set",
        )
        .doc("Counts the entities of a set by ranges of round width of a property's numbers or of the years of its dates, or by its 12 most frequent values, with the entities that have no value. The set is a class, up to 20,000 IRIs, or the distinct values of a variable of a `SELECT` query, and a set above 1,000,000 entities is refused with `507`. Each brush in `filters` keeps the entities with a value in its range or among its values, and each facet counts the set filtered by every brush but its own, so the facets filter each other. `matching` counts the set under every brush. A facet over a budget carries an `error` while the others stay. `candidates: true` also lists the properties of a sample of the set, ranked by the share that has a value. Every count comes from queries run under the caller's view, timeout and memory budget, so it needs read through the query endpoint and fails with `507` like a query.")
        .see("facets")
        .param("timeout")
        .param("reasoning")
        .body(
            true,
            "The set, its facets and the brushes.",
            json!({ "application/json": { "schema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["within"],
                "properties": {
                    "within": { "type": "object", "description": "`{\"class\": IRI}`, `{\"nodes\": [IRI, …]}` with up to 20,000 IRIs, or `{\"query\": SELECT, \"variable\": name}`." },
                    "facets": { "type": "array", "maxItems": 6, "items": { "type": "object", "description": "`{\"property\": IRI, \"bins\"?: 2–40, \"top\"?: 1–12, \"kind\"?: \"numeric\" | \"date\" | \"values\", \"edges\"?: [number, …], \"bars\"?: [term, …]}`. `edges` and `bars` hand back the ranges or values of an earlier answer." } },
                    "filters": { "type": "array", "maxItems": 6, "items": { "type": "object", "description": "`{\"property\": IRI, \"range\": [from, to], \"kind\"?: \"numeric\" | \"date\"}`, where a date range is in whole years and `to` is excluded, or `{\"property\": IRI, \"values\": [term, …]}` with terms in the SPARQL JSON results form." } },
                    "candidates": { "type": "boolean", "description": "Also list the properties of the set." },
                    "at": { "type": "string", "description": "A commit, time or named snapshot." }
                }
            } } }),
        )
        .resp(
            "200",
            "The counts of each facet.",
            Some(json!({ "application/json": { "schema": {
                "type": "object",
                "required": ["commit", "size", "matching", "facets", "truncated"],
                "properties": {
                    "commit": { "type": "integer" },
                    "size": { "type": "integer", "description": "Entities in the set." },
                    "matching": { "type": "integer", "description": "Entities of the set under every brush." },
                    "facets": { "type": "array", "items": { "type": "object", "description": "`property`, `kind`, `missing`, and `bins` of `{from, to, count}` for a range facet or `values` of `{value, count, label?}` and `other` for a bar list, or `error` with its `budget` and `message`." } },
                    "candidates": { "type": "array", "items": { "type": "object", "description": "`{property, share, kind}`." } },
                    "truncated": { "type": "boolean", "description": "The candidates come from a sample of the set or were cut to 40." }
                }
            } } })),
        )
        .errors(&[400, 403, 404, 408, 503, 507]),
    );
    p.add(
        op(
            GET,
            "/$/schema/{ds}/diff",
            "getSchemaDiff",
            "Schema",
            "Schema diff",
        )
        .doc("Compares the schema reports of two states of the dataset, field by field.")
        .see("schema-diffs")
        .query_req("from", s(), "The earlier state, in any form `at` takes.")
        .query(
            "to",
            s(),
            "The later state, in any form `at` takes (default: the head).",
        )
        .param("graphSel")
        .param("reasoning")
        .param("timeout")
        .resp(
            "200",
            "The changes between the two reports.",
            Some(json!({ "application/json": { "schema": { "type": "object" } } })),
        )
        .errors(&[400, 408, 410]),
    );
}

fn admin(p: &mut Paths) {
    p.add(
        op(
            POST,
            "/$/compact/{ds}",
            "compactDataset",
            "Datasets",
            "Compact a dataset",
        )
        .doc("Merges the delta into a new index generation while writes go on.")
        .see("datasets-admin")
        .task()
        .errors(&[409]),
    );
    p.add(
        license_task(op(
            POST,
            "/$/backup/{ds}",
            "backupNquads",
            "Backups",
            "Write an N-Quads backup file",
        )
        .doc("Writes a compressed N-Quads dump to `<data>/backups`. The licence policy can refuse the dump with `403 license-policy-refused`.")
        .see("datasets-admin")
        .query(
            "compression",
            json!({ "type": "string", "enum": ["gzip", "xz", "bzip2", "zstd", "brotli", "lz4", "none"] }),
            "The codec.",
        )
        .query("level", int(), "The codec's level.")),
    );
    p.add(
        op(GET, "/$/reason/{ds}", "getReasoning", "Reasoning", "Reasoning status")
            .doc("The materialized inferences and whether they are current, or `{reasoning: null, head}`.")
            .see("reasoning-status-and-diagnostics")
            .json("200", "The status.", "ReasoningStatus"),
    );
    p.add(
        op(
            POST,
            "/$/reason/{ds}",
            "reason",
            "Reasoning",
            "Materialize inferences",
        )
        .see("datasets-admin")
        .body(
            true,
            "The profile and its inputs.",
            json!({
                "application/json": { "schema": sref("ReasonRequest") },
                "application/x-www-form-urlencoded": { "schema": { "type": "object" } },
            }),
        )
        .task()
        .errors(&[400, 409]),
    );
    p.add(
        op(
            DELETE,
            "/$/reason/{ds}",
            "clearReasoning",
            "Reasoning",
            "Drop materialized inferences",
        )
        .see("datasets-admin")
        .json_inline("200", "Dropped.", json!({ "type": "object" })),
    );
    p.add(
        op(
            PUT,
            "/$/reason/{ds}/auto",
            "setAutoReasoning",
            "Reasoning",
            "Set automatic re-runs",
        )
        .see("datasets-admin")
        .json_body(true, "AutoReasonRequest")
        .json("200", "The reasoning status.", "ReasoningStatus")
        .errors(&[400, 409]),
    );
    p.add(
        op(
            DELETE,
            "/$/reason/{ds}/auto",
            "clearAutoReasoning",
            "Reasoning",
            "Remove the dataset's automatic re-run setting",
        )
        .see("datasets-admin")
        .json("200", "The reasoning status.", "ReasoningStatus"),
    );
    p.add(
        op(
            GET,
            "/$/reason/{ds}/query",
            "getQueryReasoning",
            "Reasoning",
            "The dataset's query-time reasoning setting",
        )
        .see("automatic-choice")
        .json("200", "The setting.", "QueryReasoningSetting"),
    );
    p.add(
        op(
            PUT,
            "/$/reason/{ds}/query",
            "setQueryReasoning",
            "Reasoning",
            "Set the dataset's query-time reasoning",
        )
        .see("automatic-choice")
        .json_body(true, "QueryReasoningSetting")
        .json("200", "The setting.", "QueryReasoningSetting")
        .errors(&[400]),
    );
    p.add(
        op(
            DELETE,
            "/$/reason/{ds}/query",
            "clearQueryReasoning",
            "Reasoning",
            "Remove the dataset's query-time reasoning setting",
        )
        .see("automatic-choice")
        .json("200", "The setting, now empty.", "QueryReasoningSetting"),
    );
    p.add(
        op(
            GET,
            "/$/reason/{ds}/diagnostics",
            "reasoningDiagnostics",
            "Reasoning",
            "Inconsistency diagnostics",
        )
        .doc("OWL 2 RL inconsistency checks. With justify=true, attach the first subset-minimal support to each finding under one deadline and check budget.")
        .query("justify", boolean(), "Attach first minimal supports.")
        .query("maxChecks", int(), "The most oracle checks shared by all requested supports.")
        .see("reasoning-status-and-diagnostics")
        .json("200", "The report.", "DiagnosticsReport"),
    );
    p.add(
        analysis_params(op(GET, "/$/reason/{ds}/diff", "entailmentDiff", "Reasoning", "Compare entailments between retained states"))
            .doc("Reads both states under their branch-specific query graph grants. Uses the same program on both states and does not write or change materialization records. JSON counts cover the complete delta with bounded samples. TriG and RDF Patch require retaining every changed triple and refuse a truncated delta.")
            .see("explanations")
            .query_req("from", s(), "A branch, branch@commit or current-branch commit selector.")
            .query("to", s(), "The second state selector, head by default.")
            .query("timeout", json!({"type":"number","exclusiveMinimum":0}), "Seconds, capped at the server timeout.")
            .query("sampleLimit", json!({"type":"integer","minimum":1,"maximum":10000,"default":100}), "The most retained triples in each direction.")
            .resp("200", "The complete counts and samples, or all changed triples.", Some(json!({
                "application/json":{"schema":sref("EntailmentDiff")},
                "application/trig":{"schema":s()},"application/rdf-patch":{"schema":s()},"text/rdf-patch":{"schema":s()}
            })))
            .errors(&[400,403,404,408,410,422,501,507]),
    );
    p.add(
        op(POST, "/$/reason/{ds}/justify", "justifyFinding", "Reasoning", "Find minimal inconsistency supports")
            .doc("Targets one finding, one class IRI or classes=all. Supports contain asserted quads and their schema or assertion role. Alternative supports share one bounded search. Incomplete results never certify a negative result or return an uncertified support. Reads only query-visible graphs and writes no dataset state.")
            .see("explanations").json_body(true,"JustifyRequest")
            .json("200","Minimal supports and search completeness.","JustificationReport")
            .errors(&[400,403,404,408,410,422,501,507]),
    );
    p.add(
        op(
            POST,
            "/$/reason/{ds}/explain",
            "explainInference",
            "Reasoning",
            "Explain why a triple is inferred",
        )
        .doc("Derivation trees for a triple of the materialized inferences or of what RDFS on read answers, searched from the facts the caller reads. Mode `whyNot` returns verified sets of missing facts. Source `demand` derives from the current visible inputs, with an explicit profile when the dataset has no recorded program. A bounded partial tree marks unexplained premises. A triple with no derivation from readable facts answers `404` with code `no-visible-derivation`, as one that is not entailed does, and a search over its limits answers `422` with code `reasoning-budget`.")
        .see("explanations")
        .json_body(true, "InferenceExplainRequest")
        .json("200", "The trees.", "Explanation")
        .errors(&[400, 404, 422]),
    );
    p.add(
        op(GET, "/$/tasks", "listTasks", "Tasks", "List tasks")
            .doc("Tasks of the datasets the caller may read. Server-wide tasks are listed for `server-admin` only.")
            .see("datasets-admin")
            .json_inline("200", "The tasks.", json!({ "type": "array", "items": sref("Task") })),
    );
    p.add(
        op(GET, "/$/tasks/{id}", "getTask", "Tasks", "Get a task")
            .see("datasets-admin")
            .json("200", "The task.", "Task"),
    );
    p.add(
        op(DELETE, "/$/tasks/{id}", "cancelTask", "Tasks", "Cancel a task")
            .doc("Needs `admin` on the task's dataset, checked by the handler. A task that cannot be cancelled now is a `409` with `code: not-cancellable`.")
            .see("datasets-admin")
            .resp("202", "Cancellation requested; the task ends `cancelled`.", Some(json!({ "application/json": { "schema": sref("Task") } })))
            .errors(&[409]),
    );
    p.add(
        op(
            GET,
            "/$/prefixes/{ds}",
            "getAllPrefixes",
            "Datasets",
            "Prefixes of a dataset",
        )
        .doc("The dataset's effective prefixes: the well-known ones, the prefixes the settings file declares and the dataset's own, as the `prefixes` settings kind computes them.")
        .see("datasets-admin")
        .json("200", "The prefixes.", "Prefixes"),
    );
    p.add(
        op(
            POST,
            "/$/cache/clear/{ds}",
            "clearCache",
            "Datasets",
            "Clear the query result cache and the cache of remote SERVICE results",
        )
        .see("datasets-admin")
        .json("200", "What was dropped.", "CacheCleared"),
    );
}

fn algorithms(p: &mut Paths) {
    p.add(
        op(
            POST,
            "/$/algo/{ds}/run",
            "runAlgorithm",
            "Graph algorithms",
            "Run a graph algorithm",
        )
        .doc("Without `write` the run is the SPARQL query its request stands for, answered as `/{ds}/sparql` answers (`Accept`, `timeout`, `execution` and the budget overrides apply), one row per node, node pair or node and level. `summary=true` returns only the statistics of the run. A request with `nodes`, `keep`, `async` or `top` is a view-only run, which answers in SPARQL JSON with the rows of the listed nodes, `communitySize` for community and component rows, the run's `summary` and a `run` member that names the commit and whether the cache answered. With `keep` the whole result is kept in a cache of at most 8 results and 512 MiB charged to the server memory pool, and with `async` as well the run is an `algo-view` task that needs only read, which a request for the same key joins and the caller that started it may cancel. With `write` the run is a task that computes at the head commit and writes the rows in batched commits, with a run record in the graph. Read-only runs need read through the query endpoint and use Query rate/concurrency limits. Write-back runs need write through the update endpoint and use Update HTTP admission through the 202 response body. Background work uses the existing task queue and algorithm-thread admission, not an HTTP permit. A task can be cancelled with `DELETE /$/tasks/{id}`.")
        .see("graph-algorithms")
        .params(&["format", "timeout", "nocache", "execution"])
        .query("summary", json!({ "type": "boolean" }), "Return only the summary of the run.")
        .json_body(true, "AlgoRequest")
        .resp_h(
            "200",
            "The rows of the run, or its summary.",
            Some(json!({ "application/sparql-results+json": { "schema": { "type": "object" } } })),
            json!({}),
        )
        .resp("202", "A run with `write`, or a view-only run with `keep` and `async`, started as a task. A view-only answer has `joined: true` when it joined a run already in progress.", Some(json!({ "application/json": { "schema": sref("Task") } })))
        .errors(&[400, 409, 413, 429, 503, 507]),
    );
    p.add(
        op(
            GET,
            "/$/algo/{ds}/projections",
            "listAlgorithmProjections",
            "Graph algorithms",
            "List the named projections",
        )
        .see("graph-algorithms")
        .json(
            "200",
            "The definitions and the projection cache.",
            "AlgoProjectionList",
        ),
    );
    p.add(
        op(
            GET,
            "/$/algo/{ds}/projections/{name}",
            "getAlgorithmProjection",
            "Graph algorithms",
            "Get a named projection",
        )
        .see("graph-algorithms")
        .resp_h(
            "200",
            "The definition with its revision.",
            Some(json!({ "application/json": { "schema": sref("AlgoProjection") } })),
            json!({ "ETag": { "description": "`\"r<N>\"`", "schema": { "type": "string" } } }),
        ),
    );
    p.add(
        op(
            PUT,
            "/$/algo/{ds}/projections/{name}",
            "putAlgorithmProjection",
            "Graph algorithms",
            "Define a named projection",
        )
        .doc("Stores the definition as the next revision. `If-Match: \"r<N>\"` replaces only revision N, and `If-None-Match: *` only creates. A bare string in `predicates` is a predicate in the algorithm's own direction.")
        .see("graph-algorithms")
        .params(&["ifMatch", "ifNoneMatch"])
        .json_body(true, "AlgoProjectionDefinition")
        .json("200", "Replaced.", "AlgoProjection")
        .json("201", "Created.", "AlgoProjection")
        .errors(&[400, 412]),
    );
    p.add(
        op(
            DELETE,
            "/$/algo/{ds}/projections/{name}",
            "deleteAlgorithmProjection",
            "Graph algorithms",
            "Delete a named projection",
        )
        .see("graph-algorithms")
        .param("ifMatch")
        .no_content("Deleted.")
        .errors(&[412]),
    );
}

fn queries(p: &mut Paths) {
    p.add(
        op(
            GET,
            "/$/queries/{ds}",
            "listStoredQueries",
            "Stored queries",
            "List stored queries",
        )
        .see("stored-queries")
        .json(
            "200",
            "The definitions without their text.",
            "StoredQueryList",
        ),
    );
    p.add(
        op(
            GET,
            "/$/queries/{ds}/{name}",
            "getStoredQuery",
            "Stored queries",
            "Get a stored query",
        )
        .see("stored-queries")
        .query(
            "version",
            int(),
            "An older version, while it is kept and the caller may see it.",
        )
        .query(
            "owner",
            s(),
            "The owner of the private query to reach. Only an admin names another owner.",
        )
        .resp_h(
            "200",
            "The definition.",
            Some(json!({ "application/json": { "schema": sref("StoredQuery") } })),
            json!({ "ETag": { "description": "`\"v<N>\"`", "schema": { "type": "string" } } }),
        ),
    );
    p.add(
        op(PUT, "/$/queries/{ds}/{name}", "putStoredQuery", "Stored queries", "Store a query")
            .doc("Stores the definition as the next version. `If-Match: \"v<N>\"` stores only over version N, and `If-None-Match: *` only when the query does not exist. Any reader of the dataset keeps private queries of its own, and a dataset-visible definition or an update needs `admin`. A private name is the caller's own, so another owner's query of the same name is neither shown nor changed. A private name that a dataset query has, and a dataset name that another owner's private query has, answer `409`.")
            .see("stored-queries")
            .params(&["ifMatch", "ifNoneMatch", "commitMessage"])
            .query("owner", s(), "The owner of the private query to reach. Only an admin names another owner.")
            .json_body(true, "StoredQueryInput")
            .json("200", "Stored as a new version, or unchanged (`changed: false`).", "StoredQuery")
            .json("201", "Created.", "StoredQuery")
            .errors(&[400, 403, 409, 412]),
    );
    p.add(
        op(
            DELETE,
            "/$/queries/{ds}/{name}",
            "deleteStoredQuery",
            "Stored queries",
            "Delete a stored query",
        )
        .doc("Deletes the caller's private query of this name, or else the dataset query, which needs `admin`.")
        .see("stored-queries")
        .param("ifMatch")
        .query("owner", s(), "The owner of the private query to reach. Only an admin names another owner.")
        .no_content("Deleted with its versions.")
        .errors(&[403, 404, 412]),
    );
    p.add(
        op(
            GET,
            "/$/queries/{ds}/{name}/versions",
            "listStoredQueryVersions",
            "Stored queries",
            "List the versions of a stored query",
        )
        .see("stored-queries")
        .query(
            "owner",
            s(),
            "The owner of the private query to reach. Only an admin names another owner.",
        )
        .json(
            "200",
            "The kept versions the caller may see, newest first.",
            "StoredQueryVersions",
        ),
    );
    p.add(
        op(GET, "/$/views/{ds}", "listViews", "Views", "List views")
            .doc("The dataset's incremental views with their state: `building`, `current`, `behind` with the commits it lags, `suspended` with a reason, or `failed`.")
            .see("incremental-views")
            .json("200", "The views without their plans.", "ViewList"),
    );
    p.add(
        op(GET, "/$/views/{ds}/{name}", "getView", "Views", "Get a view")
            .see("incremental-views")
            .json("200", "The view with its state and its plan, each operator marked `incremental` or `recompute`.", "View")
            .errors(&[404]),
    );
    p.add(
        op(PUT, "/$/views/{ds}/{name}", "putView", "Views", "Define a view")
            .doc("Compiles the query, keeps the definition and starts the first evaluation as a task in `/$/tasks`. Needs `admin` on the dataset. A query outside the incremental fragment is refused with `400 not-incremental`, and Phase 2 options with `400 unsupported-option`.")
            .see("incremental-views")
            .json_body(true, "ViewDefinition")
            .json("200", "Replaced.", "View")
            .json("201", "Created.", "View")
            .errors(&[400]),
    );
    p.add(
        op(
            DELETE,
            "/$/views/{ds}/{name}",
            "deleteView",
            "Views",
            "Delete a view",
        )
        .doc("Removes the view and its state. Needs `admin` on the dataset.")
        .see("incremental-views")
        .no_content("Deleted.")
        .errors(&[404]),
    );
    p.add(
        op(POST, "/$/views/{ds}/{name}/rebuild", "rebuildView", "Views", "Rebuild a view")
            .doc("Evaluates the view again from scratch as a task, and lifts a suspension. Needs `admin` on the dataset.")
            .see("incremental-views")
            .json("202", "The rebuild's task.", "ViewTask")
            .errors(&[404]),
    );
    p.add(
        op(GET, "/{ds}/live", "liveQuery", "Views", "Live query")
            .doc("A SELECT, ASK or CONSTRUCT query that a view could be, as server-sent events: `snapshot` pages of the result, then a `diff` after each commit that changes it, `reset` when the server evaluated the query again, and `error` when the stream ends. Each event's id is a commit.")
            .see("live-queries")
            .query("query", s(), "The query.")
            .query("after", s(), "Resume after this commit (`commit:N`): the first event is the change since it, or a `reset`.")
            .query("coalesceMs", json!({ "type": "integer", "minimum": 0, "default": 0 }), "Merge the diffs of commits that arrive within this many milliseconds.")
            .header("Last-Event-ID", s(), "Resume after this commit.")
            .resp("200", "The events.", Some(json!({ "text/event-stream": text() })))
            .errors(&[400, 403, 429]),
    );
    for (m, id, summary) in [
        (GET, "runStoredQuery", "Run a stored query"),
        (
            POST,
            "runStoredQueryPost",
            "Run a stored query or update (POST)",
        ),
    ] {
        let mut o = op(m.clone(), "/{ds}/queries/{name}", id, "SPARQL", summary)
            .doc("The query's parameters are request parameters by name (`minAge=40` or `$minAge=40`), and a list parameter repeats its name or takes a JSON array. The run takes the parameters of `/{ds}/sparql`, and `version`. A stored update runs only with `POST`, and a `GET` of one answers `405`. It needs write through the update endpoint and runs as `/{ds}/update` does, with its `dryRun`, `receipt`, `validate`, `branch` and USING parameters, `ifHead` (the head commit the write expects) and `message`, and it answers as `/{ds}/update` does. A JSON body holds parameter values only, and its limit is `--max-update-body-mb` for a stored update and `--max-query-body-mb` for a query. A form `version` that names a definition of the other kind than the URI's answers `409`.")
            .see("stored-queries")
            .params(&["format", "reasoning", "nocache", "at", "send", "execution"])
            .query("version", int(), "Run an older version.")
            .header("Sparkles-Query-Owner", s(), "The owner of the private query to run, such as `user:bob`. Only an admin names another owner.");
        if m == POST {
            // a stored update takes the parameters of every write, which include `timeout`,
            // and the budgets of `/{ds}/update`, which the shared executor reads
            o = write_params(o)
                .params(&["memoryMb", "maxRows", "maxRowsProduced", "aggregateErrors"])
                .query(
                    "using-graph-uri",
                    json!({ "type": "array", "items": { "type": "string" } }),
                    "A stored update: `USING` graphs.",
                )
                .query(
                    "using-named-graph-uri",
                    json!({ "type": "array", "items": { "type": "string" } }),
                    "A stored update: `USING NAMED` graphs.",
                )
                .query(
                    "ifHead",
                    int(),
                    "A stored update: write only while this commit is the head.",
                )
                .query("message", s(), "A stored update: the commit message.");
            o = o.body(
                false,
                "Parameter values.",
                json!({
                    "application/json": { "schema": { "type": "object", "additionalProperties": true } },
                    "application/x-www-form-urlencoded": { "schema": { "type": "object", "additionalProperties": true } },
                }),
            );
        } else {
            o = o.param("timeout");
        }
        let version = json!({ "Sparkles-Query-Version": { "description": "The version run.", "schema": { "type": "integer" } } });
        let o = if m == POST {
            // a stored query's results, or a stored update's reply as `/{ds}/update` gives it
            let mut content = query_results();
            content["application/json"] = json!({ "schema": { "anyOf": [sref("UpdateResult"), sref("Receipt"), sref("DryRunReport")] } });
            content["application/x-sparkles+json"] =
                json!({ "schema": { "anyOf": [sref("SparklesResult"), sref("UpdateResult")] } });
            content["application/rdf-patch"] = text();
            let mut headers = commit_headers();
            headers["Sparkles-Query-Version"] = version["Sparkles-Query-Version"].clone();
            o.resp_h(
                "200",
                "A stored query's results, or a stored update's statistics with a receipt or a dry run's report when asked.",
                Some(content),
                headers,
            )
            .errors(&[400, 403, 404, 405, 408, 409, 412, 413, 415, 422, 503, 507])
        } else {
            o.resp_h("200", "The results.", Some(query_results()), version)
                .errors(&[400, 403, 404, 405, 408, 412, 422, 507])
        };
        p.add(o);
    }
}

fn mappings(p: &mut Paths) {
    let text_kinds = || {
        json!({
            "text/turtle": text(),
            "application/yaml": text(),
            "application/csvm+json": text(),
            "application/sparql-query": text(),
        })
    };
    p.add(
        op(
            GET,
            "/$/mappings/{ds}",
            "listStoredMappings",
            "Stored mappings",
            "List stored mappings",
        )
        .see("stored-mappings")
        .json(
            "200",
            "The mappings without their text.",
            "StoredMappingList",
        ),
    );
    p.add(
        op(GET, "/$/mappings/{ds}/{name}", "getStoredMapping", "Stored mappings", "Get a stored mapping")
            .doc("The mapping with its text and metadata, or the text alone when `Accept` names the kind's media type.")
            .see("stored-mappings")
            .query("version", int(), "An older version, while it is kept.")
            .resp_h(
                "200",
                "The mapping.",
                Some({
                    let mut c = text_kinds();
                    c["application/json"] = json!({ "schema": sref("StoredMapping") });
                    c
                }),
                json!({ "ETag": { "description": "`\"v<N>\"`", "schema": { "type": "string" } } }),
            )
            .errors(&[404]),
    );
    p.add(
        op(PUT, "/$/mappings/{ds}/{name}", "putStoredMapping", "Stored mappings", "Store a mapping")
            .doc("Stores the mapping text as the next version, after parsing and checking it. `Content-Type` names the kind: `text/turtle` for R2RML and RML, `application/yaml` for YARRRML, `application/csvm+json` for CSVW metadata and `application/sparql-query` for a CONSTRUCT template. A connection the server does not declare is a warning. `If-Match: \"v<N>\"` stores only over version N, and `If-None-Match: *` only when the mapping does not exist.")
            .see("stored-mappings")
            .params(&["ifMatch", "ifNoneMatch", "commitMessage"])
            .query("kind", str_enum(&["rml", "yarrrml", "csvw", "template"]), "The kind, instead of the media type.")
            .query("description", s(), "A description of at most 1024 bytes.")
            .body(true, "The mapping text.", text_kinds())
            .json("200", "Stored as a new version, or unchanged (`changed: false`).", "StoredMapping")
            .json("201", "Created.", "StoredMapping")
            .errors(&[400, 409, 412, 415]),
    );
    p.add(
        op(
            DELETE,
            "/$/mappings/{ds}/{name}",
            "deleteStoredMapping",
            "Stored mappings",
            "Delete a stored mapping",
        )
        .see("stored-mappings")
        .param("ifMatch")
        .no_content("Deleted with its versions.")
        .errors(&[404, 412]),
    );
    p.add(
        op(
            GET,
            "/$/mappings/{ds}/{name}/versions",
            "listStoredMappingVersions",
            "Stored mappings",
            "List the versions of a stored mapping",
        )
        .see("stored-mappings")
        .json(
            "200",
            "The kept versions, newest first.",
            "StoredMappingVersions",
        )
        .errors(&[404]),
    );
    let o = op(POST, "/{ds}/mappings/{name}/run", "runStoredMapping", "Stored mappings", "Run a stored mapping")
        .doc("Runs the mapping over the file parts its sources name and the server's connections, and commits once. `mode=replace` replaces the constant graphs the mapping writes in that commit, and is `400` with code `mapping-graphs-unknown` for a template graph map. The commit message defaults to `mapping NAME (version V)`, and the mapping records the run.")
        .see("stored-mappings")
        .query("mode", str_enum(&["add", "replace"]), "Add the triples (the default), or replace the graphs the mapping writes.")
        .query("version", int(), "Run an older version.")
        .query("graph", s(), "Write every triple into this graph. A mapping whose graph maps name another graph is `400` with code `mapping-graph-conflict`.")
        .query("base", s(), "The base IRI of generated relative IRIs.")
        .query("lookup", boolean(), "A CONSTRUCT template: read the dataset's head while mapping.")
        .query("csvwMode", str_enum(&["minimal", "standard"]), "A CSVW mapping: standard mode.")
        .query("csvwCheck", str_enum(&["keys", "none"]), "A CSVW mapping: check primary and foreign keys.")
        .params(&["ifMatch"])
        .body(
            false,
            "The files the mapping reads, each a part whose file name is the one the mapping names.",
            json!({ "multipart/form-data": { "schema": {
                "type": "object",
                "additionalProperties": true,
                "properties": { "file": { "type": "array", "items": { "type": "string", "contentMediaType": "application/octet-stream" } } },
            } } }),
        );
    let mut o = write_params(o).json(
        "200",
        "The run's counts, with the commit receipt when asked for.",
        "MappingRun",
    );
    o = write_errors(o);
    p.add(o.errors(&[404]));
}

fn graphql_response() -> J {
    let schema = json!({
        "type": "object",
        "description": "A GraphQL response: `data`, `errors` with `extensions.code`, and `extensions.sparkles` with the commit read and, with `explain=true`, each fetch group's SPARQL, rows and time.",
        "properties": {
            "data": { "type": ["object", "null"] },
            "errors": { "type": "array", "items": { "type": "object" } },
            "extensions": { "type": "object" },
        },
    });
    json!({
        "application/graphql-response+json": { "schema": schema.clone() },
        "application/json": { "schema": schema },
    })
}

fn graphql(p: &mut Paths) {
    let config = || {
        json!({
            "application/json": { "schema": {
                "type": "object",
                "description": "The configuration: `sdl` (the mapping schema), `dataGraph`, `reasoning`, `introspection` and `limits`, with the version's `version`, `parent`, `created`, `author`, `message`, `datasetCommit` and `digest`.",
                "additionalProperties": true,
            } },
        })
    };
    for (m, id, summary) in [
        (GET, "graphqlGet", "Run a GraphQL query"),
        (POST, "graphqlPost", "Run a GraphQL query (POST)"),
    ] {
        let mut o = op(m.clone(), "/{ds}/graphql", id, "GraphQL", summary)
            .doc("Runs a GraphQL document against the dataset's installed schema, as the GraphQL over HTTP draft defines it. `GET` takes `query`, `operationName` and `variables` (JSON) in the query string and runs queries only. The parameters `at`, `timeout`, `reasoning`, `nocache`, `explain` and the budget overrides of `/{ds}/sparql` apply. The response is `application/graphql-response+json` when the client accepts it, else `application/json`; a document that does not validate answers `422` under the first and `200` under the second.")
            .see("graphql")
            .params(&["timeout", "reasoning", "nocache", "at"])
            .query("explain", boolean(), "Add each fetch group's SPARQL, rows and time to `extensions.sparkles.plan`.");
        if m == GET {
            o = o
                .query("query", s(), "The GraphQL document.")
                .query("operationName", s(), "The operation to run.")
                .query("variables", s(), "The variables as a JSON object.");
        } else {
            o = o.body(
                true,
                "A GraphQL request: `query`, `operationName` and `variables` as JSON, or the document alone as `application/graphql`.",
                json!({
                    "application/json": { "schema": {
                        "type": "object",
                        "required": ["query"],
                        "properties": {
                            "query": { "type": "string" },
                            "operationName": { "type": ["string", "null"] },
                            "variables": { "type": ["object", "null"] },
                            "extensions": { "type": ["object", "null"] },
                        },
                    } },
                    "application/graphql": { "schema": text() },
                }),
            );
        }
        let o = o
            .resp_h("200", "The response, with or without execution errors.", Some(graphql_response()), commit_headers())
            .resp("400", "A malformed request, or a document that does not parse.", Some(graphql_response()))
            .resp("404", "No such dataset, or no schema installed.", Some(graphql_response()))
            .resp("422", "A document that does not validate, or over a limit (`application/graphql-response+json`).", Some(graphql_response()))
            .errors(&[405, 408, 503, 507]);
        let o = if m == POST { o.errors(&[415]) } else { o };
        p.add(o);
    }
    p.add(
        op(
            GET,
            "/{ds}/graphql/schema",
            "graphqlApiSchema",
            "GraphQL",
            "Get the API schema",
        )
        .doc("The schema clients see, as SDL, without the mapping directives.")
        .see("graphql")
        .resp(
            "200",
            "The API schema.",
            Some(json!({ "text/plain": text() })),
        )
        .errors(&[404]),
    );
    p.add(
        op(
            GET,
            "/$/graphql/{ds}",
            "getGraphqlConfig",
            "GraphQL",
            "Get the GraphQL configuration",
        )
        .see("graphql")
        .query("version", int(), "An older version, while it is kept.")
        .resp_h(
            "200",
            "The configuration with its version.",
            Some(config()),
            json!({ "ETag": { "description": "`\"v<N>\"`", "schema": { "type": "string" } } }),
        )
        .errors(&[404]),
    );
    p.add(
        op(PUT, "/$/graphql/{ds}", "putGraphqlConfig", "GraphQL", "Install a GraphQL schema")
            .doc("Checks the mapping schema and installs it as the next version. The body is the configuration as JSON, with an optional `message`, or the SDL alone as `application/graphql`, which keeps the other fields. The answer has `changed` and `warnings`, such as a non-null field no write-time guard backs. `If-Match: \"v<N>\"` installs only over version N, and `If-None-Match: *` only when none is installed.")
            .see("graphql")
            .params(&["ifMatch", "ifNoneMatch", "commitMessage"])
            .body(
                true,
                "",
                json!({
                    "application/json": { "schema": { "type": "object", "required": ["sdl"], "additionalProperties": true } },
                    "application/graphql": { "schema": text() },
                }),
            )
            .resp("200", "Installed as a new version, or unchanged (`changed: false`).", Some(config()))
            .resp("201", "Installed.", Some(config()))
            .errors(&[400, 409, 412]),
    );
    p.add(
        op(
            DELETE,
            "/$/graphql/{ds}",
            "deleteGraphqlConfig",
            "GraphQL",
            "Remove the GraphQL configuration",
        )
        .see("graphql")
        .param("ifMatch")
        .no_content("Removed with its versions.")
        .errors(&[404, 412]),
    );
    p.add(
        op(GET, "/$/graphql/{ds}/versions", "listGraphqlVersions", "GraphQL", "List the versions of the GraphQL configuration")
            .see("graphql")
            .resp(
                "200",
                "The kept versions, newest first.",
                Some(json!({ "application/json": { "schema": { "type": "object", "additionalProperties": true } } })),
            ),
    );
    p.add(
        op(GET, "/$/graphql/{ds}/draft", "draftGraphqlSchema", "GraphQL", "Draft a mapping schema")
            .doc("Drafts a mapping schema for review, from SHACL shapes (`source=shapes`: the write-time guard's, or the graph `shapesGraph`) or from the data (`source=observed`, with the selection of `/$/schema/{ds}/shapes`). Nothing is installed.")
            .see("graphql")
            .query("source", json!({ "type": "string", "enum": ["shapes", "observed"] }), "Shapes when there is a shapes graph or a SHACL guard, else observed.")
            .query("shapesGraph", s(), "A named graph of SHACL shapes.")
            .query("support", json!({ "type": "number" }), "Observed: the share of instances a constraint must hold for (default 1).")
            .query("graph", s(), "Observed: `default`, `union` or a graph IRI.")
            .query("class", s(), "Observed: only these classes (repeatable).")
            .query("minInstances", int(), "Observed: skip classes with fewer instances.")
            .query("format", json!({ "type": "string", "enum": ["sdl", "json"] }), "`json` for the decisions behind the draft.")
            .param("timeout")
            .resp(
                "200",
                "The draft.",
                Some(json!({
                    "text/plain": text(),
                    "application/json": { "schema": { "type": "object", "additionalProperties": true } },
                })),
            )
            .errors(&[400]),
    );
}

fn branches(p: &mut Paths) {
    p.add(
        op(
            GET,
            "/$/branches/{ds}",
            "listBranches",
            "Branches",
            "List branches",
        )
        .doc("The branches the caller may read, `main` first, then by name.")
        .see("branches-and-merges")
        .json("200", "The branches.", "BranchList")
        .errors(&[501]),
    );
    p.add(
        op(PATCH, "/$/branches/{ds}", "updateBranchSettings", "Branches", "Change the dataset's merge settings")
            .doc("`exemptPredicates`: the predicates whose cells never conflict in the dataset's merges, reverts and cherry-picks. Both sides' changes to them are kept, as with the `quad` scope. Needs admin on `main`.")
            .see("merges")
            .json_body(true, "BranchSettings")
            .json("200", "The settings.", "BranchSettings")
            .errors(&[400, 403, 501]),
    );
    p.add(
        op(POST, "/$/branches/{ds}", "createBranch", "Branches", "Create a branch")
            .doc("Creates a branch from a commit of another branch. The branch shares the index files of the generation that holds the commit until it compacts, so creating one writes a few kilobytes. Needs read on the source branch and write on the new one, from grants without graph restrictions.")
            .see("branches-and-merges")
            .json_body(true, "BranchCreate")
            .json("201", "The branch.", "Branch")
            .errors(&[400, 404, 409, 501]),
    );
    p.add(
        op(
            GET,
            "/$/branches/{ds}/{name}",
            "getBranch",
            "Branches",
            "Get a branch",
        )
        .see("branches-and-merges")
        .json("200", "The branch.", "Branch")
        .errors(&[404]),
    );
    p.add(
        op(PATCH, "/$/branches/{ds}/{name}", "updateBranch", "Branches", "Rename, protect, annotate or unmark a branch")
            .doc("`name` renames the branch: it keeps its id, commits, storage and children, and the old name answers `404` afterwards. A rename needs write on the old and the new name, admin when the branch is protected, and grants without graph restrictions. Its answer carries `Location` and `grantsChanged`, the number of configured grants that cover one of the two names and not the other. `protected` needs admin on the branch. A protected branch takes changes through merges only. `scratch: false` clears the scratch mark of a branch that the MCP tool `create_branch` made, so it no longer expires, and needs admin on the branch.")
            .see("branches-and-merges")
            .json_body(true, "BranchPatch")
            .json("200", "The branch.", "Branch")
            .errors(&[400, 403, 404]),
    );
    p.add(
        op(DELETE, "/$/branches/{ds}/{name}", "deleteBranch", "Branches", "Delete a branch")
            .doc("Deletes the branch's commits, snapshots and storage. Refused with `409 unmerged` while it has commits its upstream does not have, unless `force=true`, and with `409 has-children` while other branches start from it, unless `reparent=true`. With `reparent=true` those branches take the deleted branch's upstream as theirs, and its storage stays while their history needs it. A branch that an evidence hold names is refused with `409 branch-held` unless `releaseHolds=true`, which needs `admin` and releases those holds first.")
            .see("branches-and-merges")
            .query("force", boolean(), "Delete a branch with unmerged commits.")
            .query("reparent", boolean(), "Delete a branch that other branches start from, and re-parent them.")
            .query("releaseHolds", boolean(), "Release the source holds that name the branch, then delete it. Needs `admin`.")
            .resp("204", "Deleted.", None)
            .errors(&[400, 403, 404, 409, 503]),
    );
    p.add(
        op(POST, "/$/branches/{ds}/{name}/relink", "relinkBranch", "Branches", "Relink a branch to main's index")
            .doc("Moves a persistent branch that still links to an upstream's index onto the index of `main`'s current generation. The branch's changes since its start become a sparse overlay on that index, and its id, head, commits, snapshots and state stay as they were. Writes to the branch go on during the relink and are carried into the new generation. A relink never happens on its own, and ordinary compaction still gives a branch an index of its own. Needs admin on the branch. Relinking `main` answers `400 invalid-branch`, and a branch that owns its index or belongs to an in-memory dataset answers `409 not-relinkable`. The body is empty or `{}`.")
            .see("relinking")
            .header("Prefer", s(), "`respond-async` runs it as a cancellable task with progress: `202` with the task and `Location: /$/tasks/{id}`. The task's `detail` is the result.")
            .resp("202", "Started as a task (`Prefer: respond-async`).", Some(json!({ "application/json": { "schema": sref("Task") } })))
            .json("200", "The relink.", "RelinkResult")
            .errors(&[400, 403, 404, 409, 503]),
    );
    p.add(
        analysis_params(op(GET, "/$/merge/{ds}", "previewMerge", "Branches", "Preview a merge"))
            .query("entailments", boolean(), "Include reasoning changes for the complete merged candidate. Unresolved conflicts mark entailments unavailable.")
            .query("timeout", json!({"type":"number","exclusiveMinimum":0}), "Analysis timeout in seconds, capped at the server timeout.")
            .doc("What merging `source` into `target` would do: the merge base, the changes and the conflicts. Nothing is written, and conflicts do not fail the request.")
            .see("merges")
            .query_req("source", s(), "The branch to merge.")
            .query("target", s(), "The branch to merge into (default `main`).")
            .query("conflicts", json!({ "type": "string", "enum": ["cell", "subject", "quad"] }), "What counts as one value (default `cell`).")
            .query("onConflict", json!({ "type": "string", "enum": ["fail", "ours", "theirs", "union"] }), "The rule for conflicts.")
            .query("squash", boolean(), "Preview a squash merge.")
            .query("exempt", s(), "A predicate IRI exempt from conflicts in this merge; repeatable.")
            .query("limit", int(), "The most conflict cells listed (default 100, at most 10000).")
            .json("200", "The preview.", "MergeResult")
            .errors(&[400, 404, 409, 410, 507]),
    );
    p.add(
        op(POST, "/$/merge/{ds}", "merge", "Branches", "Merge a branch")
            .doc("A target that a governed vocabulary's change requests guard answers `403 change-request-required`: it takes merges only through `POST /$/change-requests/{ds}/{id}/merge`. A target that requires gate suites runs them on the merge candidate under the writer lock. A failing suite answers `422 gate-failed` with the verdict under `gate`, which names both branches with their ids and heads, and nothing is written, unless `gateOverride` names every blocking check, `expect` names both heads and both branch ids and the caller has admin on the target. A target without an installed gate answers `501 gate-missing`, and a replay into such a target answers `409 cannot-replay`. `dryRun: true` runs the gate as the merge would and returns its verdict under `merge.gate`, and `GET /$/merge/{ds}` does not run it. Merges `source` into `target` as one commit of kind `merge`: a fast-forward when the target has not moved since the merge base, a three-way merge of quad sets otherwise. With `ff: \"replay\"` and a target that holds the merge base's state, each commit of the source after the base is replayed as its own commit on the target with its kind, message and author, and records the commit it replays. With `squash: true` the changes are one commit of kind `merge` that records no second parent, so the target does not descend from the source, and a squash that changes nothing makes no commit. Conflicts that resolutions and `onConflict` leave answer `409` with the conflict report, and nothing is written. `dryRun: true` answers the write preview of the merge commit with the merge fields under `merge`.")
            .see("merges")
            .header("Prefer", s(), "`respond-async` runs it as a cancellable task: `202` with the task and `Location: /$/tasks/{id}`.")
            .resp("202", "Started as a task (`Prefer: respond-async`).", Some(json!({ "application/json": { "schema": sref("Task") } })))
            .json_body(true, "MergeRequest")
            .json("200", "The merge.", "MergeResult")
            .resp(
                "409",
                "Conflicts remain (`merge-conflict`, with the report), the target moved (`head-moved`), not a fast-forward (`not-fast-forward`), or several merge bases (`ambiguous-merge-base`).",
                Some(json!({ "application/json": { "schema": sref("ConflictReport") } })),
            )
            .errors(&[400, 403, 404, 410, 412, 422, 501, 507])
            .resp(
                "422",
                "A required gate suite failed and no override covers it (`gate-failed`, with the verdict under `gate`), or the write guard rejected the merge commit (`validation-failed`).",
                Some(json!({ "application/json": { "schema": sref("GateRefusal") } })),
            ),
    );
    p.add(
        op(GET, "/$/gate/{ds}/{name}", "getGate", "Branches", "Get a branch's required gate suites")
            .doc("The gate suites that merges into the branch must pass, each with the revision the branch pins and its `state` on the branch now: `current`, `changed` when the suite graph holds another revision or a pinned shapes graph another digest, `missing` or `invalid`. Needs read on the branch and grants without graph restrictions.")
            .see("merges")
            .json("200", "The required suites.", "GateSuites")
            .errors(&[403, 404]),
    );
    p.add(
        op(PUT, "/$/gate/{ds}/{name}", "setGate", "Branches", "Require gate suites on a branch")
            .doc("Requires the listed gate suites on every merge into the branch, each pinned at the revision of the suite graph the branch holds now and at the digest of each shapes graph it reads. The suites are read under the branch's writer lock, so a merge in progress publishes under the old requirement first. Each suite is the graph named by its IRI. An empty list removes the requirement. The branch must be protected (`409 branch-not-protected`), so reverts and cherry-picks onto it are refused, and while it requires suites its protection cannot be removed (`409 gate-suites-required`). A suite that is missing or invalid answers `400`. Needs admin on the branch and grants without graph restrictions.")
            .see("merges")
            .json_body(true, "GateRequirement")
            .json("200", "The required suites.", "GateSuites")
            .errors(&[400, 403, 404, 409]),
    );
    p.add(
        op(GET, "/$/gate/{ds}/{name}/runs", "listGateRuns", "Branches", "List a branch's gate run records")
            .doc("A page of the run records of the gated merges into the branch, oldest first, one per suite of each merge, which the merge commit wrote to the graph `urn:x-sparkles:checks:runs`. A page holds whole merges, at least `limit` records when that many remain, and `next` is the `after` of the next page. A record is `stale` when an input it read, the suite, a shapes graph or a pinned stored query, is different on the branch now, and `staleInputs` names those inputs, a stored query by its check's IRI. Needs read on the branch and grants without graph restrictions.")
            .see("merges")
            .query("limit", json!({ "type": "integer", "minimum": 1, "maximum": 1000, "default": 100 }), "The fewest records of the page when that many remain.")
            .query("after", json!({ "type": "integer", "minimum": 0 }), "The `next` of the previous page: the parent commit of its last merge.")
            .json("200", "The run records.", "GateRuns")
            .errors(&[403, 404]),
    );
    p.add(
        op(GET, "/$/revert/{ds}", "previewRevert", "Branches", "Preview a revert")
            .doc("What reverting commit `commit` of branch `branch` would do: the changes and the conflicts. Nothing is written, and conflicts do not fail the request.")
            .see("reverts-and-cherry-picks")
            .query("branch", s(), "The branch whose history holds the commit, and that the revert writes to (default `main`).")
            .query_req("commit", int(), "The commit to revert.")
            .query("conflicts", json!({ "type": "string", "enum": ["cell", "subject", "quad"] }), "What counts as one value (default `cell`).")
            .query("onConflict", json!({ "type": "string", "enum": ["fail", "ours", "theirs", "union"] }), "The rule for conflicts.")
            .query("limit", int(), "The most conflict cells listed (default 100, at most 10000).")
            .json("200", "The preview.", "MergeResult")
            .errors(&[400, 404, 409, 410, 507]),
    );
    p.add(
        op(POST, "/$/revert/{ds}", "revert", "Branches", "Revert a commit")
            .doc("Undoes commit `commit` of branch `branch`'s history with one commit of kind `revert` on that branch: a three-way merge of the commit's parent into the branch, with the commit as the merge base. Later changes to the same cells conflict as in a merge. The body is optional and takes the merge options that apply. A revert that would change nothing makes no commit and answers `upToDate: true`. Needs write on the branch through the `merge` endpoint, and a protected branch refuses it.")
            .see("reverts-and-cherry-picks")
            .query("branch", s(), "The branch whose history holds the commit, and that the revert writes to (default `main`).")
            .query_req("commit", int(), "The commit to revert.")
            .header("Prefer", s(), "`respond-async` runs it as a cancellable task: `202` with the task and `Location: /$/tasks/{id}`.")
            .resp("202", "Started as a task (`Prefer: respond-async`).", Some(json!({ "application/json": { "schema": sref("Task") } })))
            .json_body(false, "PickRequest")
            .json("200", "The revert, with `reverted`.", "MergeResult")
            .resp(
                "409",
                "Conflicts remain (`merge-conflict`, with the report), or the branch moved (`head-moved`).",
                Some(json!({ "application/json": { "schema": sref("ConflictReport") } })),
            )
            .errors(&[400, 403, 404, 410, 412, 422, 507]),
    );
    p.add(
        op(GET, "/$/cherry-pick/{ds}", "previewCherryPick", "Branches", "Preview a cherry-pick")
            .doc("What applying commit `commit` of branch `source`'s history to branch `branch` would do: the changes and the conflicts. Nothing is written, and conflicts do not fail the request.")
            .see("reverts-and-cherry-picks")
            .query_req("source", s(), "The branch whose history holds the commit.")
            .query_req("commit", int(), "The commit to apply.")
            .query("branch", s(), "The branch the commit is applied to (default `main`).")
            .query("conflicts", json!({ "type": "string", "enum": ["cell", "subject", "quad"] }), "What counts as one value (default `cell`).")
            .query("onConflict", json!({ "type": "string", "enum": ["fail", "ours", "theirs", "union"] }), "The rule for conflicts.")
            .query("limit", int(), "The most conflict cells listed (default 100, at most 10000).")
            .json("200", "The preview.", "MergeResult")
            .errors(&[400, 404, 409, 410, 507]),
    );
    p.add(
        op(POST, "/$/cherry-pick/{ds}", "cherryPick", "Branches", "Cherry-pick a commit")
            .doc("Applies the changes of commit `commit` of branch `source`'s history to branch `branch` as one commit of kind `cherry-pick`: a three-way merge of the commit into the branch, with the commit's parent as the merge base. It records no second parent. The body is optional and takes the merge options that apply. A cherry-pick whose changes the branch already holds makes no commit and answers `upToDate: true`. Needs read on the source and write on the branch through the `merge` endpoint, and a protected branch refuses it.")
            .see("reverts-and-cherry-picks")
            .query_req("source", s(), "The branch whose history holds the commit.")
            .query_req("commit", int(), "The commit to apply.")
            .query("branch", s(), "The branch the commit is applied to (default `main`).")
            .header("Prefer", s(), "`respond-async` runs it as a cancellable task: `202` with the task and `Location: /$/tasks/{id}`.")
            .resp("202", "Started as a task (`Prefer: respond-async`).", Some(json!({ "application/json": { "schema": sref("Task") } })))
            .json_body(false, "PickRequest")
            .json("200", "The cherry-pick, with `picked`.", "MergeResult")
            .resp(
                "409",
                "Conflicts remain (`merge-conflict`, with the report), or the branch moved (`head-moved`).",
                Some(json!({ "application/json": { "schema": sref("ConflictReport") } })),
            )
            .errors(&[400, 403, 404, 410, 412, 422, 507]),
    );
    p.add(
        op(GET, "/$/commit-graph/{ds}", "getCommitGraph", "Branches", "Get the commit graph")
            .doc("The own commits of several branches, newest first by time, each with the branch that made it and its parents: the previous commit, or the starting commit for a branch's first commit, and a merge commit's merged commit. The answer also lists each branch's head, upstream and starting commit. Only the branches the caller may read are drawn.")
            .see("commit-graph")
            .query("branches", s(), "The branches to draw, comma-separated or repeated (default every branch the caller may read).")
            .query(
                "limit",
                json!({ "type": "integer", "minimum": 1, "maximum": 1000, "default": 100 }),
                "The page size.",
            )
            .query("before", s(), "The cursor of the next page, as `next` gives it.")
            .json("200", "One page of the graph.", "CommitGraph")
            .paginated("cursor", &["limit", "before"], "next")
            .errors(&[400, 403, 404, 501]),
    );
}

fn history(p: &mut Paths) {
    p.add(
        op(
            GET,
            "/$/commits/{ds}",
            "listCommits",
            "History",
            "List commits",
        )
        .doc("Newest first, or oldest first after `after`. On a branch other than `main`, its own commits come first, then those it shares with its upstream; each commit names the branch that made it.")
        .see("commits")
        .param("branch")
        .query(
            "limit",
            json!({ "type": "integer", "minimum": 1, "maximum": 1000, "default": 50 }),
            "The page size.",
        )
        .query("before", int(), "List the commits before this one.")
        .query(
            "after",
            int(),
            "List the commits after this one, oldest first.",
        )
        .json("200", "One page of commits.", "CommitList")
        .paginated("seq", &["limit", "before", "after"], "next"),
    );
    p.add(
        op(
            GET,
            "/$/commits/{ds}/timeline",
            "commitTimeline",
            "History",
            "Commit timeline",
        )
        .doc("The commits of the branch in buckets of consecutive numbers, with the commits' times, kinds and quad counts, and the ranges whose state can still be read. For a time slider over a long history.")
        .see("commits")
        .param("branch")
        .query(
            "buckets",
            json!({ "type": "integer", "minimum": 1, "maximum": 2000, "default": 200 }),
            "The most buckets.",
        )
        .query("from", int(), "The first commit number; the first by default.")
        .query("to", int(), "The last commit number; the head by default.")
        .json("200", "The buckets.", "CommitTimeline")
        .errors(&[400]),
    );
    p.add(
        op(
            GET,
            "/$/commits/{ds}/{reference}",
            "getCommit",
            "History",
            "Get a commit",
        )
        .see("commits")
        .json("200", "The commit.", "CommitResponse")
        .errors(&[400, 410]),
    );
    p.add(
        op(
            GET,
            "/$/snapshots/{ds}",
            "listSnapshots",
            "History",
            "List named snapshots",
        )
        .see("named-snapshots-and-retention")
        .json("200", "The snapshots.", "SnapshotList"),
    );
    p.add(
        op(
            POST,
            "/$/snapshots/{ds}",
            "createSnapshot",
            "History",
            "Create a named snapshot",
        )
        .doc("Pins a commit under a name. The body is JSON, a form or the query string.")
        .see("named-snapshots-and-retention")
        .body(
            false,
            "The snapshot.",
            json!({
                "application/json": { "schema": sref("SnapshotRequest") },
                "application/x-www-form-urlencoded": { "schema": sref("SnapshotRequest") },
            }),
        )
        .json("200", "Existing pin meets the request.", "NamedSnapshot")
        .json("201", "Created.", "NamedSnapshot")
        .errors(&[400, 408, 409, 410, 501, 503, 507]),
    );
    p.add(
        op(
            GET,
            "/$/snapshots/{ds}/{name}",
            "getSnapshot",
            "History",
            "Get a named snapshot",
        )
        .see("named-snapshots-and-retention")
        .json("200", "The snapshot.", "NamedSnapshot"),
    );
    p.add(
        op(
            DELETE,
            "/$/snapshots/{ds}/{name}",
            "deleteSnapshot",
            "History",
            "Delete a named snapshot",
        )
        .see("named-snapshots-and-retention")
        .no_content("Deleted."),
    );
    p.add(
        op(
            PUT,
            "/$/snapshots/{ds}/{name}/text",
            "rebuildSnapshotText",
            "History",
            "Rebuild a named snapshot's full-text index",
        )
        .see("named-snapshots-and-retention")
        .json("200", "The snapshot.", "NamedSnapshot")
        .errors(&[400, 408, 410, 501, 503, 507]),
    );
    p.add(
        op(
            DELETE,
            "/$/snapshots/{ds}/{name}/text",
            "dropSnapshotText",
            "History",
            "Drop a named snapshot's full-text index",
        )
        .see("named-snapshots-and-retention")
        .no_content("The RDF snapshot is still pinned.")
        .errors(&[404]),
    );
    p.add(
        op(
            GET,
            "/$/history/{ds}",
            "getHistory",
            "History",
            "History retention status",
        )
        .see("named-snapshots-and-retention")
        .json("200", "The status.", "HistoryStatus"),
    );
    p.add(
        op(
            PUT,
            "/$/history/{ds}",
            "setHistory",
            "History",
            "Set the retention window",
        )
        .see("named-snapshots-and-retention")
        .json_body(true, "HistoryRequest")
        .json("200", "The status.", "HistoryStatus")
        .errors(&[400]),
    );
    p.add(
        op(GET, "/{ds}/diff", "diff", "History", "Diff two states")
            .doc("The net change between two readable states, as JSON, diff lines or RDF Patch.")
            .see("diffs-between-commits")
            .query(
                "from",
                s(),
                "A selector; by default the commit before `to`.",
            )
            .query("to", s(), "A selector; by default the head.")
            .query("graph", s(), "A graph IRI or `default`.")
            .query(
                "term",
                json!({ "type": "array", "items": { "type": "string" }, "maxItems": 1000 }),
                "Only the changes whose subject or object is this term, an N-Triples term or a bare IRI. Repeat the parameter for several, up to 1,000. Not for RDF Patch.",
            )
            .query("quads", boolean(), "JSON: list the quads.")
            .query(
                "group",
                json!({ "type": "string", "enum": ["class"] }),
                "`class`: count the changes by the class of the subject, the predicate and the class or kind of the object, without the quads. Classes are read under the caller's view, at the `to` state for an added quad and at the `from` state for a removed one. JSON only, and not with `quads=true`.",
            )
            .query("limit", int(), "The most quads listed, or with `group=class` the most groups, from 1 to 5,000 (default 5,000).")
            .query("fromBranch", s(), "A diff across branches: the branch `from` is read on, its head by default.")
            .query("toBranch", s(), "A diff across branches: the branch `to` is read on.")
            .param("format")
            .resp(
                "200",
                "The diff.",
                Some(json!({
                    "application/json": { "schema": sref("Diff") },
                    "text/x-sparkles-diff": text(),
                    "application/rdf-patch": text(),
                    "application/rdf-patch+thrift": binary(),
                })),
            )
            .resp("304", "Not modified.", None)
            .errors(&[400, 410, 507]),
    );
    p.add(
        op(POST, "/{ds}/sparql/diff", "sparqlDiff", "History", "Diff a query between two states")
            .doc("Runs one SELECT query at two states and returns the rows only one of them has, as bags of their terms. The server keeps a hash for each row of the earlier result and no row, then reads the later result against them and the earlier query once more to list up to `limit` differing rows of each side. The request counts twice against the `query` rate limit. A query that returns different rows when it runs again is refused with `409`.")
            .see("comparing-a-query-between-two-states")
            .query("from", s(), "A selector of the earlier state.")
            .query("to", s(), "A selector of the later state; the head by default.")
            .query("limit", json!({ "type": "integer", "minimum": 1, "maximum": 10000, "default": 100 }), "The most differing rows listed for each side.")
            .params(&["branch", "reasoning"])
            .body(
                true,
                "The SELECT query.",
                json!({
                    "application/sparql-query": { "schema": { "type": "string" } },
                    "application/x-www-form-urlencoded": { "schema": { "type": "object", "required": ["query"], "properties": { "query": { "type": "string" } } } },
                    "application/json": { "schema": { "type": "object", "required": ["query"], "properties": { "query": { "type": "string" }, "from": { "type": "string" }, "to": { "type": "string" }, "limit": { "type": "integer" } } } },
                }),
            )
            .json("200", "The differing rows and the counts.", "SparqlDiff")
            .errors(&[400, 408, 409, 410, 507]),
    );
    p.add(
        op(GET, "/{ds}/changes", "changes", "History", "Change feed")
            .doc("The commits after `after`, oldest first, with their changes. `wait` long-polls, and `Accept: text/event-stream` streams the commits as server-sent events.")
            .see("change-feed")
            .query("after", s(), "The commit to start after; the head by default.")
            .query("limit", json!({ "type": "integer", "minimum": 1, "maximum": 1000, "default": 100 }), "The most commits listed.")
            .query("wait", json!({ "type": "number", "maximum": 60 }), "Seconds to wait for a commit.")
            .param("format")
            .header("Last-Event-ID", s(), "Resume an event stream after this commit.")
            .resp_h(
                "200",
                "The commits.",
                Some(json!({
                    "application/json": { "schema": sref("ChangeFeed") },
                    "application/rdf-patch": text(),
                    "application/rdf-patch+thrift": binary(),
                    "text/event-stream": text(),
                })),
                json!({ "Sparkles-Changes-Next": { "description": "The commit to ask after next.", "schema": { "type": "integer" } } }),
            )
            .errors(&[400, 410, 507])
            .paginated("seq", &["after", "limit"], "next"),
    );
    p.add(
        op(GET, "/{ds}/history", "historyChanges", "History", "History query")
            .doc("The recorded changes of a range of commits, read from the change log, which outlives compactions. Each change is an addition or a removal of a quad with its commit's number, time, kind, author and message. `subject`, `predicate` and `object` take N-Triples terms or bare IRIs and may repeat.")
            .see("history-queries")
            .query("subject", s(), "A subject term; repeat for several.")
            .query("predicate", s(), "A predicate IRI; repeat for several.")
            .query("object", s(), "An object term; repeat for several.")
            .query("graph", s(), "A graph IRI or `default`; repeat for several.")
            .query("from", s(), "A selector of the first commit read; the first by default.")
            .query("to", s(), "A selector of the last commit read; the head by default.")
            .query("op", json!({ "type": "string", "enum": ["add", "remove"] }), "Only additions or only removals.")
            .query("order", json!({ "type": "string", "enum": ["asc", "desc"], "default": "asc" }), "Oldest or newest commits first.")
            .query("limit", json!({ "type": "integer", "minimum": 1, "default": 1000 }), "The most changes listed, at most `--max-rows`.")
            .resp(
                "200",
                "The changes, and the commits whose changes are not recorded.",
                Some(json!({ "application/json": { "schema": sref("HistoryChanges") } })),
            )
            .errors(&[400, 501]),
    );
}

fn search(p: &mut Paths) {
    p.add(
        op(
            GET,
            "/$/text/{ds}",
            "getTextIndex",
            "Search",
            "Full-text index status",
        )
        .see("full-text-search")
        .json("200", "The status, or `{enabled: false}`.", "TextStatus"),
    );
    p.add(
        op(
            PUT,
            "/$/text/{ds}",
            "setTextIndex",
            "Search",
            "Enable or reconfigure the full-text index",
        )
        .see("full-text-search")
        .body(
            false,
            "The configuration; empty for the defaults.",
            json!({ "application/json": { "schema": sref("TextConfig") } }),
        )
        .task()
        .errors(&[400]),
    );
    p.add(
        op(
            DELETE,
            "/$/text/{ds}",
            "deleteTextIndex",
            "Search",
            "Disable and delete the full-text index",
        )
        .see("full-text-search")
        .no_content("Deleted."),
    );
    p.add(
        op(
            POST,
            "/$/text/{ds}/rebuild",
            "rebuildTextIndex",
            "Search",
            "Rebuild the full-text index",
        )
        .see("full-text-search")
        .task()
        .errors(&[400, 409]),
    );
    for (m, id) in [(GET, "textSearch"), (POST, "textSearchPost")] {
        p.add(
            op(m, "/{ds}/text", id, "Search", "Full-text search")
                .see("full-text-search")
                .query_req("q", s(), "The query string.")
                .query("predicate", s(), "Search these predicates (repeatable).")
                .query("lang", s(), "A language tag.")
                .query("graph", s(), "A named graph instead of the default graph.")
                .query("limit", int(), "The most hits.")
                .query("highlight", boolean(), "Mark the matches.")
                .json("200", "The hits, best first.", "TextHits")
                .errors(&[400, 501]),
        );
    }
    p.add(
        op(
            GET,
            "/$/geo/{ds}",
            "getGeoIndex",
            "Search",
            "Spatial index status",
        )
        .see("geosparql")
        .json("200", "The status, or `{enabled: false}`.", "GeoStatus"),
    );
    p.add(
        op(
            PUT,
            "/$/geo/{ds}",
            "setGeoIndex",
            "Search",
            "Enable or reconfigure the spatial index",
        )
        .see("geosparql")
        .body(
            false,
            "The configuration; empty for the defaults.",
            json!({ "application/json": { "schema": sref("GeoConfig") } }),
        )
        .task()
        .errors(&[400, 409]),
    );
    p.add(
        op(
            DELETE,
            "/$/geo/{ds}",
            "deleteGeoIndex",
            "Search",
            "Disable the spatial index",
        )
        .see("geosparql")
        .no_content("Deleted."),
    );
    p.add(
        op(
            POST,
            "/$/geo/{ds}/rebuild",
            "rebuildGeoIndex",
            "Search",
            "Rebuild the spatial index",
        )
        .see("geosparql")
        .task()
        .errors(&[400, 409]),
    );
    p.add(
        op(
            POST,
            "/$/geo/convert",
            "convertGeometries",
            "Search",
            "Convert geometry literals",
        )
        .doc("Converts WKT and GeoJSON literals for the UI's maps. Reads no dataset.")
        .see("hulls-aggregates-jena-filter-functions-utm-and-conversion")
        .json_body(true, "GeoConvertRequest")
        .json("200", "One result per literal.", "GeoConvertResult")
        .errors(&[400, 413]),
    );
    p.add(
        op(
            GET,
            "/{ds}/geo",
            "geoFeatures",
            "Search",
            "Geometries in a box",
        )
        .doc("The indexed geometries that meet a CRS84 box, as GeoJSON.")
        .see("geosparql")
        .query_req("bbox", s(), "`minLon,minLat,maxLon,maxLat`")
        .query("graph", s(), "A graph IRI.")
        .query("predicate", s(), "A geometry predicate.")
        .query("limit", int(), "The most features.")
        .query(
            "tolerance",
            json!({ "type": "number" }),
            "Simplification tolerance in degrees.",
        )
        .resp(
            "200",
            "A GeoJSON feature collection.",
            Some(json!({ "application/geo+json": { "schema": { "type": "object" } } })),
        )
        .errors(&[400]),
    );
    p.add(
        op(
            GET,
            "/$/vector/{ds}",
            "getVectorIndexes",
            "Search",
            "Vector indexes of a dataset",
        )
        .see("vector-indexes")
        .json("200", "The indexes and packed predicates.", "VectorStatus"),
    );
    p.add(
        op(
            GET,
            "/$/vector/{ds}/{name}",
            "getVectorIndex",
            "Search",
            "Get a vector index",
        )
        .see("vector-indexes")
        .json("200", "The index.", "VectorIndexStatus"),
    );
    p.add(
        op(
            PUT,
            "/$/vector/{ds}/{name}",
            "putVectorIndex",
            "Search",
            "Create or replace a vector index",
        )
        .see("vector-indexes")
        .json_body(true, "VectorIndexConfig")
        .json("200", "Replaced.", "VectorIndexCreated")
        .json("201", "Created.", "VectorIndexCreated")
        .errors(&[400, 409]),
    );
    p.add(
        op(
            DELETE,
            "/$/vector/{ds}/{name}",
            "deleteVectorIndex",
            "Search",
            "Drop a vector index",
        )
        .see("vector-indexes")
        .no_content("Dropped."),
    );
    p.add(
        op(
            POST,
            "/$/vector/{ds}/{name}/rebuild",
            "rebuildVectorIndex",
            "Search",
            "Rebuild a vector index",
        )
        .see("vector-indexes")
        .task(),
    );
    p.add(
        op(
            POST,
            "/$/vector/{ds}/{name}/reembed",
            "reembedVectorIndex",
            "Search",
            "Embed an index's texts again",
        )
        .doc("Embeds every selected text of the index again, for example after the model behind a name changed.")
        .see("embeddings-on-write")
        .json("202", "The index's status.", "VectorIndexStatus")
        .errors(&[400, 409]),
    );
    p.add(
        op(
            POST,
            "/$/vector/{ds}/{name}/recall",
            "measureVectorRecall",
            "Search",
            "Measure a vector index's recall",
        )
        .see("vector-indexes")
        .query(
            "samples",
            json!({ "type": "integer", "default": 100 }),
            "Stored vectors used as queries.",
        )
        .query(
            "k",
            json!({ "type": "integer", "default": 10 }),
            "Neighbours per query.",
        )
        .query("ef", int(), "The HNSW search width.")
        .json("200", "Recall@k against the exact search.", "RecallReport"),
    );
}

fn settings(p: &mut Paths) {
    setting(
        p,
        "/$/validation/{ds}",
        "Validation",
        "write-time validation",
        "WriteValidation",
        "ValidationStatus",
        "ValidationConfigRequest",
        "write-time-validation",
    );
    setting(
        p,
        "/$/rdfs/{ds}",
        "Reasoning",
        "RDFS-on-read setting",
        "Rdfs",
        "RdfsStatus",
        "RdfsRequest",
        "rdfs-on-read",
    );
    setting(
        p,
        "/$/describe/{ds}",
        "SPARQL",
        "DESCRIBE setting",
        "Describe",
        "DescribeStatus",
        "DescribeSetting",
        "describe",
    );
    setting(
        p,
        "/$/aggregate-errors/{ds}",
        "SPARQL",
        "reading of errors in aggregates",
        "AggregateErrors",
        "AggregateErrorsStatus",
        "AggregateErrorsSetting",
        "aggregate-errors",
    );
    setting(
        p,
        "/$/quota/{ds}",
        "Datasets",
        "storage quota",
        "Quota",
        "DatasetQuota",
        "QuotaRequest",
        "storage-quotas",
    );
    setting(
        p,
        "/$/compaction/{ds}",
        "Datasets",
        "automatic compaction settings",
        "Compaction",
        "CompactionStatus",
        "CompactionPolicy",
        "automatic-compaction",
    );
}

fn format_and_mcp(p: &mut Paths) {
    let options = [
        "lineWidth",
        "indentWidth",
        "typeShorthand",
        "compactIris",
        "quoteStyle",
        "operatorPosition",
        "alignValues",
        "prunePrefixes",
        "directiveStyle",
        "turtleLayout",
        "sort",
    ];
    let mut o = op(POST, "/$/format", "format", "Formatting", "Format SPARQL or RDF")
        .doc("Formats a SPARQL query or update, or a Turtle, TriG, N-Triples, N-Quads, JSON-LD or SHACL Compact Syntax (SHACLC) document. A JSON body gets a `FormatResult`. A raw body is answered with the formatted text in the same media type. `--format-endpoint` may limit or turn off the route.")
        .see("formatting")
        .query("language", sref("FormatLanguage"), "The language of a raw body when its media type does not say.");
    for name in options {
        o = o.query(name, s(), "A formatter option; see `FormatOptions`.");
    }
    let raw = [
        "application/sparql-query",
        "application/sparql-update",
        "text/turtle",
        "application/trig",
        "application/n-triples",
        "application/n-quads",
        "application/ld+json",
        "text/shaclc",
        "text/plain",
    ];
    let mut body = Map::new();
    body.insert(
        "application/json".into(),
        json!({ "schema": sref("FormatRequest") }),
    );
    let mut answer = Map::new();
    answer.insert(
        "application/json".into(),
        json!({ "schema": sref("FormatResult") }),
    );
    for m in raw {
        body.insert(m.into(), text());
        answer.insert(m.into(), text());
    }
    p.add(
        op(
            POST,
            "/$/vector/{ds}/{name}/projection",
            "computeVectorProjection",
            "Search",
            "Compute a projection of a vector index",
        )
        .doc("Computes a two-dimensional projection of the index's entities at the head and keeps it in memory for `GET`. `pca` projects every vector on the two leading principal components of a sample, and an entity with several vectors sits at the mean of their projections. It runs in the request for an index of up to 1,000,000 vectors and as a task above that. `neighbours` lays out the index's HNSW neighbour graph from the PCA positions and always runs as a task. The server keeps four projections, 1 GiB in all, charged to the query memory pool, and refuses one it cannot hold with `507`. A caller whose access covers part of the dataset gets `403`.")
        .see("embedding-map")
        .query("method", json!({ "type": "string", "enum": ["pca", "neighbours"], "default": "pca" }), "How the vectors are placed.")
        .param("timeout")
        .body(
            false,
            "The sample, seed and layout steps.",
            json!({ "application/json": { "schema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "sample": { "type": "integer", "minimum": 1, "maximum": 100000, "description": "Vectors the PCA learns from." },
                    "seed": { "type": "integer", "minimum": 0, "description": "The seed of the first directions, the sampling priorities and the layout." },
                    "iterations": { "type": "integer", "minimum": 1, "maximum": 1000, "description": "Steps of the neighbour layout." }
                }
            } } }),
        )
        .json_inline("200", "The projection, without its points.", projection_summary())
        .task()
        .errors(&[400, 403, 404, 408, 503, 507]),
    );
    p.add(
        op(
            GET,
            "/$/vector/{ds}/{name}/projection",
            "getVectorProjection",
            "Search",
            "Read a kept projection of a vector index",
        )
        .doc("Returns the kept projection's method, commit, bounds, a density grid of 256 by 256 cells, its classes, and up to 50,000 points as `{entity, x, y, class?, colour?}`. `bbox` returns the points inside a region and its density, at most `limit`, those of lowest sampling priority when there are more, so zooming in keeps the points already shown. `colour` names a predicate whose first value per point is returned as an index into `colour.values`. `Accept: application/x-sparkles-points` returns the binary points format of the embedding map guide. A projection read at an older commit than the head has `stale: true`.")
        .see("embedding-map")
        .query("method", json!({ "type": "string", "enum": ["pca", "neighbours"] }), "The projection's method. The most recent of any method when absent.")
        .query("bbox", json!({ "type": "string" }), "`minX,minY,maxX,maxY`.")
        .query("limit", json!({ "type": "integer", "minimum": 0, "maximum": 50000, "default": 50000 }), "The most points to return.")
        .query("colour", json!({ "type": "string" }), "A predicate IRI whose values colour the points.")
        .resp(
            "200",
            "The projection and its points.",
            Some(json!({
                "application/json": { "schema": {
                    "type": "object",
                    "required": ["index", "method", "commit", "stale", "entities", "bounds", "region", "density", "classes", "points"],
                    "properties": {
                        "index": { "type": "string" },
                        "method": { "type": "string" },
                        "commit": { "type": "integer" },
                        "generation": { "type": "string" },
                        "stale": { "type": "boolean", "description": "The head has moved since the projection was computed." },
                        "vectors": { "type": "integer" },
                        "dimension": { "type": "integer" },
                        "entities": { "type": "integer", "description": "Points in the whole projection." },
                        "bounds": { "type": "array", "items": { "type": "number" }, "description": "`[minX, minY, maxX, maxY]`." },
                        "explained": { "type": "array", "items": { "type": "number" }, "description": "The share of the sample's variance on each component." },
                        "builtMs": { "type": "number" },
                        "bytes": { "type": "integer" },
                        "region": { "type": "object", "description": "`{bbox, total, shown, sampled}`: the points inside the region and how many are returned." },
                        "density": { "type": "object", "description": "`{size, bbox, max, counts}`, where `counts` is base64 of little-endian `Uint32` cell counts, row by row from the minimum y." },
                        "classes": { "type": "array", "items": { "type": "object", "description": "`{iri, count}`." } },
                        "colour": { "type": "object", "description": "`{predicate, values}`, where `values` holds `{value, count}` with a term in the SPARQL JSON results form." },
                        "points": { "type": "array", "items": { "type": "object", "description": "`{entity, x, y, class?, colour?}`, where `class` and `colour` index `classes` and `colour.values`." } }
                    }
                } },
                "application/x-sparkles-points": { "schema": { "type": "string", "format": "binary" } }
            })),
        )
        .errors(&[400, 403, 404]),
    );
    p.add(
        o.query("prefixGroup", s(), "One prefix group, comma-separated (repeatable).")
            .body(true, "The text, as a JSON `FormatRequest` or a raw body.", J::Object(body))
            .resp_h(
                "200",
                "The formatted text.",
                Some(J::Object(answer)),
                json!({ "Sparkles-Format-Changed": { "description": "Raw bodies: whether the text changed.", "schema": { "type": "boolean" } } }),
            )
            .errors(&[400, 408, 413, 415, 422]),
    );
    p.add(
        op(POST, "/$/lint", "lint", "Formatting", "Lint SPARQL or RDF")
            .doc("Lints a SPARQL query or update, or a Turtle, TriG, N-Triples, N-Quads, JSON-LD or SHACLC document, with the rules of `sparkles lint`. The SPARQL in `sh:select`, `sh:ask`, `sh:construct` and `sh:update` literals is linted too. A syntax error is one of the findings, so the answer is `200` either way. `--format-endpoint` may limit or turn off the route.")
            .see("linting")
            .body(
                true,
                "A `LintRequest`: the text, its language, the rule levels and whether to apply the safe fixes.",
                json!({ "application/json": { "schema": { "type": "object", "required": ["text"] } } }),
            )
            .resp(
                "200",
                "A `LintResult`: the findings, and with `fix` the fixed text.",
                Some(json!({ "application/json": { "schema": { "type": "object" } } })),
            )
            .errors(&[400, 413, 415]),
    );
    let mcp = |m: Method, id: &str, summary: &str, d: &str| {
        op(m, "/$/mcp", id, "MCP", summary)
            .doc(d)
            .see("http-endpoint-mcp")
            .header("MCP-Protocol-Version", s(), "The protocol revision.")
            .header("Mcp-Session-Id", s(), "The session of a legacy client.")
            .errors(&[400, 413])
    };
    p.add(
        mcp(POST, "mcpPost", "Send an MCP message", "One JSON-RPC message of the Model Context Protocol's Streamable HTTP transport. `404` unless the server runs with `--mcp`. With an `[oidc]` provider the endpoint is an OAuth protected resource. A `401` then names the protected-resource metadata in `WWW-Authenticate`, and a `403` with `error=\"insufficient_scope\"` names the scope an access token lacks for this message.")
            .header("Mcp-Method", s(), "The JSON-RPC method (stateless requests).")
            .header("Mcp-Name", s(), "The tool, resource or prompt name, or the task id (stateless requests).")
            .body(true, "A JSON-RPC message.", json!({ "application/json": { "schema": { "type": "object" } } }))
            .resp(
                "200",
                "The JSON-RPC response, or an SSE stream for `subscriptions/listen` and the requests of a legacy session.",
                Some(json!({
                    "application/json": { "schema": { "type": "object" } },
                    "text/event-stream": text(),
                })),
            )
            .resp("202", "A notification or response was accepted.", None),
    );
    p.add(
        mcp(
            GET,
            "mcpStream",
            "Open a session's event stream",
            "The server-to-client stream of a legacy session.",
        )
        .resp(
            "200",
            "The stream.",
            Some(json!({ "text/event-stream": text() })),
        ),
    );
    p.add(
        mcp(
            DELETE,
            "mcpEndSession",
            "End an MCP session",
            "Ends a legacy session.",
        )
        .resp("202", "Ended.", None),
    );
}

fn assist(p: &mut Paths) {
    let tool = |route: &'static str, id: &str, summary: &str, d: &str, req: &str, res: &str| {
        op(POST, route, id, "SPARQL", summary)
            .doc(d)
            .see("checking-and-explaining-queries")
            .body(
                true,
                "",
                json!({ "application/json": { "schema": sref(req) } }),
            )
            .json("200", "The result.", res)
            .errors(&[400, 404, 408])
    };
    p.add(tool(
        "/{ds}/check",
        "checkQuery",
        "Check a query against the schema",
        "The MCP tool `check_query` as the caller, over the caller's view. With `terms`, every constant IRI of the query is listed with its kind, label, count and whether it occurs.",
        "CheckRequest",
        "CheckResult",
    ));
    p.add(tool(
        "/{ds}/sparql/diagnose",
        "diagnoseQuery",
        "Explain an empty result",
        "The MCP tool `why_empty`: each triple pattern alone, then the patterns joined in order with the filters, each an ASK under a tenth of the timeout. The answer names the first pattern, join or filter without solutions.",
        "DiagnoseRequest",
        "Diagnosis",
    ));
    p.add(tool(
        "/{ds}/recall",
        "recallFacts",
        "Recall facts",
        "The MCP tool `recall` in its JSON format: the facts around the seeds or the entities a search finds, with citations and, when the dataset names agent memory graphs, the review status of each fact. A request using a review or matching policy returns `409 evidence-settings-drift` while the evidence settings need reconciliation.",
        "RecallRequest",
        "RecallResult",
    ).errors(&[409, 503]));
    p.add(
        op(POST, "/{ds}/facts", "assertFacts", "SPARQL", "Write facts with provenance")
            .doc("The MCP tool `assert_facts` as the caller, with its checks. Needs `write` on the graphs written and counts as an update. `sparkles memory import` and `assert` call it.")
            .see("importing-agent-memory")
            .json_body(true, "AssertFactsRequest")
            .json("200", "The result.", "AssertFactsResult")
            .errors(&[400, 403, 404, 408, 409, 422]),
    );
    p.add(
        op(POST, "/{ds}/claims/resolve", "resolveEvidence", "SPARQL", "Verify evidence references")
            .doc("Needs `read` on the dataset through the query endpoint, and counts as a query. Verifies each reference in order: a stored fact at the exact commit of the branch its identities name, read through the caller's view of that dataset and branch, and a record as an authenticated record of the dataset's protected evidence graphs at the request branch's current state. The first reference that does not verify is answered with its `code` and `reference` key: `422 evidence-unavailable` for a missing, unretained or unreadable reference alike, `422 incomplete-evidence` when the 64 MiB resolution limit or the caller's access policy stops verification, `422 unanchored-evidence`, `422 span-mismatch`, `422 origin-not-reproduced` and `409 immutable-record-conflict`. A malformed reference is a `400` that names its field. Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ.")
            .see("evidence-resolution")
            .json_body(true, "EvidenceResolveRequest")
            .json("200", "Every reference, verified.", "EvidenceResolveResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]),
    );
    p.add(
        op(POST, "/{ds}/claims", "proposeClaims", "SPARQL", "Propose claims with their evidence")
            .doc("Needs `write` on the dataset or branch through the update endpoint, update grants on every graph the batch writes, and read access to every record and stored fact it references, decided as `POST /{ds}/claims/resolve` decides it. Counts as an update. Publishes the batch's source revisions, renditions and passages in the evidence settings' source-record graph and its references, claims, links and assessments in the proposal graph, as one commit of the evidence owner. Claims describe their propositions and never assert them. The server sets each record's receipt, creation activity and record digest, a source revision's `firstAvailableAt` and the operation that the authenticated caller is the agent of. A foreign stored fact requires `admin` on every branch and graph of the dataset that serves it. The proposal acquires one hold per referenced dataset before publication. A repeated `idempotencyKey` with the same payload answers the first receipt with `replayed`. A replay found before reference resolution writes nothing. Competing proposals may acquire holds before one finds the receipt at the writer check. A refusal before publication writes no proposal records. A publication storage failure may leave a receipt that recovers when the origin reopens. The proposal answers `400` for a malformed or inconsistent batch, naming its field, `403` for insufficient update grants or foreign-source admin, `409 head-changed`, `409 idempotency-conflict`, `409 immutable-record-conflict`, `409 hold-conflict`, `409 holds-limit`, `409 unsupported-profile`, the reference outcomes of `POST /{ds}/claims/resolve`, `503 holds-unavailable` when a durable hold cannot be confirmed, and `503 authority-changed` when the caller's credential or access policy changed before publication. Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ.")
            .see("evidence-proposals")
            .json_body(true, "EvidenceProposal")
            .json("200", "The operation and its records, published, replayed or previewed.", "EvidenceProposalResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]),
    );
    p.add(
        op(POST, "/{ds}/claims/review", "reviewClaims", "SPARQL", "Review claims under a policy")
            .doc("Needs `write` on the dataset or branch through the update endpoint, update and read grants on the policy's decisions, supports and output graphs, and read access to each target and, for an acceptance, to every evidence link of the target with its reference and what that names and to every negative claim of the same proposition in the policy's evidence boundary. Such a record the caller cannot read answers exactly as an unreadable target, `422 evidence-unavailable`. Counts as an update. Appends one immutable decision per target in the policy's decisions graph as one commit of the evidence owner, with the caller as the reviewer. An acceptance of a positive claim of an admitted kind with the required scope records an acceptance support and projects the claim's proposition into the policy's output graph. A projected triple stays while one live support owns it, and a decision that supersedes an acceptance ends its support. Every read is made at `ifHead`. Under a matching policy the targets are identity proposals and the policy's resolution map follows the decisions: an operation that changes which accepted decisions it follows writes one immutable map revision in the policy's maps graph and rewrites the clusters it changed in the output graph, and needs update and read grants on the decisions, maps and output graphs and read access to every effective proposal of those clusters. Refusals write nothing: `400` for a malformed request or an unknown policy, `403` for a graph the caller may not update or read, `409 policy-changed`, `409 head-changed`, `409 target-changed`, `409 decision-superseded`, `409 target-withdrawn`, `409 evidence-conflict` for contrary evidence under a policy that refuses conflicts, `409 identity-conflict` when an accepted separation would share a cluster, `409 idempotency-conflict`, `422 evidence-unavailable`, `422 incomplete-evidence`, `503 projection-unavailable` when a graph of the policy's projection was detached and protected again, and `503 authority-changed`. Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ.")
            .see("evidence-reviews")
            .json_body(true, "EvidenceReview")
            .json("200", "The operation and its decisions, published, replayed or previewed.", "EvidenceReviewResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]),
    );
    p.add(
        op(POST, "/{ds}/claims/withdraw", "withdrawClaims", "SPARQL", "Withdraw claim occurrences")
            .doc("Needs `write` on the dataset or branch through the update endpoint, update grants on each claim's graph, and update and read grants on the output graph and read grants on the decisions and supports graphs of every review policy. Counts as an update. Records a withdrawal with `prov:invalidatedAtTime` in each claim's graph as one commit of the evidence owner, without making a contrary claim. The claims' supports stop being live, and each projected triple left without a live support leaves its output graph. A claim that is already withdrawn is answered as `existing`. Refusals write nothing: `400`, `403`, `409 head-changed`, `409 target-changed`, `409 idempotency-conflict`, `422 evidence-unavailable`, `503 projection-unavailable` and `503 authority-changed`. Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ.")
            .see("evidence-reviews")
            .json_body(true, "EvidenceWithdrawal")
            .json("200", "The operation and its withdrawals, published, replayed or previewed.", "EvidenceWithdrawalResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]),
    );
    p.add(
        op(POST, "/{ds}/claims/identities", "resolveIdentities", "SPARQL", "Resolve entities through a resolution map")
            .doc("Needs `read` on the dataset or branch through the query endpoint, and read grants on the matching policy's decisions, maps and output graphs and on the identity graphs of its boundary. Counts as a query. Answers what the policy's current resolution map selects for each entity: its representative, the members of its cluster and the current accepted decisions that join it. An entity the map does not name resolves to itself. The map is ordinary RDF in the policy's output graph, `<member> ev:resolvesTo <representative>`, which queries join explicitly. Refusals: `400` for a malformed request or an unknown policy, `403` for a graph the caller may not read, `422 incomplete-evidence` when a cluster's records exceed 10,000, and `503 projection-unavailable` when a graph of the policy was detached and protected again or an identity graph the map was built from left the boundary. Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ.")
            .see("evidence-identities")
            .json_body(true, "EvidenceIdentities")
            .json("200", "The map's revision and each entity's resolution.", "EvidenceIdentitiesResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]),
    );
    p.add(
        op(POST, "/{ds}/claims/dependents", "listEvidenceDependents", "SPARQL", "Find the assessments and reports that depend on changed records")
            .doc("Needs `read` on the dataset or branch through the query endpoint, and counts as a query. Answers the authenticated assessments in the proposal graphs the caller can read whose `ev:target` or `prov:used` names one of the changed record identities, and the community reports in guarded reports graphs proven for the caller whose activity recorded `prov:used` for one of them (including person-edited reports via `gr:editOf`), and with `transitive` the assessments and reports that depend on those, each once at its smallest depth. A graph the caller cannot read or cannot prove under the disclosure guard is not searched, and a record any of whose triples the caller's view hides is neither reported nor followed, so the answer discloses nothing hidden. A review or withdrawal names its changed identities in `changed`, its decisions and its withdrawals. Refusals: `400` for a malformed request and `422 incomplete-evidence` when more than 10,000 candidate records would be read. Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ.")
            .see("evidence-dependents")
            .json_body(true, "EvidenceDependents")
            .json("200", "The dependent assessments and community reports.", "EvidenceDependentsResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]),
    );
    p.add(
        op(POST, "/{ds}/sources", "registerSource", "SPARQL", "Register a source document")
            .doc("The MCP tool `register_source` as the caller. Needs `write` on the graph and counts as an update. With `original` the file's bytes are kept beside the normalized text, `reanchor` moves the facts that cite the previous rendition to the new text, and `reanchorFrom` copies the facts of a renamed file's source. In a graph under the dataset's import base, a text that matches a secret pattern is refused with 422 `secret-detected`, the pattern's name and the offset. `sparkles memory import` calls it.")
            .see("importing-agent-memory")
            .json_body(true, "RegisterSourceRequest")
            .json("200", "The source and its rendition.", "RegisterSourceResult")
            .errors(&[400, 403, 404, 408, 409, 422]),
    );
    p.add(
        op(GET, "/{ds}/sources", "listSources", "SPARQL", "List registered sources")
            .doc("The MCP tool `list_sources` as the caller: the sources in the graphs the caller can read, with their current rendition, chunk and fact counts, and whether the rendition still needs extraction. Needs `read` and counts as a query.")
            .see("importing-agent-memory")
            .query("graph", s(), "Only sources in this graph; repeat for several, up to 20.")
            .query("graphPrefix", s(), "Only sources in graphs whose IRI starts with this.")
            .query("needsExtraction", boolean(), "Only sources whose current rendition no extraction has cited.")
            .query("limit", json!({ "type": "integer", "minimum": 1, "maximum": 500, "default": 50 }), "The most sources listed.")
            .query("atCommit", int(), "Read at this commit.")
            .json("200", "The sources.", "SourceList")
            .errors(&[400, 403, 404, 408]),
    );
    p.add(
        op(POST, "/{ds}/memory/brief", "memoryBrief", "SPARQL", "Brief what the graph knows")
            .doc("The brief of C18 §8.10.9 for a project's import graphs, an entity or a recall query: reviewed facts by default, ranked by age and corroboration, bounded in facts and characters, with a citation per source.")
            .see("importing-agent-memory")
            .json_body(true, "BriefRequest")
            .json("200", "The brief.", "BriefResult")
            .errors(&[400, 404, 408, 422]),
    );
    p.add(
        op(
            GET,
            "/$/memory/{ds}",
            "getMemorySettings",
            "Datasets",
            "Get the memory settings",
        )
        .see("memory-settings")
        .json("200", "The effective settings.", "MemorySettings"),
    );
    p.add(
        op(
            PUT,
            "/$/memory/{ds}",
            "putMemorySettings",
            "Datasets",
            "Set the memory settings",
        )
        .doc("Makes the effective memory settings equal to the body, as `PUT /$/settings/{ds}/memory` does.")
        .see("memory-settings")
        .json_body(true, "MemorySettings")
        .json("200", "The effective settings.", "MemorySettings")
        .errors(&[400]),
    );
    p.add(
        op(
            GET,
            "/$/evidence/{ds}/settings",
            "getEvidenceSettings",
            "Datasets",
            "Get the evidence settings",
        )
        .doc("Needs `admin` on the dataset. Answers the disabled defaults before the first configuration.")
        .see("evidence-settings")
        .json("200", "The settings and their protection.", "EvidenceSettingsStatus")
        .errors(&[503]),
    );
    p.add(
        op(
            PUT,
            "/$/evidence/{ds}/settings",
            "putEvidenceSettings",
            "Datasets",
            "Set the evidence settings",
        )
        .doc("Needs `admin` on the dataset. Records complete settings and protects every graph of their roles. A configuration that would stop protecting a graph, change a field locked by `serve --settings` (`locked-by-config`), or race with another change is a `409` that writes nothing.")
        .see("evidence-settings")
        .json_body(true, "EvidenceSettings")
        .json("200", "The settings and their protection.", "EvidenceSettingsStatus")
        .errors(&[400, 409, 503]),
    );
    p.add(
        op(
            POST,
            "/$/evidence/{ds}/detach",
            "detachEvidenceGraph",
            "Datasets",
            "Stop protecting an evidence graph",
        )
        .doc("Needs `admin` on the dataset. Ordinary writes can change the graph until the settings are recorded again. Refused with `409 locked-by-config` when `serve --settings` locks evidence enabled and locks a role or policy requiring the graph.")
        .see("evidence-settings")
        .json_body(true, "EvidenceDetach")
        .json("200", "The settings and their protection.", "EvidenceSettingsStatus")
        .errors(&[400, 404, 409, 503]),
    );
    p.add(
        op(
            POST,
            "/$/evidence/{ds}/identities/rebuild",
            "rebuildIdentityMap",
            "Datasets",
            "Rebuild a resolution map",
        )
        .doc("Needs unrestricted `admin` on the dataset or branch. Recomputes the clusters of the matching policy's current authenticated accepted decisions in its current protected identity-graph boundary, rewrites its output graph atomically and records the new protections and boundary in a fresh `ev:ResolutionMap` revision, restoring reviews and reads that answered `503 projection-unavailable`. Refusals write nothing: `400` for a malformed request or unknown matching policy, `403` for a read-only server or missing unrestricted admin grant, `409 policy-changed`, `409 head-changed`, `409 identity-conflict`, `409 idempotency-conflict`, `409 immutable-record-conflict`, `409 unsupported-profile`, `409 evidence-settings-drift`, `422 incomplete-evidence` and `503 authority-changed`.")
        .see("evidence-identities")
        .param("branch")
        .json_body(true, "EvidenceIdentitiesRebuild")
        .json(
            "200",
            "The rebuilt resolution map revision and what changed.",
            "EvidenceIdentitiesRebuildResult",
        )
        .errors(&[400, 403, 404, 409, 422, 503]),
    );
    p.add(
        op(
            POST,
            "/$/evidence/{ds}/reauthenticate",
            "reauthenticateEvidence",
            "Datasets",
            "Re-authenticate evidence records under a graph's current protection",
        )
        .doc("Needs `admin` on the dataset and target branch, and requires activated configuration history (`409 configuration-history-inactive` otherwise). Verifies records written under an earlier protection nonce in a protected evidence record graph against their retained, configuration-bound publication views, recorded digests, retained content, passage spans and receipt lineage, and atomically marks the verified records and their receipt operations under the graph's current protection nonce together with an audit operation. Refuses tampered, unretained or mismatched records without writing (`409 immutable-record-conflict`, `409 target-changed`, `422 origin-not-reproduced`, `422 span-mismatch`, `422 evidence-unavailable`, `422 incomplete-evidence`). Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ, `409 head-changed` for a stale `ifHead`, `409 idempotency-conflict` for a reused key with another payload, `409 unsupported-profile` while the graph is detached or the profile is disabled, and `503 authority-changed` when authorization changes before publication.")
        .see("evidence-settings")
        .json_body(true, "EvidenceReauthenticateRequest")
        .json(
            "200",
            "The reconciliation receipt and verified records.",
            "EvidenceReauthenticateResult",
        )
        .errors(&[400, 403, 404, 409, 413, 422, 503]),
    );
    p.add(
        op(
            POST,
            "/$/evidence/{ds}/projections/reconcile",
            "reconcileEvidenceProjection",
            "Datasets",
            "Reconcile a review policy's accepted projection",
        )
        .doc("Needs `admin` on the dataset or selected branch, with update grants on the policy's supports and output graphs and unmasked read grants on its decisions, supports and output graphs and on every configured proposal graph. Rebuilds the review policy's output graph strictly from the live acceptance supports that authenticate under the current protections, or empties it when none vouch, and records the new protection nonces in a fresh `ev:Projection` record that supersedes prior unsuperseded projection records of the policy, or reuses the active projection record when the protections and output are already valid. Restores normal reviews, withdrawals and policy reads after a detach and new protection of the policy's decisions, supports or output graph. Refusals write nothing: `400` for a malformed request, unknown policy or matching policy, `403` for a read-only server or missing or masked grants, `409 evidence-settings-drift`, `409 policy-changed`, `409 head-changed`, `409 idempotency-conflict`, `409 immutable-record-conflict`, `409 unsupported-profile` when the profile is disabled or a policy graph is still detached, `422 incomplete-evidence`, `503` for `managed-unavailable`, `projection-unavailable` when the supports, output or conflict mode changed without raising the policy version, `authority-changed`, or temporary query memory pool exhaustion (with `Retry-After`), and `507` when the request exceeds the configured query memory pool.")
        .see("evidence-reviews")
        .param("branch")
        .json_body(true, "EvidenceProjectionReconcile")
        .json("200", "The reconciled projection, vouched supports and output changes.", "EvidenceProjectionReconcileResult")
        .errors(&[400, 403, 404, 408, 409, 413, 422, 503, 507]),
    );
    p.add(
        op(
            GET,
            "/$/evidence/{ds}/holds",
            "listEvidenceHolds",
            "Datasets",
            "List the evidence holds",
        )
        .doc("Needs `admin` on the dataset. Lists the durable source holds of the evidence profile by id, a page at a time.")
        .see("evidence-holds")
        .query("onBranch", s(), "Only holds that name this branch.")
        .query("after", json!({ "type": "string", "format": "uuid" }), "Start after this hold id, the `next` of the previous page.")
        .query("limit", json!({ "type": "integer", "minimum": 1, "maximum": 1000 }), "The most holds in the page, 1000 by default.")
        .json("200", "A page of holds.", "EvidenceHoldList")
        .paginated("cursor", &["after", "limit"], "next")
        .errors(&[400, 404, 503]),
    );
    p.add(
        op(
            POST,
            "/$/evidence/{ds}/holds",
            "acquireEvidenceHold",
            "Datasets",
            "Acquire an evidence hold",
        )
        .doc("Needs `admin` on the dataset. Keeps the commits readable until the hold is released: history trimming, compaction and generation retirement keep them, and a branch the hold names is deleted only with `releaseHolds=true`. The hold is durable when the answer arrives. The same id with the same commits answers `200` with the existing hold. Another set of commits under that id is `409 hold-conflict`, more than 65,536 held commits in the dataset is `409 holds-limit`, and a commit that is no longer readable is `410 history-gone`.")
        .see("evidence-holds")
        .json_body(true, "EvidenceHoldRequest")
        .json("201", "The new hold.", "EvidenceHold")
        .json("200", "The existing hold of that id.", "EvidenceHold")
        .errors(&[400, 404, 409, 410, 503]),
    );
    p.add(
        op(
            DELETE,
            "/$/evidence/{ds}/holds/{id}",
            "releaseEvidenceHold",
            "Datasets",
            "Release an evidence hold",
        )
        .doc("Needs `admin` on the dataset. The held commits can be collected once the release is durable.")
        .see("evidence-holds")
        .no_content("Released.")
        .errors(&[400, 404, 503]),
    );
    let receipt = json!({ "application/json": { "schema": sref("GitSyncReceipt") } });
    let location =
        json!({ "Location": { "description": "The durable job run route.", "schema": s() } });
    let manual_location = json!({ "Location": { "description": "The route of the run, `/$/git-sync/{ds}/remotes/{remote}/runs/{id}?ref=`, which its requester can read.", "schema": s() } });
    let replay_location = json!({ "Location": { "description": "The durable job run route, present on a replayed delivery's receipt.", "schema": s() } });
    p.add(
        op(GET, "/$/git-sync/{ds}/config", "getGitSyncConfig", "Datasets", "Get git sync configuration")
            .doc("Needs `admin` on the dataset. Returns `git-sync.json`, which holds secret references only.")
            .see("git-sync")
            .json("200", "The git sync configuration.", "GitSyncConfig")
            .errors(&[403, 404, 503]),
    );
    p.add(
        op(PUT, "/$/git-sync/{ds}/config", "putGitSyncConfig", "Datasets", "Set git sync configuration")
            .doc("Needs `admin` on every branch and graph of the dataset, since webhook runs write the tracking and target branches under Git sync's own authority. Validates and saves `git-sync.json` and registers each remote's `git-import` job definition. Remotes need the server's `--git-sync-root`, and a saved file of an unknown version is not replaced.")
            .see("git-sync")
            .json_body(true, "GitSyncConfig")
            .json("200", "The saved git sync configuration.", "GitSyncConfig")
            .errors(&[400, 403, 404, 409, 413, 503]),
    );
    p.add(
        op(POST, "/$/git-sync/{ds}/remotes/{remote}/sync", "triggerGitSync", "Datasets", "Enqueue a git ref import")
            .doc("Needs unrestricted `write` on the dataset and on the tracking branch, and F09's merge grants on the tracking and target branches when the remote's policy merges. The grants are checked again when the run executes, so the credential must be one the server can resolve later. Enqueues a durable `git-import` run that imports an allowed ref onto `git/<remote>/<ref>` and applies the remote's merge policy.")
            .see("git-sync")
            .json_body(false, "GitSyncTrigger")
            .resp_h("202", "The durable job receipt.", Some(receipt.clone()), manual_location.clone())
            .resp_h("200", "The run of a repeated idempotency key.", Some(receipt.clone()), manual_location)
            .errors(&[400, 403, 404, 409, 429, 503]),
    );
    p.add(
        op(GET, "/$/git-sync/{ds}/remotes/{remote}/runs/{id}", "getGitSyncRun", "Datasets", "Inspect a manual git sync run")
            .doc("Needs `read` on the dataset. Shows a manual sync's run to the caller who asked for it, recognized by the run's payload digest, and to admins of every branch and graph. Other callers and webhook runs answer `404`.")
            .see("git-sync")
            .query_req("ref", s(), "The full ref the run imports, as the receipt names it.")
            .json("200", "The redacted state of the run.", "JobRun")
            .errors(&[404, 503]),
    );
    p.add(
        op(POST, "/$/git-sync/{ds}/webhook/{remote}", "gitSyncWebhook", "Datasets", "Inbound git sync webhook")
            .doc("Authenticated by HMAC-SHA256: GitHub's `X-Hub-Signature-256` over the body, or Standard Webhooks' `webhook-id`, `webhook-timestamp` and `webhook-signature` within the configured timestamp window. Every failure before a verified signature answers the same `401`. A delivery is deduplicated by a key derived from what its signature covers. An allowed push enqueues a `git-import` run of the ref's current tip.")
            .see("git-sync")
            .header("X-Hub-Signature-256", s(), "GitHub's `sha256=` HMAC of the body.")
            .header("X-GitHub-Event", s(), "GitHub's event. A GitHub delivery makes a run only as `push`.")
            .header("webhook-id", s(), "The Standard Webhooks delivery id, which the signature covers and which deduplicates the delivery.")
            .header("webhook-timestamp", s(), "The Standard Webhooks timestamp, in Unix seconds within the remote's skew window.")
            .header("webhook-signature", s(), "The Standard Webhooks `v1,` signatures.")
            .body(true, "The GitHub or Standard Webhooks push payload, with `ref`, `after` and `deleted`. A Standard Webhooks body without `ref` syncs the remote's `defaultRef`.", json!({ "application/json": { "schema": { "type": "object", "properties": { "ref": s(), "after": s(), "deleted": { "type": "boolean" } } } } }))
            .resp_h("202", "The durable job receipt.", Some(receipt.clone()), location.clone())
            .resp_h("200", "A replayed delivery's receipt, or the answer to a delivery that makes no run.", Some(json!({ "application/json": { "schema": { "oneOf": [sref("GitSyncReceipt"), sref("GitSyncWebhookAck")] } } })), replay_location)
            .errors(&[400, 401, 403, 413, 429, 503]),
    );
    p.add(
        op(GET, "/$/jobs/{ds}/settings", "getJobsSettings", "Datasets", "Get the jobs settings")
            .doc("Needs `admin` on the dataset. Answers the disabled defaults before the first configuration.")
            .see("durable-jobs")
            .json("200", "The settings and their protection.", "JobsSettingsStatus")
            .errors(&[503]),
    );
    p.add(
        op(PUT, "/$/jobs/{ds}/settings", "putJobsSettings", "Datasets", "Set the jobs settings")
            .doc("Needs `admin` on the dataset. Records complete settings, and on the first configuration raises the dataset reader to 9 durably and enables the dataset's control keyspace, which holds the job ledger outside the RDF dataset. Editing a definition changes its revision, and a run accepted under an older revision keeps that revision's attempts and retry horizon and is not claimed, and not ended by an expiry or a restart, until the definition is restored. Disabling jobs while runs are queued, leased or waiting to retry is a `409` that writes nothing, as is a configuration that races with another change of the registry. A disabled configuration keeps the control keyspace, so a run that was admitted as jobs were disabled waits, untouched, until they are enabled. `maxQueued` is at most 4096, the definitions' `concurrency` adds up to at most 4096, and `maxControlBytes`, the size of the control state past which a submission is refused, is between 1 MiB and 16 GiB with a default of 256 MiB.")
            .see("durable-jobs")
            .json_body(true, "JobsSettings")
            .json("200", "The settings and their protection.", "JobsSettingsStatus")
            .errors(&[400, 409, 503]),
    );
    p.add(
        op(GET, "/$/jobs/{ds}", "listJobs", "Datasets", "List the visible runs")
            .doc("Needs `read` on the dataset through the query endpoint. An administrator sees every run, and another caller the runs it submitted or currently works on. Newest first, at most `limit`.")
            .see("durable-jobs")
            .query("state", str_enum(&["queued", "leased", "retry-wait", "paused", "succeeded", "failed", "cancelled"]), "Only runs in this state.")
            .query("definition", s(), "Only runs of this definition.")
            .query("limit", int(), "At most this many runs, up to 1000. Default 100.")
            .json("200", "The visible runs.", "JobRuns")
            .errors(&[400, 503]),
    );
    p.add(
        op(POST, "/$/jobs/{ds}", "submitJob", "Datasets", "Submit a run")
            .doc("Needs `write` on the dataset through the update endpoint, and to be among the definition's submitters when it names any. Records the run in the dataset's job ledger, which is no commit of the dataset, and answers `202` with its `Location` once the record is durable. The key is scoped to the dataset, the branch, the caller, the definition's name and revision and the operation kind. The same `idempotencyKey` with the same payload, `checkpoint`, `inputs` and retried run answers `200` with the existing run and `replayed`; JSON whitespace, member order and the order of `inputs` do not change the request's digest. Refusals write nothing: `400` for a malformed submission or more than 4096 `inputs`, `403` when the caller's own grants do not reach a graph of the definition, `404` for an unknown definition, `409 idempotency-conflict` for a known key with another request, `409` for a disabled definition or one that changed while the submission was prepared, `409 jobs-recovering` while the jobs recovery of a restored dataset pauses its restored work, and `429 jobs-overloaded` when the dataset's bound on waiting runs or on the size of its control state is reached.")
            .see("durable-jobs")
            .json_body(true, "JobSubmission")
            .resp_h("202", "The durable receipt.", Some(json!({ "application/json": { "schema": sref("JobSubmitted") } })), json!({
                "Location": { "description": "The run's route.", "schema": s() },
            }))
            .json("200", "The existing run of a replayed key.", "JobSubmitted")
            .errors(&[400, 403, 404, 409, 429, 503]),
    );
    p.add(
        op(POST, "/$/jobs/{ds}/claim", "claimJob", "Datasets", "Claim one eligible run")
            .doc("Needs `write` on the dataset through the update endpoint, and to be among a definition's workers when it names any. Leases the first submitted eligible run of the caller's permitted definitions, raising its lease generation, and answers the payload with a bearer lease token that is returned once and never recorded. A run whose lease expired is scheduled under its retry policy, as an interrupted attempt is, and is claimed with a later generation once it is due, from which point the earlier worker's token fails; a run whose horizon passed or whose attempts ran out ends as `failed` instead. `204` when nothing is eligible.")
            .see("durable-jobs")
            .json_body(false, "JobClaim")
            .json("200", "The claimed run and its lease.", "JobClaimed")
            .no_content("Nothing is eligible.")
            .errors(&[400, 503]),
    );
    p.add(
        op(POST, "/$/jobs/{ds}/recover", "recoverJobs", "Datasets", "Resume restored work")
            .doc("Needs `admin` on the dataset. A restored dataset's jobs recovery pauses every run its backup held before any claim, and those runs wait for this route. It resumes the paused runs listed in `resume`, each of which must belong to the restored set, and the recovery ends once none of them is left paused. An operator resumes work only after mapping principals and secret references and deciding whether uncertain external effects may happen again. With an empty `resume` it reports the recovery. `409 jobs-recovering` while the recovery is still pausing, and `409` for a run that the recovery did not pause.")
            .see("durable-jobs")
            .json_body(false, "JobRecover")
            .json("200", "The recovery and the runs resumed.", "JobRecovery")
            .errors(&[400, 403, 409, 503]),
    );
    p.add(
        op(GET, "/$/jobs/{ds}/deliveries", "listJobDeliveries", "Datasets", "List redacted outbox deliveries")
            .doc("Needs dataset admin. Returns up to 256 entries in UUID order. Event payloads and lease credentials are excluded.")
            .see("durable-jobs")
            .query("after", s(), "The last event UUID from the previous page.")
            .query("limit", json!({"type": "integer", "minimum": 1, "maximum": 256}), "The page size. Defaults to 100.")
            .json("200", "Delivery state and metadata.", "JobDeliveries")
            .errors(&[400, 403, 503]),
    );
    p.add(
        op(POST, "/$/jobs/{ds}/deliveries/{id}", "resolveJobDelivery", "Datasets", "Resolve a paused or dead-lettered delivery")
            .doc("Needs dataset admin. Set discard to true to release the stream or to false to resume with the same event ID after checking authorization and uncertain prior sends.")
            .see("durable-jobs")
            .json_body(true, "JobDeliveryDecision")
            .json("200", "The delivery state.", "JobDelivery")
            .errors(&[400, 403, 404, 409, 429, 503]),
    );
    let recurring = "/$/jobs/{ds}/recurring";
    let named_recurring = "/$/jobs/{ds}/recurring/{name}";
    p.add(
        op(
            GET,
            recurring,
            "listRecurringJobs",
            "Datasets",
            "List recurring jobs",
        )
        .doc("Needs dataset admin. A schedule restored from a backup reports as paused.")
        .see("durable-jobs")
        .json("200", "Recurring jobs and their cursors.", "RecurringJobs")
        .errors(&[403, 503]),
    );
    p.add(
        op(PUT, named_recurring, "putRecurringJob", "Datasets", "Create or update a recurring job")
            .doc("Needs dataset admin. Records an interval or UTC cron schedule and its principal for a registered job definition. Editing starts the revised schedule at the next future slot.")
            .see("durable-jobs")
            .json_body(true, "RecurringJobRequest")
            .json("200", "The recurring job.", "RecurringJob")
            .errors(&[400, 403, 404, 409, 429, 503]),
    );
    p.add(
        op(POST, named_recurring, "pauseRecurringJob", "Datasets", "Pause or resume a recurring job")
            .doc("Needs dataset admin. Resuming starts at the next future slot. This route also resumes restored schedules.")
            .see("durable-jobs")
            .json_body(true, "RecurringJobDecision")
            .json("200", "The recurring job.", "RecurringJob")
            .errors(&[400, 403, 404, 409, 503]),
    );
    p.add(
        op(DELETE, named_recurring, "deleteRecurringJob", "Datasets", "Delete a recurring job")
            .doc("Needs dataset admin. Stops future occurrences. Runs already admitted retain their own lifecycle.")
            .see("durable-jobs")
            .no_content("The recurring job was deleted.")
            .errors(&[403, 404, 409, 503]),
    );
    p.add(
        op(GET, "/$/jobs/{ds}/{id}", "getJob", "Datasets", "Inspect a run")
            .doc("Needs `read` on the dataset through the query endpoint. An unknown run and a run the caller may not see share the same `404`. The response never carries a lease token or its verifier.")
            .see("durable-jobs")
            .json("200", "The redacted state of the run.", "JobRun")
            .errors(&[404, 503]),
    );
    p.add(
        op(POST, "/$/jobs/{ds}/{id}/renew", "renewJobLease", "Datasets", "Renew a lease")
            .doc("Needs `write` through the update endpoint and the lease token in `Sparkles-Job-Lease`. Extends the lease by `extendMs`, at most the definition's largest extension. `409 lease-lost` for a token whose generation was superseded, whose lease expired, whose process restarted, whose run is no longer leased or whose definition was removed, disabled, edited or no longer lists the worker, `404` for a caller that is neither an administrator, the submitter nor a worker of the run, `412 precondition-failed` for another `expectedVersion`, and `401 lease-missing` without the header.")
            .see("durable-jobs")
            .header_req("Sparkles-Job-Lease", s(), "The bearer lease token the claim returned.")
            .json_body(false, "JobRenew")
            .json("200", "The renewed lease.", "JobRenewed")
            .errors(&[400, 401, 409, 412, 503]),
    );
    p.add(
        op(POST, "/$/jobs/{ds}/{id}/publish", "publishJob", "Datasets", "Publish a run's result")
            .doc("Needs `write` through the update endpoint, update grants on every graph the result writes and the lease token in `Sparkles-Job-Lease`. Commits the result's quads, the publication record, the checkpoint, the outbox entries and the run's completion in one commit of the dataset, so a crash leaves all of them or none. A result that changes no quad makes no commit: its receipt names the head it follows with `committed` false. A repeated `operation` with the same quads, checkpoint and deliveries answers the original receipt with `replayed`, even after the lease ended, and another result under the same `operation` is `409 publication-conflict`. Refusals write nothing: `400` for malformed quads or more quads than the definition allows, `403` for a graph outside the definition's graphs or the caller's grants, `409 profile-managed-graph` for a managed graph, `409 lease-lost`, `412 precondition-failed`, `401 lease-missing`, and `503 authority-changed` if the caller's credential or access policy changes before publication or replay.")
            .see("durable-jobs")
            .header_req("Sparkles-Job-Lease", s(), "The bearer lease token the claim returned.")
            .json_body(true, "JobPublish")
            .json("200", "The receipt of the publication.", "JobPublished")
            .errors(&[400, 401, 403, 409, 412, 429, 503]),
    );
    p.add(
        op(POST, "/$/jobs/{ds}/{id}/fail", "failJob", "Datasets", "Record a failure")
            .doc("Needs `write` through the update endpoint and the lease token in `Sparkles-Job-Lease`. A transient failure enters `retry-wait` with exponential backoff and jitter, honoring `retryAfterMs`, within the definition's attempts and retry horizon; any other failure, an exhausted policy or a `retryAfterMs` that does not fit in the remaining horizon ends the run as `failed` with the redacted reason. `409 lease-lost`, `412 precondition-failed` and `401 lease-missing` as for a renewal.")
            .see("durable-jobs")
            .header_req("Sparkles-Job-Lease", s(), "The bearer lease token the claim returned.")
            .json_body(true, "JobFailure")
            .json("200", "The run after the failure.", "JobRun")
            .errors(&[400, 401, 409, 412, 503]),
    );
    p.add(
        op(POST, "/$/jobs/{ds}/{id}/cancel", "cancelJob", "Datasets", "Cancel a run")
            .doc("Needs `write` through the update endpoint, as the submitter or an administrator. Durably ends the run and fences its active attempt, whose token fails from then on. Work already committed stays committed, and the reason records that an external request already sent may still take effect. A terminal run is `409`.")
            .see("durable-jobs")
            .json("200", "The cancelled run.", "JobRun")
            .errors(&[404, 409, 503]),
    );
    p.add(
        op(POST, "/$/jobs/{ds}/{id}/retry", "retryJob", "Datasets", "Retry a terminal run")
            .doc("Needs `write` through the update endpoint. Creates a new run from a failed or cancelled one, with its payload, checkpoint and inputs, under the new `idempotencyKey`, and links it to the old run, which stays as evidence. A run in any other state is `409`.")
            .see("durable-jobs")
            .json_body(true, "JobRetry")
            .resp_h("202", "The new run's receipt.", Some(json!({ "application/json": { "schema": sref("JobSubmitted") } })), json!({
                "Location": { "description": "The new run's route.", "schema": s() },
            }))
            .errors(&[400, 404, 409, 429, 503]),
    );
    p.add(
        op(
            GET,
            "/$/memory/{ds}/inbox",
            "getMemoryInbox",
            "Datasets",
            "List what waits for review",
        )
        .doc("Needs `read` on the dataset and covers the caller's view. Unreviewed session facts come with their span, link, guard and corroboration signals.")
        .see("review-inbox")
        .query("limit", int(), "The most facts, 1 to 500, 200 by default.")
        .query("timeoutSeconds", json!({"type": "number"}), "The time limit.")
        .json("200", "The inbox.", "MemoryInbox")
        .errors(&[400, 404, 408]),
    );
    p.add(
        op(
            GET,
            "/$/memory/{ds}/review/{name}",
            "getBranchReview",
            "Datasets",
            "Review a branch",
        )
        .doc("What the branch proposes and retracts relative to main, with signals, new entities and their possible duplicates, and the text of the sources the facts cite.")
        .see("review-inbox")
        .query("limit", int(), "The most facts, 1 to 2000, 500 by default.")
        .query("timeoutSeconds", json!({"type": "number"}), "The time limit.")
        .json("200", "The review.", "BranchReview")
        .errors(&[400, 404, 408]),
    );
    p.add(
        op(
            POST,
            "/$/memory/{ds}/promote",
            "promoteFacts",
            "Datasets",
            "Promote facts for review",
        )
        .doc("Writes the facts into the target graph on a review branch with reifiers derived from the facts' own, for a person to merge. Needs `write` on the target graph on that branch.")
        .see("review-inbox")
        .json_body(true, "PromoteRequest")
        .json("200", "The review branch.", "PromoteResult")
        .errors(&[400, 403, 404, 408, 422]),
    );
    p.add(
        op(
            POST,
            "/$/memory/{ds}/reject",
            "rejectFacts",
            "Datasets",
            "Reject facts",
        )
        .doc("Retracts the facts on main or on a review branch, keeping their reifiers with `prov:wasInvalidatedBy`, with a commit message that names the reviewer.")
        .see("review-inbox")
        .json_body(true, "RejectRequest")
        .json("200", "The retractions.", "RejectResult")
        .errors(&[400, 403, 404, 408, 422]),
    );
    p.add(
        op(
            POST,
            "/$/memory/{ds}/relink",
            "relinkEntity",
            "Datasets",
            "Use an existing entity",
        )
        .doc("On a review branch, every triple and reifier that names `from` names `to` instead, and `from`'s own types and labels are removed, in one commit.")
        .see("review-inbox")
        .json_body(true, "RelinkRequest")
        .json("200", "The commit.", "MemoryWriteResult")
        .errors(&[400, 403, 404, 408, 422]),
    );
    p.add(
        op(
            POST,
            "/$/memory/{ds}/edit",
            "editFact",
            "Datasets",
            "Edit a fact's value",
        )
        .doc("Retracts the fact and asserts it with the new object, with the new reifier derived from the old one.")
        .see("review-inbox")
        .json_body(true, "EditFactRequest")
        .json("200", "The result of `assert_facts`.", "AssertFactsResult")
        .errors(&[400, 403, 404, 408, 422]),
    );
    p.add(
        op(
            POST,
            "/$/memory/{ds}/consolidate",
            "startConsolidation",
            "Datasets",
            "Consolidate agent memory",
        )
        .doc("Starts a consolidation task: the facts that several sources of agent memory assert, and no reviewed graph yet, are asserted once in the consolidated graph on a review branch with reifiers derived from the session reifiers. The result lists duplicate entities and conflicts for a person. Needs `read` on the dataset; the writes run as the caller, and `auto` mode needs `admin`. The task routes of `/$/ingest/{ds}/{task}` read and cancel it.")
        .see("memory-maintenance")
        .json_body(false, "ConsolidateRequest")
        .json("202", "The task.", "IngestTask")
        .errors(&[400, 403, 404, 429]),
    );
    p.add(
        op(
            POST,
            "/$/memory/{ds}/retention",
            "startRetention",
            "Datasets",
            "Delete old session graphs",
        )
        .doc("Starts a retention task: each session graph whose newest fact is older than `after`, and whose facts a reviewed graph asserts too unless `requireConsolidated` is false, is deleted with its own Graph Store `DELETE`. Needs `admin` on the dataset.")
        .see("memory-maintenance")
        .json_body(false, "RetentionRequest")
        .json("202", "The task.", "IngestTask")
        .errors(&[400, 403, 404, 429]),
    );
    p.add(
        op(
            GET,
            "/$/memory/{ds}/maintenance",
            "getMaintenance",
            "Datasets",
            "Read the maintenance schedules",
        )
        .see("memory-maintenance")
        .json("200", "The schedules.", "MaintenanceStatus")
        .errors(&[404]),
    );
    p.add(
        op(
            GET,
            "/$/ingest/{ds}/profiles",
            "listIngestProfiles",
            "Datasets",
            "List the ingest profiles",
        )
        .see("ingest-profiles")
        .json("200", "The settings and profiles.", "IngestProfiles"),
    );
    p.add(
        op(
            PUT,
            "/$/ingest/{ds}/settings",
            "putIngestSettings",
            "Datasets",
            "Set the ingest settings",
        )
        .doc("Changes the settings members of the `ingest` kind as `PATCH /$/settings/{ds}/ingest` does. Needs `admin` on the dataset.")
        .see("ingest-profiles")
        .json_body(true, "IngestSettingsRequest")
        .json("200", "The stored setting.", "IngestSettingsRequest")
        .errors(&[400]),
    );
    p.add(
        op(
            POST,
            "/$/ingest/{ds}",
            "startIngest",
            "Datasets",
            "Ingest a document",
        )
        .doc("Starts an ingestion task: converts the document, registers it as a source on a review branch, and extracts its facts with the `extract` role into proposals there. A CSV or TSV file gets a C05 mapping draft instead, and nothing is written. Needs `read` on the dataset; every write runs as the caller, so it needs what `register_source` and `assert_facts` need. A PDF that needs OCR on a server without it fails with `needs-ocr` and its pages. In `claims` mode the source is registered and its facts are proposed as claims of one evidence batch in a single commit, which needs what `POST /{ds}/claims` needs.")
        .see("ingestion")
        .body(
            true,
            "The document: a multipart upload, or JSON with text or a URL.",
            json!({
                "multipart/form-data": { "schema": sref("IngestForm") },
                "application/json": { "schema": sref("IngestRequest") },
            }),
        )
        .json("202", "The task.", "IngestTask")
        .errors(&[400, 403, 404, 413, 415, 429]),
    );
    p.add(
        op(
            GET,
            "/$/ingest/{ds}",
            "listIngestTasks",
            "Datasets",
            "List ingestion tasks",
        )
        .doc("The caller's tasks, or every task for an admin of the dataset, without their usage. Finished tasks are kept for 7 days.")
        .see("ingestion")
        .json("200", "The tasks.", "IngestTaskList"),
    );
    p.add(
        op(
            GET,
            "/$/ingest/{ds}/{task}",
            "getIngestTask",
            "Datasets",
            "Read an ingestion task",
        )
        .doc("Visible to the principal that started it and to admins of the dataset.")
        .see("ingestion")
        .query(
            "wait",
            json!({"type": "number"}),
            "Hold the answer until the task ends or waits for the caller, at most 60 seconds.",
        )
        .json("200", "The task.", "IngestTask")
        .errors(&[404]),
    );
    p.add(
        op(
            DELETE,
            "/$/ingest/{ds}/{task}",
            "cancelIngestTask",
            "Datasets",
            "Cancel or forget an ingestion task",
        )
        .doc("Cancels a running task (`202`), or forgets one that has ended (`204`). A cancelled task removes nothing it already wrote on its review branch.")
        .see("ingestion")
        .json("202", "The task, cancelling.", "IngestTask")
        .no_content("Forgotten.")
        .errors(&[404]),
    );
    p.add(
        op(
            POST,
            "/$/ingest/{ds}/{task}/confirm",
            "confirmIngestTask",
            "Datasets",
            "Confirm an ingestion's estimate",
        )
        .doc("A task whose estimate is above the dataset's `confirmTokens` waits in `awaiting-confirmation` for this call.")
        .see("ingestion")
        .json("200", "The task.", "IngestTask")
        .errors(&[404, 409]),
    );
    p.add(
        op(
            POST,
            "/$/ingest/{ds}/{task}/approve",
            "approveIngestTask",
            "Datasets",
            "Approve a preview",
        )
        .doc("Writes a preview's source and facts to `main` as the caller. Fails with `409` when `main` changed since the preview.")
        .see("ingestion")
        .json("200", "The task.", "IngestTask")
        .errors(&[403, 404, 409, 422]),
    );
    p.add(
        op(
            GET,
            "/$/ingest/{ds}/profiles/{name}",
            "getIngestProfile",
            "Datasets",
            "Get an ingest profile",
        )
        .doc("The profile `default` answers `{}` when it is not stored, which means the whole schema.")
        .see("ingest-profiles")
        .json("200", "The profile.", "IngestProfile")
        .errors(&[400, 404]),
    );
    p.add(
        op(
            PUT,
            "/$/ingest/{ds}/profiles/{name}",
            "putIngestProfile",
            "Datasets",
            "Set an ingest profile",
        )
        .doc("Needs `admin` on the dataset. A dataset keeps at most 50 profiles.")
        .see("ingest-profiles")
        .json_body(true, "IngestProfile")
        .json("200", "The stored profile.", "IngestProfile")
        .errors(&[400]),
    );
    p.add(
        op(
            DELETE,
            "/$/ingest/{ds}/profiles/{name}",
            "deleteIngestProfile",
            "Datasets",
            "Remove an ingest profile",
        )
        .doc("Needs `admin` on the dataset.")
        .see("ingest-profiles")
        .no_content("Removed.")
        .errors(&[400, 404]),
    );
    p.add(
        op(
            GET,
            "/$/queries/{ds}/suggestions",
            "listSuggestions",
            "Stored queries",
            "List suggested examples",
        )
        .doc("Needs `admin` on the dataset.")
        .see("suggested-examples")
        .json("200", "The suggestions, newest first.", "SuggestionList"),
    );
    p.add(
        op(
            POST,
            "/$/queries/{ds}/suggestions",
            "suggestExample",
            "Stored queries",
            "Suggest an example",
        )
        .doc("Needs `read` on the dataset. A dataset keeps at most 500 suggestions.")
        .see("suggested-examples")
        .json_body(true, "SuggestRequest")
        .json("201", "The suggestion.", "Suggestion")
        .errors(&[400, 409]),
    );
    p.add(
        op(DELETE, "/$/queries/{ds}/suggestions", "deleteSuggestion", "Stored queries", "Remove a suggested example")
            .doc("Needs `admin` on the dataset. Promoting a suggestion is a `PUT` of the stored query and then this call.")
            .see("suggested-examples")
            .query_req("id", s(), "The suggestion's id.")
            .no_content("Removed.")
            .errors(&[404]),
    );
    let tag = "Models";
    p.add(
        op(GET, "/$/models", "listModelProviders", tag, "List model providers")
            .doc("The providers of the effective model configuration, their models with the detected structured-output level and last status, and the role lists. Keys are never returned, only the names of their secrets and where each comes from. `configured` is `false` when neither `serve --model-config` nor the runtime layer configures models.")
            .see("model-providers")
            .json("200", "The providers and role lists.", "ModelProviders"),
    );
    p.add(
        op(POST, "/$/models/{name}/test", "testModelProvider", tag, "Test a model provider")
            .doc("Sends a short prompt to one model of the provider, detects its structured-output level again, and reports the latency, level and token counts. A failed call is a `200` with `ok` false and the error.")
            .see("model-providers")
            .body(false, "A `ModelTestRequest`.", json!({ "application/json": { "schema": sref("ModelTestRequest") } }))
            .json("200", "The outcome.", "ModelTestResult")
            .errors(&[400, 404]),
    );
    p.add(
        op(GET, "/$/models/usage", "modelUsage", tag, "Model usage by dataset")
            .doc("The routing counters of the last `days` days by dataset: asks, answers by role, pair and feedback, escalations by role and signal, feedback by complexity bucket, and tokens with the estimated cost by pair. The counters live in memory and start again when the server restarts.")
            .see("asking-in-the-server")
            .query("days", json!({ "type": "integer", "minimum": 1, "maximum": 400, "default": 30 }), "The days counted, today included.")
            .json("200", "The counters.", "ModelUsage")
            .errors(&[400]),
    );
    let tag = "Assistant";
    p.add(
        op(POST, "/{ds}/ask", "askQuestion", tag, "Ask a question")
            .doc("Runs the pipeline of spec C18 with the dataset's model pairs. It grounds the question, drafts a query, checks and runs it, repairs it after a failure, escalates to a later pair on a verified signal, and summarizes the rows when the dataset sends rows. The answer streams as server-sent events, one JSON object per event, unless `Accept` names `application/json` without `text/event-stream`. Needs `read` and counts as a query for rate limits.")
            .see("asking-in-the-server")
            .json_body(true, "AskRequest")
            .resp(
                "200",
                "The events `ground`, `clarify`, `draft`, `escalate`, `check`, `run`, `diagnosis`, `result`, `summary`, `error` and finally `usage`, or the whole answer as one object.",
                Some(json!({
                    "text/event-stream": text(),
                    "application/json": { "schema": sref("AskResult") },
                })),
            )
            .errors(&[400, 404, 409, 429]),
    );
    p.add(
        op(POST, "/{ds}/sparql/explain", "explainQuery", tag, "Explain a query")
            .doc("The plan of a query with node ids, notes on the operators that matter, and a description of what the query asks (spec C18 §6.6). `profile` plans, runs read-only, or reads a plan the client gives, such as the plan in the error body of a query that a budget stopped. The notes and a template description need no model. When the dataset enables `explain`, its `explain` role rewrites them as prose, checked against the plan. The answer streams as server-sent events unless `Accept` names `application/json` without `text/event-stream`. Needs `read` and counts as a query for rate limits.")
            .see("explaining-a-query")
            .json_body(true, "ExplainRequest")
            .resp(
                "200",
                "The events `plan`, `notes`, `explanation`, `usage` when a model was called, and `error`, or the whole explanation as one object.",
                Some(json!({
                    "text/event-stream": text(),
                    "application/json": { "schema": sref("ExplainResult") },
                })),
            )
            .errors(&[400, 403, 404, 408, 413, 507]),
    );
    p.add(
        op(GET, "/$/assistant/{ds}", "getAssistantSettings", "Datasets", "Get the assistant settings")
            .doc("The dataset's effective assistant settings with a `status` that says whether asking works, and why not when it does not.")
            .see("assistant-settings")
            .json("200", "The settings and their status.", "AssistantSettings"),
    );
    p.add(
        op(PUT, "/$/assistant/{ds}", "putAssistantSettings", "Datasets", "Set the assistant settings")
            .doc("Makes the effective assistant settings equal to the body, as `PUT /$/settings/{ds}/assistant` does, and answers in the shape of `GET`. Providers and models must be ones the server configuration names, and an `endpoint` or `apiKey` anywhere is refused.")
            .see("assistant-settings")
            .json_body(true, "AssistantSettings")
            .json("200", "The stored settings and their status.", "AssistantSettings")
            .errors(&[400]),
    );
    p.add(
        op(GET, "/$/graphrag/{ds}", "getGraphrag", "Datasets", "Read the state of the community reports")
            .doc("The settings in force, the reports by status, the communities by level and the last build. A caller for whom the reports graph is not proven gets `available: false` and nothing derived from the reports. A dataset admin also gets the budget and the accounting anomalies.")
            .see("graphrag")
            .json("200", "The state.", "GraphragStatus")
            .errors(&[404]),
    );
    for (path, id, summary, what) in [
        (
            "/$/graphrag/{ds}/build",
            "buildGraphrag",
            "Build the community reports",
            "writes a report for every community",
        ),
        (
            "/$/graphrag/{ds}/refresh",
            "refreshGraphrag",
            "Refresh the community reports",
            "rewrites the reports of communities that changed",
        ),
    ] {
        p.add(
            op(POST, path, id, "Datasets", summary)
                .doc(&format!("Starts a task of kind `graphrag` that {what}. Without `confirm` the task records its estimate in its `detail` and waits for `POST /$/graphrag/{{ds}}/confirm`. Needs `admin` on the dataset, and GraphRAG enabled in its settings."))
                .see("graphrag")
                .json_body(false, "GraphragBuildRequest")
                .resp("202", "The task.", Some(json!({ "application/json": { "schema": sref("Task") } })))
                .errors(&[400, 403, 404, 409, 503]),
        );
    }
    p.add(
        op(POST, "/$/graphrag/{ds}/confirm", "confirmGraphrag", "Datasets", "Answer a build's estimate")
            .doc("Confirms or refuses the estimate of a task that waits for it. Needs `admin` on the dataset.")
            .see("graphrag")
            .json_body(true, "GraphragConfirmRequest")
            .resp("200", "The answer was recorded.", None)
            .errors(&[400, 403, 404, 409]),
    );
    p.add(
        op(GET, "/$/graphrag/{ds}/communities", "listCommunities", "Datasets", "List the communities")
            .doc("The communities of the reports graph with their reports' titles, statuses and ratings, read through the caller's view.")
            .see("graphrag")
            .json("200", "The communities.", "GraphragCommunities")
            .errors(&[404]),
    );
    p.add(
        op(GET, "/$/graphrag/{ds}/community", "getCommunity", "Datasets", "Read a community and its report")
            .query("iri", s(), "The community's IRI.")
            .doc("A community with its members, its children and its report with findings and citations, read through the caller's view. A community the caller may not read is a `404`.")
            .see("graphrag")
            .json("200", "The community.", "GraphragCommunity")
            .errors(&[400, 404]),
    );
    p.add(
        op(POST, "/$/graphrag/{ds}/memberships", "listCommunityMemberships", "Datasets", "Read the communities of nodes")
            .doc("The communities of the reports graph that hold each listed node, at the given level or at every level, with each community's member count and report title. Read on main only and through the caller's view. A caller for whom the reports graph is not proven, or a request on a branch, gets `available: false`.")
            .see("graphrag")
            .json_body(true, "GraphragMembershipsRequest")
            .json("200", "The memberships.", "GraphragMemberships")
            .errors(&[400, 404, 413]),
    );
    p.add(
        op(POST, "/$/graphrag/{ds}/review", "reviewCommunityReport", "Datasets", "Review a community report")
            .doc("Sets a report's status to `reviewed` or `rejected`, or supersedes it with a person's edit of its title or summary. Needs `write` on the dataset and a reports graph the caller may read.")
            .see("graphrag")
            .json_body(true, "GraphragReviewRequest")
            .json("200", "The review.", "GraphragReviewResult")
            .errors(&[400, 403, 404]),
    );
    p.add(
        op(GET, "/$/settings", "getSettingsStatus", "Server", "Read the settings file's status")
            .doc("The path of `serve --settings`, when it and the model configuration were last read, the last reload error, and the declared dataset names that match no dataset. Needs server `admin`.")
            .see("settings")
            .json("200", "The status.", "SettingsStatus"),
    );
    p.add(
        op(
            GET,
            "/$/settings/{ds}",
            "getDatasetSettings",
            "Datasets",
            "Get every settings kind",
        )
        .doc("Each kind's effective object with its layers, sources and locks. The `evidence` kind is included only for callers with `admin` on the dataset.")
        .see("settings")
        .json("200", "The kinds.", "DatasetSettings")
        .errors(&[503]),
    );
    let index_branch = |o: super::Op| {
        o.query("branch", s(), "For the index kind, the branch whose generation supplies the inherited codec. The runtime layer is shared by the dataset.")
    };
    let kind_body = |o: super::Op| {
        index_branch(o).body(
            true,
            "Fields of the kind: `AssistantSettings`, `MemorySettings`, `IngestSettingsRequest`, `EvidenceSettings`, or for `prefixes` a map from prefix names to IRIs. The `index` kind accepts `IndexSettings`.",
            json!({ "application/json": { "schema": { "type": "object", "additionalProperties": true } } }),
        )
        .header(
            "If-Match",
            json!({ "type": "string" }),
            "The `etag` of the runtime layer the change is based on.",
        )
        .json("200", "The kind after the change.", "SettingsKind")
        .errors(&[400, 409, 412, 503])
    };
    p.add(index_branch(
        op(GET, "/$/settings/{ds}/{kind}", "getSettings", "Datasets", "Get a settings kind")
            .doc("The kind's effective object, its declared and runtime layers, the source of each field, the locked fields and whether the effective object is valid. The `ETag` names the runtime layer. The `evidence` kind needs `admin` on the dataset and includes `recorded`. The `index` kind accepts `?branch=NAME` and includes its resolved `base`.")
            .see("settings")
            .json("200", "The kind.", "SettingsKind")
            .errors(&[401, 403, 404, 503]),
    ));
    p.add(kind_body(
        op(PATCH, "/$/settings/{ds}/{kind}", "patchSettings", "Datasets", "Change settings fields")
            .doc("Merges the body into the runtime layer as RFC 7396 says. `null` removes a runtime value, so the field falls back to the declared value or the default. A change to a locked field is a `409` with `locked-by-config` and `fields`, and an `endpoint` or `apiKey` anywhere is a `400`. Needs `admin` on the whole dataset for `index`, including when `?branch=NAME` selects a branch.")
            .header("If-Ingest-Confirmation", json!({ "type": "string" }), "For an assistant ingestion enable patch, percent-encoded JSON naming the approved settings fields, document recipients, and the modelRevision from assistant status. A changed proposal returns 412.")
            .see("settings"),
    ));
    p.add(kind_body(
        op(PUT, "/$/settings/{ds}/{kind}", "putSettings", "Datasets", "Set a settings kind")
            .doc("Makes the effective object equal to the body, with built-in defaults for the members it leaves out and the current value for locked fields it leaves out. The runtime layer keeps the fields where the body differs from the declared values and the defaults. For `index`, explicit values including equal ones are stored, and omitted or null fields inherit the resolved base. The `index` kind accepts `?branch=NAME` and requires `admin` on the whole dataset.")
            .see("settings"),
    ));
    p.add(index_branch(
        op(DELETE, "/$/settings/{ds}/{kind}", "resetSettings", "Datasets", "Reset settings")
            .doc("Clears the runtime layer, or with `field` one field of it, so the declared values and the defaults apply. Needs `admin` on the whole dataset for `index`, including when `?branch=NAME` selects a branch.")
            .see("settings")
            .query("field", json!({ "type": "string" }), "A dotted field such as `historyDays` or `budget.perRequest`.")
            .header("If-Match", json!({ "type": "string" }), "The `etag` of the runtime layer the change is based on.")
            .json("200", "The kind after the change.", "SettingsKind")
            .errors(&[400, 409, 412, 503]),
    ));
    let server_body = |o: super::Op| {
        o.body(
            true,
            "Fields of the kind: `providers`, `roles` and `routing` of `models` (`ModelsSettings`), or `enabled`, `server`, `baseUrl`, `repeatEvery`, `channels`, `routes`, `delivery` and `watches` of `notifications`.",
            json!({ "application/json": { "schema": { "type": "object" } } }),
        )
        .header(
            "If-Match",
            json!({ "type": "string" }),
            "The `etag` of the runtime layer the change is based on.",
        )
        .json("200", "The kind after the change.", "ServerSettingsKind")
        .errors(&[400, 404, 409, 412])
    };
    p.add(
        op(GET, "/$/server/settings/{kind}", "getServerSettings", "Server", "Get a server settings kind")
            .doc("The model configuration (`models`) or the notifications (`notifications`): the effective object, the declared layer (`--model-config`, or the settings file's `server.notifications`), the runtime layer, the source of each field, the fields `server.locked` locks and whether the effective object is valid. The `ETag` names the runtime layer. Needs server `admin`.")
            .see("server-settings")
            .json("200", "The kind.", "ServerSettingsKind")
            .errors(&[404]),
    );
    p.add(server_body(
        op(PATCH, "/$/server/settings/{kind}", "patchServerSettings", "Server", "Change server settings fields")
            .doc("Merges the body into the runtime layer as RFC 7396 says. Providers merge member by member, and `null` for a declared provider removes it. A role list is one field. Headers that carry credentials and endpoints with credentials, a query or a fragment are refused. A change to a locked field is a `409` with `locked-by-config`. A change that leaves the model configuration invalid is a `400` with `bad-settings`, and its `field` names the field that fails as a dotted path, such as `providers.claude.models.m.temperature`, when the check names one. Requests that start after the change use it. Needs server `admin`.")
            .see("server-settings"),
    ));
    p.add(server_body(
        op(PUT, "/$/server/settings/{kind}", "putServerSettings", "Server", "Set a server settings kind")
            .doc("Makes the effective model configuration equal to the body. The runtime layer keeps the fields where the body differs from the declared configuration, with `null` for a declared provider the body leaves out. Needs server `admin`.")
            .see("server-settings"),
    ));
    p.add(
        op(DELETE, "/$/server/settings/{kind}", "resetServerSettings", "Server", "Reset server settings")
            .doc("Clears the runtime layer, or with `field` one field of it, so the declared configuration applies. Needs server `admin`.")
            .see("server-settings")
            .query("field", json!({ "type": "string" }), "A dotted field such as `providers.claude` or `roles.draft`.")
            .header("If-Match", json!({ "type": "string" }), "The `etag` of the runtime layer the change is based on.")
            .json("200", "The kind after the change.", "ServerSettingsKind")
            .errors(&[400, 404, 409, 412]),
    );
    p.add(
        op(GET, "/$/server/secrets", "listSecrets", "Server", "List model secrets")
            .doc("Each secret that `--model-secret`, a stored value, a provider or a lock names, with its source, whether it is locked, when a runtime value was stored and the providers that use it, and whether stored values are sealed and with which key. Values are never returned. Needs server `admin`.")
            .see("model-secrets")
            .json("200", "The secrets.", "SecretList"),
    );
    p.add(
        op(PUT, "/$/server/secrets/{name}", "putSecret", "Server", "Store a model secret")
            .doc("Stores a runtime value for the secret in the data directory with mode 0600. Builds with the default `backup` feature seal values unless the server runs with `--secrets-key none`. Builds without it keep plaintext. When sealing is enabled, the first value stored without a configured key generates `<dataDir>/secrets.key`. It overrides the `--model-secret` source, and requests that start after it use it. A secret that `server.locked` locks is a `409` with `locked-by-config`. Needs server `admin`.")
            .see("model-secrets")
            .json_body(true, "SecretValue")
            .no_content("Stored.")
            .errors(&[400, 409]),
    );
    p.add(
        op(DELETE, "/$/server/secrets/{name}", "deleteSecret", "Server", "Remove a model secret's runtime value")
            .doc("Removes the runtime value, so the `--model-secret` source applies again. Needs server `admin`.")
            .see("model-secrets")
            .no_content("Removed, or there was no runtime value.")
            .errors(&[400]),
    );
    p.add(
        op(GET, "/$/notifications", "getNotifications", "Server", "Get the status of notifications")
            .doc("Whether outbound notifications are on, each channel with its target, its last success and its last failure, the routes, the length of the queue, the conditions that were notified and the last 50 deliveries. The counters start empty at each start. Needs server `admin`.")
            .see("notifications")
            .json("200", "The status.", "NotificationStatus"),
    );
    p.add(
        op(POST, "/$/notifications/test/{channel}", "testNotification", "Server", "Send a test notification")
            .doc("Sends a `notification.test` envelope to the channel now, in one attempt, whether or not notifications are on. A failure is a `502` with the code `delivery-failed`, or `outbound-refused` when the outbound policy refuses the channel. Needs server `admin`.")
            .see("notifications")
            .json("200", "The channel accepted the notification.", "NotificationTest")
            .errors(&[404, 502]),
    );
    p.add(
        op(GET, "/$/vocabularies/{ds}", "listVocabularies", "Branches", "List governed vocabularies")
            .doc("The governed vocabularies of the dataset whose release branch the caller can read, each with the roles the caller holds. A governance file that this server cannot read answers `503` with `governance-unavailable` and is left as it is.")
            .see("change-requests")
            .json("200", "The vocabularies.", "VocabularyList")
            .errors(&[404, 503]),
    );
    p.add(
        op(
            GET,
            "/$/vocabularies/{ds}/{id}",
            "getVocabulary",
            "Branches",
            "Get a governed vocabulary",
        )
        .doc("A governed vocabulary whose release branch the caller can read.")
        .see("change-requests")
        .json("200", "The vocabulary.", "Vocabulary")
        .errors(&[404, 503]),
    );
    p.add(
        op(PUT, "/$/vocabularies/{ds}/{id}", "putVocabulary", "Branches", "Govern a vocabulary")
            .doc("Creates or changes a governed vocabulary: its protected release branch, its graphs, the members of its editor, reviewer and approver roles and the approvals a change request needs. Creating one makes the release branch take merges only through approved change requests, which every merge surface enforces (`403 change-request-required`), and the branch keeps its protection while it is governed. A branch has at most one vocabulary. A change of the roles or the required approvals raises the revision, so earlier reviews no longer count. Needs admin on the whole release branch. A server without authentication answers `409 governance-needs-auth`, since every caller there is the server's operator, who cannot approve its own requests.")
            .see("change-requests")
            .json_body(true, "VocabularyPut")
            .json("200", "The changed vocabulary.", "Vocabulary")
            .json("201", "The new vocabulary.", "Vocabulary")
            .errors(&[400, 403, 404, 409, 503]),
    );
    p.add(
        op(DELETE, "/$/vocabularies/{ds}/{id}", "deleteVocabulary", "Branches", "Stop governing a vocabulary")
            .doc("Removes the vocabulary and the release branch's requirement of change requests. Refused with `409 vocabulary-in-use` while the vocabulary has open change requests. Needs admin on the whole release branch.")
            .see("change-requests")
            .no_content("Removed.")
            .errors(&[403, 404, 409, 503]),
    );
    p.add(
        op(GET, "/$/change-requests/{ds}", "listChangeRequests", "Branches", "List change requests")
            .doc("The change requests of the dataset whose source and release branches the caller can read, newest first and without their events. A page stops early at its time or scan budget with `partial` and a `next` that continues after the last request it scanned. A request whose branch cannot be read is listed with `unreadable` and its stored status.")
            .see("change-requests")
            .query("vocabulary", s(), "Only the requests of this vocabulary.")
            .query("state", json!({ "type": "string", "enum": ["draft", "review", "approved", "merged", "rejected", "open"] }), "Only the requests in this state. `open` is draft, review and approved.")
            .query("limit", json!({ "type": "integer", "minimum": 1, "maximum": 200, "default": 50 }), "The most requests listed.")
            .query("after", s(), "The `next` of the previous page.")
            .json("200", "The requests.", "ChangeRequestList")
            .errors(&[400, 404, 503]),
    );
    p.add(
        op(POST, "/$/change-requests/{ds}", "createChangeRequest", "Branches", "Open a change request")
            .doc("Proposes the edits of a source branch to a vocabulary's release branch. Needs the editor role, write on the whole source branch through the branch routes and read on the release branch. A read-only token or grant only reads requests. A source branch has at most one open request per vocabulary (`409 change-request-exists`).")
            .see("change-requests")
            .json_body(true, "ChangeRequestCreate")
            .json("201", "The new request.", "ChangeRequest")
            .errors(&[400, 403, 404, 409, 503]),
    );
    p.add(
        op(
            GET,
            "/$/change-requests/{ds}/{id}",
            "getChangeRequest",
            "Branches",
            "Get a change request",
        )
        .doc("A change request with its history and its approvals at the source's current head.")
        .see("change-requests")
        .json("200", "The request.", "ChangeRequest")
        .errors(&[404, 503]),
    );
    p.add(
        op(PATCH, "/$/change-requests/{ds}/{id}", "updateChangeRequest", "Branches", "Edit or move a change request")
            .doc("The author, while an editor, changes the title and description and moves the request between `draft` and `review`, which needs write on the whole source branch. The author withdraws a request and an approver rejects one with `rejected`, which closes it. An approver's rejection needs write on the whole release branch through the merge route. A request merges only through its merge route.")
            .see("change-requests")
            .json_body(true, "ChangeRequestPatch")
            .json("200", "The request.", "ChangeRequest")
            .errors(&[400, 403, 404, 409, 503]),
    );
    p.add(
        op(POST, "/$/change-requests/{ds}/{id}/reviews", "reviewChangeRequest", "Branches", "Review a change request")
            .doc("Records a comment, an approval or a request for changes at the source's current head. An approval or a request for changes needs the reviewer or approver role and a request in review, and an approval names the head it approves. An approval or a request for changes needs write on the whole release branch through the merge route, and a comment needs write on the source or the release branch. Only an approver's approval counts, and never the author's. An approval through a `group:` or `role:` entry counts only while that membership can be read again, which holds for the caller and for configured users and not for other OIDC or proxy accounts. A request for changes blocks the merge until the same reviewer approves. A new source commit dismisses earlier approvals.")
            .see("change-requests")
            .json_body(true, "ChangeRequestReview")
            .json("200", "The request.", "ChangeRequest")
            .errors(&[400, 403, 404, 409, 503]),
    );
    p.add(
        op(POST, "/$/change-requests/{ds}/{id}/merge", "mergeChangeRequest", "Branches", "Merge an approved change request")
            .doc("Merges the approved source head into the release branch as one merge commit. Needs the approver role and the access of `POST /$/merge/{ds}`. The approvals and the caller's role are checked again as the merge starts, together with its intent, so no review or role change comes between them. The merge is bound to the approved head and to both branch incarnations, takes no resolutions, conflict rule, squash or replay, and meets the branch's required gate suites. It runs to its end when the client goes away, and the request records it. A request that is not approved answers `409 not-approved`, and a merge that conflicts answers `409` with its conflicts, to be resolved on the source and reviewed again. A `dryRun` value that is neither a boolean nor `null` answers `400 invalid-merge`. The answer is a `MergeResult` for a real merge or an already-up-to-date dry run (`upToDate: true`), and a `MergePreview` with the merge report under `merge` when `dryRun` is `true` and changes would be merged.")
            .see("change-requests")
            .json_body(false, "ChangeRequestMerge")
            .resp(
                "200",
                "A `MergeResult` for a real merge or an already-up-to-date dry run, or a `MergePreview` when `dryRun` is `true` and changes would be merged.",
                Some(json!({
                    "application/json": {
                        "schema": {
                            "oneOf": [sref("MergeResult"), sref("MergePreview")]
                        }
                    }
                })),
            )
            .errors(&[400, 403, 404, 409, 412, 422, 503]),
    );
    p.add(
        op(GET, "/$/watches", "listWatches", "Server", "List your watches")
            .doc("The caller's watches on entities, with their unread counts, limited to the graphs the caller can read now on each watch's branch. Watches belong to a user, an OIDC or proxy account, or a minted token's owner. A watches file that this server cannot read answers `503` with `watches-unavailable` and is left as it is.")
            .see("watches")
            .query("dataset", s(), "Only the watches on this dataset.")
            .query("entity", s(), "Only the watches of this entity.")
            .query("graph", s(), "Only the watches in this graph, `default` for the default graph.")
            .json("200", "The watches.", "WatchList")
            .errors(&[403, 503]),
    );
    p.add(
        op(POST, "/$/watches", "createWatch", "Server", "Watch an entity")
            .doc("Watches an entity, or its asserted subtree, in one graph of a branch. It needs read access to the graph through the history endpoint, and is refused with `409` and `watch-unsupported-protections` while triple protections limit what the caller reads in the dataset. The same watch made again is answered with `200`. An owner has at most 200 watches and the server at most 20,000, beyond which the answer is `409` with `watch-limit`.")
            .see("watches")
            .json_body(true, "WatchCreate")
            .json("201", "The new watch.", "Watch")
            .json("200", "The same watch already existed.", "Watch")
            .errors(&[400, 403, 404, 409, 503]),
    );
    p.add(
        op(
            DELETE,
            "/$/watches/{id}",
            "deleteWatch",
            "Server",
            "Remove a watch",
        )
        .doc("Removes one of the caller's watches.")
        .see("watches")
        .no_content("Removed.")
        .errors(&[404, 503]),
    );
    p.add(
        op(GET, "/$/watches/{id}/matches", "listWatchMatches", "Server", "List the commits a watch matched")
            .doc("The commits that changed the watched entity or its subtree, newest first. A watch keeps its 200 newest matches. The caller must still read the watched graph, or the answer is `403` with `watch-access-lost`.")
            .see("watches")
            .query("after", int(), "Only commits above this one.")
            .query("before", int(), "Only commits below this one, for the next page.")
            .query("limit", json!({ "type": "integer", "minimum": 1, "maximum": 200, "default": 50 }), "The most matches listed.")
            .json("200", "The matches.", "WatchMatches")
            .errors(&[400, 403, 404, 503]),
    );
    p.add(
        op(POST, "/$/watches/{id}/seen", "markWatchSeen", "Server", "Mark a watch's matches as read")
            .doc("Marks the matches up to the commit as read. A commit below the current mark leaves it as it is, and one above the branch's head is refused.")
            .see("watches")
            .json_body(true, "WatchSeen")
            .json("200", "The watch.", "Watch")
            .errors(&[400, 403, 404, 503]),
    );
    p.add(
        op(GET, "/$/asks/{ds}", "listAsks", tag, "List your asked questions")
            .doc("The caller's own asks on the dataset, newest first, kept for `historyDays`. An entry holds the question, the final query, the commit, the feedback, the routing record with its steps, its thread and, from format 2 of the history, the answer's text, citations and explanation, never its rows. The answer is listed only while the caller's view covers every graph the ask read under the same protections, and otherwise the entry has `answerWithheld`. With `thread` the route lists that thread's entries oldest first. A history file of a newer format, or one this server cannot parse, is refused with `409` and left as it is.")
            .see("ask-history")
            .query("limit", json!({ "type": "integer", "minimum": 1, "maximum": 1000, "default": 100 }), "The most entries listed.")
            .query("thread", s(), "Only the entries of this thread, oldest first. An entry kept before threads is the thread of its own id.")
            .json("200", "The entries.", "AskHistory")
            .errors(&[400, 409]),
    );
    p.add(
        op(
            DELETE,
            "/$/asks/{ds}",
            "deleteAsks",
            tag,
            "Forget your asked questions",
        )
        .doc("Removes the caller's entries, or the one entry `id` names. A history file this server cannot read is refused with `409` and left as it is.")
        .see("ask-history")
        .query(
            "id",
            s(),
            "The entry to remove. All of the caller's entries without it.",
        )
        .no_content("Removed.")
        .errors(&[404, 409]),
    );
    p.add(
        op(POST, "/$/asks/{ds}/{id}/feedback", "askFeedback", tag, "Give feedback on an answer")
            .doc("Records `accepted`, `edited` or `rejected` for one of the caller's asks, in the routing counters and, when history is kept, in its entry.")
            .see("ask-history")
            .json_body(true, "AskFeedback")
            .no_content("Recorded.")
            .errors(&[400, 404]),
    );
}

fn backups(p: &mut Paths) {
    let tag = "Backup repositories";
    p.add(
        op(GET, "/$/repositories", "listRepositories", tag, "List backup repositories")
            .doc("A `server-admin` sees every repository, a caller with `admin` on a dataset sees names and types, others get an empty list.")
            .see("backup-routes")
            .json("200", "The repositories.", "RepositoryList"),
    );
    p.add(
        op(
            POST,
            "/$/repositories",
            "createRepository",
            tag,
            "Register a backup repository",
        )
        .see("backup-routes")
        .query("verify", boolean(), "`false` skips the connection test.")
        .json_body(true, "RepositoryConfig")
        .json("201", "Registered.", "Repository")
        .errors(&[400, 409]),
    );
    p.add(
        op(
            GET,
            "/$/repositories/{repo}",
            "getRepository",
            tag,
            "Get a backup repository",
        )
        .see("backup-routes")
        .json("200", "The repository.", "Repository"),
    );
    p.add(
        op(
            PUT,
            "/$/repositories/{repo}",
            "updateRepository",
            tag,
            "Change a backup repository",
        )
        .see("backup-routes")
        .json_body(true, "RepositoryConfig")
        .json("200", "The repository.", "Repository")
        .errors(&[400, 409]),
    );
    p.add(
        op(
            DELETE,
            "/$/repositories/{repo}",
            "deleteRepository",
            tag,
            "Unregister a backup repository",
        )
        .doc("Its contents stay.")
        .see("backup-routes")
        .no_content("Unregistered.")
        .errors(&[409]),
    );
    p.add(
        op(
            POST,
            "/$/repositories/{repo}/test",
            "testRepository",
            tag,
            "Test a repository's connection",
        )
        .see("backup-routes")
        .json("200", "The report.", "TestReport"),
    );
    p.add(
        op(
            POST,
            "/$/repositories/{repo}/verify",
            "verifyRepository",
            tag,
            "Verify every backup of a repository",
        )
        .see("backup-routes")
        .body(
            false,
            "",
            json!({ "application/json": { "schema": sref("VerifyRequest") } }),
        )
        .task()
        .errors(&[400, 409]),
    );
    p.add(
        op(
            GET,
            "/$/repositories/{repo}/backups",
            "listRepositoryBackups",
            tag,
            "List a repository's backups",
        )
        .doc("Newest first.")
        .see("backup-routes")
        .query("dataset", s(), "Only this dataset's.")
        .query("datasetId", s(), "Only this dataset id's.")
        .query("policy", s(), "Only this policy's.")
        .query(
            "limit",
            json!({ "type": "integer", "minimum": 1, "maximum": 1000, "default": 100 }),
            "The page size.",
        )
        .query("before", s(), "The `next` of the previous page.")
        .json("200", "One page of backups.", "BackupList")
        .paginated("time", &["limit", "before"], "next"),
    );
    p.add(
        op(
            POST,
            "/$/repositories/{repo}/gc",
            "collectRepository",
            tag,
            "Delete unreferenced blobs",
        )
        .see("backup-routes")
        .body(
            false,
            "",
            json!({ "application/json": { "schema": sref("GcRequest") } }),
        )
        .task()
        .errors(&[409]),
    );
    p.add(
        op(
            GET,
            "/$/repositories/{repo}/locks",
            "listRepositoryLocks",
            tag,
            "List a repository's locks",
        )
        .see("locks-and-garbage-collection")
        .json("200", "The locks.", "LockList"),
    );
    p.add(
        op(
            DELETE,
            "/$/repositories/{repo}/locks/{id}",
            "breakRepositoryLock",
            tag,
            "Break a lock",
        )
        .see("locks-and-garbage-collection")
        .no_content("Broken.")
        .errors(&[409]),
    );

    let tag = "Backups";
    p.add(
        op(
            GET,
            "/$/backups/{ds}",
            "listDatasetBackups",
            tag,
            "List a dataset's backups",
        )
        .doc("In every repository, or in `repository` only, newest first.")
        .see("backup-routes")
        .param("branch")
        .query("repository", s(), "One repository.")
        .json("200", "The backups.", "BackupList"),
    );
    p.add(
        license_task(op(POST, "/$/backups/{ds}", "createBackup", tag, "Back up a dataset")
            .doc("A JSON body captures the selected branch as a standalone dataset in a repository. Branch restores use a fresh identity. Without a JSON body, this is Fuseki's N-Quads file alias. The licence policy can refuse the backup with `403 license-policy-refused`.")
            .param("branch")
            .see("backup-routes")
            .body(false, "", json!({ "application/json": { "schema": sref("BackupRequest") } }))
            .errors(&[400, 409])),
    );
    p.add(
        op(
            GET,
            "/$/backups/{ds}/{repo}/{backup}",
            "getBackup",
            tag,
            "Get a backup",
        )
        .param("branch")
        .see("backup-routes")
        .json("200", "The backup.", "Backup"),
    );
    p.add(
        op(
            DELETE,
            "/$/backups/{ds}/{repo}/{backup}",
            "deleteBackup",
            tag,
            "Delete a backup",
        )
        .doc("Deletes the manifest. Its blobs go at the next GC.")
        .param("branch")
        .see("backup-routes")
        .no_content("Deleted.")
        .errors(&[409]),
    );
    p.add(
        op(
            POST,
            "/$/backups/{ds}/{repo}/{backup}/restore",
            "restoreBackup",
            tag,
            "Restore a backup",
        )
        .doc("Needs `admin` on the target too.")
        .param("branch")
        .see("restore")
        .json_body(true, "RestoreRequest")
        .task()
        .errors(&[400, 409]),
    );
    p.add(
        op(
            POST,
            "/$/backups/{ds}/{repo}/{backup}/verify",
            "verifyBackup",
            tag,
            "Verify a backup",
        )
        .param("branch")
        .see("backup-routes")
        .body(
            false,
            "",
            json!({ "application/json": { "schema": sref("VerifyRequest") } }),
        )
        .task(),
    );

    let tag = "Backup policies";
    p.add(
        op(
            GET,
            "/$/backup-policies",
            "listPolicies",
            tag,
            "List backup policies",
        )
        .see("lifecycle-policies")
        .json("200", "The policies.", "PolicyList"),
    );
    p.add(
        op(
            POST,
            "/$/backup-policies",
            "createPolicy",
            tag,
            "Create a backup policy",
        )
        .see("lifecycle-policies")
        .json_body(true, "PolicyConfig")
        .json("201", "Created.", "Policy")
        .errors(&[400, 409]),
    );
    p.add(
        op(
            POST,
            "/$/backup-policies/preview",
            "previewSchedule",
            tag,
            "Preview a schedule",
        )
        .see("backup-routes")
        .json_body(true, "SchedulePreviewRequest")
        .json("200", "The next runs.", "SchedulePreview")
        .errors(&[400]),
    );
    p.add(
        op(
            GET,
            "/$/backup-policies/{policy}",
            "getPolicy",
            tag,
            "Get a backup policy",
        )
        .see("lifecycle-policies")
        .json("200", "The policy.", "Policy"),
    );
    p.add(
        op(
            PUT,
            "/$/backup-policies/{policy}",
            "updatePolicy",
            tag,
            "Change a backup policy",
        )
        .see("lifecycle-policies")
        .json_body(true, "PolicyConfig")
        .json("200", "The policy.", "Policy")
        .errors(&[400, 409]),
    );
    p.add(
        op(
            DELETE,
            "/$/backup-policies/{policy}",
            "deletePolicy",
            tag,
            "Delete a backup policy",
        )
        .see("lifecycle-policies")
        .no_content("Deleted.")
        .errors(&[409]),
    );
    p.add(
        op(
            POST,
            "/$/backup-policies/{policy}/run",
            "runPolicy",
            tag,
            "Run a backup policy now",
        )
        .see("backup-routes")
        .task()
        .errors(&[409]),
    );
    p.add(
        op(
            POST,
            "/$/backup-policies/{policy}/retention",
            "applyRetention",
            tag,
            "Apply a policy's retention now",
        )
        .see("backup-routes")
        .query("dryRun", boolean(), "Delete nothing.")
        .json("200", "What was deleted and kept.", "RetentionResult"),
    );
    p.add(
        op(
            GET,
            "/$/backup-policies/{policy}/runs",
            "listPolicyRuns",
            tag,
            "List a policy's runs",
        )
        .see("backup-routes")
        .query(
            "limit",
            json!({ "type": "integer", "minimum": 1, "maximum": 1000, "default": 50 }),
            "The most runs.",
        )
        .json("200", "The runs, newest first.", "PolicyRuns"),
    );
}

fn auth(p: &mut Paths) {
    let tag = "Authentication";
    p.add(
        op(GET, "/$/auth/config", "authConfig", tag, "How to sign in")
            .doc("The sign-in methods of the UI and the CLI, or `{enabled: false}`.")
            .see("whoami")
            .json("200", "The configuration.", "AuthConfig"),
    );
    p.add(
        op(POST, "/$/auth/login", "login", tag, "Sign in to the web UI")
            .doc("Sets the session cookie. A token login needs `session.token_login`.")
            .see("web-ui-sign-in-and-sessions")
            .json_body(true, "LoginRequest")
            .resp_h(
                "204",
                "Signed in.",
                None,
                json!({ "Set-Cookie": { "description": "The session cookie.", "schema": { "type": "string" } } }),
            )
            .errors(&[400, 401, 403, 429, 503]),
    );
    p.add(
        op(POST, "/$/auth/logout", "logout", tag, "Sign out")
            .doc("Ends the session. `redirect` is the provider's or proxy's logout URL, if any.")
            .see("web-ui-sign-in-and-sessions")
            .json("200", "Signed out.", "Logout"),
    );
    p.add(
        op(
            GET,
            "/$/auth/oidc/login",
            "oidcLogin",
            tag,
            "Start an OIDC sign-in",
        )
        .doc("Redirects to the identity provider (authorization code flow with PKCE).")
        .see("web-ui-sign-in-and-sessions")
        .query("return_to", s(), "The UI path to return to.")
        .resp("302", "To the provider.", None),
    );
    p.add(
        op(GET, "/$/auth/oidc/callback", "oidcCallback", tag, "The OIDC redirect URI")
            .doc("Redeems the code, checks the ID token and admission, and redirects to `return_to` with a session cookie.")
            .see("web-ui-sign-in-and-sessions")
            .query("code", s(), "The authorization code.")
            .query("state", s(), "The login's state.")
            .resp("303", "Signed in, or to the login page with an error.", None),
    );
    p.add(
        op(
            POST,
            "/$/auth/oidc/backchannel-logout",
            "oidcBackchannelLogout",
            tag,
            "OIDC back-channel logout",
        )
        .doc(
            "OpenID Connect Back-Channel Logout 1.0: the provider ends sessions by `sid` or `sub`.",
        )
        .see("web-ui-sign-in-and-sessions")
        .body(
            true,
            "The logout token.",
            json!({ "application/x-www-form-urlencoded": { "schema": {
                    "type": "object", "required": ["logout_token"],
                    "properties": { "logout_token": { "type": "string" } },
                } } }),
        )
        .resp("200", "Done.", None)
        .json("400", "An invalid token.", "OAuthError"),
    );
    let tag = "Tokens";
    p.add(
        op(GET, "/$/auth/tokens", "listTokens", tag, "List API tokens")
            .doc("The caller's own tokens. `all=true` (server-admin) adds everyone's and the static ones.")
            .see("api-tokens")
            .query("all", boolean(), "Everyone's tokens.")
            .json("200", "The tokens.", "TokenList"),
    );
    p.add(
        op(POST, "/$/auth/tokens", "createToken", tag, "Mint an API token")
            .doc("By default a token gets all of the minter's access and the default lifetime. The secret appears only in this response.")
            .see("api-tokens")
            .json_body(false, "TokenRequest")
            .json("201", "Minted.", "TokenCreated")
            .errors(&[400, 409, 503]),
    );
    p.add(
        op(
            DELETE,
            "/$/auth/tokens",
            "revokeOwnerTokens",
            tag,
            "Revoke every token of an owner",
        )
        .see("api-tokens")
        .query_req("owner", s(), "The owner, such as `oidc:alice@example.org`.")
        .json("200", "How many were revoked.", "Revoked"),
    );
    p.add(
        op(
            DELETE,
            "/$/auth/tokens/{id}",
            "revokeToken",
            tag,
            "Revoke a token",
        )
        .doc("`self` names the token in use. Tokens minted by it die with it.")
        .see("api-tokens")
        .no_content("Revoked."),
    );
    let tag = "Authentication";
    p.add(
        op(
            POST,
            "/$/auth/device",
            "deviceAuthorization",
            tag,
            "Start a device login",
        )
        .doc("RFC 8628 device authorization for `sparkles auth login --device`.")
        .see("cli-logins")
        .json("200", "The codes.", "DeviceAuthorization")
        .errors(&[429, 503]),
    );
    p.add(
        op(
            GET,
            "/$/auth/device/{user_code}",
            "getDeviceLogin",
            tag,
            "Look up a device login",
        )
        .see("cli-logins")
        .json_inline("200", "The pending login.", json!({ "type": "object" }))
        .errors(&[429]),
    );
    p.add(
        op(POST, "/$/auth/device/{user_code}/approve", "approveDeviceLogin", tag, "Approve a device login")
            .doc("Mints the CLI's token. The body may narrow its scope, as for `POST /$/auth/tokens`.")
            .see("cli-logins")
            .json_body(false, "TokenRequest")
            .json_inline(
                "200",
                "Approved.",
                json!({ "type": "object", "properties": { "approved": { "const": true }, "tokenId": { "type": "string" } } }),
            )
            .errors(&[400, 429]),
    );
    p.add(
        op(
            POST,
            "/$/auth/device/{user_code}/deny",
            "denyDeviceLogin",
            tag,
            "Deny a device login",
        )
        .see("cli-logins")
        .json_inline(
            "200",
            "Denied.",
            json!({ "type": "object", "properties": { "denied": { "const": true } } }),
        )
        .errors(&[429]),
    );
    p.add(
        op(
            POST,
            "/$/auth/cli/authorize",
            "authorizeCli",
            tag,
            "Approve a browser CLI login",
        )
        .doc("Mints the CLI's token and issues the one-time code the browser hands to the CLI's loopback listener. The body may narrow the token's scope, as for `POST /$/auth/tokens`.")
        .see("cli-logins")
        .body(
            true,
            "The CLI's listener and PKCE challenge.",
            json!({ "application/json": { "schema": {
                "allOf": [
                    sref("TokenRequest"),
                    {
                        "type": "object",
                        "required": ["port", "state", "code_challenge"],
                        "properties": {
                            "port": { "type": "integer", "minimum": 1024, "maximum": 65535 },
                            "state": { "type": "string", "maxLength": 256 },
                            "code_challenge": { "type": "string", "description": "The S256 challenge, 43 base64url characters." },
                            "label": { "type": "string" },
                            "hostname": { "type": "string" },
                        },
                    },
                ],
            } } }),
        )
        .json_inline(
            "200",
            "Where to send the browser.",
            json!({ "type": "object", "properties": { "redirect": { "type": "string" } } }),
        )
        .errors(&[400]),
    );
    p.add(
        op(POST, "/$/auth/token", "tokenGrant", tag, "Redeem a CLI login")
            .doc("The token endpoint of the CLI logins: a device code grant or an authorization code grant with PKCE.")
            .see("cli-logins")
            .body(
                true,
                "The grant.",
                json!({
                    "application/x-www-form-urlencoded": { "schema": sref("TokenGrant") },
                    "application/json": { "schema": sref("TokenGrant") },
                }),
            )
            .json("200", "The token.", "TokenGrantResponse")
            .json("400", "Pending, slowed down, denied, expired or invalid.", "OAuthError")
            .errors(&[429]),
    );
}

fn protocol(p: &mut Paths) {
    // the dataset URL: query, update or Graph Store, by the request
    p.add(
        query_get("/{ds}", "datasetGet")
            .doc("A query with `query=`, an update with `update=` is refused (`405`), and any other GET reads the whole dataset or a graph with the Graph Store Protocol (`graph`, `default`). The Graph Store response can carry `Sparkles-License-Warning` or refuse under the licence policy.")
            .params(&["gspGraph", "gspDefault", "licensePolicy"])
            .errors(&[403, 405]),
    );
    p.add(
        op(
            HEAD,
            "/{ds}",
            "datasetHead",
            "Graph Store",
            "Read the dataset's headers",
        )
        .see("per-dataset-sparql-protocol-fuseki-compatible")
        .params(&[
            "gspGraph",
            "gspDefault",
            "at",
            "ifNoneMatch",
            "licensePolicy",
        ])
        .resp_h(
            "200",
            "The headers of the read.",
            None,
            json!({"Sparkles-License-Warning": license_warning()}),
        )
        .resp_h(
            "304",
            "Not modified.",
            None,
            json!({"Sparkles-License-Warning": license_warning()}),
        )
        .errors(&[403]),
    );
    let mut post_body = Map::new();
    post_body.insert("application/sparql-query".into(), text());
    post_body.insert("application/sparql-update".into(), text());
    post_body.insert(
        "application/x-www-form-urlencoded".into(),
        json!({ "schema": { "anyOf": [query_form(), update_form()] } }),
    );
    if let J::Object(m) = rdf_in() {
        post_body.extend(m);
    }
    post_body.insert("application/rdf-patch".into(), text());
    post_body.insert("application/rdf-patch+thrift".into(), binary());
    let o = op(POST, "/{ds}", "datasetPost", "SPARQL", "Query, update or add data")
        .doc("A query (`application/sparql-query`, or a form with `query`), an update (`application/sparql-update`, or a form with `update`), an RDF Patch (`application/rdf-patch` or `application/rdf-patch+thrift`, as `/{ds}/patch`), or else a Graph Store POST of the RDF body. A form with neither is refused.")
        .see("per-dataset-sparql-protocol-fuseki-compatible")
        .params(&["gspGraph", "gspDefault"])
        .body(true, "A query, an update or RDF data.", J::Object(post_body));
    let mut o = query_params(write_params(o));
    // This endpoint accepts queries and writes. Its single profile parameter names
    // either query I/O profiling or the preview's reasoning program.
    o.params
        .retain(|parameter| parameter != &super::param_ref("profile"));
    p.add(
        o.resp_h(
            "200",
            "The results, the update's statistics or the write's count.",
            Some({
                let mut m = match query_results() {
                    J::Object(m) => m,
                    _ => unreachable!(),
                };
                m.insert(
                    "application/json".into(),
                    json!({ "schema": { "anyOf": [sref("UpdateResult"), sref("WriteCount"), sref("PatchResult"), sref("Receipt"), sref("DryRunReport")] } }),
                );
                J::Object(m)
            }),
            commit_headers(),
        )
        .resp("201", "A graph was created.", None)
        .errors(&[400, 408, 412, 413, 415, 422, 503, 507]),
    );
    for (m, id, summary) in [
        (PUT, "datasetPut", "Replace a graph or the dataset"),
        (DELETE, "datasetDelete", "Delete a graph"),
    ] {
        let mut o = op(m.clone(), "/{ds}", id, "Graph Store", summary)
            .doc("The Graph Store Protocol on the dataset URL.")
            .see("per-dataset-sparql-protocol-fuseki-compatible")
            .params(&["gspGraph", "gspDefault", "ifMatch", "ifNoneMatch"]);
        if m == PUT {
            o = o.body_ref("RdfData");
        }
        let o = write_ok(o, "200")
            .resp("201", "Created.", None)
            .resp("204", "Deleted.", None);
        p.add(write_errors(write_params(o)));
    }
    p.add(query_get("/{ds}/sparql", "sparqlQueryGet"));
    p.add(query_post("/{ds}/sparql", "sparqlQueryPost"));
    p.add(query_get("/{ds}/query", "queryGet"));
    p.add(query_post("/{ds}/query", "queryPost"));
    let o = op(POST, "/{ds}/update", "update", "SPARQL", "Run a SPARQL update")
        .doc("The SPARQL 1.1 Update protocol, with an `application/sparql-update` body or a form. `using-graph-uri` and `using-named-graph-uri` are the `USING` and `USING NAMED` of every operation.")
        .see("per-dataset-sparql-protocol-fuseki-compatible")
        .query("using-graph-uri", json!({ "type": "array", "items": { "type": "string" } }), "`USING` graphs.")
        .query("using-named-graph-uri", json!({ "type": "array", "items": { "type": "string" } }), "`USING NAMED` graphs.")
        .params(&["memoryMb", "maxRows", "maxRowsProduced", "aggregateErrors"])
        .body(
            true,
            "The update.",
            json!({
                "application/sparql-update": { "schema": { "type": "string" } },
                "application/x-www-form-urlencoded": { "schema": update_form() },
            }),
        );
    p.add(
        write_params(o)
            .resp_h(
                "200",
                "The update's statistics, with a receipt or a dry run's report when asked.",
                Some(json!({
                    "application/json": { "schema": { "anyOf": [sref("UpdateResult"), sref("Receipt"), sref("DryRunReport")] } },
                    "application/x-sparkles+json": { "schema": sref("UpdateResult") },
                    "application/rdf-patch": text(),
                })),
                commit_headers(),
            )
            .errors(&[400, 405, 408, 412, 413, 415, 422, 503, 507]),
    );
    graph_store(
        p,
        "/{ds}/data",
        "gsp",
        &[GET, HEAD, PUT, POST, DELETE],
        false,
    );
    graph_store(p, "/{ds}/get", "gspRead", &[GET, HEAD], false);
    let o = op(POST, "/{ds}/upload", "upload", "Graph Store", "Upload files")
        .doc("A multipart upload of RDF files, CSV or TSV tables mapped to triples, and the files an R2RML, RML or YARRRML mapping reads, in one commit. The format comes from each file name or content type. A plain `text/csv` or `text/tab-separated-values` body is one table. A mapping file source without its part is `400` with code `mapping-source-missing`.")
        .see("csv-and-tsv-uploads")
        .query("graph", s(), "The target graph.")
        .query("base", s(), "The default mapping's namespace for tables.")
        .query("key", s(), "The column that names each row in the default mapping.")
        .query("mapping", s(), "A stored mapping to use instead of a `mapping` part.")
        .query("mappingVersion", int(), "The stored mapping's version (the latest by default).")
        .query("mappingKind", str_enum(&["rml", "yarrrml", "csvw", "template"]), "The kind of the `mapping` part when its content does not tell.")
        .query("csvwMode", str_enum(&["minimal", "standard"]), "A CSVW mapping: standard mode adds the table group, table and row descriptions.")
        .query("csvwCheck", str_enum(&["keys", "none"]), "A CSVW mapping: check primary and foreign keys (the default in standard mode).")
        .query("lookup", boolean(), "A CONSTRUCT template: read the dataset's head while mapping. The report gives `lookupCommit`, and `If-Match` makes the commit fail when the head moved.")
        .param("ifMatch")
        .body(
            true,
            "The files.",
            json!({
                "multipart/form-data": { "schema": {
                    "type": "object",
                    "additionalProperties": true,
                    "properties": {
                        "file": { "type": "array", "items": { "type": "string", "contentMediaType": "application/octet-stream" } },
                        "graph": { "type": "string" },
                        "mapping": { "type": "string", "description": "CSVW metadata, an R2RML, RML or YARRRML mapping, or a CONSTRUCT template. The file parts its sources name are read by it." },
                        "template": { "type": "string", "description": "A SPARQL CONSTRUCT template for tables." },
                    },
                } },
                "text/csv": text(),
                "text/tab-separated-values": text(),
            }),
        );
    p.add(write_errors(write_params(write_ok(o, "200"))));
    for (m, id) in [(POST, "patchPost"), (PATCH, "patch")] {
        let o = op(m, "/{ds}/patch", id, "Graph Store", "Apply an RDF Patch")
            .doc("Applies an RDF Patch as one write transaction, as Fuseki's `patch` operation does. The text form is `application/rdf-patch`, which a missing content type or `application/x-www-form-urlencoded` also means, and the binary form is `application/rdf-patch+thrift`. `TX`, `TC` and `Z` are markers, and `TA` aborts the whole patch with `200` and `aborted: true`. `PA` and `PD` change the dataset's prefixes. A `prev` header that names a commit of this dataset applies the patch only when that commit is the head, and is `412` otherwise. The body is limited by `--max-upload-mb`. A patch that changes data makes one commit of kind `patch`. The other methods are `405`.")
            .see("applying-rdf-patch")
            .query("expect", s(), "Strict authoring precondition urn:uuid:UUID#commit:N. Both source UUID and head must match under the writer lock or the response is 412. Unlike a foreign body prev, a foreign expectation is never ignored.")
            .body(
                true,
                "The patch.",
                json!({
                    "application/rdf-patch": text(),
                    "application/rdf-patch+thrift": binary(),
                }),
            );
        p.add(
            write_params(o)
                .resp_h(
                    "200",
                    "What the patch did, with a receipt or a dry run's report when asked.",
                    Some(json!({
                        "application/json": { "schema": { "anyOf": [sref("PatchResult"), sref("DryRunReport")] } },
                        "application/x-sparkles+json": { "schema": sref("PatchResult") },
                    })),
                    commit_headers(),
                )
                .errors(&[400, 403, 405, 408, 412, 413, 415, 422, 503, 507]),
        );
    }
    for (m, id) in [(GET, "explainGet"), (POST, "explainPost")] {
        let mut o = op(m.clone(), "/{ds}/explain", id, "SPARQL", "Explain a query")
            .doc("The algebra and the plan, without running the query.")
            .see("explain")
            .params(&["at", "reasoning", "nocache"]);
        o = if m == GET {
            o.query_req("query", s(), "The query.")
        } else {
            o.body_ref("SparqlQuery")
        };
        p.add(o.json("200", "The plan.", "Explain").errors(&[400]));
    }
    let mut shapes = Map::new();
    media(&RDF[..6], &mut shapes);
    shapes.insert("text/shaclc".into(), text());
    shapes.insert("application/x-www-form-urlencoded".into(), text());
    let mut report = Map::new();
    media(&RDF[..6], &mut report);
    report.insert(
        "application/json".into(),
        json!({ "schema": { "type": "object" } }),
    );
    p.add(
        op(POST, "/{ds}/shacl", "shacl", "Validation", "Validate with SHACL")
            .doc("Validates a data graph of the dataset against the shapes graph in the body, as Fuseki's `/{ds}/shacl` does. The report answers `200` whether or not the data conforms. With `shapes=guard` or `shapes=<graph IRI>` the shapes come from the write-time guard or from a graph of the dataset, and the body is empty or a form of further parameters. A named source with any other body is a `400`.")
            .see("shacl-validation")
            .param("graphSel")
            .query("target", json!({ "type": "array", "items": { "type": "string" }, "maxItems": 1000 }), "Validate these nodes against the shapes whose targets select them. Each is an IRI, a prefixed name or a blank node label, and the parameter may repeat up to 1,000 times.")
            .query("shapes", s(), "`guard` for the write-time guard's shapes on its data graph, or the IRI of a shapes graph of the dataset.")
            .query("storedBlankNodes", boolean(), "For an inline RDF draft, resolve existing stored blank-node labels at the selected revision. New labels remain local. The default keeps all inline blank nodes local. Does not combine with shapes= or SHACLC, and does not bind $shapesGraph for the inline draft.")
            .params(&["reasoning", "timeout", "at", "format"])
            .body(false, "The shapes graph, or with `shapes` an empty body or a form of parameters.", J::Object(shapes))
            .resp("200", "The validation report.", Some(J::Object(report)))
            .errors(&[400, 408, 507]),
    );
    p.add(
        op(POST, "/{ds}/shex", "shex", "Validation", "Validate with ShEx")
            .doc("Validates nodes against a ShEx 2.1 schema: the schema as the body with the shape map in the query, or a JSON envelope with both.")
            .see("shex-validation")
            .query("map", s(), "A compact shape map.")
            .query("node", s(), "A node to validate, with `shape`.")
            .query("shape", s(), "A shape label; `START` by default.")
            .query("schema-format", json!({ "type": "string", "enum": ["shexc", "shexj", "shexr"] }), "The schema's syntax when the media type does not say.")
            .query("base", s(), "The base IRI of the schema.")
            .query("schema", json!({ "type": "string", "enum": ["guard"] }), "`guard` validates against the write-time guard's schema on its data graph. The body is then empty or a form of parameters, and the shape map names up to 1,000 nodes, where `START` takes the shapes the guard's shape map gives each node.")
            .params(&["graphSel", "reasoning", "timeout", "at", "format"])
            .body(
                false,
                "The schema, or a JSON envelope, or with `schema=guard` an empty body or a form of parameters.",
                json!({
                    "text/shex": text(),
                    "application/shex+json": { "schema": { "type": "object" } },
                    "application/json": { "schema": { "anyOf": [sref("ShexRequest"), { "type": "object", "description": "A ShExJ schema." }] } },
                    "text/turtle": text(),
                    "application/x-www-form-urlencoded": text(),
                }),
            )
            .resp(
                "200",
                "The result.",
                Some(json!({
                    "application/json": { "schema": { "anyOf": [sref("ShexReport"), sref("ShexResultMap")] } },
                    "text/plain": text(),
                })),
            )
            .errors(&[400, 408, 501, 507]),
    );
    p.add(
        op(GET, "/{ds}/prefixes", "getPrefixes", "Datasets", "Read prefixes")
            .doc("Fuseki's prefixes service on the stored prefixes, the runtime layer of the `prefixes` settings kind: `prefix=p` returns one binding (`404` if unbound), `uri=u` the prefixes of an IRI, and neither all of them. Declared and well-known prefixes are at `/$/prefixes/{ds}`.")
            .see("datasets-admin")
            .query("prefix", s(), "A prefix name.")
            .query("uri", s(), "A namespace IRI.")
            .json_inline(
                "200",
                "The binding or bindings.",
                json!({ "anyOf": [sref("PrefixBinding"), sref("Prefixes"), { "type": "object" }] }),
            ),
    );
    for (m, id) in [(POST, "addPrefix"), (PUT, "putPrefix")] {
        p.add(
            op(m, "/{ds}/prefixes", id, "Datasets", "Bind a prefix")
                .doc("Binds `prefix` to `uri`, given in the query, a form or a JSON body, in the runtime layer of the `prefixes` settings kind, and clears a removal of the name. A name the settings file locks is a `409` with `locked-by-config`.")
                .see("datasets-admin")
                .query("prefix", s(), "The prefix name.")
                .query("uri", s(), "The namespace IRI.")
                .body(
                    false,
                    "The binding.",
                    json!({
                        "application/json": { "schema": sref("PrefixBinding") },
                        "application/x-www-form-urlencoded": { "schema": sref("PrefixBinding") },
                    }),
                )
                .json("200", "The binding.", "PrefixBinding")
                .errors(&[400, 409]),
        );
    }
    p.add(
        op(
            DELETE,
            "/{ds}/prefixes",
            "deletePrefix",
            "Datasets",
            "Remove a prefix",
        )
        .doc("Removes a stored binding. For a name the settings file declares, it also stores a removal, so the declared prefix stops applying until a settings reset. A locked name is a `409` with `locked-by-config`, and a name neither stored nor declared is a `404`.")
        .see("datasets-admin")
        .query_req("prefix", s(), "The prefix name.")
        .no_content("Removed.")
        .errors(&[404, 409]),
    );
    graph_store(
        p,
        "/{ds}/{*graph}",
        "directGraph",
        &[GET, HEAD, PUT, POST, DELETE],
        true,
    );
}

fn openapi(p: &mut Paths) {
    p.add(
        op(
            GET,
            "/$/openapi.json",
            "openapiJson",
            "OpenAPI",
            "This description as JSON",
        )
        .see("openapi-description")
        .param("ifNoneMatch")
        .resp(
            "200",
            "The OpenAPI 3.1 document.",
            Some(json!({ "application/json": { "schema": { "type": "object" } } })),
        )
        .resp("304", "Not modified.", None),
    );
    p.add(
        op(
            GET,
            "/$/openapi.yaml",
            "openapiYaml",
            "OpenAPI",
            "This description as YAML",
        )
        .see("openapi-description")
        .param("ifNoneMatch")
        .resp(
            "200",
            "The OpenAPI 3.1 document.",
            Some(json!({ "application/yaml": text() })),
        )
        .resp("304", "Not modified.", None),
    );
}

/// The facts of a projection, as `POST /$/vector/{ds}/{name}/projection` answers them.
fn projection_summary() -> J {
    json!({
        "type": "object",
        "required": ["index", "method", "commit", "stale", "entities", "bounds"],
        "properties": {
            "index": { "type": "string" },
            "method": { "type": "string", "enum": ["pca", "neighbours"] },
            "commit": { "type": "integer" },
            "generation": { "type": "string" },
            "stale": { "type": "boolean" },
            "vectors": { "type": "integer" },
            "dimension": { "type": "integer" },
            "entities": { "type": "integer" },
            "bounds": { "type": "array", "items": { "type": "number" } },
            "explained": { "type": "array", "items": { "type": "number" } },
            "builtMs": { "type": "number" },
            "bytes": { "type": "integer" }
        }
    })
}

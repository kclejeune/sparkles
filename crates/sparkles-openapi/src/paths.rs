//! The operations of every API route of `auth::ROUTES`, in the table's order.

mod admin;
mod assist;
mod catalog;
mod history;
mod ontology;

use super::{Op, Paths, op, sref};
use crate::builders::*;
use http::Method;

pub(super) const GET: Method = Method::GET;
pub(super) const HEAD: Method = Method::HEAD;
pub(super) const POST: Method = Method::POST;
pub(super) const PUT: Method = Method::PUT;
pub(super) const DELETE: Method = Method::DELETE;
pub(super) const PATCH: Method = Method::PATCH;

/// RDF syntaxes the server reads and writes, with whether they are binary.
pub(super) const RDF: &[(&str, bool)] = &[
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

pub(super) fn text() -> J {
    props! { "schema": string() }
}

pub(super) fn binary() -> J {
    props! { "schema": string().extra("contentMediaType", "application/octet-stream") }
}

pub(super) fn media(list: &[(&str, bool)], map: &mut Map<String, J>) {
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
pub(super) fn query_results() -> J {
    let mut m = Map::new();
    m.insert(
        "application/sparql-results+json".into(),
        props! { "schema": sref("SparqlResults") },
    );
    m.insert(
        "application/x-sparkles+json".into(),
        props! { "schema": sref("SparklesResult") },
    );
    media(RESULTS, &mut m);
    media(RDF, &mut m);
    J::Object(m)
}

pub(super) fn commit_headers() -> J {
    headers! {
        "Sparkles-Commit": hdr("The commit a read saw, or a write produced.", int()),
        "Sparkles-Dataset-Id" => "The dataset id.",
        "Sparkles-Branch" => "The branch, when it is not `main`.",
        "Sparkles-Branch-Id" => "The branch's id, when it is not `main`.",
    }
}

/// The receipt of a read whose format has no member for it.
pub(super) fn read_receipt_header() -> J {
    hdr_str(
        "A `ReadReceiptV1` as JSON in ASCII, when the request has `receipt=true` and the format is not Sparkles JSON. It is left out of a streamed answer that a row limit or a failed `SERVICE SILENT` call could still change.",
    )
}

/// The request header that asks a query to report its operators while it runs.
pub(super) fn progress_header(o: Op) -> Op {
    o.header(
        "Sparkles-Progress",
        boolean(),
        "`true` makes the query report its operators while it runs, at `GET /api/v1/server/queries/{id}` under the `X-Request-Id` of the request. Any value but `true` and `false` answers `400`, and so does `true` with `provenance`.",
    )
}

/// The parameters of a SPARQL query beyond `query`.
fn query_params(o: Op) -> Op {
    progress_header(o).q_bool("rdfs", "Set false to omit RDFS on read, including DESCRIBE results.").q_str("provenance","Use why for witness sets on an unordered incremental SELECT over stored data in SPARQL JSON.").params(&[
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
        "receipt",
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
        "jsonld",
        "jsonldContext",
        "jsonldFrame",
        "aggregateErrors",
        "minCommit",
        "minCommitWait",
        "sparklesMinCommit",
        "sparklesMinCommitWait",
        "sparklesDatasetId",
    ])
    .q_str(
        "force-accept",
        "Label the response `text/plain` so a browser shows it.",
    )
}

/// A query's success and error responses.
fn query_responses(o: Op) -> Op {
    o.resp_ref("200", "QueryResults")
        .errors(&[400, 408, 410, 413, 501, 503, 507])
}

fn query_form() -> J {
    open_schema! {
        *"query": string(),
        "default-graph-uri": strings(),
        "named-graph-uri": strings(),
    }
    .desc("The query and, optionally, any query-string parameter of the operation.")
}

fn write_source(o: Op) -> Op {
    o.header(
        "Sparkles-Write-Source",
        string().min_len(1).max_len(128).pattern("^[A-Za-z0-9._:-]+$"),
        "For SPARQL updates, send one source identifier per request. A malformed or repeated header returns 400. Only one write per branch, principal and source may be active at a time.",
    )
    .resp_h(
        "503",
        "Service unavailable. A busy source or full feed returns code `write-backpressure` with `Retry-After: 1`. Other service and memory refusals can also return 503.",
        Some(serde_json::json!({"application/json": {
            "schema": sref("Error"),
            "example": {
                "code": "write-backpressure",
                "error": "another write from this source is active or the observation feed is full"
            }
        }})),
        headers! { "Retry-After": hdr("Seconds to wait before retrying.", int()) },
    )
}

fn update_form() -> J {
    open_schema! {
        *"update": string(),
        "using-graph-uri": strings(),
        "using-named-graph-uri": strings(),
    }
    .desc("The update and, optionally, any query-string parameter of the operation.")
}

/// Refusal bodies of the explicit SPARQL Update operation.
fn update_refusal(outcome: &str, ordinary: impl IntoIterator<Item = J>) -> J {
    let preview = all_of([
        sref("DryRunReport"),
        obj_schema! { *"outcome": str_const(outcome) },
    ]);
    // Keep the error requirement in an intersection in generated clients.
    all_of([
        obj_schema! { *"error": string() },
        any_of(ordinary.into_iter().chain([preview])),
    ])
}

/// GET of a query endpoint: the query in `query=`, or the service description.
fn query_get(route: &'static str, id: &str) -> Op {
    let o = op(GET, route, id, "SPARQL", "Run a SPARQL query (GET)")
        .doc("The SPARQL 1.1 Query protocol with `query=`. Without `query`, a request that accepts RDF gets the dataset's SPARQL 1.1 Service Description. HEAD works the same way.")
        .see("per-dataset-sparql-protocol-fuseki-compatible")
        .q_str("query", "The query. Leave it out for the service description.");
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
pub(super) fn write_params(o: Op) -> Op {
    analysis_params(
        o.params(&[
            "branch",
            "timeout",
            "dryRun",
            "changes",
            "receipt",
            "validate",
            "commitMessage",
            "dryRunHeader",
        ])
        .q_int("validationLimit", "The most validation results reported when a write is rejected.")
        .q_bool("entailments", "Include complete candidate entailment changes in a JSON dry run. Requires dryRun=true."),
    )
}

/// Program and memory controls shared by read-only entailment analyses.
pub(super) fn analysis_params(o: Op) -> Op {
    o.q_str(
        "profile",
        "The shared reasoning profile. Omit it to use the recorded program.",
    )
    .q_str("rules", "Jena rule text for the rules profile.")
    .q_str(
        "inputs",
        "JSON AnalysisInputs with dataGraphs, ontologyGraphs, imports and locationMapping.",
    )
    .q_str("vocabularies", "A JSON array of built-in vocabulary names.")
    .q_bool(
        "geoDefaultGeometry",
        "Include GeoSPARQL default geometry inference.",
    )
    .q_int(
        "maxMemory",
        "The analysis memory allowance in bytes, capped at the server budget.",
    )
    .q_int(
        "maxInferred",
        "The most inferred triples, capped at the server reasoning limit.",
    )
    .q_int("threads", "HTTP uses the server reasoning pool.")
}

fn bulk_params(o: Op) -> Op {
    let mut o = write_params(o);
    o.params
        .retain(|p| p["$ref"] != "#/components/parameters/dryRun");
    o.query("dryRun", one_of([boolean(), string_enum(&["estimate"])]),
        "Preview a write or estimate its size from Content-Length. An estimate returns estimatedQuads, estimatedBuildQuads, estimatedDiskBytes, estimatedMillis and bulk. An oversized bulk preview returns 413 preview-too-large.")
        .resp("411", "An estimate needs the request size.", None).errors(&[413])
}

/// The answer of a Graph Store write or an upload.
fn write_ok(o: Op, status: &str) -> Op {
    o.resp_ref(status, "WriteDone")
}

pub(super) fn license_warning() -> J {
    hdr(
        "Present under the warn policy when the exported data could not be cleared for redistribution.",
        string_enum(&["license-policy-warning"]),
    )
}

pub(super) fn license_task(o: Op) -> Op {
    o.json_h(
        "202",
        "The task was started. Follow it at `/api/v1/server/tasks/{id}`.",
        "Task",
        headers! {
            "Location" => "Where to follow the result.",
            "Sparkles-License-Warning": license_warning(),
        },
    )
    .errors(&[403])
}

/// The shared responses of `components.responses`.
pub(super) fn shared_responses() -> Map<String, J> {
    let mut m = Map::new();
    let mut query_headers = commit_headers();
    query_headers["Sparkles-Query-Id"] = hdr(
        "ID for inspection and cancellation. Usually X-Request-Id, with a fresh ID for anonymous queries and concurrent reuse in the same scope.",
        string(),
    );
    query_headers["Sparkles-Read-Receipt"] = read_receipt_header();
    m.insert("QueryResults".into(), props! {
        "description": "The results, negotiated with `Accept` or `format`: results for SELECT and ASK, RDF for CONSTRUCT and DESCRIBE.".into(),
        "headers": query_headers,
        "content": query_results(),
    });
    m.insert(
        "GraphRead".into(),
        props! {
            "description": "The graph, or the whole dataset.".into(),
            "headers": headers! {
                "ETag" => "A weak tag naming the commit and the serialization.",
                "Sparkles-Commit": hdr("The commit read.", int()),
                "Sparkles-License-Warning": license_warning(),
                "Sparkles-Read-Receipt": read_receipt_header(),
            },
            "content": rdf(),
        },
    );
    for (name, estimate) in [("WriteDone", true), ("DeleteDone", false)] {
        let mut replies = vec![sref("WriteCount"), sref("Receipt"), sref("DryRunReport")];
        if estimate {
            replies.push(sref("DryRunEstimate"));
        }
        m.insert(name.into(), props! {
            "description": "The write's count, with a receipt when asked, or a dry run's report. A dry run with `Accept: application/rdf-patch` gets the change as RDF Patch.".into(),
            "headers": commit_headers(),
            "content": media_content([
                ("application/json", any_of(replies)),
                ("application/x-sparkles+json", all_of([sref("WriteCount"), sref("Receipt")])),
                ("application/rdf-patch", string()),
            ]),
        });
    }
    m.insert(
        "TaskStarted".into(),
        props! {
            "description": "The task was started. Follow it at `/api/v1/server/tasks/{id}`.".into(),
            "headers": headers! { "Location" => "Where to follow the result." },
            "content": json_media(sref("Task")),
        },
    );
    m
}

/// The shared request bodies of `components.requestBodies`.
pub(super) fn shared_bodies() -> Map<String, J> {
    let mut m = Map::new();
    let mut rdf_and_tables = rdf_in();
    if let Some(obj) = rdf_and_tables.as_object_mut() {
        obj.insert("text/csv".into(), text());
        obj.insert("text/tab-separated-values".into(), text());
    }
    m.insert("RdfData".into(), props! {
        "required": true.into(),
        "description": "RDF data in the syntax its `Content-Type` names. Jena's N3 media types are read as Turtle. A `text/csv` or `text/tab-separated-values` body is a table that `mapping` or `base` maps into the graph.".into(),
        "content": rdf_and_tables,
    });
    m.insert(
        "SparqlQuery".into(),
        props! {
            "required": true.into(),
            "description": "The query, as the body or in a form.".into(),
            "content": media_content([
                ("application/sparql-query", string()),
                ("application/x-www-form-urlencoded", query_form()),
            ]),
        },
    );
    m
}

pub(super) fn write_errors(o: Op) -> Op {
    o.errors(&[400, 408, 412, 413, 415, 422, 503, 507])
}

/// The parameters of a Graph Store write whose body is a CSV or TSV table (F19 §2.3).
fn table_params(o: Op) -> Op {
    o.q_str(
        "mapping",
        "A CSV or TSV body: the stored mapping that maps it.",
    )
    .q_str(
        "base",
        "A CSV or TSV body: the default mapping's namespace.",
    )
    .q_str(
        "key",
        "A CSV or TSV body: the column that names each row in the default mapping.",
    )
    .q_str(
        "source",
        "A CSV or TSV body: the file name the mapping reads it as, when the mapping reads several.",
    )
    .q_enum(
        "csvwErrors",
        &["strict", "warn"],
        "Handle recoverable CSVW errors with warnings and defaults in warn mode.",
    )
    .q_enum(
        "csvwMode",
        &["minimal", "standard"],
        "A CSVW mapping: standard mode adds the table group, table and row descriptions.",
    )
    .q_enum(
        "csvwCheck",
        &["keys", "none"],
        "A CSVW mapping: check primary and foreign keys (the default in standard mode).",
    )
    .q_bool(
        "lookup",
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
        op(m, route, &format!("{prefix}{suffix}"), "Graph Store", summary)
            .doc("Reads a graph, or the whole dataset as N-Quads or TriG when no graph is named. The `ETag` names the commit read. The licence policy can refuse the read with `403 license-policy-refused`.")
            .see("per-dataset-sparql-protocol-fuseki-compatible")
            .pipe(selector)
            .q_bool("rdfs", "Set false to read stored triples without the RDFS closure.")
            .params(&[
                "format",
                "jsonld",
                "jsonldContext",
                "jsonldFrame",
                "at",
                "reasoning",
                "receipt",
                "ifMatch",
                "ifNoneMatch",
                "acceptDatetime",
                "minCommit",
                "minCommitWait",
                "sparklesMinCommit",
                "sparklesMinCommitWait",
                "sparklesDatasetId",
                "licensePolicy",
            ])
            .resp_ref("200", "GraphRead")
            .resp_h("304", "Not modified (`If-None-Match`).", None, headers! {
                "Sparkles-License-Warning": license_warning(),
            })
            .errors(&[400, 403, 410, 412, 507])
    };
    let write_rdf = |m: Method, suffix: &str, summary: &str| {
        op(
            m,
            route,
            &format!("{prefix}{suffix}"),
            "Graph Store",
            summary,
        )
        .see("per-dataset-sparql-protocol-fuseki-compatible")
        .params(&["ifMatch", "ifNoneMatch"])
        .body_ref("RdfData")
        .pipe(table_params)
        .pipe(selector)
        .pipe(|o| write_ok(o, "200"))
        .resp("201", "The graph was created.", None)
        .pipe(bulk_params)
        .pipe(write_errors)
    };
    for m in methods {
        let o = match *m {
            Method::GET => read(GET, "Get", "Read a graph"),
            Method::HEAD => read(HEAD, "Head", "Read a graph's headers"),
            Method::PUT => write_rdf(PUT, "Put", "Replace a graph"),
            Method::POST => write_rdf(POST, "Post", "Add to a graph"),
            Method::DELETE => op(DELETE, route, &format!("{prefix}Delete"), "Graph Store", "Delete a graph")
                .doc("Deletes the graph. With a `text/csv` or `text/tab-separated-values` body and `mapping` or `base`, removes the mapped triples from the graph instead.")
                .see("per-dataset-sparql-protocol-fuseki-compatible")
                .params(&["ifMatch", "ifNoneMatch"])
                .body(false, "A table whose mapped triples are removed.", media_content([
                    ("text/csv", string()),
                    ("text/tab-separated-values", string()),
                ]))
                .pipe(table_params)
                .pipe(selector)
                .resp_ref("200", "DeleteDone")
                .resp("204", "The graph was deleted.", None)
                .pipe(write_params)
                .pipe(write_errors),
            _ => unreachable!(),
        };
        p.add(o);
    }
}

/// An admin route that reads a dataset setting or status (GET), sets it (PUT) and removes
/// it (DELETE).
#[allow(clippy::too_many_arguments)]
pub(super) fn setting(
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
        .ok(&format!("The {noun}."), status),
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
        .json_req(body)
        .ok(&format!("The new {noun}."), status)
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
        delete.ok(&format!("The {noun} after the removal."), status)
    };
    p.add(delete);
}

pub(super) fn add_all(p: &mut Paths) {
    admin::server(p);
    admin::replication(p);
    admin::datasets(p);
    admin::fuseki(p);
    admin::schema(p);
    ontology::ontology(p);
    ontology::forms(p);
    admin::admin(p);
    admin::queries(p);
    admin::mappings(p);
    admin::algorithms(p);
    admin::graphql(p);
    admin::cypher(p);
    history::history(p);
    history::branches(p);
    history::search(p);
    history::settings(p);
    catalog::resources(p);
    history::format_and_mcp(p);
    assist::assist(p);
    history::backups(p);
    history::auth(p);
    protocol(p);
    openapi(p);
}

fn protocol(p: &mut Paths) {
    // the dataset URL: query, update or Graph Store, by the request
    p.add(
        query_get("/{ds}", "datasetGet")
            .doc("A query with `query=`, an update with `update=` is refused (`405`), and any other GET reads the whole dataset or a graph with the Graph Store Protocol (`graph`, `default`). The Graph Store response can carry `Sparkles-License-Warning` or refuse under the licence policy.")
            .params(&["gspGraph", "gspDefault", "licensePolicy"])
            .errors(&[403, 405]),
    );
    let warn_hdr = headers! { "Sparkles-License-Warning": license_warning() };
    let read_hdr = headers! {
        "Sparkles-License-Warning": license_warning(),
        "Sparkles-Read-Receipt": read_receipt_header(),
    };
    p.add(
        op(
            HEAD,
            "/{ds}",
            "datasetHead",
            "Graph Store",
            "Read the dataset's headers",
        )
        .see("per-dataset-sparql-protocol-fuseki-compatible")
        .q_bool(
            "rdfs",
            "Set false to read stored triples without the RDFS closure.",
        )
        .params(&[
            "gspGraph",
            "gspDefault",
            "at",
            "receipt",
            "ifNoneMatch",
            "licensePolicy",
        ])
        .resp_h("200", "The headers of the read.", None, read_hdr)
        .resp_h("304", "Not modified.", None, warn_hdr)
        .errors(&[403]),
    );
    let mut post_body = Map::new();
    post_body.insert("application/sparql-query".into(), text());
    post_body.insert("application/sparql-update".into(), text());
    post_body.insert(
        "application/x-www-form-urlencoded".into(),
        props! { "schema": any_of([query_form(), update_form()]) },
    );
    if let J::Object(m) = rdf_in() {
        post_body.extend(m);
    }
    post_body.insert("application/rdf-patch".into(), text());
    post_body.insert("application/rdf-patch+thrift".into(), binary());
    let o = op(POST, "/{ds}", "datasetPost", "SPARQL", "Query, update or add data")
        .doc("A query (`application/sparql-query`, or a form with `query`), an update (`application/sparql-update`, or a form with `update`), an RDF Patch (`application/rdf-patch` or `application/rdf-patch+thrift`, as `/api/v1/datasets/{ds}/patch`), or else a Graph Store POST of the RDF body. A form with neither is refused.")
        .see("per-dataset-sparql-protocol-fuseki-compatible")
        .params(&["gspGraph", "gspDefault", "ifMatch", "ifNoneMatch"])
        .body(true, "A query, an update or RDF data.", J::Object(post_body));
    let mut o = query_params(bulk_params(o));
    // This endpoint accepts queries and writes. Its single profile parameter names
    // either query I/O profiling or the preview's reasoning program.
    o.params
        .retain(|parameter| parameter != &super::param_ref("profile"));
    p.add(
        o.resp_h(
            "200",
            "The results, the update's statistics or the write's count.",
            Some(query_results().extra(
                "application/json",
                props! { "schema": any_of([sref("UpdateResult"), sref("WriteCount"), sref("PatchResult"), sref("Receipt"), sref("DryRunReport"), sref("DryRunEstimate")]) },
            )),
            commit_headers().extra("Sparkles-Read-Receipt", read_receipt_header()),
        )
        .resp("201", "A graph was created.", None)
        .errors(&[400, 408, 412, 413, 415, 422, 507])
        .pipe(write_source),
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
            o = write_ok(o.body_ref("RdfData"), "200").pipe(bulk_params);
        } else {
            o = o.resp_ref("200", "DeleteDone").pipe(write_params);
        }
        p.add(
            o.resp("201", "Created.", None)
                .resp("204", "Deleted.", None)
                .pipe(write_errors),
        );
    }
    p.add(query_get("/{ds}/sparql", "sparqlQueryGet"));
    p.add(query_post("/{ds}/sparql", "sparqlQueryPost"));
    p.add(query_get("/{ds}/query", "queryGet"));
    p.add(query_post("/{ds}/query", "queryPost"));
    let apply_media = "application/vnd.sparkles.update-apply+json";
    let preview_headers = commit_headers()
        .extra(
            "Accept-Post",
            hdr(
                "The marked preview-only response advertises support for conditional Apply.",
                str_const(apply_media),
            ),
        )
        .extra(
            "Sparkles-Dry-Run",
            hdr(
                "Present and true on a dry-run report.",
                boolean().extra("const", true),
            ),
        )
        .extra(
            "Sparkles-Dry-Run-Outcome",
            hdr(
                "The outcome on a dry-run report.",
                string_enum(&[
                    "commit",
                    "no-change",
                    "precondition-failed",
                    "rejected",
                    "storage-refused",
                ]),
            ),
        );
    let storage_full = all_of([
        sref("Error"),
        obj_schema! { *"code": str_const("storage-full") },
    ]);
    let preview_schema = closed_schema! {
        "graph": string() => "Allow writes only to this stored graph IRI or `default`.",
        "focus": strings() => "Check up to 1,000 SHACL focus nodes on the candidate. A complete report appears under validation.focused when checked.",
        *"previewUpdate": string().min_len(1) => "The complete SPARQL Update, including its prologue. The string must contain non-whitespace text.",
    };
    let apply_schema = closed_schema! {
        "graph": string() => "Allow writes only to this stored graph IRI or `default`.",
        *"applyUpdate": string().min_len(1).pattern(r"\S") => "The complete nonblank SPARQL Update as reviewed.",
        *"datasetId": uuid().pattern("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$") => "The owner UUID from Sparkles-Dataset-Id.",
    };
    p.add(
        op(POST, "/{ds}/update", "update", "SPARQL", "Run a SPARQL update")
            .doc("The SPARQL 1.1 Update protocol, with an `application/sparql-update` body or a form. `using-graph-uri` and `using-named-graph-uri` are the `USING` and `USING NAMED` of every operation. The `application/vnd.sparkles.update-preview+json` representation requires a dry run on this route. Omit `update`, `query` and `previewUpdate` from the URI. A false or invalid explicit dry-run flag is rejected. The `application/vnd.sparkles.update-apply+json` representation requires a single If-Match tag. It rejects If-None-Match, operation selectors, history and dry-run controls with 400. Use receipt=true for the ordinary write receipt.")
            .see("per-dataset-sparql-protocol-fuseki-compatible")
            .query("using-graph-uri", strings(), "`USING` graphs.")
            .query("using-named-graph-uri", strings(), "`USING NAMED` graphs.")
            .params(&["memoryMb", "maxRows", "maxRowsProduced", "aggregateErrors"])
            .hdr_str("If-Match", r#"Required only for conditional Apply. Send one canonical W/"<branchId>:<head>:ttl" tag for the serving branch and reviewed head. Raw and form updates accept any `If-Match` value of a Graph Store write, keep the requested branch name through publication and do not verify the reviewed datasetId."#)
            .param("ifNoneMatch")
            .body(true, "The update.", media_content([
                ("application/sparql-update", string()),
                ("application/vnd.sparkles.update-preview+json", preview_schema),
                (apply_media, apply_schema),
                ("application/x-www-form-urlencoded", update_form()),
            ]))
            .pipe(write_params)
            .resp_h("200", "An ordinary update's statistics or receipt. With the preview-only representation or a dry-run flag, a marked C15 report for a commit or no change, or RDF Patch when preferred by Accept.", Some(media_content([
                ("application/json", any_of([sref("UpdateResult"), sref("Receipt"), sref("DryRunReport")])),
                ("application/x-sparkles+json", all_of([sref("UpdateResult"), sref("Receipt")])),
                ("application/rdf-patch", string()),
                ("text/rdf-patch", string()),
            ]).extra("application/rdf-patch+thrift", binary())), preview_headers.clone())
            .errors(&[400, 401, 403, 404, 405, 408, 409, 413, 415, 429, 501])
            .pipe(write_source)
            .json_inline_h("412", "Apply returns precondition-failed when the reviewed owner, branch or head differs or the selected branch was renamed before publication. A dry run that evaluates a failed precondition returns a marked report.", update_refusal("precondition-failed", [sref("Error")]), preview_headers.clone())
            .resp_h("422", "A write validation rejection or a marked dry-run report with outcome rejected.", Some(media_content([
                ("application/json", update_refusal("rejected", [sref("Error")])),
                ("text/turtle", string()),
            ])), preview_headers.clone())
            .json_inline_h("507", "A budget or storage error or a marked dry-run report with outcome storage-refused.", update_refusal("storage-refused", [sref("BudgetError"), storage_full]), preview_headers),
    );
    graph_store(
        p,
        "/{ds}/data",
        "gsp",
        &[GET, HEAD, PUT, POST, DELETE],
        false,
    );
    graph_store(p, "/{ds}/get", "gspRead", &[GET, HEAD], false);
    p.add(
        op(POST, "/{ds}/upload", "upload", "Graph Store", "Upload files")
            .doc("A multipart upload of RDF files, CSV or TSV tables mapped to triples, and the files an R2RML, RML or YARRRML mapping reads, in one commit. The format comes from each file name or content type. A plain `text/csv` or `text/tab-separated-values` body is one table. A mapping file source without its part is `400` with code `mapping-source-missing`. When the branch list advertises `uploadBranchIfMatch`, a reviewed upload sends the serving branch UUID and head in If-Match. A stale tag or changed branch name at publication gives 412.")
            .see("csv-and-tsv-uploads")
            .q_str("graph", "The target graph.")
            .q_str("base", "The default mapping's namespace for tables.")
            .q_str("key", "The column that names each row in the default mapping.")
            .q_str("mapping", "A stored mapping to use instead of a `mapping` part.")
            .q_int("mappingVersion", "The stored mapping's version (the latest by default).")
            .q_enum("mappingKind", &["rml", "yarrrml", "csvw", "template"], "The kind of the `mapping` part when its content does not tell.")
            .q_enum("csvwErrors", &["strict", "warn"], "CSVW errors fail the request by default. The warn mode reports recoverable errors and uses CSVW defaults.")
            .q_enum("csvwMode", &["minimal", "standard"], "A CSVW mapping: standard mode adds the table group, table and row descriptions.")
            .q_enum("csvwCheck", &["keys", "none"], "A CSVW mapping: check primary and foreign keys (the default in standard mode).")
            .q_bool("lookup", "A CONSTRUCT template: read the dataset's head while mapping. The report gives `lookupCommit`, and `If-Match` makes the commit fail when the head moved.")
            .params(&["ifMatch", "ifNoneMatch"])
            .body(true, "The files.", media_content([
                ("multipart/form-data", open_schema! {
                    "file": array(string().extra("contentMediaType", "application/octet-stream")),
                    "graph": string(),
                    "mapping": string() => "CSVW metadata, an R2RML, RML or YARRRML mapping, or a CONSTRUCT template. The file parts its sources name are read by it.",
                    "template": string() => "A SPARQL CONSTRUCT template for tables.",
                }),
                ("text/csv", string()),
                ("text/tab-separated-values", string()),
            ]))
            .pipe(|o| write_ok(o, "200"))
            .pipe(bulk_params)
            .pipe(write_errors),
    );
    for (m, id) in [(POST, "patchPost"), (PATCH, "patch")] {
        p.add(
            op(m, "/{ds}/patch", id, "Graph Store", "Apply an RDF Patch")
                .doc("Applies an RDF Patch as one write transaction, as Fuseki's `patch` operation does. The text form is `application/rdf-patch`, which a missing content type or `application/x-www-form-urlencoded` also means, and the binary form is `application/rdf-patch+thrift`. `TX`, `TC` and `Z` are markers, and `TA` aborts the whole patch with `200` and `aborted: true`. `PA` and `PD` change the dataset's prefixes. A `prev` header that names a commit of this dataset applies the patch only when that commit is the head, and is `412` otherwise. `If-Match` and `If-None-Match` are checked with it as on a Graph Store write. The body is limited by `--max-upload-mb`. A patch that changes data makes one commit of kind `patch`. The other methods are `405`.")
                .see("applying-rdf-patch")
                .q_str("expect", "Strict authoring precondition urn:uuid:UUID#commit:N. Both source UUID and head must match under the writer lock or the response is 412. Unlike a foreign body prev, a foreign expectation is never ignored.")
                .params(&["ifMatch", "ifNoneMatch"])
                .body(true, "The patch.", props! {
                    "application/rdf-patch": text(),
                    "application/rdf-patch+thrift": binary(),
                })
                .pipe(write_params)
                .resp_h("200", "What the patch did, with a receipt or a dry run's report when asked.", Some(media_content([
                    ("application/json", any_of([sref("PatchResult"), sref("DryRunReport")])),
                    ("application/x-sparkles+json", sref("PatchResult")),
                ])), commit_headers())
                .errors(&[400, 403, 405, 408, 412, 413, 415, 422, 503, 507]),
        );
    }
    for (m, id) in [(GET, "explainGet"), (POST, "explainPost")] {
        let mut o = op(m.clone(), "/{ds}/explain", id, "SPARQL", "Explain a query")
            .doc("The algebra and the plan, without running the query.")
            .see("explain")
            .params(&[
                "at",
                "queryReasoningCompat",
                "reasoningProfile",
                "maxDerived",
                "nocache",
                "timeout",
                "aggregateErrors",
            ]);
        o = if m == GET {
            o.q_req_str("query", "The query.")
        } else {
            o.body_ref("SparqlQuery")
        };
        p.add(o.ok("The plan.", "Explain").errors(&[400]));
    }
    let mut shapes = Map::new();
    media(&RDF[..6], &mut shapes);
    shapes.insert("text/shaclc".into(), text());
    shapes.insert("application/x-www-form-urlencoded".into(), text());
    let mut report = Map::new();
    media(&RDF[..6], &mut report);
    report.insert("application/json".into(), props! { "schema": any_obj() });

    routes! { p, tag = "Validation" => {
        POST "/{ds}/shacl" => "shacl", "Validate with SHACL"
            .doc("Validates a data graph of the dataset against the shapes graph in the body, as Fuseki's `/api/v1/datasets/{ds}/validation/shacl` does. The report answers `200` whether or not the data conforms. With `shapes=guard` or `shapes=<graph IRI>` the shapes come from the write-time guard or from a graph of the dataset, and the body is empty or a form of further parameters. A named source with any other body is a `400`.")
            .see("shacl-validation")
            .param("graphSel")
            .query("target", strings().max_items(1000), "Validate these nodes against the shapes whose targets select them. Each is an IRI, a prefixed name or a blank node label, and the parameter may repeat up to 1,000 times.")
            .q_str("shapes", "`guard` for the write-time guard's shapes on its data graph, or the IRI of a shapes graph of the dataset.")
            .q_bool("storedBlankNodes", "For an inline RDF draft, resolve existing stored blank-node labels at the selected revision. New labels remain local. The default keeps all inline blank nodes local. Does not combine with shapes= or SHACLC, and does not bind $shapesGraph for the inline draft.")
            .params(&["reasoning", "timeout", "at", "format"])
            .body(false, "The shapes graph, or with `shapes` an empty body or a form of parameters.", J::Object(shapes))
            .resp("200", "The validation report.", Some(J::Object(report)))
            .errors(&[400, 408, 507]);

        POST "/{ds}/shex" => "shex", "Validate with ShEx"
            .doc("Validates nodes against a ShEx 2.1 schema: the schema as the body with the shape map in the query, or a JSON envelope with both.")
            .see("shex-validation")
            .q_str("map", "A compact shape map.")
            .q_str("node", "A node to validate, with `shape`.")
            .q_str("shape", "A shape label; `START` by default.")
            .q_enum("schema-format", &["shexc", "shexj", "shexr"], "The schema's syntax when the media type does not say.")
            .q_str("base", "The base IRI of the schema.")
            .q_enum("schema", &["guard"], "`guard` validates against the write-time guard's schema on its data graph. The body is then empty or a form of parameters, and the shape map names up to 1,000 nodes, where `START` takes the shapes the guard's shape map gives each node.")
            .params(&["graphSel", "reasoning", "timeout", "at", "format"])
            .body(false, "The schema, or a JSON envelope, or with `schema=guard` an empty body or a form of parameters.", media_content([
                ("text/shex", string()),
                ("application/shex+json", any_obj()),
                ("application/json", any_of([sref("ShexRequest"), any_obj().desc("A ShExJ schema.")])),
                ("text/turtle", string()),
                ("application/x-www-form-urlencoded", string()),
            ]))
            .resp("200", "The result.", Some(media_content([
                ("application/json", any_of([sref("ShexReport"), sref("ShexResultMap")])),
                ("text/plain", string()),
            ])))
            .errors(&[400, 408, 501, 507]);
    }}

    p.add(
        op(GET, "/{ds}/prefixes", "getPrefixes", "Datasets", "Read prefixes")
            .doc("Fuseki's prefixes service on the stored prefixes, the runtime layer of the `prefixes` settings kind: `prefix=p` returns one binding (`404` if unbound), `uri=u` the prefixes of an IRI, and neither all of them. Declared and well-known prefixes are at `/api/v1/datasets/{ds}/settings/prefixes`.")
            .see("datasets-admin")
            .q_str("prefix", "A prefix name.")
            .q_str("uri", "A namespace IRI.")
            .ok_inline("The binding or bindings.", any_of([sref("PrefixBinding"), sref("Prefixes"), any_obj()])),
    );
    for (m, id) in [(POST, "addPrefix"), (PUT, "putPrefix")] {
        p.add(
            op(m, "/{ds}/prefixes", id, "Datasets", "Bind a prefix")
                .doc("Binds `prefix` to `uri`, given in the query, a form or a JSON body, in the runtime layer of the `prefixes` settings kind, and clears a removal of the name. A name the settings file locks is a `409` with `locked-by-config`.")
                .see("datasets-admin")
                .q_str("prefix", "The prefix name.")
                .q_str("uri", "The namespace IRI.")
                .body(false, "The binding.", media_content([
                    ("application/json", sref("PrefixBinding")),
                    ("application/x-www-form-urlencoded", sref("PrefixBinding")),
                ]))
                .ok("The binding.", "PrefixBinding")
                .errors(&[400, 409]),
        );
    }
    p.add(
        op(DELETE, "/{ds}/prefixes", "deletePrefix", "Datasets", "Remove a prefix")
            .doc("Removes a stored binding. For a name the settings file declares, it also stores a removal, so the declared prefix stops applying until a settings reset. A locked name is a `409` with `locked-by-config`, and a name neither stored nor declared is a `404`.")
            .see("datasets-admin")
            .q_req_str("prefix", "The prefix name.")
            .no_content("Removed.")
            .errors(&[404, 409]),
    );
    native_prefixes(p);
    graph_store(
        p,
        "/{ds}/{*graph}",
        "directGraph",
        &[GET, HEAD, PUT, POST, DELETE],
        true,
    );
}

/// The names of the bundled prefix packs, which are `PACKS` of `sparkles-http`.
fn prefix_pack() -> J {
    string_enum(&["bioregistry", "lov", "prefix.cc", "obo"])
}

/// Name optional members beside a released composition. A new union member would
/// break the released response, while an optional member only adds to it.
fn with_members(mut schema: J, members: J) -> J {
    schema["properties"] = members;
    schema
}

/// The native prefixes route, which adds packs and discovery to Fuseki's service.
fn native_prefixes(p: &mut Paths) {
    const ROUTE: &str = "/api/v1/datasets/{ds}/prefixes";
    p.add(
        op(GET, ROUTE, "nativeGetPrefixes", "Datasets", "Read prefixes, packs or used namespaces")
            .doc("Without `packs`, `pack` or `discover`, this reads the stored prefixes as `/{ds}/prefixes` does. One of those three selects another read, and combining it with a second one, `prefix` or `uri` is a `400`. `packs=true` and `pack=NAME` read the packs bundled with the server. `discover=true` scans the IRIs of the graphs and triples the caller may read, so it needs query access and waits for query memory, with a `503` while the pool stays full.")
            .see("datasets-admin")
            .q_str("prefix", "A prefix name.")
            .q_str("uri", "A namespace IRI.")
            .q_enum("packs", &["true"], "List the names of the bundled prefix packs.")
            .query("pack", prefix_pack(), "Read the bindings of this pack.")
            .q_enum("discover", &["true"], "Find the namespaces the visible data uses and return declarations for those without a prefix.")
            .q_str("iri", "With `discover=true`, an IRI to shorten with the returned prefixes.")
            .ok_inline("The binding or bindings. `packs=true` answers a `PrefixPacks` object, `pack=NAME` a `PrefixPack` object and `discover=true` a `PrefixDiscovery` object.", with_members(any_of([sref("PrefixBinding"), sref("Prefixes"), any_obj()]), props! {
                "packs": strings() => "With `packs=true`, the names of the bundled packs.",
                "pack": string() => "With `pack=NAME`, the name of the pack that `prefixes` holds.",
                "discovered": map_of(string()) => "With `discover=true`, the bindings proposed for namespaces that had no prefix.",
                "sparql": string() => "With `discover=true`, the discovered bindings as SPARQL `PREFIX` lines.",
                "turtle": string() => "With `discover=true`, the discovered bindings as Turtle `@prefix` lines.",
                "curie": or_null(string()) => "With `discover=true`, the shortened form of `iri`, or null when no prefix matches or `iri` is absent.",
            }))
            .variants("200", &[
                (&[("packs", "true")], "PrefixPacks"),
                (&[("pack", "*")], "PrefixPack"),
                (&[("discover", "true")], "PrefixDiscovery"),
            ])
            .errors(&[400, 503]),
    );
    p.add(
        op(POST, ROUTE, "nativeAddPrefix", "Datasets", "Bind a prefix or install a pack")
            .doc("Without `pack`, this binds `prefix` to `uri` as `/{ds}/prefixes` does, and a name the settings file locks is a `409` with `locked-by-config`. With `pack`, a dataset administrator adds the bindings of the pack whose names the dataset does not bind or remove. A lock on a name of the pack that the settings leave unbound refuses the whole import with `409`. `target=defaults` needs `server-admin`, merges the pack into the supplied `settings` document and returns it without storing anything.")
            .see("datasets-admin")
            .q_str("prefix", "The prefix name.")
            .q_str("uri", "The namespace IRI.")
            .query("pack", prefix_pack(), "Install the missing bindings of this pack.")
            .query("target", string_enum(&["dataset", "defaults"]).default_val("dataset"), "With `pack`, install in the dataset's runtime settings or merge into the supplied defaults document.")
            .hdr_str("If-Match", "With `pack` and `target=dataset`, the entity tag of the `prefixes` settings. A tag that no longer matches is a `412`.")
            .body(false, "The binding, or the options of a pack installation.", media_content([
                ("application/json", obj_schema! {
                    "prefix": string() => "The prefix name, without `pack`.",
                    "uri": string() => "The namespace IRI, without `pack`.",
                    "refresh": map_of(string()) => "With `pack`, a registry document as a map of prefixes to namespace IRIs. It replaces the IRIs of names in the pack for this import and adds no other name.",
                    "settings": any_object("With `target=defaults`, the settings or version 1 deployment document to merge the pack into. An omitted document starts empty."),
                }),
                ("application/x-www-form-urlencoded", sref("PrefixBinding")),
            ]))
            .ok_inline("The binding. The required `prefix` and `uri` describe the answer without `pack`. An installation answers neither, but a `Prefixes` object with the dataset's effective prefixes, or a `PrefixDefaultsImport` object for `target=defaults`.", with_members(all_of([sref("PrefixBinding")]), props! {
                "prefixes": map_of(string()) => "With `pack` and `target=dataset`, the dataset's effective prefixes.",
                "settings": any_object("With `pack` and `target=defaults`, the supplied document with the missing bindings of the pack under `defaults.prefixes`."),
            }))
            .variants("200", &[
                (&[("pack", "*"), ("target", "defaults")], "PrefixDefaultsImport"),
                (&[("pack", "*")], "Prefixes"),
            ])
            .errors(&[400, 409, 412]),
    );
}

fn openapi(p: &mut Paths) {
    routes! { p, tag = "OpenAPI", see = "openapi-description" => {
        GET "/api/v1/openapi.json" => "openapiJson", "This description as JSON"
            .param("ifNoneMatch")
            .ok_obj("The OpenAPI 3.1 document.")
            .resp("304", "Not modified.", None);

        GET "/api/v1/openapi.yaml" => "openapiYaml", "This description as YAML"
            .param("ifNoneMatch")
            .resp("200", "The OpenAPI 3.1 document.", Some(media_content([("application/yaml", string())])))
            .resp("304", "Not modified.", None);
    }}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RouteNeed;
    use serde_json::json;

    #[test]
    fn live_websocket_documents_upgrade_and_one_off_provenance() {
        let mut paths = Paths::new(|_, _| Some(RouteNeed::Dataset("read")), "server-admin");
        admin::queries(&mut paths);
        protocol(&mut paths);
        let ws = &paths.entries["/{ds}/live/ws"]["get"];
        assert_eq!(ws["operationId"], "liveQueryWebSocket");
        assert!(ws["responses"]["101"].is_object());
        assert!(
            paths.entries["/{ds}/sparql"]["post"]["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == "provenance")
        );
    }

    #[test]
    fn prefix_answers_add_members_and_name_the_schema_of_each_selection() {
        let mut paths = Paths::new(|_, _| Some(RouteNeed::Dataset("read")), "server-admin");
        protocol(&mut paths);
        let route = &paths.entries["/api/v1/datasets/{ds}/prefixes"];
        let body = |method: &str| {
            let response = &route[method]["responses"]["200"];
            let members: Vec<_> = response["content"]["application/json"]["schema"]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            let variants: Vec<_> = response["x-sparkles-variants"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| (v["parameters"].to_string(), v["schema"].as_str().unwrap()))
                .collect();
            (members, variants)
        };
        let named = |parameters: &str, schema| (parameters.to_owned(), schema);
        let (members, variants) = body("get");
        // `prefixes` stays out, because the answer to `uri` has a list under that name.
        assert_eq!(
            members,
            ["curie", "discovered", "pack", "packs", "sparql", "turtle"]
        );
        assert_eq!(
            variants,
            [
                named(r#"{"packs":"true"}"#, "#/components/schemas/PrefixPacks"),
                named(r#"{"pack":"*"}"#, "#/components/schemas/PrefixPack"),
                named(
                    r#"{"discover":"true"}"#,
                    "#/components/schemas/PrefixDiscovery"
                ),
            ]
        );
        let (members, variants) = body("post");
        assert_eq!(members, ["prefixes", "settings"]);
        assert_eq!(
            variants,
            [
                named(
                    r#"{"pack":"*","target":"defaults"}"#,
                    "#/components/schemas/PrefixDefaultsImport"
                ),
                named(r#"{"pack":"*"}"#, "#/components/schemas/Prefixes"),
            ]
        );
    }

    #[test]
    fn write_source_is_specific_to_sparql_update_posts() {
        let mut paths = Paths::new(|_, _| Some(RouteNeed::Dataset("write")), "server-admin");
        protocol(&mut paths);
        admin::queries(&mut paths);
        for path in ["/{ds}", "/{ds}/update", "/{ds}/queries/{name}"] {
            let post = &paths.entries[path]["post"];
            let header = post["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["name"] == "Sparkles-Write-Source")
                .unwrap();
            assert_eq!(header["in"], "header");
            assert_eq!(
                header["schema"],
                json!({"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9._:-]+$"})
            );
            assert!(post["responses"]["400"].is_object());
            let busy = &post["responses"]["503"];
            assert!(busy["headers"]["Retry-After"].is_object());
            assert_eq!(busy["content"]["application/json"]["schema"], sref("Error"));
            assert_eq!(
                busy["content"]["application/json"]["example"]["code"],
                "write-backpressure"
            );
        }
        for path in ["/{ds}/upload", "/{ds}/sparql", "/{ds}/data"] {
            assert!(
                !paths.entries[path]
                    .to_string()
                    .contains("Sparkles-Write-Source")
            );
        }
    }

    #[test]
    fn every_update_route_documents_its_conditions() {
        let mut paths = Paths::new(|_, _| Some(RouteNeed::Dataset("write")), "server-admin");
        protocol(&mut paths);
        admin::queries(&mut paths);
        for path in ["/{ds}", "/{ds}/queries/{name}"] {
            let parameters = paths.entries[path]["post"]["parameters"]
                .as_array()
                .unwrap();
            for name in ["ifMatch", "ifNoneMatch"] {
                let reference = super::super::param_ref(name);
                assert_eq!(
                    parameters.iter().filter(|p| **p == reference).count(),
                    1,
                    "{path} {name}"
                );
            }
        }
    }

    #[test]
    fn update_and_upload_receipts_include_the_ordinary_result() {
        let mut paths = Paths::new(|_, _| Some(RouteNeed::Dataset("write")), "server-admin");
        protocol(&mut paths);
        let update = &paths.entries["/{ds}/update"]["post"]["responses"]["200"];
        let upload = &paths.entries["/{ds}/upload"]["post"]["responses"]["200"];
        assert_eq!(upload["$ref"], "#/components/responses/WriteDone");
        let shared = shared_responses();
        for (name, expected) in [("WriteDone", true), ("DeleteDone", false)] {
            let choices = shared[name]["content"]["application/json"]["schema"]["anyOf"]
                .as_array()
                .unwrap();
            assert_eq!(choices.contains(&sref("DryRunEstimate")), expected);
        }
        for (response, result) in [
            (update, "UpdateResult"),
            (&shared["WriteDone"], "WriteCount"),
        ] {
            let content = &response["content"];
            assert_eq!(
                content["application/x-sparkles+json"]["schema"]["allOf"],
                json!([sref(result), sref("Receipt")])
            );
            assert_eq!(content["application/rdf-patch"]["schema"]["type"], "string");
            let json = content["application/json"]["schema"]["anyOf"]
                .as_array()
                .unwrap();
            assert!(json.contains(&sref(result)));
            assert!(json.contains(&sref("DryRunReport")));
        }
    }

    #[test]
    fn update_preview_representation_is_specific_to_the_update_operation() {
        let mut protocol_paths =
            Paths::new(|_, _| Some(RouteNeed::Dataset("write")), "server-admin");
        protocol(&mut protocol_paths);
        let paths = protocol_paths.entries;
        let op = &paths["/{ds}/update"]["post"];
        let content = &op["requestBody"]["content"];
        let media = "application/vnd.sparkles.update-preview+json";
        let schema = &content[media]["schema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["previewUpdate"]));
        assert_eq!(schema["properties"]["previewUpdate"]["type"], "string");
        assert_eq!(schema["properties"]["previewUpdate"]["minLength"], 1);
        assert_eq!(
            content["application/sparql-update"]["schema"]["type"],
            "string"
        );
        assert_eq!(
            content["application/x-www-form-urlencoded"]["schema"]["required"],
            json!(["update"])
        );
        let apply = "application/vnd.sparkles.update-apply+json";
        let schema = &content[apply]["schema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["applyUpdate", "datasetId"]));
        assert_eq!(schema["properties"]["applyUpdate"]["minLength"], 1);
        assert_eq!(schema["properties"]["datasetId"]["format"], "uuid");
        assert!(
            op["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["in"] == "header" && p["name"] == "If-Match" && p["required"] != true)
        );
        for (path, item) in &paths {
            if path != "/{ds}/update" {
                for representation in [media, apply] {
                    assert!(!item.to_string().contains(representation), "{path}");
                }
            }
        }

        let responses = &op["responses"];
        for (status, ordinary, outcome) in [
            ("200", "UpdateResult", None),
            ("412", "Error", Some("precondition-failed")),
            ("422", "Error", Some("rejected")),
            ("507", "BudgetError", Some("storage-refused")),
        ] {
            let response = &responses[status];
            assert_eq!(response["headers"]["Accept-Post"]["schema"]["const"], apply);
            let schema = &response["content"]["application/json"]["schema"];
            if let Some(outcome) = outcome {
                let alternatives = schema["allOf"][1]["anyOf"].as_array().unwrap();
                assert!(alternatives.contains(&sref(ordinary)), "{status}");
                let shared = &schema["allOf"][0];
                assert_eq!(shared["required"], json!(["error"]), "{status}");
                assert_eq!(shared["properties"]["error"]["type"], "string");
                let preview = alternatives.last().unwrap();
                assert_eq!(preview["allOf"][0], sref("DryRunReport"));
                assert_eq!(
                    preview["allOf"][1]["properties"]["outcome"]["const"],
                    outcome
                );
            } else {
                let alternatives = schema["anyOf"].as_array().unwrap();
                assert!(alternatives.contains(&sref(ordinary)));
                assert!(alternatives.contains(&sref("DryRunReport")));
            }
            assert_eq!(
                response["headers"]["Sparkles-Dry-Run"]["schema"]["const"],
                true
            );
            assert_eq!(
                response["headers"]["Sparkles-Dry-Run-Outcome"]["schema"]["type"],
                "string"
            );
        }
        let storage =
            &responses["507"]["content"]["application/json"]["schema"]["allOf"][1]["anyOf"][1];
        assert_eq!(storage["allOf"][0], sref("Error"));
        assert_eq!(storage["allOf"][1]["required"], json!(["code"]));
        assert_eq!(
            storage["allOf"][1]["properties"]["code"]["const"],
            "storage-full"
        );
    }
}

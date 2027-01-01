//! Server, replication, datasets, Fuseki, schema, admin, algorithms, stored queries/views,
//! stored mappings, GraphQL and Cypher routes.

use super::{
    DELETE, GET, POST, PUT, RDF, analysis_params, binary, commit_headers, license_task, media,
    progress_header, query_results, text, write_errors, write_params,
};
use crate::builders::*;
use crate::{Op, Paths, op, sref};

pub(super) fn server(p: &mut Paths) {
    routes! { p, tag = "Server", see = "server" => {
        GET "/$/ping" => "ping", "Liveness check"
            .doc("Answers `200` with a timestamp whenever the process serves HTTP.")
            .resp("200", "The server's time.", Some(media_content([("text/plain", string())])));

        POST "/$/ping" => "pingPost", "Liveness check (POST)"
            .resp("200", "The server's time.", Some(media_content([("text/plain", string())])));
    }}

    p.add(
        op(
            GET,
            "/$/whoami",
            "whoami",
            "Authentication",
            "The caller and its permissions",
        )
        .param("branch")
        .doc("Grants and restrictions apply to the selected branch, defaulting to main. Branch selection does not disclose branch existence.")
        .see("whoami")
        .ok("The caller.", "Whoami"),
    );

    let resource_metadata = obj_schema! {
        *"resource": uri() => "The resource identifier of `/mcp`: `server.public_url` followed by `/mcp`.",
        *"authorization_servers": array(uri()) => "The issuer of the `[oidc]` provider.",
        *"scopes_supported": strings(),
        *"bearer_methods_supported": array(string_enum(&["header"])),
        "resource_name": string(),
    };
    for (path, id, summary) in [
        (
            "/.well-known/oauth-protected-resource",
            "oauthProtectedResource",
            "Protected-resource metadata of the MCP endpoint",
        ),
        (
            "/.well-known/oauth-protected-resource/mcp",
            "oauthProtectedResourceMcp",
            "Protected-resource metadata of the MCP endpoint (path-suffixed)",
        ),
    ] {
        p.add(
            op(GET, path, id, "MCP", summary)
                .doc("RFC 9728 metadata that tells MCP clients which authorization server issues tokens for `/mcp` and which scopes it takes. Both paths answer the same document. `404` unless the server runs with `--mcp`, an auth configuration and an `[oidc]` provider.")
                .see("oauth-for-the-mcp-endpoint")
                .ok_inline("The metadata.", resource_metadata.clone())
                .errors(&[404]),
        );
    }

    for (m, path, id) in [
        (GET, "/$/server", "getServer"),
        (POST, "/$/server", "getServerPost"),
        (GET, "/$/status", "getStatus"),
        (POST, "/$/status", "getStatusPost"),
    ] {
        p.add(
            op(m, path, id, "Server", "Server information")
                .doc("The version, uptime, datasets and limits. Anonymous callers get no `version` or `limits` when auth is on.")
                .see("server")
                .ok("The server.", "ServerInfo"),
        );
    }

    routes! { p, tag = "Server" => {
        GET "/api/v1/server/instances" => "getServerInstances", "Published workbenches"
            .doc("The serving workbench and its ordered, explicitly published HTTPS peers. Available to the same callers as server information. The response carries `Cache-Control: no-store`.")
            .see("server")
            .ok("The current deployment and browser destinations.", "ServerInstances");

        GET "/$/metrics" => "metrics", "Metrics"
            .doc("Prometheus text format 0.0.4, or a JSON snapshot with `format=json`. `404` with `--no-metrics`.")
            .see("metrics")
            .q_enum("format", &["json"], "`json` for a `MetricsSnapshot`.")
            .resp("200", "The metrics.", Some(media_content([
                ("text/plain", string()),
                ("application/json", sref("MetricsSnapshot")),
            ])));

        GET "/$/server/memory" => "serverMemory", "Server memory"
            .doc("The query memory pool (capacity, bytes granted, requests waiting) and the block, result, SERVICE and history caches, with the bytes each dataset holds in the shared ones.")
            .see("budgets")
            .ok("The memory state.", "ServerMemory");

        GET "/$/ready" => "ready", "Readiness check"
            .doc("`200` when the server is ready and `503` otherwise, both with `ReadyInfo`. The server is `starting` while datasets open. A failed dataset makes the server `degraded` and unready unless `--ready-ignore-failed` is set. An unavailable auxiliary index alone makes it `degraded` and ready. Without `metrics`, only readable datasets are listed.")
            .see("server")
            .ok("Ready.", "ReadyInfo")
            .json("503", "Starting, degraded or draining.", "ReadyInfo");

        GET "/$/ready/{ds}" => "readyDataset", "Readiness of one dataset"
            .see("server")
            .ok("Ready.", "ReadyInfo")
            .json("503", "Not ready.", "ReadyInfo");

        GET "/$/health/primary" => "healthPrimary", "Role-aware readiness for primary datasets"
            .doc("Answers `200` when at least one open dataset has role `primary`, else `503`.")
            .see("replication")
            .ok("At least one primary dataset is open.", "RoleHealthResponse")
            .json("503", "No primary dataset is open.", "RoleHealthResponse");

        GET "/$/health/replica" => "healthReplica", "Role-aware readiness for ready replica datasets"
            .doc("Answers `200` when at least one replica dataset is ready within its lag and contact bounds, else `503`.")
            .see("replication")
            .ok("At least one replica dataset is ready.", "RoleHealthResponse")
            .json("503", "No replica dataset is ready.", "RoleHealthResponse");

        GET "/$/health/read" => "healthRead", "Role-aware readiness for readable datasets"
            .doc("Answers `200` when at least one primary or ready replica dataset can serve reads, else `503`.")
            .see("replication")
            .ok("At least one readable dataset is ready.", "RoleHealthResponse")
            .json("503", "No readable dataset is ready.", "RoleHealthResponse");
    }}
}

pub(super) fn replication(p: &mut Paths) {
    routes! { p, tag = "Replication", see = "replication" => {
        GET "/api/v1/datasets/{ds}/replication" => "getReplicationStatus", "Get replication status for a dataset"
            .doc("Returns replication role, lineage, known followers or lag state for the dataset.")
            .ok("Replication status.", "ReplicationStatus")
            .errors(&[503]);

        GET "/api/v1/datasets/{ds}/replication/commits" => "streamReplicationCommits", "Long-poll replication commit stream"
            .doc("Streams RDF Patch replication envelopes after `after`. Long-polls up to `wait` seconds when caught up. Answers `409` on lineage mismatch, cursor ahead of head, or while a view wrote a graph that nobody declassified (`declassify-required`), and `410` when history is no longer retained.")
            .q_int("after", "Last commit sequence applied by the follower.")
            .q_int("wait", "Long-poll wait in seconds (0 to 60).")
            .q_int("maxBytes", "Soft response byte budget.")
            .q_bool("bulkChanges", "Stream bulk commit net changes instead of emitting BulkCopy.")
            .q_str("follower", "Follower name recorded for bounded history holds.")
            .param("sparklesDatasetId")
            .hdr_str("Sparkles-Replication-Prev-Hash", "Follower's previous recordHash for observability.")
            .resp_h("200", "RDF Patch stream of replication envelopes (empty body when caught up).", Some(props! {
                "application/rdf-patch": text(),
                "application/rdf-patch+binary": binary(),
            }), headers! {
                "Sparkles-Dataset-Id" => "Primary dataset UUID.",
                "Sparkles-Head": hdr("Primary head commit sequence.", int()),
                "Sparkles-Replication-Next": hdr("Last stream position included in this response.", int()),
                "Sparkles-Settings-Tag" => "SHA-256 tag of followed settings.",
            })
            .errors(&[400, 409, 410, 503]);

        POST "/api/v1/datasets/{ds}/replication/captures" => "createReplicationCapture", "Create a consistent replication capture"
            .doc("Creates a bounded snapshot capture lease for replica bootstrap or catch-up. Answers `409 declassify-required` while a view wrote a graph that nobody declassified, and `429` with `Retry-After` when active captures reach the per-dataset limit.")
            .created("Capture manifest.", "CaptureManifest")
            .errors(&[409, 429, 503]);

        GET "/api/v1/datasets/{ds}/replication/captures/{id}" => "getReplicationCapture", "Inspect an open replication capture"
            .ok("Capture manifest.", "CaptureManifest")
            .errors(&[503]);

        DELETE "/api/v1/datasets/{ds}/replication/captures/{id}" => "deleteReplicationCapture", "Release a replication capture lease"
            .no_content("Capture lease released.")
            .errors(&[503]);

        GET "/api/v1/datasets/{ds}/replication/captures/{id}/files/{*path}" => "downloadReplicationCapturePiece", "Download one piece of a captured file"
            .doc("Downloads one piece of a file listed in the capture manifest, accompanied by an RFC 9530 `Content-Digest` SHA-256 header.")
            .q_int("piece", "Zero-based piece index.")
            .resp_h("200", "Raw bytes of the requested piece.", Some(props! {
                "application/octet-stream": binary(),
            }), headers! {
                "Content-Digest" => "RFC 9530 SHA-256 digest of the piece bytes.",
            })
            .errors(&[400, 503]);

        GET "/api/v1/datasets/{ds}/settings/replication" => "getReplicationSettings", "Get followed dataset settings snapshot"
            .doc("Returns the primary's followed settings on `main` and their SHA-256 tag.")
            .json_h("200", "Followed settings payload.", "ReplicationSettingsPayload", headers! {
                "Sparkles-Settings-Tag" => "SHA-256 tag of followed settings.",
            })
            .errors(&[503]);

        POST "/api/v1/datasets/{ds}/replication/promote" => "promoteReplica", "Promote a replica to a writable primary"
            .doc("Stops and drains the follower, appends the previous identity to `lineage`, assigns a new dataset UUID and switches the role to `primary`.")
            .q_int("catchUp", "Seconds to wait for replica catch-up before promoting (0 to 60).")
            .json_opt("ReplicationPromoteRequest")
            .ok("Promoted dataset identity and lineage.", "ReplicationPromoteResponse")
            .errors(&[400, 409, 503]);

        POST "/api/v1/datasets/{ds}/replication/demote" => "demoteDataset", "Demote a dataset so it refuses writes"
            .doc("Stops any follower and sets the dataset's durable role to `demoted`.")
            .ok("Demoted dataset status.", "ReplicationDemoteResponse")
            .errors(&[503]);

        POST "/api/v1/datasets/{ds}/replication/follow" => "followPrimary", "Point a replica or demoted dataset at an upstream primary"
            .doc("Configures or retargets a follower against an upstream primary URL. Refuses writable primaries with `409` and enforces the server's outbound URL policy with `403`.")
            .json_req("ReplicationFollowRequest")
            .ok("Updated follower target.", "ReplicationFollowResponse")
            .errors(&[400, 409, 503]);

        POST "/api/v1/datasets/{ds}/replication/pause" => "pauseReplica", "Pause a replica follower"
            .ok("Follower paused.", "ReplicationStateResponse");

        POST "/api/v1/datasets/{ds}/replication/resume" => "resumeReplica", "Resume a paused replica follower"
            .ok("Follower resumed.", "ReplicationStateResponse")
            .errors(&[409]);

        POST "/api/v1/datasets/{ds}/replication/reseed" => "reseedReplica", "Reseed a replica from a fresh verified capture"
            .doc("Downloads a verified capture from the primary, replaces the dataset in place while preserving `.kept-*`, clears `diverged` and resumes following.")
            .ok("Reseeded head commit.", "ReplicationReseedResponse")
            .errors(&[503]);
    }}
}

pub(super) fn datasets(p: &mut Paths) {
    routes! { p, tag = "Datasets" => {
        GET "/$/datasets" => "listDatasets", "List datasets"
            .doc("The datasets the caller may read.")
            .see("datasets-admin")
            .ok("The datasets.", "DatasetList");

        POST "/$/datasets" => "createDataset", "Create a dataset"
            .doc("The form or JSON body has `dbName` and `dbType`, which may also be query parameters. `name` and `type` are accepted in their place. A body in an RDF syntax is a Fuseki service description (an assembler). Its answer has the `report` of what each part of the description became, and it is `202` with a task when the description names data to load or rules to materialize.")
            .see("datasets-admin")
            .q_str("dbName", "The dataset name.")
            .q_str("dbType", "`persistent` (or `tdb2`, `tdb`) or `mem`.")
            .q_str("name", "The dataset name, as `dbName`.")
            .q_str("type", "The kind of dataset, as `dbType`.")
            .q_bool("dryRun", "Report what a service description becomes and create nothing.")
            .body(false, "The dataset to create.", media_content([
                ("application/json", sref("CreateDataset")),
                ("application/x-www-form-urlencoded", sref("CreateDataset")),
                ("text/turtle", string()),
                ("application/trig", string()),
                ("application/n-triples", string()),
                ("application/n-quads", string()),
                ("application/rdf+xml", string()),
                ("application/ld+json", string()),
            ]))
            .ok_obj("The result of a dry run, with `accepted` and the `report`.")
            .created("Created.", "DatasetInfo")
            .task()
            .errors(&[400, 409, 501]);

        GET "/$/datasets/{ds}" => "getDataset", "Get a dataset"
            .see("datasets-admin")
            .ok("The dataset.", "DatasetInfo");

        POST "/$/datasets/{ds}" => "setDatasetState", "Take a dataset offline or bring it back"
            .doc("Fuseki's dataset state. An offline dataset answers `503` on its own endpoints. The state is not persisted.")
            .see("datasets-admin")
            .query_req("state", string_enum(&["offline", "active"]), "The new state.")
            .resp("200", "The state was set.", None)
            .errors(&[400]);

        DELETE "/$/datasets/{ds}" => "deleteDataset", "Delete a dataset"
            .doc("Removes the dataset and its files.")
            .see("datasets-admin")
            .resp("200", "Deleted.", None);

        POST "/$/datasets/{ds}/rename" => "renameDataset", "Rename a dataset"
            .doc("Requires server-admin. Refused while source or destination is covered by a dataset grant, or while persistent dataset handles remain alive. Dataset identity is retained.")
            .json_inline_body(true, "The new name.", obj_schema! { *"name": string() })
            .ok_inline("Renamed.", obj_schema! { *"name": string(), *"renamedFrom": string() })
            .errors(&[400, 409]);

        GET "/$/export/{ds}" => "exportArchive", "Export one dataset snapshot"
            .doc("The export is listed as an `export` task while it runs, and it stops when that task is cancelled, the client disconnects or the timeout passes. A server that is already sending as many exports as it admits answers `503` with `Retry-After`.")
            .see("clone")
            .params(&["branch", "at", "timeout"])
            .resp("200", "A Sparkles archive with a checked trailer.", Some(media_content([("application/vnd.sparkles.export", binary())])))
            .errors(&[400, 403, 408, 410, 429, 503]);

        POST "/$/datasets/{ds}/clone" => "cloneDataset", "Clone a dataset"
            .doc("Copies one consistent snapshot into a new persistent dataset. Parameters come from the query string, a form or a JSON body.")
            .see("clone")
            .q_str("name", "The new dataset's name.")
            .q_enum("inferences", &["copy", "drop"], "Copy the inferred graph (default) or drop it.")
            .q_enum("jobs", &["copy", "drop"], "Copy the job records with their unfinished work paused, or start with an empty ledger (default).")
            .param("at")
            .body(false, "The clone's parameters.", media_content([
                ("application/json", sref("CloneRequest")),
                ("application/vnd.sparkles.export", binary()),
                ("application/x-www-form-urlencoded", sref("CloneRequest")),
            ]))
            .task()
            .errors(&[400, 408, 409, 503]);
    }}

    for (m, id) in [(GET, "getDatasetStats"), (POST, "getDatasetStatsPost")] {
        p.add(
            op(m, "/$/stats/{ds}", id, "Datasets", "Dataset statistics")
                .doc("Sizes, graphs, top predicates and classes, caches, reasoning, quota and Fuseki's request counters.")
                .see("datasets-admin")
                .param("at")
                .ok("The statistics.", "DatasetStats"),
        );
    }
}

pub(super) fn fuseki(p: &mut Paths) {
    for (m, id) in [(GET, "fusekiStats"), (POST, "fusekiStatsPost")] {
        p.add(
            op(m, "/$/stats", id, "Fuseki", "Fuseki's statistics")
                .doc("The request counters of every dataset the caller may read.")
                .see("datasets-admin")
                .ok("The counters.", "FusekiStats"),
        );
    }
    for (m, id) in [(GET, "listBackupFiles"), (POST, "listBackupFilesPost")] {
        p.add(
            op(m, "/$/backups-list", id, "Fuseki", "List N-Quads backup files")
                .doc("The files in `<data>/backups`. A caller without `server-admin` sees those of the datasets it administers.")
                .see("datasets-admin")
                .ok("The file names, sorted.", "BackupFiles"),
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
                    o = o.q_str(q, d);
                }
            } else {
                let mut props = Map::new();
                for (q, d) in params {
                    props.insert((*q).into(), string().desc(d));
                }
                o = o.body(
                    true,
                    "The input.",
                    media_content([(
                        "application/x-www-form-urlencoded",
                        obj(&[], J::Object(props)),
                    )]),
                );
            }
            p.add(
                o.resp(
                    "200",
                    "The result.",
                    Some(media_content([
                        ("application/json", sref("ValidatorResult")),
                        ("text/html", string()),
                    ])),
                )
                .errors(&[400]),
            );
        }
    }
}

pub(super) fn schema(p: &mut Paths) {
    let selection = |o: Op| {
        o.param("graphSel")
            .q_str(
                "declaredGraph",
                "The graphs read for declarations; the same as `graph` by default.",
            )
            .param("reasoning")
            .q_enum(
                "declared",
                &["asserted", "all"],
                "`all` also reads declarations from the inferred graph.",
            )
            .q_enum(
                "detail",
                &["subjectClasses"],
                "List the classes of each predicate's subjects.",
            )
            .params(&["timeout", "at"])
    };
    p.add(
        selection(op(GET, "/$/schema/{ds}", "getSchema", "Schema", "Schema summary"))
            .doc("Classes and predicates with exact counts and their declarations, and the constraints layer. An RDF `Accept` or `format` gets a VoID description.")
            .see("schema-discovery")
            .q_str("shapes", "The constraints layer's sources: `guard`, `default`, a graph IRI or `none` (repeatable).")
            .params(&["limit", "format"])
            .q_bool("declarations", "VoID: `false` leaves the declarations out.")
            .resp("200", "The report, or its VoID description.", Some({
                let mut m = Map::new();
                m.insert("application/json".into(), props! { "schema": sref("SchemaSummary") });
                media(&RDF[..6], &mut m);
                J::Object(m)
            }))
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
                .ok("One page.", page)
                .errors(&[400, 408, 409, 413])
                .paginated("cursor", &["limit", "cursor"], "next"),
        );
    }

    routes! { p, tag = "Schema" => {
        GET "/$/schema/{ds}/shapes" => "draftShapes", "Draft shapes from the data"
            .doc("SHACL shapes and a ShEx schema drafted from the data, as a starting point for write-time validation.")
            .see("drafted-shapes")
            .params(&["graphSel", "reasoning"])
            .query("support", num().excl_min(0).max(1), "The share of instances a constraint must hold for.")
            .params(&["format", "timeout"])
            .resp("200", "The drafted shapes.", Some(media_content([
                ("application/json", any_obj()),
                ("text/turtle", string()),
                ("text/shex", string()),
                ("text/shaclc", string()),
            ])))
            .errors(&[400, 408]);

        GET "/$/schema/{ds}/constraints" => "getSchemaConstraints", "The constraints layer"
            .doc("What the dataset's SHACL shapes require of the instances of each class.")
            .see("constraints-layer")
            .q_str("shapes", "The sources: `guard`, `default`, a graph IRI or `none` (repeatable).")
            .ok("The constraints layer.", "ConstraintsReport")
            .errors(&[400]);

        GET "/$/schema/{ds}/profiles" => "getClassProfiles", "Class profiles"
            .doc("For each class with instances, the predicates its instances use, with counts, cardinalities and object kinds, and the predicates that point to them.")
            .see("class-profiles")
            .params(&["graphSel", "reasoning", "at", "timeout"])
            .q_str("class", "Profile only this class (repeatable).")
            .ok_obj("The class profiles.")
            .errors(&[400, 408, 410]);

        POST "/$/graph/{ds}/groups" => "getGraphGroups", "Groups of a class or group"
            .doc("Groups the instances of a class, or of a group from an earlier answer, by the communities F14 wrote, by a property's most frequent values or ranges, or into the members themselves, and counts the edges between the groups, to the sibling groups of the path and to the other classes. `by` is `auto` (the default), `members`, `{\"community\": IRI}`, `{\"property\": IRI, \"buckets\": n}` or `{\"reports\": {\"level\": n}}`. The last groups the whole dataset by its GraphRAG community hierarchy, leaves `within` out, reads only main and answers `available: false` with a reason, and nothing from the reports, when the caller's access does not cover the reports graph. Every count comes from queries run under the caller's view, timeout and memory budget, so it needs read through the query endpoint and fails with `507` like a query. Answers hold at most 5,000 groups or members and 20,000 edges, and say when they were cut. An edge's ends are `g:` and a group id, `c:` and a class IRI, or `m:` and a member IRI.")
            .see("graph-overview")
            .params(&["timeout", "queryReasoningCompat", "reasoningProfile", "maxDerived"])
            .json_inline_body(true, "What to group and how.", closed_schema! {
                "within": any_obj() => "`{\"class\": IRI}` or `{\"group\": id}`. It is required except with `by: {\"reports\": {}}`.",
                "by": any() => "`auto`, `members`, `{\"community\": IRI}`, `{\"property\": IRI, \"buckets\": n}` with 2 to 48 buckets and 12 by default, or `{\"reports\": {\"level\": n, \"graph\": IRI}}` with a level from 0 to 15 and 0 by default.",
                "limit": int_range(1, 5000) => "Groups or members at most, and the size under which `auto` lists the members.",
                "at": string() => "A commit, time or named snapshot.",
            })
            .ok_inline("The groups or members, and the edges.", obj_schema! {
                *"commit": int(),
                *"within": any_obj(),
                *"grouping": any_obj(),
                "communities": boolean(),
                *"groups": array(any_obj()),
                "members": array(any_obj()),
                *"edges": array(any_obj()),
                *"truncated": boolean(),
                "note": string(),
                "available": boolean() => "A GraphRAG grouping only. It is false when the caller may not read the reports graph or the reports hold no communities.",
                "unavailable": string_enum(&["access", "none"]),
                "reason": string(),
                "levels": array(any_obj()) => "A GraphRAG grouping only. The levels of the hierarchy and their community counts.",
            })
            .errors(&[400, 403, 404, 408, 503, 507]);

        POST "/$/graph/{ds}/facets" => "getGraphFacets", "Facet histograms of a set"
            .doc("Counts the entities of a set by ranges of round width of a property's numbers or of the years of its dates, or by its 12 most frequent values, with the entities that have no value. The set is a class, up to 20,000 IRIs, or the distinct values of a variable of a `SELECT` query, and a set above 1,000,000 entities is refused with `507`. Each brush in `filters` keeps the entities with a value in its range or among its values, and each facet counts the set filtered by every brush but its own, so the facets filter each other. `matching` counts the set under every brush. A facet over a budget carries an `error` while the others stay. `candidates: true` also lists the properties of a sample of the set, ranked by the share that has a value. Every count comes from queries run under the caller's view, timeout and memory budget, so it needs read through the query endpoint and fails with `507` like a query.")
            .see("facets")
            .params(&["timeout", "queryReasoningCompat", "reasoningProfile", "maxDerived"])
            .json_inline_body(true, "The set, its facets and the brushes.", closed_schema! {
                *"within": any_obj() => "`{\"class\": IRI}`, `{\"nodes\": [IRI, …]}` with up to 20,000 IRIs, or `{\"query\": SELECT, \"variable\": name}`.",
                "facets": array(any_obj().desc("`{\"property\": IRI, \"bins\"?: 2–40, \"top\"?: 1–12, \"kind\"?: \"numeric\" | \"date\" | \"values\", \"edges\"?: [number, …], \"bars\"?: [term, …]}`. `edges` and `bars` hand back the ranges or values of an earlier answer.")).max_items(6),
                "filters": array(any_obj().desc("`{\"property\": IRI, \"range\": [from, to], \"kind\"?: \"numeric\" | \"date\"}`, where a date range is in whole years and `to` is excluded, or `{\"property\": IRI, \"values\": [term, …]}` with terms in the SPARQL JSON results form.")).max_items(6),
                "candidates": boolean() => "Also list the properties of the set.",
                "at": string() => "A commit, time or named snapshot.",
            })
            .ok_inline("The counts of each facet.", obj_schema! {
                *"commit": int(),
                *"size": int() => "Entities in the set.",
                *"matching": int() => "Entities of the set under every brush.",
                *"facets": array(any_obj().desc("`property`, `kind`, `missing`, and `bins` of `{from, to, count}` for a range facet or `values` of `{value, count, label?}` and `other` for a bar list, or `error` with its `budget` and `message`.")),
                "candidates": array(any_obj().desc("`{property, share, kind}`.")),
                *"truncated": boolean() => "The candidates come from a sample of the set or were cut to 40.",
            })
            .errors(&[400, 403, 404, 408, 503, 507]);

        GET "/$/schema/{ds}/diff" => "getSchemaDiff", "Schema diff"
            .doc("Compares the schema reports of two states of the dataset, field by field.")
            .see("schema-diffs")
            .q_req_str("from", "The earlier state, in any form `at` takes.")
            .q_str("to", "The later state, in any form `at` takes (default: the head).")
            .params(&["graphSel", "reasoning", "timeout"])
            .ok_obj("The changes between the two reports.")
            .errors(&[400, 408, 410]);
    }}
}

pub(super) fn admin(p: &mut Paths) {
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
    for (path, id) in [
        ("/$/backup/{ds}", "backupNquads"),
        ("/$/backups/{ds}", "backupNquadsAlias"),
    ] {
        p.add(
        op(POST, path, id, "Backups", "Write an N-Quads backup file")
            .doc("Writes a compressed N-Quads dump to `<data>/backups`. The licence policy can refuse the dump with `403 license-policy-refused`.")
            .see("datasets-admin")
            .q_enum("compression", &["gzip", "xz", "bzip2", "zstd", "brotli", "lz4", "none"], "The codec.")
            .q_int("level", "The codec's level.")
            .pipe(license_task),
    );
    }
    routes! { p, tag = "Reasoning" => {
        GET "/$/reason/{ds}" => "getReasoning", "Reasoning status"
            .doc("The materialized inferences and whether they are current, or `{reasoning: null, head}`.")
            .see("reasoning-status-and-diagnostics")
            .ok("The status.", "ReasoningStatus");

        POST "/$/reason/{ds}" => "reason", "Materialize inferences"
            .doc("Starts a task that materializes the inferences. With `dryRun`, the request derives them under the writer lock, rolls the write back and answers with the change of the inferred graph instead of a task. A dry run stops with the client's connection or at `timeout`, and cannot fetch or refresh imports or use layer storage.")
            .see("datasets-admin")
            .params(&["dryRun", "changes", "timeout", "dryRunHeader"])
            .q_int("maxMemory", "The most bytes a dry run may use to derive the inferences, capped at the server's query memory limit. More is `422` with code `reasoning-budget`.")
            .body(true, "The profile and its inputs.", media_content([
                ("application/json", sref("ReasonRequest")),
                ("application/x-www-form-urlencoded", any_obj()),
            ]))
            .task()
            .ok("The preview of a dry run.", "DryRunReport")
            .errors(&[400, 403, 408, 409, 413, 422, 507]);

        DELETE "/$/reason/{ds}" => "clearReasoning", "Drop materialized inferences"
            .see("datasets-admin")
            .ok_obj("Dropped.");

        PUT "/$/reason/{ds}/auto" => "setAutoReasoning", "Set automatic re-runs"
            .see("datasets-admin")
            .json_req("AutoReasonRequest")
            .ok("The reasoning status.", "ReasoningStatus")
            .errors(&[400, 409]);

        DELETE "/$/reason/{ds}/auto" => "clearAutoReasoning", "Remove the dataset's automatic re-run setting"
            .see("datasets-admin")
            .ok("The reasoning status.", "ReasoningStatus");

        GET "/$/reason/{ds}/query" => "getQueryReasoning", "The dataset's query-time reasoning setting"
            .see("automatic-choice")
            .ok("The setting.", "QueryReasoningSetting");

        PUT "/$/reason/{ds}/query" => "setQueryReasoning", "Set the dataset's query-time reasoning"
            .see("automatic-choice")
            .json_req("QueryReasoningSetting")
            .ok("The setting.", "QueryReasoningSetting")
            .errors(&[400, 409]);

        DELETE "/$/reason/{ds}/query" => "clearQueryReasoning", "Remove the dataset's query-time reasoning setting"
            .see("automatic-choice")
            .ok("The setting, now empty.", "QueryReasoningSetting")
            .errors(&[409]);

        GET "/$/reason/{ds}/diagnostics" => "reasoningDiagnostics", "Inconsistency diagnostics"
            .doc("OWL 2 RL inconsistency checks. With justify=true, attach the first subset-minimal support to each finding under one deadline and check budget.")
            .q_bool("justify", "Attach first minimal supports.")
            .q_int("maxChecks", "The most oracle checks shared by all requested supports.")
            .see("reasoning-status-and-diagnostics")
            .ok("The report.", "DiagnosticsReport");

        GET "/$/reason/{ds}/diff" => "entailmentDiff", "Compare entailments between retained states"
            .pipe(analysis_params)
            .doc("Reads both states under their branch-specific query graph grants. Uses the same program on both states and does not write or change materialization records. JSON counts cover the complete delta with bounded samples. TriG and RDF Patch require retaining every changed triple and refuse a truncated delta.")
            .see("explanations")
            .q_req_str("from", "A branch, branch@commit or current-branch commit selector.")
            .q_str("to", "The second state selector, head by default.")
            .query("timeout", num().excl_min(0), "Seconds, capped at the server timeout.")
            .query("sampleLimit", int_range(1, 10000).default_val(100), "The most retained triples in each direction.")
            .resp("200", "The complete counts and samples, or all changed triples.", Some(media_content([
                ("application/json", sref("EntailmentDiff")),
                ("application/trig", string()),
                ("application/rdf-patch", string()),
                ("text/rdf-patch", string()),
            ])))
            .errors(&[400, 403, 404, 408, 410, 422, 501, 507]);

        POST "/$/reason/{ds}/justify" => "justifyFinding", "Find minimal inconsistency supports"
            .doc("Targets one finding, one class IRI or classes=all. Supports contain asserted quads and their schema or assertion role. Alternative supports share one bounded search. Incomplete results never certify a negative result or return an uncertified support. Reads only query-visible graphs and writes no dataset state.")
            .see("explanations")
            .json_req("JustifyRequest")
            .ok("Minimal supports and search completeness.", "JustificationReport")
            .errors(&[400, 403, 404, 408, 410, 422, 501, 507]);

        POST "/$/reason/{ds}/explain" => "explainInference", "Explain why a triple is inferred"
            .doc("Derivation trees for a triple of the materialized inferences or of what RDFS on read answers, searched from the facts the caller reads. Mode `whyNot` returns verified sets of missing facts. Source `demand` derives from the current visible inputs, with an explicit profile when the dataset has no recorded program. A bounded partial tree marks unexplained premises. A triple with no derivation from readable facts answers `404` with code `no-visible-derivation`, as one that is not entailed does, and a search over its limits answers `422` with code `reasoning-budget`.")
            .see("explanations")
            .json_req("InferenceExplainRequest")
            .ok("The trees.", "Explanation")
            .errors(&[400, 404, 422]);
    }}

    routes! { p, tag = "Tasks", see = "datasets-admin" => {
        GET "/$/running" => "listRunningQueries", "List running queries"
            .doc("Lists the caller's active queries. Server administrators see all active queries. Query text and bindings are omitted.")
            .q_str("dataset", "Restrict the list to this dataset.")
            .ok_inline("Active queries.", sref_array("RunningQuery"));

        GET "/$/running/{id}" => "getRunningQuery", "Inspect a running query"
            .doc("One active query of the caller, or of anyone for a server administrator. A query that was sent with `Sparkles-Progress: true` also has its plan, the counts of its operators and the operators that take the most time, and stays readable for 60 seconds after its end with `state: \"ended\"`. `Accept: text/event-stream` follows such a query. A `plan` event holds the planned tree, a `progress` event every 250 ms holds the operators that changed, and an `end` event holds the outcome, every operator and the executed plan. An `error` event with code `access-changed` ends the stream of a caller who may no longer read everything that the query could when it was sent. Such a caller gets the JSON entry of an active query without its progress, `403` with that code for a stream, and `404` for an ended query. The stream waits up to 5 seconds for a query that has not arrived, and answers `409` with code `no-progress` for a query without the header.")
            .see("live-query-progress")
            .q_str("principal", "Disambiguate an id reused by several principals.")
            .q_str("registration", "Select one registration from the list, including across scopes of one principal.")
            .resp("200", "The query, or its events.", Some(media_content([
                ("application/json", sref("RunningQuery")),
                ("text/event-stream", string()),
            ])))
            .errors(&[404, 409]);

        DELETE "/$/running/{id}" => "cancelRunningQuery", "Cancel a running query"
            .doc("The owner or a server administrator can request cancellation. Other callers receive 404.")
            .q_str("principal", "Disambiguate an id reused by several principals.")
            .q_str("registration", "Select one registration from the list, including across scopes of one principal.")
            .accepted("Cancellation requested.", "RunningQuery")
            .errors(&[404, 409]);

        GET "/$/tasks" => "listTasks", "List tasks"
            .doc("Tasks of the datasets the caller may read. Server-wide tasks are listed for `server-admin` only.")
            .ok_inline("The tasks.", sref_array("Task"));

        GET "/$/tasks/{id}" => "getTask", "Get a task"
            .ok("The task.", "Task");

        DELETE "/$/tasks/{id}" => "cancelTask", "Cancel a task"
            .doc("Needs `admin` on the task's dataset, checked by the handler. The caller that started a stored mapping run may also cancel it. A task that cannot be cancelled now is a `409` with `code: not-cancellable`.")
            .accepted("Cancellation requested; the task ends `cancelled`.", "Task")
            .errors(&[409]);
    }}

    routes! { p, tag = "Datasets", see = "datasets-admin" => {
        GET "/$/prefixes/{ds}" => "getAllPrefixes", "Prefixes of a dataset"
            .doc("The dataset's effective prefixes: the well-known ones, the prefixes the settings file declares and the dataset's own, as the `prefixes` settings kind computes them.")
            .ok("The prefixes.", "Prefixes");

        POST "/$/cache/clear/{ds}" => "clearCache", "Clear the query result cache and the cache of remote SERVICE results"
            .ok("What was dropped.", "CacheCleared");
    }}
}

pub(super) fn algorithms(p: &mut Paths) {
    routes! { p, tag = "Graph algorithms", see = "graph-algorithms" => {
        POST "/$/algo/{ds}/run" => "runAlgorithm", "Run a graph algorithm"
            .doc("Without `write` the run is the SPARQL query its request stands for, answered as `/api/v1/datasets/{ds}/sparql` answers (`Accept`, `timeout`, `execution` and the budget overrides apply), one row per node, node pair or node and level. `summary=true` returns only the statistics of the run. A request with `nodes`, `keep`, `async` or `top` is a view-only run, which answers in SPARQL JSON with the rows of the listed nodes, `communitySize` for community and component rows, the run's `summary` and a `run` member that names the commit and whether the cache answered. With `keep` the whole result is kept in a cache of at most 8 results and 512 MiB charged to the server memory pool, and with `async` as well the run is an `algo-view` task that needs only read, which a request for the same key joins and the caller that started it may cancel. With `write` the run is a task that computes at the head commit and writes the rows in batched commits, with a run record in the graph. Read-only runs need read through the query endpoint and use Query rate/concurrency limits. Write-back runs need write through the update endpoint and use Update HTTP admission through the 202 response body. Background work uses the existing task queue and algorithm-thread admission, not an HTTP permit. A task can be cancelled with `DELETE /api/v1/server/tasks/{id}`.")
            .params(&["format", "timeout", "nocache", "execution"])
            .q_bool("summary", "Return only the summary of the run.")
            .json_req("AlgoRequest")
            .resp_h("200", "The rows of the run, or its summary.", Some(media_content([("application/sparql-results+json", any_obj())])), J::Object(Map::new()))
            .accepted("A run with `write`, or a view-only run with `keep` and `async`, started as a task. A view-only answer has `joined: true` when it joined a run already in progress.", "Task")
            .errors(&[400, 409, 413, 429, 503, 507]);

        POST "/$/algo/{ds}/export" => "exportAlgorithmProjection", "Export a graph projection"
            .doc("Streams the edges that an algorithm would run on as Arrow IPC streams, read from one commit through the caller's view. The nodes are `index` and `node`, an IRI or a blank node label with `_:`. The edges are `src` and `dst`, which are node indexes, and `weight` for a projection with a weight property or with the aggregation `sum` or `count`. The answer is the stream of the nodes followed by the stream of the edges. A node index is valid only within one answer, because another export can number the same nodes otherwise, even at the same commit. The metadata of each schema names the export with a UUID that both tables share, the commit, the numbers of nodes and edges, the direction and the definition. Without a direction the edges are read forward, and an undirected projection holds each edge in both directions. The export needs read through the query endpoint and uses the Query limits. A failure after the response has started aborts the body, and a complete stream ends with the end-of-stream marker of Arrow IPC.")
            .params(&["branch", "at", "timeout", "queryReasoning", "reasoningProfile", "maxDerived", "memoryMb", "maxResultMb"])
            .json_req("AlgoExportRequest")
            .resp_h("200", "The tables as Arrow IPC streams.", Some(media_content([("application/vnd.apache.arrow.stream", string().extra("contentMediaType", "application/vnd.apache.arrow.stream"))])), commit_headers())
            .errors(&[400, 408, 410, 413, 429, 503, 507]);

        GET "/$/algo/{ds}/projections" => "listAlgorithmProjections", "List the named projections"
            .ok("The definitions and the projection cache.", "AlgoProjectionList");

        GET "/$/algo/{ds}/projections/{name}" => "getAlgorithmProjection", "Get a named projection"
            .json_h("200", "The definition with its revision.", "AlgoProjection", headers! { "ETag" => "`\"r<N>\"`" });

        PUT "/$/algo/{ds}/projections/{name}" => "putAlgorithmProjection", "Define a named projection"
            .doc("Stores the definition as the next revision. `If-Match: \"r<N>\"` replaces only revision N, and `If-None-Match: *` only creates. A bare string in `predicates` is a predicate in the algorithm's own direction.")
            .params(&["ifMatch", "ifNoneMatch"])
            .json_req("AlgoProjectionDefinition")
            .ok("Replaced.", "AlgoProjection")
            .created("Created.", "AlgoProjection")
            .errors(&[400, 412]);

        DELETE "/$/algo/{ds}/projections/{name}" => "deleteAlgorithmProjection", "Delete a named projection"
            .param("ifMatch")
            .no_content("Deleted.")
            .errors(&[412]);
    }}
}

pub(super) fn queries(p: &mut Paths) {
    let owner_desc = "The owner of the private query to reach. Only an admin names another owner.";
    routes! { p, tag = "Stored queries", see = "stored-queries" => {
        GET "/$/queries/{ds}" => "listStoredQueries", "List stored queries"
            .ok("The definitions without their text.", "StoredQueryList");

        GET "/$/queries/{ds}/{name}" => "getStoredQuery", "Get a stored query"
            .q_int("version", "An older version, while it is kept and the caller may see it.")
            .q_str("owner", owner_desc)
            .json_h("200", "The definition.", "StoredQuery", headers! { "ETag" => "`\"v<N>\"`" });

        PUT "/$/queries/{ds}/{name}" => "putStoredQuery", "Store a query"
            .doc("Stores the definition as the next version. `If-Match: \"v<N>\"` stores only over version N, and `If-None-Match: *` only when the query does not exist. Any reader of the dataset keeps private queries of its own, and a dataset-visible definition or an update needs `admin`. A private name is the caller's own, so another owner's query of the same name is neither shown nor changed. A private name that a dataset query has, and a dataset name that another owner's private query has, answer `409`. With `language: \"graphql\"` the text is a GraphQL document, which is validated against the installed GraphQL schema, and without a schema the answer is `409`.")
            .params(&["ifMatch", "ifNoneMatch", "commitMessage"])
            .q_str("owner", owner_desc)
            .json_req("StoredQueryInput")
            .ok("Stored as a new version, or unchanged (`changed: false`).", "StoredQuery")
            .created("Created.", "StoredQuery")
            .errors(&[400, 403, 409, 412]);

        DELETE "/$/queries/{ds}/{name}" => "deleteStoredQuery", "Delete a stored query"
            .doc("Deletes the caller's private query of this name, or else the dataset query, which needs `admin`.")
            .param("ifMatch")
            .q_str("owner", owner_desc)
            .no_content("Deleted with its versions.")
            .errors(&[403, 404, 412]);

        GET "/$/queries/{ds}/{name}/versions" => "listStoredQueryVersions", "List the versions of a stored query"
            .q_str("owner", owner_desc)
            .ok("The kept versions the caller may see, newest first.", "StoredQueryVersions");
    }}

    routes! { p, tag = "Dashboards" => {
        GET "/api/v1/dashboards" => "listServerDashboards", "List server dashboards"
            .resp("200", "Result.", Some(media_content([("application/json", any_object("Result."))])))
            .errors(&[400, 403, 404, 409, 412]);

        GET "/api/v1/dashboards/{id}" => "getServerDashboard", "Get server dashboard"
            .query("owner", string(), "Administrator override for a private dashboard.")
            .header("Sparkles-Dashboard-Owner", string(), "Administrator override for a private dashboard.")
            .resp("200", "Result.", Some(media_content([("application/json", any_object("Dashboard.")), ("application/yaml", any_object("Dashboard."))])))
            .errors(&[400, 403, 404, 409, 412]);

        PUT "/api/v1/dashboards/{id}" => "putServerDashboard", "Put server dashboard"
            .query("owner", string(), "Administrator override for a private dashboard.")
            .header("Sparkles-Dashboard-Owner", string(), "Administrator override for a private dashboard.")
            .header("If-Match", string(), "Current dashboard ETag.")
            .header("If-None-Match", string(), "Use * to create only.")
            .query("message", string(), "Change message for this revision.")
            .body(true, "Definition or request.", media_content([("application/json", any_object("Request.")), ("application/yaml", any_object("Request."))]))
            .resp("200", "Result.", Some(media_content([("application/json", any_object("Result."))])))
            .errors(&[400, 403, 404, 409, 412]);

        DELETE "/api/v1/dashboards/{id}" => "deleteServerDashboard", "Delete server dashboard"
            .query("owner", string(), "Administrator override for a private dashboard.")
            .header("Sparkles-Dashboard-Owner", string(), "Administrator override for a private dashboard.")
            .header("If-Match", string(), "Current dashboard ETag.")
            .header("If-None-Match", string(), "Use * to create only.")
            .no_content("Deleted.")
            .errors(&[400, 403, 404, 409, 412]);

        GET "/api/v1/dashboards/{id}/versions" => "listServerDashboardVersions", "List server dashboard versions"
            .query("owner", string(), "Administrator override for a private dashboard.")
            .header("Sparkles-Dashboard-Owner", string(), "Administrator override for a private dashboard.")
            .resp("200", "Result.", Some(media_content([("application/json", any_object("Result."))])))
            .errors(&[400, 403, 404, 409, 412]);

        GET "/api/v1/datasets/{ds}/dashboards" => "listDatasetDashboards", "List dataset dashboards"
            .resp("200", "Result.", Some(media_content([("application/json", any_object("Result."))])))
            .errors(&[400, 403, 404, 409, 412]);

        GET "/api/v1/datasets/{ds}/dashboards/{id}" => "getDatasetDashboard", "Get dataset dashboard"
            .query("owner", string(), "Administrator override for a private dashboard.")
            .header("Sparkles-Dashboard-Owner", string(), "Administrator override for a private dashboard.")
            .resp("200", "Result.", Some(media_content([("application/json", any_object("Dashboard.")), ("application/yaml", any_object("Dashboard."))])))
            .errors(&[400, 403, 404, 409, 412]);

        PUT "/api/v1/datasets/{ds}/dashboards/{id}" => "putDatasetDashboard", "Put dataset dashboard"
            .query("owner", string(), "Administrator override for a private dashboard.")
            .header("Sparkles-Dashboard-Owner", string(), "Administrator override for a private dashboard.")
            .header("If-Match", string(), "Current dashboard ETag.")
            .header("If-None-Match", string(), "Use * to create only.")
            .query("message", string(), "Change message for this revision.")
            .body(true, "Definition or request.", media_content([("application/json", any_object("Request.")), ("application/yaml", any_object("Request."))]))
            .resp("200", "Result.", Some(media_content([("application/json", any_object("Result."))])))
            .errors(&[400, 403, 404, 409, 412]);

        DELETE "/api/v1/datasets/{ds}/dashboards/{id}" => "deleteDatasetDashboard", "Delete dataset dashboard"
            .query("owner", string(), "Administrator override for a private dashboard.")
            .header("Sparkles-Dashboard-Owner", string(), "Administrator override for a private dashboard.")
            .header("If-Match", string(), "Current dashboard ETag.")
            .header("If-None-Match", string(), "Use * to create only.")
            .no_content("Deleted.")
            .errors(&[400, 403, 404, 409, 412]);

        GET "/api/v1/datasets/{ds}/dashboards/{id}/versions" => "listDatasetDashboardVersions", "List dataset dashboard versions"
            .query("owner", string(), "Administrator override for a private dashboard.")
            .header("Sparkles-Dashboard-Owner", string(), "Administrator override for a private dashboard.")
            .resp("200", "Result.", Some(media_content([("application/json", any_object("Result."))])))
            .errors(&[400, 403, 404, 409, 412]);

        POST "/api/v1/dashboards/validate" => "validateDashboard", "Validate a dashboard"
            .body(true, "Definition or request.", media_content([("application/json", any_object("Request.")), ("application/yaml", any_object("Request."))]))
            .resp("200", "Result.", Some(media_content([("application/json", any_object("Result."))])))
            .errors(&[400, 403, 404, 409, 412]);

        POST "/api/v1/datasets/{ds}/view-explain" => "explainView", "Check incremental view eligibility"
            .param("branch")
            .body(true, "Definition or request.", media_content([("application/json", any_object("Request."))]))
            .resp("200", "Result.", Some(media_content([("application/json", any_object("Result."))])))
            .errors(&[400, 403, 404, 409, 412]);

        POST "/api/v1/datasets/{ds}/dashboard-query" => "runDashboardTarget", "Read a dashboard target"
            .param("branch")
            .param("at")
            .body(true, "Definition or request.", media_content([("application/json", any_object("Request."))]))
            .resp("200", "Result.", Some(media_content([("application/x-sparkles+json", any_object("Result."))])))
            .errors(&[400, 403, 404, 409, 412]);
    }}

    routes! { p, tag = "Views", see = "incremental-views" => {
        GET "/$/views/{ds}" => "listViews", "List views"
            .param("branch")
            .doc("The dataset's incremental views with their state: `building`, `current`, `behind` with the commits it lags, `suspended` with a reason, or `failed`.")
            .ok("The views without their plans.", "ViewList");

        GET "/$/views/{ds}/{name}" => "getView", "Get a view"
            .param("branch")
            .ok("The view with its state and its plan, each operator marked `incremental` or `recompute`.", "View")
            .errors(&[404]);

        PUT "/$/views/{ds}/{name}" => "putView", "Define a view"
            .header("If-None-Match", string(), "Use * to create only.")
            .doc("Compiles the query, keeps the definition and starts the first evaluation as a task in `/api/v1/server/tasks`. Needs `admin` on the dataset. A query outside the incremental fragment is refused with `400 not-incremental`, and an option that this release does not support with `400 unsupported-option`. A `graph` view needs `declassify: true` where the policy restricts reads (`403 declassify-required`), and its graph must be empty and belong to no other view (`409 view-graph`). Cancelling the task suspends the view until a rebuild.")
            .json_req("ViewDefinition")
            .ok("Replaced.", "View")
            .created("Created.", "View")
            .errors(&[400, 403, 409, 412]);

        DELETE "/$/views/{ds}/{name}" => "deleteView", "Delete a view"
            .doc("Removes the view and its state. Needs `admin` on the dataset. The triples that a `graph` view wrote stay in its graph, which then belongs to no view, unless `dropGraph` is set. Setting it needs `admin` on every branch of the dataset.")
            .query("dropGraph", boolean().default_val(false), "Also delete the triples of a `graph` view's output graph on every branch.")
            .no_content("Deleted.")
            .errors(&[403, 404, 409]);

        POST "/$/views/{ds}/{name}/rebuild" => "rebuildView", "Rebuild a view"
            .doc("Evaluates the view again from scratch as a task, and lifts a suspension. Needs `admin` on the dataset.")
            .accepted("The rebuild's task.", "ViewTask")
            .errors(&[404]);

        GET "/$/view-graphs/{ds}" => "listViewGraphs", "List the graphs of views"
            .doc("The output graphs of `graph` views, and the graphs that a view without `declassify` wrote. Needs `admin` on every branch of the dataset.")
            .ok("The graphs in IRI order.", "ViewGraphList");

        POST "/$/view-graphs/{ds}/declassify" => "declassifyViewGraph", "Declassify the graph of a view"
            .doc("Removes the mark of a graph that a view without `declassify` wrote. While a policy restricts reads of the dataset, only its administrators read a marked graph, now and in past commits, also after the view is deleted. The audit log records the graph and the administrator. Needs `admin` on every branch of the dataset. The graph of a view that would mark it again is refused with `409 view-graph`.")
            .json_req("ViewGraphRequest")
            .ok("The graph without its mark.", "ViewGraph")
            .errors(&[400, 403, 404, 409]);

        GET "/{ds}/live/ws" => "liveQueryWebSocket", "Live queries over WebSocket"
            .doc("Send JSON with a unique string id and query, optionally after (commit:N) and coalesceMs. For a query whose rows have an order, a message that completes an answer carries `resume`, the `after` value that continues from it. Send the id and unsubscribe set to true to stop. Each reply carries id, event (snapshot, diff, reset or error) and data with the same fields as the server-sent event. Only a complete page sequence advances the resume commit. Each subscription uses one live query slot.")
            .see("live-queries")
            .resp("101", "Switching to WebSocket.", None)
            .errors(&[400, 403, 404]);

        GET "/{ds}/live" => "liveQuery", "Live query"
            .doc("A SELECT, ASK or CONSTRUCT query that a view could be, as server-sent events: `snapshot` pages of the result, then a `diff` after each commit that changes it, `reset` when the server evaluated the query again, and `error` when the stream ends. Each event's id is a commit, and a query whose rows have an order adds a token of the order after a dot.")
            .see("live-queries")
            .q_str("query", "The query.")
            .q_str("after", "Resume after this commit (`commit:N`, or `commit:N.ORDER` with the whole id of an ordered stream's event): the first event is the change since it, or a `reset`.")
            .query("coalesceMs", int0().default_val(0), "Merge the diffs of commits that arrive within this many milliseconds.")
            .hdr_str("Last-Event-ID", "Resume after the event with this id.")
            .resp("200", "The events.", Some(media_content([("text/event-stream", string())])))
            .errors(&[400, 403, 429]);
    }}

    for (m, id, summary) in [
        (GET, "runStoredQuery", "Run a stored query"),
        (
            POST,
            "runStoredQueryPost",
            "Run a stored query or update (POST)",
        ),
    ] {
        let mut o = op(m.clone(), "/{ds}/queries/{name}", id, "SPARQL", summary)
            .doc("The query's parameters are request parameters by name (`minAge=40` or `$minAge=40`), and a list parameter repeats its name or takes a JSON array. The run takes the parameters of `/api/v1/datasets/{ds}/sparql`, and `version`. A stored update runs only with `POST`, and a `GET` of one answers `405`. It needs write through the update endpoint and runs as `/api/v1/datasets/{ds}/update` does, with its `dryRun`, `receipt`, `validate`, `branch` and USING parameters, `ifHead` (the head commit the write expects), `ifVersion` and `ifDigest` (the definition it expects) and `message`, and it answers as `/api/v1/datasets/{ds}/update` does. Its `preconditions` are checked on the head with the writer lock held, and a failed one answers `412`. They read the whole dataset, so a caller limited to some graphs gets `403`. An update with `review` answers `409` with code `review-required` on `main`, except for a dry run. A definition with a `metric` answers a `MetricResult` as JSON, of its newest approved version when `version` is absent. It takes `by`, and it refuses other formats, dataset clauses and reasoning choices with `400`. It ignores `receipt=true` and returns no read receipt. A metric without an approved version answers `409`, and data that does not fit its grain or its measure answers `422`. A JSON body holds parameter values (and `by`) only, and its limit is `--max-update-body-mb` for a stored update and `--max-query-body-mb` for a query. A form `version` that names a definition of the other kind than the URI's answers `409`. A stored GraphQL query takes its operation's variables as parameters, needs read through the graphql endpoint, takes the parameters of `/api/v1/datasets/{ds}/graphql` and answers with a GraphQL response. One that no longer fits the installed schema answers `409`.")
            .see("stored-queries")
            .params(&["format", "queryReasoningCompat", "reasoningProfile", "maxDerived", "nocache", "at", "send", "execution"])
            .q_int("version", "Run an older version.")
            .query("by", strings(), "A metric: the dimensions to group by, repeated or separated by commas.")
            .hdr_str("Sparkles-Query-Digest", "Run only the saved read with this digest. A mismatch or an update returns 412.")
            .hdr_str("Sparkles-Query-Owner", "The owner of the private query to run, such as `user:bob`. Only an admin names another owner.");
        o = progress_header(o);
        let ver_hdr = hdr("The version run.", int());
        let digest_hdr = hdr("The digest of the definition run.", string());
        if m == POST {
            o = write_params(o)
                .params(&[
                    "ifMatch",
                    "ifNoneMatch",
                    "memoryMb",
                    "maxRows",
                    "maxRowsProduced",
                    "aggregateErrors",
                ])
                .query(
                    "using-graph-uri",
                    strings(),
                    "A stored update: `USING` graphs.",
                )
                .query(
                    "using-named-graph-uri",
                    strings(),
                    "A stored update: `USING NAMED` graphs.",
                )
                .q_int(
                    "ifHead",
                    "A stored update: write only while this commit is the head.",
                )
                .q_int(
                    "ifVersion",
                    "A stored update: write only while the definition is at this version.",
                )
                .q_str(
                    "ifDigest",
                    "A stored update: write only while the definition has this digest.",
                )
                .q_str("message", "A stored update: the commit message.")
                .body(
                    false,
                    "Parameter values.",
                    media_content([
                        ("application/json", any_obj().open_obj()),
                        ("application/x-www-form-urlencoded", any_obj().open_obj()),
                    ]),
                );
            let mut content = query_results();
            if let Some(cm) = content.as_object_mut() {
                cm.insert("application/json".into(), props! { "schema": any_of([sref("UpdateResult"), sref("Receipt"), sref("DryRunReport"), sref("MetricResult"), graphql_body()]) });
                cm.insert(
                    "application/graphql-response+json".into(),
                    props! { "schema": graphql_body() },
                );
                cm.insert(
                    "application/x-sparkles+json".into(),
                    props! { "schema": any_of([sref("SparklesResult"), sref("UpdateResult")]) },
                );
                cm.insert("application/rdf-patch".into(), text());
            }
            let headers = commit_headers()
                .extra("Sparkles-Query-Digest", digest_hdr)
                .extra("Sparkles-Query-Version", ver_hdr)
                .extra("Sparkles-Read-Receipt", super::read_receipt_header());
            o = o
                .resp_h("200", "A stored query's results, the values of a metric, a stored GraphQL query's response, or a stored update's statistics with a receipt or a dry run's report when asked.", Some(content), headers)
                .errors(&[400, 403, 404, 405, 408, 409, 412, 413, 415, 422, 507])
                .pipe(stored_graphql_errors)
                .pipe(super::write_source);
        } else {
            let mut content = query_results();
            if let Some(cm) = content.as_object_mut() {
                cm.insert(
                    "application/json".into(),
                    props! { "schema": any_of([sref("MetricResult"), graphql_body()]) },
                );
                cm.insert(
                    "application/graphql-response+json".into(),
                    props! { "schema": graphql_body() },
                );
            }
            o = o
                .params(&["timeout", "receipt"])
                .resp_h(
                    "200",
                    "The results, the values of a metric, or a stored GraphQL query's response.",
                    Some(content),
                    headers! {
                        "Sparkles-Query-Digest": digest_hdr,
                        "Sparkles-Query-Version": ver_hdr,
                        "Sparkles-Read-Receipt": super::read_receipt_header(),
                    },
                )
                .errors(&[400, 403, 404, 405, 408, 409, 412, 422, 507])
                .pipe(stored_graphql_errors);
        }
        p.add(o);
    }
}

pub(super) fn mappings(p: &mut Paths) {
    let text_kinds = || {
        media_content([
            ("text/turtle", string()),
            ("application/yaml", string()),
            ("application/csvm+json", string()),
            ("application/sparql-query", string()),
        ])
    };
    routes! { p, tag = "Stored mappings", see = "stored-mappings" => {
        GET "/$/mappings/{ds}" => "listStoredMappings", "List stored mappings"
            .ok("The mappings without their text.", "StoredMappingList");

        GET "/$/mappings/{ds}/{name}" => "getStoredMapping", "Get a stored mapping"
            .doc("The mapping with its text and metadata, or the text alone when `Accept` names the kind's media type.")
            .q_int("version", "An older version, while it is kept.")
            .resp_h("200", "The mapping.", Some(text_kinds().extra("application/json", props! { "schema": sref("StoredMapping") })), headers! { "ETag" => "`\"v<N>\"`" })
            .errors(&[404]);

        PUT "/$/mappings/{ds}/{name}" => "putStoredMapping", "Store a mapping"
            .doc("Stores the mapping text as the next version, after parsing and checking it. `Content-Type` names the kind: `text/turtle` for R2RML and RML, `application/yaml` for YARRRML, `application/csvm+json` for CSVW metadata and `application/sparql-query` for a CONSTRUCT template. A connection the server does not declare is a warning. `If-Match: \"v<N>\"` stores only over version N, and `If-None-Match: *` only when the mapping does not exist.")
            .params(&["ifMatch", "ifNoneMatch", "commitMessage"])
            .q_enum("kind", &["rml", "yarrrml", "csvw", "template"], "The kind, instead of the media type.")
            .q_str("description", "A description of at most 1024 bytes.")
            .body(true, "The mapping text.", text_kinds())
            .ok("Stored as a new version, or unchanged (`changed: false`).", "StoredMapping")
            .created("Created.", "StoredMapping")
            .errors(&[400, 409, 412, 415]);

        DELETE "/$/mappings/{ds}/{name}" => "deleteStoredMapping", "Delete a stored mapping"
            .param("ifMatch")
            .no_content("Deleted with its versions.")
            .errors(&[404, 412]);

        GET "/$/mappings/{ds}/{name}/versions" => "listStoredMappingVersions", "List the versions of a stored mapping"
            .ok("The kept versions, newest first.", "StoredMappingVersions")
            .errors(&[404]);

        POST "/{ds}/mappings/{name}/run" => "runStoredMapping", "Run a stored mapping"
            .doc("Runs the mapping over the file parts its sources name and the server's connections, and commits once. `mode=replace` replaces the constant graphs the mapping writes in that commit, and is `400` with code `mapping-graphs-unknown` for a template graph map. The commit message defaults to `mapping NAME (version V)`, and the mapping records the run.")
            .q_enum("mode", &["add", "replace"], "Add the triples (the default), or replace the graphs the mapping writes.")
            .q_int("version", "Run an older version.")
            .q_str("graph", "Write every triple into this graph. A mapping whose graph maps name another graph is `400` with code `mapping-graph-conflict`.")
            .q_str("base", "The base IRI of generated relative IRIs.")
            .q_bool("lookup", "A CONSTRUCT template: read the dataset's head while mapping.")
            .q_enum("csvwErrors", &["strict", "warn"], "CSVW errors fail the request by default. The warn mode reports recoverable errors and uses CSVW defaults.")
            .q_enum("csvwMode", &["minimal", "standard"], "A CSVW mapping: standard mode.")
            .q_enum("csvwCheck", &["keys", "none"], "A CSVW mapping: check primary and foreign keys.")
            .param("ifMatch")
            .body(false, "The files the mapping reads, each a part whose file name is the one the mapping names.", media_content([(
                "multipart/form-data",
                open_schema! { "file": array(string().extra("contentMediaType", "application/octet-stream")) },
            )]))
            .pipe(write_params)
            .ok("The run's counts, with the commit receipt when asked for.", "MappingRun")
            .accepted("The mapping is still running after ten seconds. Poll the task for progress and counts. Previews and anonymous callers that read only some graphs receive a synchronous response.", "Task")
            .pipe(write_errors)
            .errors(&[404]);
    }}
}

/// One error of a GraphQL response, as `GqlError::to_json` writes it.
fn graphql_error() -> J {
    open_schema! {
        *"message": string() => "What went wrong, for people.",
        "locations": array(obj_schema! { *"line": int(), *"column": int() }) => "The places in the document.",
        "path": array(any_of([string(), int()])) => "The response field that the error belongs to.",
        *"extensions": open_schema! { *"code": string() => "A machine-readable reason, such as `STORED_QUERY_INVALID`." },
    }
}

/// The body of a GraphQL response, whichever its media type.
fn graphql_body() -> J {
    obj_schema! {
        "data": nullable("object").open_obj(),
        "errors": array(graphql_error()),
        "extensions": any_obj().open_obj(),
    }
    .desc("A GraphQL response: `data`, `errors` with `extensions.code`, and `extensions.sparkles` with the commit read and, with `explain=true`, each fetch group's SPARQL, rows and time.")
}

/// The body of a refused GraphQL request, which always has `errors`.
fn graphql_refusal() -> J {
    graphql_body()
        .extra("required", J::Array(vec!["errors".into()]))
        .desc("A GraphQL response of a refused request: `errors` with `extensions.code`.")
}

/// The refusals of a stored query's run. The body is a GraphQL response when the query is
/// a GraphQL one, and the error of the other queries otherwise.
fn stored_graphql_errors(mut o: Op) -> Op {
    for (status, description) in [
        ("400", "A parse error, a bad parameter or a malformed body."),
        ("408", "The request ran out of time."),
        (
            "409",
            "The request conflicts with the current state, or a stored GraphQL query does not fit the installed schema.",
        ),
        (
            "422",
            "A metric's data does not fit it, or a GraphQL request does not validate.",
        ),
        ("507", "The request needs more than a budget allows."),
    ] {
        let error = if status == "507" {
            "BudgetError"
        } else {
            "Error"
        };
        let content = media_content([
            ("application/json", any_of([sref(error), graphql_refusal()])),
            ("application/graphql-response+json", graphql_refusal()),
        ]);
        o = o.resp(status, description, Some(content));
    }
    o
}

fn graphql_response() -> J {
    let schema = graphql_body();
    media_content([
        ("application/graphql-response+json", schema.clone()),
        ("application/json", schema),
    ])
}

pub(super) fn graphql(p: &mut Paths) {
    let config = || {
        json_media(any_obj().open_obj().desc(
            "The configuration: `sdl` (the mapping schema), `dataGraph`, `reasoning`, `introspection`, `persistedOnly`, `mutations` and `limits`, with the version's `version`, `parent`, `created`, `author`, `message`, `datasetCommit` and `digest`.",
        ))
    };
    for (m, id, summary) in [
        (GET, "graphqlGet", "Run a GraphQL query"),
        (POST, "graphqlPost", "Run a GraphQL query or mutation"),
    ] {
        let mut o = op(m.clone(), "/{ds}/graphql", id, "GraphQL", summary)
            .doc("Runs a GraphQL document against the dataset's installed schema, as the GraphQL over HTTP draft defines it. `GET` takes `query`, `operationName` and `variables` (JSON) in the query string and runs queries only. The parameters `at`, `timeout`, `reasoning`, `nocache`, `explain` and the budget overrides of `/api/v1/datasets/{ds}/sparql` apply. The response is `application/graphql-response+json` when the client accepts it, else `application/json`; a document that does not validate answers `422` under the first and `200` under the second. `extensions` with `{\"sparkles\": {\"storedQuery\": \"NAME\"}}` runs the stored GraphQL query NAME in place of a document. When the schema sets `persistedOnly`, a caller without `admin` runs dataset-visible stored queries only, and another document fails with `PERSISTED_QUERY_REQUIRED`.")
            .see("graphql")
            .params(&["timeout", "reasoning", "nocache", "at"])
            .q_bool("explain", "Add each fetch group's SPARQL, rows and time to `extensions.sparkles.plan`.");
        if m == GET {
            o = o
                .q_str("query", "The GraphQL document.")
                .q_str("operationName", "The operation to run.")
                .q_str("variables", "The variables as a JSON object.")
                .q_str(
                    "extensions",
                    "The extensions as a JSON object, such as a stored query's name.",
                )
                .resp(
                    "409",
                    "The stored query does not fit the installed schema.",
                    Some(graphql_response()),
                );
        } else {
            o = o.body(
                true,
                "A GraphQL request: `query`, `operationName`, `variables` and `extensions` as JSON, or the document alone as `application/graphql`.",
                media_content([
                    ("application/json", obj_schema! {
                        "query": nullable("string") => "The document. A request that names a stored query leaves it out.",
                        "operationName": nullable("string"),
                        "variables": nullable("object"),
                        "extensions": nullable("object"),
                    }),
                    ("application/graphql", text()),
                ]),
            )
            .doc("Runs a GraphQL document as `GET` does, from the body. When the configuration has `mutations`, a mutation runs as one write transaction. It needs `write` through the `update` endpoint and takes the write parameters of `/api/v1/datasets/{ds}/update`, and `extensions.sparkles.receipt` has the commit receipt. A mutation that is refused answers with the status of an update and a GraphQL error. `dryRun=true` answers with the preview document of a dry run.")
            .params(&["ifMatch", "commitMessage", "dryRun", "validate"])
            .resp("409", "The stored query does not fit the installed schema, or a mutation conflicts with the state of the dataset.", Some(graphql_response()))
            .resp("412", "`If-Match` names another head than the one the mutation would change.", Some(graphql_response()));
        }
        let o = o
            .resp_h("200", "The response, with or without execution errors.", Some(graphql_response()), commit_headers())
            .resp("400", "A malformed request, or a document that does not parse.", Some(graphql_response()))
            .resp("404", "No such dataset, no schema installed, or no such stored query.", Some(graphql_response()))
            .resp("422", "A document that does not validate, or over a limit (`application/graphql-response+json`).", Some(graphql_response()))
            .errors(&[405, 408, 503, 507]);
        p.add(if m == POST { o.errors(&[415]) } else { o });
    }

    routes! { p, tag = "GraphQL", see = "graphql" => {
        GET "/{ds}/graphql/schema" => "graphqlApiSchema", "Get the API schema"
            .doc("The schema clients see, as SDL, without the mapping directives.")
            .resp("200", "The API schema.", Some(media_content([("text/plain", string())])))
            .errors(&[404]);

        GET "/$/graphql/{ds}" => "getGraphqlConfig", "Get the GraphQL configuration"
            .param("branch")
            .q_int("version", "An older version, while it is kept.")
            .resp_h("200", "The configuration with its version.", Some(config()), headers! { "ETag" => "`\"v<N>\"`" })
            .errors(&[404]);

        PUT "/$/graphql/{ds}" => "putGraphqlConfig", "Install a GraphQL schema"
            .param("branch")
            .doc("Checks the mapping schema and installs it as the next version. The body is the configuration as JSON, with an optional `message`, or the SDL alone as `application/graphql`, which keeps the other fields. The answer has `changed` and `warnings`, such as a non-null field no write-time guard backs. `If-Match: \"v<N>\"` installs only over version N, and `If-None-Match: *` only when none is installed. A schema that breaks stored GraphQL queries answers `409` and names them.")
            .params(&["ifMatch", "ifNoneMatch", "commitMessage"])
            .q_bool("force", "Install the schema although stored GraphQL queries do not fit it. Their runs answer `409` until they fit again.")
            .body(true, "", media_content([
                ("application/json", any_obj().open_obj().extra("required", J::Array(vec!["sdl".into()]))),
                ("application/graphql", text()),
            ]))
            .resp("200", "Installed as a new version, or unchanged (`changed: false`).", Some(config()))
            .resp("201", "Installed.", Some(config()))
            .errors(&[400, 409, 412]);

        DELETE "/$/graphql/{ds}" => "deleteGraphqlConfig", "Remove the GraphQL configuration"
            .param("branch")
            .doc("While stored GraphQL queries fit the schema the answer is `409`, which names them.")
            .param("ifMatch")
            .q_bool("force", "Remove the schema although stored GraphQL queries need it.")
            .no_content("Removed with its versions.")
            .errors(&[404, 409, 412]);

        GET "/$/graphql/{ds}/versions" => "listGraphqlVersions", "List the versions of the GraphQL configuration"
            .param("branch")
            .ok_inline("The kept versions, newest first.", any_obj().open_obj());

        GET "/$/graphql/{ds}/draft" => "draftGraphqlSchema", "Draft a mapping schema"
            .param("branch")
            .doc("Drafts a mapping schema for review, from SHACL shapes (`source=shapes`: the write-time guard's, or the graph `shapesGraph`) or from the data (`source=observed`, with the selection of `/api/v1/datasets/{ds}/schema/shapes`). Nothing is installed.")
            .q_enum("source", &["shapes", "observed"], "Shapes when there is a shapes graph or a SHACL guard, else observed.")
            .q_str("shapesGraph", "A named graph of SHACL shapes.")
            .query("support", num(), "Observed: the share of instances a constraint must hold for (default 1).")
            .q_str("graph", "Observed: `default`, `union` or a graph IRI.")
            .q_str("class", "Observed: only these classes (repeatable).")
            .q_int("minInstances", "Observed: skip classes with fewer instances.")
            .q_enum("format", &["sdl", "json"], "`json` for the decisions behind the draft.")
            .param("timeout")
            .resp("200", "The draft.", Some(media_content([
                ("text/plain", string()),
                ("application/json", any_obj().open_obj()),
            ])))
            .errors(&[400]);
    }}
}

fn cypher_answer() -> J {
    let position = || obj_schema! { *"line": int1(), *"column": int1() };
    let answer = obj_schema! {
        "data": obj_schema! {
            *"fields": strings(),
            *"values": array(array(any())),
        },
        *"notifications": array(obj_schema! {
            *"code": string(),
            *"severity": string(),
            *"message": string(),
            "position": position(),
        }.desc("A warning, such as `unknown-name`, `multi-valued-property`, `path-multiplicity` or `hint-ignored`.")),
        "sparql": string(),
        "algebra": string(),
        "plan": sref("PlanNode"),
        "meta": any_obj(),
    }
    .desc("Cypher JSON. A node is `{elementId, labels, properties}`, a relationship `{elementId, type, startNodeElementId, endNodeElementId, properties}`, and a path an array that alternates them. `EXPLAIN` answers with `sparql`, `algebra`, `plan` and `notifications` alone, and `PROFILE` adds the first three.");
    media_content([
        ("application/json", answer),
        ("application/sparql-results+json", sref("SparqlResults")),
        ("application/x-sparkles+json", sref("SparklesResult")),
        ("application/sparql-results+xml", string()),
        ("text/csv", string()),
        ("text/tab-separated-values", string()),
    ])
}

fn cypher_error() -> J {
    json_media(all_of([
        sref("Error"),
        obj_schema! {
            "code": string(),
            "openCypher": obj_schema! { *"type": string(), *"detail": string() },
            "feature": string(),
            "candidates": strings(),
        }
        .desc("A refused query. `code` is stable, `openCypher` names the error as the openCypher TCK does, and `feature` or `candidates` add to some codes."),
    ]))
}

fn cypher_settings() -> J {
    let names = || map_of(uri());
    closed_schema! {
        "namespace": uri() => "The namespace of names without a prefix.",
        "names": closed_schema! {
            "labels": names(),
            "types": names(),
            "keys": names(),
        } => "Names that stand for IRIs, for each role.",
        "languages": strings() => "Language tags in order of preference.",
        "multiValued": string_enum(&["first", "error"]) => "What a property with several values gives.",
        "maxPathLength": int1() => "The greatest upper bound of a variable-length pattern, at most the server's `--cypher-max-path-length`.",
    }
    .desc("The Cypher settings of a dataset.")
}

pub(super) fn cypher(p: &mut Paths) {
    for (m, id, summary) in [
        (GET, "cypherGet", "Run a Cypher query (GET)"),
        (POST, "cypherPost", "Run a Cypher query (POST)"),
    ] {
        let mut o = op(m.clone(), "/{ds}/cypher", id, "Cypher", summary)
            .doc("Runs one read-only openCypher query. `GET` and a form body take `query` and `parameters` (JSON) as parameters. A JSON body has `query` (or `statement`) and `parameters`, and may hold any other parameter of the operation. The parameters and budgets of `/api/v1/datasets/{ds}/sparql` apply, with the same access control. `Accept` or `format` chooses Cypher JSON, a SPARQL results format or `application/x-sparkles+json`. A query that starts with `EXPLAIN` is planned and not run, and `PROFILE` adds the plan with its counts.")
            .see("cypher")
            .params(&[
                "defaultGraphUri",
                "format",
                "timeout",
                "queryReasoning",
                "reasoningProfile",
                "maxDerived",
                "at",
                "nocache",
                "memoryMb",
                "spillMb",
                "maxRows",
                "maxRowsProduced",
                "maxResultMb",
            ])
            .q_str("languages", "Language tags in order of preference, separated by commas, for a property with several strings.")
            .q_enum("multi-valued", &["first", "error"], "What a property with several values gives: its least value with a notification, or a `422`.")
            .q_str("namespace", "The namespace of names without a prefix, in place of the dataset's.")
            .q_bool("strict", "Refuse a query whose answer could differ from openCypher's.");
        if m == GET {
            o = o
                .q_req_str("query", "The Cypher query.")
                .q_str("parameters", "The query's parameters as a JSON object.");
        } else {
            let json = open_schema! {
                "query": string() => "The Cypher query.",
                "statement": string() => "Another name of `query`.",
                "parameters": nullable("object"),
            };
            let form = open_schema! {
                *"query": string(),
                "parameters": string() => "The query's parameters as a JSON object.",
            };
            o = o.body(
                true,
                "The query and its parameters.",
                media_content([
                    ("application/json", json),
                    ("application/x-www-form-urlencoded", form),
                ]),
            );
        }
        let o = o
            .resp_h("200", "The rows, or the plan of `EXPLAIN`.", Some(cypher_answer()), commit_headers())
            .resp("400", "A malformed request, or a query that is refused.", Some(cypher_error()))
            .resp("422", "A property has several values under `multi-valued=error` (`cypher-multi-valued-property`).", Some(cypher_error()))
            .resp("406", "No acceptable result format.", None)
            .errors(&[408, 410, 413, 503, 507]);
        p.add(if m == POST { o.errors(&[415]) } else { o });
    }

    routes! { p, tag = "Cypher", see = "cypher" => {
        GET "/$/cypher/{ds}" => "getCypherSettings", "Get the Cypher settings"
            .ok_inline("The settings in effect.", cypher_settings());

        PUT "/$/cypher/{ds}" => "putCypherSettings", "Replace the Cypher settings"
            .doc("Replaces the settings. A member the body leaves out takes its default. The change makes no commit.")
            .json_inline_body(true, "", cypher_settings())
            .ok_inline("The settings in effect.", cypher_settings())
            .errors(&[400, 409]);
    }}
}

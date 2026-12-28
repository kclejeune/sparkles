//! The admin bodies described member by member: history and snapshots, stored queries,
//! the full-text, vector and spatial indexes, reasoning, write-time validation, and
//! backup repositories and backups. They follow the TypeScript-style definitions of
//! `docs/API.md`, and `openapi::contract_tests` checks them against the bodies a server
//! returns.

use super::*;

/// A disabled index can have diagnostics when its settings failed to load.
/// Keep these fields on this variant so clients can narrow by `enabled`.
fn disabled() -> J {
    obj_schema! {
        *"enabled": const_val(false),
        "state": string(),
        "degradedIndexes": sref_array("DegradedIndex"),
    }
}

/// `{include?, exclude?}` of the indexes' graph scopes.
fn graph_scope() -> J {
    obj_schema! {
        "include": one_of([const_val("all"), strings()]),
        "exclude": strings(),
    }
}

/// `{at, ms, …}` of an index's last build.
fn last_build(count: &str) -> J {
    obj_schema! { *"at": string(), *"ms": num(), count: int() }
}

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    history(put);
    queries(put);
    views(put);
    algorithms(put);
    indexes(put);
    reasoning(put);
    validation(put);
    quality(put);
    backups(put);
}

// ---------------------------------------------------------------- history --

fn history(put: &mut dyn FnMut(&str, J)) {
    let retention = obj_schema! {
        "keepCommits": nullable("integer"),
        "keepAge": types_of(&["string", "integer", "null"]) => "`7d`, or seconds.",
        "maxBytes": types_of(&["integer", "string", "null"]) => "A number, or `10GiB` in a PUT.",
    };
    let change_log = obj_schema! {
        *"enabled": boolean(),
        "first": nullable("integer"),
        "last": nullable("integer"),
        *"segments": int(),
        *"bytes": int(),
        *"pending": int(),
        *"maxBytes": int(),
        *"settings": obj_schema! {
            "enabled": nullable("boolean"),
            "keepCommits": nullable("integer"),
            "keepAge": types_of(&["string", "integer", "null"]),
            "maxBytes": types_of(&["integer", "string", "null"]),
        },
        "error": nullable("string"),
    };
    put_obj! { put, "HistoryStatus", "The retention window, the kept generations, the change log and the history cache.", "named-snapshots-and-retention" => {
        *"dataset": string(),
        *"datasetId": string(),
        *"head": int(),
        "oldestReconstructable": nullable("integer"),
        *"reconstructable": array(obj_schema! { *"from": int(), *"to": int() }) => "The commits whose states are kept.",
        "reconstructableFromLog": or_null(array(obj_schema! { *"from": int(), *"to": int() })) => "The other commits that a read rebuilds from the change log. `null` when its index cannot be read.",
        *"bytes": int() => "Disk of the kept generations that are not current.",
        *"generations": array(obj_schema! {
            *"name": string(),
            *"baseSeq": int(),
            *"endSeq": int(),
            *"bytes": int(),
            *"current": boolean(),
            *"heldBy": strings() => "`head`, `snapshot:NAME`, `retention`, `backup:NAME`, `clone:NAME`, `branch:NAME`, `branch-base:NAME` or `source-holds`.",
        }),
        *"retention": retention,
        *"schedules": array(obj_schema! { *"prefix": string(), *"every": string(), *"keepLast": int() }),
        *"snapshots": int(),
        *"catalog": obj_schema! {
            "keepCommits": nullable("integer"),
            "keepAge": types_of(&["string", "integer", "null"]),
            *"firstRetained": int(),
        },
        "changeLog": or_null(change_log),
        *"cache": obj_schema! {
            *"entries": int(),
            *"bytes": int(),
            *"hits": int(),
            *"misses": int(),
            *"materializations": int(),
        },
    }};
    put_obj! { put, "NamedSnapshot", "A named snapshot: the commit it pins and its expiry.", "named-snapshots-and-retention" => {
        *"name": string(),
        *"ref": string() => "`snapshot:NAME`.",
        *"seq": int(),
        *"commit": or_null(sref("Commit")),
        *"created": string(),
        *"expires": nullable("string"),
        *"note": nullable("string"),
        "generation": nullable("string"),
        *"reconstructable": boolean(),
        *"warm": boolean() => "Kept materialized.",
        "textBytes": int() => "Disk bytes held by the snapshot's full-text index.",
    }};
    put_obj! { put, "SnapshotList", "A dataset's named snapshots.", "named-snapshots-and-retention" => {
        *"dataset": string(),
        *"datasetId": string(),
        *"head": int(),
        *"snapshots": sref_array("NamedSnapshot"),
    }};
    put_obj! { put, "HistoryChanges", "The recorded changes that match a history query, in N-Triples syntax.", "history-queries" => {
        *"dataset": string(),
        *"datasetId": string(),
        *"head": int(),
        *"from": int(),
        *"to": int(),
        *"truncated": boolean(),
        *"changes": array(obj_schema! {
            *"op": string_enum(&["add", "remove"]),
            *"subject": string(),
            *"predicate": string(),
            *"object": string(),
            *"graph": nullable("string") => "`null` for the default graph.",
            *"commit": int(),
            *"timestamp": string(),
            *"kind": string(),
            "author": string(),
            "message": string(),
        }) => "Empty with `periods=true`.",
        "periods": array(obj_schema! {
            *"subject": string(),
            *"predicate": string(),
            *"object": string(),
            *"graph": nullable("string") => "`null` for the default graph.",
            *"from": nullable("integer") => "The commit that added the quad, `null` when it is not known.",
            *"fromUnknown": boolean() => "The quad held before the first commit it can be followed from.",
            *"to": nullable("integer") => "The last commit whose state had the quad. `null` while it still holds at `head`, and when the end is not known.",
            *"toUnknown": boolean() => "A commit whose changes are not recorded came while the quad held, so its removal may have been missed.",
        }) => "With `periods=true`: the ranges of commits during which each quad held.",
        *"unrecorded": array(obj_schema! {
            *"from": int(),
            *"to": int(),
            *"reason": string_enum(&["before-log", "bulk", "gap"]),
        }),
    }};
}

// ---------------------------------------------------------- stored queries --

fn queries(put: &mut dyn FnMut(&str, J)) {
    put_obj! { put, "OperatorProgress", "What one operator of a query has done so far.", "live-query-progress" => {
        *"id": string() => "The operator's path in the plan, such as `0.1.2`.",
        *"state": string_enum(&["waiting", "running", "done", "skipped"]),
        *"rows": int() => "The rows it has produced.",
        *"batches": int() => "The batches it has handed to its parent.",
        "startedMs": num() => "When it was first asked for a row, since the query started.",
        *"selfMs": num() => "The time spent in the operator itself.",
        *"totalMs": num() => "The time spent in the operator and those below it.",
        "cpuMs": num() => "The processor time of the thread that ran the operator itself.",
        "memoryBytes": int() => "The query memory it holds.",
        "memoryPeakBytes": int(),
        "spilledBytes": int() => "The bytes it wrote to spill files.",
        "fraction": num() => "How much of its index range a scan has read, from 0 to 1.",
        "overEstimate": num() => "How many times its estimate its rows are, once that is 10.",
    }};
    put_obj! { put, "QueryHotspot", "An operator that takes a large part of a query's time.", "live-query-progress" => {
        *"id": string(),
        *"operator": string(),
        *"selfMs": num(),
        *"share": num() => "Its part of the time of all operators so far, from 0 to 1.",
        *"hot": boolean() => "Whether the share is over one half.",
    }};
    put_obj! { put, "RunningQuery", "One active query. The members from `plan` on belong to a query that was sent with `Sparkles-Progress: true` and are absent from the list.", "datasets-admin" => {
        *"id": string() => "The query ID. The server assigns a fresh ID for anonymous requests and concurrent reuse of X-Request-Id in one access scope.",
        *"registration": string() => "A server-issued identifier for this particular execution.",
        *"principal": string(),
        *"dataset": string(),
        *"branch": string(),
        *"startedAt": string(),
        *"elapsedMs": int(),
        *"state": string_enum(&["running", "cancelling", "ended"]) => "`ended` for a query with progress, for 60 seconds after its end.",
        *"phase": string_enum(&["planning", "executing", "sorting", "aggregating", "streaming"]) => "What the query is doing now.",
        *"rowsEmitted": int() => "Solutions, or triples of a graph query, that the executor has handed to the response so far.",
        *"memoryBytes": int() => "Bytes charged to the budget of the whole query, including the graph view that its access policy prepared, at its last resource check.",
        "memoryLimitBytes": int() => "The query's memory budget. Absent when it has none.",
        "metadata": string() => "The transaction metadata of a Bolt client, as text of at most 2 KiB. Absent for other queries.",
        "timeoutMs": int() => "The query's timeout. Absent when it has none. Over HTTP it counts from the start of execution and excludes time spent waiting for the client, so elapsedMs can exceed it. Over Bolt it is the time left when the query opened, and it includes the pauses of the client.",
        "plan": sref("CursorPlan") => "The planned tree while the query runs, and the executed one afterwards.",
        "nodes": sref_array("OperatorProgress") => "The operators, each before those below it.",
        "hotspots": sref_array("QueryHotspot") => "At most five operators, the one with the most time of its own first.",
        "rowsSent": int() => "The solutions or triples handed to the response.",
        "operatorMemoryBytes": int() => "The part of the query memory that the operators hold.",
        "spilledBytes": int(),
        "outcome": string_enum(&["ok", "cancelled", "timeout", "budget", "error"]) => "How the query ended.",
    }};
    let version = obj_schema! {
        *"version": int(),
        *"created": string(),
        *"digest": string() => "SHA-256 of the definition.",
        "datasetCommit": int(),
        "author": string(),
    };
    let condition = obj_schema! {
        "ask": string() => "An ASK query. The parameters of the update bind in it.",
        "shapes": string() => "SHACL shapes in Turtle.",
        *"message": string() => "What a refused run answers.",
    };
    put_obj! { put, "Metric", "The metric that the rows of a stored SELECT query are the facts of. A run answers one `MetricResult`.", "governed-metrics" => {
        *"aggregate": string_enum(&["sum", "count", "avg", "min", "max"]) => "How the measures of the facts combine.",
        "measure": string() => "The variable of the number of a fact. A `count` has none.",
        "unit": string() => "The unit of the value, such as `EUR`.",
        *"grain": strings().max_items(8) => "The variables that identify one fact.",
        "fanOut": string_enum(&["refuse", "allocate"]) => "What a run does with a fact that falls into several groups: `refuse` the run (the default), or `allocate` the fact evenly over its groups, for a `sum` or a `count`.",
        "dimensions": strings().max_items(16) => "The variables a run may group by.",
        "aliases": strings().max_items(32) => "Other names of the metric, which Ask matches.",
        "review": string_enum(&["none", "independent"]) => "Who may approve a version. With `independent`, an approval repeats the draft before it and has another author.",
        "status": string_enum(&["draft", "approved", "deprecated"]) => "Where the version is in its life, `draft` by default. A run that names no version uses the newest approved one.",
        "view": string() => "An incremental `table` view of the same query, which a run on the head may read in place of evaluating the query.",
    }};
    let row = obj_schema! {
        *"dimensions": any_object("The value of each dimension as in SPARQL JSON results, or null."),
        *"value": nullable("string") => "The lexical form of the value, or null when no facts have one.",
        *"datatype": nullable("string") => "The datatype IRI of the value.",
        *"facts": int() => "The number of facts in the row.",
    };
    put_obj! { put, "MetricResult", "The values of a governed metric, with the version of its definition and the commit they were computed on.", "governed-metrics" => {
        *"dataset": string(),
        *"metric": string() => "The name of the metric.",
        *"version": int() => "The version of the definition that ran.",
        *"digest": string() => "The digest of that version.",
        *"status": string_enum(&["draft", "approved", "deprecated"]) => "The status of that version.",
        *"commit": int() => "The dataset commit the values were computed on.",
        *"aggregate": string_enum(&["sum", "count", "avg", "min", "max"]),
        *"unit": nullable("string"),
        *"measure": nullable("string"),
        *"grain": strings(),
        *"fanOut": string_enum(&["refuse", "allocate"]),
        *"by": strings() => "The dimensions of the run.",
        *"rows": array(row) => "The values in the order of the dimensions, at most 10,000.",
        *"truncated": boolean() => "Whether the metric has more rows than the run returned.",
        *"source": string_enum(&["facts", "view"]) => "Whether the run evaluated the query or read the view.",
        "view": string() => "The view the run read.",
        *"restricted": boolean() => "Whether the caller reads only some graphs of the dataset, so that the values cover those graphs alone.",
        "parameters": any_object("The bound parameters in SPARQL syntax."),
    }};
    let members = props! {
        "name": string(),
        "dataset": string(),
        "query": string(),
        "description": string(),
        "language": string_enum(&["sparql", "graphql"]) => "The language of the text, `sparql` by default. A GraphQL definition's parameters are the variables of its operation.",
        "operationName": string() => "GraphQL: the operation to run, when the document has several.",
        "kind": string_enum(&["SELECT", "ASK", "CONSTRUCT", "DESCRIBE", "UPDATE"]) => "The SPARQL form of the definition. A GraphQL definition has none.",
        "visibility": string_enum(&["dataset", "private"]) => "`dataset` (the default) for every reader of the dataset, or `private` for its owner and the dataset's admins.",
        "owner": string() => "The owner of a private definition, the caller's name with its kind such as `user:bob`, set by the server from the caller. A PUT ignores it.",
        "parameters": any_object("The parameters by name, with their types and defaults. A parameter with `list: true` takes several values, between `minItems` and `maxItems` (at most 1,000 by default)."),
        "results": string() => "The format of runs that ask for none: `json`, `xml`, `csv` or `tsv`, or `turtle`, `ntriples`, `jsonld` or `rdfxml` for graphs. Not valid for updates.",
        "mcp": boolean() => "Whether the MCP server offers it as a tool.",
        "questions": strings().max_items(20) => "Example questions the query answers, at most 500 characters each. The MCP tool similar_queries ranks queries by them.",
        "preconditions": array(condition).max_items(16) => "Conditions of a stored update, checked in order on the head it would change. Each has a `message` and exactly one of `ask`, an ASK query that must answer true, and `shapes`, SHACL shapes in Turtle that the dataset must conform to. A failed one answers `412` with its message.",
        "review": boolean() => "Whether a stored update is staged for review: a run on `main` answers `409` with code `review-required`, and a run on a branch commits there.",
        "metric": sref("Metric"),
        "version": version,
        "changed": boolean() => "On a PUT: whether a new version was stored.",
    };
    put_obj! { put, "StoredQuery", "A stored query or update definition, as reads and PUT responses give it, with `name`, `dataset`, `kind`, `owner` and `version`.", "stored-queries" => {
        req: ["query"],
        ..members.clone(),
    }};
    put_obj! { put, "StoredQueryInput", "A stored query or update definition as a PUT sends it, with its text as `query` or `document` and the optional members. The server sets `name`, `dataset`, `owner` and `version`, and ignores them in the body.", "stored-queries" => {
        ..members.clone(),
        "query": string() => "The SPARQL text or the GraphQL document. A definition has `query` or `document`, not both.",
        "document": string() => "Another name of `query`, for a GraphQL document.",
        "kind": string_enum(&["query", "update", "SELECT", "ASK", "CONSTRUCT", "DESCRIBE", "UPDATE"]) => "`query` (the default) or `update`. The SPARQL forms that reads give are accepted too, so a definition read back can be stored again.",
    }};
    let mut brief = members;
    brief.as_object_mut().expect("an object").remove("query");
    let mut graphql = brief.clone();
    // no stored GraphQL definition has any of these
    for member in ["kind", "metric", "preconditions", "results", "review"] {
        graphql.as_object_mut().expect("an object").remove(member);
    }
    put_obj! { put, "StoredQueryList", "A dataset's stored queries, without their text.", "stored-queries" => {
        *"dataset": string(),
        *"queries": array(obj(&["name", "kind", "version"], brief.clone())) => "The SPARQL definitions.",
        "graphql": array(obj(&["name", "language", "version"], graphql)) => "The GraphQL definitions, when there are any.",
    }};

    let mapping_version = obj_schema! {
        *"version": int(),
        "parent": int(),
        *"created": string(),
        "author": string(),
        "message": string(),
        "datasetCommit": int() => "The dataset's head when the version was saved.",
        *"digest": string() => "Hex SHA-256 over the parent's digest and the definition.",
    };
    let mapping = props! {
        "name": string(),
        "dataset": string(),
        "kind": string_enum(&["rml", "yarrrml", "csvw", "template"]),
        "description": string(),
        "text": string() => "The mapping text. Listings leave it out.",
        "version": mapping_version.clone(),
        "summary": obj_schema! {
            *"kind": string(),
            "vocabulary": string() => "R2RML, RML (rml.io), RML-Core or YARRRML.",
            *"triplesMaps": int(),
            *"files": strings(),
            *"connections": strings() => "The connections it reads. An empty name is an R2RML mapping's default connection.",
            "graphs": nullable("array").extra("items", string()) => "The graphs its graph maps name, `default` for the default graph, or null when one is not constant.",
            *"warnings": strings(),
        },
        "lastRun": obj_schema! {
            *"time": string(),
            *"version": int(),
            *"mode": string_enum(&["add", "replace"]),
            "commit": int(),
            *"quads": int(),
            *"rows": int(),
            "warnings": strings(),
            "author": string(),
        },
        "changed": boolean() => "On a PUT: whether a new version was stored.",
    };
    put_obj! { put, "StoredMapping", "A stored mapping, with the summary of its check and its last run.", "stored-mappings" => {
        req: ["name", "kind", "version"],
        ..mapping.clone(),
    }};
    put_obj! { put, "StoredMappingList", "A dataset's stored mappings, without their text.", "stored-mappings" => {
        *"dataset": string(),
        *"mappings": array(obj(&["name", "kind", "version"], mapping)),
        "warning": string(),
    }};
    put_obj! { put, "StoredMappingVersions", "The kept versions of a stored mapping, newest first.", "stored-mappings" => {
        *"dataset": string(),
        *"name": string(),
        *"versions": array(mapping_version),
    }};
    put_obj! { put, "MappingRun", "What a stored mapping's run made and committed.", "stored-mappings" => {
        *"mapping": string(),
        *"version": int(),
        *"mode": string_enum(&["add", "replace"]),
        *"rows": int(),
        *"quads": int() => "The quads the mapping made, before the load removed duplicates.",
        "count": int() => "The quads the commit added.",
        *"warnings": strings(),
        "reports": array(map_of(J::Bool(true))),
    }};
}

// ------------------------------------------------------------------ views --

fn views(put: &mut dyn FnMut(&str, J)) {
    put_obj! { put, "ViewDefinition", "A view's definition. Table views select branches by name or glob. keepCommits retains recent changes in memory within the view budget.", "incremental-views" => {
        "query": string() => "A SELECT or CONSTRUCT query; the dataset's prefixes apply.",
        "storedQuery": string() => "A stored query by name, in place of `query`.",
        "mode": string_enum(&["table", "graph"]) => "`table`, the default, keeps the rows with the view. `graph` writes the triples of a CONSTRUCT query to a named graph.",
        "graph": string() => "The graph that a `graph` view writes, `urn:x-sparkles:view:{name}` by default. Only the view changes it.",
        "principal": string() => "The user whose view of the dataset the query reads; the definer by default.",
        "provenance": string_enum(&["none", "count", "why", "lineage"]),
        "maintenance": string_enum(&["async", "commit"]) => "`async` maintains the view after each commit is published. `commit` maintains it inside the commit, so no reader sees a commit without it.",
        "onFailure": string_enum(&["suspend", "reject"]) => "What a failed pass of a view maintained at commit does. `suspend` publishes the write and suspends the view. `reject` refuses the write with `409 view-maintenance` and needs `maintenance` `commit`.",
        "declassify": boolean() => "Release the output of a `graph` view to whoever may read its graph. A dataset whose policy restricts reads requires it.",
        "branches": strings(),
        "memoryBytes": int1() => "The budget of the view's state.",
        "keepCommits": int0(),
    }};
    let members = props! {
        "name": string(),
        "dataset": string(),
        "definition": sref("ViewDefinition"),
        "state": string_enum(&["building", "current", "behind", "suspended", "failed"]),
        "commits": int() => "With `behind`: the commits it lags.",
        "reason": string() => "With `suspended`: why.",
        "code": string() => "With `failed`: `view-failed`.",
        "error": string() => "With `failed`: why. An unexpected failure has a fixed message, and the server's log holds its cause.",
        "commit": int() => "The commit its rows reflect.",
        "outputGraph": string() => "The graph that a `graph` view writes.",
        "outputCommit": int() => "The last commit that changed that graph since the dataset was opened.",
        "columns": strings(),
        "rows": int() => "Its rows, multiplicities counted.",
        "stateBytes": int(),
        "passes": int(),
        "skipped": int() => "Passes its footprint skipped.",
        "passMs": num(),
        "recomputeMs": num() => "Time spent in its recompute nodes.",
        "evaluation": string_enum(&["incremental", "recompute"]) => "`recompute` when every relevant commit evaluates the whole query again, as with an unsupported inference rewrite. Absent while the view has no circuit.",
        "evaluationReason": string() => "With `recompute`: why the whole query is evaluated again.",
        "plan": any_object("The view's plan: each node has its `operator`, its `mode` (`incremental` or `recompute`), its `vars`, a `detail` that gives a recompute node's reason, and its `children`."),
        "task": string() => "On a PUT: the task of the first evaluation.",
    };
    put_obj! { put, "View", "A view with its state.", "incremental-views" => {
        req: ["name", "definition", "state"],
        ..members.clone(),
    }};
    let mut brief = members;
    brief.as_object_mut().expect("an object").remove("plan");
    put_obj! { put, "ViewList", "A dataset's views without their plans.", "incremental-views" => {
        *"dataset": string(),
        *"views": array(obj(&["name", "state"], brief)),
    }};
    let graph = props! {
        "dataset": string(),
        "graph": string() => "The graph's IRI.",
        "view": string() => "The view that writes it. Absent once that view is gone.",
        "undeclassified": boolean() => "Whether a view without `declassify` wrote it, and nobody declassified it since.",
    };
    put_obj! { put, "ViewGraph", "A graph that a view writes or wrote.", "incremental-views" => {
        req: ["graph", "undeclassified"],
        ..graph.clone(),
    }};
    let mut listed = graph;
    listed.as_object_mut().expect("an object").remove("dataset");
    put_obj! { put, "ViewGraphList", "The graphs of a dataset's views.", "incremental-views" => {
        *"dataset": string(),
        *"graphs": array(obj(&["graph", "undeclassified"], listed)),
    }};
    put_obj! { put, "ViewGraphRequest", "The graph to declassify.", "incremental-views" => {
        *"graph": string() => "The graph's IRI.",
    }};
    put_obj! { put, "ViewTask", "A view's rebuild and the task that runs it.", "incremental-views" => {
        *"dataset": string(),
        *"name": string(),
        *"task": string(),
    }};
}

// -------------------------------------------------------- graph algorithms --

fn algorithms(put: &mut dyn FnMut(&str, J)) {
    let predicate = one_of([
        string(),
        obj_schema! { *"iri": string(), "direction": string_enum(&["forward", "backward", "undirected"]) },
    ])
    .desc("An IRI (a prefixed name in a run request), or an object with the direction this predicate is read in.");
    put_closed! { put, "AlgoProjectionDefinition", "The edges of a projection. Without `predicates` every predicate between resources counts, except `rdf:type`. An empty `predicates` list is refused.", "graph-algorithms" => {
        "predicates": array(predicate),
        "direction": string_enum(&["forward", "backward", "undirected"]),
        "nodeClasses": strings(),
        "weight": string() => "The property of an edge's reifier that holds its weight.",
        "defaultWeight": num(),
        "aggregate": string_enum(&["none", "sum", "max", "count"]),
    }};
    put_obj! { put, "AlgoProjection", "A named projection of a dataset. A PUT sends the definition, or this object with its `definition` member.", "graph-algorithms" => {
        *"name": string(),
        *"revision": int() => "1 for a new projection, one more for each replacement. A projection created again after a delete continues from the revision it had.",
        *"updated": string(),
        "author": string(),
        *"definition": sref("AlgoProjectionDefinition"),
    }};
    put_obj! { put, "AlgoProjectionList", "A dataset's named projections. A server administrator also sees `cache`, the size of the cache of built projections, which every dataset shares.", "graph-algorithms" => {
        *"dataset": string(),
        *"projections": sref_array("AlgoProjection"),
        "cache": obj_schema! { *"bytes": int(), *"entries": int() },
        "warning": string() => "Why `algo.json` could not be read. The list is then empty and refuses changes.",
    }};
    put_closed! { put, "AlgoExportRequest", "The projection to export. An empty object exports every predicate between resources, except `rdf:type`, of the default graph.", "graph-algorithms" => {
        "projection": one_of([string(), sref("AlgoProjectionDefinition")]) => "The name of a stored projection, or a definition.",
        "graph": string() => "The IRI of the named graph to read in place of the default graph.",
    }};
    put_closed! { put, "AlgoRequest", "A run of one algorithm. With `write` the results are written to a graph in batched commits. Without it, `nodes`, `keep`, `async` and `top` make it a view-only run.", "graph-algorithms" => {
        *"algorithm": string_enum(&["pageRank", "betweenness", "wcc", "scc", "labelPropagation", "louvain", "leiden", "nodeSimilarity", "triangleCount", "clustering", "kCore", "bfs", "sssp", "fastRP", "node2vec"]),
        "projection": one_of([string(), sref("AlgoProjectionDefinition")]) => "The name of a stored projection, or a definition.",
        "params": any_object("The parameters of the algorithm, named as in `algo:` without the prefix, such as `maxIterations`, `seed` or `topK`."),
        "nodes": strings().max_items(20000) => "View-only runs. The IRIs of the nodes whose rows the answer holds. The whole result is computed, and each community or component row also carries `communitySize`, its size in the whole projection.",
        "keep": boolean() => "View-only runs. Keep the whole result in the server's cache of view-only results, keyed by branch, commit, the caller's view and the request without `nodes`, `keep`, `async` and `top`.",
        "async": boolean() => "View-only runs with `keep`. Run as an `algo-view` task and answer `202`, or join the task of a run with the same key.",
        "top": int_range(1, 20000) => "View-only runs. Only the rows with the highest values of the first numeric output, such as `score`.",
        "write": closed_schema! {
            *"graph": string(),
            "mode": string_enum(&["replace", "merge"]),
            *"predicates": map_of(string()) => "The predicate that each output is written with, such as `{\"score\": \"ex:rank\"}`.",
            "batchSize": int(),
            "atomic": boolean(),
        },
    }};
}

// ----------------------------------------------------------------- indexes --

fn indexes(put: &mut dyn FnMut(&str, J)) {
    put_obj! { put, "TextConfig", "The full-text index's configuration.", "full-text-search" => {
        "predicates": one_of([const_val("all"), strings()]),
        "entities": obj_schema! {
            *"fields": array(obj_schema! {
                *"name": string(), *"predicates": strings(), "analyzer": string(),
                "boost": num(), "b": num(),
            }),
            "bm25f": obj_schema! { "k1": num(), "b": num() },
            "maxTextBytes": int(),
        } => "Additional fields of each subject and graph for text:entity.",
        "graphs": graph_scope(),
        "maxTextBytes": int(),
        "maxHits": int(),
        "docstoreCompression": string_enum(&["zstd", "lz4", "none"]),
        "languages": one_of([
            const_val("all"),
            strings(),
            map_of(string()).desc("A language tag's analyzer, such as `english`, `english-lucene`, `cjk` or `ja-dict`."),
        ]),
        "dictionaries": map_of(string()).extra("readOnly", true) => "The SHA-256 of the installed dictionary of each dictionary analyzer the index uses. The server fills it in when the index is configured.",
    }};
    put(
        "TextStatus",
        any_of([
            disabled(),
            obj_schema! {
                *"enabled": const_val(true),
                *"state": string_enum(&["ready", "stale", "rebuilding", "failed"]),
                *"docs": int(),
                *"seq": int() => "The commit the index reflects.",
                *"storeSeq": int(),
                *"epoch": int(),
                *"diskBytes": int(),
                *"segments": int(),
                *"config": sref("TextConfig"),
                "pendingConfig": sref("TextConfig"),
                *"formatVersion": int(),
                "lastRebuild": last_build("docs"),
                "code": string() => "`index-failed` when a build or an update of the index failed.",
                "message": string(),
            },
        ])
        .doc(
            "The full-text index's configuration and state, or `{enabled: false}`.",
            "full-text-search",
        ),
    );

    let hnsw = obj_schema! { "m": int(), "efConstruction": int(), "efSearch": int(), "nodes": int(), "layers": int() };
    let embedding_config = obj_schema! {
        "url": string() => "The endpoint. Required unless `provider` is set.",
        "provider": string() => "A provider of the model configuration, instead of `url` and `apiKey`.",
        *"model": string(),
        "apiKey": map_of(string()) => "`{secret: NAME}`, or `{env}` and `{file}` locally.",
        "sendDimensions": boolean(),
        "predicates": strings(),
        "languages": strings(),
        "classes": strings(),
        "query": string(),
        "combine": boolean(),
        "inputPrefix": string(),
        "queryPrefix": string(),
        "queryText": boolean(),
        "batchSize": int(),
        "maxInputChars": int(),
        "chunking": obj_schema! { *"size": int(), "overlap": int(), "unit": string_enum(&["chars", "tokens"]) },
        "requestsPerMinute": int(),
        "tokensPerMinute": int(),
        "maxRetries": int(),
        "timeoutSecs": num(),
    };
    put_obj! { put, "VectorIndexConfig", "A vector index's configuration. Without a dimension, the index takes that of the loaded local embedding model it names, else that of the vectors its predicate already holds.", "vector-indexes" => {
        *"predicate": string(),
        "dimension": int(),
        "metric": string_enum(&["cosine", "dot", "euclidean"]),
        "model": string(),
        "hnsw": one_of([const_val(false), obj_schema! { "m": int(), "efConstruction": int(), "efSearch": int() }]),
        "exactThreshold": int(),
        "quantization": one_of([
            string_enum(&["f32", "f16", "sq8", "i8", "bq", "binary", "pq"]),
            obj_schema! {
                *"mode": string_enum(&["f32", "f16", "sq8", "i8", "bq", "binary", "pq"]),
                "rerankK": int(), "sq8Rescore": boolean(), "subspaces": int(), "bits": int(),
            },
        ]),
        "embedding": embedding_config.clone(),
    }};
    put_obj! { put, "VectorIndexStatus", "One vector index: its configuration and state.", "vector-indexes" => {
        *"name": string(),
        *"predicate": string(),
        *"dimension": int(),
        *"metric": string_enum(&["cosine", "dot", "euclidean"]),
        "model": string(),
        *"state": string_enum(&["ready", "building", "failed", "over-budget"]),
        "progress": num(),
        "code": string() => "With `failed`: `index-failed`. With `over-budget`: `over-budget`.",
        "message": string() => "What `code` means. The server's log holds the cause of a failed build.",
        *"generation": string(),
        *"rows": int(),
        *"overlay": obj_schema! { *"inserts": int(), *"deletes": int(), *"indexed": int(), *"pending": int(), *"overBudget": boolean() },
        *"skipped": obj_schema! { *"malformed": int(), *"wrongDimension": int(), *"zeroNorm": int() },
        *"memory": obj_schema! { *"segmentBytes": int(), *"hnswBytes": int(), *"residency": string_enum(&["heap", "mmap"]) },
        *"hnsw": or_null(hnsw),
        *"exactThreshold": int(),
        "files": obj_schema! { *"bytes": int(), *"opened": boolean() },
        "lastBuild": obj_schema! { *"at": string(), *"ms": num(), "rows": int(), "carried": boolean() },
        "embedding": obj_schema! {
            *"state": string_enum(&["idle", "scanning", "embedding", "backoff", "paused", "disabled"]),
            *"model": string(),
            *"endpoint": string(),
            *"backlog": int(),
            "scan": obj_schema! { *"done": int(), *"total": int() },
            *"appliedSeq": int(),
            *"headSeq": int(),
            "embedded": int(),
            "requests": int(),
            "failed": int(),
            "lastError": obj_schema! {
                *"at": string(),
                "code": string_enum(&["transient", "auth", "refused", "fatal", "rejected", "read", "write"]),
                *"message": string(),
                "subject": string(),
            },
            "retryAt": string(),
            "lastBatch": obj_schema! { *"at": string(), *"inputs": int(), *"ms": num() },
            "config": embedding_config,
            "local": any_object("For a provider of the local kind, the model's entry of `local` in `GET /api/v1/server/models`."),
        },
    }};
    put_obj! { put, "VectorStatus", "The vector indexes and the predicates packed without one.", "vector-indexes" => {
        *"budgetBytes": int(),
        *"usedBytes": int(),
        *"generation": string(),
        *"indexes": sref_array("VectorIndexStatus"),
        "state": string(),
        "degradedIndexes": sref_array("DegradedIndex"),
        *"predicates": array(obj_schema! {
            *"predicate": string(),
            *"bytes": int(),
            *"malformed": int(),
            *"dimensions": array(obj_schema! { *"dimension": int(), *"vectors": int() }),
        }),
    }};

    put_obj! { put, "GeoConfig", "The spatial index's configuration.", "geosparql" => {
        "predicates": strings(),
        "featureLinks": strings(),
        "graphs": graph_scope(),
        "distance": string_enum(&["geodesic", "haversine"]),
        "maxGeometryBytes": int(),
        "maxVertices": int(),
        "wgs84": boolean(),
        "queryRewrite": boolean(),
        "formatVersion": int(),
    }};
    put(
        "GeoStatus",
        any_of([
            disabled(),
            obj_schema! {
                *"enabled": const_val(true),
                *"state": string_enum(&["ready", "building", "failed", "over-budget"]),
                "progress": num(),
                "code": string() => "With `failed`: `index-failed`. With `over-budget`: `over-budget`.",
                "message": string() => "What `code` means. The server's log holds the cause of a failure.",
                *"generation": string(),
                *"commit": int(),
                *"rows": obj_schema! { *"base": int(), *"overlay": int(), *"tail": int(), "wgs84": int() },
                *"literals": int(),
                *"skipped": obj_schema! { *"malformed": int(), *"unknownCrs": int(), *"tooLarge": int(), *"empty": int() },
                *"crs": map_of(int()) => "Literals per CRS IRI.",
                *"memory": obj_schema! { *"treeBytes": int(), *"geometryBytes": int(), *"overlayBytes": int(), *"budgetBytes": int(), "mappedBytes": int() },
                *"config": sref("GeoConfig"),
                *"formatVersion": int(),
                "lastBuild": last_build("rows"),
                "files": obj_schema! { *"bytes": int(), *"opened": boolean() },
            },
        ])
        .doc("The spatial index's configuration and state, or `{enabled: false}`.", "geosparql"),
    );
}

// --------------------------------------------------------------- reasoning --

fn reasoning(put: &mut dyn FnMut(&str, J)) {
    let run = obj_schema! {
        *"method": string_enum(&["full", "incremental"]),
        "fallback": string(),
        *"inferredAdded": int(),
        *"inferredRemoved": int(),
        "changes": obj_schema! {
            "explicitAdded": int(),
            "explicitRemoved": int(),
            "checked": int(),
            "removed": int(),
            "derived": int(),
            "source": string_enum(&["memory", "store"]),
        },
        "peakBytes": int(),
        "baseScans": int(),
        "threads": int(),
        "requestedProfile": string(),
        "resolvedProfile": string(),
        "routerVersion": int1(),
        "routeReasons": strings(),
        "sourceCommit": int(),
        "programDigest": string(),
        "previousProfile": string(),
    };
    put_obj! { put, "ReasoningStatus", "The materialized inferences of a dataset and whether they are current.", "reasoning-status-and-diagnostics" => {
        *"profile": string().examples(json!(["rdfs", "rdfs-simple", "owl-rl", "rules"])),
        "requestedProfile": string().examples(json!(["auto", "rdfs", "rdfs-simple", "owl-rl", "rules"])),
        "resolvedProfile": string().examples(json!(["rdfs", "rdfs-simple", "owl-rl", "rules"])),
        "routerVersion": int1(),
        "routeReasons": strings(),
        "sourceCommit": int() => "The base snapshot commit inspected and read before committing.",
        "programDigest": string() => "Hex digest of the effective resolved program, extras, and input policy.",
        "outsideRlAxioms": int0() => "Exact count of validated OWL axioms outside OWL 2 RL.",
        "promotionCeiling": string(),
        *"inferred": int(),
        *"at": string() => "When the run finished.",
        *"commit": nullable("integer") => "The commit the inferences were materialized at.",
        *"head": int(),
        *"stale": nullable("boolean"),
        *"commitsSince": nullable("integer"),
        "staleReason": string(),
        *"auto": obj_schema! {
            *"enabled": boolean(),
            *"source": string_enum(&["server", "dataset"]),
            "debounceSeconds": num(),
            "maxDelaySeconds": num(),
            "promotionCeiling": string(),
            "scheduledAt": string(),
        },
        *"warnings": strings(),
        "vocabularies": strings(),
        "geoDefaultGeometry": const_val(true),
        "run": run,
        "inputs": obj_schema! {
            *"dataGraphs": strings(),
            "ontologyGraphs": strings(),
            *"imports": string_enum(&["none", "dataset", "fetch"]),
            "locationMapping": array(map_of(string())),
            "skipImports": strings(),
            "maxImports": int_range(0, 1000),
            "policyWarnings": strings(),
        },
        "inputGraphs": strings(),
        "watchedGraphs": strings(),
        "imports": array(obj_schema! { *"iri": string(), "location": string(), "graph": string() }),
        "fetchedImports": strings(),
    }};
}

// -------------------------------------------------------------- validation --

fn validation(put: &mut dyn FnMut(&str, J)) {
    let single = obj_schema! {
        "format": int() => "2 for stored SHACL, 3 for standalone ShEx with one source kind, or 4 for ShEx with a file and graphs. Earlier versions remain readable.",
        "language": string_enum(&["shacl", "shex"]),
        *"mode": string_enum(&["reject", "warn", "off"]),
        "shapes": any_object("SHACL: `{graphs?, inline?, format?}`, stored with `file` and `sha256`."),
        "schema": any_object("ShEx: set `inline`, `graphs`, or both. Copied schemas store `file`, `format`, original-source `sha256` and verified-copy `copySha256`. Guards in a list keep the copy inline."),
        "shapeMap": one_of([string(), array(obj_schema! { *"node": string(), *"shape": string() })]),
        "dataGraph": one_of([string_enum(&["default", "union"]), strings()]),
        "includeInferences": boolean(),
        "threshold": string_enum(&["violation", "warning", "info"]),
        "baseline": string_enum(&["strict", "grandfather"]),
        "timeoutSeconds": num(),
        "reportLimit": int(),
        "record": boolean() => "Record the results each validated commit introduced and resolved. On when absent.",
        "updated": string(),
    };
    put(
        "ValidationConfig",
        single
            .clone()
            .doc("A standalone SHACL or ShEx guard.", "write-time-validation"),
    );
    let guards = sref_array("ValidationConfig").min_items(1).max_items(2);
    put_obj! { put, "CombinedValidationConfig", "A format 4 list with the guards in evaluation order.", "write-time-validation" => {
        *"format": const_val(4),
        *"guards": guards.clone(),
    }};
    let mut props = single["properties"].clone();
    props["guards"] = guards;
    put(
        "ValidationConfigRequest",
        type_schema("object")
            .extra("properties", props)
            .extra(
                "anyOf",
                json!([sref("ValidationConfig"), sref("CombinedValidationConfig")]),
            )
            .doc(
                "A standalone guard or a format 4 list of guards.",
                "write-time-validation",
            ),
    );
    let counts = obj_schema! { "violation": int(), "warning": int(), "info": int() };
    put(
        "ValidationStatus",
        any_of([
            obj_schema! { *"config": null(), "unionDefaultGraph": boolean() },
            obj_schema! {
                *"language": const_val("combined"),
                *"config": sref("CombinedValidationConfig"),
                "unionDefaultGraph": boolean(),
                *"status": obj_schema! {
                    *"guards": array(obj_schema! {
                        *"language": string_enum(&["shacl", "shex"]),
                        *"status": map_of(J::Bool(true)),
                    }),
                },
            },
            obj_schema! {
                *"language": string_enum(&["shacl", "shex"]),
                *"config": sref("ValidationConfig"),
                "unionDefaultGraph": boolean(),
                *"status": obj_schema! {
                    *"mode": string_enum(&["reject", "warn", "off"]),
                    "shapeCount": int(),
                    "baseline": or_null(obj_schema! {
                        "commit": int(),
                        "conforms": boolean(),
                        "blocking": int(),
                        "total": int(),
                        "bySeverity": counts,
                        "millis": num(),
                    }),
                    *"counters": obj_schema! { "passed": int(), "warned": int(), "rejected": int(), "skipped": int(), "bypassed": int() },
                    "lastCheck": nullable("object").open_obj(),
                    *"warnings": strings(),
                    *"recentRejections": array(map_of(J::Bool(true))),
                    "lastFullMillis": num(),
                    "incremental": obj_schema! { "localShapes": int(), "fullShapes": strings() },
                    "associations": int(),
                },
            },
        ])
        .doc("`{language, config, status}`, or `{config: null}` without validation.", "write-time-validation"),
    );
}

/// The quality record: `/api/v1/datasets/{ds}/validation/timeline`, `/results` and `/introduced`.
fn quality(put: &mut dyn FnMut(&str, J)) {
    let language = || string_enum(&["shacl", "shex"]);
    let severities = || {
        obj_schema! { *"violation": int(), *"warning": int(), *"info": int() }
            .desc("Results by severity. ShEx failures count as violations.")
    };
    let counts = || array(obj_schema! { *"group": int(), *"count": int() });
    let keys = || array(obj_schema! { *"key": string(), *"group": int() });
    // `path` is null for a result without one
    let group = || {
        props! {
            *"shape": string() => "The source shape. An anonymous property shape is named by the nearest named shape.",
            *"component": string() => "The SHACL constraint component, or the kind of the first ShEx failure.",
            *"path": nullable("string") => "The result path, or the predicate of the first ShEx failure.",
        }
    };
    let commit = || {
        props! {
            "commit": int(),
            "time": string(),
            "kind": string(),
            "author": string(),
            "message": string(),
        }
    };
    put_obj! { put, "ValidationGroup", "The shape, component and path that results are grouped by.", "data-quality-history" => {
        req: ["shape", "component"],
        ..group(),
    }};
    put_obj! { put, "ValidationTimelineEntry", "What a validated commit introduced and resolved, or a gap in the record. `group` members are positions in the response's `groups`.", "data-quality-history" => {
        req: ["commit"],
        ..commit(),
        "conforms": boolean(),
        "strategy": string_enum(&["full", "incremental"]),
        "bySeverity": severities() => "The results of the state after the commit.",
        "byGroup": counts() => "The largest groups of that state, 200 at most.",
        "introducedCount": nullable("integer") => "Results the commit introduced. Null when they are not known.",
        "resolvedCount": nullable("integer") => "Results the commit resolved. Null when they are not known.",
        "introducedByGroup": counts(),
        "introduced": keys() => "With `keys=true`: the introduced results, 1,000 at most.",
        "resolved": keys() => "With `keys=true`: the resolved results, 1,000 at most.",
        "truncated": boolean() => "The record has counts and not every result of this commit.",
        "base": int() => "The recorded commit this one is compared with, when it is not the one before.",
        "after": int() => "The last commit observed before this one, when the one before was not. The introduced results come from one of the commits after it, up to this one.",
        "start": boolean() => "The first state of the record.",
        "reconfigured": boolean() => "The validation configuration changed since the entry before, which can be of the same commit. The counts compare with the results of the configuration before.",
        "backfilled": boolean() => "Validated by a backfill.",
        "missedBefore": boolean() => "Commits before this one were not recorded.",
        "gap": string_enum(&["bypassed", "unrecorded"]) => "The commit was not validated, or its results were not recorded.",
    }};
    put_obj! { put, "ValidationTimeline", "The recorded commits of a range, oldest first.", "data-quality-history" => {
        *"dataset": string(),
        *"language": language(),
        *"head": int(),
        *"current": boolean() => "The record has the results of the head.",
        *"revision": string() => "Differs after every change of the record, also when a new configuration is recorded for the same commit.",
        *"firstCommit": nullable("integer") => "The first recorded or backfilled commit, whatever the range.",
        *"recordedFrom": nullable("integer") => "Where the record of the validated writes begins.",
        *"more": boolean() => "The range has earlier entries than `limit` returns.",
        *"groups": sref_array("ValidationGroup"),
        *"entries": sref_array("ValidationTimelineEntry"),
    }};
    let introducing = obj(
        &["commit", "count"],
        json!({
            "commit": int(), "count": int(), "time": string(), "kind": string(),
            "author": string(), "message": string(),
            "after": int().desc("The last commit observed without these results, when it is not the one before `commit`. They were introduced after it and no later than `commit`."),
        }),
    );
    put_obj! { put, "ValidationResults", "The recorded results of a commit by group, with the commits that introduced them.", "data-quality-history" => {
        *"dataset": string(),
        *"language": language(),
        *"head": int(),
        *"commit": int(),
        *"validated": int() => "The validated commit that the results come from. Later commits up to `commit` did not touch a validated graph.",
        *"origin": int() => "The first state of the record. Older results have no introducing commit.",
        *"conforms": boolean(),
        *"bySeverity": severities(),
        *"truncated": boolean() => "The state has too many results to follow, and the groups have counts only.",
        *"groups": array(obj_schema! {
            *"shape": string(),
            *"component": string(),
            *"path": nullable("string"),
            *"count": int(),
            "severity": nullable("string"),
            *"introducedIn": array(introducing) => "The latest 100 introducing commits with their results.",
            "introducedInOthers": int() => "Results of earlier introducing commits.",
            *"older": nullable("integer") => "Results older than the record.",
        }),
        "total": int() => "With `focus` or a group: the results that match.",
        "results": array(obj_schema! {
            *"key": string(),
            *"count": int() => "How many results share the key. Above 1 they can differ in what the key leaves out, and `result` is one of them.",
            *"introducedIn": nullable("integer"),
            "introducedAfter": int() => "The last commit observed without the result, when it is not the one before `introducedIn`.",
            "stale": boolean() => "Of several results that shared the key some were resolved, and `result` can be one of those.",
            *"result": any_obj() => "The result as in a SHACL or ShEx JSON report.",
        }) => "With `focus` or a group.",
    }};
    put_closed! { put, "IntroducedRequest", "The results to search for: `keys`, or a `group`'s older results.", "data-quality-history" => {
        "keys": strings().min_items(1).max_items(100),
        "group": sref("ValidationGroup"),
        "language": language(),
    }};
    put_obj! { put, "IntroducedResults", "The commits that introduced results of the head.", "data-quality-history" => {
        *"dataset": string(),
        *"language": language(),
        *"head": int(),
        *"validations": int() => "The past states the search validated.",
        *"more": boolean() => "The group has more older results than one search looks for.",
        *"results": array(obj_schema! {
            *"key": string(),
            *"commit": nullable("integer") => "The first commit seen with the result.",
            "after": nullable("integer") => "The last commit seen without it, when `exact` is false.",
            *"exact": boolean() => "`commit` introduced the result.",
            *"source": types_of(&["string", "null"]) => "`record`, `search`, or null when no readable commit answers.",
            "time": string(),
            "kind": string(),
            "author": string(),
            "message": string(),
        }),
    }};
    put_closed! { put, "BackfillRequest", "The commits to validate. All readable commits before the record by default.", "data-quality-history" => {
        "from": one_of([int0(), string()]) => "A commit number or selector.",
        "to": one_of([int0(), string()]) => "A commit number or selector.",
        "every": int1() => "Validate the last commit and every n-th one before it.",
        "language": language(),
    }};
}

// ----------------------------------------------------------------- backups --

fn backups(put: &mut dyn FnMut(&str, J)) {
    let config_members = props! {
        "name": string(),
        "type": string_enum(&["fs", "s3", "gcs", "azure"]),
        "path": string(),
        "bucket": string(),
        "prefix": string(),
        "region": string(),
        "endpoint": string(),
        "pathStyle": boolean(),
        "allowHttp": boolean(),
        "credentials": obj_schema! {
            *"source": string_enum(&["default", "env", "file", "named"]),
            "accessKeyIdVar": string(),
            "secretAccessKeyVar": string(),
            "sessionTokenVar": string(),
            "path": string(),
            "name": string(),
        } => "Where the credentials come from. Sparkles stores no secrets.",
        "sse": string_enum(&["AES256", "aws:kms"]),
        "kmsKeyId": string(),
        "conditionalWrites": boolean(),
        "readonly": boolean(),
        "maxConcurrency": int(),
        "maxUploadBytesPerSec": int(),
        "maxDownloadBytesPerSec": int(),
    };
    put_obj! { put, "RepositoryConfig", "A repository's settings: name, type, location and limits.", "backup-types" => {
        req: ["name", "type"],
        ..config_members.clone(),
    }};
    put_obj! { put, "RegisterRepositoryRequest", "Repository settings with optional storage requirements pinned at registration.", "backup-types" => {
        req: ["name", "type"],
        ..config_members.clone(),
        "contentDefinedChunking": boolean().default_val(false) => "Require FastCDC chunking of immutable vocabulary files.",
        "s3Policy": closed_schema! {
            "storageClass": string_enum(&["STANDARD", "STANDARD_IA", "ONEZONE_IA", "INTELLIGENT_TIERING", "GLACIER_IR", "GLACIER", "DEEP_ARCHIVE"]),
            "objectLock": closed_schema! {
                *"mode": string_enum(&["GOVERNANCE", "COMPLIANCE"]),
                *"retentionDays": int_range(1, 65535),
                "legalHold": boolean().default_val(false),
            },
        }.extra("minProperties", 1) => "Require the specified S3 storage class, Object Lock settings or both.",
    }};
    put_obj! { put, "TestReport", "The result of a repository's connection test.", "backup-types" => {
        *"ok": boolean(),
        *"conditionalWrites": boolean(),
        *"steps": array(obj_schema! {
            *"step": string_enum(&["create", "create-again", "read", "list", "delete"]),
            *"ok": boolean(),
            *"millis": int(),
            "error": string(),
        }),
    }};
    put_obj! { put, "Repository", "A backup repository with its settings, status and totals.", "backup-types" => {
        req: ["name", "type"],
        ..config_members,
        *"source": string_enum(&["api", "config"]) => "`config`: from `--backup-config`, read-only through the API.",
        *"id": nullable("string"),
        *"status": obj_schema! {
            *"reachable": boolean(),
            *"checked": string(),
            "error": string(),
            "conditionalWrites": boolean(),
            *"singleWriter": boolean(),
        },
        *"stats": or_null(obj_schema! {
            *"backups": int(),
            *"datasets": int(),
            *"storedBytes": int(),
            *"logicalBytes": int(),
            *"dedupRatio": num(),
            *"asOf": string(),
        }),
        *"lastGc": nullable("object").open_obj() => "The last garbage collection's report, with `finished`.",
        *"policies": strings(),
        "test": sref("TestReport"),
    }};
    put_obj! { put, "RepositoryList", "The repositories, in full or in brief.", "backup-routes" => {
        *"repositories": array(any_of([
            sref("Repository"),
            obj_schema! { *"name": string(), *"type": string(), *"readonly": boolean(), *"reachable": boolean() },
        ])),
    }};
    put_obj! { put, "BackupBranch", "The provenance of a branch captured as a standalone dataset. Restores use a fresh identity and reserve its blank-node allocation range.", "backup-types" => {
        *"datasetId": uuid() => "The enclosing dataset's identity.",
        *"id": uuid() => "The captured branch identity, also dataset.id.",
        *"name": string(),
        *"nextOrdinal": int_range(2, 65536),
    }};
    let summary_members = props! {
        "name": string(),
        "repository": string(),
        "dataset": obj_schema! {
            *"name": string(),
            *"id": string(),
            *"type": string_enum(&["persistent", "mem"]),
            "runKind": string_enum(&["multi", "server"]) => "Set for a persistent catalog run. Each member records its own dataset type and commit.",
            "branch": sref("BackupBranch"),
        },
        "commit": obj_schema! { *"seq": int(), *"timestamp": string(), *"quads": int(), *"ref": string() },
        "created": string(),
        "completed": string(),
        "millis": int(),
        "logicalBytes": int(),
        "addedBytes": int(),
        "policy": nullable("string"),
        "run": nullable("string"),
        "note": nullable("string"),
        "sameLineage": boolean(),
        "verified": or_null(obj_schema! {
            *"level": string_enum(&["exists", "data", "restore"]),
            *"status": string_enum(&["ok", "error"]),
            *"at": string(),
        }),
    };
    let summary_required = [
        "name",
        "repository",
        "dataset",
        "commit",
        "created",
        "completed",
        "millis",
        "logicalBytes",
        "addedBytes",
        "policy",
        "run",
        "note",
        "verified",
    ];
    put(
        "BackupSummary",
        obj(&summary_required, summary_members.clone())
            .doc("A backup as listings give it.", "backup-types"),
    );
    let mut full = props! {
        ..summary_members,
        "format": int(),
        "generation": string(),
        "indexFormat": int(),
        "parent": nullable("string"),
        "server": obj_schema! { *"version": string() },
        "files": array(obj_schema! {
            *"path": string(),
            *"kind": string_enum(&["immutable", "append", "meta"]),
            *"size": int(),
            *"sha256": string(),
            *"blobs": array(obj_schema! { *"id": string(), *"size": int() }),
            "chunker": string() => "The content-defined chunker version, when used.",
            "definition": obj_schema! { *"kind": string(), *"format": int(), "required": boolean() }
                .doc("A dataset-managed definition, such as `views/{name}/view.json`: its kind, the version of the definition file, and whether a reader that does not know the kind must refuse the backup (absent: true). Absent for data and settings files.", "backup-types"),
        }),
        "requires": strings() => "Manifest features a reader must know to restore the backup, such as `definitions` when files carry a definition. Absent when the backup needs none.",
        "stats": obj_schema! { "logicalBytes": int(), "addedBytes": int(), "files": int(), "blobs": int(), "newBlobs": int(), "reusedBlobs": int() },
        "derived": obj_schema! { "text": or_null(obj_schema! { *"rebuildOnRestore": boolean() }) },
        "branchesOmitted": int() => "The other branches omitted from this standalone backup (absent when there were none).",
        "retained": array(closed_schema! {
            *"name": string(),
            *"baseSeq": int0(),
            *"endSeq": int0(),
        }) => "Generation names and inclusive commit ranges captured with the pins and retention settings.",
    };
    full["dataset"]["properties"]["nextOrdinal"] = int_range(1, 65536).desc(
        "The first unused branch blank-node ordinal. Restores reserve earlier allocation ranges, including those of merged or deleted branches. Older backups may omit this field.",
    );
    // Members are stored dataset manifests, not repository listing summaries.
    let mut dataset = full["dataset"].clone();
    dataset["properties"]
        .as_object_mut()
        .unwrap()
        .remove("runKind");
    put_obj! { put, "BackupRunMember", "One dataset manifest embedded in a run.", "backup-types" => {
        *"kind": string_enum(&["sparkles-backup"]),
        *"format": int(),
        *"name": string(),
        *"id": uuid(),
        *"repositoryId": uuid(),
        *"dataset": dataset,
        *"commit": obj_schema! {
            *"seq": int(), *"parent": nullable("integer"), *"ref": string(), *"timestamp": string(),
            *"kind": string(), *"inserted": int(), *"deleted": int(), *"quads": int(),
            *"generation": string(), *"bulk": boolean(), *"exact": boolean(), "reconstructed": boolean(),
        },
        *"generation": string(),
        *"indexFormat": int(),
        "indexFeatures": strings(),
        *"created": string(),
        *"completed": string(),
        *"millis": int(),
        *"server": full["server"].clone(),
        *"parent": nullable("string"),
        *"policy": nullable("string"),
        *"run": string(),
        *"note": nullable("string"),
        *"files": full["files"].clone(),
        *"stats": full["stats"].clone(),
        *"derived": full["derived"].clone(),
        *"encryption": or_null(obj_schema! { *"scheme": string(), *"epoch": int() }),
        "branchesOmitted": int(),
        "requires": strings(),
        "retained": full["retained"].clone(),
    }};
    full["members"] = sref_array("BackupRunMember")
        .desc("The datasets published in a format 3 run. Absent when the run has no datasets.");
    let mut required = summary_required.to_vec();
    required.extend(["format", "generation", "files"]);
    put(
        "Backup",
        obj(&required, full).doc(
            "A backup: the summary plus its manifest's files, blobs and upload statistics.",
            "backup-types",
        ),
    );
    put(
        "BackupList",
        any_of([
            obj_schema! { *"backups": sref_array("BackupSummary"), "next": nullable("string") },
            obj_schema! { *"dataset": string(), *"datasetId": string(), *"backups": sref_array("BackupSummary") },
        ])
        .doc("A page of backups, or a dataset's backups in every repository.", "backup-routes"),
    );
}

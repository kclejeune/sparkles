//! `components.schemas`: the bodies of the API as JSON Schema 2020-12.
//!
//! Every body is described member by member: the common types here, the admin bodies in
//! [`admin`], [`server`], [`changes`], [`features`] and [`policies`]. Members that
//! `docs/API.md` calls free-form, such as SHACL results and GeoJSON geometries, stay
//! open objects inside the typed ones.

use super::sref;
use crate::builders::*;
use serde_json::json;

mod admin;
mod assist;
mod catalog;
mod changes;
mod evidence;
mod features;
mod governance;
mod jobs;
mod model_settings;
mod notification_settings;
mod ontology;
mod policies;
mod receipts;
mod replication;
mod server;
mod watches;

fn counts() -> J {
    obj_schema! { *"entries": int(), *"bytes": int(), *"hits": int(), *"misses": int() }
}

pub(super) fn evidence_schemas() -> Map<String, J> {
    let mut schemas = Map::new();
    evidence::put_all(&mut |name, value| {
        schemas.insert(name.to_string(), value);
    });
    schemas
}

pub(super) fn schemas(inputs: &crate::DocumentInputs<'_>) -> Map<String, J> {
    let mut s = Map::new();
    let mut put = |name: &str, v: J| {
        assert!(
            s.insert(name.to_string(), v).is_none(),
            "duplicate OpenAPI schema {name}"
        );
    };

    // ------------------------------------------------------------------ errors --
    let error_properties = props! {
        "error": string() => "What went wrong, for people.",
        "detail": string() => "The whole message when `error` was cut.",
        "line": int() => "1-based line of a syntax error.",
        "column": int() => "1-based column of a syntax error, in characters.",
        "code": string() => "A machine-readable reason, such as `precondition-failed`, `history-gone`, `dataset-restoring` or a backup error code.",
        "commit": int0() => "The resolved commit for a history-gone error. Omitted when pruned time metadata leaves the sequence unknown.",
        "at": string() => "The canonical original selector when a history-gone error cannot resolve its commit.",
        "index": string() => "The unavailable auxiliary index for an index-dependent operation.",
        "state": string() => "The index state, `degraded` when unavailable.",
        "requestId": string() => "The response's `X-Request-Id`.",
    };
    put_open! { put, "Error", "The body of every non-2xx response. Some errors add members of their own." => {
        req: ["error"],
        ..error_properties.clone(),
    }};
    put(
        "BudgetError",
        all_of([
            sref("Error"),
            obj_schema! {
                *"budget": string_enum(&["memory", "result-bytes", "outbound-bytes", "validation-work", "rows", "rows-produced", "dataset-bytes", "server-memory", "spill", "ontology-size"]),
                "limit": int() => "Bytes, or rows for `rows` and `rows-produced`.",
                "requested": int(),
            },
        ])
        .doc("A `507` for a request over one of its budgets. The `server-memory` budget is a `503` with `Retry-After` when the server's query memory pool is in use and a retry can succeed, and a `507` without it when the request needs more than the whole pool. The `spill` budget is the disk a query's spill files may reserve.", "budgets"),
    );

    // ------------------------------------------------------------------ server --
    put_obj! { put, "Limits", "The server's budgets. Zero means unlimited except for `maxOntologyTriples`, where zero allows only an empty terminology." => {
        "timeoutSeconds": num(),
        "updateTimeoutSeconds": num(),
        "maxTimeoutSeconds": num(),
        "queryMemoryBytes": int(),
        "classifyMemoryBytes": int(),
        "maxOntologyTriples": int(),
        "maxResultBytes": int(),
        "maxExportBytes": int(),
        "maxRows": int(),
        "maxRowsProduced": int(),
        "maxDatasetBytes": int(),
        "maxQueryBodyBytes": int(),
        "maxUpdateBodyBytes": int(),
        "maxAdminBodyBytes": int(),
        "maxUploadBytes": int(),
    }};
    let refused_kinds = &[
        "unsupported-format",
        "missing",
        "corrupt",
        "io",
        "locked",
        "invalid",
        "recovery",
        "error",
    ];
    let config_action = obj_schema! {
        *"action": string(),
        *"permission": string(),
        *"domain": string(),
        *"owner": string_enum(&["runtime", "config"]),
        *"writable": boolean(),
        *"reason": any_or_null(obj_schema! { *"code": string(), "scope": string() }),
    };
    let methods = map_of(config_action.clone());
    put_obj! { put, "ServerInfo" => {
        "version": string() => "Left out for anonymous callers when auth is on.",
        "commit": string() => "Source revision or `unknown`. Omitted for anonymous callers.",
        "target": string() => "Build target triple. Omitted for anonymous callers.",
        *"startedAt": date_time(),
        *"uptimeSeconds": num(),
        *"readOnly": boolean(),
        *"locked": strings() => "Configuration domains locked independently of read-only mode.",
        *"datasets": sref_array("DatasetInfo"),
        "limits": sref("Limits"),
        *"auth": obj_schema! { *"enabled": boolean() },
        "capabilities": obj_schema! {
            "config": obj_schema! {
                *"version": int(),
                *"generation": int(),
                *"lockConfig": boolean(),
                *"owners": map_of(string_enum(&["runtime", "config"])),
                *"locked": strings(),
                *"operations": map_of(config_action),
                *"serverSettings": map_of(obj_schema! { *"methods": methods.clone() }),
                *"datasetSettings": map_of(obj_schema! { *"layered": boolean(), *"methods": methods }),
            } => "Configuration ownership and write policy by action and settings kind. Caller permissions still apply.",
            "claims": obj_schema! {
                *"profiles": array(int()) => "The evidence profile versions whose typed operations this build serves.",
                *"propose": string() => "The route template of authenticated claim proposals.",
                *"resolve": string() => "The route template of evidence resolution.",
            },
        } => "Typed operations a client discovers before it uses them. A client of claims proposals must not fall back to an asserting endpoint when `claims` is absent.",
        "startDateTime": string() => "Fuseki's name for `startedAt`.",
        "uptime": num() => "Fuseki's uptime in seconds.",
        "formats": obj_schema! {
            "sparkles": string(),
            "kinds": array(obj_schema! {
                *"id": string(),
                *"files": string(),
                *"marker": string(),
                *"class": string_enum(&["primary", "derived", "config", "archive"]),
                *"writes": int(),
                *"reads": array(int()),
            }),
            "settings": array(obj_schema! {
                *"name": string(),
                *"scope": string_enum(&["dataset", "server"]),
                *"member": string(),
                *"writes": int(),
            }),
            "unmarkedSettings": array(obj_schema! { *"name": string(), *"reason": string() }),
        } => "The on-disk file kinds and settings files, with the version this build writes and the versions it reads (`sparkles migrate --check` prints the same registry). Left out for anonymous callers when auth is on.",
        "refusedDatasets": array(obj_schema! {
            *"name": string(),
            *"reason": string() => "Why the dataset is registered but not served, such as an index format this release does not read or files that do not open. The member lists the refused datasets the caller may read, and all of them for a server administrator, who alone gets the full message, which names paths.",
            "kind": string_enum(refused_kinds),
        }),
        "openingDatasets": strings() => "The datasets the caller may read that startup has not opened yet.",
    }};
    put_obj! { put, "DegradedIndex" => {
        *"index": string() => "The index family, `text`, `geo` or `vector`.",
        "name": string() => "The affected vector index when known, for server administrators.",
        *"reason": string() => "Only a server administrator receives the full diagnostic.",
    }};
    put_obj! { put, "ReadyInfo" => {
        *"status": string_enum(&["starting", "ready", "draining", "degraded"]),
        *"ready": boolean(),
        *"uptimeSeconds": num(),
        *"datasets": array(obj_schema! {
            *"name": string(),
            *"type": string_enum(&["persistent", "mem"]),
            *"state": string() => "`open`, `degraded` when serving without an auxiliary index, `idle` when ready for demand opening, `opening` during recovery or `failed` when the dataset did not open.",
            "degradedIndexes": sref_array("DegradedIndex"),
            "replay": obj_schema! {
                *"bytesScanned": int0(),
                *"totalBytes": int0() => "Physical WAL extent including any preallocated tail.",
            } => "Only during startup replay, omitted for graph-restricted readers.",
            *"ready": boolean(),
            "error": string() => "Why a failed dataset did not open. Only a server administrator reads the whole message, which names paths.",
            "errorKind": string_enum(refused_kinds),
            "generation": string(),
            "walBytes": int(),
            "deltaQuads": int(),
        }),
    }};
    put_obj! { put, "Whoami" => {
        "branch": string() => "The branch used to evaluate dataset grants.",
        *"authEnabled": boolean(),
        *"principal": obj_schema! {
            *"kind": string_enum(&["local", "anonymous", "user", "token", "oidc", "proxy", "cert"]),
            "name": string(),
            "displayName": string(),
            "groups": strings(),
            "owner": string() => "Tokens: the owner, such as `oidc:alice@example.org`.",
        },
        "method": string_enum(&["none", "basic", "bearer", "session", "proxy", "mtls"]),
        "expires": date_time(),
        "csrfToken": string() => "Session, proxy and certificate principals send it as `X-Sparkles-CSRF` on unsafe requests.",
        "tokenId": string(),
        *"server": array(string_enum(&["metrics", "federate", "server-admin"])),
        *"datasets": map_of(sref("Level")) => "The caller's level on each existing dataset it may use.",
        "restricted": map_of(obj_schema! { *"graphs": boolean(), "endpoints": strings() }),
        "canMintTokens": boolean(),
        "logout": boolean(),
        "tokensPolicy": obj_schema! { "defaultTtlSeconds": int(), "maxTtlSeconds": int() },
    }};
    put("Level", string_enum(&["read", "write", "admin"]));

    // ---------------------------------------------------------------- datasets --
    put_open! { put, "DatasetInfo" => {
        "state": string() => "`open` or `degraded` while an auxiliary index is unavailable.",
        "degradedIndexes": sref_array("DegradedIndex"),
        *"name": string(),
        *"type": string_enum(&["persistent", "mem"]),
        "id": uuid() => "The dataset id.",
        "head": int() => "The head commit.",
        "modified": date_time() => "The head commit's time.",
        *"endpoints": obj_schema! {
            *"query": string(),
            *"update": string(),
            *"gsp": string(),
            *"upload": string(),
            "shacl": string(),
            "shex": string(),
        },
        *"quads": int() => "Approximate total, base plus delta.",
        "reasoning": null_or(obj_schema! {
            *"profile": string(),
            *"inferred": int(),
            *"at": date_time(),
            "commit": nullable("integer"),
            "stale": nullable("boolean"),
            "commitsSince": nullable("integer"),
        }),
        "forkedFrom": obj_schema! { *"id": string(), *"seq": int() },
        "origin": any_obj() => "Clones: the clone's `origin.json`.",
        "restoredFrom": any_obj() => "Restored from a backup repository.",
        "access": sref("Level"),
        "text": null_or(obj_schema! { *"state": string(), *"docs": int() }),
        "geo": null_or(obj_schema! { *"state": string(), *"rows": int() }),
        "declared": boolean() => "Whether the server's command line declares the dataset (`--loc` or `--mem`). The API does not delete it.",
        "ds.name": string() => "Fuseki's dataset path, such as `/ds`.",
        "ds.state": boolean() => "Fuseki's state; false while offline.",
        "ds.services": array(any_obj()),
    }};
    put_obj! { put, "DatasetList" => { *"datasets": sref_array("DatasetInfo") }};
    // `dbType` and `type` state their default in prose, since a schema `default` makes a
    // generated client require the member. One of `dbName` and `name` is required.
    put(
        "CreateDataset",
        obj_schema! {
            "dbName": string().pattern("^[A-Za-z0-9_.-]+$") => "The dataset name (Fuseki's field). One of `dbName` and `name` is needed.",
            "name": string().pattern("^[A-Za-z0-9_.-]+$") => "The dataset name, as `dbName`. Both may be given only with the same value.",
            "dbType": string_enum(&["persistent", "mem", "tdb2", "tdb"]) => "The kind of dataset (Fuseki's field), `persistent` when neither `dbType` nor `type` is given.",
            "type": string_enum(&["persistent", "mem", "tdb2", "tdb"]) => "The kind of dataset, as `dbType`. Both may be given only with the same value.",
            "geo": one_of([boolean(), any_obj()]) => "`true` for a spatial index with the defaults, or a `GeoConfig`.",
            "text": one_of([boolean(), any_obj()]) => "`true` for full-text search with the defaults, or a `TextConfig`.",
        }
        // inside `allOf`, so that a generated TypeScript client intersects the members
        // with "one of the names" instead of offering a union that accepts `{}`
        .extra(
            "allOf",
            json!([{ "anyOf": [
                { "type": "object", "required": ["dbName"], "properties": { "dbName": { "type": "string" } } },
                { "type": "object", "required": ["name"], "properties": { "name": { "type": "string" } } },
            ] }]),
        ),
    );
    put_obj! { put, "CloneRequest" => {
        "remote": obj_schema! { *"url": string(), "branch": string(), "at": string(), "credential": string() },
        *"name": string(),
        "inferences": string_enum(&["copy", "drop"]).default_val("copy"),
        "jobs": string_enum(&["copy", "drop"]).desc("Copy the job records under new ids, with unfinished work paused, or start with an empty ledger (default). `copy` needs every graph of the head of the main branch."),
        "at": string() => "A point-in-time selector.",
    }};
    put_obj! { put, "Task" => {
        *"id": string(),
        *"kind": string().examples(json!(["compact", "backup", "reason", "load", "clone", "export", "text-rebuild", "geo-index", "backup-create", "backup-restore", "backup-verify", "backup-gc", "backup-policy", "graphrag"])),
        *"dataset": string() => "Empty for a server-wide task.",
        "target": string(),
        *"state": string_enum(&["queued", "running", "done", "failed", "cancelled"]),
        *"startedAt": date_time(),
        "finishedAt": date_time(),
        "progress": num().min(0).max(1),
        "phase": string() => "The step that a running task is in, such as `uploading`. A load uses `parsing`, `vocabulary`, `sorting`, `indexing` and `writing`. Absent when the message names no step.",
        "estimatedRemainingMs": int().min(0) => "The predicted time until the counted step that a running task is in ends, without the steps after it. Absent while there is no estimate, and for steps without a known total.",
        "message": string(),
        *"cancellable": boolean(),
        "detail": obj(&[], json!({
            "requestId": string().desc("The `X-Request-Id` of the request that waits for a `load` task."),
            "branch": string().desc("The branch that a `load` task writes to."),
            "branchId": uuid().desc("The id of that branch."),
            "files": array(obj(&["name", "state", "bytes", "quads"], json!({
                "name": string().desc("The file's name without its directory."),
                "state": string_enum(&["pending", "parsing", "done", "failed"]).desc("`done` once the file is parsed, which is before the load ends."),
                "bytes": int().min(0).desc("The bytes read so far, before decompression."),
                "totalBytes": int().min(0).desc("The stored size. Absent when it is not known."),
                "quads": int().min(0).desc("The quads read so far, duplicates included."),
                "estimatedRemainingMs": int().min(0).desc("The predicted time until the file is parsed. Absent while there is no estimate."),
            }))).desc("The files of a `load` task in their order. Of more than 100 files, those that failed, are being parsed or wait take precedence over finished ones."),
            "fileCount": int().min(0).desc("The number of files of a `load` task, which can be more than `files` lists."),
            "filesDone": int().min(0).desc("The number of those files that are parsed."),
        })).open_obj() => "The task's typed detail or result, whose members depend on `kind`.",
        "taskId": string(),
        "task": string(),
        "started": string(),
        "finished": string(),
        "success": boolean(),
    }};
    put_obj! { put, "DatasetQuota" => {
        *"dataset": string(),
        *"maxBytes": nullable("integer"),
        *"source": string_enum(&["dataset", "default"]),
        *"defaultMaxBytes": nullable("integer"),
        *"usedBytes": int(),
    }};
    put_obj! { put, "QuotaRequest", "One of the two members; 0 means unlimited." => {
        "maxBytes": int(),
        "maxMb": int(),
    }};
    put(
        "DatasetStats",
        open_schema! {
            "state": string() => "`open` or `degraded` while an auxiliary index is unavailable.",
            "degradedIndexes": sref_array("DegradedIndex"),
            *"name": string(),
            *"quads": int(),
            "baseQuads": int(),
            "vector": array(obj_schema! {
                *"name": string(), *"predicate": string(), *"dimension": int(), *"state": string(),
                *"rows": int(), *"nodes": int(), *"inserts": int(), *"deletes": int(),
                *"indexed": int(), *"pending": int(), *"bytes": int(),
            }) => "Live vector index counts for the current head. Historical statistics omit this member.",
            "deltaInserts": int(),
            "deltaDeletes": int(),
            "terms": int(),
            "graphs": array(obj_schema! { *"name": nullable("string"), *"quads": int() }),
            "diskBytes": int(),
            "quota": null_or(sref("DatasetQuota")),
            "cache": counts(),
            "serviceCache": obj_schema! {
                *"enabled": boolean(), *"entries": int(), *"bytes": int(), *"capacityBytes": int(),
                *"hits": int(), *"misses": int(), *"diskEntries": int(), *"diskBytes": int(),
                *"diskCapacityBytes": int(),
            } => "The in-memory SERVICE cache and disk tier for this dataset.",
            "compaction": sref("CompactionStatus"),
            "derivedTableCache": sref("DerivedTableCache"),
            "groupCommit": boolean() => "Whether concurrent commits of this dataset share one synchronization. False for an in-memory dataset.",
        }
        .ext_docs("datasets-admin"),
    );
    put_obj! { put, "Prefixes" => { *"prefixes": map_of(string()) }};
    put_obj! { put, "PrefixPacks", "The answer of `packs=true` on the native prefixes route.", "datasets-admin" => {
        *"packs": strings() => "The names of the bundled packs.",
    }};
    put_obj! { put, "PrefixPack", "The answer of `pack=NAME` on the native prefixes route.", "datasets-admin" => {
        *"pack": string(),
        *"prefixes": map_of(string()),
    }};
    put_obj! { put, "PrefixDiscovery", "The answer of `discover=true` on the native prefixes route.", "datasets-admin" => {
        *"prefixes": map_of(string()) => "The dataset's effective prefixes and the discovered ones.",
        *"discovered": map_of(string()) => "The bindings proposed for namespaces that had no prefix.",
        *"sparql": string() => "The discovered bindings as SPARQL `PREFIX` lines.",
        *"turtle": string() => "The discovered bindings as Turtle `@prefix` lines.",
        *"curie": or_null(string()) => "The shortened form of `iri`, or null when no prefix matches or `iri` is absent.",
    }};
    put_obj! { put, "PrefixDefaultsImport", "The result of `target=defaults`. The server stores nothing, so the operator deploys the document.", "datasets-admin" => {
        *"settings": any_object("The supplied document with the missing bindings of the pack under `defaults.prefixes`."),
    }};
    put_obj! { put, "PrefixBinding" => { *"prefix": string(), *"uri": string() }};
    put_obj! { put, "CacheCleared" => {
        *"cleared": int(),
        *"bytes": int(),
        "serviceCleared": int(),
        "serviceBytes": int(),
    }};
    put_obj! { put, "AggregateErrorsSetting" => { *"mode": string_enum(&["jena", "sparkles", "spec"]) }};
    put_obj! { put, "AggregateErrorsStatus" => {
        *"mode": string_enum(&["jena", "sparkles", "spec"]),
        *"source": string_enum(&["dataset", "default"]),
        *"modes": strings(),
    }};
    put_obj! { put, "ServiceCacheSetting" => {
        "disk": boolean(), "diskMb": int(), "ttlSeconds": int(),
    }};
    put_obj! { put, "ServiceCacheStatus" => {
        *"setting": sref("ServiceCacheSetting"),
        *"disk": boolean(), *"diskCapacityBytes": int(), *"diskBytes": int(),
        *"diskEntries": int(), *"ttlSeconds": int(),
    }};
    put_obj! { put, "DescribeSetting" => {
        "mode": string(),
        "labels": boolean(),
        "reifiers": boolean(),
        "maxTriples": nullable("integer"),
        "maxDepth": nullable("integer"),
    }};
    put_obj! { put, "DescribeStatus" => {
        *"mode": string(),
        *"labels": boolean(),
        *"reifiers": boolean(),
        *"maxTriples": nullable("integer"),
        *"maxDepth": nullable("integer"),
        *"source": string_enum(&["dataset", "default"]),
        *"modes": strings(),
    }};

    // ------------------------------------------------------------------ schema --
    put_obj! { put, "Lit" => { *"value": string(), "lang": string() }};
    put_open! { put, "ClassEntry" => {
        *"iri": string(),
        *"builtin": boolean(),
        *"observed": obj_schema! { *"instances": int() },
        *"declared": open_schema! {
            "types": strings(),
            "superClasses": strings(),
            "labels": sref_array("Lit"),
            "comments": sref_array("Lit"),
        },
    }};
    put_open! { put, "PredicateEntry" => {
        *"iri": string(),
        *"builtin": boolean(),
        *"observed": obj_schema! {
            *"triples": int(),
            *"distinctSubjects": int(),
            *"distinctObjects": int(),
            "maxPerSubject": int(),
            "subjectsWithMultiple": int(),
            "objects": any_obj(),
        },
        *"declared": any_obj(),
    }};
    for (page, item) in [
        ("ClassPage", "ClassEntry"),
        ("PredicatePage", "PredicateEntry"),
    ] {
        put_obj! { put, page, "One page of a cursor-paginated listing, in IRI order." => {
            *"items": sref_array(item),
            *"total": int(),
            *"next": nullable("string") => "The cursor of the next page, or null on the last page.",
        }};
    }
    put(
        "SchemaSummary",
        open_schema! {
            *"schemaFormat": const_val(1),
            *"dataset": string(),
            *"snapshot": obj_schema! { *"version": int(), *"generation": string(), *"computedAt": date_time() },
            *"selection": any_obj(),
            *"totals": any_obj(),
            "ontology": array(any_obj()),
            "hierarchy": any_obj(),
            *"classes": sref("ClassPage"),
            *"predicates": sref("PredicatePage"),
            "constraints": sref("ConstraintsLayer"),
        }
        .ext_docs("schema-discovery"),
    );

    // ----------------------------------------------------------------- commits --
    put_open! { put, "Commit" => {
        *"seq": int(),
        *"parent": nullable("integer"),
        *"ref": string().examples(json!(["commit:42"])),
        "timestamp": date_time(),
        *"kind": string().examples(json!(["create", "baseline", "update", "gsp-put", "gsp-post", "gsp-delete", "upload", "load", "reason", "reason-clear", "transaction", "embed", "patch", "merge", "revert", "cherry-pick", "graphrag", "view", "unknown"])),
        "inserted": int() => "Omitted when the caller's grants cover only part of the dataset.",
        "deleted": int() => "Omitted when the caller's grants cover only part of the dataset.",
        "quads": int() => "The dataset size after the commit; omitted for graph-restricted callers.",
        *"generation": string(),
        *"bulk": boolean(),
        "exact": boolean() => "Omitted with the dataset-wide counts for graph-restricted callers.",
        "reconstructed": const_val(true) => "Read back from the change log.",
        "unvalidated": const_val(true),
        "message": string(),
        "digest": string(),
    }};
    put_obj! { put, "Receipt" => {
        *"dataset": string(),
        *"datasetId": string(),
        *"committed": boolean(),
        *"commit": sref("Commit"),
    }};
    put_open! { put, "CommitList" => {
        *"dataset": string(),
        *"datasetId": string(),
        *"head": int(),
        *"firstRetained": int(),
        *"complete": boolean(),
        "oldestReconstructable": nullable("integer"),
        *"commits": sref_array("Commit"),
        *"next": nullable("string") => "The URL of the next page.",
    }};
    put_obj! { put, "SparqlDiff" => {
        *"dataset": string(),
        *"datasetId": string(),
        *"from": obj_schema! { "selector": string(), "commit": sref("Commit") },
        *"to": obj_schema! { "selector": string(), "commit": sref("Commit") },
        *"vars": strings(),
        *"fromRows": int() => "Rows at the earlier state.",
        *"toRows": int() => "Rows at the later state.",
        *"same": int() => "Rows both states have, counted as a bag.",
        *"added": int() => "Rows only the later state has.",
        *"removed": int() => "Rows only the earlier state has.",
        *"addedRows": array(any_object("The bound variables as SPARQL JSON terms.")),
        *"removedRows": array(map_of(J::Bool(true))),
        *"truncated": obj_schema! { "added": boolean(), "removed": boolean() },
    }};
    put_obj! { put, "CommitTimeline" => {
        *"dataset": string(),
        *"datasetId": string(),
        *"head": int(),
        *"firstSeq": int(),
        *"lastSeq": int(),
        *"commits": int() => "The commits in range whose metadata is retained.",
        *"bucketWidth": int() => "The commit numbers each bucket spans.",
        "oldestReconstructable": nullable("integer"),
        *"readable": array(obj_schema! { "from": int(), "to": int() }),
        *"buckets": array(obj_schema! {
            *"firstSeq": int(),
            *"lastSeq": int(),
            *"firstTime": string(),
            *"lastTime": string(),
            *"commits": int(),
            "inserted": int() => "Quads added by the bucket's commits; left out for a caller limited to some graphs.",
            "deleted": int() => "Quads removed by the bucket's commits; left out for a caller limited to some graphs.",
            *"kinds": map_of(int()),
            *"merges": int(),
            *"snapshots": int(),
        }),
    }};

    // ---------------------------------------------------------------- branches --
    let commit_ref =
        || obj_schema! { "branch": nullable("string"), "branchId": string(), "seq": int() };
    let shared_with_items = || str_len(1, 200).pattern(inputs.principal_id_pattern);
    put_obj! { put, "Branch" => {
        *"name": string(),
        *"id": string() => "The branch id (the dataset id for `main`).",
        "ordinal": int(),
        *"head": nullable("integer"),
        "modified": nullable("string"),
        "from": commit_ref() => "The commit the branch started from (`null` for `main`).",
        "upstream": nullable("string"),
        "mergeBase": nullable("object"),
        "ahead": int(),
        "behind": int(),
        *"protected": boolean(),
        "changeRequests": boolean() => "Merges into the branch need an approved change request of the vocabulary that governs it.",
        "note": nullable("string"),
        "created": string(),
        "scratch": nullable("object")
            .extra("properties", props! {
                "creator": string(),
                "keep": boolean(),
                "sharedWith": array(shared_with_items()).max_items(inputs.max_handoff_recipients)
                    => "Canonical principal IDs (user:<name>, token:<id>, oidc:<sub-or-email>, proxy:<name>, cert:<name>, anonymous, or local; at most 16). Stored sorted and deduplicated after trimming outer whitespace; each trimmed ID is at most 200 UTF-8 bytes (`maxLength: 200` bounds Unicode characters) with no C0/C1 control characters or leading/trailing whitespace in `<identity>`.",
            }) => "Set on a scratch branch that the MCP tool create_branch made (C17 §5.7, C33): the principal that created it, `keep` when the branch never expires, and `sharedWith` when handed off to reviewer principals.",
        *"storage": obj_schema! {
            "linked": boolean() => "The branch still reads its upstream's index files.",
            "ownBytes": int(),
            "heldBytes": int(),
            "generation": string(),
        },
        "broken": boolean(),
        "grantsChanged": int() => "After a rename: the configured grants that cover one of the two names and not the other.",
    }};
    put_obj! { put, "BranchList" => {
        *"dataset": string(),
        *"datasetId": string(),
        *"branches": sref_array("Branch"),
        "uploadBranchIfMatch": boolean().extra("const", true) => "The upload endpoint enforces If-Match against the serving branch and verifies its selected name through publication.",
        "exemptPredicates": strings(),
    }};
    put_obj! { put, "BranchSettings" => {
        "dataset": string(),
        "exemptPredicates": strings() => "Predicate IRIs whose cells never conflict in the dataset's merges.",
    }};
    put_obj! { put, "RelinkResult" => {
        *"dataset": string(),
        *"branch": string(),
        *"branchId": string(),
        *"generation": string() => "The linked generation the relink published, or the current one when it was abandoned.",
        *"quads": int(),
        *"baseCommit": int() => "The commit of main whose index the branch now links to.",
        "caughtUpCommits": int() => "The branch's commits made during the relink and carried into the new generation.",
        "abandoned": string() => "Why the relink published nothing.",
        "mode": string(),
        "fullReason": string(),
        "blocksRewritten": int(),
        "blocksCopied": int(),
        "lockMs": num() => "How long the switch held the branch's writer lock.",
        "buildMs": num(),
        "totalMs": num(),
    }};
    put_obj! { put, "CommitGraph" => {
        *"dataset": string(),
        *"datasetId": string(),
        *"branches": array(obj_schema! {
            *"name": string(),
            *"id": string(),
            "ordinal": int(),
            *"head": int(),
            "modified": string(),
            *"from": commit_ref().extra("type", json!(["object", "null"])) => "The commit the branch started from (`null` for `main`).",
            *"upstream": nullable("string"),
            "created": string(),
        }),
        *"commits": array(
            all_of([sref("Commit")]).extra("properties", props! {
                "branch": string() => "The branch that made the commit.",
                "branchId": string(),
                "parents": array(commit_ref()),
                "mergedFrom": commit_ref(),
                "replayedFrom": commit_ref(),
                "reconstructable": boolean(),
                "snapshots": strings(),
            }),
        ),
        *"next": nullable("string") => "The URL of the next page.",
    }};
    put_obj! { put, "BranchCreate" => {
        *"name": string().pattern("^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$"),
        "from": string() => "The branch to start from (default `main`).",
        "at": string() => "The commit of `from` to start at (default `head`).",
        "protected": boolean(),
        "note": string(),
    }};
    put_obj! { put, "BranchPatch" => {
        "name": string() => "A new name: the branch keeps its id, commits and storage.",
        "protected": boolean(),
        "note": nullable("string"),
        "scratch": boolean().extra("enum", json!([false])) => "`false` clears the scratch mark, so the branch becomes an ordinary branch that never expires and that only grants without graph restrictions merge or delete. Needs `admin` on the branch.",
        "sharedWith": array(shared_with_items()).max_items(inputs.max_handoff_recipients)
            => "Canonical principal IDs (user:<name>, token:<id>, oidc:<sub-or-email>, proxy:<name>, cert:<name>, anonymous, or local; at most 16) to hand a scratch branch off to for review (C33). The server trims outer whitespace, deduplicates, and sorts entries, and enforces a 200-byte UTF-8 limit per ID (`maxLength: 200` bounds Unicode characters) with no C0/C1 control characters or leading/trailing whitespace in `<identity>`. Creator or branch `admin` only; cannot be combined with `scratch: false`.",
    }};
    let entailment_dry_run_props = || {
        props! {
            "entailments": boolean() => "Include complete candidate entailment changes. Requires dryRun=true.",
            "profile": string(),
            "rules": string(),
            "inputs": sref("AnalysisInputs"),
            "vocabularies": strings(),
            "geoDefaultGeometry": boolean(),
            "timeout": num().excl_min(0),
            "maxMemory": int(),
            "maxInferred": int(),
            "threads": int(),
        }
    };
    put_obj! { put, "MergeRequest" => {
        *"source": string(),
        "target": string() => "Default `main`.",
        "ff": string_enum(&["auto", "only", "replay"]),
        "squash": boolean() => "Apply the changes as one commit that records no second parent.",
        "exempt": strings() => "Predicate IRIs whose cells never conflict in this merge, besides the dataset's.",
        "conflicts": string_enum(&["cell", "subject", "quad"]),
        "onConflict": string_enum(&["fail", "ours", "theirs", "union"]),
        "resolutions": array(obj_schema! {
            "graph": nullable("string") => "N-Triples; `null` is the default graph.",
            "subject": string(),
            "predicate": string(),
            *"take": string_enum(&["ours", "theirs", "base", "union", "objects"]),
            "objects": strings(),
        }),
        "expect": obj_schema! {
            "source": int0().max(u64::MAX),
            "target": int0().max(u64::MAX),
            "sourceId": uuid(),
            "targetId": uuid(),
        } => "The heads the caller saw: `409 head-moved` when either moved. Optional sourceId and targetId pin the branch incarnations and return 412 when one changed, and a gate override needs all four fields. Supplied heads must be unsigned 64-bit integers. A malformed expect object, head or UUID returns 400 invalid-merge; null is invalid. Omitted fields and an empty object are allowed.",
        "base": any_obj() => "The merge base to use among several.",
        "inferences": string_enum(&["exclude", "include"]),
        "limit": int(),
        "message": string(),
        "dryRun": boolean(),
        "gateOverride": sref("GateOverride"),
        ..entailment_dry_run_props(),
    }};
    put_closed! { put, "GateOverride", "An override of a failing merge gate. It needs admin on the target and `expect` with both heads and both branch ids, and it must name every blocking check. A suite that was not judged cannot be overridden: a missing, invalid or changed suite, changed shapes, a blocking check that timed out, could not run or exceeded a budget before it proved a violation, and a gate past its report budget. An advisory check's error is reported and does not change the verdict, and a blocking check that proved a violation before it stopped is a judged failure. The run record keeps the caller's name and the reason." => {
        *"reason": string().max_len(4096),
        *"checks": strings() => "The IRIs of the blocking checks the override accepts.",
    }};
    put_open! { put, "GateVerdict", "The verdict of the target's required gate suites on a merge candidate." => {
        *"passed": boolean(),
        "overridden": nullable("object") => "The override that let a failed gate merge.",
        "source": nullable("object") => "The source branch, its `branchId` and head `seq`, which an override names in `expect`.",
        "target": nullable("object") => "The target branch, its `branchId` and head `seq`, which an override names in `expect`.",
        *"suites": array(open_schema! {
            "suite": string(),
            "revision": string(),
            "passed": boolean(),
            "blocked": strings(),
            "error": nullable("string") => "Why the suite was not judged, such as `suite-missing`, `suite-invalid`, `suite-revision-mismatch`, `suite-input-changed`, `check-timeout`, `budget-exceeded` or `gate-report-too-large`. No override covers it.",
            "report": any_obj(),
        }),
    }};
    put_open! { put, "GateRefusal", "A merge refused by its target's gate (`gate-failed`, with the verdict) or by the write guard (`validation-failed`): the `Error` body with the gate's verdict." => {
        req: ["error"],
        ..error_properties,
        "gate": sref("GateVerdict"),
    }};
    put_obj! { put, "GateRequirement" => {
        *"suites": strings().max_items(32) => "The IRIs of the suites, each stored in the graph of that name.",
    }};
    put_obj! { put, "GateSuites" => {
        *"branch": string(),
        *"suites": array(obj_schema! {
            *"suite": string(),
            *"revision": string(),
            "inputs": map_of(string()) => "The digest of each shapes graph the suite reads, pinned with it.",
            *"state": string_enum(&["current", "changed", "missing", "invalid"]),
            "currentRevision": nullable("string"),
        }),
    }};
    put_obj! { put, "GateRuns" => {
        *"branch": string(),
        "next": nullable("integer") => "The `after` of the next page, when there is one.",
        *"runs": array(open_schema! {
            *"run": string(),
            *"suite": string(),
            *"revision": string(),
            *"passed": boolean(),
            "source": any_obj(),
            "target": any_obj(),
            "created": nullable("string"),
            "inputs": map_of(string()),
            "overridden": nullable("object"),
            "report": any_obj(),
            *"stale": boolean(),
            "staleInputs": strings(),
        }),
    }};
    put_obj! { put, "PickRequest" => {
        "conflicts": string_enum(&["cell", "subject", "quad"]),
        "onConflict": string_enum(&["fail", "ours", "theirs", "union"]),
        "resolutions": array(any_obj().desc("As in a MergeRequest.")),
        "exempt": strings(),
        "expect": obj_schema! {
            "target": int0().max(u64::MAX),
            "targetId": uuid(),
        } => "The head of the branch written to that the caller saw: `409 head-moved` when it moved. Optional targetId pins the target branch incarnation and returns 412 when it changed. Supplied heads must be unsigned 64-bit integers. A malformed expect object, head or UUID returns 400 invalid-merge; null is invalid, and source and sourceId return 400 invalid-merge, since the query names the commit. Omitted fields and an empty object are allowed.",
        "inferences": string_enum(&["exclude", "include"]),
        "limit": int(),
        "message": string(),
        "dryRun": boolean(),
        ..entailment_dry_run_props(),
    }};
    put_open! { put, "MergeResult" => {
        *"merged": boolean(),
        *"upToDate": boolean(),
        *"fastForward": boolean(),
        "squashed": boolean() => "A squash merge: the commit records no second parent.",
        *"source": any_obj(),
        *"target": any_obj(),
        "base": nullable("object"),
        *"changes": obj_schema! { "inserted": int(), "deleted": int() },
        *"conflicts": obj_schema! { "found": int(), "resolved": int() },
        "conflictCount": int() => "A preview's conflicts that remain.",
        "commit": or_null(sref("Commit")) => "The merge commit, or the last commit of a replay.",
        "replayed": nullable("array")
            .extra("items", obj_schema! { "from": commit_ref(), "commit": nullable("integer") })
            => "With `ff: \"replay\"`, the source commits replayed, in order, each with the commit it became (`null` in a preview).",
        "inferences": nullable("object"),
        "gate": sref("GateVerdict"),
        "entailments": any_or_null(sref("EntailmentDiff")),
        "entailmentsUnavailable": string(),
        "previewOutcome": string(),
    }};
    put_open! { put, "ConflictReport" => {
        *"error": string(),
        *"code": string(),
        "source": commit_ref(),
        "target": commit_ref(),
        "base": nullable("object"),
        "scope": string_enum(&["cell", "subject", "quad"]),
        "conflicts": int(),
        "truncated": boolean(),
        "graphs": array(any_obj()),
        "cells": array(obj_schema! {
            "graph": nullable("string"),
            "subject": string(),
            "predicate": string(),
            "base": strings(),
            "ours": strings(),
            "theirs": strings(),
        }),
    }};
    put_obj! { put, "CommitResponse" => {
        *"dataset": string(),
        *"datasetId": string(),
        *"commit": sref("Commit"),
    }};

    // ------------------------------------------------------------------ SPARQL --
    put_obj! { put, "RdfTerm" => {
        *"type": string_enum(&["uri", "bnode", "literal", "triple"]),
        *"value": one_of([string(), sref("TripleTerm")]),
        "datatype": string(),
        "xml:lang": string(),
        "its:dir": string_enum(&["ltr", "rtl"]),
    }};
    put_obj! { put, "TripleTerm" => {
        *"subject": sref("RdfTerm"),
        *"predicate": sref("RdfTerm"),
        *"object": sref("RdfTerm"),
    }};
    put_obj! { put, "SparqlResults", "SPARQL 1.1 Query Results JSON: `results` for SELECT, `boolean` for ASK." => {
        *"head": obj_schema! { "vars": strings(), "link": strings() },
        "results": obj_schema! { *"bindings": array(map_of(sref("RdfTerm"))) },
        "boolean": boolean(),
    }};
    put_open! { put, "PlanNode" => {
        "planFormat": int().extra("enum", json!([2])) => "On the root only. A plan deeper than 256 levels is in plan format 2, whose nodes have no `id`, and a client derives each id from the shape of the plan. A plan without this member is in format 1. A reader refuses a format it does not know.",
        "id": string() => "The node id: the path of child indexes from the root, such as `0.1.2`. Valid only within the plan of the same response. Absent in plan format 2.",
        *"operator": string(),
        *"description": string(),
        "columns": strings(),
        "sortedOn": strings(),
        "estimatedRows": num() => "`-1` when the caller's view hides estimates.",
        "estimatedCost": num(),
        "actualRows": num() => "`-1` when the node did not run.",
        "timeMs": num() => "Inclusive of the children.",
        "cached": boolean() => "The result came from the result cache. The children are the subtree it was computed from, each `skipped`.",
        "skipped": string() => "Why the node did not run, such as an empty left side of a join.",
        "stoppedEarly": boolean() => "A `LIMIT`, `ASK` or `EXISTS` stopped the node once it had enough rows.",
        "complete": boolean() => "`false` on the nodes whose counts a failure cut short.",
        "runs": int() => "How often the node ran, when more than once. Its counts are of the last run and its time spans all of them.",
        "pushedFilters": strings(),
        "estimateGuessed": boolean() => "The estimate is a constant guess, as for `SERVICE`.",
        "patterns": sref_array("PlanPattern"),
        "filterVars": strings() => "On a filter, the query variables its expression reads.",
        "joinVars": strings() => "On a join, the query variables it joins on.",
        *"children": sref_array("PlanNode"),
        "counters": any_obj(),
        "warnings": array(obj_schema! { *"code": string(), *"message": string() }),
    }};
    put_closed! { put, "PlanPattern", "A triple pattern or path of the query that a plan node reads, listed in query order on the node's `patterns`. A variable of the query is written `?name`, and a blank node or a variable the planner made is written `?_`." => {
        *"s": string() => "The subject as an N-Triples term or a variable.",
        *"p": string() => "The predicate, or a path with full IRIs in angle brackets and no spaces, such as `<http://example.org/partOf>+`.",
        *"o": string() => "The object as an N-Triples term or a variable.",
        "graph": string() => "The graph term of the `GRAPH` around the pattern.",
        *"occurrence": int0() => "The pattern's index among equal patterns of the query, from 0.",
    }};
    put_obj! { put, "CursorPlan" => {
        "planFormat": int().extra("enum", json!([2])) => "On the root only. A plan deeper than 256 levels is in plan format 2, whose nodes have no `id`, and a client derives each id from the shape of the plan. A plan without this member is in format 1. A reader refuses a format it does not know.",
        "id": string() => "The node id, the same as the operator's. Absent in plan format 2.",
        *"operator": sref("PlanNode"),
        *"materializes": boolean(),
        *"fullInputBeforeOutput": boolean(),
        *"growingState": boolean(),
        *"complete": boolean(),
        "reason": nullable("string"),
        *"children": sref_array("CursorPlan"),
    }};
    put_obj! { put, "SparklesResult", "`application/x-sparkles+json`, the UI's result format.", "applicationx-sparklesjson-ui-result-format" => {
        *"queryType": string_enum(&["SELECT", "ASK", "CONSTRUCT", "DESCRIBE"]),
        "vars": strings(),
        "rows": array(array(null_or(sref("RdfTerm")))),
        "boolean": boolean(),
        "triples": array(sref_array("RdfTerm")) => "A plain CONSTRUCT or DESCRIBE returns triples of subject, predicate and object.",
        "quads": array(json!({
            "type": "array",
            "prefixItems": [sref("RdfTerm"), sref("RdfTerm"), sref("RdfTerm"), null_or(sref("RdfTerm"))],
            "minItems": 4,
            "maxItems": 4,
        })) => "A CONSTRUCT that can name graphs returns all statements here. The fourth term is null for the default graph.",
        *"meta": open_schema! {
            "totalRows": nullable("integer") => "Null when streaming stopped before exhaustion.",
            "status": string_enum(&["complete", "stopped"]) => "Native streaming completion; absent on eager results.",
            "sentRows": int(),
            "timing": any_obj(),
            "plan": one_of([sref("PlanNode"), sref("CursorPlan")]),
            "memory": any_obj(),
            "rowsProduced": int(),
            "commit": int(),
            "datasetId": string(),
            "readReceipt": sref("ReadReceiptV1") => "Present when the request has `receipt=true`. It is written after the rows, so its completion status covers the whole answer.",
            "io": open_schema! {
                "pagesTruncated": boolean() => "True when the shared profiling epoch omitted pages because of its 65,536-entry inventory or range cap. False records no cap omission and does not promise complete coverage. Process counter snapshots omit this field.",
            } => "Reads of the index and vocabulary files; present when the request has `profile=io`. Page fields describe the first-admitted best-effort sample shared by overlapping profiles. Touched and resident counts are additive lower bounds; broughtIn is the nonnegative sample resident-count delta, not a lower bound on the full-set delta or physical I/O. Numeric observations cover actual mapped value, kind and rank loads independently of advice; resident head copies add no mapped observations.",
        },
    }};
    put_obj! { put, "Explain" => {
        *"algebra": string() => "The algebra in SSE.",
        *"plan": sref("PlanNode"),
    }};
    put_open! { put, "UpdateResult", "Statistics of a SPARQL update. With `receipt=true` or `Accept: application/x-sparkles+json` the body also has the members of a `Receipt`." => {
        "inserted": int(),
        "deleted": int(),
        "operations": int(),
        "memPeakBytes": int(),
        "rowsProduced": int(),
        "timing": any_obj(),
    }};
    put_open! { put, "PatchResult", "What applying an RDF Patch did. With `receipt=true` or `Accept: application/x-sparkles+json` the body also has the members of a `Receipt`." => {
        "committed": boolean() => "Whether the patch made a commit.",
        "inserted": int() => "`A` rows that added a quad.",
        "deleted": int() => "`D` rows that removed a quad.",
        "prefixesSet": int(),
        "prefixesRemoved": int(),
        "rows": int() => "The rows read, up to a `TA` that aborted the patch.",
        "aborted": boolean() => "A `TA` row aborted the patch, and nothing was applied.",
        "prevChecked": boolean() => "An own-dataset `prev` was successfully checked against the transaction head.",
        "timing": any_obj(),
    }};
    put_open! { put, "WriteCount", "Fuseki's answer to a Graph Store write or an upload, the quads added. With a receipt it also has the members of a `Receipt`. Uploads of tables add `tables`." => {
        "count": int(),
        "tripleCount": int(),
        "quadCount": int(),
        "tables": array(any_obj()),
    }};

    // --------------------------------------------------------------- formatter --
    put_obj! { put, "FormatOptions" => {
        "lineWidth": int_range(40, 400).default_val(100),
        "indentWidth": int_range(1, 8).default_val(2),
        "prefixGroups": array(strings()),
        "typeShorthand": boolean().default_val(true),
        "compactIris": boolean().default_val(true),
        "quoteStyle": string_enum(&["double", "preserve"]).default_val("double"),
        "operatorPosition": string_enum(&["leading", "trailing"]).default_val("leading"),
        "alignValues": boolean().default_val(false),
        "prunePrefixes": boolean().default_val(false),
        "directiveStyle": string_enum(&["sparql", "turtle"]).default_val("sparql"),
        "turtleLayout": string_enum(&["diff", "conventional"]).default_val("diff"),
        "sort": boolean().default_val(false),
    }};
    put_obj! { put, "FormatRequest" => {
        *"text": string(),
        "language": sref("FormatLanguage"),
        "cursorOffset": int() => "In UTF-16 code units.",
        "options": sref("FormatOptions"),
    }};
    put(
        "FormatLanguage",
        string_enum(&[
            "sparql", "turtle", "trig", "ntriples", "nquads", "jsonld", "shaclc",
        ]),
    );
    put_obj! { put, "FormatResult" => {
        *"text": string(),
        *"changed": boolean(),
        *"language": string(),
        *"cursorOffset": nullable("integer"),
        *"warnings": array(obj_schema! { *"code": string(), *"message": string(), *"line": int(), *"column": int() }),
    }};

    // ---------------------------------------------------------- authentication --
    put_open! { put, "AuthConfig" => {
        *"enabled": boolean(),
        "methods": array(string_enum(&["oidc", "token", "password", "proxy"])),
        "oidc": obj_schema! { "loginUrl": string(), "displayName": string() },
        "cli": obj_schema! {
            "authorizeUrl": string(),
            "deviceAuthorizationEndpoint": string(),
            "tokenEndpoint": string(),
            "deviceVerificationUri": string(),
        },
    }};
    put_obj! { put, "LoginRequest", "A user and password, or an API token when `session.token_login` is on." => {
        "user": string(),
        "password": string().format("password"),
        "token": string().format("password"),
    }};
    put_obj! { put, "Logout" => { *"redirect": nullable("string") }};
    put_obj! { put, "TokenRequest" => {
        "name": string(),
        "datasets": map_of(sref("Level")),
        "server": array(string_enum(&["metrics", "federate", "dashboard:write", "server-admin"])),
        "expiresIn": string().examples(json!(["30d"])),
    }};
    put_open! { put, "TokenInfo" => {
        *"id": string().examples(json!(["tok_…"])),
        "name": string(),
        "scope": any_obj(),
        "created": date_time(),
        "expires": nullable("string"),
        "lastUsed": nullable("string"),
        "via": string(),
        "client": string(),
        "owner": string(),
    }};
    put(
        "TokenCreated",
        all_of([
            sref("TokenInfo"),
            obj_schema! { *"token": string() => "The secret, `spk_…`. It appears only in this response." },
        ]),
    );
    put_obj! { put, "TokenList" => { *"tokens": sref_array("TokenInfo") }};
    put_obj! { put, "Revoked" => { *"revoked": int() }};
    put_obj! { put, "DeviceAuthorization" => {
        *"device_code": string(),
        *"user_code": string().examples(json!(["WDJB-MJHT"])),
        *"verification_uri": string(),
        "verification_uri_complete": string(),
        *"expires_in": int(),
        *"interval": int(),
    }};
    put_obj! { put, "TokenGrant", "RFC 8628 device code grant, or the authorization code grant of the browser login with PKCE." => {
        *"grant_type": string_enum(&["urn:ietf:params:oauth:grant-type:device_code", "authorization_code"]),
        "device_code": string(),
        "code": string(),
        "code_verifier": string(),
    }};
    put_open! { put, "TokenGrantResponse" => {
        *"access_token": string(),
        *"token_type": const_val("Bearer"),
        "expires_in": int(),
        "token_id": string(),
        "principal": string(),
    }};
    put_obj! { put, "OAuthError" => {
        *"error": string().examples(json!(["authorization_pending", "slow_down", "access_denied", "expired_token", "invalid_request"])),
        "error_description": string(),
    }};

    // ---------------------------------------------- admin bodies, member by member --
    admin::put_all(&mut put);

    // ------------------------------------------------- the other bodies --
    server::put_all(&mut put);
    changes::put_all(&mut put);
    features::put_all(&mut put);
    policies::put_all(&mut put);
    assist::put_all(&mut put);
    model_settings::put_all(&mut put);
    notification_settings::put_all(&mut put, &inputs.notify);
    watches::put_all(&mut put);
    governance::put_all(&mut put);
    catalog::put_all(&mut put);
    ontology::put_all(&mut put);
    replication::put_all(&mut put);
    receipts::put_all(&mut put);
    s
}

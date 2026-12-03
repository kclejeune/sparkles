//! `components.schemas`: the bodies of the API as JSON Schema 2020-12.
//!
//! Every body is described member by member: the common types here, the admin bodies in
//! [`admin`], [`server`], [`changes`], [`features`] and [`policies`]. Members that
//! `docs/API.md` calls free-form, such as SHACL results and GeoJSON geometries, stay
//! open objects inside the typed ones.

use self::kit::{boolean, int, string, strings};
use super::{api_doc, sref};
use serde_json::{Map, Value as J, json};

mod admin;
mod assist;
mod catalog;
mod changes;
mod features;
mod governance;
mod kit;
mod model_settings;
mod notification_settings;
mod ontology;
mod policies;
mod server;
mod watches;

/// An object with these members, of which `required` must be present.
fn obj(required: &[&str], props: J) -> J {
    let mut o = json!({ "type": "object", "properties": props });
    if !required.is_empty() {
        o["required"] = json!(required);
    }
    o
}

fn array(items: J) -> J {
    json!({ "type": "array", "items": items })
}

fn nullable(t: &str) -> J {
    json!({ "type": [t, "null"] })
}

fn string_enum(values: &[&str]) -> J {
    json!({ "type": "string", "enum": values })
}

fn with_desc(mut v: J, d: &str) -> J {
    v["description"] = d.into();
    v
}

fn counts() -> J {
    obj(
        &["entries", "bytes", "hits", "misses"],
        json!({
            "entries": { "type": "integer" },
            "bytes": { "type": "integer" },
            "hits": { "type": "integer" },
            "misses": { "type": "integer" },
        }),
    )
}

#[cfg(feature = "mcp")]
pub(super) fn evidence_schemas() -> Map<String, J> {
    let mut schemas = Map::new();
    assist::evidence(&mut |name, value| {
        schemas.insert(name.to_string(), value);
    });
    schemas
}

pub(super) fn schemas() -> Map<String, J> {
    let mut s = Map::new();
    let mut put = |name: &str, v: J| {
        assert!(
            s.insert(name.to_string(), v).is_none(),
            "duplicate OpenAPI schema {name}"
        );
    };

    // ------------------------------------------------------------------ errors --
    let error_properties = json!({
        "error": { "type": "string", "description": "What went wrong, for people." },
        "detail": { "type": "string", "description": "The whole message when `error` was cut." },
        "line": { "type": "integer", "description": "1-based line of a syntax error." },
        "column": { "type": "integer", "description": "1-based column of a syntax error, in characters." },
        "code": { "type": "string", "description": "A machine-readable reason, such as `precondition-failed`, `history-gone`, `dataset-restoring` or a backup error code." },
        "commit": { "type": "integer", "minimum": 0, "description": "The resolved commit for a history-gone error. Omitted when pruned time metadata leaves the sequence unknown." },
        "at": { "type": "string", "description": "The canonical original selector when a history-gone error cannot resolve its commit." },
        "requestId": { "type": "string", "description": "The response's `X-Request-Id`." },
    });
    put(
        "Error",
        with_desc(
            json!({
                "type": "object",
                "required": ["error"],
                "properties": {
                    "error": { "type": "string", "description": "What went wrong, for people." },
                    "detail": { "type": "string", "description": "The whole message when `error` was cut." },
                    "line": { "type": "integer", "description": "1-based line of a syntax error." },
                    "column": { "type": "integer", "description": "1-based column of a syntax error, in characters." },
                    "code": { "type": "string", "description": "A machine-readable reason, such as `precondition-failed`, `history-gone`, `dataset-restoring` or a backup error code." },
                    "commit": { "type": "integer", "minimum": 0, "description": "The resolved commit for a history-gone error. Omitted when pruned time metadata leaves the sequence unknown." },
                    "at": { "type": "string", "description": "The canonical original selector when a history-gone error cannot resolve its commit." },
                    "requestId": { "type": "string", "description": "The response's `X-Request-Id`." },
                },
                "additionalProperties": true,
            }),
            "The body of every non-2xx response. Some errors add members of their own.",
        ),
    );
    put(
        "BudgetError",
        json!({
            "allOf": [
                sref("Error"),
                obj(&["budget"], json!({
                    "budget": string_enum(&["memory", "result-bytes", "outbound-bytes", "validation-work", "rows", "rows-produced", "dataset-bytes", "server-memory", "spill"]),
                    "limit": { "type": "integer", "description": "Bytes, or rows for `rows` and `rows-produced`." },
                    "requested": { "type": "integer" },
                })),
            ],
            "description": "A `507` for a request over one of its budgets. The `server-memory` budget is a `503` with `Retry-After` when the server's query memory pool is in use and a retry can succeed, and a `507` without it when the request needs more than the whole pool. The `spill` budget is the disk a query's spill files may reserve.",
            "externalDocs": { "url": api_doc("budgets") },
        }),
    );

    // ------------------------------------------------------------------ server --
    put(
        "Limits",
        with_desc(
            obj(
                &[],
                json!({
                    "timeoutSeconds": { "type": "number" },
                    "updateTimeoutSeconds": { "type": "number" },
                    "maxTimeoutSeconds": { "type": "number" },
                    "queryMemoryBytes": { "type": "integer" },
                    "maxResultBytes": { "type": "integer" },
                    "maxExportBytes": { "type": "integer" },
                    "maxRows": { "type": "integer" },
                    "maxRowsProduced": { "type": "integer" },
                    "maxDatasetBytes": { "type": "integer" },
                    "maxQueryBodyBytes": { "type": "integer" },
                    "maxUpdateBodyBytes": { "type": "integer" },
                    "maxAdminBodyBytes": { "type": "integer" },
                    "maxUploadBytes": { "type": "integer" },
                }),
            ),
            "The server's per-request budgets. 0 means unlimited.",
        ),
    );
    put(
        "ServerInfo",
        obj(
            &["startedAt", "uptimeSeconds", "readOnly", "datasets", "auth"],
            json!({
                "version": { "type": "string", "description": "Left out for anonymous callers when auth is on." },
                "startedAt": { "type": "string", "format": "date-time" },
                "uptimeSeconds": { "type": "number" },
                "readOnly": { "type": "boolean" },
                "datasets": array(sref("DatasetInfo")),
                "limits": sref("Limits"),
                "auth": obj(&["enabled"], json!({ "enabled": { "type": "boolean" } })),
                "capabilities": {
                    "type": "object",
                    "description": "Typed operations a client discovers before it uses them. A client of claims proposals must not fall back to an asserting endpoint when `claims` is absent.",
                    "properties": {
                        "claims": obj(&["profiles", "propose", "resolve"], json!({
                            "profiles": with_desc(array(json!({ "type": "integer" })), "The evidence profile versions whose typed operations this build serves."),
                            "propose": with_desc(json!({ "type": "string" }), "The route template of authenticated claim proposals."),
                            "resolve": with_desc(json!({ "type": "string" }), "The route template of evidence resolution."),
                        })),
                    },
                },
                "startDateTime": { "type": "string", "description": "Fuseki's name for `startedAt`." },
                "uptime": { "type": "number", "description": "Fuseki's uptime in seconds." },
                "formats": {
                    "type": "object",
                    "description": "The on-disk file kinds and settings files, with the version this build writes and the versions it reads (`sparkles migrate --check` prints the same registry). Left out for anonymous callers when auth is on.",
                    "properties": {
                        "sparkles": { "type": "string" },
                        "kinds": array(obj(&["id", "files", "marker", "class", "writes", "reads"], json!({
                            "id": { "type": "string" },
                            "files": { "type": "string" },
                            "marker": { "type": "string" },
                            "class": string_enum(&["primary", "derived", "config", "archive"]),
                            "writes": { "type": "integer" },
                            "reads": array(json!({ "type": "integer" })),
                        }))),
                        "settings": array(obj(&["name", "scope", "member", "writes"], json!({
                            "name": { "type": "string" },
                            "scope": string_enum(&["dataset", "server"]),
                            "member": { "type": "string" },
                            "writes": { "type": "integer" },
                        }))),
                        "unmarkedSettings": array(obj(&["name", "reason"], json!({
                            "name": { "type": "string" },
                            "reason": { "type": "string" },
                        }))),
                    },
                },
                "refusedDatasets": array(obj(&["name", "reason"], json!({
                    "name": { "type": "string" },
                    "reason": { "type": "string", "description": "Why the dataset is registered but not served, such as an index format this release does not read or files that do not open. The member lists the refused datasets the caller may read, and all of them for a server administrator, who alone gets the full message, which names paths." },
                    "kind": string_enum(&["unsupported-format", "missing", "corrupt", "io", "locked", "invalid", "recovery", "error"]),
                }))),
                "openingDatasets": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "The datasets the caller may read that startup has not opened yet.",
                },
            }),
        ),
    );
    put(
        "ReadyInfo",
        obj(
            &["status", "ready", "uptimeSeconds", "datasets"],
            json!({
                "status": string_enum(&["starting", "ready", "draining", "degraded"]),
                "ready": { "type": "boolean" },
                "uptimeSeconds": { "type": "number" },
                "datasets": array(obj(&["name", "type", "state", "ready"], json!({
                    "name": { "type": "string" },
                    "type": string_enum(&["persistent", "mem"]),
                    "state": { "type": "string", "description": "`open`, `opening` while startup opens it, or `failed` when it did not open." },
                    "ready": { "type": "boolean" },
                    "error": { "type": "string", "description": "Why a failed dataset did not open. Only a server administrator reads the whole message, which names paths." },
                    "errorKind": string_enum(&["unsupported-format", "missing", "corrupt", "io", "locked", "invalid", "recovery", "error"]),
                    "generation": { "type": "string" },
                    "walBytes": { "type": "integer" },
                    "deltaQuads": { "type": "integer" },
                }))),
            }),
        ),
    );
    put(
        "Whoami",
        obj(
            &["authEnabled", "principal", "server", "datasets"],
            json!({
                "authEnabled": { "type": "boolean" },
                "principal": obj(&["kind"], json!({
                    "kind": string_enum(&["local", "anonymous", "user", "token", "oidc", "proxy"]),
                    "name": { "type": "string" },
                    "displayName": { "type": "string" },
                    "groups": array(json!({ "type": "string" })),
                    "owner": { "type": "string", "description": "Tokens: the owner, such as `oidc:alice@example.org`." },
                })),
                "method": string_enum(&["none", "basic", "bearer", "session", "proxy"]),
                "expires": { "type": "string", "format": "date-time" },
                "csrfToken": { "type": "string", "description": "Session and proxy principals send it as `X-Sparkles-CSRF` on unsafe requests." },
                "tokenId": { "type": "string" },
                "server": array(string_enum(&["metrics", "federate", "server-admin"])),
                "datasets": {
                    "type": "object",
                    "additionalProperties": sref("Level"),
                    "description": "The caller's level on each existing dataset it may use.",
                },
                "restricted": {
                    "type": "object",
                    "additionalProperties": obj(&["graphs"], json!({
                        "graphs": { "type": "boolean" },
                        "endpoints": array(json!({ "type": "string" })),
                    })),
                },
                "canMintTokens": { "type": "boolean" },
                "logout": { "type": "boolean" },
                "tokensPolicy": obj(&[], json!({
                    "defaultTtlSeconds": { "type": "integer" },
                    "maxTtlSeconds": { "type": "integer" },
                })),
            }),
        ),
    );
    put("Level", string_enum(&["read", "write", "admin"]));

    // ---------------------------------------------------------------- datasets --
    put(
        "DatasetInfo",
        json!({
            "type": "object",
            "required": ["name", "type", "endpoints", "quads"],
            "additionalProperties": true,
            "properties": {
                "name": { "type": "string" },
                "type": string_enum(&["persistent", "mem"]),
                "id": { "type": "string", "format": "uuid", "description": "The dataset id." },
                "head": { "type": "integer", "description": "The head commit." },
                "modified": { "type": "string", "format": "date-time", "description": "The head commit's time." },
                "endpoints": obj(&["query", "update", "gsp", "upload"], json!({
                    "query": { "type": "string" },
                    "update": { "type": "string" },
                    "gsp": { "type": "string" },
                    "upload": { "type": "string" },
                    "shacl": { "type": "string" },
                    "shex": { "type": "string" },
                })),
                "quads": { "type": "integer", "description": "Approximate total, base plus delta." },
                "reasoning": {
                    "oneOf": [{ "type": "null" }, obj(&["profile", "inferred", "at"], json!({
                        "profile": { "type": "string" },
                        "inferred": { "type": "integer" },
                        "at": { "type": "string", "format": "date-time" },
                        "commit": nullable("integer"),
                        "stale": nullable("boolean"),
                        "commitsSince": nullable("integer"),
                    }))],
                },
                "forkedFrom": obj(&["id", "seq"], json!({ "id": { "type": "string" }, "seq": { "type": "integer" } })),
                "origin": { "type": "object", "description": "Clones: the clone's `origin.json`." },
                "restoredFrom": { "type": "object", "description": "Restored from a backup repository." },
                "access": sref("Level"),
                "text": { "oneOf": [{ "type": "null" }, obj(&["state", "docs"], json!({ "state": { "type": "string" }, "docs": { "type": "integer" } }))] },
                "geo": { "oneOf": [{ "type": "null" }, obj(&["state", "rows"], json!({ "state": { "type": "string" }, "rows": { "type": "integer" } }))] },
                "declared": { "type": "boolean", "description": "Whether the server's command line declares the dataset (`--loc` or `--mem`). The API does not delete it." },
                "ds.name": { "type": "string", "description": "Fuseki's dataset path, such as `/ds`." },
                "ds.state": { "type": "boolean", "description": "Fuseki's state; false while offline." },
                "ds.services": array(json!({ "type": "object" })),
            },
        }),
    );
    put(
        "DatasetList",
        obj(
            &["datasets"],
            json!({ "datasets": array(sref("DatasetInfo")) }),
        ),
    );
    put(
        "CreateDataset",
        obj(
            &["dbName"],
            json!({
                "dbName": { "type": "string", "pattern": "^[A-Za-z0-9_.-]+$" },
                "dbType": { "type": "string", "enum": ["persistent", "mem", "tdb2", "tdb"], "default": "persistent" },
                "geo": { "description": "`true` for a spatial index with the defaults, or a `GeoConfig`.", "oneOf": [{ "type": "boolean" }, { "type": "object" }] },
                "text": { "description": "`true` for full-text search with the defaults, or a `TextConfig`.", "oneOf": [{ "type": "boolean" }, { "type": "object" }] },
            }),
        ),
    );
    put(
        "CloneRequest",
        obj(
            &["name"],
            json!({
                "name": { "type": "string" },
                "inferences": { "type": "string", "enum": ["copy", "drop"], "default": "copy" },
                "at": { "type": "string", "description": "A point-in-time selector." },
            }),
        ),
    );
    put(
        "Task",
        obj(
            &["id", "kind", "dataset", "state", "startedAt", "cancellable"],
            json!({
                "id": { "type": "string" },
                "kind": { "type": "string", "examples": ["compact", "backup", "reason", "load", "clone", "text-rebuild", "geo-index", "backup-create", "backup-restore", "backup-verify", "backup-gc", "backup-policy", "graphrag"] },
                "dataset": { "type": "string", "description": "Empty for a server-wide task." },
                "target": { "type": "string" },
                "state": string_enum(&["queued", "running", "done", "failed", "cancelled"]),
                "startedAt": { "type": "string", "format": "date-time" },
                "finishedAt": { "type": "string", "format": "date-time" },
                "progress": { "type": "number", "minimum": 0, "maximum": 1 },
                "message": { "type": "string" },
                "cancellable": { "type": "boolean" },
                "detail": { "type": "object", "description": "A typed result, for task kinds that have one." },
                "taskId": { "type": "string" },
                "task": { "type": "string" },
                "started": { "type": "string" },
                "finished": { "type": "string" },
                "success": { "type": "boolean" },
            }),
        ),
    );
    put(
        "DatasetQuota",
        obj(
            &[
                "dataset",
                "maxBytes",
                "source",
                "defaultMaxBytes",
                "usedBytes",
            ],
            json!({
                "dataset": { "type": "string" },
                "maxBytes": nullable("integer"),
                "source": string_enum(&["dataset", "default"]),
                "defaultMaxBytes": nullable("integer"),
                "usedBytes": { "type": "integer" },
            }),
        ),
    );
    put(
        "QuotaRequest",
        json!({
            "type": "object",
            "description": "One of the two members; 0 means unlimited.",
            "properties": { "maxBytes": { "type": "integer" }, "maxMb": { "type": "integer" } },
        }),
    );
    put(
        "DatasetStats",
        json!({
            "type": "object",
            "additionalProperties": true,
            "required": ["name", "quads"],
            "properties": {
                "name": { "type": "string" },
                "quads": { "type": "integer" },
                "baseQuads": { "type": "integer" },
                "deltaInserts": { "type": "integer" },
                "deltaDeletes": { "type": "integer" },
                "terms": { "type": "integer" },
                "graphs": array(obj(&["name", "quads"], json!({ "name": nullable("string"), "quads": { "type": "integer" } }))),
                "diskBytes": { "type": "integer" },
                "quota": { "oneOf": [{ "type": "null" }, sref("DatasetQuota")] },
                "cache": counts(),
                "compaction": sref("CompactionStatus"),
                "derivedTableCache": sref("DerivedTableCache"),
                "groupCommit": { "type": "boolean", "description": "Whether concurrent commits of this dataset share one synchronization. False for an in-memory dataset." },
            },
            "externalDocs": { "url": api_doc("datasets-admin") },
        }),
    );
    put(
        "Prefixes",
        obj(
            &["prefixes"],
            json!({ "prefixes": { "type": "object", "additionalProperties": { "type": "string" } } }),
        ),
    );
    put(
        "PrefixBinding",
        obj(
            &["prefix", "uri"],
            json!({ "prefix": { "type": "string" }, "uri": { "type": "string" } }),
        ),
    );
    put(
        "CacheCleared",
        obj(
            &["cleared", "bytes"],
            json!({
                "cleared": { "type": "integer" },
                "bytes": { "type": "integer" },
                "serviceCleared": { "type": "integer" },
                "serviceBytes": { "type": "integer" },
            }),
        ),
    );
    put(
        "AggregateErrorsSetting",
        obj(
            &["mode"],
            json!({ "mode": string_enum(&["jena", "sparkles", "spec"]) }),
        ),
    );
    put(
        "AggregateErrorsStatus",
        obj(
            &["mode", "source", "modes"],
            json!({
                "mode": string_enum(&["jena", "sparkles", "spec"]),
                "source": string_enum(&["dataset", "default"]),
                "modes": array(json!({ "type": "string" })),
            }),
        ),
    );
    put(
        "DescribeSetting",
        obj(
            &[],
            json!({
                "mode": string_enum(&["cbd", "scbd", "outgoing"]),
                "labels": { "type": "boolean" },
                "reifiers": { "type": "boolean" },
                "maxTriples": nullable("integer"),
                "maxDepth": nullable("integer"),
            }),
        ),
    );
    put(
        "DescribeStatus",
        obj(
            &[
                "mode",
                "labels",
                "reifiers",
                "maxTriples",
                "maxDepth",
                "source",
                "modes",
            ],
            json!({
                "mode": string_enum(&["cbd", "scbd", "outgoing"]),
                "labels": { "type": "boolean" },
                "reifiers": { "type": "boolean" },
                "maxTriples": nullable("integer"),
                "maxDepth": nullable("integer"),
                "source": string_enum(&["dataset", "default"]),
                "modes": array(json!({ "type": "string" })),
            }),
        ),
    );

    // ------------------------------------------------------------------ schema --
    put(
        "Lit",
        obj(
            &["value"],
            json!({ "value": { "type": "string" }, "lang": { "type": "string" } }),
        ),
    );
    put(
        "ClassEntry",
        json!({
            "type": "object",
            "required": ["iri", "builtin", "observed", "declared"],
            "additionalProperties": true,
            "properties": {
                "iri": { "type": "string" },
                "builtin": { "type": "boolean" },
                "observed": obj(&["instances"], json!({ "instances": { "type": "integer" } })),
                "declared": {
                    "type": "object",
                    "additionalProperties": true,
                    "properties": {
                        "types": array(json!({ "type": "string" })),
                        "superClasses": array(json!({ "type": "string" })),
                        "labels": array(sref("Lit")),
                        "comments": array(sref("Lit")),
                    },
                },
            },
        }),
    );
    put(
        "PredicateEntry",
        json!({
            "type": "object",
            "required": ["iri", "builtin", "observed", "declared"],
            "additionalProperties": true,
            "properties": {
                "iri": { "type": "string" },
                "builtin": { "type": "boolean" },
                "observed": obj(&["triples", "distinctSubjects", "distinctObjects"], json!({
                    "triples": { "type": "integer" },
                    "distinctSubjects": { "type": "integer" },
                    "distinctObjects": { "type": "integer" },
                    "maxPerSubject": { "type": "integer" },
                    "subjectsWithMultiple": { "type": "integer" },
                    "objects": { "type": "object" },
                })),
                "declared": { "type": "object" },
            },
        }),
    );
    for (page, item) in [
        ("ClassPage", "ClassEntry"),
        ("PredicatePage", "PredicateEntry"),
    ] {
        put(
            page,
            with_desc(
                obj(
                    &["items", "total", "next"],
                    json!({
                        "items": array(sref(item)),
                        "total": { "type": "integer" },
                        "next": { "type": ["string", "null"], "description": "The cursor of the next page, or null on the last page." },
                    }),
                ),
                "One page of a cursor-paginated listing, in IRI order.",
            ),
        );
    }
    put(
        "SchemaSummary",
        json!({
            "type": "object",
            "required": ["schemaFormat", "dataset", "snapshot", "selection", "totals", "classes", "predicates"],
            "additionalProperties": true,
            "properties": {
                "schemaFormat": { "const": 1 },
                "dataset": { "type": "string" },
                "snapshot": obj(&["version", "generation", "computedAt"], json!({
                    "version": { "type": "integer" },
                    "generation": { "type": "string" },
                    "computedAt": { "type": "string", "format": "date-time" },
                })),
                "selection": { "type": "object" },
                "totals": { "type": "object" },
                "ontology": array(json!({ "type": "object" })),
                "hierarchy": { "type": "object" },
                "classes": sref("ClassPage"),
                "predicates": sref("PredicatePage"),
                "constraints": sref("ConstraintsLayer"),
            },
            "externalDocs": { "url": api_doc("schema-discovery") },
        }),
    );

    // ----------------------------------------------------------------- commits --
    put(
        "Commit",
        json!({
            "type": "object",
            "required": ["seq", "parent", "ref", "kind", "generation", "bulk"],
            "additionalProperties": true,
            "properties": {
                "seq": { "type": "integer" },
                "parent": nullable("integer"),
                "ref": { "type": "string", "examples": ["commit:42"] },
                "timestamp": { "type": "string", "format": "date-time" },
                "kind": { "type": "string", "examples": ["create", "baseline", "update", "gsp-put", "gsp-post", "gsp-delete", "upload", "load", "reason", "reason-clear", "transaction", "embed", "patch", "merge", "revert", "cherry-pick", "graphrag", "unknown"] },
                "inserted": { "type": "integer", "description": "Omitted when the caller's grants cover only part of the dataset." },
                "deleted": { "type": "integer", "description": "Omitted when the caller's grants cover only part of the dataset." },
                "quads": { "type": "integer", "description": "The dataset size after the commit; omitted for graph-restricted callers." },
                "generation": { "type": "string" },
                "bulk": { "type": "boolean" },
                "exact": { "type": "boolean", "description": "Omitted with the dataset-wide counts for graph-restricted callers." },
                "reconstructed": { "const": true, "description": "Read back from the change log." },
                "unvalidated": { "const": true },
                "message": { "type": "string" },
                "digest": { "type": "string" },
            },
        }),
    );
    put(
        "Receipt",
        obj(
            &["dataset", "datasetId", "committed", "commit"],
            json!({
                "dataset": { "type": "string" },
                "datasetId": { "type": "string" },
                "committed": { "type": "boolean" },
                "commit": sref("Commit"),
            }),
        ),
    );
    put(
        "CommitList",
        json!({
            "type": "object",
            "required": ["dataset", "datasetId", "head", "firstRetained", "complete", "commits", "next"],
            "additionalProperties": true,
            "properties": {
                "dataset": { "type": "string" },
                "datasetId": { "type": "string" },
                "head": { "type": "integer" },
                "firstRetained": { "type": "integer" },
                "complete": { "type": "boolean" },
                "oldestReconstructable": nullable("integer"),
                "commits": array(sref("Commit")),
                "next": { "type": ["string", "null"], "description": "The URL of the next page." },
            },
        }),
    );
    put(
        "SparqlDiff",
        json!({
            "type": "object",
            "required": ["dataset", "datasetId", "from", "to", "vars", "fromRows", "toRows", "same", "added", "removed", "addedRows", "removedRows", "truncated"],
            "properties": {
                "dataset": { "type": "string" },
                "datasetId": { "type": "string" },
                "from": { "type": "object", "properties": { "selector": { "type": "string" }, "commit": sref("Commit") } },
                "to": { "type": "object", "properties": { "selector": { "type": "string" }, "commit": sref("Commit") } },
                "vars": array(json!({ "type": "string" })),
                "fromRows": { "type": "integer", "description": "Rows at the earlier state." },
                "toRows": { "type": "integer", "description": "Rows at the later state." },
                "same": { "type": "integer", "description": "Rows both states have, counted as a bag." },
                "added": { "type": "integer", "description": "Rows only the later state has." },
                "removed": { "type": "integer", "description": "Rows only the earlier state has." },
                "addedRows": array(json!({ "type": "object", "description": "The bound variables as SPARQL JSON terms.", "additionalProperties": true })),
                "removedRows": array(json!({ "type": "object", "additionalProperties": true })),
                "truncated": { "type": "object", "properties": { "added": { "type": "boolean" }, "removed": { "type": "boolean" } } },
            },
        }),
    );
    put(
        "CommitTimeline",
        json!({
            "type": "object",
            "required": ["dataset", "datasetId", "head", "firstSeq", "lastSeq", "commits", "bucketWidth", "readable", "buckets"],
            "properties": {
                "dataset": { "type": "string" },
                "datasetId": { "type": "string" },
                "head": { "type": "integer" },
                "firstSeq": { "type": "integer" },
                "lastSeq": { "type": "integer" },
                "commits": { "type": "integer", "description": "The commits in range whose metadata is retained." },
                "bucketWidth": { "type": "integer", "description": "The commit numbers each bucket spans." },
                "oldestReconstructable": nullable("integer"),
                "readable": { "type": "array", "items": { "type": "object", "properties": { "from": { "type": "integer" }, "to": { "type": "integer" } } } },
                "buckets": array(json!({
                    "type": "object",
                    "required": ["firstSeq", "lastSeq", "firstTime", "lastTime", "commits", "kinds", "merges", "snapshots"],
                    "properties": {
                        "firstSeq": { "type": "integer" },
                        "lastSeq": { "type": "integer" },
                        "firstTime": { "type": "string" },
                        "lastTime": { "type": "string" },
                        "commits": { "type": "integer" },
                        "inserted": { "type": "integer", "description": "Quads added by the bucket's commits; left out for a caller limited to some graphs." },
                        "deleted": { "type": "integer", "description": "Quads removed by the bucket's commits; left out for a caller limited to some graphs." },
                        "kinds": { "type": "object", "additionalProperties": { "type": "integer" } },
                        "merges": { "type": "integer" },
                        "snapshots": { "type": "integer" },
                    },
                })),
            },
        }),
    );
    // ---------------------------------------------------------------- branches --
    let commit_ref = || {
        json!({
            "type": "object",
            "properties": {
                "branch": { "type": ["string", "null"] },
                "branchId": { "type": "string" },
                "seq": { "type": "integer" },
            },
        })
    };
    put(
        "Branch",
        obj(
            &["name", "id", "head", "protected", "storage"],
            json!({
                "name": { "type": "string" },
                "id": { "type": "string", "description": "The branch id (the dataset id for `main`)." },
                "ordinal": { "type": "integer" },
                "head": { "type": ["integer", "null"] },
                "modified": { "type": ["string", "null"] },
                "from": with_desc(commit_ref(), "The commit the branch started from (`null` for `main`)."),
                "upstream": { "type": ["string", "null"] },
                "mergeBase": { "type": ["object", "null"] },
                "ahead": { "type": "integer" },
                "behind": { "type": "integer" },
                "protected": { "type": "boolean" },
                "changeRequests": with_desc(boolean(), "Merges into the branch need an approved change request of the vocabulary that governs it."),
                "note": { "type": ["string", "null"] },
                "created": { "type": "string" },
                "scratch": {
                    "type": ["object", "null"],
                    "description": "Set on a scratch branch that the MCP tool create_branch made (C17 §5.7, C33): the principal that created it, `keep` when the branch never expires, and `sharedWith` when handed off to reviewer principals.",
                    "properties": {
                        "creator": { "type": "string" },
                        "keep": { "type": "boolean" },
                        "sharedWith": {
                            "type": "array",
                            "maxItems": sparkles::branch::MAX_HANDOFF_RECIPIENTS,
                            "description": "Canonical principal IDs (user:<name>, token:<id>, oidc:<sub-or-email>, proxy:<name>, anonymous, or local; at most 16). Stored sorted and deduplicated after trimming outer whitespace; each trimmed ID is at most 200 UTF-8 bytes (`maxLength: 200` bounds Unicode characters) with no C0/C1 control characters or leading/trailing whitespace in `<identity>`.",
                            "items": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 200,
                                "pattern": "^(local|anonymous|(user|token|oidc|proxy):([^\\s\\u0000-\\u001f\\u007f-\\u009f]|[^\\s\\u0000-\\u001f\\u007f-\\u009f][^\\u0000-\\u001f\\u007f-\\u009f]*[^\\s\\u0000-\\u001f\\u007f-\\u009f]))$",
                            },
                        },
                    },
                },
                "storage": {
                    "type": "object",
                    "properties": {
                        "linked": { "type": "boolean", "description": "The branch still reads its upstream's index files." },
                        "ownBytes": { "type": "integer" },
                        "heldBytes": { "type": "integer" },
                        "generation": { "type": "string" },
                    },
                },
                "broken": { "type": "boolean" },
                "grantsChanged": { "type": "integer", "description": "After a rename: the configured grants that cover one of the two names and not the other." },
            }),
        ),
    );
    put(
        "BranchList",
        obj(
            &["dataset", "datasetId", "branches"],
            json!({
                "dataset": { "type": "string" },
                "datasetId": { "type": "string" },
                "branches": array(sref("Branch")),
                "exemptPredicates": array(json!({ "type": "string" })),
            }),
        ),
    );
    put(
        "BranchSettings",
        obj(
            &[],
            json!({
                "dataset": { "type": "string" },
                "exemptPredicates": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Predicate IRIs whose cells never conflict in the dataset's merges.",
                },
            }),
        ),
    );
    put(
        "RelinkResult",
        obj(
            &[
                "dataset",
                "branch",
                "branchId",
                "generation",
                "quads",
                "baseCommit",
            ],
            json!({
                "dataset": { "type": "string" },
                "branch": { "type": "string" },
                "branchId": { "type": "string" },
                "generation": { "type": "string", "description": "The linked generation the relink published, or the current one when it was abandoned." },
                "quads": { "type": "integer" },
                "baseCommit": { "type": "integer", "description": "The commit of main whose index the branch now links to." },
                "caughtUpCommits": { "type": "integer", "description": "The branch's commits made during the relink and carried into the new generation." },
                "abandoned": { "type": "string", "description": "Why the relink published nothing." },
                "mode": { "type": "string" },
                "fullReason": { "type": "string" },
                "blocksRewritten": { "type": "integer" },
                "blocksCopied": { "type": "integer" },
                "lockMs": { "type": "number", "description": "How long the switch held the branch's writer lock." },
                "buildMs": { "type": "number" },
                "totalMs": { "type": "number" },
            }),
        ),
    );
    put(
        "CommitGraph",
        obj(
            &["dataset", "datasetId", "branches", "commits", "next"],
            json!({
                "dataset": { "type": "string" },
                "datasetId": { "type": "string" },
                "branches": array(obj(
                    &["name", "id", "head", "from", "upstream"],
                    json!({
                        "name": { "type": "string" },
                        "id": { "type": "string" },
                        "ordinal": { "type": "integer" },
                        "head": { "type": "integer" },
                        "modified": { "type": "string" },
                        "from": with_desc(
                            {
                                let mut f = commit_ref();
                                f["type"] = json!(["object", "null"]);
                                f
                            },
                            "The commit the branch started from (`null` for `main`).",
                        ),
                        "upstream": { "type": ["string", "null"] },
                        "created": { "type": "string" },
                    }),
                )),
                "commits": array(json!({
                    "allOf": [sref("Commit")],
                    "properties": {
                        "branch": { "type": "string", "description": "The branch that made the commit." },
                        "branchId": { "type": "string" },
                        "parents": array(commit_ref()),
                        "mergedFrom": commit_ref(),
                        "replayedFrom": commit_ref(),
                        "reconstructable": { "type": "boolean" },
                        "snapshots": array(json!({ "type": "string" })),
                    },
                })),
                "next": { "type": ["string", "null"], "description": "The URL of the next page." },
            }),
        ),
    );
    put(
        "BranchCreate",
        obj(
            &["name"],
            json!({
                "name": { "type": "string", "pattern": "^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$" },
                "from": { "type": "string", "description": "The branch to start from (default `main`)." },
                "at": { "type": "string", "description": "The commit of `from` to start at (default `head`)." },
                "protected": { "type": "boolean" },
                "note": { "type": "string" },
            }),
        ),
    );
    put(
        "BranchPatch",
        obj(
            &[],
            json!({
                "name": { "type": "string", "description": "A new name: the branch keeps its id, commits and storage." },
                "protected": { "type": "boolean" },
                "note": { "type": ["string", "null"] },
                "scratch": { "type": "boolean", "enum": [false], "description": "`false` clears the scratch mark, so the branch becomes an ordinary branch that never expires and that only grants without graph restrictions merge or delete. Needs `admin` on the branch." },
                "sharedWith": {
                    "type": "array",
                    "maxItems": sparkles::branch::MAX_HANDOFF_RECIPIENTS,
                    "items": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 200,
                        "pattern": "^(local|anonymous|(user|token|oidc|proxy):([^\\s\\u0000-\\u001f\\u007f-\\u009f]|[^\\s\\u0000-\\u001f\\u007f-\\u009f][^\\u0000-\\u001f\\u007f-\\u009f]*[^\\s\\u0000-\\u001f\\u007f-\\u009f]))$",
                    },
                    "description": "Canonical principal IDs (user:<name>, token:<id>, oidc:<sub-or-email>, proxy:<name>, anonymous, or local; at most 16) to hand a scratch branch off to for review (C33). The server trims outer whitespace, deduplicates, and sorts entries, and enforces a 200-byte UTF-8 limit per ID (`maxLength: 200` bounds Unicode characters) with no C0/C1 control characters or leading/trailing whitespace in `<identity>`. Creator or branch `admin` only; cannot be combined with `scratch: false`.",
                },
            }),
        ),
    );
    put(
        "MergeRequest",
        obj(
            &["source"],
            json!({
                "source": { "type": "string" },
                "target": { "type": "string", "description": "Default `main`." },
                "ff": string_enum(&["auto", "only", "replay"]),
                "squash": { "type": "boolean", "description": "Apply the changes as one commit that records no second parent." },
                "exempt": { "type": "array", "items": { "type": "string" }, "description": "Predicate IRIs whose cells never conflict in this merge, besides the dataset's." },
                "conflicts": string_enum(&["cell", "subject", "quad"]),
                "onConflict": string_enum(&["fail", "ours", "theirs", "union"]),
                "resolutions": array(json!({
                    "type": "object",
                    "required": ["take"],
                    "properties": {
                        "graph": { "type": ["string", "null"], "description": "N-Triples; `null` is the default graph." },
                        "subject": { "type": "string" },
                        "predicate": { "type": "string" },
                        "take": string_enum(&["ours", "theirs", "base", "union", "objects"]),
                        "objects": array(json!({ "type": "string" })),
                    },
                })),
                "expect": {
                    "type": "object",
                    "properties": { "source": { "type": "integer", "minimum": 0, "maximum": u64::MAX }, "target": { "type": "integer", "minimum": 0, "maximum": u64::MAX }, "sourceId": { "type": "string", "format": "uuid" }, "targetId": { "type": "string", "format": "uuid" } },
                    "description": "The heads the caller saw: `409 head-moved` when either moved. Optional sourceId and targetId pin the branch incarnations and return 412 when one changed, and a gate override needs all four fields. Supplied heads must be unsigned 64-bit integers. A malformed expect object, head or UUID returns 400 invalid-merge; null is invalid. Omitted fields and an empty object are allowed.",
                },
                "base": { "type": "object", "description": "The merge base to use among several." },
                "inferences": string_enum(&["exclude", "include"]),
                "limit": { "type": "integer" },
                "message": { "type": "string" },
                "dryRun": { "type": "boolean" },
                "gateOverride": sref("GateOverride"),
                "entailments": {"type":"boolean","description":"Include complete candidate entailment changes. Requires dryRun=true."},
                "profile":string(),"rules":string(),"inputs":sref("AnalysisInputs"),"vocabularies":strings(),"geoDefaultGeometry":boolean(),
                "timeout":{"type":"number","exclusiveMinimum":0},"maxMemory":int(),"maxInferred":int(),"threads":int(),
            }),
        ),
    );
    put(
        "GateOverride",
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["reason", "checks"],
            "description": "An override of a failing merge gate. It needs admin on the target and `expect` with both heads and both branch ids, and it must name every blocking check. A suite that was not judged cannot be overridden: a missing, invalid or changed suite, changed shapes, a blocking check that timed out, could not run or exceeded a budget before it proved a violation, and a gate past its report budget. An advisory check's error is reported and does not change the verdict, and a blocking check that proved a violation before it stopped is a judged failure. The run record keeps the caller's name and the reason.",
            "properties": {
                "reason": { "type": "string", "maxLength": 4096 },
                "checks": { "type": "array", "items": { "type": "string" }, "description": "The IRIs of the blocking checks the override accepts." },
            },
        }),
    );
    put(
        "GateVerdict",
        json!({
            "type": "object",
            "additionalProperties": true,
            "required": ["passed", "suites"],
            "description": "The verdict of the target's required gate suites on a merge candidate.",
            "properties": {
                "passed": { "type": "boolean" },
                "overridden": { "type": ["object", "null"], "description": "The override that let a failed gate merge." },
                "source": { "type": ["object", "null"], "description": "The source branch, its `branchId` and head `seq`, which an override names in `expect`." },
                "target": { "type": ["object", "null"], "description": "The target branch, its `branchId` and head `seq`, which an override names in `expect`." },
                "suites": array(json!({
                    "type": "object",
                    "additionalProperties": true,
                    "properties": {
                        "suite": { "type": "string" },
                        "revision": { "type": "string" },
                        "passed": { "type": "boolean" },
                        "blocked": strings(),
                        "error": { "type": ["string", "null"], "description": "Why the suite was not judged, such as `suite-missing`, `suite-invalid`, `suite-revision-mismatch`, `suite-input-changed`, `check-timeout`, `budget-exceeded` or `gate-report-too-large`. No override covers it." },
                        "report": { "type": "object" },
                    },
                })),
            },
        }),
    );
    let mut refusal = error_properties.clone();
    refusal["gate"] = sref("GateVerdict");
    put(
        "GateRefusal",
        json!({
            "type": "object",
            "required": ["error"],
            "additionalProperties": true,
            "description": "A merge refused by its target's gate (`gate-failed`, with the verdict) or by the write guard (`validation-failed`): the `Error` body with the gate's verdict.",
            "properties": refusal,
        }),
    );
    put(
        "GateRequirement",
        obj(
            &["suites"],
            json!({ "suites": { "type": "array", "maxItems": 32, "items": { "type": "string" }, "description": "The IRIs of the suites, each stored in the graph of that name." } }),
        ),
    );
    put(
        "GateSuites",
        json!({
            "type": "object",
            "required": ["branch", "suites"],
            "properties": {
                "branch": { "type": "string" },
                "suites": array(json!({
                    "type": "object",
                    "required": ["suite", "revision", "state"],
                    "properties": {
                        "suite": { "type": "string" },
                        "revision": { "type": "string" },
                        "inputs": { "type": "object", "additionalProperties": { "type": "string" }, "description": "The digest of each shapes graph the suite reads, pinned with it." },
                        "state": string_enum(&["current", "changed", "missing", "invalid"]),
                        "currentRevision": { "type": ["string", "null"] },
                    },
                })),
            },
        }),
    );
    put(
        "GateRuns",
        json!({
            "type": "object",
            "required": ["branch", "runs"],
            "properties": {
                "branch": { "type": "string" },
                "next": { "type": ["integer", "null"], "description": "The `after` of the next page, when there is one." },
                "runs": array(json!({
                    "type": "object",
                    "additionalProperties": true,
                    "required": ["run", "suite", "revision", "passed", "stale"],
                    "properties": {
                        "run": { "type": "string" },
                        "suite": { "type": "string" },
                        "revision": { "type": "string" },
                        "passed": { "type": "boolean" },
                        "source": { "type": "object" },
                        "target": { "type": "object" },
                        "created": { "type": ["string", "null"] },
                        "inputs": { "type": "object", "additionalProperties": { "type": "string" } },
                        "overridden": { "type": ["object", "null"] },
                        "report": { "type": "object" },
                        "stale": { "type": "boolean" },
                        "staleInputs": strings(),
                    },
                })),
            },
        }),
    );
    put(
        "PickRequest",
        obj(
            &[],
            json!({
                "conflicts": string_enum(&["cell", "subject", "quad"]),
                "onConflict": string_enum(&["fail", "ours", "theirs", "union"]),
                "resolutions": array(json!({ "type": "object", "description": "As in a MergeRequest." })),
                "exempt": { "type": "array", "items": { "type": "string" } },
                "expect": {
                    "type": "object",
                    "properties": { "target": { "type": "integer", "minimum": 0, "maximum": u64::MAX }, "targetId": { "type": "string", "format": "uuid" } },
                    "description": "The head of the branch written to that the caller saw: `409 head-moved` when it moved. Optional targetId pins the target branch incarnation and returns 412 when it changed. Supplied heads must be unsigned 64-bit integers. A malformed expect object, head or UUID returns 400 invalid-merge; null is invalid, and source and sourceId return 400 invalid-merge, since the query names the commit. Omitted fields and an empty object are allowed.",
                },
                "inferences": string_enum(&["exclude", "include"]),
                "limit": { "type": "integer" },
                "message": { "type": "string" },
                "dryRun": { "type": "boolean" },
                "entailments": {"type":"boolean","description":"Include complete candidate entailment changes. Requires dryRun=true."},
                "profile":string(),"rules":string(),"inputs":sref("AnalysisInputs"),"vocabularies":strings(),"geoDefaultGeometry":boolean(),
                "timeout":{"type":"number","exclusiveMinimum":0},"maxMemory":int(),"maxInferred":int(),"threads":int(),
            }),
        ),
    );
    put(
        "MergeResult",
        json!({
            "type": "object",
            "additionalProperties": true,
            "required": ["merged", "upToDate", "fastForward", "source", "target", "changes", "conflicts"],
            "properties": {
                "merged": { "type": "boolean" },
                "upToDate": { "type": "boolean" },
                "fastForward": { "type": "boolean" },
                "squashed": { "type": "boolean", "description": "A squash merge: the commit records no second parent." },
                "source": { "type": "object" },
                "target": { "type": "object" },
                "base": { "type": ["object", "null"] },
                "changes": { "type": "object", "properties": { "inserted": { "type": "integer" }, "deleted": { "type": "integer" } } },
                "conflicts": { "type": "object", "properties": { "found": { "type": "integer" }, "resolved": { "type": "integer" } } },
                "conflictCount": { "type": "integer", "description": "A preview's conflicts that remain." },
                "commit": { "description": "The merge commit, or the last commit of a replay.", "oneOf": [sref("Commit"), { "type": "null" }] },
                "replayed": {
                    "type": ["array", "null"],
                    "description": "With `ff: \"replay\"`, the source commits replayed, in order, each with the commit it became (`null` in a preview).",
                    "items": { "type": "object", "properties": { "from": commit_ref(), "commit": { "type": ["integer", "null"] } } },
                },
                "inferences": { "type": ["object", "null"] },
                "gate": { "type": "object", "additionalProperties": true, "description": "The verdict of the target's required gate suites: `passed`, `overridden` and each suite's report." },
                "entailments":{"anyOf":[sref("EntailmentDiff"),{"type":"null"}]},
                "entailmentsUnavailable":string(), "previewOutcome":string(),
            },
        }),
    );
    put(
        "ConflictReport",
        json!({
            "type": "object",
            "additionalProperties": true,
            "required": ["error", "code"],
            "properties": {
                "error": { "type": "string" },
                "code": { "type": "string" },
                "source": commit_ref(),
                "target": commit_ref(),
                "base": { "type": ["object", "null"] },
                "scope": string_enum(&["cell", "subject", "quad"]),
                "conflicts": { "type": "integer" },
                "truncated": { "type": "boolean" },
                "graphs": array(json!({ "type": "object" })),
                "cells": array(json!({
                    "type": "object",
                    "properties": {
                        "graph": { "type": ["string", "null"] },
                        "subject": { "type": "string" },
                        "predicate": { "type": "string" },
                        "base": array(json!({ "type": "string" })),
                        "ours": array(json!({ "type": "string" })),
                        "theirs": array(json!({ "type": "string" })),
                    },
                })),
            },
        }),
    );
    put(
        "CommitResponse",
        obj(
            &["dataset", "datasetId", "commit"],
            json!({
                "dataset": { "type": "string" },
                "datasetId": { "type": "string" },
                "commit": sref("Commit"),
            }),
        ),
    );

    // ------------------------------------------------------------------ SPARQL --
    put(
        "RdfTerm",
        json!({
            "type": "object",
            "required": ["type", "value"],
            "properties": {
                "type": string_enum(&["uri", "bnode", "literal", "triple"]),
                "value": { "oneOf": [{ "type": "string" }, sref("TripleTerm")] },
                "datatype": { "type": "string" },
                "xml:lang": { "type": "string" },
                "its:dir": string_enum(&["ltr", "rtl"]),
            },
        }),
    );
    put(
        "TripleTerm",
        obj(
            &["subject", "predicate", "object"],
            json!({ "subject": sref("RdfTerm"), "predicate": sref("RdfTerm"), "object": sref("RdfTerm") }),
        ),
    );
    put(
        "SparqlResults",
        with_desc(
            obj(
                &["head"],
                json!({
                    "head": obj(&[], json!({
                        "vars": array(json!({ "type": "string" })),
                        "link": array(json!({ "type": "string" })),
                    })),
                    "results": obj(&["bindings"], json!({
                        "bindings": array(json!({ "type": "object", "additionalProperties": sref("RdfTerm") })),
                    })),
                    "boolean": { "type": "boolean" },
                }),
            ),
            "SPARQL 1.1 Query Results JSON: `results` for SELECT, `boolean` for ASK.",
        ),
    );
    put(
        "PlanNode",
        json!({
            "type": "object",
            "required": ["operator", "description", "children"],
            "additionalProperties": true,
            "properties": {
                "planFormat": { "type": "integer", "enum": [2], "description": "On the root only. A plan deeper than 256 levels is in plan format 2, whose nodes have no `id`, and a client derives each id from the shape of the plan. A plan without this member is in format 1. A reader refuses a format it does not know." },
                "id": { "type": "string", "description": "The node id: the path of child indexes from the root, such as `0.1.2`. Valid only within the plan of the same response. Absent in plan format 2." },
                "operator": { "type": "string" },
                "description": { "type": "string" },
                "columns": array(json!({ "type": "string" })),
                "sortedOn": array(json!({ "type": "string" })),
                "estimatedRows": { "type": "number", "description": "`-1` when the caller's view hides estimates." },
                "estimatedCost": { "type": "number" },
                "actualRows": { "type": "number", "description": "`-1` when the node did not run." },
                "timeMs": { "type": "number", "description": "Inclusive of the children." },
                "cached": { "type": "boolean", "description": "The result came from the result cache. The children are the subtree it was computed from, each `skipped`." },
                "skipped": { "type": "string", "description": "Why the node did not run, such as an empty left side of a join." },
                "stoppedEarly": { "type": "boolean", "description": "A `LIMIT`, `ASK` or `EXISTS` stopped the node once it had enough rows." },
                "complete": { "type": "boolean", "description": "`false` on the nodes whose counts a failure cut short." },
                "runs": { "type": "integer", "description": "How often the node ran, when more than once. Its counts are of the last run and its time spans all of them." },
                "pushedFilters": array(json!({ "type": "string" })),
                "estimateGuessed": { "type": "boolean", "description": "The estimate is a constant guess, as for `SERVICE`." },
                "patterns": array(sref("PlanPattern")),
                "filterVars": { "type": "array", "items": { "type": "string" }, "description": "On a filter, the query variables its expression reads." },
                "joinVars": { "type": "array", "items": { "type": "string" }, "description": "On a join, the query variables it joins on." },
                "children": array(sref("PlanNode")),
                "counters": { "type": "object" },
                "warnings": array(obj(&["code", "message"], json!({ "code": { "type": "string" }, "message": { "type": "string" } }))),
            },
        }),
    );
    put(
        "PlanPattern",
        json!({
            "type": "object",
            "required": ["s", "p", "o", "occurrence"],
            "additionalProperties": false,
            "description": "A triple pattern or path of the query that a plan node reads, listed in query order on the node's `patterns`. A variable of the query is written `?name`, and a blank node or a variable the planner made is written `?_`.",
            "properties": {
                "s": { "type": "string", "description": "The subject as an N-Triples term or a variable." },
                "p": { "type": "string", "description": "The predicate, or a path with full IRIs in angle brackets and no spaces, such as `<http://example.org/partOf>+`." },
                "o": { "type": "string", "description": "The object as an N-Triples term or a variable." },
                "graph": { "type": "string", "description": "The graph term of the `GRAPH` around the pattern." },
                "occurrence": { "type": "integer", "minimum": 0, "description": "The pattern's index among equal patterns of the query, from 0." },
            },
        }),
    );
    put(
        "CursorPlan",
        obj(
            &[
                "operator",
                "materializes",
                "fullInputBeforeOutput",
                "growingState",
                "complete",
                "children",
            ],
            json!({
                "planFormat": { "type": "integer", "enum": [2], "description": "On the root only. A plan deeper than 256 levels is in plan format 2, whose nodes have no `id`, and a client derives each id from the shape of the plan. A plan without this member is in format 1. A reader refuses a format it does not know." },
                "id": { "type": "string", "description": "The node id, the same as the operator's. Absent in plan format 2." },
                "operator": sref("PlanNode"),
                "materializes": { "type": "boolean" },
                "fullInputBeforeOutput": { "type": "boolean" },
                "growingState": { "type": "boolean" },
                "complete": { "type": "boolean" },
                "reason": { "type": ["string", "null"] },
                "children": array(sref("CursorPlan")),
            }),
        ),
    );
    put(
        "SparklesResult",
        json!({
            "type": "object",
            "required": ["queryType", "meta"],
            "description": "`application/x-sparkles+json`, the UI's result format.",
            "properties": {
                "queryType": string_enum(&["SELECT", "ASK", "CONSTRUCT", "DESCRIBE"]),
                "vars": array(json!({ "type": "string" })),
                "rows": array(array(json!({ "oneOf": [{ "type": "null" }, sref("RdfTerm")] }))),
                "boolean": { "type": "boolean" },
                "triples": array(array(sref("RdfTerm"))),
                "meta": {
                    "type": "object",
                    "additionalProperties": true,
                    "properties": {
                        "totalRows": { "type": ["integer", "null"], "description": "Null when streaming stopped before exhaustion." },
                        "status": { "type": "string", "enum": ["complete", "stopped"], "description": "Native streaming completion; absent on eager results." },
                        "sentRows": { "type": "integer" },
                        "timing": { "type": "object" },
                        "plan": { "oneOf": [sref("PlanNode"), sref("CursorPlan")] },
                        "memory": { "type": "object" },
                        "rowsProduced": { "type": "integer" },
                        "commit": { "type": "integer" },
                        "datasetId": { "type": "string" },
                        "io": { "type": "object", "properties": {
                            "pagesTruncated": { "type": "boolean", "description": "True when the shared profiling epoch omitted pages because of its 65,536-entry inventory or range cap. False records no cap omission and does not promise complete coverage. Process counter snapshots omit this field." }
                        }, "additionalProperties": true, "description": "Reads of the index and vocabulary files; present when the request has `profile=io`. Page fields describe the first-admitted best-effort sample shared by overlapping profiles. Touched and resident counts are additive lower bounds; broughtIn is the nonnegative sample resident-count delta, not a lower bound on the full-set delta or physical I/O. Numeric observations cover actual mapped value, kind and rank loads independently of advice; resident head copies add no mapped observations." },
                    },
                },
            },
            "externalDocs": { "url": api_doc("applicationx-sparklesjson-ui-result-format") },
        }),
    );
    put(
        "Explain",
        obj(
            &["algebra", "plan"],
            json!({
                "algebra": { "type": "string", "description": "The algebra in SSE." },
                "plan": sref("PlanNode"),
            }),
        ),
    );
    put(
        "UpdateResult",
        json!({
            "type": "object",
            "additionalProperties": true,
            "description": "Statistics of a SPARQL update. With `receipt=true` or `Accept: application/x-sparkles+json` the body also has the members of a `Receipt`.",
            "properties": {
                "inserted": { "type": "integer" },
                "deleted": { "type": "integer" },
                "operations": { "type": "integer" },
                "memPeakBytes": { "type": "integer" },
                "rowsProduced": { "type": "integer" },
                "timing": { "type": "object" },
            },
        }),
    );
    put(
        "PatchResult",
        json!({
            "type": "object",
            "additionalProperties": true,
            "description": "What applying an RDF Patch did. With `receipt=true` or `Accept: application/x-sparkles+json` the body also has the members of a `Receipt`.",
            "properties": {
                "committed": { "type": "boolean", "description": "Whether the patch made a commit." },
                "inserted": { "type": "integer", "description": "`A` rows that added a quad." },
                "deleted": { "type": "integer", "description": "`D` rows that removed a quad." },
                "prefixesSet": { "type": "integer" },
                "prefixesRemoved": { "type": "integer" },
                "rows": { "type": "integer", "description": "The rows read, up to a `TA` that aborted the patch." },
                "aborted": { "type": "boolean", "description": "A `TA` row aborted the patch, and nothing was applied." },
                "prevChecked": { "type": "boolean", "description": "An own-dataset `prev` was successfully checked against the transaction head." },
                "timing": { "type": "object" },
            },
        }),
    );
    put(
        "WriteCount",
        json!({
            "type": "object",
            "additionalProperties": true,
            "description": "Fuseki's answer to a Graph Store write or an upload, the quads added. With a receipt it also has the members of a `Receipt`. Uploads of tables add `tables`.",
            "properties": {
                "count": { "type": "integer" },
                "tripleCount": { "type": "integer" },
                "quadCount": { "type": "integer" },
                "tables": array(json!({ "type": "object" })),
            },
        }),
    );

    // --------------------------------------------------------------- formatter --
    put(
        "FormatOptions",
        obj(
            &[],
            json!({
                "lineWidth": { "type": "integer", "minimum": 40, "maximum": 400, "default": 100 },
                "indentWidth": { "type": "integer", "minimum": 1, "maximum": 8, "default": 2 },
                "prefixGroups": array(array(json!({ "type": "string" }))),
                "typeShorthand": { "type": "boolean", "default": true },
                "compactIris": { "type": "boolean", "default": true },
                "quoteStyle": { "type": "string", "enum": ["double", "preserve"], "default": "double" },
                "operatorPosition": { "type": "string", "enum": ["leading", "trailing"], "default": "leading" },
                "alignValues": { "type": "boolean", "default": false },
                "prunePrefixes": { "type": "boolean", "default": false },
                "directiveStyle": { "type": "string", "enum": ["sparql", "turtle"], "default": "sparql" },
                "turtleLayout": { "type": "string", "enum": ["diff", "conventional"], "default": "diff" },
                "sort": { "type": "boolean", "default": false },
            }),
        ),
    );
    put(
        "FormatRequest",
        obj(
            &["text"],
            json!({
                "text": { "type": "string" },
                "language": sref("FormatLanguage"),
                "cursorOffset": { "type": "integer", "description": "In UTF-16 code units." },
                "options": sref("FormatOptions"),
            }),
        ),
    );
    put(
        "FormatLanguage",
        string_enum(&[
            "sparql", "turtle", "trig", "ntriples", "nquads", "jsonld", "shaclc",
        ]),
    );
    put(
        "FormatResult",
        obj(
            &["text", "changed", "language", "cursorOffset", "warnings"],
            json!({
                "text": { "type": "string" },
                "changed": { "type": "boolean" },
                "language": { "type": "string" },
                "cursorOffset": nullable("integer"),
                "warnings": array(obj(&["code", "message", "line", "column"], json!({
                    "code": { "type": "string" },
                    "message": { "type": "string" },
                    "line": { "type": "integer" },
                    "column": { "type": "integer" },
                }))),
            }),
        ),
    );

    // ---------------------------------------------------------- authentication --
    put(
        "AuthConfig",
        json!({
            "type": "object",
            "required": ["enabled"],
            "additionalProperties": true,
            "properties": {
                "enabled": { "type": "boolean" },
                "methods": array(string_enum(&["oidc", "token", "password", "proxy"])),
                "oidc": obj(&[], json!({ "loginUrl": { "type": "string" }, "displayName": { "type": "string" } })),
                "cli": obj(&[], json!({
                    "authorizeUrl": { "type": "string" },
                    "deviceAuthorizationEndpoint": { "type": "string" },
                    "tokenEndpoint": { "type": "string" },
                    "deviceVerificationUri": { "type": "string" },
                })),
            },
        }),
    );
    put(
        "LoginRequest",
        json!({
            "type": "object",
            "description": "A user and password, or an API token when `session.token_login` is on.",
            "properties": {
                "user": { "type": "string" },
                "password": { "type": "string", "format": "password" },
                "token": { "type": "string", "format": "password" },
            },
        }),
    );
    put(
        "Logout",
        obj(&["redirect"], json!({ "redirect": nullable("string") })),
    );
    put(
        "TokenRequest",
        obj(
            &[],
            json!({
                "name": { "type": "string" },
                "datasets": { "type": "object", "additionalProperties": sref("Level") },
                "server": array(string_enum(&["metrics", "federate", "server-admin"])),
                "expiresIn": { "type": "string", "examples": ["30d"] },
            }),
        ),
    );
    put(
        "TokenInfo",
        json!({
            "type": "object",
            "required": ["id"],
            "additionalProperties": true,
            "properties": {
                "id": { "type": "string", "examples": ["tok_…"] },
                "name": { "type": "string" },
                "scope": { "type": "object" },
                "created": { "type": "string", "format": "date-time" },
                "expires": nullable("string"),
                "lastUsed": nullable("string"),
                "via": { "type": "string" },
                "client": { "type": "string" },
                "owner": { "type": "string" },
            },
        }),
    );
    put(
        "TokenCreated",
        json!({
            "allOf": [
                sref("TokenInfo"),
                obj(&["token"], json!({ "token": { "type": "string", "description": "The secret, `spk_…`. It appears only in this response." } })),
            ],
        }),
    );
    put(
        "TokenList",
        obj(&["tokens"], json!({ "tokens": array(sref("TokenInfo")) })),
    );
    put(
        "Revoked",
        obj(&["revoked"], json!({ "revoked": { "type": "integer" } })),
    );
    put(
        "DeviceAuthorization",
        obj(
            &[
                "device_code",
                "user_code",
                "verification_uri",
                "expires_in",
                "interval",
            ],
            json!({
                "device_code": { "type": "string" },
                "user_code": { "type": "string", "examples": ["WDJB-MJHT"] },
                "verification_uri": { "type": "string" },
                "verification_uri_complete": { "type": "string" },
                "expires_in": { "type": "integer" },
                "interval": { "type": "integer" },
            }),
        ),
    );
    put(
        "TokenGrant",
        json!({
            "type": "object",
            "required": ["grant_type"],
            "description": "RFC 8628 device code grant, or the authorization code grant of the browser login with PKCE.",
            "properties": {
                "grant_type": string_enum(&["urn:ietf:params:oauth:grant-type:device_code", "authorization_code"]),
                "device_code": { "type": "string" },
                "code": { "type": "string" },
                "code_verifier": { "type": "string" },
            },
        }),
    );
    put(
        "TokenGrantResponse",
        json!({
            "type": "object",
            "required": ["access_token", "token_type"],
            "additionalProperties": true,
            "properties": {
                "access_token": { "type": "string" },
                "token_type": { "const": "Bearer" },
                "expires_in": { "type": "integer" },
                "token_id": { "type": "string" },
                "principal": { "type": "string" },
            },
        }),
    );
    put(
        "OAuthError",
        obj(
            &["error"],
            json!({
                "error": { "type": "string", "examples": ["authorization_pending", "slow_down", "access_denied", "expired_token", "invalid_request"] },
                "error_description": { "type": "string" },
            }),
        ),
    );

    // ---------------------------------------------- admin bodies, member by member --
    admin::put_all(&mut put);

    // ------------------------------------------------- the other bodies --
    server::put_all(&mut put);
    changes::put_all(&mut put);
    features::put_all(&mut put);
    policies::put_all(&mut put);
    assist::put_all(&mut put);
    model_settings::put_all(&mut put);
    notification_settings::put_all(&mut put);
    watches::put_all(&mut put);
    governance::put_all(&mut put);
    catalog::put_all(&mut put);
    ontology::put_all(&mut put);
    s
}

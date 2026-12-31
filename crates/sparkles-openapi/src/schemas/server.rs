//! Server-wide bodies described member by member: the JSON metrics snapshot, Fuseki's
//! statistics, backup file list and validators, automatic compaction and the segment tier.

use super::*;

/// `{name: integer}` for counters keyed by a label value.
fn counters(description: &str) -> J {
    map_of(int()).desc(description)
}

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    put_obj! { put, "WebInstance" => {
        *"id": string() => "The reserved id self or a published instance key.",
        *"name": string(),
        *"environment": or_null(string_enum(&["local", "staging", "prod"])) => "Null for an unlabelled deployment.",
        *"uiBase": string() => "Relative for self. A peer has an absolute HTTPS URL ending in /ui/.",
    }}
    put_obj! { put, "ServerInstances" => {
        *"current": sref("WebInstance"),
        *"peers": array(sref("WebInstance")),
    }}
    metrics(put);
    derived_table_cache(put);
    server_memory(put);
    fuseki(put);
    compaction(put);
    tiering(put);
}

fn metrics(put: &mut dyn FnMut(&str, J)) {
    let cache_members = props! {
        "bytes": int(),
        "capacityBytes": int(),
        "entries": int(),
        "hits": int(),
        "misses": int(),
    };
    let block_cache = obj_schema! {
        req: ["bytes", "capacityBytes", "entries", "hits", "misses"],
        ..cache_members.clone(),
    };
    let result_cache = obj_schema! {
        req: ["enabled", "bytes", "capacityBytes", "entries", "hits", "misses"],
        ..cache_members,
        "enabled": boolean(),
    };
    let geo = obj_schema! {
        *"enabled": boolean(),
        *"rows": obj_schema! { *"base": int(), *"overlay": int(), *"tail": int() },
        *"buildSeconds": nullable("number"),
        *"candidates": int(),
        *"refined": int(),
        *"matches": int(),
        *"rechecked": int(),
    };
    let query_memory_peak = obj_schema! {
        *"count": int(),
        *"sumBytes": int(),
        *"buckets": array(int()) => "Cumulative counts for `queryMemoryPeakBucketBounds` plus +Inf. The last one equals `count`.",
    };
    let rebuild_duration = obj_schema! {
        *"count": int(),
        *"sumSeconds": num(),
        *"buckets": array(int()) => "Cumulative counts for `rebuildDurationBucketBounds` plus +Inf. The last one equals `count`.",
    };
    let rebuild_reason = obj_schema! {
        *"count": int(),
        *"duration": or_null(rebuild_duration),
    };
    let rebuilds = obj_schema! {
        *"compact": rebuild_reason.clone(),
        *"bulk": rebuild_reason,
    };
    put_obj! { put, "MetricsSnapshot", "The counters of `/$/metrics` as JSON (`?format=json`).", "metrics" => {
        *"formatVersion": const_val(1),
        *"version": string(),
        *"uptimeSeconds": num(),
        *"ready": boolean(),
        *"processResidentBytes": nullable("integer"),
        *"limits": sref("Limits"),
        *"bucketBounds": array(num()) => "Histogram upper bounds in seconds, without +Inf.",
        *"queryMemoryPeakBucketBounds": array(int()) => "Upper bounds in bytes of `datasets[*].queryMemoryPeak.buckets`, without +Inf.",
        *"rebuildDurationBucketBounds": array(num()) => "Upper bounds in seconds of `datasets[*].rebuilds.*.duration.buckets`, without +Inf.",
        *"active": counters("Requests in progress, by operation."),
        *"requests": array(obj_schema! {
            *"dataset": string(),
            *"operation": string(),
            *"outcomes": counters("Completed requests, by outcome."),
            *"count": int(),
            *"sumSeconds": num(),
            *"buckets": array(int()) => "Cumulative counts. The last one, for +Inf, equals `count`.",
            *"responseBytes": int(),
        }),
        *"serviceRequests": array(obj_schema! {
            *"host": string(), *"requests": int(), *"seconds": num(),
        }),
        *"datasets": array(obj_schema! {
            *"name": string(),
            *"quads": int(),
            *"deltaInserts": int(),
            *"deltaDeletes": int(),
            *"walBytes": int(),
            *"diskBytes": int(),
            *"quotaBytes": int() => "0 means unlimited.",
            *"resultRows": int(),
            *"rowsProduced": int() => "Rows produced by all operators of queries and updates.",
            *"queryMemoryPeak": or_null(query_memory_peak),
            *"rebuilds": rebuilds,
            *"budgetExceeded": or_null(counters("Requests over a budget, by budget.")),
            *"rateLimited": or_null(counters("Rate-limited requests, by class.")),
            *"blockCache": block_cache,
            *"resultCache": result_cache,
            *"serviceCache": obj_schema! {
                *"bytes": int(), *"capacityBytes": int(), *"entries": int(),
                *"hits": int(), *"misses": int(),
            },
            *"geo": or_null(geo),
            *"groupCommit": boolean() => "Whether concurrent commits of this persistent dataset share one synchronization.",
            *"commits": obj_schema! {
                *"fences": int() => "Group commit fences that synchronized successfully since the dataset was opened. Failed fences are counted in failures.",
                *"failures": int() => "Fences whose synchronization failed.",
                *"fallbacks": counters("Commits that took the ordinary path, by the first condition that kept them out of a group."),
            },
        }),
    }};
}

fn derived_table_cache(put: &mut dyn FnMut(&str, J)) {
    put_obj! { put, "DerivedTableCache", "Process-wide demand-table cache accounting. Present only when reasoning is built and the caller has the metrics permission.", "query-memory-pool" => {
        *"scope": string_enum(&["process"]),
        *"enabled": boolean(),
        *"capacityBytes": int(),
        *"estimatedBytes": int() => "The calibrated retained-table estimate across cached tables, deduplicated shared chunks, cache keys, hash-table capacity, and allocator metadata, excluding tables kept alive only by callers. Neither allocator usage nor RSS.",
        *"tables": int(),
        *"hits": int(),
        *"misses": int(),
    }};
}

fn server_memory(put: &mut dyn FnMut(&str, J)) {
    let cache_use = obj_schema! { *"capacityBytes": int(), *"bytes": int(), *"entries": int() };
    put_obj! { put, "ServerMemory", "The query memory pool and the caches the datasets share, with each dataset's bytes in them.", "budgets" => {
        *"profile": string_enum(&["default", "small"]),
        "detectedMemoryBytes": nullable("integer") => "Physical capacity bounded by visible cgroup limits.",
        "sizingMemoryBytes": int() => "Startup allowance for automatic cache and pool sizing, including the fallback.",
        "headroomBytes": nullable("integer") => "Current allowance after subtracting constrained cgroup working sets. Null if unknown.",
        *"queryMemoryBytes": nullable("integer") => "The budget of one query (`--query-memory-mb`), `null` when unlimited.",
        *"pool": obj_schema! {
            *"enabled": boolean(),
            "capacityBytes": int(),
            "grantedBytes": int(),
            "waiting": int() => "Requests waiting for admission.",
            "admitted": int(),
            "rejected": int() => "Requests answered `503` after the admission wait.",
            "admissionWaitSeconds": num(),
        },
        "spill": obj_schema! {
            *"enabled": boolean() => "Whether streamed sorts, groupings, DISTINCT and joins may write what outgrows their memory budget to disk (`--spill`, on by default).",
            "capacityBytes": int() => "The disk all queries' spill files may reserve together (`--spill-max-mb`).",
            "queryBytes": nullable("integer") => "The disk one query may reserve (`--query-spill-mb`), `null` when only the total limits it.",
            "reservedBytes": int(),
            "writtenBytes": int(),
            "spilledQueries": int() => "Queries that wrote a spill file since the server started.",
        },
        *"caches": obj_schema! {
            "shared": boolean(),
            "block": cache_use.clone(),
            "result": cache_use.clone(),
            "service": cache_use,
            "history": obj_schema! { *"capacityBytes": int(), *"bytes": int() },
            "derivedTable": sref("DerivedTableCache"),
        },
        *"datasets": array(obj_schema! {
            *"name": string(),
            *"blockBytes": int(),
            *"blockEntries": int(),
            *"resultBytes": int(),
            *"resultEntries": int(),
            *"serviceBytes": int(),
            *"serviceEntries": int(),
        }),
    }};
}

fn fuseki(put: &mut dyn FnMut(&str, J)) {
    let endpoint = obj_schema! {
        *"Requests": int(),
        *"RequestsGood": int(),
        *"RequestsBad": int(),
        *"operation": string(),
        *"description": string(),
    };
    let dataset = obj_schema! {
        *"Requests": int(),
        *"RequestsGood": int(),
        *"RequestsBad": int(),
        *"endpoints": map_of(endpoint) => "The endpoints that had a request, by name. The dataset URL is `_1`, `_2`, …, and a name with two operations appears once per operation as `{name}_{operation}`.",
    };
    put_obj! { put, "FusekiStats", "Fuseki's request counters.", "datasets-admin" => {
        "derivedTableCache": sref("DerivedTableCache"),
        *"datasets": map_of(dataset) => "The counters of each dataset the caller may read, keyed by its path, such as `/ds`.",
    }};
    put_obj! { put, "BackupFiles", "Fuseki's list of N-Quads backup files in `<data>/backups`, sorted.", "datasets-admin" => {
        *"backups": strings(),
    }};
    put_closed! { put, "ValidatorResult", "The JSON answer of a Fuseki validator: `{input, formatted, algebra}` or `{input, errors}` for queries, updates and data, `{iris}` for IRIs and `{langtags}` for language tags.", "validators" => {
        "input": string() => "The query, update or data.",
        "formatted": string(),
        "algebra": string() => "Queries: the algebra in SSE.",
        "errors": array(obj_schema! {
            *"parse-error": string(),
            "parse-error-line": int(),
            "parse-error-column": int(),
        }),
        "iris": array(obj_schema! { *"iri": string(), *"errors": strings(), *"warning": strings() }),
        "langtags": array(obj_schema! {
            *"input": string(),
            *"errors": strings(),
            "formatted": string(),
            "language": string(),
            "script": string(),
            "region": string(),
            "variant": string(),
            "extension": string(),
            "privateuse": string(),
        }),
    }};
}

fn compaction(put: &mut dyn FnMut(&str, J)) {
    let settings = props! {
        "enabled": boolean(),
        "minDeltaQuads": int(),
        "deltaRatio": num(),
        "maxDeltaQuads": int(),
        "maxDeltaMb": int(),
        "maxWalMb": int(),
        "idleSeconds": int(),
        "maxAgeSeconds": int(),
        "minIntervalSeconds": int(),
        "partial": string_enum(&["auto", "off", "always"]),
    };
    let all: Vec<&str> = settings
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    put_closed! { put, "CompactionPolicy", "The settings a dataset overrides. `0` turns off the size, idle and age triggers it is the limit of. An unknown setting is a `400`.", "automatic-compaction" => {
        ..settings.clone(),
        "format": int() => "Ignored. Stored settings carry it.",
    }};
    let policy = obj(&all, settings.clone());
    let own = closed(&[], settings);
    put_obj! { put, "CompactionStatus", "The dataset's automatic compaction: its settings, state, measures and last run.", "automatic-compaction" => {
        *"dataset": string(),
        *"enabled": boolean() => "The server's switch, the dataset's own and a writable server.",
        *"serverEnabled": boolean() => "False under `--no-auto-compact`.",
        *"policy": policy => "The settings in effect.",
        *"own": own => "The settings the dataset overrides.",
        *"state": string_enum(&["off", "idle", "due", "deferred", "running"]),
        "trigger": string(),
        "triggerKind": string_enum(&["max-delta", "ratio", "delta-bytes", "wal-bytes", "idle", "age"]),
        "deferred": string_enum(&[
            "min-interval", "backoff", "bulk-load", "reasoning", "clone", "backup",
            "restore", "history", "disk", "quota", "running-limit", "slots",
        ]),
        "deferredDetail": string(),
        "task": string() => "The running compaction task.",
        *"measures": obj_schema! {
            *"generation": string(),
            *"baseQuads": int(),
            *"deltaQuads": int(),
            *"deltaBytes": int(),
            *"walBytes": int(),
            *"idleSeconds": nullable("integer"),
            *"oldestChangeSeconds": nullable("integer"),
            *"threshold": int() => "The delta size of the `deltaRatio` trigger.",
        },
        "last": obj_schema! {
            *"automatic": boolean(),
            "trigger": string(),
            *"startedAt": string(),
            *"finishedAt": string(),
            *"seconds": num(),
            *"outcome": string_enum(&["done", "abandoned", "cancelled", "failed"]),
            "generation": string(),
            "lockMs": num(),
            "buildMs": num(),
            "caughtUpCommits": int(),
            "mode": string_enum(&["full", "partial"]),
            "blocksRewritten": int(),
            "blocksCopied": int(),
            "fullReason": string(),
            "error": string(),
        },
        *"automaticRuns": int(),
        *"failures": int() => "Consecutive failed automatic compactions.",
    }};
}

fn tiering(put: &mut dyn FnMut(&str, J)) {
    put_obj! { put, "TieringStatus", "The transfers of a dataset's index to the segment tier.", "segment-tier" => {
        *"dataset": string(),
        *"configured": boolean() => "False on a server without `--segment-tier-config`.",
        *"state": string_enum(&["off", "blocked", "idle", "pending", "deferred", "running"]),
        "blocker": string_enum(&["unconfigured", "memory", "format", "linked", "runs"]) => "Why no range of the current generation can move, when `state` is `blocked`.",
        "deferred": string_enum(&[
            "backoff", "replica", "restore", "compaction", "bulk-load",
            "running-limit", "slots", "read-only",
        ]) => "Why the transfer waits, when `state` is `deferred`.",
        "deferredDetail": string(),
        "task": string() => "The running transfer task.",
        "generation": string() => "The current generation, absent without a segment tier.",
        *"tieredRanges": int() => "Ranges whose bytes are in the backend.",
        *"tieredBytes": int(),
        *"pendingRanges": int() => "Local ranges that can move.",
        *"pendingBytes": int(),
        *"oversizedRanges": int() => "Local ranges larger than the segment cache, which stay local.",
        *"oversizedBytes": int(),
        *"failures": int() => "Consecutive failed tries.",
        "last": obj_schema! {
            *"startedAt": string(),
            *"finishedAt": string(),
            *"seconds": num(),
            *"outcome": string_enum(&["done", "superseded", "cancelled", "failed"]),
            *"ranges": int(),
            *"bytes": int(),
            "error": string(),
        } => "The last transfer since the server started.",
        "cache": obj_schema! {
            *"backend": string() => "The `id` of the backend.",
            *"capacityBytes": int(),
            *"usedBytes": int(),
            *"reservedBytes": int() => "Room held for running downloads.",
            *"files": int(),
            *"fills": int() => "Downloads begun since the server started.",
            *"cancelled": int() => "Downloads that ended because every reader left.",
            *"failed": int(),
        } => "The cache that all datasets share, for a server admin.",
    }};
}

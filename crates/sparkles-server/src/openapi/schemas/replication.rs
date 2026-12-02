//! Replication and role-health OpenAPI schemas (spec F10).

use super::kit::*;
use super::*;

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    put(
        "RoleHealthResponse",
        doc(
            obj(
                &["status"],
                json!({
                    "status": string_enum(&["ok", "unavailable"]),
                    "primaries": strings(),
                    "replicas": strings(),
                    "datasets": strings(),
                }),
            ),
            "Role-aware readiness response for `/$/health/primary`, `/$/health/replica` and `/$/health/read`.",
            "replication",
        ),
    );
    put(
        "ReplicationLineageEntry",
        doc(
            obj(
                &["id", "end", "promoted"],
                json!({
                    "id": string(),
                    "end": int(),
                    "promoted": string(),
                }),
            ),
            "One ancestor identity recorded when a replica is promoted to primary.",
            "replication",
        ),
    );
    put(
        "ReplicationPrimaryRef",
        doc(
            obj(
                &["url", "dataset"],
                json!({
                    "url": string(),
                    "dataset": string(),
                }),
            ),
            "Reference to a replica's upstream primary server URL and dataset name.",
            "replication",
        ),
    );
    put(
        "ReplicationHeadInfo",
        doc(
            obj(
                &["seq", "timestamp", "kind", "quads"],
                json!({
                    "seq": int(),
                    "timestamp": string(),
                    "kind": string(),
                    "quads": int(),
                }),
            ),
            "Head commit summary in a replication status payload.",
            "replication",
        ),
    );
    put(
        "ReplicationFollowerInfo",
        doc(
            obj(
                &[
                    "name",
                    "applied",
                    "appliedStreamPos",
                    "lastSeen",
                    "lagCommits",
                ],
                json!({
                    "name": string(),
                    "applied": int(),
                    "appliedStreamPos": int(),
                    "lastRecordHash": nullable("string"),
                    "address": nullable("string"),
                    "lastSeen": string(),
                    "lagCommits": int(),
                }),
            ),
            "One known follower reported by a primary dataset.",
            "replication",
        ),
    );
    put(
        "ReplicationCaptureSummary",
        doc(
            obj(
                &["id", "commit", "expires", "files"],
                json!({
                    "id": string(),
                    "commit": int(),
                    "expires": string(),
                    "files": int(),
                }),
            ),
            "Summary of an open capture lease on a primary dataset.",
            "replication",
        ),
    );
    put(
        "ReplicationStatus",
        doc(
            obj(
                &["dataset", "role"],
                json!({
                    "dataset": string(),
                    "role": string_enum(&["primary", "replica", "demoted"]),
                    "datasetId": string(),
                    "lineage": array(sref("ReplicationLineageEntry")),
                    "head": sref("ReplicationHeadInfo"),
                    "primary": sref("ReplicationPrimaryRef"),
                    "state": string_enum(&[
                        "bootstrapping",
                        "catching-up",
                        "following",
                        "paused",
                        "disconnected",
                        "stalled",
                        "diverged",
                    ]),
                    "applied": int(),
                    "primaryHead": nullable("integer"),
                    "lagCommits": nullable("integer"),
                    "lagMs": nullable("integer"),
                    "lastContactAgeMs": nullable("integer"),
                    "maxLagCommits": nullable("integer"),
                    "maxLagSeconds": nullable("integer"),
                    "maxContactAgeMs": nullable("integer"),
                    "settingsTag": nullable("string"),
                    "authPolicyDigest": string(),
                    "lastError": nullable("string"),
                    "followers": array(sref("ReplicationFollowerInfo")),
                    "captures": array(sref("ReplicationCaptureSummary")),
                    "holds": strings(),
                }),
            ),
            "Replication role, lineage, follower or lag status for one dataset.",
            "replication",
        ),
    );
    put(
        "CaptureDatasetInfo",
        doc(
            obj(
                &["name", "id", "kind"],
                json!({
                    "name": string(),
                    "id": string(),
                    "kind": string_enum(&["persistent", "memory"]),
                }),
            ),
            "Dataset identity inside a replication capture manifest.",
            "replication",
        ),
    );
    put(
        "CaptureCommitInfo",
        doc(
            obj(
                &[
                    "seq",
                    "timestamp",
                    "kind",
                    "inserted",
                    "deleted",
                    "quads",
                    "bulk",
                    "exact",
                    "unvalidated",
                ],
                json!({
                    "seq": int(),
                    "timestamp": string(),
                    "kind": string(),
                    "inserted": int(),
                    "deleted": int(),
                    "quads": int(),
                    "bulk": boolean(),
                    "exact": boolean(),
                    "unvalidated": boolean(),
                }),
            ),
            "Commit metadata at the cut of a replication capture.",
            "replication",
        ),
    );
    put(
        "CaptureFileEntry",
        doc(
            obj(
                &["path", "kind", "size"],
                json!({
                    "path": string(),
                    "kind": string_enum(&["immutable", "append", "meta"]),
                    "size": int(),
                }),
            ),
            "One file listed in a replication capture manifest.",
            "replication",
        ),
    );
    put(
        "CaptureManifest",
        doc(
            obj(
                &[
                    "format",
                    "captureKind",
                    "minimumReader",
                    "id",
                    "expires",
                    "dataset",
                    "commit",
                    "generation",
                    "indexFormat",
                    "pieceBytes",
                    "cutStreamPos",
                    "files",
                ],
                json!({
                    "format": int(),
                    "captureKind": string(),
                    "requires": strings(),
                    "minimumReader": int(),
                    "id": string(),
                    "expires": string(),
                    "dataset": sref("CaptureDatasetInfo"),
                    "commit": sref("CaptureCommitInfo"),
                    "generation": string(),
                    "indexFormat": int(),
                    "indexFeatures": strings(),
                    "pieceBytes": int(),
                    "cutStreamPos": int(),
                    "cutRecordHash": nullable("string"),
                    "files": array(sref("CaptureFileEntry")),
                }),
            ),
            "Consistent snapshot capture manifest returned by `/$/replication/{ds}/captures`.",
            "replication",
        ),
    );
    put(
        "ReplicationSettingsPayload",
        doc(
            obj(
                &["format", "tag", "prefixes", "files"],
                json!({
                    "format": int(),
                    "tag": string(),
                    "prefixes": json!({ "type": "object", "additionalProperties": { "type": "string" } }),
                    "removedPrefixes": strings(),
                    "files": json!({ "type": "object", "additionalProperties": { "type": "string" } }),
                }),
            ),
            "Followed dataset settings snapshot and its SHA-256 tag.",
            "replication",
        ),
    );
    put(
        "ReplicationPromoteRequest",
        doc(
            obj(
                &[],
                json!({
                    "catchUpSeconds": with_desc(
                        json!({ "type": "integer", "minimum": 0, "maximum": 60 }),
                        "Seconds to wait for the follower to catch up before promoting.",
                    ),
                }),
            ),
            "Optional body for `POST /$/replication/{ds}/promote`.",
            "replication",
        ),
    );
    put(
        "ReplicationForkedFrom",
        doc(
            obj(
                &["id", "seq"],
                json!({
                    "id": string(),
                    "seq": int(),
                }),
            ),
            "Previous dataset UUID and fork commit recorded on promotion.",
            "replication",
        ),
    );
    put(
        "ReplicationPromoteResponse",
        doc(
            obj(
                &["dataset", "role", "datasetId", "forkedFrom", "lineage"],
                json!({
                    "dataset": string(),
                    "role": string_enum(&["primary"]),
                    "datasetId": string(),
                    "forkedFrom": sref("ReplicationForkedFrom"),
                    "lineage": array(sref("ReplicationLineageEntry")),
                }),
            ),
            "Result of promoting a replica to a writable primary.",
            "replication",
        ),
    );
    put(
        "ReplicationDemoteResponse",
        doc(
            obj(
                &["dataset", "role", "datasetId"],
                json!({
                    "dataset": string(),
                    "role": string_enum(&["demoted"]),
                    "datasetId": string(),
                }),
            ),
            "Result of demoting a dataset so it refuses writes.",
            "replication",
        ),
    );
    put(
        "ReplicationFollowRequest",
        doc(
            obj(
                &["primary"],
                json!({
                    "primary": string(),
                    "dataset": string(),
                    "tokenFile": string(),
                    "allowHttp": boolean(),
                    "tlsCa": string(),
                    "tlsCert": string(),
                    "tlsKey": string(),
                    "bulk": string_enum(&["copy", "stream"]),
                    "advertise": boolean(),
                    "maxLagCommits": int(),
                    "maxLagSeconds": int(),
                    "maxContactAgeSeconds": int(),
                }),
            ),
            "Upstream primary target and follower options for `POST /$/replication/{ds}/follow`.",
            "replication",
        ),
    );
    put(
        "ReplicationFollowResponse",
        doc(
            obj(
                &["dataset", "role", "primary"],
                json!({
                    "dataset": string(),
                    "role": string_enum(&["replica"]),
                    "primary": sref("ReplicationPrimaryRef"),
                }),
            ),
            "Result of pointing a dataset at an upstream primary.",
            "replication",
        ),
    );
    put(
        "ReplicationStateResponse",
        doc(
            obj(
                &["dataset", "state"],
                json!({
                    "dataset": string(),
                    "state": string_enum(&["paused", "catching-up"]),
                }),
            ),
            "Result of pausing or resuming a replica follower.",
            "replication",
        ),
    );
    put(
        "ReplicationReseedResponse",
        doc(
            obj(
                &["dataset", "state", "head"],
                json!({
                    "dataset": string(),
                    "state": string_enum(&["following"]),
                    "head": int(),
                }),
            ),
            "Result of reseeding a replica from a fresh verified capture.",
            "replication",
        ),
    );
}

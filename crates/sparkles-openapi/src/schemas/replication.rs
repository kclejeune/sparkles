//! Replication and role-health OpenAPI schemas (spec F10).

use super::*;

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    let a = "replication";
    put_obj! { put, "RoleHealthResponse", "Role-aware readiness response for `/$/health/primary`, `/$/health/replica` and `/$/health/read`.", a => {
        *"status": string_enum(&["ok", "unavailable"]),
        "primaries": strings(),
        "replicas": strings(),
        "datasets": strings(),
    }};
    put_obj! { put, "ReplicationLineageEntry", "One ancestor identity recorded when a replica is promoted to primary.", a => {
        *"id": string(),
        *"end": int(),
        *"promoted": string(),
    }};
    put_obj! { put, "ReplicationPrimaryRef", "Reference to a replica's upstream primary server URL and dataset name.", a => {
        *"url": string(),
        *"dataset": string(),
    }};
    put_obj! { put, "ReplicationHeadInfo", "Head commit summary in a replication status payload.", a => {
        *"seq": int(),
        *"timestamp": string(),
        *"kind": string(),
        *"quads": int(),
    }};
    put_obj! { put, "ReplicationFollowerInfo", "One known follower reported by a primary dataset.", a => {
        *"name": string(),
        *"applied": int(),
        *"appliedStreamPos": int(),
        "lastRecordHash": nullable("string"),
        "address": nullable("string"),
        *"lastSeen": string(),
        *"lagCommits": int(),
    }};
    put_obj! { put, "ReplicationCaptureSummary", "Summary of an open capture lease on a primary dataset.", a => {
        *"id": string(),
        *"commit": int(),
        *"expires": string(),
        *"files": int(),
    }};
    put_obj! { put, "ReplicationStatus", "Replication role, lineage, follower or lag status for one dataset.", a => {
        *"dataset": string(),
        *"role": string_enum(&["primary", "replica", "demoted"]),
        "datasetId": string(),
        "lineage": sref_array("ReplicationLineageEntry"),
        "head": sref("ReplicationHeadInfo"),
        "primary": sref("ReplicationPrimaryRef"),
        "state": string_enum(&["bootstrapping", "catching-up", "following", "paused", "disconnected", "stalled", "diverged"]),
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
        "lastError": nullable("string") => "The fixed message of `lastErrorCode`. The server's log holds the cause.",
        "lastErrorCode": nullable("string") => "Why the follower last failed: `replica-configuration`, `primary-unreachable`, `primary-auth`, `primary-refused`, `invalid-response`, `bootstrap-failed`, `catch-up-failed`, `apply-failed`, `settings-sync-failed`, `storage-full` or `diverged`. `null` after the last request succeeded. `settings-sync-failed` stays until a copy of the settings succeeds.",
        "followers": sref_array("ReplicationFollowerInfo"),
        "captures": sref_array("ReplicationCaptureSummary"),
        "holds": strings(),
    }};
    put_obj! { put, "CaptureDatasetInfo", "Dataset identity inside a replication capture manifest.", a => {
        *"name": string(),
        *"id": string(),
        *"kind": string_enum(&["persistent", "memory"]),
    }};
    put_obj! { put, "CaptureCommitInfo", "Commit metadata at the cut of a replication capture.", a => {
        *"seq": int(),
        *"timestamp": string(),
        *"kind": string(),
        *"inserted": int(),
        *"deleted": int(),
        *"quads": int(),
        *"bulk": boolean(),
        *"exact": boolean(),
        *"unvalidated": boolean(),
    }};
    put_obj! { put, "CaptureFileEntry", "One file listed in a replication capture manifest.", a => {
        *"path": string(),
        *"kind": string_enum(&["immutable", "append", "meta"]),
        *"size": int(),
    }};
    put_obj! { put, "CaptureManifest", "Consistent snapshot capture manifest returned by `/api/v1/datasets/{ds}/replication/captures`.", a => {
        *"format": int(),
        *"captureKind": string(),
        "requires": strings(),
        *"minimumReader": int(),
        *"id": string(),
        *"expires": string(),
        *"dataset": sref("CaptureDatasetInfo"),
        *"commit": sref("CaptureCommitInfo"),
        *"generation": string(),
        *"indexFormat": int(),
        "indexFeatures": strings(),
        *"pieceBytes": int(),
        *"cutStreamPos": int(),
        "cutRecordHash": nullable("string"),
        *"files": sref_array("CaptureFileEntry"),
    }};
    put_obj! { put, "ReplicationSettingsPayload", "Followed dataset settings snapshot and its SHA-256 tag.", a => {
        *"format": int(),
        *"tag": string(),
        *"prefixes": map_of(string()),
        "removedPrefixes": strings(),
        *"files": map_of(string()),
    }};
    put_obj! { put, "ReplicationPromoteRequest", "Optional body for `POST /api/v1/datasets/{ds}/replication/promote`.", a => {
        "catchUpSeconds": int_range(0, 60) => "Seconds to wait for the follower to catch up before promoting.",
    }};
    put_obj! { put, "ReplicationForkedFrom", "Previous dataset UUID and fork commit recorded on promotion.", a => {
        *"id": string(),
        *"seq": int(),
    }};
    put_obj! { put, "ReplicationPromoteResponse", "Result of promoting a replica to a writable primary.", a => {
        *"dataset": string(),
        *"role": string_enum(&["primary"]),
        *"datasetId": string(),
        *"forkedFrom": sref("ReplicationForkedFrom"),
        *"lineage": sref_array("ReplicationLineageEntry"),
    }};
    put_obj! { put, "ReplicationDemoteResponse", "Result of demoting a dataset so it refuses writes.", a => {
        *"dataset": string(),
        *"role": string_enum(&["demoted"]),
        *"datasetId": string(),
    }};
    put_obj! { put, "ReplicationFollowRequest", "Upstream primary target and follower options for `POST /api/v1/datasets/{ds}/replication/follow`.", a => {
        *"primary": string(),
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
    }};
    put_obj! { put, "ReplicationFollowResponse", "Result of pointing a dataset at an upstream primary.", a => {
        *"dataset": string(),
        *"role": string_enum(&["replica"]),
        *"primary": sref("ReplicationPrimaryRef"),
    }};
    put_obj! { put, "ReplicationStateResponse", "Result of pausing or resuming a replica follower.", a => {
        *"dataset": string(),
        *"state": string_enum(&["paused", "catching-up"]),
    }};
    put_obj! { put, "ReplicationReseedResponse", "Result of reseeding a replica from a fresh verified capture.", a => {
        *"dataset": string(),
        *"state": string_enum(&["following"]),
        *"head": int(),
    }};
}

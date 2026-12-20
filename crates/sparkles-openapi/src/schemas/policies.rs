//! Backup bodies described member by member: the requests of backups, restores,
//! verifications and garbage collection, repository locks, and lifecycle policies with
//! their runs, schedule previews and retention.

use super::*;

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    requests(put);
    policies(put);
}

fn requests(put: &mut dyn FnMut(&str, J)) {
    put_obj! { put, "BackupRequest", "A backup to make now.", "backup-routes" => {
        *"repository": string(),
        "name": string() => "The backup's name; generated when left out.",
        "note": string(),
        "includeHistory": boolean().default_val(false) => "Include retained generations, pins and retention settings for a persistent main dataset.",
    }};
    let run = props! {
        "name": string() => "The run name is generated when omitted.",
        "note": string(),
        "message": string() => "Alias for `note`. Supply only one of these fields.",
        "includeHistory": boolean().default_val(false) => "Include retained generations, pins and retention settings for every member. All members must be persistent main datasets.",
    };
    let names = strings().extra("uniqueItems", true);
    put_closed! { put, "BackupRunRequest", "A selection of datasets to publish together.", "backup-routes" => {
        ..run.clone(),
        "repository": string() => "If supplied, this must match the repository in the path.",
        *"datasets": any_of([string_enum(&["*"]), names.clone().min_items(1)]) => "Use `*` for all datasets or supply a nonempty list of distinct names.",
    }};
    put_closed! { put, "ServerBackupRequest", "Server settings and a selection of datasets.", "backup-routes" => {
        ..run,
        *"repository": string(),
        "datasets": any_of([string_enum(&["*"]), names]).default_val("*") => "Omit for all datasets. An empty list captures only server state.",
    }};
    put_closed! { put, "RepositoryCopyRequest", "Copy the backups matching all supplied filters.", "backup-routes" => {
        *"destination": string() => "The name of a different, writable repository.",
        "names": strings() => "Omit or pass an empty list to scan every backup.",
        "dataset": string() => "A matching member selects its entire run.",
        "since": string().format("date-time") => "Include backups completed at or after this instant.",
        "allowPlaintextDestination": boolean().default_val(false) => "Required to copy encrypted backups into a plaintext repository.",
    }};
    let digest = string().pattern("^[0-9a-f]{64}$");
    let version = string().extra("minLength", 1).extra("maxLength", 1024);
    put_closed! { put, "ProtectedVersions", "A trusted external S3 Object Lock inventory.", "backup-routes" => {
        *"format": int().extra("const", 1),
        *"repositoryId": string().format("uuid"),
        *"name": string().pattern("^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$"),
        *"backupId": string().format("uuid"),
        *"manifest": version.clone(),
        *"manifestSha256": digest.clone(),
        *"blobs": map_of(version).extra("propertyNames", digest),
    }};
    put_closed! { put, "ProtectedVisibility", "Keys whose current version differs from the inventory.", "backup-routes" => {
        *"shadowedObjects": strings(),
    }};
    put_closed! { put, "ProtectedRestoreRequest", "Recover one dataset under a new name.", "backup-routes" => {
        *"inventory": sref("ProtectedVersions"),
        *"target": string(),
    }};
    put_obj! { put, "RestoreRequest", "Where and how to restore a backup.", "restore" => {
        "target": string() => "The dataset to create, or to replace. `{ds}` by default.",
        "replace": boolean().default_val(false) => "Replace the registered dataset `target` in place.",
        "identity": string_enum(&["auto", "new", "keep"]).default_val("auto"),
        "check": string_enum(&["quick", "full", "none"]).default_val("quick") => "The `sparkles check` run before the dataset is published.",
        "keepReplaced": boolean().default_val(false) => "In place: keep the old files.",
    }};
    put_obj! { put, "VerifyRequest", "How deep a verification goes.", "backup-routes" => {
        "level": string_enum(&["exists", "data", "restore"]).default_val("exists") => "`restore` verifies one backup only.",
    }};
    put_obj! { put, "GcRequest", "A garbage collection of a repository.", "backup-routes" => {
        "dryRun": boolean().default_val(false),
        "graceHours": num().default_val(24) => "Unreferenced blobs younger than this are kept.",
    }};
    put_obj! { put, "LockList", "The locks held in a repository.", "locks-and-garbage-collection" => {
        *"locks": array(obj_schema! {
            *"id": string(),
            *"kind": string_enum(&["shared", "exclusive"]),
            *"operation": string_enum(&["create", "restore", "verify", "delete", "gc"]),
            *"holder": obj_schema! {
                *"host": string(),
                *"pid": int(),
                *"server": string() => "A hash of the holder's data directory, empty for the CLI.",
                *"version": string(),
            },
            *"created": string(),
            *"lastModified": string() => "The storage server's time of the lock's last refresh.",
            *"stale": boolean() => "Not refreshed for 30 minutes: ignored, and removed by garbage collection.",
        }),
    }};
}

fn policies(put: &mut dyn FnMut(&str, J)) {
    let config_members = props! {
        "name": string().pattern("^[a-z0-9][a-z0-9_-]{0,63}$"),
        "repository": string(),
        "datasets": strings().default_val(json!(["*"])) => "Names or `*` globs.",
        "schedule": string() => "A cron expression with 5 or 6 fields, or `every <duration>`.",
        "timezone": string().default_val("UTC") => "An IANA time zone.",
        "nameTemplate": string().default_val("{policy}-{dataset}-{time}"),
        "retention": obj_schema! {
            "expireAfter": nullable("string") => "A duration such as `30d`. `null` sets no age limit.",
            "minCount": int().default_val(1) => "The newest backups kept whatever their age.",
            "maxCount": nullable("integer"),
        },
        "skipUnchanged": boolean().default_val(false) => "Skip a dataset whose head is its last policy backup's commit.",
        "gcAfterRetention": boolean().default_val(false) => "Collect the repository after retention deleted something, at most once a day.",
        "catchUp": string_enum(&["one", "none"]).default_val("one") => "What happens to instants missed while the server was down.",
        "enabled": boolean().default_val(true),
    };
    put_obj! { put, "PolicyConfig", "A backup policy's settings. `name` is required on create, and a replacement may leave it out but cannot change it.", "lifecycle-policies" => {
        req: ["repository", "schedule"],
        ..config_members.clone(),
    }};
    put_obj! { put, "PolicyRun", "One run of a backup policy.", "backup-types" => {
        *"id": string(),
        *"policy": string(),
        *"trigger": string_enum(&["schedule", "catch-up", "manual"]),
        *"scheduledFor": nullable("string"),
        *"started": string(),
        *"finished": nullable("string"),
        *"result": string_enum(&["ok", "partial", "failed", "skipped"]),
        "reason": string() => "Why a scheduled run was skipped.",
        *"datasets": array(obj_schema! {
            *"dataset": string(),
            *"backup": nullable("string"),
            *"result": string_enum(&["ok", "failed", "skipped"]),
            "reason": string(),
            "addedBytes": int(),
            "millis": int(),
        }),
        *"retention": or_null(obj_schema! { *"deleted": strings(), "error": string() }),
        *"gc": or_null(obj_schema! { *"task": string() => "The `backup-gc` task the run started." }),
    }};
    put_obj! { put, "Policy", "A backup policy: its settings, where it is defined, and its scheduler state.", "lifecycle-policies" => {
        req: [
            "name", "repository", "datasets", "schedule", "timezone", "nameTemplate",
            "retention", "skipUnchanged", "gcAfterRetention", "catchUp", "enabled",
        ],
        ..config_members,
        *"source": string_enum(&["api", "config"]),
        *"state": obj_schema! {
            *"nextRun": nullable("string"),
            *"lastScheduledFor": nullable("string"),
            *"lastRun": or_null(sref("PolicyRun")),
            *"lastSuccess": nullable("string"),
            *"consecutiveFailures": int(),
            *"runningTask": nullable("string"),
        },
    }};
    put_obj! { put, "PolicyList", "The backup policies.", "lifecycle-policies" => {
        *"policies": sref_array("Policy"),
    }};
    put_obj! { put, "PolicyRuns", "A policy's runs, newest first.", "backup-routes" => {
        *"runs": sref_array("PolicyRun"),
    }};
    put_obj! { put, "SchedulePreviewRequest", "A schedule to preview.", "backup-routes" => {
        *"schedule": string(),
        "timezone": string().default_val("UTC"),
        "count": int().default_val(5).max(20) => "How many instants to list.",
        "nameTemplate": string() => "A template to render a sample name with.",
        "dataset": string() => "The dataset of the sample name, `ds` by default.",
    }};
    put_obj! { put, "SchedulePreview", "The next runs of a schedule.", "backup-routes" => {
        *"next": strings() => "The next instants, RFC 3339 in UTC.",
        *"description": string().examples(json!(["at 02:30 every day (Europe/Berlin)"])),
        "sample": string() => "`nameTemplate` rendered for `dataset` at the first instant.",
    }};
    put_obj! { put, "RetentionResult", "What a policy's retention deleted and kept.", "backup-routes" => {
        *"dryRun": boolean(),
        *"delete": sref_array("BackupSummary") => "The backups deleted, or with `dryRun` those that would be. A deletion that failed stays here.",
        *"keep": sref_array("BackupSummary"),
        "errors": strings(),
    }};
}

//! Durable jobs and Git sync schemas (spec F25 Phase 3 and durable-jobs).

use super::*;

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    jobs(put);
    git_sync(put);
}

/// The bodies of F25 Phase 3: Git sync configuration, triggers and webhook answers.
fn git_sync(put: &mut dyn FnMut(&str, J)) {
    let a = "git-sync";
    put_closed! { put, "GitSyncWebhook", "A remote's inbound webhook.", a => {
        "enabled": boolean() => "Whether deliveries are accepted (default true).",
        *"signingSecret": closed_schema! { *"secret": string() => "The name of a server secret. Inline secret values are refused." },
        "signatureScheme": string_enum(&["auto", "github", "standard"]) => "GitHub `X-Hub-Signature-256`, Standard Webhooks, or either (default `auto`).",
        "maxTimestampSkewSecs": int_range(1, 3600) => "The replay window of a Standard Webhooks timestamp (default 300).",
        "jobDefinition": string() => "The durable job definition of the remote's runs (default `git-sync`).",
    }};
    put_closed! { put, "GitSyncRemote", "One remote of a dataset's Git sync configuration.", a => {
        *"repoPath": string() => "The repository, relative to the Git sync root assigned to this dataset, without `.` or `..`.",
        "fetchRemote": string() => "The name of a remote configured in that repository, fetched before each import. URLs are refused.",
        "defaultRef": string() => "The ref a trigger imports when it names none (default `main`, meaning `refs/heads/main`).",
        "allowedRefs": strings() => "The refs triggers may import. A trailing `*` makes a prefix. When empty, only `defaultRef`.",
        "targetBranch": nullable("string") => "The Sparkles branch merged into (default `main`, and `null` also means `main`). It cannot be a `git/` branch.",
        "mergePolicy": string_enum(&["none", "fast-forward", "merge"]) => "What follows the tracking branch's update. `fast-forward` merges only while the target has no change of its own since the merge base, and `merge` makes an F09 three-way merge.",
        "conflictScope": string_enum(&["cell", "subject", "quad"]) => "The conflict granularity of a `merge`.",
        "onConflict": string_enum(&["ours", "theirs", "union"]) => "The rule that settles conflicts. Without it, a conflicting merge fails.",
        "webhook": sref("GitSyncWebhook"),
    }};
    put_closed! { put, "GitSyncConfig", "A dataset's Git sync configuration (`git-sync.json`).", a => {
        *"formatVersion": const_val(1) => "The version of `git-sync.json`. Other versions are refused.",
        "remotes": map_of(sref("GitSyncRemote")).max_props(64) => "The remotes by name.",
    }};
    put_closed! { put, "GitSyncTrigger", "A manual sync of a remote.", a => {
        "gitRef": string() => "The ref to import, which the remote must allow (default its `defaultRef`).",
        "idempotencyKey": str_len(1, 256) => "Scoped to the caller and the remote. A repeated key answers the first run.",
    }};
    put_closed! { put, "GitSyncReceipt", "The receipt of an accepted sync.", a => {
        *"run": uuid() => "The durable job run.",
        *"replayed": boolean() => "Whether the trigger or delivery was already accepted.",
        *"remote": string(),
        *"gitRef": string() => "The full ref the run imports.",
        *"trackingBranch": string() => "The `git/<remote>/<ref>` branch the run updates.",
    }};
    put(
        "GitSyncWebhookAck",
        one_of([
            closed_schema! {
                *"ok": const_val(true),
                *"event": const_val("ping") => "A GitHub ping.",
            },
            closed_schema! {
                *"ignored": const_val(true),
                *"reason": string_enum(&["unsupported-event", "not-a-push", "ref-deleted", "ref-not-allowed"]) => "Why no run was made. A GitHub delivery makes a run only as a push event whose body names `ref` and `after`.",
                "event": string() => "The GitHub event that was ignored.",
                "gitRef": string() => "The ref outside the allowlist.",
            },
        ])
        .doc("The answer to an authenticated delivery that makes no run: a ping, an event other than a push, a body that is not a push, a deleted ref or a ref outside the allowlist.", a),
    );
}

fn jobs(put: &mut dyn FnMut(&str, J)) {
    let a = "durable-jobs";
    let ms = |d: &str| int().desc(d);
    let id = |d: &str| uuid().desc(d);
    let state = || {
        string_enum(&[
            "queued",
            "leased",
            "retry-wait",
            "paused",
            "succeeded",
            "failed",
            "cancelled",
        ])
    };
    let inputs = || array(closed_schema! { *"branchId": id("The branch by id."), *"seq": int() });

    put_closed! { put, "JobDelivery" => {
        *"id": id("The stable event id."),
        *"run": id("The publishing run."),
        *"destination": string(),
        *"eventType": string(),
        *"schemaVersion": int(),
        *"payloadDigest": string(),
        *"state": string_enum(&["pending", "leased", "retry-wait", "paused", "delivered", "dead-letter", "discarded"]),
        *"attempts": int(),
        *"possibleDuplicate": boolean(),
        *"nextEligibleMs": int(),
        *"createdMs": int(),
        *"stream": or_null(string()),
        *"commit": int(),
    }};
    put("JobDeliveries", sref_array("JobDelivery"));
    put_closed! { put, "JobDeliveryDecision" => {
        "format": const_val(1),
        *"discard": boolean(),
    }};
    put_closed! { put, "RecurringJobDefinition" => {
        *"definition": string(),
        *"principal": string(),
        "payload": any(),
        *"schedule": one_of([
            closed_schema! { *"kind": const_val("interval"), *"everyMs": int().min(1000).max(2_678_400_000u64) },
            closed_schema! { *"kind": const_val("cron"), *"expression": string() },
        ]),
        "catchUp": int_range(1, 32).default_val(1),
        "overlap": string_enum(&["skip", "allow"]),
    }};
    put_closed! { put, "RecurringJob" => {
        *"name": string(),
        *"revision": id("The schedule revision."),
        *"definition": sref("RecurringJobDefinition"),
        *"paused": boolean(),
        *"nextMs": int(),
        *"skipped": int(),
        *"skippedIsLowerBound": boolean(),
        *"updatedBy": or_null(string()),
    }};
    put("RecurringJobs", sref_array("RecurringJob"));
    put_closed! { put, "RecurringJobRequest" => {
        "format": const_val(1),
        *"definition": sref("RecurringJobDefinition"),
    }};
    put_closed! { put, "RecurringJobDecision" => {
        "format": const_val(1),
        *"paused": boolean(),
    }};
    put_closed! { put, "JobsSettings", "The jobs settings of a dataset, as `jobs.json` format 1 holds them.", a => {
        *"format": const_val(1),
        *"profile": int().extra("enum", json!([1, 2])),
        *"enabled": boolean(),
        "maxQueued": int() => "The most runs waiting in `queued` or `retry-wait` at once. Default 1024.",
        "maxQueuedPerPrincipal": int_range(1, u32::MAX.into()) => "Optional limit on queued and retry-wait runs per submitter.",
        "maxRetainedPerPrincipal": int_range(1, u32::MAX.into()) => "Optional limit on all retained runs per submitter, including paused and terminal runs.",
        "maxControlBytes": int() => "The size of the dataset's control state past which a submission is refused with `jobs-overloaded`. It bounds admission only. Default 256 MiB.",
        "destinations": map_of(closed_schema! {
            *"channel": string(),
            *"recipient": string(),
            *"definitions": strings(),
        }) => "Application delivery destinations. Requires profile 2.",
        "definitions": map_of(closed_schema! {
            *"kind": string_enum(&["quads", "analysis"]) => "The `analysis` kind publishes private full recomputations. The `quads` kind publishes bounded inserts and deletes.",
            "version": int() => "The kind's version. Default 1.",
            "enabled": boolean() => "A disabled definition takes no claims. Default true.",
            "graphs": strings() => "These graphs declare analysis inputs or bound the graphs a quad publication may change.",
            "workers": strings() => "The principal IRIs that may claim runs. Empty admits every principal with `write`.",
            "submitters": strings() => "The principal IRIs that may submit runs. Empty admits every principal with `write`.",
            "attempts": int() => "Default 8.",
            "retryHorizonMs": ms("Default one day."),
            "leaseMs": ms("Default 60000."),
            "maxLeaseExtensionMs": ms("Default 300000."),
            "maxInputBytes": int() => "The largest canonical payload. Default 1 MiB.",
            "maxOutputQuads": int() => "The most quads one publication holds. Default 100000.",
            "concurrency": int() => "The most runs of the definition leased at once. Default 1.",
        }).max_props(256) => "The registered definitions by name.",
        "expect": closed_schema! {
            "revision": int0() => "The registry revision that the request's settings were derived from.",
            "idleAnalysis": string() => "An analysis whose newest requested run must have ended, whoever owns it.",
        } => "Only in a request. What must still hold when the settings are recorded, or the request is refused with `409` and changes nothing. A response omits it.",
    }};
    put_closed! { put, "JobsSettingsStatus", "The settings and the state of the ledger's control keyspace.", a => {
        *"settings": sref("JobsSettings"),
        "digest": or_null(string().desc("The SHA-256 digest of the recorded `jobs.json`, or null before the first configuration.")),
        *"revision": int() => "The revision of the dataset's managed-graph registry.",
        *"control": boolean() => "Whether the dataset's control keyspace, which holds the job ledger outside the RDF dataset, is enabled.",
        *"revisions": map_of(string()) => "The revision digest of each definition.",
        *"terminalRetentionMs": ms("Minimum retention after a run ends. Recovery, unresolved deliveries and retained retries can extend it."),
    }};
    put_closed! { put, "JobSubmission", "A run to submit.", a => {
        "format": const_val(1),
        *"definition": string() => "A registered definition's name.",
        "payload": any_object("The typed payload the worker receives at its claim. It must hold no secret."),
        *"idempotencyKey": string().max_len(256) => "Scoped to the dataset, the branch, the caller and the definition revision.",
        "checkpoint": string() => "The source checkpoint the run starts from.",
        "inputs": inputs() => "Commits the run reads, pinned by a source hold until the run is terminal.",
        "message": string() => "A message for the submission. A submission makes no commit, so it is not recorded.",
        "expectedRevision": string() => "The definition's revision. Refused with `409` when the definition has changed.",
        "expectedPredecessor": id("Only for an analysis. The run that must still be its newest requested run, or a new run is refused with `409`."),
    }};
    put_closed! { put, "JobSubmitted", "The durable receipt of a submission.", a => {
        *"run": id("The run's id."),
        *"version": int(),
        *"commit": int() => "The head of the dataset that the submission's ledger record follows. A submission makes no commit.",
        *"replayed": boolean() => "Whether the key was known with the same payload.",
        *"state": state(),
    }};
    put_closed! { put, "JobAttempt", "An attempt of a run. It never carries the lease token or its verifier.", a => {
        *"id": id("The attempt's id."),
        *"worker": string() => "The worker's principal IRI.",
        *"number": int(),
        *"generation": int() => "The lease generation, raised by every claim.",
        *"epoch": id("The boot epoch of the process that granted the lease."),
        *"state": string_enum(&["active", "published", "failed", "interrupted", "expired", "cancelled"]),
        *"claimedMs": ms("Milliseconds since the epoch in UTC."),
        *"leaseExpiresMs": ms("Milliseconds since the epoch in UTC, for reporting."),
        "diagnostic": string() => "The worker's redacted diagnostic, at most 512 characters.",
    }};
    put_closed! { put, "JobPublication", "A committed publication.", a => {
        *"id": id("The publication operation id."),
        *"attempt": id("The attempt that published."),
        *"digest": string() => "The digest of the published result.",
        *"commit": int() => "The commit that holds the quads, the record and the state, or the head the publication followed when it made no commit.",
        *"committed": boolean() => "Whether the publication made a commit. One whose result changed no quad makes none.",
        *"inserted": int(),
        *"deleted": int(),
        "checkpoint": string(),
        *"publishedMs": ms("Milliseconds since the epoch in UTC."),
    }};
    put_closed! { put, "JobRun", "The redacted state of a run.", a => {
        *"id": id("The run's id."),
        *"definition": string(),
        *"revision": string() => "The definition revision the run was accepted under.",
        *"kind": string(),
        *"kindVersion": int(),
        *"principal": string() => "The submitter's principal IRI.",
        *"state": state(),
        *"version": int() => "Raised by every transition, for `expectedVersion`.",
        *"attempts": int(),
        *"generation": int(),
        *"submittedMs": ms("Milliseconds since the epoch in UTC."),
        *"submittedCommit": int(),
        *"payloadDigest": string(),
        *"operation": id("The submission operation, derived from the idempotency key's scope."),
        "checkpoint": string(),
        *"inputs": inputs(),
        "nextEligibleMs": ms("When a `retry-wait` run may be claimed again."),
        "reason": string() => "Why the run failed or was cancelled, redacted.",
        "retryOf": id("The terminal run this one retries."),
        "analysis": any_object("Only the defining administrator with unrestricted input access receives the private manifest, assessment and checked freshness on a single run read."),
        "attempt": sref("JobAttempt"),
        "publication": sref("JobPublication"),
    }};
    put_closed! { put, "JobRuns", "The visible runs, newest first.", a => {
        *"runs": sref_array("JobRun"),
        "nextCursor": int0() => "Pass this value as `cursor` for the next page. The last page omits it.",
    }};
    put_closed! { put, "JobClaim", "A claim request.", a => {
        "format": const_val(1),
        "definitions": strings() => "Restrict the claim to these definitions. Empty claims any permitted definition.",
    }};
    put_closed! { put, "JobClaimed", "A claimed run and its lease.", a => {
        *"run": id("The run's id."),
        *"attempt": id("The attempt's id."),
        *"number": int(),
        *"generation": int(),
        *"version": int(),
        *"token": string() => "The bearer lease token for `Sparkles-Job-Lease`. It is returned once and never recorded.",
        *"leaseExpiresMs": ms("Milliseconds since the epoch in UTC."),
        *"definition": string(),
        *"kind": string(),
        *"kindVersion": int(),
        *"payload": any() => "The submitted payload, which can be any JSON value. It is `null` when the submission had none.",
        "checkpoint": string(),
        *"inputs": inputs(),
        *"graphs": strings() => "The graphs the publication may change.",
    }};
    put_closed! { put, "JobRenew", "A lease renewal.", a => {
        "format": const_val(1),
        "extendMs": ms("The extension, at most the definition's largest. Default the lease length."),
        "expectedVersion": int() => "Refused with `412` when the run is at another version.",
    }};
    put_closed! { put, "JobRenewed", "A renewed lease.", a => {
        *"run": id("The run's id."),
        *"version": int(),
        *"leaseExpiresMs": ms("Milliseconds since the epoch in UTC."),
    }};
    put_closed! { put, "JobPublish", "The typed result of a `quads` run.", a => {
        "format": const_val(1),
        *"operation": id("The publication operation id, chosen by the worker and kept across retries."),
        "expectedVersion": int(),
        "insert": strings() => "N-Quads lines, one quad each, in the definition's graphs.",
        "delete": strings() => "N-Quads lines, one quad each, in the definition's graphs.",
        "checkpoint": string() => "The source checkpoint that becomes visible with the quads.",
        "deliveries": array(closed_schema! {
            *"destination": string(),
            *"eventType": string(),
            *"schemaVersion": int(),
            *"payload": any(),
            "stream": or_null(string()),
        }).max_items(16),
        "message": string() => "The commit message.",
    }};
    put_closed! { put, "JobPublished", "The receipt of a publication.", a => {
        *"run": id("The run's id."),
        *"publication": id("The publication operation id."),
        *"commit": int() => "The commit the publication made, or the head it followed when its result changed no quad.",
        *"committed": boolean() => "Whether the publication made a commit.",
        *"version": int(),
        *"inserted": int(),
        *"deleted": int(),
        *"replayed": boolean() => "Whether this is the original receipt of an operation completed before.",
    }};
    put_closed! { put, "JobFailure", "A typed failure of an attempt.", a => {
        "format": const_val(1),
        "transient": boolean() => "Whether another attempt may succeed. Default false, which ends the run.",
        "reason": string() => "A diagnostic the worker has redacted. Cut to 512 characters.",
        "retryAfterMs": ms("The least delay before the next attempt."),
        "expectedVersion": int(),
    }};
    put_closed! { put, "JobRetry", "An explicit retry of a failed or cancelled run.", a => {
        "format": const_val(1),
        *"idempotencyKey": string().max_len(256) => "The new run's key.",
    }};
    put_closed! { put, "JobRecover", "A request of the recovery route.", a => {
        "format": const_val(1),
        "resume": array(id("A paused run of the restored set.")) => "The paused runs to resume, at most 256. Empty reports the recovery.",
    }};
    put_closed! { put, "JobRecovery", "The recovery of a restored dataset's jobs.", a => {
        *"recovery": or_null(closed_schema! {
            *"id": id("The recovery's id."),
            *"sourceDataset": id("The dataset the restored backup was taken of."),
            *"captureCommit": int() => "The commit the backup captured.",
            "captureLabel": string(),
            *"captureMs": ms("When the backup was captured."),
            *"phase": string_enum(&["pausing", "awaiting-decision"]),
            *"startedMs": ms("When the recovery started."),
            *"paused": int() => "The restored runs still paused.",
            *"resumed": int() => "The runs resumed so far.",
            *"cancelled": int() => "The paused runs cancelled so far.",
            *"ended": boolean() => "Whether no paused run is left, which ends the recovery.",
        }),
        *"resumed": array(id("A resumed run.")) => "The runs this request resumed.",
    }};
}

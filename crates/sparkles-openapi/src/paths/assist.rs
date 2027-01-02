//! Assistant, memory, evidence, durable jobs, git sync, GraphRAG, settings, governance,
//! notifications, and watches routes.

use super::{DELETE, GET, PATCH, POST, PUT};
use crate::builders::*;
use crate::{Op, Paths, op, sref};

pub(super) fn assist(p: &mut Paths) {
    let tool = |route: &'static str, id: &str, summary: &str, d: &str, req: &str, res: &str| {
        op(POST, route, id, "SPARQL", summary)
            .doc(d)
            .see("checking-and-explaining-queries")
            .json_req(req)
            .ok("The result.", res)
            .errors(&[400, 404, 408])
    };
    p.add(tool(
        "/{ds}/check",
        "checkQuery",
        "Check a query against the schema",
        "The MCP tool `check_query` as the caller, over the caller's view. With `terms`, every constant IRI of the query is listed with its kind, label, count and whether it occurs.",
        "CheckRequest",
        "CheckResult",
    ));
    p.add(tool(
        "/{ds}/sparql/diagnose",
        "diagnoseQuery",
        "Explain an empty result",
        "The MCP tool `why_empty`: each triple pattern alone, then the patterns joined in order with the filters, each an ASK under a tenth of the timeout. The answer names the first pattern, join or filter without solutions.",
        "DiagnoseRequest",
        "Diagnosis",
    ));
    p.add(tool(
        "/{ds}/memory/link",
        "linkEntities",
        "Link mentions to visible entities",
        "Runs link_entities with the caller's graph and triple permissions before ranking.",
        "LinkEntitiesRequest",
        "LinkEntitiesResult",
    ));
    p.add(tool(
        "/{ds}/memory/template",
        "shapeTemplate",
        "Prepare an assertion from SHACL shapes",
        "Lists target classes or returns a schema and an example or filled draft for assert_facts. This operation writes nothing.",
        "ShapeTemplateRequest",
        "ShapeTemplateResult",
    ));
    p.add(tool(
        "/{ds}/memory/timeline",
        "entityTimeline",
        "List what was recorded about an entity",
        "The MCP tool `entity_timeline` as the caller, over the caller's view: the reified facts of agent memory and the claims of the protected proposal graphs about one entity, with the time each was recorded kept apart from the time its source says it held. A claim's source, publication time and validity are left out when the caller cannot read its source revision.",
        "EntityTimelineRequest",
        "EntityTimelineResult",
    ).errors(&[403, 410, 422, 503, 507]));
    p.add(
        tool(
            "/{ds}/recall",
            "recallFacts",
            "Recall facts",
            "The MCP tool `recall` in its JSON format: the facts around the seeds or the entities a search finds, with citations, the place of each found entity in either search and, when the dataset names agent memory graphs, the review status of each fact. The request may choose a branch, and a body that names a different one is a `400`. A request using a review or matching policy returns `409 evidence-settings-drift` while the evidence settings need reconciliation.",
            "RecallRequest",
            "RecallResult",
        )
        .json_h(
            "200",
            "The result.",
            "RecallResult",
            headers! {
                "Sparkles-Dataset-Id" => "The dataset id.",
                "Sparkles-Branch" => "The branch, when it is not `main`.",
                "Sparkles-Branch-Id" => "The branch's id, when it is not `main`.",
            },
        )
        .param("branch")
        .errors(&[409, 503]),
    );

    routes! { p, tag = "SPARQL" => {
        POST "/{ds}/facts" => "assertFacts", "Write facts with provenance"
            .doc("The MCP tool `assert_facts` as the caller, with its checks. Needs `write` on the graphs written and counts as an update. `sparkles memory import` and `assert` call it.")
            .see("importing-agent-memory")
            .json_req("AssertFactsRequest")
            .ok("The result.", "AssertFactsResult")
            .errors(&[400, 403, 404, 408, 409, 422]);

        POST "/{ds}/memory/episode" => "ingestEpisode", "Record an episode as evidence"
            .doc("The MCP tool `ingest_episode` as the caller. Retains the episode's text as a source revision and records each fact as a claim that cites it, in one commit through the operation of `POST /api/v1/datasets/{ds}/claims`, with its grants and refusals. Nothing is asserted. Needs `write` on the source-record and proposal graphs and counts as an update. An equal episode answers the first receipt with `replayed`. Returns `422 quote-mismatch` when a quote does not occur in the text exactly once, and `422 secret-detected` when the dataset's redaction covers every write and the episode holds a secret.")
            .see("importing-agent-memory")
            .json_req("IngestEpisodeRequest")
            .ok("The receipt.", "IngestEpisodeResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]);

        POST "/{ds}/temporal/select" => "selectTemporal", "Project claim validity at a recorded snapshot"
            .doc("Runs an allowed stored SELECT as the caller and joins visible validity metadata at the same commit. Each NDJSON line is one frame. A terminal error marks a partial result.")
            .see("temporal-select")
            .json_req("TemporalSelectRequest")
            .resp("200", "One header, then zero or more rows and an error only if the stream fails.", Some(media_content([("application/x-ndjson", sref("TemporalFrame"))])))
            .errors(&[400, 403, 404, 408, 410, 413, 503, 507]);

        POST "/{ds}/claims/resolve" => "resolveEvidence", "Verify evidence references"
            .doc("Needs `read` on the dataset through the query endpoint, and counts as a query. Verifies each reference in order: a stored fact at the exact commit of the branch its identities name, read through the caller's view of that dataset and branch, and a record as an authenticated record of the dataset's protected evidence graphs at the request branch's current state. The first reference that does not verify is answered with its `code` and `reference` key: `422 evidence-unavailable` for a missing, unretained or unreadable reference alike, `422 incomplete-evidence` when the 64 MiB resolution limit or the caller's access policy stops verification, `422 unanchored-evidence`, `422 span-mismatch`, `422 origin-not-reproduced` and `409 immutable-record-conflict`. A malformed reference is a `400` that names its field. Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ.")
            .see("evidence-resolution")
            .json_req("EvidenceResolveRequest")
            .ok("Every reference, verified.", "EvidenceResolveResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]);

        POST "/{ds}/claims" => "proposeClaims", "Propose claims with their evidence"
            .doc("Needs `write` on the dataset or branch through the update endpoint, update grants on every graph the batch writes, and read access to every record and stored fact it references, decided as `POST /api/v1/datasets/{ds}/claims/resolve` decides it. Counts as an update. Publishes the batch's source revisions, renditions and passages in the evidence settings' source-record graph and its references, claims, links and assessments in the proposal graph, as one commit of the evidence owner. Claims describe their propositions and never assert them. The server sets each record's receipt, creation activity and record digest, a source revision's `firstAvailableAt` and the operation that the authenticated caller is the agent of. A foreign stored fact requires `admin` on every branch and graph of the dataset that serves it. The proposal acquires one hold per referenced dataset before publication. A repeated `idempotencyKey` with the same payload answers the first receipt with `replayed`. A replay found before reference resolution writes nothing. Competing proposals may acquire holds before one finds the receipt at the writer check. A refusal before publication writes no proposal records. A publication storage failure may leave a receipt that recovers when the origin reopens. The proposal answers `400` for a malformed or inconsistent batch, naming its field, `403` for insufficient update grants or foreign-source admin, `409 head-changed`, `409 idempotency-conflict`, `409 immutable-record-conflict`, `409 hold-conflict`, `409 holds-limit`, `409 unsupported-profile`, the reference outcomes of `POST /api/v1/datasets/{ds}/claims/resolve`, `503 holds-unavailable` when a durable hold cannot be confirmed, and `503 authority-changed` when the caller's credential or access policy changed before publication. Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ.")
            .see("evidence-proposals")
            .json_req("EvidenceProposal")
            .ok("The operation and its records, published, replayed or previewed.", "EvidenceProposalResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]);

        POST "/{ds}/claims/review" => "reviewClaims", "Review claims under a policy"
            .doc("Needs `write` on the dataset or branch through the update endpoint, update and read grants on the policy's decisions, supports and output graphs, and read access to each target and, for an acceptance, to every evidence link of the target with its reference and what that names and to every negative claim of the same proposition in the policy's evidence boundary. Such a record the caller cannot read answers exactly as an unreadable target, `422 evidence-unavailable`. Counts as an update. Appends one immutable decision per target in the policy's decisions graph as one commit of the evidence owner, with the caller as the reviewer. An acceptance of a positive claim of an admitted kind with the required scope records an acceptance support and projects the claim's proposition into the policy's output graph. A projected triple stays while one live support owns it, and a decision that supersedes an acceptance ends its support. Every read is made at `ifHead`. Under a matching policy the targets are identity proposals and the policy's resolution map follows the decisions: an operation that changes which accepted decisions it follows writes one immutable map revision in the policy's maps graph and rewrites the clusters it changed in the output graph, and needs update and read grants on the decisions, maps and output graphs and read access to every effective proposal of those clusters. Refusals write nothing: `400` for a malformed request or an unknown policy, `403` for a graph the caller may not update or read, `409 policy-changed`, `409 head-changed`, `409 target-changed`, `409 decision-superseded`, `409 target-withdrawn`, `409 evidence-conflict` for contrary evidence under a policy that refuses conflicts, `409 identity-conflict` when an accepted separation would share a cluster, `409 idempotency-conflict`, `422 evidence-unavailable`, `422 incomplete-evidence`, `503 projection-unavailable` when a graph of the policy's projection was detached and protected again, and `503 authority-changed`. Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ.")
            .see("evidence-reviews")
            .json_req("EvidenceReview")
            .ok("The operation and its decisions, published, replayed or previewed.", "EvidenceReviewResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]);

        POST "/{ds}/claims/withdraw" => "withdrawClaims", "Withdraw claim occurrences"
            .doc("Needs `write` on the dataset or branch through the update endpoint, update grants on each claim's graph, and update and read grants on the output graph and read grants on the decisions and supports graphs of every review policy. Counts as an update. Records a withdrawal with `prov:invalidatedAtTime` in each claim's graph as one commit of the evidence owner, without making a contrary claim. The claims' supports stop being live, and each projected triple left without a live support leaves its output graph. A claim that is already withdrawn is answered as `existing`. Refusals write nothing: `400`, `403`, `409 head-changed`, `409 target-changed`, `409 idempotency-conflict`, `422 evidence-unavailable`, `503 projection-unavailable` and `503 authority-changed`. Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ.")
            .see("evidence-reviews")
            .json_req("EvidenceWithdrawal")
            .ok("The operation and its withdrawals, published, replayed or previewed.", "EvidenceWithdrawalResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]);

        POST "/{ds}/claims/identities" => "resolveIdentities", "Resolve entities through a resolution map"
            .doc("Needs `read` on the dataset or branch through the query endpoint, and read grants on the matching policy's decisions, maps and output graphs and on the identity graphs of its boundary. Counts as a query. Answers what the policy's current resolution map selects for each entity: its representative, the members of its cluster and the current accepted decisions that join it. An entity the map does not name resolves to itself. The map is ordinary RDF in the policy's output graph, `<member> ev:resolvesTo <representative>`, which queries join explicitly. Refusals: `400` for a malformed request or an unknown policy, `403` for a graph the caller may not read, `422 incomplete-evidence` when a cluster's records exceed 10,000, and `503 projection-unavailable` when a graph of the policy was detached and protected again or an identity graph the map was built from left the boundary. Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ.")
            .see("evidence-identities")
            .json_req("EvidenceIdentities")
            .ok("The map's revision and each entity's resolution.", "EvidenceIdentitiesResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]);

        POST "/{ds}/claims/dependents" => "listEvidenceDependents", "Find the assessments and reports that depend on changed records"
            .doc("Needs `read` on the dataset or branch through the query endpoint, and counts as a query. Answers the authenticated assessments in the proposal graphs the caller can read whose `ev:target` or `prov:used` names one of the changed record identities, and the community reports in guarded reports graphs proven for the caller whose activity recorded `prov:used` for one of them (including person-edited reports via `gr:editOf`), and with `transitive` the assessments and reports that depend on those, each once at its smallest depth. A graph the caller cannot read or cannot prove under the disclosure guard is not searched, and a record any of whose triples the caller's view hides is neither reported nor followed, so the answer discloses nothing hidden. A review or withdrawal names its changed identities in `changed`, its decisions and its withdrawals. Refusals: `400` for a malformed request and `422 incomplete-evidence` when more than 10,000 candidate records would be read. Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ.")
            .see("evidence-dependents")
            .json_req("EvidenceDependents")
            .ok("The dependent assessments and community reports.", "EvidenceDependentsResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503]);

        POST "/{ds}/sources" => "registerSource", "Register a source document"
            .doc("The MCP tool `register_source` as the caller. Needs `write` on the graph and counts as an update. With `original` the file's bytes are kept beside the normalized text, `reanchor` moves the facts that cite the previous rendition to the new text, and `reanchorFrom` copies the facts of a renamed file's source. In a graph under the dataset's import base, a text that matches a secret pattern is refused with 422 `secret-detected`, the pattern's name and the offset. `sparkles memory import` calls it.")
            .see("importing-agent-memory")
            .json_req("RegisterSourceRequest")
            .ok("The source and its rendition.", "RegisterSourceResult")
            .errors(&[400, 403, 404, 408, 409, 422]);

        GET "/{ds}/sources" => "listSources", "List registered sources"
            .doc("The MCP tool `list_sources` as the caller: the sources in the graphs the caller can read, with their current rendition, chunk and fact counts, and whether the rendition still needs extraction. Needs `read` and counts as a query.")
            .see("importing-agent-memory")
            .q_str("graph", "Only sources in this graph; repeat for several, up to 20.")
            .q_str("graphPrefix", "Only sources in graphs whose IRI starts with this.")
            .q_bool("needsExtraction", "Only sources whose current rendition no extraction has cited.")
            .query("limit", int_range(1, 500).default_val(50), "The most sources listed.")
            .q_int("atCommit", "Read at this commit.")
            .ok("The sources.", "SourceList")
            .errors(&[400, 403, 404, 408]);

        POST "/{ds}/memory/brief" => "memoryBrief", "Brief what the graph knows"
            .doc("The brief of C18 §8.10.9 for a project's import graphs, an entity or a recall query: reviewed facts by default, ranked by age and corroboration, bounded in facts and characters, with a citation per source.")
            .see("importing-agent-memory")
            .json_req("BriefRequest")
            .ok("The brief.", "BriefResult")
            .errors(&[400, 404, 408, 422]);
    }}

    let location = headers! { "Location" => "The durable job run route." };
    let manual_location = headers! { "Location" => "The route of the run, `/$/git-sync/{ds}/remotes/{remote}/runs/{id}?ref=`, which its requester can read." };
    let replay_location = headers! { "Location" => "The durable job run route, present on a replayed delivery's receipt." };

    routes! { p, tag = "Datasets" => {
        GET "/$/memory/{ds}" => "getMemorySettings", "Get the memory settings"
            .see("memory-settings")
            .ok("The effective settings.", "MemorySettings");

        GET "/$/evidence/{ds}/settings" => "getEvidenceSettings", "Get the evidence settings"
            .doc("Needs `admin` on the dataset. Answers the disabled defaults before the first configuration.")
            .see("evidence-settings")
            .ok("The settings and their protection.", "EvidenceSettingsStatus")
            .errors(&[503]);

        POST "/$/evidence/{ds}/detach" => "detachEvidenceGraph", "Stop protecting an evidence graph"
            .doc("Needs `admin` on the dataset. Ordinary writes can change the graph until the settings are recorded again. Refused with `409 locked-by-config` when `serve --settings` locks evidence enabled and locks a role or policy requiring the graph.")
            .see("evidence-settings")
            .json_req("EvidenceDetach")
            .ok("The settings and their protection.", "EvidenceSettingsStatus")
            .errors(&[400, 404, 409, 503]);

        POST "/$/evidence/{ds}/identities/rebuild" => "rebuildIdentityMap", "Rebuild a resolution map"
            .doc("Needs unrestricted `admin` on the dataset or branch. Recomputes the clusters of the matching policy's current authenticated accepted decisions in its current protected identity-graph boundary, rewrites its output graph atomically and records the new protections and boundary in a fresh `ev:ResolutionMap` revision, restoring reviews and reads that answered `503 projection-unavailable`. Refusals write nothing: `400` for a malformed request or unknown matching policy, `403` for a read-only server or missing unrestricted admin grant, `409 policy-changed`, `409 head-changed`, `409 identity-conflict`, `409 idempotency-conflict`, `409 immutable-record-conflict`, `409 unsupported-profile`, `409 evidence-settings-drift`, `422 incomplete-evidence` and `503 authority-changed`.")
            .see("evidence-identities")
            .param("branch")
            .json_req("EvidenceIdentitiesRebuild")
            .ok("The rebuilt resolution map revision and what changed.", "EvidenceIdentitiesRebuildResult")
            .errors(&[400, 403, 404, 409, 422, 503]);

        POST "/$/evidence/{ds}/reauthenticate" => "reauthenticateEvidence", "Re-authenticate evidence records under a graph's current protection"
            .doc("Needs `admin` on the dataset and target branch, and requires activated configuration history (`409 configuration-history-inactive` otherwise). Verifies records written under an earlier protection nonce in a protected evidence record graph against their retained, configuration-bound publication views, recorded digests, retained content, passage spans and receipt lineage, and atomically marks the verified records and their receipt operations under the graph's current protection nonce together with an audit operation. Refuses tampered, unretained or mismatched records without writing (`409 immutable-record-conflict`, `409 target-changed`, `422 origin-not-reproduced`, `422 span-mismatch`, `422 evidence-unavailable`, `422 incomplete-evidence`). Returns `409 evidence-settings-drift` while the effective and recorded evidence settings differ, `409 head-changed` for a stale `ifHead`, `409 idempotency-conflict` for a reused key with another payload, `409 unsupported-profile` while the graph is detached or the profile is disabled, and `503 authority-changed` when authorization changes before publication.")
            .see("evidence-settings")
            .json_req("EvidenceReauthenticateRequest")
            .ok("The reconciliation receipt and verified records.", "EvidenceReauthenticateResult")
            .errors(&[400, 403, 404, 409, 413, 422, 503]);

        POST "/$/evidence/{ds}/projections/reconcile" => "reconcileEvidenceProjection", "Reconcile a review policy's accepted projection"
            .doc("Needs `admin` on the dataset or selected branch, with update grants on the policy's supports and output graphs and unmasked read grants on its decisions, supports and output graphs and on every configured proposal graph. Rebuilds the review policy's output graph strictly from the live acceptance supports that authenticate under the current protections, or empties it when none vouch, and records the new protection nonces in a fresh `ev:Projection` record that supersedes prior unsuperseded projection records of the policy, or reuses the active projection record when the protections and output are already valid. Restores normal reviews, withdrawals and policy reads after a detach and new protection of the policy's decisions, supports or output graph. Refusals write nothing: `400` for a malformed request, unknown policy or matching policy, `403` for a read-only server or missing or masked grants, `409 evidence-settings-drift`, `409 policy-changed`, `409 head-changed`, `409 idempotency-conflict`, `409 immutable-record-conflict`, `409 unsupported-profile` when the profile is disabled or a policy graph is still detached, `422 incomplete-evidence`, `503` for `managed-unavailable`, `projection-unavailable` when the supports, output or conflict mode changed without raising the policy version, `authority-changed`, or temporary query memory pool exhaustion (with `Retry-After`), and `507` when the request exceeds the configured query memory pool.")
            .see("evidence-reviews")
            .param("branch")
            .json_req("EvidenceProjectionReconcile")
            .ok("The reconciled projection, vouched supports and output changes.", "EvidenceProjectionReconcileResult")
            .errors(&[400, 403, 404, 408, 409, 413, 422, 503, 507]);

        GET "/$/evidence/{ds}/holds" => "listEvidenceHolds", "List the evidence holds"
            .doc("Needs `admin` on the dataset. Lists the durable source holds of the evidence profile by id, a page at a time.")
            .see("evidence-holds")
            .q_str("onBranch", "Only holds that name this branch.")
            .query("after", uuid(), "Start after this hold id, the `next` of the previous page.")
            .query("limit", int_range(1, 1000), "The most holds in the page, 1000 by default.")
            .ok("A page of holds.", "EvidenceHoldList")
            .paginated("cursor", &["after", "limit"], "next")
            .errors(&[400, 404, 503]);

        POST "/$/evidence/{ds}/holds" => "acquireEvidenceHold", "Acquire an evidence hold"
            .doc("Needs `admin` on the dataset. Keeps the commits readable until the hold is released: history trimming, compaction and generation retirement keep them, and a branch the hold names is deleted only with `releaseHolds=true`. The hold is durable when the answer arrives. The same id with the same commits answers `200` with the existing hold. Another set of commits under that id is `409 hold-conflict`, more than 65,536 held commits in the dataset is `409 holds-limit`, and a commit that is no longer readable is `410 history-gone`.")
            .see("evidence-holds")
            .json_req("EvidenceHoldRequest")
            .created("The new hold.", "EvidenceHold")
            .ok("The existing hold of that id.", "EvidenceHold")
            .errors(&[400, 404, 409, 410, 503]);

        DELETE "/$/evidence/{ds}/holds/{id}" => "releaseEvidenceHold", "Release an evidence hold"
            .doc("Needs `admin` on the dataset. The held commits can be collected once the release is durable.")
            .see("evidence-holds")
            .no_content("Released.")
            .errors(&[400, 404, 503]);

        GET "/$/git-sync/{ds}/config" => "getGitSyncConfig", "Get git sync configuration"
            .doc("Needs `admin` on the dataset. Returns `git-sync.json`, which holds secret references only.")
            .see("git-sync")
            .ok("The git sync configuration.", "GitSyncConfig")
            .errors(&[403, 404, 503]);

        PUT "/$/git-sync/{ds}/config" => "putGitSyncConfig", "Set git sync configuration"
            .doc("Needs `admin` on every branch and graph of the dataset, since webhook runs write the tracking and target branches under Git sync's own authority. Validates and saves `git-sync.json` and registers each remote's `git-import` job definition. Remotes need a shared or dataset-specific Git sync root, and a saved file of an unknown version is not replaced.")
            .see("git-sync")
            .json_req("GitSyncConfig")
            .ok("The saved git sync configuration.", "GitSyncConfig")
            .errors(&[400, 403, 404, 409, 413, 503]);

        POST "/$/git-sync/{ds}/remotes/{remote}/sync" => "triggerGitSync", "Enqueue a git ref import"
            .doc("Needs unrestricted `write` on the dataset and on the tracking branch, and F09's merge grants on the tracking and target branches when the remote's policy merges. The grants are checked again when the run executes, so the credential must be one the server can resolve later. Enqueues a durable `git-import` run that imports an allowed ref onto `git/<remote>/<ref>` and applies the remote's merge policy.")
            .see("git-sync")
            .json_opt("GitSyncTrigger")
            .json_h("202", "The durable job receipt.", "GitSyncReceipt", manual_location.clone())
            .json_h("200", "The run of a repeated idempotency key.", "GitSyncReceipt", manual_location)
            .errors(&[400, 403, 404, 409, 429, 503]);

        GET "/$/git-sync/{ds}/remotes/{remote}/runs/{id}" => "getGitSyncRun", "Inspect a manual git sync run"
            .doc("Needs `read` on the dataset. Shows a manual sync's run to the caller who asked for it, recognized by the run's payload digest, and to admins of every branch and graph. Other callers and webhook runs answer `404`.")
            .see("git-sync")
            .q_req_str("ref", "The full ref the run imports, as the receipt names it.")
            .ok("The redacted state of the run.", "JobRun")
            .errors(&[404, 503]);

        POST "/$/git-sync/{ds}/webhook/{remote}" => "gitSyncWebhook", "Inbound git sync webhook"
            .doc("Authenticated by HMAC-SHA256: GitHub's `X-Hub-Signature-256` over the body, or Standard Webhooks' `webhook-id`, `webhook-timestamp` and `webhook-signature` within the configured timestamp window. Every failure before a verified signature answers the same `401`. A delivery is deduplicated by a key derived from what its signature covers. A remote accepts 30 new deliveries per rolling minute per process, then answers `429`. The newest delivery supersedes older queued webhooks for that remote and ref. Its `git-import` run reads the current tip.")
            .see("git-sync")
            .hdr_str("X-Hub-Signature-256", "GitHub's `sha256=` HMAC of the body.")
            .hdr_str("X-GitHub-Event", "GitHub's event. A GitHub delivery makes a run only as `push`.")
            .hdr_str("webhook-id", "The Standard Webhooks delivery id, which the signature covers and which deduplicates the delivery.")
            .hdr_str("webhook-timestamp", "The Standard Webhooks timestamp, in Unix seconds within the remote's skew window.")
            .hdr_str("webhook-signature", "The Standard Webhooks `v1,` signatures.")
            .json_inline_body(true, "The GitHub or Standard Webhooks push payload, with `ref`, `after` and `deleted`. A Standard Webhooks body without `ref` syncs the remote's `defaultRef`.", obj_schema! {
                "ref": string(),
                "after": string(),
                "deleted": boolean(),
            })
            .json_h("202", "The durable job receipt.", "GitSyncReceipt", location)
            .json_inline_h("200", "A replayed delivery's receipt, or the answer to a delivery that makes no run.", one_of([sref("GitSyncReceipt"), sref("GitSyncWebhookAck")]), replay_location)
            .errors(&[400, 401, 403, 413, 429, 503]);
    }}

    let recurring = "/$/jobs/{ds}/recurring";
    let named_recurring = "/$/jobs/{ds}/recurring/{name}";
    routes! { p, tag = "Datasets", see = "durable-jobs" => {
        GET "/$/jobs/{ds}/settings" => "getJobsSettings", "Get the jobs settings"
            .doc("Needs `admin` on the dataset. Answers the disabled defaults before the first configuration.")
            .ok("The settings and their protection.", "JobsSettingsStatus")
            .errors(&[503]);

        PUT "/$/jobs/{ds}/settings" => "putJobsSettings", "Set the jobs settings"
            .doc("Needs `admin` on the dataset. Records complete settings, and on the first configuration raises the dataset reader to 9 durably and enables the dataset's control keyspace, which holds the job ledger outside the RDF dataset. A changed, disabled or removed definition cannot dispatch its earlier runs until the accepted revision is restored. The original attempt limit and retry horizon still apply. Disabling jobs with queued, leased or retrying work returns `409`, as does a concurrent registry change. Both `maxQueued` and the sum of the definitions' `concurrency` values are limited to 1,000,000. Optional per-principal limits bound waiting and retained runs. `maxControlBytes` bounds admission from 1 MiB to 16 GiB and defaults to 256 MiB.")
            .json_req("JobsSettings")
            .ok("The settings and their protection.", "JobsSettingsStatus")
            .errors(&[400, 409, 503]);

        GET "/$/jobs/{ds}" => "listJobs", "List the visible runs"
            .doc("Needs `read` on the dataset through the query endpoint. An administrator sees every run, and another caller the runs it submitted or currently works on. Newest first, at most `limit`.")
            .q_enum("state", &["queued", "leased", "retry-wait", "paused", "succeeded", "failed", "cancelled"], "Only runs in this state.")
            .q_str("definition", "Only runs of this definition.")
            .q_int("limit", "At most this many runs, up to 1000. Default 100.")
            .q_int("cursor", "Continue below the previous page's `nextCursor` with the same filters.")
            .paginated("cursor", &["limit", "cursor"], "nextCursor")
            .ok("The visible runs.", "JobRuns")
            .errors(&[400, 503]);

        POST "/$/jobs/{ds}" => "submitJob", "Submit a run"
            .doc("Needs `write` on the dataset through the update endpoint, and to be among the definition's submitters when it names any. Records the run in the dataset's job ledger, which is no commit of the dataset, and answers `202` with its `Location` once the record is durable. The key is scoped to the dataset, the branch, the caller, the definition's name and revision and the operation kind. The same `idempotencyKey` with the same payload, `checkpoint`, `inputs` and retried run answers `200` with the existing run and `replayed`; JSON whitespace, member order and the order of `inputs` do not change the request's digest. Refusals write nothing: `400` for a malformed submission or more than 4096 `inputs`, `403` when the server cannot resolve the submitter after the request or the caller lacks unrestricted write grants on every definition graph, `404` for an unknown definition, `409 idempotency-conflict` for a known key with another request, `409` for a disabled definition or one that changed while the submission was prepared, `409 jobs-recovering` while the jobs recovery of a restored dataset pauses its restored work, and `429 jobs-overloaded` when a dataset or per-principal admission limit is reached.")
            .json_req("JobSubmission")
            .json_h("202", "The durable receipt.", "JobSubmitted", headers! { "Location" => "The run's route." })
            .ok("The existing run of a replayed key.", "JobSubmitted")
            .errors(&[400, 403, 404, 409, 429, 503]);

        POST "/$/jobs/{ds}/claim" => "claimJob", "Claim one eligible run"
            .doc("Needs `write` on the dataset through the update endpoint, and to be among a definition's workers when it names any. Leases the first submitted eligible run of the caller's permitted definitions, raising its lease generation, and answers the payload with a bearer lease token that is returned once and never recorded. A queued run fails if its submitter no longer has the required grants. A run whose lease expired is scheduled under its retry policy, as an interrupted attempt is, and is claimed with a later generation once it is due, from which point the earlier worker's token fails; a run whose horizon passed or whose attempts ran out ends as `failed` instead. `204` when nothing is eligible.")
            .json_opt("JobClaim")
            .ok("The claimed run and its lease.", "JobClaimed")
            .no_content("Nothing is eligible.")
            .errors(&[400, 503]);

        POST "/$/jobs/{ds}/recover" => "recoverJobs", "Resume restored work"
            .doc("Needs `admin` on the dataset. A restored dataset's jobs recovery pauses every run its backup held before any claim, and those runs wait for this route. It resumes the paused runs listed in `resume`, each of which must belong to the restored set, and the recovery ends once none of them is left paused. An operator resumes work only after mapping principals and secret references and deciding whether uncertain external effects may happen again. With an empty `resume` it reports the recovery. `409 jobs-recovering` while the recovery is still pausing, and `409` for a run that the recovery did not pause.")
            .json_opt("JobRecover")
            .ok("The recovery and the runs resumed.", "JobRecovery")
            .errors(&[400, 403, 409, 503]);

        GET "/$/jobs/{ds}/deliveries" => "listJobDeliveries", "List redacted outbox deliveries"
            .doc("Needs dataset admin. Returns up to 256 entries in UUID order. Event payloads and lease credentials are excluded.")
            .q_str("after", "The last event UUID from the previous page.")
            .query("limit", int_range(1, 256), "The page size. Defaults to 100.")
            .ok("Delivery state and metadata.", "JobDeliveries")
            .errors(&[400, 403, 503]);

        POST "/$/jobs/{ds}/deliveries/{id}" => "resolveJobDelivery", "Resolve a paused or dead-lettered delivery"
            .doc("Needs dataset admin. Set discard to true to release the stream or to false to resume with the same event ID after checking authorization and uncertain prior sends.")
            .json_req("JobDeliveryDecision")
            .ok("The delivery state.", "JobDelivery")
            .errors(&[400, 403, 404, 409, 429, 503]);

        GET recurring => "listRecurringJobs", "List recurring jobs"
            .doc("Needs dataset admin. A schedule restored from a backup reports as paused.")
            .ok("Recurring jobs and their cursors.", "RecurringJobs")
            .errors(&[403, 503]);

        PUT named_recurring => "putRecurringJob", "Create or update a recurring job"
            .doc("Needs dataset admin. Records an interval or UTC cron schedule and its principal for a registered job definition. Editing starts the revised schedule at the next future slot.")
            .json_req("RecurringJobRequest")
            .ok("The recurring job.", "RecurringJob")
            .errors(&[400, 403, 404, 409, 429, 503]);

        POST named_recurring => "pauseRecurringJob", "Pause or resume a recurring job"
            .doc("Needs dataset admin. Resuming starts at the next future slot. This route also resumes restored schedules.")
            .json_req("RecurringJobDecision")
            .ok("The recurring job.", "RecurringJob")
            .errors(&[400, 403, 404, 409, 503]);

        DELETE named_recurring => "deleteRecurringJob", "Delete a recurring job"
            .doc("Needs dataset admin. Stops future occurrences. Runs already admitted retain their own lifecycle.")
            .no_content("The recurring job was deleted.")
            .errors(&[403, 404, 409, 503]);

        GET "/$/jobs/{ds}/{id}" => "getJob", "Inspect a run"
            .doc("Needs `read` on the dataset through the query endpoint. An unknown run and a run the caller may not see share the same `404`. The response never carries a lease token or its verifier.")
            .ok("The redacted state of the run.", "JobRun")
            .errors(&[404, 503]);

        POST "/$/jobs/{ds}/{id}/renew" => "renewJobLease", "Renew a lease"
            .doc("Needs `write` through the update endpoint and the lease token in `Sparkles-Job-Lease`. Extends the lease by `extendMs`, at most the definition's largest extension. `409 lease-lost` for a token whose generation was superseded, whose lease expired, whose process restarted, whose run is no longer leased or whose definition was removed, disabled, edited or no longer lists the worker, `404` for a caller that is neither an administrator, the submitter nor a worker of the run, `412 precondition-failed` for another `expectedVersion`, and `401 lease-missing` without the header.")
            .header_req("Sparkles-Job-Lease", string(), "The bearer lease token the claim returned.")
            .json_opt("JobRenew")
            .ok("The renewed lease.", "JobRenewed")
            .errors(&[400, 401, 409, 412, 503]);

        POST "/$/jobs/{ds}/{id}/publish" => "publishJob", "Publish a run's result"
            .doc("Needs `write` through the update endpoint, current graph-level write grants for both worker and submitter on every definition graph and the lease token in `Sparkles-Job-Lease`. Commits the result's quads, the publication record, the checkpoint, the outbox entries and the run's completion in one commit of the dataset, so a crash leaves all of them or none. A result that changes no quad makes no commit: its receipt names the head it follows with `committed` false. A repeated `operation` with the same quads, checkpoint and deliveries answers the original receipt with `replayed`, even after the lease ended, and another result under the same `operation` is `409 publication-conflict`. Refusals write nothing: `400` for malformed quads or more quads than the definition allows, `403` for a graph outside the definition's graphs or the caller's grants, `409 profile-managed-graph` for a managed graph, `409 lease-lost`, `412 precondition-failed`, `401 lease-missing`, and `503 authority-changed` if the caller's credential or access policy changes before publication or replay.")
            .header_req("Sparkles-Job-Lease", string(), "The bearer lease token the claim returned.")
            .json_req("JobPublish")
            .ok("The receipt of the publication.", "JobPublished")
            .errors(&[400, 401, 403, 409, 412, 429, 503]);

        POST "/$/jobs/{ds}/{id}/fail" => "failJob", "Record a failure"
            .doc("Needs `write` through the update endpoint and the lease token in `Sparkles-Job-Lease`. A transient failure enters `retry-wait` with exponential backoff and jitter, honoring `retryAfterMs`, within the definition's attempts and retry horizon; any other failure, an exhausted policy or a `retryAfterMs` that does not fit in the remaining horizon ends the run as `failed` with the redacted reason. `409 lease-lost`, `412 precondition-failed` and `401 lease-missing` as for a renewal.")
            .header_req("Sparkles-Job-Lease", string(), "The bearer lease token the claim returned.")
            .json_req("JobFailure")
            .ok("The run after the failure.", "JobRun")
            .errors(&[400, 401, 409, 412, 503]);

        POST "/$/jobs/{ds}/{id}/cancel" => "cancelJob", "Cancel a run"
            .doc("Needs `write` through the update endpoint, as the submitter or an administrator. Durably ends the run and fences its active attempt, whose token fails from then on. Work already committed stays committed, and the reason records that an external request already sent may still take effect. A terminal run is `409`.")
            .ok("The cancelled run.", "JobRun")
            .errors(&[404, 409, 503]);

        POST "/$/jobs/{ds}/{id}/retry" => "retryJob", "Retry a terminal run"
            .doc("Needs `write` through the update endpoint and a submitter the server can resolve after the request. Creates a new run from a failed or cancelled one, with its payload, checkpoint and inputs, under the new `idempotencyKey`, and links it to the old run, which stays as evidence. A run in any other state is `409`.")
            .json_req("JobRetry")
            .json_h("202", "The new run's receipt.", "JobSubmitted", headers! { "Location" => "The new run's route." })
            .errors(&[400, 404, 409, 429, 503]);
    }}

    routes! { p, tag = "Datasets", see = "review-inbox" => {
        GET "/$/memory/{ds}/inbox" => "getMemoryInbox", "List what waits for review"
            .doc("Needs `read` on the dataset and covers the caller's view. Unreviewed session facts come with their span, link, guard and corroboration signals.")
            .q_int("limit", "The most facts, 1 to 500, 200 by default.")
            .query("timeoutSeconds", num(), "The time limit.")
            .ok("The inbox.", "MemoryInbox")
            .errors(&[400, 404, 408]);

        GET "/$/memory/{ds}/review/{name}" => "getBranchReview", "Review a branch"
            .doc("What the branch proposes and retracts relative to main, with signals, new entities and their possible duplicates, and the text of the sources the facts cite.")
            .q_int("limit", "The most facts, 1 to 2000, 500 by default.")
            .query("timeoutSeconds", num(), "The time limit.")
            .ok("The review.", "BranchReview")
            .errors(&[400, 404, 408]);

        POST "/$/memory/{ds}/promote" => "promoteFacts", "Promote facts for review"
            .doc("Writes the facts into the target graph on a review branch with reifiers derived from the facts' own, for a person to merge. Needs `write` on the target graph on that branch.")
            .json_req("PromoteRequest")
            .ok("The review branch.", "PromoteResult")
            .errors(&[400, 403, 404, 408, 422]);

        POST "/$/memory/{ds}/reject" => "rejectFacts", "Reject facts"
            .doc("Retracts the facts on main or on a review branch, keeping their reifiers with `prov:wasInvalidatedBy`, with a commit message that names the reviewer.")
            .json_req("RejectRequest")
            .ok("The retractions.", "RejectResult")
            .errors(&[400, 403, 404, 408, 422]);

        POST "/$/memory/{ds}/relink" => "relinkEntity", "Use an existing entity"
            .doc("On a review branch, every triple and reifier that names `from` names `to` instead, and `from`'s own types and labels are removed, in one commit.")
            .json_req("RelinkRequest")
            .ok("The commit.", "MemoryWriteResult")
            .errors(&[400, 403, 404, 408, 422]);

        POST "/$/memory/{ds}/edit" => "editFact", "Edit a fact's value"
            .doc("Retracts the fact and asserts it with the new object, with the new reifier derived from the old one.")
            .json_req("EditFactRequest")
            .ok("The result of `assert_facts`.", "AssertFactsResult")
            .errors(&[400, 403, 404, 408, 422]);
    }}

    routes! { p, tag = "Datasets", see = "memory-maintenance" => {
        POST "/$/memory/{ds}/consolidate" => "startConsolidation", "Consolidate agent memory"
            .doc("Starts a consolidation task: the facts that several sources of agent memory assert, and no reviewed graph yet, are asserted once in the consolidated graph on a review branch with reifiers derived from the session reifiers. The result lists duplicate entities and conflicts for a person. Needs `read` on the dataset; the writes run as the caller, and `auto` mode needs `admin`. The task routes of `/api/v1/datasets/{ds}/ai/ingestions/{task}` read and cancel it.")
            .json_opt("ConsolidateRequest")
            .accepted("The task.", "IngestTask")
            .errors(&[400, 403, 404, 429]);

        POST "/$/memory/{ds}/retention" => "startRetention", "Delete old session graphs"
            .doc("Starts a retention task: each session graph whose newest fact is older than `after`, and whose facts a reviewed graph asserts too unless `requireConsolidated` is false, is deleted with its own Graph Store `DELETE`. Needs `admin` on the dataset.")
            .json_opt("RetentionRequest")
            .accepted("The task.", "IngestTask")
            .errors(&[400, 403, 404, 429]);

        GET "/$/memory/{ds}/maintenance" => "getMaintenance", "Read the maintenance schedules"
            .ok("The schedules.", "MaintenanceStatus")
            .errors(&[404]);
    }}

    routes! { p, tag = "Datasets" => {
        GET "/$/ingest/{ds}/profiles" => "listIngestProfiles", "List the ingest profiles"
            .see("ingest-profiles")
            .ok("The settings and profiles.", "IngestProfiles");

        POST "/$/ingest/{ds}" => "startIngest", "Ingest a document"
            .doc("Starts an ingestion task: converts the document, registers it as a source on a review branch, and extracts its facts with the `extract` role into proposals there. A CSV or TSV file gets a C05 mapping draft instead, and nothing is written. Needs `read` on the dataset; every write runs as the caller, so it needs what `register_source` and `assert_facts` need. A PDF that needs OCR on a server without it fails with `needs-ocr` and its pages. In `claims` mode the source is registered and its facts are proposed as claims of one evidence batch in a single commit, which needs what `POST /api/v1/datasets/{ds}/claims` needs.")
            .see("ingestion")
            .body(true, "The document: a multipart upload, or JSON with text or a URL.", media_content([
                ("multipart/form-data", sref("IngestForm")),
                ("application/json", sref("IngestRequest")),
            ]))
            .accepted("The task.", "IngestTask")
            .errors(&[400, 403, 404, 413, 415, 429]);

        GET "/$/ingest/{ds}" => "listIngestTasks", "List ingestion tasks"
            .doc("The caller's tasks, or every task for an admin of the dataset, without their usage. Finished tasks are kept for 7 days.")
            .see("ingestion")
            .ok("The tasks.", "IngestTaskList");

        GET "/$/ingest/{ds}/{task}" => "getIngestTask", "Read an ingestion task"
            .doc("Visible to the principal that started it and to admins of the dataset.")
            .see("ingestion")
            .query("wait", num(), "Hold the answer until the task ends or waits for the caller, at most 60 seconds.")
            .ok("The task.", "IngestTask")
            .errors(&[404]);

        DELETE "/$/ingest/{ds}/{task}" => "cancelIngestTask", "Cancel or forget an ingestion task"
            .doc("Cancels a running task (`202`), or forgets one that has ended (`204`). A cancelled task removes nothing it already wrote on its review branch.")
            .see("ingestion")
            .accepted("The task, cancelling.", "IngestTask")
            .no_content("Forgotten.")
            .errors(&[404]);

        POST "/$/ingest/{ds}/{task}/confirm" => "confirmIngestTask", "Confirm an ingestion's estimate"
            .doc("A task whose estimate is above the dataset's `confirmTokens` waits in `awaiting-confirmation` for this call.")
            .see("ingestion")
            .ok("The task.", "IngestTask")
            .errors(&[404, 409]);

        POST "/$/ingest/{ds}/{task}/approve" => "approveIngestTask", "Approve a preview"
            .doc("Writes a preview's source and facts to `main` as the caller. Fails with `409` when `main` changed since the preview.")
            .see("ingestion")
            .ok("The task.", "IngestTask")
            .errors(&[403, 404, 409, 422]);

        GET "/$/ingest/{ds}/profiles/{name}" => "getIngestProfile", "Get an ingest profile"
            .doc("The profile `default` answers `{}` when it is not stored, which means the whole schema.")
            .see("ingest-profiles")
            .ok("The profile.", "IngestProfile")
            .errors(&[400, 404]);

        PUT "/$/ingest/{ds}/profiles/{name}" => "putIngestProfile", "Set an ingest profile"
            .doc("Needs `admin` on the dataset. A dataset keeps at most 50 profiles.")
            .see("ingest-profiles")
            .json_req("IngestProfile")
            .ok("The stored profile.", "IngestProfile")
            .errors(&[400]);

        DELETE "/$/ingest/{ds}/profiles/{name}" => "deleteIngestProfile", "Remove an ingest profile"
            .doc("Needs `admin` on the dataset.")
            .see("ingest-profiles")
            .no_content("Removed.")
            .errors(&[400, 404]);
    }}

    routes! { p, tag = "Stored queries", see = "suggested-examples" => {
        GET "/$/queries/{ds}/suggestions" => "listSuggestions", "List suggested examples"
            .doc("Needs `admin` on the dataset.")
            .ok("The suggestions, newest first.", "SuggestionList");

        POST "/$/queries/{ds}/suggestions" => "suggestExample", "Suggest an example"
            .doc("Needs `read` on the dataset. A dataset keeps at most 500 suggestions.")
            .json_req("SuggestRequest")
            .created("The suggestion.", "Suggestion")
            .errors(&[400, 409]);

        DELETE "/$/queries/{ds}/suggestions" => "deleteSuggestion", "Remove a suggested example"
            .doc("Needs `admin` on the dataset. Promoting a suggestion is a `PUT` of the stored query and then this call.")
            .q_req_str("id", "The suggestion's id.")
            .no_content("Removed.")
            .errors(&[404]);
    }}

    routes! { p, tag = "Models" => {
        GET "/$/models" => "listModelProviders", "List model providers"
            .doc("The providers of the effective model configuration, their models with the detected structured-output level and last status, and the role lists. Keys are never returned, only the names of their secrets and where each comes from. `configured` is `false` when neither `serve --model-config` nor the runtime layer configures models.")
            .see("model-providers")
            .ok("The providers and role lists.", "ModelProviders");

        POST "/$/models/{name}/test" => "testModelProvider", "Test a model provider"
            .doc("Sends a short prompt to one model of the provider, detects its structured-output level again, and reports the latency, level and token counts. A failed call is a `200` with `ok` false and the error.")
            .see("model-providers")
            .json_body_desc(false, "A `ModelTestRequest`.", "ModelTestRequest")
            .ok("The outcome.", "ModelTestResult")
            .errors(&[400, 404, 409]);

        GET "/$/models/usage" => "modelUsage", "Model usage by dataset"
            .doc("The routing counters of the last `days` days by dataset: asks, answers by role, pair and feedback, escalations by role and signal, feedback by complexity bucket, and tokens with the estimated cost by pair. The counters live in memory and start again when the server restarts.")
            .see("asking-in-the-server")
            .query("days", int_range(1, 400).default_val(30), "The days counted, today included.")
            .ok("The counters.", "ModelUsage")
            .errors(&[400]);
    }}

    routes! { p, tag = "Assistant" => {
        POST "/{ds}/ask" => "askQuestion", "Ask a question"
            .doc("Runs the pipeline of spec C18 with the dataset's model pairs. It grounds the question, drafts a query, checks and runs it, repairs it after a failure, escalates to a later pair on a verified signal, and summarizes the rows when the dataset sends rows. The answer streams as server-sent events, one JSON object per event, unless `Accept` names `application/json` without `text/event-stream`. Needs `read` and counts as a query for rate limits.")
            .see("asking-in-the-server")
            .json_req("AskRequest")
            .resp("200", "The events `ground`, `clarify`, `draft`, `escalate`, `check`, `run`, `diagnosis`, `result`, `summary`, `error` and finally `usage`, or the whole answer as one object.", Some(media_content([
                ("text/event-stream", string()),
                ("application/json", sref("AskResult")),
            ])))
            .errors(&[400, 404, 409, 429]);

        POST "/{ds}/sparql/explain" => "explainQuery", "Explain a query"
            .doc("The plan of a query with node ids, notes on the operators that matter, and a description of what the query asks (spec C18 §6.6). `profile` plans, runs read-only, or reads a plan the client gives, such as the plan in the error body of a query that a budget stopped. The notes and a template description need no model. When the dataset enables `explain`, its `explain` role rewrites them as prose, checked against the plan. The answer streams as server-sent events unless `Accept` names `application/json` without `text/event-stream`. Needs `read` and counts as a query for rate limits.")
            .see("explaining-a-query")
            .json_req("ExplainRequest")
            .resp("200", "The events `plan`, `notes`, `explanation`, `usage` when a model was called, and `error`, or the whole explanation as one object.", Some(media_content([
                ("text/event-stream", string()),
                ("application/json", sref("ExplainResult")),
            ])))
            .errors(&[400, 403, 404, 408, 413, 507]);
    }}

    let graphrag_config = |o: Op| {
        o.q_str("config", "The name of a report configuration of the dataset. The default is its `defaultConfiguration`, and no other one takes its place.")
    };
    routes! { p, tag = "Datasets" => {
        GET "/$/assistant/{ds}" => "getAssistantSettings", "Get the assistant settings"
            .doc("The dataset's effective assistant settings with a `status` that says whether asking works, and why not when it does not.")
            .see("assistant-settings")
            .ok("The settings and their status.", "AssistantSettings");

        GET "/$/graphrag/{ds}" => "getGraphrag", "Read the state of the community reports"
            .doc("The settings in force, the reports by status, the communities by level and the last build. A caller for whom the reports graph is not proven gets `available: false` and nothing derived from the reports. A dataset admin also gets the budget and the accounting anomalies. A dataset with named configurations lists those whose reports the caller may read. A configuration that is hidden from the caller answers as one that does not exist.")
            .see("graphrag")
            .pipe(graphrag_config)
            .ok("The state.", "GraphragStatus")
            .errors(&[404]);
    }}

    for (path, id, summary, what) in [
        (
            "/$/graphrag/{ds}/build",
            "buildGraphrag",
            "Build the community reports",
            "writes a report for every community",
        ),
        (
            "/$/graphrag/{ds}/refresh",
            "refreshGraphrag",
            "Refresh the community reports",
            "rewrites the reports of communities that changed",
        ),
    ] {
        p.add(
            op(POST, path, id, "Datasets", summary)
                .doc(&format!("Starts a task of kind `graphrag` that {what}. Without `confirm` the task records its estimate in its `detail` and waits for `POST /$/graphrag/{{ds}}/confirm`. Needs `admin` on the dataset, and GraphRAG enabled in its settings."))
                .see("graphrag")
                .pipe(graphrag_config)
                .json_opt("GraphragBuildRequest")
                .accepted("The task.", "Task")
                .errors(&[400, 403, 404, 409, 503]),
        );
    }

    routes! { p, tag = "Datasets", see = "graphrag" => {
        POST "/$/graphrag/{ds}/confirm" => "confirmGraphrag", "Answer a build's estimate"
            .doc("Confirms or refuses the estimate of a task that waits for it. The task keeps the report configuration it was started for, and a `config` that names another one is a `409`. Needs `admin` on the dataset.")
            .q_str("config", "The name of the report configuration the task has to be of. Without it, the task alone decides.")
            .json_req("GraphragConfirmRequest")
            .resp("200", "The answer was recorded.", None)
            .errors(&[400, 403, 404, 409]);

        POST "/$/graphrag/{ds}/migrate" => "migrateGraphrag", "Name the report configurations"
            .doc("Turns the dataset's GraphRAG settings into named configurations with the present one as `default`, which keeps its reports, build state and daily charges. A dataset whose configurations are named already is left alone. Calls no model. Settings that the settings file declares are a `409` with `declared-settings`. Needs `admin` on the dataset.")
            .ok("The configurations.", "GraphragMigration")
            .errors(&[400, 403, 404, 409, 412]);

        GET "/$/graphrag/{ds}/communities" => "listCommunities", "List the communities"
            .doc("The communities of the reports graph with their reports' titles, statuses and ratings, read through the caller's view.")
            .pipe(graphrag_config)
            .ok("The communities.", "GraphragCommunities")
            .errors(&[404]);

        GET "/$/graphrag/{ds}/community" => "getCommunity", "Read a community and its report"
            .q_str("iri", "The community's IRI.")
            .pipe(graphrag_config)
            .doc("A community with its members, its children and its report with findings and citations, read through the caller's view. A community the caller may not read is a `404`.")
            .ok("The community.", "GraphragCommunity")
            .errors(&[400, 404]);

        POST "/$/graphrag/{ds}/memberships" => "listCommunityMemberships", "Read the communities of nodes"
            .doc("The communities of the reports graph that hold each listed node, at the given level or at every level, with each community's member count and report title. Read on main only and through the caller's view. A caller for whom the reports graph is not proven, or a request on a branch, gets `available: false`.")
            .pipe(graphrag_config)
            .json_req("GraphragMembershipsRequest")
            .ok("The memberships.", "GraphragMemberships")
            .errors(&[400, 404, 413]);

        POST "/$/graphrag/{ds}/review" => "reviewCommunityReport", "Review a community report"
            .doc("Sets a report's status to `reviewed` or `rejected`, or supersedes it with a person's edit of its title or summary. Needs `write` on the dataset and a reports graph the caller may read.")
            .pipe(graphrag_config)
            .json_req("GraphragReviewRequest")
            .ok("The review.", "GraphragReviewResult")
            .errors(&[400, 403, 404]);
    }}

    p.add(
        op(GET, "/api/v1/server/settings", "getSettingsStatus", "Server", "Read the settings file's status")
            .doc("The path of `serve --settings`, when it and the model configuration were last read, the last reload error, and the declared dataset names that match no dataset. Needs server `admin`.")
            .see("settings")
            .ok("The status.", "SettingsStatus"),
    );

    let index_branch = |o: Op| {
        o.q_str("branch", "For the index kind, the branch whose generation supplies the inherited codec. The runtime layer is shared by the dataset.")
    };
    let kind_body = |o: Op| {
        index_branch(o)
            .json_inline_body(
                true,
                "Fields of the kind: `AssistantSettings`, `MemorySettings`, `IngestSettingsRequest`, `EvidenceSettings`, or for `prefixes` a map from prefix names to IRIs. The `gate` kind accepts `GateSettings` and requires admin on the whole dataset. The `index` kind accepts `IndexSettings`, and the `backup` kind `BackupSettings`.",
                any_obj().open_obj(),
            )
            .hdr_str("If-Match", "The `etag` of the runtime layer the change is based on.")
            .ok("The kind after the change.", "SettingsKind")
            .errors(&[400, 409, 412, 503])
    };
    routes! { p, tag = "Datasets", see = "settings" => {
        GET "/api/v1/datasets/{ds}/settings" => "getDatasetSettings", "Get every settings kind"
            .doc("Each kind's effective object with its layers, sources and locks. The `evidence` kind is included only for callers with `admin` on the dataset, and so is the `graphrag` kind when it names report configurations.")
            .ok("The kinds.", "DatasetSettings")
            .errors(&[503]);

        GET "/api/v1/datasets/{ds}/settings/history" => "getSettingsHistory", "List the settings changes"
            .doc("The recorded changes of the dataset's runtime layers, newest first, each with its time, its author and the old and new value of every field it changed. Values named as secrets are redacted. The newest 1,000 changes are kept. Changes made through the settings file are not listed. Needs `admin` on the whole dataset.")
            .q_str("kind", "Only the changes of this settings kind.")
            .query("limit", int_range(1, 1000).default_val(100), "The most changes listed.")
            .ok("The changes.", "SettingsHistory")
            .errors(&[400, 403, 404]);

        GET "/api/v1/datasets/{ds}/settings/{kind}" => "getSettings", "Get a settings kind"
            .doc("The kind's effective object, its declared and runtime layers, the source of each field, the locked fields and whether the effective object is valid. The `ETag` names the runtime layer. The `evidence` kind needs `admin` on the dataset and includes `recorded`. So does the `graphrag` kind when it names report configurations. The `gate` kind reports the effective `GateSettings`. The `index` kind accepts `?branch=NAME` and includes its resolved `base`.")
            .ok("The kind.", "SettingsKind")
            .errors(&[401, 403, 404, 503])
            .pipe(index_branch);

        PATCH "/api/v1/datasets/{ds}/settings/{kind}" => "patchSettings", "Change settings fields"
            .doc("Merges the body into the runtime layer as RFC 7396 says. `null` removes a runtime value, so the field falls back to the declared value or the default. A change to a locked field is a `409` with `locked-by-config` and `fields`, and an `endpoint` or `apiKey` anywhere is a `400`. Needs `admin` on the whole dataset for `gate` and `index`, including when `?branch=NAME` selects a branch.")
            .hdr_str("If-Ingest-Confirmation", "For an assistant ingestion enable patch, percent-encoded JSON naming the approved settings fields, document recipients, and the modelRevision from assistant status. A changed proposal returns 412.")
            .pipe(kind_body);

        PUT "/api/v1/datasets/{ds}/settings/{kind}" => "putSettings", "Set a settings kind"
            .doc("Makes the effective object equal to the body, with built-in defaults for the members it leaves out and the current value for locked fields it leaves out. The runtime layer keeps the fields where the body differs from the declared values and the defaults. For `index`, explicit values including equal ones are stored, and omitted or null fields inherit the resolved base. The `gate` kind accepts `GateSettings` and requires admin on the whole dataset. The `index` kind accepts `?branch=NAME` and requires `admin` on the whole dataset.")
            .pipe(kind_body);

        DELETE "/api/v1/datasets/{ds}/settings/{kind}" => "resetSettings", "Reset settings"
            .doc("Clears the runtime layer, or with `field` one field of it, so the declared values and the defaults apply. Needs `admin` on the whole dataset for `gate` and `index`, including when `?branch=NAME` selects a branch.")
            .q_str("field", "A dotted field such as `historyDays` or `budget.perRequest`.")
            .hdr_str("If-Match", "The `etag` of the runtime layer the change is based on.")
            .ok("The kind after the change.", "SettingsKind")
            .errors(&[400, 409, 412, 503])
            .pipe(index_branch);
    }}

    let server_body = |o: Op| {
        o.json_inline_body(
            true,
            "Fields of the kind: `providers`, `roles` and `routing` of `models` (`ModelsSettings`), or `enabled`, `server`, `baseUrl`, `repeatEvery`, `channels`, `routes`, `delivery` and `watches` of `notifications`, `disabled` of `outbound`, or `registries` of `registries`.",
            any_obj(),
        )
        .hdr_str("If-Match", "The `etag` of the runtime layer the change is based on.")
        .ok("The kind after the change.", "ServerSettingsKind")
        .errors(&[400, 404, 409, 412])
    };
    routes! { p, tag = "Server" => {
        GET "/api/v1/server/settings/{kind}" => "getServerSettings", "Get a server settings kind"
            .doc("The model configuration (`models`), the notifications (`notifications`), the database connections (`connections`), the switch for outbound requests (`outbound`) or the source registries (`registries`): the effective object, the declared layer (`--model-config`, or the settings file's `server` member), the runtime layer, the source of each field, the fields `server.locked` locks and whether the effective object is valid. The `ETag` names the runtime layer. Needs server `admin`.")
            .see("server-settings")
            .ok("The kind.", "ServerSettingsKind")
            .errors(&[404]);

        PATCH "/api/v1/server/settings/{kind}" => "patchServerSettings", "Change server settings fields"
            .doc("Merges the body into the runtime layer as RFC 7396 says. Providers merge member by member, and `null` for a declared provider removes it. A role list is one field. Headers that carry credentials and endpoints with credentials, a query or a fragment are refused. A change to a locked field is a `409` with `locked-by-config`. A change that leaves the model configuration invalid is a `400` with `bad-settings`, and its `field` names the field that fails as a dotted path, such as `providers.claude.models.m.temperature`, when the check names one. Requests that start after the change use it. Needs server `admin`.")
            .see("server-settings")
            .pipe(server_body);

        PUT "/api/v1/server/settings/{kind}" => "putServerSettings", "Set a server settings kind"
            .doc("Makes the effective model configuration equal to the body. The runtime layer keeps the fields where the body differs from the declared configuration, with `null` for a declared provider the body leaves out. Needs server `admin`.")
            .see("server-settings")
            .pipe(server_body);

        DELETE "/api/v1/server/settings/{kind}" => "resetServerSettings", "Reset server settings"
            .doc("Clears the runtime layer, or with `field` one field of it, so the declared configuration applies. Needs server `admin`.")
            .see("server-settings")
            .q_str("field", "A dotted field such as `providers.claude` or `roles.draft`.")
            .hdr_str("If-Match", "The `etag` of the runtime layer the change is based on.")
            .ok("The kind after the change.", "ServerSettingsKind")
            .errors(&[400, 404, 409, 412]);

        GET "/api/v1/server/secrets" => "listSecrets", "List model secrets"
            .doc("Each secret that `--model-secret`, a stored value, a provider or a lock names, with its source, whether it is locked, when a runtime value was stored and the providers that use it, and whether stored values are sealed and with which key. Values are never returned. Needs server `admin`.")
            .see("model-secrets")
            .ok("The secrets.", "SecretList");

        POST "/api/v1/server/secrets/rotate" => "rotateSecrets", "Re-seal runtime secrets"
            .doc("Re-seals live values under the active primary and verifies them. Retain historical keys for older backups. Needs server `admin`.")
            .see("model-secrets")
            .ok("Verified rotation.", "SecretRotation")
            .errors(&[409]);

        PUT "/api/v1/server/secrets/rotate" => "putRotateSecret", "Store a secret named rotate"
            .doc("The putSecret operation for the literal name `rotate`. Needs server `admin`.")
            .see("model-secrets")
            .json_req("SecretValue")
            .no_content("Stored.")
            .errors(&[400, 409]);

        DELETE "/api/v1/server/secrets/rotate" => "deleteRotateSecret", "Remove a secret named rotate"
            .doc("The deleteSecret operation for the literal name `rotate`. Needs server `admin`.")
            .see("model-secrets")
            .no_content("Removed, or there was no runtime value.")
            .errors(&[400]);

        PUT "/api/v1/server/secrets/{name}" => "putSecret", "Store a model secret"
            .doc("Stores a runtime value for the secret in the data directory with mode 0600. Builds with the default `backup` feature seal values unless the server runs with `--secrets-key none`. Builds without it keep plaintext. When sealing is enabled, the first value stored without a configured key generates `<dataDir>/secrets.key`. It overrides the `--model-secret` source, and requests that start after it use it. A secret that `server.locked` locks is a `409` with `locked-by-config`. Needs server `admin`.")
            .see("model-secrets")
            .json_req("SecretValue")
            .no_content("Stored.")
            .errors(&[400, 409]);

        DELETE "/api/v1/server/secrets/{name}" => "deleteSecret", "Remove a model secret's runtime value"
            .doc("Removes the runtime value, so the `--model-secret` source applies again. Needs server `admin`.")
            .see("model-secrets")
            .no_content("Removed, or there was no runtime value.")
            .errors(&[400]);

        GET "/$/notifications" => "getNotifications", "Get the status of notifications"
            .doc("Whether outbound notifications are on, each channel with its target, its last success and its last failure, the routes, the length of the queue, the conditions that were notified and the last 50 deliveries. The counters start empty at each start. Needs server `admin`.")
            .see("notifications")
            .ok("The status.", "NotificationStatus");

        POST "/$/notifications/test/{channel}" => "testNotification", "Send a test notification"
            .doc("Sends a `notification.test` envelope to the channel now, in one attempt, whether or not notifications are on. A failure is a `502` with the code `delivery-failed`, or `outbound-refused` when the outbound policy refuses the channel. Needs server `admin`.")
            .see("notifications")
            .ok("The channel accepted the notification.", "NotificationTest")
            .errors(&[404, 502]);
    }}

    routes! { p, tag = "Branches", see = "change-requests" => {
        GET "/$/vocabularies/{ds}" => "listVocabularies", "List governed vocabularies"
            .doc("The governed vocabularies of the dataset whose release branch the caller can read, each with the roles the caller holds. A governance file that this server cannot read answers `503` with `governance-unavailable` and is left as it is.")
            .ok("The vocabularies.", "VocabularyList")
            .errors(&[404, 503]);

        GET "/$/vocabularies/{ds}/{id}" => "getVocabulary", "Get a governed vocabulary"
            .doc("A governed vocabulary whose release branch the caller can read.")
            .ok("The vocabulary.", "Vocabulary")
            .errors(&[404, 503]);

        PUT "/$/vocabularies/{ds}/{id}" => "putVocabulary", "Govern a vocabulary"
            .doc("Creates or changes a governed vocabulary: its protected release branch, its graphs, the members of its editor, reviewer and approver roles and the approvals a change request needs. Creating one makes the release branch take merges only through approved change requests, which every merge surface enforces (`403 change-request-required`), and the branch keeps its protection while it is governed. A branch has at most one vocabulary. A change of the roles or the required approvals raises the revision, so earlier reviews no longer count. Needs admin on the whole release branch. A server without authentication answers `409 governance-needs-auth`, since every caller there is the server's operator, who cannot approve its own requests.")
            .json_req("VocabularyPut")
            .ok("The changed vocabulary.", "Vocabulary")
            .created("The new vocabulary.", "Vocabulary")
            .errors(&[400, 403, 404, 409, 503]);

        DELETE "/$/vocabularies/{ds}/{id}" => "deleteVocabulary", "Stop governing a vocabulary"
            .doc("Removes the vocabulary and the release branch's requirement of change requests. Refused with `409 vocabulary-in-use` while the vocabulary has open change requests. Needs admin on the whole release branch.")
            .no_content("Removed.")
            .errors(&[403, 404, 409, 503]);

        GET "/api/v1/datasets/{ds}/change-requests" => "listChangeRequests", "List change requests"
            .doc("The change requests of the dataset whose source and release branches the caller can read, newest first and without their events. A page stops early at its time or scan budget with `partial` and a `next` that continues after the last request it scanned. A request whose branch cannot be read is listed with `unreadable` and its stored status.")
            .q_str("vocabulary", "Only the requests of this vocabulary.")
            .q_enum("state", &["draft", "review", "approved", "merged", "rejected", "open"], "Only the requests in this state. `open` is draft, review and approved.")
            .query("limit", int_range(1, 200).default_val(50), "The most requests listed.")
            .q_str("after", "The `next` of the previous page.")
            .ok("The requests.", "ChangeRequestList")
            .errors(&[400, 404, 503]);

        POST "/api/v1/datasets/{ds}/change-requests" => "createChangeRequest", "Open a change request"
            .doc("Proposes the edits of a source branch to a vocabulary's release branch. Needs the editor role, write on the whole source branch through the branch routes and read on the release branch. A read-only token or grant only reads requests. A source branch has at most one open request per vocabulary (`409 change-request-exists`).")
            .json_req("ChangeRequestCreate")
            .created("The new request.", "ChangeRequest")
            .errors(&[400, 403, 404, 409, 503]);

        GET "/api/v1/datasets/{ds}/change-requests/{id}" => "getChangeRequest", "Get a change request"
            .doc("A change request with its history and its approvals at the source's current head.")
            .ok("The request.", "ChangeRequest")
            .errors(&[404, 503]);

        PATCH "/api/v1/datasets/{ds}/change-requests/{id}" => "updateChangeRequest", "Edit or move a change request"
            .doc("The author, while an editor, changes the title and description and moves the request between `draft` and `review`, which needs write on the whole source branch. The author withdraws a request and an approver rejects one with `rejected`, which closes it. An approver's rejection needs write on the whole release branch through the merge route. A request merges only through its merge route.")
            .json_req("ChangeRequestPatch")
            .ok("The request.", "ChangeRequest")
            .errors(&[400, 403, 404, 409, 503]);

        POST "/api/v1/datasets/{ds}/change-requests/{id}/reviews" => "reviewChangeRequest", "Review a change request"
            .doc("Records a comment, an approval or a request for changes at the source's current head. An approval or a request for changes needs the reviewer or approver role and a request in review, and an approval names the head it approves. An approval or a request for changes needs write on the whole release branch through the merge route, and a comment needs write on the source or the release branch. Only an approver's approval counts, and never the author's. An approval through a `group:` or `role:` entry counts only while that membership can be read again, which holds for the caller and for configured users and not for other OIDC or proxy accounts. A request for changes blocks the merge until the same reviewer approves. A new source commit dismisses earlier approvals.")
            .json_req("ChangeRequestReview")
            .ok("The request.", "ChangeRequest")
            .errors(&[400, 403, 404, 409, 503]);

        POST "/api/v1/datasets/{ds}/change-requests/{id}/merge" => "mergeChangeRequest", "Merge an approved change request"
            .doc("Merges the approved source head into the release branch as one merge commit. Needs the approver role and the access of `POST /api/v1/datasets/{ds}/merge`. The approvals and the caller's role are checked again as the merge starts, together with its intent, so no review or role change comes between them. The merge is bound to the approved head and to both branch incarnations, takes no resolutions, conflict rule, squash or replay, and meets the branch's required gate suites. It runs to its end when the client goes away, and the request records it. A request that is not approved answers `409 not-approved`, and a merge that conflicts answers `409` with its conflicts, to be resolved on the source and reviewed again. A `dryRun` value that is neither a boolean nor `null` answers `400 invalid-merge`. The answer is a `MergeResult` for a real merge or an already-up-to-date dry run (`upToDate: true`), and a `MergePreview` with the merge report under `merge` when `dryRun` is `true` and changes would be merged.")
            .json_opt("ChangeRequestMerge")
            .ok_inline("A `MergeResult` for a real merge or an already-up-to-date dry run, or a `MergePreview` when `dryRun` is `true` and changes would be merged.", one_of([sref("MergeResult"), sref("MergePreview")]))
            .errors(&[400, 403, 404, 409, 412, 422, 503]);
    }}

    routes! { p, tag = "Server", see = "watches" => {
        GET "/$/watches" => "listWatches", "List your watches"
            .doc("The caller's watches on entities, with their unread counts, limited to the graphs the caller can read now on each watch's branch. Watches belong to a user, an OIDC or proxy account, or a minted token's owner. A watches file that this server cannot read answers `503` with `watches-unavailable` and is left as it is.")
            .q_str("dataset", "Only the watches on this dataset.")
            .q_str("entity", "Only the watches of this entity.")
            .q_str("graph", "Only the watches in this graph, `default` for the default graph.")
            .ok("The watches.", "WatchList")
            .errors(&[403, 503]);

        POST "/$/watches" => "createWatch", "Watch an entity"
            .doc("Watches an entity, its asserted subtree or its inferred one, in one graph of a branch. It needs read access to the graph through the history endpoint, and matches only the changes that the caller's triple protections show. It is refused with `409` and `watch-unsupported-protections` while what the caller reads in the dataset depends on its data, as with a protection of classes or patterns. The `inferred` scope is refused with `409` and `watch-unsupported-scope` unless the caller reads the whole dataset. The same watch made again is answered with `200`, and takes `mailOwn` when the request names it. An owner has at most 200 watches and the server at most 20,000, beyond which the answer is `409` with `watch-limit`.")
            .json_req("WatchCreate")
            .created("The new watch.", "Watch")
            .ok("The same watch already existed.", "Watch")
            .errors(&[400, 403, 404, 409, 503]);

        DELETE "/$/watches/{id}" => "deleteWatch", "Remove a watch"
            .doc("Removes one of the caller's watches.")
            .no_content("Removed.")
            .errors(&[404, 503]);

        GET "/$/watches/{id}/matches" => "listWatchMatches", "List the commits a watch matched"
            .doc("The commits that changed the watched entity or its subtree, newest first. A watch keeps its 200 newest matches. A match made while the caller read more of the graph than now is left out. The caller must still read the watched graph, or the answer is `403` with `watch-access-lost`.")
            .q_int("after", "Only commits above this one.")
            .q_int("before", "Only commits below this one, for the next page.")
            .query("limit", int_range(1, 200).default_val(50), "The most matches listed.")
            .ok("The matches.", "WatchMatches")
            .errors(&[400, 403, 404, 503]);

        POST "/$/watches/{id}/seen" => "markWatchSeen", "Mark a watch's matches as read"
            .doc("Marks the matches up to the commit as read. A commit below the current mark leaves it as it is, and one above the branch's head is refused.")
            .json_req("WatchSeen")
            .ok("The watch.", "Watch")
            .errors(&[400, 403, 404, 503]);
    }}

    routes! { p, tag = "Assistant", see = "ask-history" => {
        GET "/$/asks/{ds}" => "listAsks", "List your asked questions"
            .doc("The caller's own asks on the dataset, newest first, kept for `historyDays`. An entry holds the question, the final query, the commit, the feedback, the routing record with its steps, its thread and, from format 2 of the history, the answer's text, citations and explanation, never its rows. The answer is listed only while the caller's view covers every graph the ask read under the same protections, and otherwise the entry has `answerWithheld`. With `thread` the route lists that thread's entries oldest first. A history file of a newer format, or one this server cannot parse, is refused with `409` and left as it is.")
            .query("limit", int_range(1, 1000).default_val(100), "The most entries listed.")
            .q_str("thread", "Only the entries of this thread, oldest first. An entry kept before threads is the thread of its own id.")
            .ok("The entries.", "AskHistory")
            .errors(&[400, 409]);

        DELETE "/$/asks/{ds}" => "deleteAsks", "Forget your asked questions"
            .doc("Removes the caller's entries, or the one entry `id` names. A history file this server cannot read is refused with `409` and left as it is.")
            .q_str("id", "The entry to remove. All of the caller's entries without it.")
            .no_content("Removed.")
            .errors(&[404, 409]);

        POST "/$/asks/{ds}/{id}/feedback" => "askFeedback", "Give feedback on an answer"
            .doc("Records `accepted`, `edited` or `rejected` for one of the caller's asks, in the routing counters and, when history is kept, in its entry.")
            .json_req("AskFeedback")
            .no_content("Recorded.")
            .errors(&[400, 404]);
    }}
}

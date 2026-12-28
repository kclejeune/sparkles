//! The governance routes of `/$/vocabularies` and `/$/change-requests` (spec U12,
//! item 627).

use super::*;

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    let a = "merge-requests";
    put_closed! { put, "MergeProposalCreate", "A proposed merge into a protected target.", a => {
        *"source": string(),
        "target": string() => "Defaults to main.",
        *"title": string(),
        "description": string(),
        "review": boolean() => "Submit for review immediately.",
    }};
    put_closed! { put, "MergeProposalUpdate", "An author action on the current revision.", a => {
        *"revision": int(),
        *"status": string_enum(&["draft", "review", "rejected"]),
    }};
    put_closed! { put, "MergeProposalReview", "A decision by a target writer.", a => {
        *"revision": int(),
        *"verdict": string_enum(&["approve", "changes", "reject", "comment"]),
        "body": string(),
    }};
    put_closed! { put, "MergeProposalPublish", "Publish an approved revision.", a => {
        *"revision": int(),
        "timeout": num().excl_min(0),
        "gateOverride": sref("GateOverride"),
    }};
    put_obj! { put, "MergeProposalList", "Visible proposals.", a => {
        *"requests": array(obj_schema! {
            *"id": string(), *"revision": int(), *"source": string(), *"target": string(),
            *"title": string(), *"status": string_enum(&["draft","review","approved","rejected","merged"]),
            *"archived": boolean(),
        }),
    }};
    put_obj! { put, "MergeProposal", "A review bound to the proposed branch heads and suite revisions.", a => {
        *"format": int(), *"id": string(), *"revision": int(), *"datasetId": string(),
        *"source": string(), *"sourceId": string(), *"sourceHead": int(),
        *"target": string(), *"targetId": string(), *"targetHead": int(),
        *"title": string(), *"description": string(), *"author": string(), *"created": string(),
        *"status": string_enum(&["draft","review","approved","rejected","merged"]),
        *"reviews": array(obj_schema! {
            *"by": string(), *"at": string(), *"verdict": string(), *"body": string(),
        }),
        *"suites": array(any_obj()),
        *"gate": or_null(sref("GateVerdict")),
        *"commit": nullable("integer"),
        *"archived": boolean(), *"stale": boolean(),
    }};
    let a = "change-requests";
    let members = |what: &str| {
        strings().desc(&format!(
            "The {what}: `user:NAME`, `oidc:NAME`, `proxy:NAME`, `cert:NAME`, `group:NAME` for a provider's or proxy's group, `role:NAME` for a configured role, or `local`. At most 64."
        ))
    };
    let roles = || array(string_enum(&["editor", "reviewer", "approver"]));
    let state = || string_enum(&["draft", "review", "approved", "merged", "rejected"]);
    let status = || string_enum(&["draft", "review", "merged", "rejected"]);
    put_closed! { put, "VocabularyPut", "A governed vocabulary's settings.", a => {
        "title": string() => "1 to 256 bytes. The id when absent.",
        "branch": string() => "The protected release branch. Required when the vocabulary is created, and it cannot change.",
        "graphs": strings() => "The graphs of the release branch that hold the vocabulary, as absolute IRIs. At most 64.",
        "editors": members("editors, who open change requests"),
        "reviewers": members("reviewers, who comment and ask for changes"),
        "approvers": members("approvers, whose approvals count and who reject and merge"),
        "requiredApprovals": int_range(1, 10).default_val(1) => "The approvals a request needs at the source's head.",
    }};
    put_obj! { put, "Vocabulary", "A governed vocabulary.", a => {
        *"id": string(),
        *"title": string(),
        *"dataset": string(),
        "branch": or_null(string()) => "The release branch's current name, `null` once it is deleted.",
        *"branchId": string(),
        "graphs": strings(),
        "editors": strings(),
        "reviewers": strings(),
        "approvers": strings(),
        *"requiredApprovals": int(),
        *"revision": int() => "Counts every change of the roles or the required approvals. Reviews made under an earlier revision no longer count.",
        "created": any_object("Who created it, and when."),
        "modified": any_object("Who last changed it, and when."),
        *"yourRoles": roles() => "The roles the caller holds.",
    }};
    put_obj! { put, "VocabularyList", "The governed vocabularies of a dataset the caller can see.", a => {
        *"vocabularies": sref_array("Vocabulary"),
    }};
    put_closed! { put, "ChangeRequestCreate", "A new change request.", a => {
        *"vocabulary": string(),
        *"source": string() => "The branch whose edits the request proposes.",
        *"title": string() => "1 to 256 bytes.",
        "description": string() => "At most 16 KiB.",
        "review": boolean() => "Open the request for review at once instead of as a draft.",
    }};
    put_closed! { put, "ChangeRequestPatch", "A change of a change request.", a => {
        "title": string(),
        "description": string(),
        "status": string_enum(&["draft", "review", "rejected"]) => "`review` or `draft` from the author, or `rejected` from the author or an approver.",
    }};
    put_closed! { put, "ChangeRequestReview", "A review of a change request.", a => {
        *"verdict": string_enum(&["approve", "changes", "comment"]),
        "body": string() => "At most 16 KiB. Required for a comment.",
        "head": int() => "The source head the reviewer read. Required for an approval, which is refused with `409 head-moved` when the source moved.",
    }};
    put_closed! { put, "ChangeRequestMerge", "The options of a change request's merge.", a => {
        "message": string(),
        "dryRun": nullable("boolean"),
        "changes": int(),
        "gateOverride": any_object("An administrator's override of a failing merge gate, as `POST /api/v1/datasets/{ds}/merge` takes it."),
        "expect": closed_schema! { "target": int() },
    }};
    put_obj! { put, "MergePreview", "The write preview of a dry-run merge, with the merge report under `merge`.", a => {
        *"dryRun": boolean(),
        *"dataset": string(),
        *"datasetId": string(),
        *"committed": boolean(),
        *"wouldCommit": boolean(),
        *"outcome": string_enum(&["commit", "no-change", "precondition-failed", "rejected", "storage-refused"]),
        *"head": int(),
        "commit": or_null(any_object("The candidate commit.")),
        *"graphs": array(obj_schema! { *"graph": or_null(string()), *"inserted": int(), *"deleted": int() }),
        "changes": any_object("Sampled candidate quad changes when `changes` is positive."),
        "validation": any_object("Write-guard validation report, when present and visible."),
        "precondition": any_object("Precondition outcome, when checked."),
        *"storage": any_object("Storage quota assessment for the candidate commit."),
        "entailments": any_or_null(sref("EntailmentDiff")),
        "entailmentsUnavailable": string(),
        "code": string(),
        "error": string(),
        *"merge": sref("MergeResult"),
    }};
    put_obj! { put, "ChangeRequestEvent", "An entry of a change request's history.", a => {
        *"kind": string_enum(&["created", "edited", "status", "review", "merged"]),
        *"by": string(),
        *"at": string(),
        "verdict": string_enum(&["approve", "changes", "comment"]),
        "role": string_enum(&["editor", "reviewer", "approver"]),
        "head": int() => "The source head a review is about, or the one a merge took.",
        "revision": int(),
        "via": string() => "The approver entry an approval rested on: the reviewer's identity, or the `group:` or `role:` entry it held the role through. An approval through a group or role counts only while that membership can be read again, for the caller and for configured users.",
        "status": status(),
        "body": string(),
        "commit": int() => "The merge commit on the release branch.",
    }};
    put_obj! { put, "ChangeRequestApprovals", "How far a request is from approval at the source's head.", a => {
        *"approvedBy": strings(),
        *"changesBy": strings(),
        *"required": int(),
        *"approved": boolean(),
    }};
    put_obj! { put, "ChangeRequest", "A change request.", a => {
        *"id": string(),
        *"vocabulary": string(),
        *"dataset": string(),
        *"source": string(),
        *"sourceId": string(),
        "sourceHead": or_null(int()),
        "sourceGone": boolean(),
        "target": or_null(string()),
        *"targetId": string(),
        *"title": string(),
        "description": string(),
        *"author": string(),
        "created": string(),
        "updated": string(),
        *"status": status(),
        *"state": state() => "`approved` while a request in review has enough approvals at the source's head and no request for changes.",
        *"approvals": sref("ChangeRequestApprovals"),
        *"merging": boolean(),
        "unreadable": boolean() => "A branch of the request could not be read. The request then shows its stored status and is never approved.",
        "mergedCommit": or_null(int()),
        *"yourRoles": roles(),
        "eventCount": int(),
        "events": sref_array("ChangeRequestEvent"),
    }};
    put_obj! { put, "ChangeRequestList", "A page of change requests, newest first, without their events.", a => {
        *"changeRequests": sref_array("ChangeRequest"),
        "next": or_null(string()) => "The `after` of the next page.",
        "partial": boolean() => "The page stopped early at its time or scan budget. It may hold fewer requests than `limit`, and `next` continues after the last request it scanned.",
    }};
}

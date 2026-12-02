//! The governance routes of `/$/vocabularies` and `/$/change-requests` (spec U12,
//! item 627).

use super::kit::*;
use super::*;

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    let a = "change-requests";
    let members = |what: &str| {
        with_desc(
            strings(),
            &format!(
                "The {what}: `user:NAME`, `oidc:NAME`, `proxy:NAME`, `group:NAME` for a provider's or proxy's group, `role:NAME` for a configured role, or `local`. At most 64."
            ),
        )
    };
    let roles = || array(string_enum(&["editor", "reviewer", "approver"]));
    let state = || string_enum(&["draft", "review", "approved", "merged", "rejected"]);
    let status = || string_enum(&["draft", "review", "merged", "rejected"]);
    put(
        "VocabularyPut",
        doc(
            closed(
                &[],
                json!({
                    "title": with_desc(string(), "1 to 256 bytes. The id when absent."),
                    "branch": with_desc(string(), "The protected release branch. Required when the vocabulary is created, and it cannot change."),
                    "graphs": with_desc(strings(), "The graphs of the release branch that hold the vocabulary, as absolute IRIs. At most 64."),
                    "editors": members("editors, who open change requests"),
                    "reviewers": members("reviewers, who comment and ask for changes"),
                    "approvers": members("approvers, whose approvals count and who reject and merge"),
                    "requiredApprovals": with_desc(json!({ "type": "integer", "minimum": 1, "maximum": 10, "default": 1 }), "The approvals a request needs at the source's head."),
                }),
            ),
            "A governed vocabulary's settings.",
            a,
        ),
    );
    put(
        "Vocabulary",
        doc(
            obj(
                &[
                    "id",
                    "title",
                    "dataset",
                    "branchId",
                    "requiredApprovals",
                    "revision",
                    "yourRoles",
                ],
                json!({
                    "id": string(),
                    "title": string(),
                    "dataset": string(),
                    "branch": with_desc(or_null(string()), "The release branch's current name, `null` once it is deleted."),
                    "branchId": string(),
                    "graphs": strings(),
                    "editors": strings(),
                    "reviewers": strings(),
                    "approvers": strings(),
                    "requiredApprovals": int(),
                    "revision": with_desc(int(), "Counts every change of the roles or the required approvals. Reviews made under an earlier revision no longer count."),
                    "created": any_object("Who created it, and when."),
                    "modified": any_object("Who last changed it, and when."),
                    "yourRoles": with_desc(roles(), "The roles the caller holds."),
                }),
            ),
            "A governed vocabulary.",
            a,
        ),
    );
    put(
        "VocabularyList",
        doc(
            obj(
                &["vocabularies"],
                json!({ "vocabularies": array(sref("Vocabulary")) }),
            ),
            "The governed vocabularies of a dataset the caller can see.",
            a,
        ),
    );
    put(
        "ChangeRequestCreate",
        doc(
            closed(
                &["vocabulary", "source", "title"],
                json!({
                    "vocabulary": string(),
                    "source": with_desc(string(), "The branch whose edits the request proposes."),
                    "title": with_desc(string(), "1 to 256 bytes."),
                    "description": with_desc(string(), "At most 16 KiB."),
                    "review": with_desc(boolean(), "Open the request for review at once instead of as a draft."),
                }),
            ),
            "A new change request.",
            a,
        ),
    );
    put(
        "ChangeRequestPatch",
        doc(
            closed(
                &[],
                json!({
                    "title": string(),
                    "description": string(),
                    "status": with_desc(status(), "`review` or `draft` from the author, or `rejected` from the author or an approver."),
                }),
            ),
            "A change of a change request.",
            a,
        ),
    );
    put(
        "ChangeRequestReview",
        doc(
            closed(
                &["verdict"],
                json!({
                    "verdict": string_enum(&["approve", "changes", "comment"]),
                    "body": with_desc(string(), "At most 16 KiB. Required for a comment."),
                    "head": with_desc(int(), "The source head the reviewer read. Required for an approval, which is refused with `409 head-moved` when the source moved."),
                }),
            ),
            "A review of a change request.",
            a,
        ),
    );
    put(
        "ChangeRequestMerge",
        doc(
            closed(
                &[],
                json!({
                    "message": string(),
                    "dryRun": nullable("boolean"),
                    "changes": int(),
                    "gateOverride": any_object("An administrator's override of a failing merge gate, as `POST /$/merge/{ds}` takes it."),
                    "expect": closed(&[], json!({ "target": int() })),
                }),
            ),
            "The options of a change request's merge.",
            a,
        ),
    );
    put(
        "MergePreview",
        doc(
            obj(
                &[
                    "dryRun",
                    "dataset",
                    "datasetId",
                    "committed",
                    "wouldCommit",
                    "outcome",
                    "head",
                    "graphs",
                    "storage",
                    "merge",
                ],
                json!({
                    "dryRun": boolean(),
                    "dataset": string(),
                    "datasetId": string(),
                    "committed": boolean(),
                    "wouldCommit": boolean(),
                    "outcome": string_enum(&["commit", "no-change", "precondition-failed", "rejected", "storage-refused"]),
                    "head": int(),
                    "commit": { "oneOf": [any_object("The candidate commit."), { "type": "null" }] },
                    "graphs": array(obj(
                        &["graph", "inserted", "deleted"],
                        json!({
                            "graph": or_null(string()),
                            "inserted": int(),
                            "deleted": int(),
                        }),
                    )),
                    "changes": any_object("Sampled candidate quad changes when `changes` is positive."),
                    "validation": any_object("Write-guard validation report, when present and visible."),
                    "precondition": any_object("Precondition outcome, when checked."),
                    "storage": any_object("Storage quota assessment for the candidate commit."),
                    "entailments": { "anyOf": [sref("EntailmentDiff"), { "type": "null" }] },
                    "entailmentsUnavailable": string(),
                    "code": string(),
                    "error": string(),
                    "merge": sref("MergeResult"),
                }),
            ),
            "The write preview of a dry-run merge, with the merge report under `merge`.",
            a,
        ),
    );
    put(
        "ChangeRequestEvent",
        doc(
            obj(
                &["kind", "by", "at"],
                json!({
                    "kind": string_enum(&["created", "edited", "status", "review", "merged"]),
                    "by": string(),
                    "at": string(),
                    "verdict": string_enum(&["approve", "changes", "comment"]),
                    "role": string_enum(&["editor", "reviewer", "approver"]),
                    "head": with_desc(int(), "The source head a review is about, or the one a merge took."),
                    "revision": int(),
                    "via": with_desc(string(), "The approver entry an approval rested on: the reviewer's identity, or the `group:` or `role:` entry it held the role through. An approval through a group or role counts only while that membership can be read again, for the caller and for configured users."),
                    "status": status(),
                    "body": string(),
                    "commit": with_desc(int(), "The merge commit on the release branch."),
                }),
            ),
            "An entry of a change request's history.",
            a,
        ),
    );
    put(
        "ChangeRequestApprovals",
        doc(
            obj(
                &["approvedBy", "changesBy", "required", "approved"],
                json!({
                    "approvedBy": strings(),
                    "changesBy": strings(),
                    "required": int(),
                    "approved": boolean(),
                }),
            ),
            "How far a request is from approval at the source's head.",
            a,
        ),
    );
    put(
        "ChangeRequest",
        doc(
            obj(
                &[
                    "id",
                    "vocabulary",
                    "dataset",
                    "source",
                    "sourceId",
                    "targetId",
                    "title",
                    "author",
                    "status",
                    "state",
                    "approvals",
                    "merging",
                    "yourRoles",
                ],
                json!({
                    "id": string(),
                    "vocabulary": string(),
                    "dataset": string(),
                    "source": string(),
                    "sourceId": string(),
                    "sourceHead": or_null(int()),
                    "sourceGone": boolean(),
                    "target": or_null(string()),
                    "targetId": string(),
                    "title": string(),
                    "description": string(),
                    "author": string(),
                    "created": string(),
                    "updated": string(),
                    "status": status(),
                    "state": with_desc(state(), "`approved` while a request in review has enough approvals at the source's head and no request for changes."),
                    "approvals": sref("ChangeRequestApprovals"),
                    "merging": boolean(),
                    "unreadable": with_desc(boolean(), "A branch of the request could not be read. The request then shows its stored status and is never approved."),
                    "mergedCommit": or_null(int()),
                    "yourRoles": roles(),
                    "eventCount": int(),
                    "events": array(sref("ChangeRequestEvent")),
                }),
            ),
            "A change request.",
            a,
        ),
    );
    put(
        "ChangeRequestList",
        doc(
            obj(
                &["changeRequests"],
                json!({
                    "changeRequests": array(sref("ChangeRequest")),
                    "next": with_desc(or_null(string()), "The `after` of the next page."),
                    "partial": with_desc(boolean(), "The page stopped early at its time or scan budget. It may hold fewer requests than `limit`, and `next` continues after the last request it scanned."),
                }),
            ),
            "A page of change requests, newest first, without their events.",
            a,
        ),
    );
}

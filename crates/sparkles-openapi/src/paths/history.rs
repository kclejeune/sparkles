//! Branches, history, search, dataset settings, formatting/MCP, backups, and authentication routes.

use super::{DELETE, GET, PATCH, POST, PUT, analysis_params, binary, license_task, setting, text};
use crate::builders::*;
use crate::{Paths, op, sref};
use http::Method;

pub(super) fn branches(p: &mut Paths) {
    let prefer_async = "`respond-async` runs it as a cancellable task: `202` with the task and `Location: /api/v1/server/tasks/{id}`.";
    routes! { p, tag = "Branches" => {
        GET "/$/branches/{ds}" => "listBranches", "List branches"
            .doc("The branches the caller may read, `main` first, then by name.")
            .see("branches-and-merges")
            .ok("The branches.", "BranchList")
            .errors(&[501]);

        PATCH "/$/branches/{ds}" => "updateBranchSettings", "Change the dataset's merge settings"
            .doc("`exemptPredicates`: the predicates whose cells never conflict in the dataset's merges, reverts and cherry-picks. Both sides' changes to them are kept, as with the `quad` scope. Needs admin on `main`.")
            .see("merges")
            .json_req("BranchSettings")
            .ok("The settings.", "BranchSettings")
            .errors(&[400, 403, 501]);

        POST "/$/branches/{ds}" => "createBranch", "Create a branch"
            .doc("Creates a branch from a commit of another branch. The branch shares the index files of the generation that holds the commit until it compacts, so creating one writes a few kilobytes. Needs read on the source branch and write on the new one, from grants without graph restrictions.")
            .see("branches-and-merges")
            .json_req("BranchCreate")
            .created("The branch.", "Branch")
            .errors(&[400, 404, 409, 501]);

        GET "/$/branches/{ds}/{name}" => "getBranch", "Get a branch"
            .see("branches-and-merges")
            .ok("The branch.", "Branch")
            .errors(&[404]);

        PATCH "/$/branches/{ds}/{name}" => "updateBranch", "Rename, protect, annotate or unmark a branch"
            .doc("`name` renames the branch: it keeps its id, commits, storage and children, and the old name answers `404` afterwards. A rename needs write on the old and the new name, admin when the branch is protected, and grants without graph restrictions. Its answer carries `Location` and `grantsChanged`, the number of configured grants that cover one of the two names and not the other. `protected` needs admin on the branch. A protected branch takes changes through merges only. `scratch: false` clears the scratch mark of a branch that the MCP tool `create_branch` made, so it no longer expires, and needs admin on the branch.")
            .see("branches-and-merges")
            .json_req("BranchPatch")
            .ok("The branch.", "Branch")
            .errors(&[400, 403, 404]);

        DELETE "/$/branches/{ds}/{name}" => "deleteBranch", "Delete a branch"
            .doc("Deletes the branch's commits, snapshots and storage. Refused with `409 unmerged` while it has commits its upstream does not have, unless `force=true`, and with `409 has-children` while other branches start from it, unless `reparent=true`. With `reparent=true` those branches take the deleted branch's upstream as theirs, and its storage stays while their history needs it. A branch that an evidence hold names is refused with `409 branch-held` unless `releaseHolds=true`, which needs `admin` and releases those holds first.")
            .see("branches-and-merges")
            .q_bool("force", "Delete a branch with unmerged commits.")
            .q_bool("reparent", "Delete a branch that other branches start from, and re-parent them.")
            .q_bool("releaseHolds", "Release the source holds that name the branch, then delete it. Needs `admin`.")
            .no_content("Deleted.")
            .errors(&[400, 403, 404, 409, 503]);

        POST "/$/branches/{ds}/{name}/relink" => "relinkBranch", "Relink a branch to main's index"
            .doc("Moves a persistent branch that still links to an upstream's index onto the index of `main`'s current generation. The branch's changes since its start become a sparse overlay on that index, and its id, head, commits, snapshots and state stay as they were. Writes to the branch go on during the relink and are carried into the new generation. A relink never happens on its own, and ordinary compaction still gives a branch an index of its own. Needs admin on the branch. Relinking `main` answers `400 invalid-branch`, and a branch that owns its index or belongs to an in-memory dataset answers `409 not-relinkable`. The body is empty or `{}`.")
            .see("relinking")
            .hdr_str("Prefer", "`respond-async` runs it as a cancellable task with progress: `202` with the task and `Location: /api/v1/server/tasks/{id}`. The task's `detail` is the result.")
            .accepted("Started as a task (`Prefer: respond-async`).", "Task")
            .ok("The relink.", "RelinkResult")
            .errors(&[400, 403, 404, 409, 503]);

        GET "/api/v1/datasets/{ds}/merge-requests" => "listMergeRequests", "List visible merge requests"
            .see("merge-requests")
            .ok("List visible merge requests.", "MergeProposalList")
            .errors(&[400, 403, 404, 409, 412, 422, 503, 507]);

        POST "/api/v1/datasets/{ds}/merge-requests" => "createMergeRequest", "Preview a protected merge and open a request"
            .see("merge-requests")
            .json_req("MergeProposalCreate")
            .created("Preview a protected merge and open a request.", "MergeProposal")
            .errors(&[400, 403, 404, 409, 412, 422, 503, 507]);

        GET "/api/v1/datasets/{ds}/merge-requests/{id}" => "getMergeRequest", "Read a proposal with its gate verdict and reviews"
            .see("merge-requests")
            .ok("Read a proposal with its gate verdict and reviews.", "MergeProposal")
            .errors(&[400, 403, 404, 409, 412, 422, 503, 507]);

        PATCH "/api/v1/datasets/{ds}/merge-requests/{id}" => "updateMergeRequest", "Submit, withdraw or reject a proposal"
            .see("merge-requests")
            .json_req("MergeProposalUpdate")
            .ok("Submit, withdraw or reject a proposal.", "MergeProposal")
            .errors(&[400, 403, 404, 409, 412, 422, 503, 507]);

        POST "/api/v1/datasets/{ds}/merge-requests/{id}/reviews" => "reviewMergeRequest", "Review the pinned proposal"
            .see("merge-requests")
            .json_req("MergeProposalReview")
            .ok("Review the pinned proposal.", "MergeProposal")
            .errors(&[400, 403, 404, 409, 412, 422, 503, 507]);

        POST "/api/v1/datasets/{ds}/merge-requests/{id}/merge" => "mergeMergeRequest", "Merge an approved revision subject to current protections"
            .see("merge-requests")
            .json_req("MergeProposalPublish")
            .ok("Merge an approved revision subject to current protections.", "MergeResult")
            .errors(&[400, 403, 404, 409, 412, 422, 503, 507]);

        GET "/$/merge/{ds}" => "previewMerge", "Preview a merge"
            .pipe(analysis_params)
            .q_bool("entailments", "Include reasoning changes for the complete merged candidate. Unresolved conflicts mark entailments unavailable.")
            .query("timeout", num().excl_min(0), "Analysis timeout in seconds, capped at the server timeout.")
            .doc("What merging `source` into `target` would do: the merge base, the changes and the conflicts. A complete gated candidate includes its gate verdict. Neither a failed verdict nor unresolved conflicts write a commit or fail the preview.")
            .see("merges")
            .q_req_str("source", "The branch to merge.")
            .q_str("target", "The branch to merge into (default `main`).")
            .q_enum("conflicts", &["cell", "subject", "quad"], "What counts as one value (default `cell`).")
            .q_enum("onConflict", &["fail", "ours", "theirs", "union"], "The rule for conflicts.")
            .q_bool("squash", "Preview a squash merge.")
            .q_str("exempt", "A predicate IRI exempt from conflicts in this merge; repeatable.")
            .q_int("limit", "The most conflict cells listed (default 100, at most 10000).")
            .ok("The preview.", "MergeResult")
            .errors(&[400, 404, 409, 410, 507]);

        POST "/$/merge/{ds}" => "merge", "Merge a branch"
            .doc("A target that a governed vocabulary's change requests guard answers `403 change-request-required`: it takes merges only through `POST /api/v1/datasets/{ds}/change-requests/{id}/merge`. A target that requires gate suites runs them on the merge candidate under the writer lock. A failing suite answers `422 gate-failed` with the verdict under `gate`, which names both branches with their ids and heads, and nothing is written, unless `gateOverride` names every blocking check, `expect` names both heads and both branch ids and the caller has admin on the target. A target without an installed gate answers `501 gate-missing`, and a replay into such a target answers `409 cannot-replay`. `dryRun: true` runs the gate as the merge would and returns its verdict under `merge.gate`, for a complete candidate. Merges `source` into `target` as one commit of kind `merge`: a fast-forward when the target has not moved since the merge base, a three-way merge of quad sets otherwise. With `ff: \"replay\"` and a target that holds the merge base's state, each commit of the source after the base is replayed as its own commit on the target with its kind, message and author, and records the commit it replays. With `squash: true` the changes are one commit of kind `merge` that records no second parent, so the target does not descend from the source, and a squash that changes nothing makes no commit. Conflicts that resolutions and `onConflict` leave answer `409` with the conflict report, and nothing is written. `dryRun: true` answers the write preview of the merge commit with the merge fields under `merge`.")
            .see("merges")
            .hdr_str("Prefer", prefer_async)
            .accepted("Started as a task (`Prefer: respond-async`).", "Task")
            .json_req("MergeRequest")
            .ok("The merge.", "MergeResult")
            .json("409", "Conflicts remain (`merge-conflict`, with the report), the target moved (`head-moved`), not a fast-forward (`not-fast-forward`), or several merge bases (`ambiguous-merge-base`).", "ConflictReport")
            .errors(&[400, 403, 404, 410, 412, 422, 501, 507])
            .json("422", "A required gate suite failed and no override covers it (`gate-failed`, with the verdict under `gate`), or the write guard rejected the merge commit (`validation-failed`).", "GateRefusal");

        GET "/$/gate/{ds}/{name}" => "getGate", "Get a branch's required gate suites"
            .doc("The gate suites that merges into the branch must pass, each with the revision the branch pins and its `state` on the branch now: `current`, `changed` when the suite graph holds another revision or a pinned shapes graph another digest, `missing` or `invalid`. Needs read on the branch and grants without graph restrictions.")
            .see("merges")
            .ok("The required suites.", "GateSuites")
            .errors(&[403, 404]);

        PUT "/$/gate/{ds}/{name}" => "setGate", "Require gate suites on a branch"
            .doc("Requires the listed gate suites on every merge into the branch, each pinned at the revision of the suite graph the branch holds now and at the digest of each shapes graph it reads. The suites are read under the branch's writer lock, so a merge in progress publishes under the old requirement first. Each suite is the graph named by its IRI. An empty list removes the requirement. The branch must be protected (`409 branch-not-protected`), so reverts and cherry-picks onto it are refused, and while it requires suites its protection cannot be removed (`409 gate-suites-required`). A suite that is missing or invalid answers `400`. Needs admin on the branch and grants without graph restrictions.")
            .see("merges")
            .json_req("GateRequirement")
            .ok("The required suites.", "GateSuites")
            .errors(&[400, 403, 404, 409]);

        GET "/$/gate/{ds}/{name}/runs" => "listGateRuns", "List a branch's gate run records"
            .doc("A page of the run records of the gated merges into the branch, oldest first, one per suite of each merge, which the merge commit wrote to the graph `urn:x-sparkles:checks:runs`. A page holds whole merges, at least `limit` records when that many remain, and `next` is the `after` of the next page. A record is `stale` when an input it read, the suite, a shapes graph or a pinned stored query, is different on the branch now, and `staleInputs` names those inputs, a stored query by its check's IRI. Needs read on the branch and grants without graph restrictions.")
            .see("merges")
            .query("limit", int_range(1, 1000).default_val(100), "The fewest records of the page when that many remain.")
            .query("after", int0(), "The `next` of the previous page: the parent commit of its last merge.")
            .ok("The run records.", "GateRuns")
            .errors(&[403, 404]);

        GET "/$/revert/{ds}" => "previewRevert", "Preview a revert"
            .doc("What reverting commit `commit` of branch `branch` would do: the changes and the conflicts. A complete gated candidate includes its gate verdict. Neither a failed verdict nor unresolved conflicts write a commit or fail the preview.")
            .see("reverts-and-cherry-picks")
            .q_str("branch", "The branch whose history holds the commit, and that the revert writes to (default `main`).")
            .query_req("commit", int(), "The commit to revert.")
            .q_enum("conflicts", &["cell", "subject", "quad"], "What counts as one value (default `cell`).")
            .q_enum("onConflict", &["fail", "ours", "theirs", "union"], "The rule for conflicts.")
            .q_int("limit", "The most conflict cells listed (default 100, at most 10000).")
            .ok("The preview.", "MergeResult")
            .errors(&[400, 404, 409, 410, 507]);

        POST "/$/revert/{ds}" => "revert", "Revert a commit"
            .doc("Undoes commit `commit` of branch `branch`'s history with one commit of kind `revert` on that branch: a three-way merge of the commit's parent into the branch, with the commit as the merge base. Later changes to the same cells conflict as in a merge. The body is optional and takes the merge options that apply. A revert that would change nothing makes no commit and answers `upToDate: true`. Needs write on the branch through the `merge` endpoint, and a protected branch refuses it.")
            .see("reverts-and-cherry-picks")
            .q_str("branch", "The branch whose history holds the commit, and that the revert writes to (default `main`).")
            .query_req("commit", int(), "The commit to revert.")
            .hdr_str("Prefer", prefer_async)
            .accepted("Started as a task (`Prefer: respond-async`).", "Task")
            .json_opt("PickRequest")
            .ok("The revert, with `reverted`.", "MergeResult")
            .json("409", "Conflicts remain (`merge-conflict`, with the report), or the branch moved (`head-moved`).", "ConflictReport")
            .errors(&[400, 403, 404, 410, 412, 422, 507]);

        GET "/$/cherry-pick/{ds}" => "previewCherryPick", "Preview a cherry-pick"
            .doc("What applying commit `commit` of branch `source`'s history to branch `branch` would do: the changes and the conflicts. A complete gated candidate includes its gate verdict. Neither a failed verdict nor unresolved conflicts write a commit or fail the preview.")
            .see("reverts-and-cherry-picks")
            .q_req_str("source", "The branch whose history holds the commit.")
            .query_req("commit", int(), "The commit to apply.")
            .q_str("branch", "The branch the commit is applied to (default `main`).")
            .q_enum("conflicts", &["cell", "subject", "quad"], "What counts as one value (default `cell`).")
            .q_enum("onConflict", &["fail", "ours", "theirs", "union"], "The rule for conflicts.")
            .q_int("limit", "The most conflict cells listed (default 100, at most 10000).")
            .ok("The preview.", "MergeResult")
            .errors(&[400, 404, 409, 410, 507]);

        POST "/$/cherry-pick/{ds}" => "cherryPick", "Cherry-pick a commit"
            .doc("Applies the changes of commit `commit` of branch `source`'s history to branch `branch` as one commit of kind `cherry-pick`: a three-way merge of the commit into the branch, with the commit's parent as the merge base. It records no second parent. The body is optional and takes the merge options that apply. A cherry-pick whose changes the branch already holds makes no commit and answers `upToDate: true`. Needs read on the source and write on the branch through the `merge` endpoint, and a protected branch refuses it.")
            .see("reverts-and-cherry-picks")
            .q_req_str("source", "The branch whose history holds the commit.")
            .query_req("commit", int(), "The commit to apply.")
            .q_str("branch", "The branch the commit is applied to (default `main`).")
            .hdr_str("Prefer", prefer_async)
            .accepted("Started as a task (`Prefer: respond-async`).", "Task")
            .json_opt("PickRequest")
            .ok("The cherry-pick, with `picked`.", "MergeResult")
            .json("409", "Conflicts remain (`merge-conflict`, with the report), or the branch moved (`head-moved`).", "ConflictReport")
            .errors(&[400, 403, 404, 410, 412, 422, 507]);

        GET "/$/commit-graph/{ds}" => "getCommitGraph", "Get the commit graph"
            .doc("The own commits of several branches, newest first by time, each with the branch that made it and its parents: the previous commit, or the starting commit for a branch's first commit, and a merge commit's merged commit. The answer also lists each branch's head, upstream and starting commit. Only the branches the caller may read are drawn.")
            .see("commit-graph")
            .q_str("branches", "The branches to draw, comma-separated or repeated (default every branch the caller may read).")
            .query("limit", int_range(1, 1000).default_val(100), "The page size.")
            .q_str("before", "The cursor of the next page, as `next` gives it.")
            .ok("One page of the graph.", "CommitGraph")
            .paginated("cursor", &["limit", "before"], "next")
            .errors(&[400, 403, 404, 501]);
    }}
}

pub(super) fn history(p: &mut Paths) {
    routes! { p, tag = "History" => {
        GET "/$/commits/{ds}" => "listCommits", "List commits"
            .doc("Newest first, or oldest first after `after`. On a branch other than `main`, its own commits come first, then those it shares with its upstream; each commit names the branch that made it.")
            .see("commits")
            .param("branch")
            .query("limit", int_range(1, 1000).default_val(50), "The page size.")
            .q_int("before", "List the commits before this one.")
            .q_int("after", "List the commits after this one, oldest first.")
            .ok("One page of commits.", "CommitList")
            .paginated("seq", &["limit", "before", "after"], "next");

        GET "/$/commits/{ds}/timeline" => "commitTimeline", "Commit timeline"
            .doc("The commits of the branch in buckets of consecutive numbers, with the commits' times, kinds and quad counts, and the ranges whose state can still be read. For a time slider over a long history.")
            .see("commits")
            .param("branch")
            .query("buckets", int_range(1, 2000).default_val(200), "The most buckets.")
            .q_int("from", "The first commit number; the first by default.")
            .q_int("to", "The last commit number; the head by default.")
            .ok("The buckets.", "CommitTimeline")
            .errors(&[400]);

        GET "/$/commits/{ds}/{reference}" => "getCommit", "Get a commit"
            .see("commits")
            .ok("The commit.", "CommitResponse")
            .errors(&[400, 410]);

        GET "/$/snapshots/{ds}" => "listSnapshots", "List named snapshots"
            .see("named-snapshots-and-retention")
            .ok("The snapshots.", "SnapshotList");

        POST "/$/snapshots/{ds}" => "createSnapshot", "Create a named snapshot"
            .doc("Pins a commit under a name. The body is JSON, a form or the query string.")
            .see("named-snapshots-and-retention")
            .body(false, "The snapshot.", media_content([
                ("application/json", sref("SnapshotRequest")),
                ("application/x-www-form-urlencoded", sref("SnapshotRequest")),
            ]))
            .ok("Existing pin meets the request.", "NamedSnapshot")
            .created("Created.", "NamedSnapshot")
            .errors(&[400, 408, 409, 410, 501, 503, 507]);

        GET "/$/snapshots/{ds}/{name}" => "getSnapshot", "Get a named snapshot"
            .see("named-snapshots-and-retention")
            .ok("The snapshot.", "NamedSnapshot");

        DELETE "/$/snapshots/{ds}/{name}" => "deleteSnapshot", "Delete a named snapshot"
            .see("named-snapshots-and-retention")
            .no_content("Deleted.");

        POST "/$/snapshots/{ds}/{name}/rebase" => "rebaseSnapshot", "Rebase a retained snapshot"
            .see("named-snapshots-and-retention")
            .accepted("The rebase task.", "Task")
            .errors(&[404, 409]);

        PUT "/$/snapshots/{ds}/{name}/text" => "rebuildSnapshotText", "Rebuild a named snapshot's full-text index"
            .see("named-snapshots-and-retention")
            .ok("The snapshot.", "NamedSnapshot")
            .errors(&[400, 408, 410, 501, 503, 507]);

        DELETE "/$/snapshots/{ds}/{name}/text" => "dropSnapshotText", "Drop a named snapshot's full-text index"
            .see("named-snapshots-and-retention")
            .no_content("The RDF snapshot is still pinned.")
            .errors(&[404]);

        GET "/$/history/{ds}" => "getHistory", "History retention status"
            .see("named-snapshots-and-retention")
            .ok("The status.", "HistoryStatus");

        PUT "/$/history/{ds}" => "setHistory", "Set the retention window"
            .see("named-snapshots-and-retention")
            .json_req("HistoryRequest")
            .ok("The status.", "HistoryStatus")
            .errors(&[400]);

        GET "/{ds}/diff" => "diff", "Diff two states"
            .doc("The net change between two readable states, as JSON, diff lines or RDF Patch.")
            .see("diffs-between-commits")
            .q_str("from", "A selector; by default the commit before `to`.")
            .q_str("to", "A selector; by default the head.")
            .q_str("graph", "A graph IRI or `default`.")
            .query("term", strings().max_items(1000), "Only the changes whose subject or object is this term, an N-Triples term or a bare IRI. Repeat the parameter for several, up to 1,000. Not for RDF Patch.")
            .q_bool("quads", "JSON: list the quads.")
            .q_enum("group", &["class"], "`class`: count the changes by the class of the subject, the predicate and the class or kind of the object, without the quads. Classes are read under the caller's view, at the `to` state for an added quad and at the `from` state for a removed one. JSON only, and not with `quads=true`.")
            .q_int("limit", "The most quads listed, or with `group=class` the most groups, from 1 to 5,000 (default 5,000).")
            .q_str("fromBranch", "A diff across branches: the branch `from` is read on, its head by default.")
            .q_str("toBranch", "A diff across branches: the branch `to` is read on.")
            .param("format")
            .resp("200", "The diff.", Some(props! {
                "application/json": props! { "schema": sref("Diff") },
                "text/x-sparkles-diff": text(),
                "application/rdf-patch": text(),
                "application/rdf-patch+thrift": binary(),
            }))
            .resp("304", "Not modified.", None)
            .errors(&[400, 410, 507]);

        POST "/{ds}/sparql/diff" => "sparqlDiff", "Diff a query between two states"
            .doc("Runs one SELECT query at two states and returns the rows only one of them has, as bags of their terms. The server keeps a hash for each row of the earlier result and no row, then reads the later result against them and the earlier query once more to list up to `limit` differing rows of each side. The request counts twice against the `query` rate limit. A query that returns different rows when it runs again is refused with `409`.")
            .see("comparing-a-query-between-two-states")
            .q_str("from", "A selector of the earlier state.")
            .q_str("to", "A selector of the later state; the head by default.")
            .query("limit", int_range(1, 10000).default_val(100), "The most differing rows listed for each side.")
            .params(&["branch", "reasoning"])
            .body(true, "The SELECT query.", media_content([
                ("application/sparql-query", string()),
                ("application/x-www-form-urlencoded", obj_schema! { *"query": string() }),
                ("application/json", obj_schema! { *"query": string(), "from": string(), "to": string(), "limit": int() }),
            ]))
            .ok("The differing rows and the counts.", "SparqlDiff")
            .errors(&[400, 408, 409, 410, 507]);

        GET "/{ds}/changes" => "changes", "Change feed"
            .doc("The commits after `after`, oldest first, with their changes. `wait` long-polls, and `Accept: text/event-stream` streams the commits as server-sent events. With `graph` or `default` the feed has the commits that touch one graph and their changes there, and `next` still counts every commit of the dataset.")
            .see("change-feed")
            .q_str("after", "The commit to start after; the head by default.")
            .query("limit", int_range(1, 1000).default_val(100), "The most commits listed.")
            .query("wait", num().max(60), "Seconds to wait for a commit.")
            .q_str("graph", "Only the changes in this graph: a graph IRI, or `default`.")
            .q_bool("default", "Only the changes in the default graph.")
            .params(&["timeout", "format"])
            .hdr_str("Last-Event-ID", "Resume an event stream after this commit.")
            .resp_h("200", "The commits.", Some(props! {
                "application/json": props! { "schema": sref("ChangeFeed") },
                "application/rdf-patch": text(),
                "application/rdf-patch+thrift": binary(),
                "text/event-stream": text(),
            }), headers! {
                "Sparkles-Changes-Next": hdr("The commit to ask after next.", int()),
            })
            .errors(&[400, 408, 410, 507])
            .paginated("seq", &["after", "limit"], "next");

        GET "/{ds}/history" => "historyChanges", "History query"
            .doc("The recorded changes of a range of commits, read from the change log, which outlives compactions. Each change is an addition or a removal of a quad with its commit's number, time, kind, author and message. `subject`, `predicate` and `object` take N-Triples terms or bare IRIs and may repeat. With `periods=true` the answer lists in `periods` the ranges of commits during which each matching quad held, and no changes.")
            .see("history-queries")
            .q_str("subject", "A subject term; repeat for several.")
            .q_str("predicate", "A predicate IRI; repeat for several.")
            .q_str("object", "An object term; repeat for several.")
            .q_str("graph", "A graph IRI or `default`; repeat for several.")
            .q_str("from", "A selector of the first commit read; the first by default.")
            .q_str("to", "A selector of the last commit read; the head by default.")
            .q_enum("op", &["add", "remove"], "Only additions or only removals.")
            .query("order", string_enum(&["asc", "desc"]).default_val("asc"), "Oldest or newest commits first.")
            .query("limit", int1().default_val(1000), "The most changes or periods listed, at most `--max-rows`.")
            .q_bool("periods", "List the periods of the quads. Not with `op` or `order`.")
            .param("timeout")
            .ok("The changes, and the commits whose changes are not recorded.", "HistoryChanges")
            .errors(&[400, 408, 501, 507]);
    }}
}

pub(super) fn search(p: &mut Paths) {
    routes! { p, tag = "Search", see = "full-text-search" => {
        GET "/$/text/{ds}" => "getTextIndex", "Full-text index status"
            .ok("The status, or `{enabled: false}`.", "TextStatus");

        PUT "/$/text/{ds}" => "setTextIndex", "Enable or reconfigure the full-text index"
            .json_body_desc(false, "The configuration; empty for the defaults.", "TextConfig")
            .task()
            .errors(&[400]);

        DELETE "/$/text/{ds}" => "deleteTextIndex", "Disable and delete the full-text index"
            .no_content("Deleted.");

        POST "/$/text/{ds}/rebuild" => "rebuildTextIndex", "Rebuild the full-text index"
            .task()
            .errors(&[400, 409]);
    }}

    for (m, id) in [(GET, "textSearch"), (POST, "textSearchPost")] {
        p.add(
            op(m, "/{ds}/text", id, "Search", "Full-text search")
                .see("full-text-search")
                .q_req_str("q", "The query string.")
                .q_str("predicate", "Search these predicates (repeatable).")
                .q_str("lang", "A language tag.")
                .q_str("graph", "A named graph instead of the default graph.")
                .q_int("limit", "The most hits.")
                .q_bool("highlight", "Mark the matches.")
                .ok("The hits, best first.", "TextHits")
                .errors(&[400, 501]),
        );
    }

    routes! { p, tag = "Search" => {
        GET "/$/geo/{ds}" => "getGeoIndex", "Spatial index status"
            .see("geosparql")
            .ok("The status, or `{enabled: false}`.", "GeoStatus");

        PUT "/$/geo/{ds}" => "setGeoIndex", "Enable or reconfigure the spatial index"
            .see("geosparql")
            .json_body_desc(false, "The configuration; empty for the defaults.", "GeoConfig")
            .task()
            .errors(&[400, 409]);

        DELETE "/$/geo/{ds}" => "deleteGeoIndex", "Disable the spatial index"
            .see("geosparql")
            .no_content("Deleted.");

        POST "/$/geo/{ds}/rebuild" => "rebuildGeoIndex", "Rebuild the spatial index"
            .see("geosparql")
            .task()
            .errors(&[400, 409]);

        POST "/$/geo/convert" => "convertGeometries", "Convert geometry literals"
            .doc("Converts WKT and GeoJSON literals for the UI's maps. Reads no dataset.")
            .see("hulls-aggregates-jena-filter-functions-utm-and-conversion")
            .json_req("GeoConvertRequest")
            .ok("One result per literal.", "GeoConvertResult")
            .errors(&[400, 413]);

        GET "/{ds}/geo" => "geoFeatures", "Geometries in a box"
            .doc("The indexed geometries that meet a CRS84 box, as GeoJSON.")
            .see("geosparql")
            .q_req_str("bbox", "`minLon,minLat,maxLon,maxLat`")
            .q_str("graph", "A graph IRI.")
            .q_str("predicate", "A geometry predicate.")
            .q_int("limit", "The most features.")
            .query("tolerance", num(), "Simplification tolerance in degrees.")
            .resp("200", "A GeoJSON feature collection.", Some(media_content([("application/geo+json", any_obj())])))
            .errors(&[400]);

        GET "/$/vector/{ds}" => "getVectorIndexes", "Vector indexes of a dataset"
            .see("vector-indexes")
            .ok("The indexes and packed predicates.", "VectorStatus");

        GET "/$/vector/{ds}/{name}" => "getVectorIndex", "Get a vector index"
            .see("vector-indexes")
            .ok("The index.", "VectorIndexStatus");

        PUT "/$/vector/{ds}/{name}" => "putVectorIndex", "Create or replace a vector index"
            .see("vector-indexes")
            .json_req("VectorIndexConfig")
            .ok("Replaced.", "VectorIndexCreated")
            .created("Created.", "VectorIndexCreated")
            .errors(&[400, 409]);

        DELETE "/$/vector/{ds}/{name}" => "deleteVectorIndex", "Drop a vector index"
            .see("vector-indexes")
            .no_content("Dropped.");

        POST "/$/vector/{ds}/{name}/rebuild" => "rebuildVectorIndex", "Rebuild a vector index"
            .see("vector-indexes")
            .task();

        POST "/$/vector/{ds}/{name}/reembed" => "reembedVectorIndex", "Embed an index's texts again"
            .doc("Embeds every selected text of the index again, for example after the model behind a name changed.")
            .see("embeddings-on-write")
            .accepted("The index's status.", "VectorIndexStatus")
            .errors(&[400, 409]);

        POST "/$/vector/{ds}/{name}/recall" => "measureVectorRecall", "Measure a vector index's recall"
            .see("vector-indexes")
            .query("samples", int().default_val(100), "Stored vectors used as queries.")
            .query("k", int().default_val(10), "Neighbours per query.")
            .q_int("ef", "The HNSW search width.")
            .ok("Recall@k against the exact search.", "RecallReport");
    }}
}

pub(super) fn settings(p: &mut Paths) {
    for (route, tag, noun, id, status, body, anchor) in [
        (
            "/$/validation/{ds}",
            "Validation",
            "write-time validation",
            "WriteValidation",
            "ValidationStatus",
            "ValidationConfigRequest",
            "write-time-validation",
        ),
        (
            "/$/rdfs/{ds}",
            "Reasoning",
            "RDFS-on-read setting",
            "Rdfs",
            "RdfsStatus",
            "RdfsRequest",
            "rdfs-on-read",
        ),
        (
            "/$/service-cache/{ds}",
            "SPARQL",
            "SERVICE cache setting",
            "ServiceCache",
            "ServiceCacheStatus",
            "ServiceCacheSetting",
            "service-cache",
        ),
        (
            "/$/describe/{ds}",
            "SPARQL",
            "DESCRIBE setting",
            "Describe",
            "DescribeStatus",
            "DescribeSetting",
            "describe",
        ),
        (
            "/$/aggregate-errors/{ds}",
            "SPARQL",
            "reading of errors in aggregates",
            "AggregateErrors",
            "AggregateErrorsStatus",
            "AggregateErrorsSetting",
            "aggregate-errors",
        ),
        (
            "/$/quota/{ds}",
            "Datasets",
            "storage quota",
            "Quota",
            "DatasetQuota",
            "QuotaRequest",
            "storage-quotas",
        ),
        (
            "/$/compaction/{ds}",
            "Datasets",
            "automatic compaction settings",
            "Compaction",
            "CompactionStatus",
            "CompactionPolicy",
            "automatic-compaction",
        ),
    ] {
        setting(p, route, tag, noun, id, status, body, anchor);
    }
    p.add(
        op(GET, "/$/tiering/{ds}", "getTiering", "Datasets", "Get the segment tier status")
            .doc("What the server has moved to the segment tier of the dataset's current generation and what it still can, from local files alone. The state of the shared cache is in the answer to a server admin only.")
            .see("segment-tier")
            .param("branch")
            .ok("The segment tier status.", "TieringStatus")
            .errors(&[400, 403, 404]),
    );
    let language = |o: crate::Op| {
        o.q_enum(
            "language",
            &["shacl", "shex"],
            "The guard of combined validation. SHACL by default.",
        )
    };
    let form = media_content([(
        "application/x-www-form-urlencoded",
        text()["schema"].clone(),
    )]);
    p.add(
        language(op(GET, "/$/validation/{ds}/timeline", "getValidationTimeline", "Validation", "Read the validation record"))
            .doc("The results that each validated commit introduced and resolved, with the counts after it. A range with more entries than `limit` returns the latest ones and `more: true`. Commits that bypassed validation, and those whose results were not recorded, are gaps. A caller whose access covers part of the dataset gets `403`.")
            .see("data-quality-history")
            .param("branch")
            .q_str("from", "The first commit, as a number or an `at` selector.")
            .q_str("to", "The last commit, as a number or an `at` selector.")
            .query("limit", int_range(1, 10000).default_val(500), "The most entries. At most 1,000 with `keys=true`.")
            .q_bool("keys", "List the introduced and resolved results of each entry.")
            .param("timeout")
            .ok("The record.", "ValidationTimeline")
            .errors(&[400, 403, 404, 408, 507]),
    );
    let results = |method: Method, id: &str| {
        language(op(method, "/$/validation/{ds}/results", id, "Validation", "Read the recorded results of a commit"))
            .doc("The results of a recorded commit by shape, component and path, and the commits that introduced them, without validating. `focus` or one group's `shape`, `component` and `path` list the results themselves. `POST` takes the same parameters as a form. A commit that the record does not have answers `404` with the code `not-recorded`.")
            .see("data-quality-history")
            .params(&["branch", "at"])
            .query("focus", strings().max_items(1000), "List the results of these focus nodes. Each is an IRI, a prefixed name, a blank node label or a literal, and the parameter may repeat up to 1,000 times.")
            .q_str("shape", "List the results of this shape.")
            .q_str("component", "List the results of this constraint component or ShEx failure kind.")
            .q_str("path", "List the results of this path. Empty for the results without one.")
            .query("limit", int_range(1, 10000), "The most results listed: 100 for a group and 10,000 for focus nodes by default.")
            .param("timeout")
            .ok("The results.", "ValidationResults")
            .errors(&[400, 403, 404, 408, 507])
    };
    p.add(results(GET, "getValidationResults"));
    p.add(results(POST, "queryValidationResults").body(false, "The parameters as a form.", form));
    routes! { p, tag = "Validation", see = "data-quality-history" => {
        POST "/$/validation/{ds}/backfill" => "backfillValidation", "Validate the commits before the record"
            .doc("Validates readable commits before the first recorded one with the current configuration, in a task that can be cancelled, and adds them to the record. Needs admin on the dataset. Nothing to validate answers `409` with the code `nothing-to-backfill`.")
            .json_body_desc(false, "The commits; empty for all of them.", "BackfillRequest")
            .param("branch")
            .task()
            .errors(&[400, 403, 404, 409, 507]);

        POST "/$/validation/{ds}/introduced" => "findIntroducingCommits", "Find the commits that introduced results"
            .doc("Answers from the record, and searches the readable commits before it for older results by validating their focus nodes. A search that needs more than 10 validations continues as a task whose `detail` is the answer. The keys are those of the timeline and the results.")
            .json_req("IntroducedRequest")
            .param("branch")
            .param("timeout")
            .ok("The introducing commits.", "IntroducedResults")
            .task()
            .errors(&[400, 403, 404, 408, 409, 507]);
    }}
}

pub(super) fn format_and_mcp(p: &mut Paths) {
    let options = [
        "lineWidth",
        "indentWidth",
        "typeShorthand",
        "compactIris",
        "quoteStyle",
        "operatorPosition",
        "alignValues",
        "prunePrefixes",
        "directiveStyle",
        "turtleLayout",
        "sort",
    ];
    let mut o = op(POST, "/$/format", "format", "Formatting", "Format SPARQL or RDF")
        .doc("Formats a SPARQL query or update, or a Turtle, TriG, N-Triples, N-Quads, JSON-LD or SHACL Compact Syntax (SHACLC) document. A JSON body gets a `FormatResult`. A raw body is answered with the formatted text in the same media type. `--format-endpoint` may limit or turn off the route.")
        .see("formatting")
        .query("language", sref("FormatLanguage"), "The language of a raw body when its media type does not say.");
    for name in options {
        o = o.q_str(name, "A formatter option; see `FormatOptions`.");
    }
    let raw = [
        "application/sparql-query",
        "application/sparql-update",
        "text/turtle",
        "application/trig",
        "application/n-triples",
        "application/n-quads",
        "application/ld+json",
        "text/shaclc",
        "text/plain",
    ];
    let mut body = Map::new();
    body.insert(
        "application/json".into(),
        props! { "schema": sref("FormatRequest") },
    );
    let mut answer = Map::new();
    answer.insert(
        "application/json".into(),
        props! { "schema": sref("FormatResult") },
    );
    for m in raw {
        body.insert(m.into(), text());
        answer.insert(m.into(), text());
    }

    routes! { p, tag = "Search", see = "embedding-map" => {
        POST "/$/vector/{ds}/{name}/projection" => "computeVectorProjection", "Compute a projection of a vector index"
            .doc("Computes a two-dimensional projection of the index's entities at the head and keeps it for `GET`. `pca` projects every vector on the two leading principal components of a sample, and an entity with several vectors sits at the mean of their projections. It runs in the request for an index of up to 1,000,000 vectors and as a task above that. `neighbours` lays out the index's HNSW neighbour graph from the PCA positions and always runs as a task. The server keeps four projections, 1 GiB in all, charged to the query memory pool, and refuses one it cannot hold with `507`. A persistent dataset also writes its projections beside the index, so that a restart does not compute them again. A caller whose access covers part of the dataset gets a `pca` projection of the vectors it may query, computed from those alone in the request, and `403` for `neighbours`.")
            .param("branch")
            .query("method", string_enum(&["pca", "neighbours"]).default_val("pca"), "How the vectors are placed.")
            .param("timeout")
            .json_inline_body(false, "The sample, seed and layout steps.", closed_schema! {
                "sample": int_range(1, 100000) => "Vectors the PCA learns from.",
                "seed": int0() => "The seed of the first directions, the sampling priorities and the layout.",
                "iterations": int_range(1, 1000) => "Steps of the neighbour layout.",
            })
            .ok_inline("The projection, without its points.", projection_summary())
            .task()
            .errors(&[400, 403, 404, 408, 503, 507]);

        GET "/$/vector/{ds}/{name}/projection" => "getVectorProjection", "Read a kept projection of a vector index"
            .doc("Returns the kept projection's method, commit, bounds, a density grid of 256 by 256 cells, its classes, and up to 50,000 points as `{entity, x, y, class?, colour?}`. `bbox` returns the points inside a region and its density, at most `limit`, those of lowest sampling priority when there are more, so zooming in keeps the points already shown. `colour` names a predicate whose first value per point is returned as an index into `colour.values`. `Accept: application/x-sparkles-points` returns the binary points format of the embedding map guide. A projection read at an older commit than the head has `stale: true`. A projection of a caller limited to part of the dataset is answered only at the commit it read.")
            .param("branch")
            .q_enum("method", &["pca", "neighbours"], "The projection's method. The most recent of any method when absent.")
            .q_str("bbox", "`minX,minY,maxX,maxY`.")
            .query("limit", int_range(0, 50000).default_val(50000), "The most points to return.")
            .q_str("colour", "A predicate IRI whose values colour the points.")
            .resp("200", "The projection and its points.", Some(media_content([
                ("application/json", obj_schema! {
                    *"index": string(),
                    *"method": string(),
                    *"commit": int(),
                    "generation": string(),
                    *"stale": boolean() => "The head has moved since the projection was computed.",
                    "vectors": int(),
                    "dimension": int(),
                    *"entities": int() => "Points in the whole projection.",
                    *"bounds": array(num()) => "`[minX, minY, maxX, maxY]`.",
                    "explained": array(num()) => "The share of the sample's variance on each component.",
                    "builtMs": num(),
                    "bytes": int(),
                    *"region": any_obj() => "`{bbox, total, shown, sampled}`: the points inside the region and how many are returned.",
                    *"density": any_obj() => "`{size, bbox, max, counts}`, where `counts` is base64 of little-endian `Uint32` cell counts, row by row from the minimum y.",
                    *"classes": array(any_obj().desc("`{iri, count}`.")),
                    "colour": any_obj() => "`{predicate, values}`, where `values` holds `{value, count}` with a term in the SPARQL JSON results form.",
                    *"points": array(any_obj().desc("`{entity, x, y, class?, colour?}`, where `class` and `colour` index `classes` and `colour.values`.")),
                }),
                ("application/x-sparkles-points", string().format("binary")),
            ])))
            .errors(&[400, 403, 404, 408, 503, 507]);

        GET "/$/vector-projections/{ds}" => "listVectorProjections", "List the vector indexes a caller can project"
            .doc("Returns the vector indexes whose projection the caller may read, with the methods open to it, where `neighbours` needs an index with an HNSW graph. `limited` is true for a caller whose access covers part of the dataset. The list then names only the indexes that hold a vector the caller may read, and `methods` is `pca` alone.")
            .param("branch")
            .ok_inline("The indexes.", obj_schema! {
                *"limited": boolean() => "Whether the caller's access covers part of the dataset.",
                *"indexes": array(obj_schema! {
                    *"name": string(),
                    *"predicate": string(),
                    *"dimension": int(),
                    *"metric": string_enum(&["cosine", "dot", "euclidean"]),
                    *"methods": array(string_enum(&["pca", "neighbours"])),
                }),
            })
            .errors(&[400, 403, 404, 408, 503, 507]);
    }}

    p.add(
        o.q_str(
            "prefixGroup",
            "One prefix group, comma-separated (repeatable).",
        )
        .body(
            true,
            "The text, as a JSON `FormatRequest` or a raw body.",
            J::Object(body),
        )
        .resp_h(
            "200",
            "The formatted text.",
            Some(J::Object(answer)),
            headers! {
                "Sparkles-Format-Changed": hdr("Raw bodies: whether the text changed.", boolean()),
            },
        )
        .errors(&[400, 408, 413, 415, 422]),
    );
    p.add(
        op(POST, "/$/lint", "lint", "Formatting", "Lint SPARQL or RDF")
            .doc("Lints a SPARQL query or update, or a Turtle, TriG, N-Triples, N-Quads, JSON-LD or SHACLC document, with the rules of `sparkles lint`. The SPARQL in `sh:select`, `sh:ask`, `sh:construct` and `sh:update` literals is linted too. A syntax error is one of the findings, so the answer is `200` either way. `--format-endpoint` may limit or turn off the route.")
            .see("linting")
            .json_inline_body(true, "A `LintRequest`: the text, its language, the rule levels and whether to apply the safe fixes.", any_obj().extra("required", J::Array(vec!["text".into()])))
            .ok_obj("A `LintResult`: the findings, and with `fix` the fixed text.")
            .errors(&[400, 413, 415]),
    );
    let mcp = |m: Method, id: &str, summary: &str, d: &str| {
        op(m, "/mcp", id, "MCP", summary)
            .doc(d)
            .see("http-endpoint-mcp")
            .hdr_str("MCP-Protocol-Version", "The protocol revision.")
            .hdr_str("Mcp-Session-Id", "The session of a legacy client.")
            .errors(&[400, 413])
    };
    p.add(
        mcp(POST, "mcpPost", "Send an MCP message", "One JSON-RPC message of the Model Context Protocol's Streamable HTTP transport. `404` unless the server runs with `--mcp`. With an `[oidc]` provider the endpoint is an OAuth protected resource. A `401` then names the protected-resource metadata in `WWW-Authenticate`, and a `403` with `error=\"insufficient_scope\"` names the scope an access token lacks for this message.")
            .hdr_str("Mcp-Method", "The JSON-RPC method (stateless requests).")
            .hdr_str("Mcp-Name", "The tool, resource or prompt name, or the task id (stateless requests).")
            .json_inline_body(true, "A JSON-RPC message.", any_obj())
            .resp("200", "The JSON-RPC response, or an SSE stream for `subscriptions/listen` and the requests of a legacy session.", Some(media_content([
                ("application/json", any_obj()),
                ("text/event-stream", string()),
            ])))
            .resp("202", "A notification or response was accepted.", None),
    );
    p.add(
        mcp(
            GET,
            "mcpStream",
            "Open a session's event stream",
            "The server-to-client stream of a legacy session.",
        )
        .resp(
            "200",
            "The stream.",
            Some(media_content([("text/event-stream", string())])),
        ),
    );
    p.add(
        mcp(
            DELETE,
            "mcpEndSession",
            "End an MCP session",
            "Ends a legacy session.",
        )
        .resp("202", "Ended.", None),
    );
}

pub(super) fn backups(p: &mut Paths) {
    routes! { p, tag = "Backup repositories", see = "backup-routes" => {
        GET "/$/repositories" => "listRepositories", "List backup repositories"
            .doc("A `server-admin` sees every repository, a caller with `admin` on a dataset sees names and types, others get an empty list.")
            .ok("The repositories.", "RepositoryList");

        POST "/$/repositories" => "createRepository", "Register a backup repository"
            .q_bool("verify", "`false` skips the connection test.")
            .json_req("RegisterRepositoryRequest")
            .created("Registered.", "Repository")
            .errors(&[400, 409]);

        GET "/$/repositories/{repo}" => "getRepository", "Get a backup repository"
            .ok("The repository.", "Repository");

        PUT "/$/repositories/{repo}" => "updateRepository", "Change a backup repository"
            .json_req("RepositoryConfig")
            .ok("The repository.", "Repository")
            .errors(&[400, 409]);

        DELETE "/$/repositories/{repo}" => "deleteRepository", "Unregister a backup repository"
            .doc("Its contents stay.")
            .no_content("Unregistered.")
            .errors(&[409]);

        POST "/$/repositories/{repo}/test" => "testRepository", "Test a repository's connection"
            .ok("The report.", "TestReport");

        GET "/$/repositories/{repo}/protected/{backup}" => "exportProtectedVersions", "Export protected S3 versions"
            .doc("Save the inventory outside the repository while the current backup is trusted. Export reserves room for a compact restore request within the admin body limit and 16 MiB.")
            .ok("The external Object Lock inventory.", "ProtectedVersions")
            .errors(&[400, 413, 422]);

        POST "/$/repositories/{repo}/protected/{backup}/check" => "checkProtectedVersions", "Check an external Object Lock inventory"
            .doc("Verify the pinned manifest and retention metadata and list keys hidden by other versions or delete markers. The JSON body is limited to 16 MiB and the server admin body limit.")
            .json_req("ProtectedVersions")
            .ok("Current keys that differ from the inventory.", "ProtectedVisibility")
            .errors(&[400, 413, 415, 422]);

        POST "/$/repositories/{repo}/protected/{backup}/restore" => "restoreProtectedVersions", "Recover a dataset from protected S3 versions"
            .doc("Restore to a new dataset with a fresh identity and a full check. The JSON body is limited to 16 MiB and the server admin body limit.")
            .json_req("ProtectedRestoreRequest")
            .task()
            .errors(&[400, 409, 413, 415, 422]);

        POST "/$/repositories/{repo}/verify" => "verifyRepository", "Verify every backup of a repository"
            .json_opt("VerifyRequest")
            .task()
            .errors(&[400, 409]);

        GET "/$/repositories/{repo}/backups" => "listRepositoryBackups", "List a repository's backups"
            .doc("Newest first.")
            .q_str("dataset", "Only this dataset's.")
            .q_str("datasetId", "Only this dataset id's.")
            .q_str("policy", "Only this policy's.")
            .query("limit", int_range(1, 1000).default_val(100), "The page size.")
            .q_str("before", "The `next` of the previous page.")
            .ok("One page of backups.", "BackupList")
            .paginated("time", &["limit", "before"], "next");

        POST "/$/repositories/{repo}/backups" => "createBackupRun", "Back up multiple datasets in one run"
            .doc("Each dataset records its own commit. One manifest publishes the entire run. The completed task reports a BackupSummary.")
            .json_req("BackupRunRequest")
            .task()
            .errors(&[400, 409]);

        POST "/$/repositories/{repo}/copy" => "copyRepository", "Copy verified backups to another repository"
            .doc("Each complete backup is published separately. The task reports copied names, existing names and upload totals.")
            .json_req("RepositoryCopyRequest")
            .task()
            .errors(&[400, 409]);

        POST "/$/repositories/{repo}/gc" => "collectRepository", "Delete unreferenced blobs"
            .json_opt("GcRequest")
            .task()
            .errors(&[409]);

        GET "/$/repositories/{repo}/locks" => "listRepositoryLocks", "List a repository's locks"
            .see("locks-and-garbage-collection")
            .ok("The locks.", "LockList");

        DELETE "/$/repositories/{repo}/locks/{id}" => "breakRepositoryLock", "Break a lock"
            .see("locks-and-garbage-collection")
            .no_content("Broken.")
            .errors(&[409]);
    }}

    routes! { p, tag = "Backups", see = "backup-routes" => {
        POST "/$/server/backups" => "createServerBackup", "Back up server settings and selected datasets"
            .doc("The run includes the catalog and sealed secrets. Sessions and the sealing key are excluded. Restore the run offline into an empty data directory.")
            .json_req("ServerBackupRequest")
            .task()
            .errors(&[400, 409]);

        GET "/api/v1/datasets/{ds}/backups" => "listDatasetBackups", "List a dataset's backups"
            .doc("In every repository, or in `repository` only, newest first.")
            .param("branch")
            .q_str("repository", "One repository.")
            .ok("The backups.", "BackupList");

        POST "/api/v1/datasets/{ds}/backups" => "createBackup", "Back up a dataset"
            .doc("A JSON body captures the selected branch as a standalone dataset in a repository. Branch restores use a fresh identity. The licence policy can refuse the backup with `403 license-policy-refused`.")
            .param("branch")
            .json_req("BackupRequest")
            .errors(&[400, 409])
            .pipe(license_task);

        GET "/api/v1/datasets/{ds}/backups/{repo}/{backup}" => "getBackup", "Get a backup"
            .param("branch")
            .ok("The backup.", "Backup");

        DELETE "/api/v1/datasets/{ds}/backups/{repo}/{backup}" => "deleteBackup", "Delete a backup"
            .doc("Deletes the manifest. Its blobs go at the next GC.")
            .param("branch")
            .no_content("Deleted.")
            .errors(&[409]);

        POST "/api/v1/datasets/{ds}/backups/{repo}/{backup}/restore" => "restoreBackup", "Restore a backup"
            .doc("Needs `admin` on the target too. Whole runs require an offline restore. A write-only repository without a configured recovery identity answers `403 read-capability-required`.")
            .param("branch")
            .see("restore")
            .json_req("RestoreRequest")
            .task()
            .errors(&[400, 409]);

        POST "/api/v1/datasets/{ds}/backups/{repo}/{backup}/verify" => "verifyBackup", "Verify a backup"
            .param("branch")
            .json_opt("VerifyRequest")
            .task();
    }}

    routes! { p, tag = "Backup policies", see = "lifecycle-policies" => {
        GET "/$/backup-policies" => "listPolicies", "List backup policies"
            .ok("The policies.", "PolicyList");

        POST "/$/backup-policies" => "createPolicy", "Create a backup policy"
            .json_req("PolicyConfig")
            .created("Created.", "Policy")
            .errors(&[400, 409]);

        POST "/$/backup-policies/preview" => "previewSchedule", "Preview a schedule"
            .see("backup-routes")
            .json_req("SchedulePreviewRequest")
            .ok("The next runs.", "SchedulePreview")
            .errors(&[400]);

        GET "/$/backup-policies/{policy}" => "getPolicy", "Get a backup policy"
            .ok("The policy.", "Policy");

        PUT "/$/backup-policies/{policy}" => "updatePolicy", "Change a backup policy"
            .json_req("PolicyConfig")
            .ok("The policy.", "Policy")
            .errors(&[400, 409]);

        DELETE "/$/backup-policies/{policy}" => "deletePolicy", "Delete a backup policy"
            .no_content("Deleted.")
            .errors(&[409]);

        POST "/$/backup-policies/{policy}/run" => "runPolicy", "Run a backup policy now"
            .see("backup-routes")
            .task()
            .errors(&[409]);

        POST "/$/backup-policies/{policy}/retention" => "applyRetention", "Apply a policy's retention now"
            .see("backup-routes")
            .q_bool("dryRun", "Delete nothing.")
            .ok("What was deleted and kept.", "RetentionResult");

        GET "/$/backup-policies/{policy}/runs" => "listPolicyRuns", "List a policy's runs"
            .see("backup-routes")
            .query("limit", int_range(1, 1000).default_val(50), "The most runs.")
            .ok("The runs, newest first.", "PolicyRuns");
    }}
}

pub(super) fn auth(p: &mut Paths) {
    routes! { p, tag = "Authentication", see = "web-ui-sign-in-and-sessions" => {
        GET "/$/auth/config" => "authConfig", "How to sign in"
            .doc("The sign-in methods of the UI and the CLI, or `{enabled: false}`.")
            .see("whoami")
            .ok("The configuration.", "AuthConfig");

        POST "/$/auth/login" => "login", "Sign in to the web UI"
            .doc("Sets the session cookie. A token login needs `session.token_login`.")
            .json_req("LoginRequest")
            .resp_h("204", "Signed in.", None, headers! { "Set-Cookie" => "The session cookie." })
            .errors(&[400, 401, 403, 429, 503]);

        POST "/$/auth/logout" => "logout", "Sign out"
            .doc("Ends the session. `redirect` is the provider's or proxy's logout URL, if any.")
            .ok("Signed out.", "Logout");

        GET "/$/auth/oidc/login" => "oidcLogin", "Start an OIDC sign-in"
            .doc("Redirects to the identity provider (authorization code flow with PKCE).")
            .q_str("return_to", "The UI path to return to.")
            .resp("302", "To the provider.", None);

        GET "/$/auth/oidc/callback" => "oidcCallback", "The OIDC redirect URI"
            .doc("Redeems the code, checks the ID token and admission, and redirects to `return_to` with a session cookie.")
            .q_str("code", "The authorization code.")
            .q_str("state", "The login's state.")
            .resp("303", "Signed in, or to the login page with an error.", None);

        POST "/$/auth/oidc/backchannel-logout" => "oidcBackchannelLogout", "OIDC back-channel logout"
            .doc("OpenID Connect Back-Channel Logout 1.0: the provider ends sessions by `sid` or `sub`.")
            .body(true, "The logout token.", media_content([
                ("application/x-www-form-urlencoded", obj_schema! { *"logout_token": string() }),
            ]))
            .resp("200", "Done.", None)
            .json("400", "An invalid token.", "OAuthError");

        GET "/$/auth/oidc/frontchannel-logout" => "oidcFrontchannelLogout", "OIDC front-channel logout"
            .doc("OpenID Connect Front-Channel Logout 1.0: a page of the provider embeds this address in a frame, which ends the session with that `sid`. An unknown `sid` gets the same answer.")
            .q_req_str("iss", "The provider's issuer.")
            .q_req_str("sid", "The provider's session id.")
            .resp("200", "An empty page.", None)
            .json("400", "A missing parameter.", "OAuthError");
    }}

    routes! { p, tag = "Tokens", see = "api-tokens" => {
        GET "/$/auth/tokens" => "listTokens", "List API tokens"
            .doc("The caller's own tokens. `all=true` (server-admin) adds everyone's and the static ones.")
            .q_bool("all", "Everyone's tokens.")
            .ok("The tokens.", "TokenList");

        POST "/$/auth/tokens" => "createToken", "Mint an API token"
            .doc("By default a token gets all of the minter's access and the default lifetime. The secret appears only in this response.")
            .json_opt("TokenRequest")
            .created("Minted.", "TokenCreated")
            .errors(&[400, 409, 503]);

        DELETE "/$/auth/tokens" => "revokeOwnerTokens", "Revoke every token of an owner"
            .q_req_str("owner", "The owner, such as `oidc:alice@example.org`.")
            .ok("How many were revoked.", "Revoked");

        DELETE "/$/auth/tokens/{id}" => "revokeToken", "Revoke a token"
            .doc("`self` names the token in use. Tokens minted by it die with it.")
            .no_content("Revoked.");
    }}

    routes! { p, tag = "Authentication", see = "cli-logins" => {
        POST "/$/auth/device" => "deviceAuthorization", "Start a device login"
            .doc("RFC 8628 device authorization for `sparkles auth login --device`.")
            .ok("The codes.", "DeviceAuthorization")
            .errors(&[429, 503]);

        GET "/$/auth/device/{user_code}" => "getDeviceLogin", "Look up a device login"
            .ok_obj("The pending login.")
            .errors(&[429]);

        POST "/$/auth/device/{user_code}/approve" => "approveDeviceLogin", "Approve a device login"
            .doc("Mints the CLI's token. The body may narrow its scope, as for `POST /api/v1/auth/tokens`.")
            .json_opt("TokenRequest")
            .ok_inline("Approved.", obj_schema! { "approved": const_val(true), "tokenId": string() })
            .errors(&[400, 429]);

        POST "/$/auth/device/{user_code}/deny" => "denyDeviceLogin", "Deny a device login"
            .ok_inline("Denied.", obj_schema! { "denied": const_val(true) })
            .errors(&[429]);

        POST "/$/auth/cli/authorize" => "authorizeCli", "Approve a browser CLI login"
            .doc("Mints the CLI's token and issues the one-time code the browser hands to the CLI's loopback listener. The body may narrow the token's scope, as for `POST /api/v1/auth/tokens`.")
            .json_inline_body(true, "The CLI's listener and PKCE challenge.", all_of([
                sref("TokenRequest"),
                obj_schema! {
                    *"port": int_range(1024, 65535),
                    *"state": string().max_len(256),
                    *"code_challenge": string() => "The S256 challenge, 43 base64url characters.",
                    "label": string(),
                    "hostname": string(),
                },
            ]))
            .ok_inline("Where to send the browser.", obj_schema! { "redirect": string() })
            .errors(&[400]);

        POST "/$/auth/token" => "tokenGrant", "Redeem a CLI login"
            .doc("The token endpoint of the CLI logins: a device code grant or an authorization code grant with PKCE.")
            .body(true, "The grant.", media_content([
                ("application/x-www-form-urlencoded", sref("TokenGrant")),
                ("application/json", sref("TokenGrant")),
            ]))
            .ok("The token.", "TokenGrantResponse")
            .json("400", "Pending, slowed down, denied, expired or invalid.", "OAuthError")
            .errors(&[429]);
    }}
}

/// The facts of a projection, as `POST /api/v1/datasets/{ds}/indexes/vector/{name}/projection` answers them.
fn projection_summary() -> J {
    obj_schema! {
        *"index": string(),
        *"method": string_enum(&["pca", "neighbours"]),
        *"commit": int(),
        "generation": string(),
        *"stale": boolean(),
        "vectors": int(),
        "dimension": int(),
        *"entities": int(),
        *"bounds": array(num()),
        "explained": array(num()),
        "builtMs": num(),
        "bytes": int(),
    }
}

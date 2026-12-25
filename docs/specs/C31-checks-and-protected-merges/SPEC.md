# C31: Checks and protected merges

> **Status:** implemented in part. Gate suites and required checks are available.
>
> **Roadmap:** [item 459](../../ROADMAP-DETAILS.md#tier-3-big-bets) holds this work. Each candidate phase below gets
> its own numbered roadmap item when it is ready to start, and the items already numbered
> are named in their phase.

The design covers gate suites of SHACL, ShEx, lint, reasoning and quality checks defined in RDF, required checks on protected branches, breaking-change analysis, change-request workflows and comments.

## Problem and goal

Before gate suites, protected branches accepted merges that passed only the
write guard. A vocabulary release can break the datasets that depend on it without warning,
and review on branches has no states, required reviewers or comments.

The goal is continuous integration for knowledge graphs inside the server.

## Scope

A gate suite is an RDF description of checks with severities. A protected branch can
require a suite to pass on the merge candidate's dry-run state, with an authorized
override recorded otherwise. Check results are kept per commit.

## Candidate phases

**Ontology quality report pack.** Ship SPARQL and SHACL checks for the ROBOT report set, OOPS! pitfalls, qSKOS and SKOS integrity, OBO principles and FOOPS! FAIR checks with ERROR, WARN and INFO levels, a report UI and sparkles ontology report, usable as a guard and a release gate. The checks are cheap and declarative. It depends on item 31.

**Gate suites.** Item 1136 delivered SHACL, ShEx, reasoning diagnostics and stored-query checks with severities. The [Outcome](#outcome) gives the contract. Item 1138 adds lint. Broader quality checks and semantic change checks remain planned.

**Required checks on protected branches.** Item 1136 delivered required suites on the merge candidate, including failure and authorized override handling. The [Outcome](#outcome) describes it. Item 1139 adds general proposed merges.

**Breaking-change analysis for vocabularies.** Diff a vocabulary release against dependents' pinned usage, classify it as major, minor or patch, and block or warn. Shared vocabularies must not silently break datasets.

**Per-commit check records.** Store gate results per commit as F22 run records or U07 quality records with stale detection when inputs change. It keeps a history of quality for review and audit. It depends on items 31 and 340.

**Change-request workflow on branches.** Add workflow states (draft, review, approved, merged, rejected) on branches, required reviewers by role, per-change comments and an audit record, configurable as RDF and applied to every resource kind. TopBraid EDG workflows and VocBench validation work this way.

**Comments and discussions on resources.** Store threads as W3C Web Annotation RDF anchored to an IRI, axiom or diff line, with resolve state, mentions and C21 notifications, shown in Explore, forms and the review page. WebProtégé and EDG offer the same collaboration. It depends on item 21.

**Embedded gate runner for git CI.** Ship a CLI and GitHub Action that load a repository into an in-memory dataset, run the gate suite and emit JUnit or SARIF. It runs pull-request checks without a server.

**Role presets and a commenter permission.** Map viewer, commenter, editor and manager presets onto existing grants and add a commenter permission. WebProtégé and EDG expose roles rather than raw grants.

**Check status badges and history.** Show gate results on the commit graph and merge page and expose a status API for external CI. No status view exists.

## Dependencies

* The resource catalog of [C30](../C30-resource-catalog/README.md) supplies pinned
  imports and dependents for breaking-change analysis.
* Item 31 supplies the quality records, item 21 the forms where comments appear, and item
  340 the run manifests that check records adopt later.

## Acceptance gates

* A merge that fails a required check is refused unless an authorized override is
  recorded, and the refusal reports each failed check.
* Check results recorded for a commit are marked stale when the inputs they read change.

## Non-goals

* Hosted pull-request services. The embedded gate runner supplies checks to external
  CI instead.

## Design constraints

Phase 1 stores check results itself in a managed graph. It adopts item 340's run
manifests once those exist, without changing the recorded results.

## Provenance

This design derives from Sparkles' existing specs and code. Its phases also draw on the published papers, standards and public documentation of these sources: ROBOT report, OOPS!, qSKOS, OBO Dashboard, FOOPS!, ROBOT verify and report, ODK, GitHub checks, GitHub branch protection, TopBraid EDG workflows, LinkML schema diff, semantic versioning, TopBraid EDG, VocBench, PoolParty, WebProtégé, ROBOT in CI, WebProtégé sharing and EDG roles. No code from another project is copied.

## Outcome

The Python, Node.js and JVM gate handles manage required suites and read run history. MCP checks target administrator access for overrides. An override pins both branch IDs and both heads.

The web UI has a release board at `/ui/datasets/NAME/releases`. It groups the stored answers
by the suite whose `chk:QueryCheck` pins them and shows the preview's verdict, the rows
that differ between the two heads and the vocabulary lock proposals of the source. It
compares answers only for a fast-forward, where the source head holds the candidate's
asserted data except the run records in `urn:x-sparkles:checks:runs`, which a merge leaves on
their own branch. When that graph differs between the heads or cannot be compared, the board
states its result as a difference of the branch heads. A pinned answer is read only after the
catalog's definition matches `chk:storedQueryDigest`.
[Item 1767](../../ROADMAP-DETAILS.md#tier-3-big-bets) covers named audiences and answers read from the merged candidate.

Items 1236 and 1238 extend checked planning admission to the outer group that
collects simple GRAPH patterns and to OPTIONAL joins. The source allowance
covers the plan during construction, including the projection of a negated
property set and the join's metadata and child storage.

Item 1136 delivered gate suites and required checks. Item 627 delivered the
separate [governed vocabulary workflow](../U12-ontology-workbench/SPEC.md#outcome).
Items 1138 and 1139 cover lint and general proposed merges. Item 1730
delivered the shared conservativity check. [Item 459](../../ROADMAP-DETAILS.md#tier-3-big-bets) indexes remaining phases.

A suite is stored in the named graph whose name is its IRI, and a protected branch pins
each suite it requires at its revision in `branches.json`. A table that requires suites needs
at least format 4, so an older build refuses the dataset instead of merging without the
checks. Requiring suites needs a protected branch, and a branch keeps its protection while
it requires them. The requirement is read from the branch table by the target's id on
every merge, so a store opened without the gate refuses with
`gate-missing` rather than merging unchecked. `sparkles::write_guard::install`, which
every surface calls when it opens a dataset, installs the gate.

The gate reads each suite and its shapes graphs from the state the merge starts from and
runs them on the candidate after the merge's changes are applied and before the commit,
under the target's writer lock, so the verdict describes the commit that lands. The
write guard's `bypass_validation` does not reach the gate. A suite that is missing,
invalid or no longer at its pinned revision fails and cannot be overridden. An
administrator's override is bound to both expected heads and must name every blocking
check, and the HTTP route records the caller's authenticated name. A check that timed out
or could not run leaves its suite unjudged, so no override covers it. Accepted overrides
are audited as `gate_override` on the request and the task path alike, and refused ones
as `gate_override_refused` with the refusal's code. The gate always runs with a deadline,
since it holds the target's writer lock. A request brings its own, and a merge task gets
the gate's default of 5 minutes, with 60 seconds for each check. The checks poll the
task's cancel flag as their queries and validators run, so cancelling a merge task stops
the running check. A replay into a gated
branch is refused, since the gate judges one merge commit, and
[item 1377](../../ROADMAP-DETAILS.md#tier-3-big-bets) covers gated replays.

The requirement pins each suite's revision together with the digest of each shapes graph
it reads, and `PUT /$/gate` computes them from the branch's head under the branch's
writer lock. A merge reads the requirement under the same lock, so a change of the
requirement and a merge publication never interleave, and a replay checks it again at
each replayed commit. A merge that changes a pinned shapes graph is judged by the old
shapes, and later merges are refused with `suite-input-changed` until an administrator
requires the suite again, so an ordinary merge cannot change the rules that later merges
meet. An override must name the source and target branch identities as well as their
heads, so a branch deleted and made again under its name cannot reuse one. The gate's
checks run under finite budgets, the server's query limits and memory pool lowered to
the gate's own defaults, and a blocking check past a budget leaves its suite unjudged.
An advisory check's error is reported without changing the verdict, and a check that
proved a violation before it stopped is a judged failure. Each check's result is charged
against the gate's 64 MiB report budget as it is retained, with at most 20 messages of
4 KiB, and once the budget is spent the later suites are marked unjudged without being
read. Each suite, judged or not, is also charged the whole run record it writes, as a
page of run history charges it, so a record a gate admits is never passed over by the
history. The gate reads stored queries from a catalog opened before the merge takes the
writer, and a lookup behind a stored-query write stops at the check's bound. The gate
reads a suite up to its 1 MiB limit and digests a shapes graph up to 64 MiB of N-Triples
without holding a joined copy. The catalog is opened when the gate is installed, so the
gate's clock covers no file read, the reading of SHACL shapes stops at a cancel as well as at the deadline, and a
merge's wait for each branch's writer when it reads the heads stops at its cancel and
deadline. That read waits for a pending group commit under the same controls and leaves
the commit's own writer to write it, unless that writer failed before writing it, when
the read writes it as the next writer would. A budget too small for the compact
verdicts refuses the merge, a gate budget is at most 64 MiB, and a gate past its own
deadline at its last record refuses. Item 1455 adds server and dataset settings for
the gate, check, query, result and report limits. The defaults are five minutes per
gate and sixty seconds per check. MCP and HTTP resolve the same dataset settings.
ShEx polls inside lexing, parsing, structural
checking and compilation. A request merge stops when its client disconnects. A merge's
dry run, through HTTP or MCP, returns the verdict it would merge under, and its merge
fields describe the same source head. The task of a merge is visible only to callers who may read both branches
whole, and it is bound to the incarnations of both, so a branch listed again under a
name neither inherits the task's visibility nor receives its queued merge. Setting the
required suites checks that the branch table still lists the incarnation whose writer it
holds. A page of run history is bounded in the records it selects and the bytes it
decodes. It decodes only the properties a record uses and charges each kept term before
it keeps it, and the staleness pass remembers at most 16 MiB of the suites it read. Item 1378 indexes
parent commit numbers under a branch-specific subject in the same commit. Pages
seek from the cursor and read complete groups of records. MCP callers limited to some graphs cannot
merge into a gated branch, a refusal that core makes again under the target's writer
([item 1457](../../ROADMAP-DETAILS.md#tier-3-big-bets)).

The branch panel lists required suites and gate runs and lets administrators pin
suites. The merge page separates gate failures from write validation. An override
requires a reason, all blocking checks and both reviewed branch identities and
heads. Changing the candidate clears the override and triggers a new preview.

The record design writes each run into `urn:x-sparkles:checks:runs` in the merge commit
itself rather than in a second write after it, so a crash cannot leave an overridden merge
without its record. Three-way merges leave both sides' changes to the runs graph out of
the plan, so a record never reaches another branch and a source branch cannot forge one.
The managed registry reserves the graph on every branch. Format 8 of `branches.json`
records a fresh namespace on the first gated publication. The history API excludes
older triples because ordinary writers could have created them. Forks inherit
the graph and broad SPARQL clears and drops leave it intact. N-Quads dumps
include the graph for inspection. Dataset loads skip all its quads in both old
and new N-Quads dumps so imports cannot create trusted records.
A record keeps the digest of
each shapes graph its suite read, and a record is stale when the suite's revision or one
of those digests differs on the branch now, or when a stored query that the suite pins no
longer resolves to its digest. Replays leave the runs graph out as three-way merges do.
The run history reads a page of the branch's records by their IRIs without decoding the
rest of the graph, so it stays available past the gate's graph read cap. Reverts and cherry-picks never reach a gated branch,
since a protected branch refuses them. Item 1375 runs the gate on complete preview candidates and
returns even a failing verdict without publishing. The preview rolls back interned
terms and blank node allocations on every exit. Entailment previews pin both named
branch identities across planning and simulation. A dry run also judges the candidate.
MCP, Python, Node.js and the JVM expose required suites, run history and
administrator overrides, and so do the CLI and a C interface (item 1376).
`sparkles branch gate` prints the documents of the gate routes for a local directory and
for a server. `sparkles merge` returns the verdict of a refused merge, and its override
options need both heads and both branch ids, as the API does. On a server the caller's
access level decides. A local override records `local:` and the user's login name, since
whoever holds the directory has full authority over it. The C interface is a small
hand-written set of functions in the native library of the JVM bindings, with its own
version number and the header `crates/sparkles-ffi/include/sparkles.h`. It runs the
operations of the other embedded gate handles, and an error carries the verdict of a
refused merge as JSON. Commits of
the embedding worker, which a protected branch accepts beside merges, are not gated.

Item 1138 adds `chk:LintCheck` for a stored query pinned by version and digest or
for the `sh:select` and `sh:ask` literals of a pinned target shapes graph. The linter
uses the holder's SHACL prefixes and prebound variables. Its deadline checks
also poll the merge cancellation flag.

Item 1139 adds [merge requests](../../API.md#merge-requests) for protected branches.
The proposal binds both branch identities, their heads, required suites, the preview
verdict and a revisioned review history. A target writer reviews the proposal.
Publication verifies approval and runs the ordinary merge checks again. An OIDC
or proxy approver must perform the merge. The candidate and second parent use
the reviewed source commit even when the branch advances during the gate. Recovery
checks the reserved request ID and revision marker, target slot and source parent.
Ordinary writes cannot supply the marker. Memory eviction and catalog pruning
preserve it for pending approvals. The merge worker checks its receipt so that
concurrent recovery and pruning cannot turn a published merge into a failed
revision check. Recovery skips unreadable targets and continues with other
requests. Mutations check the target writer and pending publication before
changing a request. A file rename replaces the live registry entry immediately.
If the directory sync fails, retention keeps the publication marker so recovery
can reconcile an earlier approval after a power loss. Reopening the registry
checks directory durability for completed requests before releasing their markers.

Dataset administrators can close abandoned drafts. The registry reserves space
for closure and repairs missed completion writes under count or byte pressure
before pruning the oldest merged, rejected or archived requests. Format 1
definitions travel with repository backups and main-store clones. HTTP clones
include only authorized source revisions. A non-main branch carries no proposals.
A new dataset lineage keeps copied definitions as read-only history. Unknown
versions prevent opening the dataset.

The Rust gate runner evaluates standalone queries and supported SHACL and ShEx checks
against the candidate. These checks refuse `SERVICE` even inside an expression. SHACL
queries read the selected candidate data and refuse explicit `GRAPH`, `FROM` and
`FROM NAMED` clauses. The SHACL profile also refuses unsupported and malformed targets,
conflicting node-expression forms and malformed SPARQL constraint deactivation flags.
ShEx refuses semantic actions and fixed blank-node data selectors. Its SPARQL selectors
read the full validation data as their default graph and have no named graphs. The
[reasoning and validation guide](../../reasoning/validation.md#gate-suite-validation)
describes the supported profiles.

The controlled Rust runner shares one deadline and produced-row allowance across each
check's setup and queries, and bounds retained validation results including SHACL
details. The deadline covers SHACL list and property path compilation, SPARQL path
substitution, pinned shapes reads, and physical scans for targets and their
conformance probes. Each embedded SHACL query's memory ceiling includes preparing
its default graph IDs and retaining the graph filter shared by its plan. ShEx also shares its
query memory ceiling across preparation, FOCUS scan
workspace and retained selector output. Diagnostics with materialized inference reading
turned off exclude the inferred graph even when the store's SPARQL default is a union.

A suite can name a `chk:UnsatisfiableClassesCheck`, which parses, counts in the suite's
revision and runs through the gate's entry point over the fail-closed OWL terminology
reader delivered in Wave D8 (`ffc36d281`, closing item 1207). The terminology reader
refuses unmapped structural constructors (including structural predicates declared as
annotation properties, orphan `owl:annotatedProperty rdf:type` reifications and strict
blank-node references) and normalizes repeated operands uniformly. Wave D8 also closed
item 1164 so SPARQL result decoders, SHACL node expressions and SPARQL constraints,
ShEx node tests and OWL RL diagnostics fail closed on undecodable IDs.
[Item 1163](../../ROADMAP-DETAILS.md#tier-3-big-bets) tracks an opt-in assertion-aware
mode in Wave G.

Item 1730 added `chk:ConservativityCheck`. It classifies the ontology of the state a
merge starts from and that of the candidate through the same fail-closed reader, one after
the other, so that one state's saturation is freed before the other is built. The
comparison covers the subsumptions between named classes, the unsatisfiable classes and
the named types of individuals over the names of the first state, as the
[F24 Outcome](../F24-owl-classification/SPEC.md#conservativity-comparison-item-1730)
describes. Every difference is a finding and the result lists a bounded sample, whose
long texts are cut. The terminology is validated on its own and the assertions are mapped
in a second read, so an assertion that no stream of the store carries still counts. The check
shares the gate's deadline, cancellation and memory budget. Merge requests and vocabulary
change requests both evaluate the target branch's suites, so one check kind serves both
and neither has a conservativity setting of its own. The comparison of property
hierarchies and property assertions is
[item 1786](../../ROADMAP-DETAILS.md#tier-3-big-bets).

The storage format of the comments phase is chosen, and the ontology editor's
discussions of item 618 use it, as the
[U12 Outcome](../U12-ontology-workbench/SPEC.md#discussions) describes. A thread is a
W3C Web Annotation `oa:Annotation` motivated by `oa:commenting`, with an
`oa:TextualBody`, `dcterms:creator` and `dcterms:created`, `schema:mentions` for each
mentioned principal and `urn:x-sparkles:discussion#resolved` for its state. Its
`oa:hasTarget` is the resource's IRI, or an `oa:SpecificResource` whose source is the
resource and whose `oa:TextQuoteSelector` holds an axiom. A reply is an `oa:replying`
annotation that targets the thread. The annotations are kept in an ordinary named graph
beside the graph they discuss, named by that graph's IRI under
`urn:x-sparkles:discussions:`, and each comment, resolve or reopen
is an ordinary commit. They therefore appear in history and exports, protected branches
refuse them and writing needs `write`. Item 769 covers an optional separate store that
keeps comments outside versioning. Diff-line anchors, C21 notifications and the threads
in Explore, forms and the review page remain open.

A review workflow for governed vocabularies shipped under item 627, as the
[U12 Outcome](../U12-ontology-workbench/SPEC.md#vocabulary-governance) describes. A
governed release branch takes merges only through approved change requests, which
`branches.json` records beside the required suites and stamps format 5, and a
change-request merge meets the branch's gate suites like any other merge. A general
merge request cannot substitute for vocabulary approval.

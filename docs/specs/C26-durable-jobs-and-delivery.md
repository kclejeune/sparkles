# C26: Durable jobs and delivery

> **Status:** implemented in part (Phases 1 and 2 shipped for the `quads` kind, and the built-in `classify` kind of Phase 3)
>
> **Phases:** Phase 1 adds durable jobs, fenced worker leases, atomic publication and
> checkpoints through the library and HTTP. Phase 2 adds the delivery outbox, recurring
> collection and recovery controls. Phase 3 integrates registered maintenance jobs,
> bindings and the UI.
>
> **User docs:** [AI and agents guide](../ai/graphrag-and-ingestion.md#durable-jobs) and the
> [HTTP API reference](../API.md#durable-jobs).
>
> The [Outcome](#outcome) section records implementation when it ships.

This design extends [CI](CI-commit-identity.md), [P06](P06-library-admin-api.md),
[C21](C21-outbound-notifications.md) and [C23](C23-batched-updates-and-triggers.md).
[C25](C25-evidence-and-assessments.md) supplies evidence records,
[F22](F22-analysis-lifecycle.md) supplies analysis dependencies and publication rules,
and [C27](C27-valid-time-profiles.md) supplies validity semantics. Sources are public
HTTP and webhook specifications and the Sparkles transaction, task and backup code.

## 1. Goals and boundary

Programs collecting changing sources or maintaining derived information need to remember
what work was accepted, which inputs it used and whether its effects were committed.
A process-local task record cannot provide this after a restart. A notification sent
after an ordinary update can also be lost between that update and the send.

The feature adds a durable job ledger and an outbox under each dataset. It supports
registered built-in work and external workers using bounded, typed requests. It does
not execute submitted shell commands or install executable code. Domain collectors,
parsers and predictive models remain external programs.

The feature guarantees atomic database publication and at-least-once attempts. It does
not promise exactly-once execution or exactly-once effects on an external service.
It does not coordinate transactions across datasets, branches or remote services.
An external worker must describe whether its external operations are safe to retry.

Existing `/$/tasks` records in `state.rs` are kept in process memory and have IDs from
a process-local counter. They retain their current contract. A durable job has a UUID
and can link its present attempt to a P06 task, whose cancellation and progress controls
are reused. Restart does not make an old task ID a durable job identity.

## 2. Ownership and stored state

### 2.1 One transaction boundary

Jobs and their outbox entries are records in the dataset's control keyspace, a keyed
space of the main store that holds no RDF. Each record is a versioned value under a key
of the jobs owner. The keyspace belongs to the same store as the application quads and is
changed only under the same writer lock. A typed publisher stages its business quads and
its control records in one actual `WriteTxn`, and the store writes both into the same
record of the write-ahead log, sealed by one checksum and synchronized once. There is no
second queue database. A transition that changes no quad, such as a submission, a claim,
a renewal, a failure or a cancellation, is written as one batch of the store's control
log, which the writer orders with the write-ahead log as §7.1 describes. The two logs are
not synchronized by a protocol of their own. One writer lock and one sequence of control
batches order them.

Phase 1 manages jobs on `main`. A branch can be an input, identified by its stable UUID,
but publishing into it and updating a control record on `main` is refused. A branch store
has no control keyspace, and branch creation, a merge and a branch's base never carry
control records. Later branch jobs must keep their ledger and effects in that branch. A
merge never copies active leases or causes a delivery. Preview analysis is inert until an
explicit publication creates a job or result on the target branch.

A transition that changes no quad is not a commit. It takes no commit number and appears
in no history, change event, commit count or annotation, and it wakes no live query, kept
view or change subscriber. A publication with a net change to the quads is one commit
whose counts, changes and events are those of its business quads alone, and its commit
metadata names no run, attempt or operation. Progress reports are process-local and
coalesced, and a worker renews its lease infrequently rather than persisting every row. A
rebuildable ready-time index avoids repeatedly scanning the whole ledger. The cost of the
control log and its checkpoints must be measured before tuning checkpoint frequency or
introducing a different authoritative format.

The dispatcher reads only committed ledger states. It cannot see an outbox entry before
the transaction containing its business changes has durably committed. A transaction that
carries both publishes its snapshot before its control state. A reader outside the writer
that needs both loads the control state first and the snapshot second, and the snapshot
is then at least as new as the business head that the control state records, so a
publication record it sees names a commit the snapshot holds. The writer is never held
across a network call, a model request or execution of an external worker.

### 2.2 Records

| Record | Required content |
|---|---|
| `job:Definition` | A stable ID, registered kind and version, effective principal, target dataset and branch UUIDs, input selectors, retry policy and declared effects. |
| `job:Run` | A run UUID, definition revision, state, payload digest, source checkpoint, exact input references, attempt count and budgets. |
| `job:Attempt` | A run reference, worker identity, durable lease generation, boot epoch, lease expiry, attempt state and redacted diagnostic. |
| `job:Publication` | An operation UUID, run and attempt references, payload digest, resulting checkpoint and the committed result references. |
| `job:Delivery` | A stable event UUID, destination reference, payload digest, evidence visibility footprint, delivery state, attempt count and next eligible time. |
| `job:Recovery` | The source dataset identity, capture reference, paused state and recorded operator decision for resuming work or delivery. |

Registered execution definitions stay in the `jobs.json` settings file. A recurring
invocation keeps its own schedule and cursor in the control keyspace. Each ledger record is a control record
under a key that starts with `jobs/` and names its kind and identifier, such as
`jobs/run/<uuid>` or `jobs/publication/<uuid>`. The value is a record version byte
followed by the record's canonical JSON. A reader refuses a record whose version or
members it does not know, and such a record stops dispatch for the dataset as an
integrity failure. Index entries, such as `jobs/state/<state>/<run>` for the runs in one
state and `jobs/operation/<id>` for a submission's operation id, are written in the same
batch as the records they index. A scan by state therefore reads the index entries of one
committed control state. A run's payload, input references and source checkpoint are kept
under a key of their own that is written once at submission, so a transition rewrites
only the run's small mutable record, and a transition over many runs, such as an epoch
install or a restore pause, is written as several bounded frames. The `job:` names above
are record kinds, not RDF classes, and no record is an RDF term, so no record enters the
dataset's vocabulary, indexes or statistics.

Publication records are immutable. A run and its current lease are mutable state with
compare-and-set versions. Attempt and transition records form a bounded audit history.
Job state, payload fields and destination configuration do not contain secret values.
They hold references to the existing secret resolver and immutable external artifacts.

Every input reference includes dataset UUID, branch UUID, commit selector and artifact or
definition digest where applicable. A mutable name alone is insufficient. The consumer
pins required input snapshots before accepting a run and releases them only after no
retry can need them. If a referenced state cannot be retained, acceptance fails without
claiming that the work is queued.

### 2.3 Protected control records

The control keyspace lies outside the RDF dataset. SPARQL Update, Graph Store writes,
imports, RDF Patch, mapping output and merges address quads and cannot name a control
key, so no ordinary write can change a control record, whatever its grants. Query, graph
listing, history, diff, dump, export, statistics, the text, spatial and vector indexes,
reasoning, validation, forms, explanations, live queries and kept views read quads and
commits, so none of them can read a control record or count one. The exclusion is a
property of where the records live. No surface subtracts anything, and a new read surface
needs no exclusion of its own.

The core exposes the keyspace through two interfaces. An owner's control capability,
which the store grants to the jobs handle, reads the committed control state and stages
control records in a write transaction. The trusted capture of a backup and the offline
integrity check read the control state whole. The typed inspection API renders redacted
records from the control state. External workers never receive the capability or the raw
control state. The library's raw `Store` is a trusted interface, and a caller that holds
it can obtain the capability, as it can already write any quad. The server's job routes,
and the MCP inspection, read records only through the jobs handle, so
neither needs a view of its own over the ledger.

A write-time guard validates the business quads of a commit and never sees its control
records. A transition that changes no quad runs no guard, since it changes no data the
guard validates, and a guard cannot read the ledger as a source or as data. Business
effects still pass the worker run's current effective data grants, write guard, quotas
and protected-branch checks. Internal access to job records cannot authorize a business
quad. The internal publisher capability is not a general write bypass.

The jobs owner keeps its entry in the managed-graph registry, which records its settings
file and raises the dataset reader, but it owns no graph. The `hidden` visibility of the
registry stays reserved and refused, as it was before jobs.

#### Alternatives to the control keyspace

Three other designs were compared. The first kept the ledger in a reserved RDF graph and
excluded it from each read surface. Every surface that read a snapshot, a cache or a
guard source without the subtraction showed the ledger, and counts that cover every graph
had to be redacted on their own, so the exclusion depended on each surface's code. The
second masked the snapshot itself by returning the ledger's quads as delta deletions, the
mechanism of triple-level access views. About 600 snapshot reads in the core would each
have had to be classified as raw or public, a writer that took a masked base would commit
the mask's deletions, every snapshot would cost work proportional to the ledger, and
commit counts, the change log and history would still need their own redaction. The third
paired a snapshot with the effective graph view at the library and server boundary.
`Dataset::store` stays public, so raw library reads and counting surfaces would still
depend on their callers. The control keyspace removes the ledger from every quad and
commit surface at once, at the cost of new log, checkpoint, backup and reader formats,
which §7 versions.

## 3. Submission and idempotency

`POST /$/jobs/{ds}` accepts a registered kind, typed payload, input selectors, optional
source checkpoint and an idempotency key. Definition creation and destination changes
require dataset administration. Submitting a known definition requires the capability
that definition declares, plus the relevant Query or Update permissions.

An idempotency key is scoped to dataset UUID, branch UUID, effective principal, definition
revision and operation kind. Its UTF-8 representation is limited to 256 bytes. The
server stores a digest over a normalized typed payload, input references and effect
scope. JSON whitespace and member order do not change this digest.

The same key and digest return the existing run without queueing work again. Reuse with
a different digest returns `409 idempotency-conflict`. Callers cannot probe another
principal's keys. Keys remain reserved while work or delivery is active and for at least
30 days after terminal state. Garbage collection reports its key-retention horizon.
A caller cannot assume deduplication after that horizon and should keep a permanent
application operation ID when a longer lifetime is required.

For example, a collector can submit one advisory revision and its content digest. Its
retry after a lost HTTP response receives the same run. A source replacing the contents
under that revision ID is a conflict to investigate, not a second indistinguishable run.

After the submission transaction is synchronized, the server returns `202`, the job
UUID, committed version and `Location`. A timeout or connection loss before receipt
leaves the outcome unknown to the caller, who resolves it by retrying the same key.
This is the same acknowledgement discipline as other durable writes.

## 4. Worker protocol and state transitions

### 4.1 States and limits

A run is `queued`, `leased`, `retry-wait`, `paused`, `succeeded`, `failed` or `cancelled`.
Terminal states are immutable except for a separate explicit retry that creates a new
run with its own idempotency key. A retry preserves the failed run as evidence.

Defaults are eight attempts, a 24-hour retry horizon, a 60-second lease and a maximum
five-minute lease extension. Scheduling and lease times are server timestamps. Every
job has limits for input bytes, output quads, retained artifact bytes, wall time and
memory where the execution is local. External worker memory cannot be enforced by the
server, which still bounds accepted results and lease duration.

The server bounds queued work and retained state per dataset and principal. Admission
past a quota returns a defined overload error and does not store a run. Queue fairness
is FIFO among eligible jobs within a kind, with bounded concurrency per kind and dataset.
No feature promises completion time merely because a run was admitted.

### 4.2 Claim and renewal

A worker authenticates separately from the submitting principal. Its worker grant
restricts dataset, registered kinds and output scope. Claiming a run cannot broaden the
intersection of the worker grant and the definition's current principal grants.

Claiming atomically checks eligibility, increments a monotonic lease generation and
persists the attempt with a random boot epoch. The response returns an opaque bearer
lease token bound to the run, attempt, generation, worker and epoch. A token's verifier
is durable. Raw tokens are never written into RDF, logs, URLs or inspection responses.

Renewal checks the same tuple, current authorization, attempt version and expiry while
holding the writer. A stale generation, expired lease, cancelled run or epoch mismatch
returns `409 lease-lost`. An expired worker cannot revive its attempt by renewing after
another worker became eligible.

The dispatcher uses a monotonic clock for expiry during a process lifetime. It also
stores UTC timestamps for reporting. A backward wall-clock adjustment cannot lengthen
the active lease. Restart installs and synchronizes a fresh epoch before dispatch starts,
invalidating every old token. Expired interrupted attempts are marked and scheduled
according to their retry policy rather than assumed to have produced no external effect.

### 4.3 Publication

`POST /$/jobs/{ds}/{id}/publish` accepts the token, expected job version, publication
operation UUID, staged typed result, optional source checkpoint and optional outbox
events. Each registered kind defines exactly which results and transitions are legal. It
cannot submit arbitrary protected graph mutations as part of its payload.

The library publisher takes the dataset writer and rechecks the lease, cancellation,
authorization and definition revision. Publication preconditions belong to the registered
operation kind. A maintained analysis uses F22's unchanged-input and freshness checks. A
C23 batch instead verifies its pinned iterator identity, fenced batch position, prior
checkpoint and current write preconditions. It intentionally applies each batch to
current data and must not reject a later batch merely because its own earlier effects
changed the iterator's original query inputs.

For an F22 publication, the check covers the declared read footprint, including
visibility dependencies, inferred-input freshness and expiry. Job transitions do not
advance the head, but other writers do, so the test cannot simply require the head to
equal the original input commit. If a bounded check cannot establish freshness under the
writer, an analysis publication refuses and requires a new run. A collector or batch uses
its own typed checkpoint and publication contract rather than inheriting the analysis
check accidentally. No estimate can substitute for any required precondition. It
validates outputs and budgets, then stages business quads, immutable publication record,
source checkpoint, completion state and outbox entries in one transaction. The actual
sequence is assigned under that writer and is the publication's commit. A publication
whose quads make no net change creates no commit. A built-in kind such as `classify` may
also replace the content of a definition graph. Under the writer, the publisher then
deletes each stored quad of that graph that the result does not hold, blank-node quads
included, and inserts the rest, and the definition's output bound counts the quads that
change. An external worker's publication cannot replace a graph. Its record names the business head it
follows instead of a commit, its receipt says that no business commit was created, and a
retry returns the same receipt. Validation refusal publishes none of these changes. A
synchronization error is not a success acknowledgement and can leave the transaction
outcome uncertain until recovery. Recovery retains either the complete transaction or
none of it, and the publication operation ID resolves retries without assuming an error
proved rollback.

The publication operation UUID and digest are checked before lease rejection on an
otherwise authorized retry. A completed publication with the same digest returns its
original receipt, even if the old lease subsequently expired. A different digest is `409
publication-conflict`. This lookup does not permit new effects with a stale token.

A retry interrupted after durable commit therefore cannot duplicate its database effects.
For a source checkpoint, the input page's facts and its next cursor become visible
together. A multi-page import remains several commits, and a different source is a
different checkpoint. No global feed transaction is implied.

Large results can first be uploaded as a bounded immutable artifact with a digest and
expiry. Uploading it is not publication. Publishing its RDF requires one permitted
transaction or an explicitly declared C23 sequence. Such a sequence records each batch as
its own idempotent publication and may leave completed batches after cancellation. It
cannot advertise atomic replacement of the whole result.

### 4.4 Cancellation and failure

Cancellation is durable. It fences the active attempt and prevents further publication,
then signals its current P06 `Control`. Work already committed remains committed.
An external request already sent may still take effect, and the state reports that
uncertainty rather than claiming rollback.

Transient failures enter `retry-wait` with bounded exponential backoff and jitter.
Registered HTTP handlers may honor a valid `Retry-After` within the remaining horizon.
Authentication failures, forbidden destinations, invalid schemas and unsupported kind
versions pause or fail without repeated network attempts. Exhausted retries enter
`failed` with a redacted reason and may be inspected or explicitly resubmitted.

Recurring definitions persist their next scheduled occurrence. An occurrence key derives
from definition revision and intended schedule slot, so a restart cannot enqueue it
twice. The default missed-slot policy coalesces to one pending run and records skipped
slots. A bounded catch-up count must be explicitly configured. Source state remains in
its committed checkpoint, never in a worker's remembered pagination token alone.

## 5. Durable delivery

The outbox is for dataset application events whose creation must be atomic with changes
to data. Existing C21 operator notifications retain their current in-memory queue and
are not silently converted to durable application deliveries.

An event's UUID, type, schema version and payload digest stay fixed across retries.
Envelope identifiers follow the existing C21 convention. A compatible adapter can
render a CloudEvents envelope, but the two wire formats have distinct version labels.
Destinations are administrator-defined references with secret references, allowlisted
methods and bounded payloads. A worker cannot use a payload field as an arbitrary URL.

A dispatcher claims a delivery with the same fencing rules as a job. It checks current
sender grants, destination configuration and the recipient's permitted evidence footprint
immediately before rendering and sending. Grants or source visibility that have changed
put the delivery in `paused` or replace it with a newly authorized redacted event under
a new event UUID. A signature authenticates the transmitted event, not its factual truth.

The network send occurs without the dataset writer. After an accepted response, a
separate transaction marks it delivered and removes the payload record. Discarding
an event also removes its payload. The header and digest stay available for inspection. A crash after the receiver accepts but before
that transaction can cause a duplicate send. Consumers receive the stable event UUID
as their deduplication key. Ordered delivery requires an explicit stream key and sequence,
allows only one active delivery per stream and blocks later events on an unresolved
earlier one. There is no total ordering across streams.

There is a bounded race between the final authorization check and a network send.
Revocation cannot recall bytes already transmitted. The contract guarantees rechecks
on each attempt and blocks all later sends, not instantaneous cancellation of a request
already in flight. Restricted payloads can use authenticated fetch links instead of
embedding evidence, so retrieval performs its own current authorization check.

HMAC signing, HTTPS verification, outbound rules, redirect policy and secret handling
reuse C21. A success is a configured 2xx response. A timeout leaves receipt uncertain.
Permanent failures and exhaustion keep a terminal delivery record for inspection.
Manual redelivery creates an audited new attempt of the same event and may duplicate
external effects. Suppression and cooldown are application policies, not an excuse to
discard durable state without a recorded transition.

## 6. API, library and configuration

| Method and route | Meaning |
|---|---|
| `POST /$/jobs/{ds}` | Submit a typed run with an idempotency key and return a durable receipt. |
| `GET /$/jobs/{ds}` | Page through visible runs with bounded state and kind filters. |
| `GET /$/jobs/{ds}/{id}` | Read redacted state, input references, attempts and result references. |
| `POST /$/jobs/{ds}/claim` | Claim one eligible run of the caller's permitted kinds. |
| `POST /$/jobs/{ds}/{id}/renew` | Renew a live lease using its token and expected version. |
| `POST /$/jobs/{ds}/{id}/publish` | Atomically commit typed outputs, checkpoint and outbox entries. |
| `POST /$/jobs/{ds}/{id}/fail` | Record a typed failure under the current lease. |
| `POST /$/jobs/{ds}/{id}/cancel` | Durably fence the run and request cancellation. |
| `POST /$/jobs/{ds}/{id}/retry` | Create an explicitly authorized new run from a terminal one. |
| `GET /$/jobs/{ds}/deliveries` | Let dataset administrators inspect deliveries with payloads redacted. |
| `POST /$/jobs/{ds}/deliveries/{id}` | Resume or discard a paused or dead-lettered delivery. |
| `GET /$/jobs/{ds}/recurring` | Inspect recurring jobs and their cursors. |
| `PUT /$/jobs/{ds}/recurring/{name}` | Create or update a recurring invocation. |
| `POST /$/jobs/{ds}/recurring/{name}` | Pause or resume a recurring job. |
| `DELETE /$/jobs/{ds}/recurring/{name}` | Remove a recurring job. |
| `POST /$/jobs/{ds}/recover` | Validate restored identities and explicitly resume selected paused runs. |

Static route segments are reserved and cannot be interpreted as job UUIDs. Requests
use bounded JSON with a schema version. The `Authorization` header authenticates the
caller, and `Sparkles-Job-Lease` carries the separate bearer lease token. Both headers
are redacted by logging and tracing. Responses never echo tokens. Unknown run UUIDs and
invisible runs share the same not-found response.

`Dataset::jobs()` exposes a library handle following P06. Trusted callers supply
the same authorization context and typed transition checks the server uses. The
transactional publication method is owned by this handle and wraps one `WriteTxn`.
The publication authority check resolves in-process grants and can hold a revocation
guard through commit. The writer admits only the typed effects in the publication
request. Bindings use the same typed requests and receipts, and parity tests cover them.

Dataset settings contain registered definitions, concurrency and retention bounds,
allowed worker kinds and destination references through C19. Definitions have immutable
revisions. Editing one cannot change the meaning of an existing accepted run. Disabling
a definition stops claims and pauses unsent delivery derived from it. Re-enabling it
does not bypass a recovery or authorization hold.

## 7. Persistence, recovery and compatibility

The control keyspace adds two files, a frame format that both of its logs share and a
third version of the write-ahead log. Each has a version that a reader checks first, and
a reader refuses a version it does not know through `FileKind::refuse` before it
interprets anything after the version. The central format registry in
`crates/sparkles-core/src/formats.rs` lists them, and X16 records them beside the
first-release cutoff.

| Kind | Where | Version | Content |
|---|---|---|---|
| `control-log` | `control.log` at the dataset root | 1 | A 16-byte header of magic and version, then one record per control-only batch. A record is the frame's length, a CRC-32 of the frame and the frame. |
| `control-checkpoint` | `control.bin` at the dataset root | 1 | The control state after one control sequence number, the business commit it follows and the entries in key order, ended by a SHA-256 of everything before it. It is replaced atomically. |
| control frame | inside both logs | 1 | A version byte, the frame's length, its control sequence number, the business commit it follows, a timestamp and its puts and deletes. |
| `wal` | `gen-*/wal.log` | 3 | Version 2 with control records. A control record carries 32 bytes of a frame, and a commit record whose transaction has any sets a control flag that its checksum covers. |
| control record value | inside a frame | 1 per record kind | A version byte and the record's canonical JSON, as §2.2 describes. |
| `dataset` reader | `dataset.json` | 9, 12 | Reader 9 opens the control keyspace and the Phase 1 job ledger. Reader 12 adds outbox and recurring job records. |
| `jobs` settings | `jobs.json` | format 1, profiles 1 and 2 | Both profiles register execution definitions. Profile 2 adds outbox destinations. |
| backup feature | backup manifest | `control/1` | A backup that holds `control.bin` or `jobs.json` requires the feature, so a restore that does not know it refuses the backup. |

The write-ahead log keeps one record size. Within a transaction its control records
follow the quad records and precede the configuration record, and the frame they carry
ends at its declared length, with zeros after it to the end of the last record. A log of
version 3 is written by every store whose control keyspace is enabled, activated or not,
since it may carry both configuration and control records. A plain store writes version
1, an activated store without control writes version 2, and a store with control writes
version 3. Transaction boundaries, commit numbering and the durability rules of the log
are unchanged. Every parser that frames transactions, checks a seal or looks for a later
commit as proof of durability includes control records in the transaction and its
checksum, and in a log of version 3 it checks that they follow the quads and precede the
configuration record, that their frame's declared length fits them with zero padding
after it, and that the commit's control flag is set exactly when they are present. These
checks apply to sealed transactions below a checkpoint too. Every reader that decodes
quads decodes only insert and delete records and passes over configuration and control
records. A parser that meets a control record in a log of version 1 or 2 refuses it as
damage.

A key is at most 512 bytes and a value at most 4 MiB, and one frame holds at most 16 MiB.
The control state is kept in memory as a persistent ordered map, so a transaction copies
only the paths it changes and a reader holds one immutable state. An in-memory store
keeps only that state, with the same transactions and no files, and its backup capture
renders `control.bin` from it. The state's size is bounded by the jobs settings'
`maxControlBytes`, and a submission that would exceed it is refused with the overload
error of §4.1. The bound limits admission only. A transition of an admitted run is never
refused for the size of the control state, so admitted work is never stranded by it. The
memory of the control state is the price of leaving the ledger out of the indexes, and
terminal records leave it only through the retention of §3.

Enabling jobs raises `dataset.json`'s `minimumReader` to 9 through the existing
`commit::require_reader` gate. Under the writer it then writes an empty `control.bin` at
sequence zero, creates `control.log` with its header, and upgrades the current log's
header to version 3 in place. Finally it writes `jobs.json` and then `managed.json`. Each
step is durable before the next begins. A store whose `control.bin` exists treats its
keyspace as enabled, and a `control.log` without a `control.bin` is an integrity error,
so the loss of the checkpoint is never read as an empty ledger. An interrupted enablement
leaves a prefix of these steps, which is safe to resume, and a raised reader with no jobs
is safe to keep.

The header upgrade goes through the writer's own log handle. It drains the group, flushes
the buffered writer, drops the cached block of the direct writer so that no later direct
write reproduces the old header, writes and synchronizes the header record, and keeps the
writer's length and allocation as they were. A failure of the write or the
synchronization poisons the writer, since the header's state is then unknown. A store
with an enabled keyspace upgrades a current log that an interrupted enablement left at
version 1 or 2 the same way before the first transaction that carries a control record. A
generation switch installs a new log only when its version is the one the store writes at
the switch, so a compaction that created its log before enablement is abandoned at the
switch and runs again.

Supported older releases already check `minimumReader` before opening for mutation and
therefore refuse this dataset. A new field checked only by the jobs API would not provide
that protection. Releases predating that gate are outside the downgrade compatibility
boundary and must not open an enabled dataset. There is no automatic downgrade while job
records, required definitions or outbox entries remain. Supported readers also check the
registered manifest, its profile and each record's version before dispatch or typed
transitions. Unsupported versions are not ignored, truncated or interpreted as an empty
queue. A dump and reload copies the quads and not the control keyspace, so it starts a
dataset without a ledger.

The ready-time index and cached inspection summaries are derived, versioned artifacts.
They can be discarded and rebuilt from ledger records. Corrupt authoritative control
records prevent dispatch for that dataset and produce an integrity failure. A derived
index that misses a record cannot permanently lose work because periodic reconciliation
compares it with committed ledger state.

Startup first recovers the store, which replays the control keyspace as §7.2 describes,
and checks the formats. It then pauses work restored from a capture as §7.3 requires,
synchronizes a new boot epoch, expires old leases, rebuilds indexes and rechecks
definitions and principals. Only then can it admit claims. A failure before this sequence
completes leaves dispatch off. Server shutdown fences new claims and requests bounded
cancellation. It does not wait indefinitely for an external worker.

Control transitions are not commits, so application queries, analytical change consumers
and history never see them. Explicit consumers can subscribe to typed job events. C23
trigger definitions may submit C26 jobs, with C23 recursion and ordering limits. They do
not create another scheduler or imply atomic effects across trigger attempts.

### 7.1 Ordering against the write-ahead log and the commit tail

Every job transition is one write transaction of the dataset's main store under its
writer lock. Submission, claim, renewal, publication, failure, cancellation, retry and
recovery each open one `WriteTxn` with the jobs owner's control capability and stage
their control records in it. A publication also stages its business quads. The store
assigns the transaction's frame the next control sequence number under the lock, so the
sequence numbers order every frame the store ever wrote, and it writes the frame in one
of two places.

A transaction with a control frame and a net change to the quads always commits
through the WAL. The frame and quads go into the same WAL transaction before the
commit record, and the commit's checksum covers both. The writer drains earlier commits, then seals and
leads a fence for that commit alone while holding the writer lock. The fence makes the
commit durable, then publishes the snapshot and then the control state. A ledger record
of a publication is durable with its commit and becomes visible after the snapshot is
published.

A transaction with no net change to the quads is a control-only batch. It drains the
group, so every commit up to the head is durable, then appends its frame to `control.log`
with the head's commit number as the commit it follows, synchronizes the file and only
then publishes the control state. It runs no write guard and publishes no snapshot. A dry
run or preview that stages a control record is refused, since neither may write.

The following properties hold, and the recovery of §7.2 relies on them.

1. The writer holds the lock until the fence or the control log has made the frame
   durable. In a store with the control keyspace enabled, the writer arms a guard before
   writing to the control log or starting a one-commit fence under the lock. The guard
   also covers these WAL commits when they carry no control frame. The writer disarms
   it after recording the head and log length and publishing any new snapshot and
   control state. The same guard covers a bulk commit and a compaction from the moment
   `CURRENT` may switch until the writer has adopted the new log and the snapshot of the
   new generation is published. The group commit keeps the fence it already has for an
   unwind of its coordinator. A failed write or synchronization, any other error in
   between, or an unwind that drops the armed guard poisons the writer, which refuses
   every later write until the store is opened again. An orderly close after the guard
   poisoned the writer truncates neither log, since the bytes past the published length
   may hold a durable frame or a commit that a frame follows. A control-only frame is
   written only when the writer's head and generation are those of the published
   snapshot. No frame is therefore ever written after one whose durability or publication
   is unknown, and no sequence number is used twice.
2. Durable frames therefore form a prefix of the sequence numbers. Frame n+1 is written
   only after frame n is durable, so a crash can lose only frames that were never
   acknowledged, and at most the last frame written can be partly on disk.
3. Every commit that a durable control-only frame follows is durable, because the group
   was drained before the frame was written. A ledger record never refers to a commit a
   crash can lose.
4. A commit's quads and the frame it carries are durable together or not at all, because
   one checksum covers both and the open keeps or drops the whole transaction.
5. A reader outside the writer reads one immutable control state, which records the
   business head it follows. The store publishes a transaction's snapshot before its
   control state, so a reader that loads the control state before the snapshot reads a
   snapshot that holds every commit the control state names.

Preconditions read the transaction's base control state, which is the published state
when the writer was taken. Transitions of one run therefore serialize on the writer. A
publication that reads `leased` at generation g and a cancellation that reads the same
base cannot both commit, because whichever takes the writer second reads the other's
frame in its base and refuses. This gives A6 without a separate lock.

The response is rendered after the transaction returns, so an acknowledged submission,
claim or publication is in a synchronized frame. After a crash before synchronization
succeeded, recovery keeps or drops the whole transaction, and nothing of it is visible in
part. A crash after synchronization keeps the whole transaction even when the response
was lost. This gives A2, A3 and A7, and the retry resolves the lost response from
committed state. A submission is recorded under an operation id derived from the dataset,
branch, principal, definition revision and idempotency key, and a publication under its
operation UUID. A retry looks the id up in the published control state before taking the
writer and again in the base of its own transaction, so no error is ever read as proof of
rollback.

The claim frame records the attempt's lease generation, the process's boot epoch and the
SHA-256 verifier of the random bearer token. A renewal, publication or failure verifies
the token digest, the generation of the run's current attempt, the epoch of the running
process and the lease expiry on the monotonic clock, all against committed state under
the writer. An old token cannot write after another worker's claim has committed, which
gives A4. The boot epoch is chosen at random when the dataset opens and is recorded by
the first transition of that process before that process admits any claim. An attempt
whose recorded epoch differs is interrupted, its lease counts as expired and its run
returns to its retry policy in a recovery frame. The previous process's tokens therefore
fail the epoch check before any new claim, whatever the wall clock says, which gives A5.
Lease expiry is never derived from a record's UTC time within one process, so a backward
clock change cannot lengthen a lease.

The committed run version is the authority for which monotonic deadline applies. Every
transition of a run writes the version after the one its base read, and transitions of
one run serialize on the writer, so a version names exactly one committed state. A claim
or renewal records its deadline in process memory under the version its frame will write,
before the control state publishes, so that no later writer can read the new attempt
without its deadline. A lease check under the writer admits only the deadline recorded
under the version it reads in its base. A deadline whose transaction was refused, unwound
or lost belongs to a version that was never committed, so no check honours it, and the
deadline of the committed version is never replaced or restored by another transaction's
rollback. A transaction that does not commit removes only its own entry, and a
transaction that publishes drops the entries of older versions. A transaction whose
outcome is uncertain also removes its entry, so its lease counts as expired, which fences
rather than extends it. Claim and renewal are the only transitions that keep a run leased
under a new version, and each records its own deadline, so another transition never
revives a recorded deadline of a version it wrote.

Input commits are pinned by a source hold under the run's id before the submission frame
is written, as the evidence profile pins its references. A crash between the hold and the
frame leaves an orphan that the hold reconciliation releases after its grace period, and
the hold is released when the run reaches a terminal state. A release that a stop or a
crash prevented is repeated from the ledger, by a later operation of the process or by
the recovery of the next open. Retention keeps the record of an ended run until its hold
is released.

A checkpoint writes the whole control state to `control.bin` under the writer lock, so no
frame is written while it runs. It writes a temporary file, synchronizes it, renames it
over `control.bin` and synchronizes the directory, and only then replaces `control.log`
with an empty log of the same version through the same steps. A checkpoint runs before a
compaction or a bulk commit switches `CURRENT` to a new generation, since the old
generation's log may carry frames, and after the batch that takes `control.log` past both
64 MiB and the size of the last checkpoint, so a checkpoint never writes more than the
log it replaces. Frames at or below the checkpoint's sequence number that remain in
either log are skipped at recovery, so a crash between any two steps loses nothing. A
failed checkpoint before the switch leaves the old generation current.

### 7.2 Recovery at open

A store has no control keyspace while neither `control.bin` nor `control.log` exists and
no settings file or registry entry needs one. A `jobs.json`, a jobs entry in the registry
or a `control.log` without a `control.bin` is an integrity error, so a lost checkpoint is
never read as an empty ledger. A `control.bin` without a `control.log` is accepted in two
states only. One is an interrupted enablement, whose checkpoint is at sequence zero with
no `jobs.json` and no jobs entry in the registry. The other is a restored backup, whose
checkpoint carries a valid origin entry. A writable open then creates the empty log
durably before it admits a write. The origin is consumed by a frame that a checkpoint
follows at once, as §7.3 describes, so a checkpoint with an origin never has an
acknowledged frame after it, and once that checkpoint is written a missing log is
refused again. In every other state a missing `control.log` is an
integrity error, since checkpoints replace the log by a rename and never leave it
missing, and acknowledged control-only frames could have been lost with it. The open
reads `control.bin` and never replaces it with an empty one. It replays the write-ahead
log as before and collects the frames of the transactions it keeps. It reads
`control.log` and collects its frames up to the first record that is incomplete or fails
its checksum. It then merges the frames of both logs above the checkpoint's sequence
number in sequence order and applies them. All of this happens before the open truncates
either log.

The open refuses the store with an integrity error, and changes no file, when the
checkpoint follows a commit above the recovered head, when the merged frames do not
continue the checkpoint without a gap, when one sequence number appears twice, when a
control-only frame follows a commit above the recovered head, when a frame in the
write-ahead log does not name the commit that carries it, or when a damaged record of
`control.log` has a complete record after it. Each of these contradicts property 1 or 3
of §7.1. A gap explained by a commit that the replay would have dropped as a torn tail is
refused the same way, since a later durable frame proves that commit was durable.
The refusal leaves every file of the dataset as it was. The one entry a refused writable
open can add is the empty delta vocabulary that opening a generation without one
creates, which every reader takes for the absent file.
Otherwise a damaged last record of `control.log` is a torn tail, which a writable open
truncates as it truncates the write-ahead log. A process that stopped without
synchronizing can leave bytes that only the page cache holds, so a writable open then
synchronizes the accepted prefix of `control.log` and its truncation, and the dataset
root's directory entries, which include a renamed `control.bin`, before it publishes the
recovered state or admits a write. If that fails, the store does not open for writing.

| Crash point | State after recovery |
|---|---|
| Before a frame's log write | The transaction is absent. A hold taken for a submission is an orphan that reconciliation releases. |
| During the write or before synchronization returns | The transaction is either wholly present or wholly absent, and it was not acknowledged. A retry resolves it by its operation id. |
| After synchronization, before the snapshot or control state publishes | The transaction is present. Its response was lost, and a retry returns the recorded receipt. |
| After a claim, before the worker receives its token | The attempt is recorded under the old epoch, which recovery interrupts into the retry policy. |
| After a publication, before its delivery is claimed | The publication and its pending deliveries are present together, and the dispatcher claims them after recovery. |
| After a delivery is sent, before it is marked | The delivery is still leased under the old epoch, so recovery returns it to pending and it is sent again with the same event UUID, as A8 requires. |
| During a checkpoint | Either the old or the new `control.bin` is present, and frames at or below its sequence number are skipped. |
| After an unwind between a log write and publication | The writer is poisoned, so no later frame reuses the sequence number, and the next open recovers the frame if it is durable. |
| During enablement | The steps already durable remain, and enablement or the first control transaction completes the rest. |
| During a compaction or bulk switch | The checkpoint precedes the switch, so either generation recovers the same control state. |

### 7.3 Backup, restore and clone

A backup capture holds the writer lock only to record its file lengths. Under that lock
it also takes the published control state, which holds every frame written before the
lock, and after the lock it renders that state as the capture's `control.bin` with an
origin entry that names the capture, the source dataset and the captured commit. The
capture copies the write-ahead log up to the captured commit as before, and every frame
in that prefix is at or below the rendered checkpoint's sequence number. It keeps the
bytes of the log's header record that it read under the lock and serves them in place of
the file's first record for the whole life of the capture, so a header upgrade by a later
enablement never reaches a capture taken before it, and an incremental backup that reads
the prefix twice reads the same bytes. It never copies `control.log`. The capture is
therefore one consistent cut of quads and ledger. Definition manifests and immutable
artifact references must also be captured or the backup explicitly reports them missing.

A restored dataset opens with that checkpoint and its origin entry. The origin entry
fences dispatch by itself. The first jobs recovery runs before it installs the process's
boot epoch or returns any interrupted attempt to its retry policy, and it writes one
small frame that removes the origin entry and records a `job:Recovery` record in the
`pausing` phase. Under the same writer lock, before the lock is released and before the
recovery goes on, the store writes a checkpoint that holds that frame, so `control.bin`
no longer carries the origin before any later frame can be written or any transition
acknowledged. A failed checkpoint poisons the writer. An open that recovers the consuming
frame from the log while `control.bin` still carries the origin writes that checkpoint
before it admits any transition. The restored set is every run and delivery that the checkpoint holds.
The recovery pauses the nonterminal runs and the pending or leased deliveries of that set
in bounded frames, each of which records how far it got, and a last frame moves the
record to the `awaiting-decision` phase. A crash before the first frame leaves the origin
entry, and a crash during the pausing leaves the `pausing` record, so the next recovery
continues where it stopped. While an origin entry exists, every transition other than
that first recovery frame is refused under the writer, and a lookup of a recorded
receipt is answered. While a `pausing` record exists, a submission, a claim, a renewal, a
publication, a failure under a lease and every delivery claim or send are refused under
the writer, and a cancellation and a receipt lookup are answered. The epoch is installed only after the record reaches
`awaiting-decision`, so no admission check passes before then.

Once the record is `awaiting-decision`, runs and deliveries outside the restored set are
dispatched as usual, and the paused ones wait. This holds whether the restore kept the
dataset's UUID or minted a new one, including a retry of an older same-UUID backup. Old
lease tokens fail the epoch check of the new process. An operator must map principals and
secret references, confirm source continuity and choose whether previously uncertain
external effects may be retried. The recovery route in §6 resumes selected paused runs.
It refuses while the record is `pausing` and checks under the writer that each resumed
run is paused and belongs to the restored set. A paused run can be cancelled meanwhile.
Restored deliveries and schedules stay held until an administrator releases them through
their respective decision routes.

Membership in the restored set is decided from the record itself. The recovery record
keeps the checkpoint's sequence number, and every run records the sequence number of the
frame that submitted it, so a run at or below that number belongs to the set. An explicit
retry of a member while its recovery awaits a decision, whether the member was paused and
cancelled or was already terminal, creates its new run paused and records the same
recovery on it, which makes the new run a member too. Only the recovery route then makes
it eligible. A submission that is not a retry of a member is admitted as usual.

The backup manifest lists `control.bin` and `jobs.json` as root files, and both are meta
files that a later backup replaces whole and never extends as an appended prefix. A
restore checks the control closure before it reidentifies or publishes the dataset,
whether or not an integrity check was asked for. The feature `control/1`, a `jobs.json`,
a jobs entry in the captured registry and a captured log of version 3 each require a
`control.bin`, and a `control.bin` requires the feature. A dataset reader of 9 alone does
not, since an interrupted enablement may leave it. The checkpoint must carry an origin
entry that names the backup's source dataset and captured commit, which must also be the
checkpoint's business head. A backup that holds `control.log` is refused, and so is one
that breaks any of these rules, such as one that keeps the feature and leaves out the
checkpoint. The persistent, in-memory and materialized captures all render the
checkpoint, and the extra files a backup creation may add or replace never include
`control.bin`. A restore that the current release refuses, such as a new-identity restore
of a dataset with configuration history, stays refused.

A clone is a new dataset whose copied `jobs.json` raises its reader to 9, and by default
it starts with an empty control keyspace, an empty `control.bin` and an empty
`control.log`. A clone holds no run, lease or delivery identity of its source, so nothing
in it can resume old work or reuse a delivery's deduplication identity.

A clone made with `jobs=copy` receives the source's records rewritten under identities of
its own. The rewrite follows these rules.

- The control state is captured under the writer lock that captures the snapshot, so the
  records and the quads are one cut. The option is refused for a past state, a graph
  selection, excluded inferences, a branch and an archive transfer, which have no such
  cut.
- The complete rewritten state is written as the clone's `control.bin` before `CURRENT`.
  It keeps the source's sequence number and follows commit 0. A cancelled or failed clone
  leaves nothing, and no reader ever sees an unpaused copy.
- The new id of a run, attempt or publication derives from the clone's random dataset id
  and the old id, so references are rewritten without a table of ids. A delivery's id
  derives from its new publication as usual. Every attempt gets the verifier of a token
  that was never issued, and an active attempt becomes interrupted.
- A run that had not ended is `paused` under a recovery record in `awaiting-decision`,
  which names the source dataset and commit. The rules above for a restored set apply to
  it, including the retry of an ended run. Unresolved deliveries are paused as possible
  duplicates, and recurring jobs are paused under a new revision.
- Submission operations keep their idempotency keys under the clone's scope. Commit
  numbers become 0. A pin of the captured commit becomes a pin of commit 0, and any other
  pin keeps the source's branch id, which nothing in the clone resolves.
- `analysis` runs are left out, since they are private to their principal and bound to
  commits of the source. So is the checkpoint of a `classify` publication, which names
  one. The source's epoch, recovery and origin entry stay behind.
- The records keep their existing versions and shapes, so the clone needs the reader that
  its records and settings need and no newer one. Every record is checked, also one that
  the clone leaves out or writes anew, and one of an unknown family or version refuses the
  clone. The profile version of an analysis manifest and the shape and digest of a delivery
  payload are part of that check.

The resume of a paused run first takes the source hold of its pinned inputs, in a clone and
in a restore alike, and is refused when the dataset cannot hold one of them. The decision
rests on the pins alone, so it needs no mark on a copied run and holds after further
backups, restores and clones. A pin names the dataset it was taken on, so a pinned run is
not resumed after a restore under a new identity. A resume that is refused releases the
hold of a run that was cancelled meanwhile.

Restoring an old backup cannot recover evidence that a remote receiver accepted after
that capture. The recovery interface calls out that uncertainty. A provider with an
independent deduplication ledger can safely accept the event's retained UUID again, but
this feature does not assume every provider does so.

### 7.4 Migration

A dataset with a ledger in a hidden RDF graph was never released, so no migration reads
one. A dataset that is enabled for jobs by this build gets the control keyspace from its
first enablement.

## 8. Acceptance and verification

The following examples are requirements for executable tests rather than claims about
the current implementation.

| Example | Required result |
|---|---|
| A1. The submission response is lost after synchronization. | Retrying the same key returns the same run and receipt. A changed payload conflicts. |
| A2. The process stops before a submission commits. | Recovery finds either the complete committed run or no run, never a dispatchable partial record. |
| A3. An advisory page import stops around publication. | Its facts, checkpoint and publication record are all present or all absent. A retry does not skip or duplicate a page. |
| A4. Worker A stalls and worker B obtains a later generation. | A cannot renew, publish or mark failure with its old token. Only B can change the active attempt. |
| A5. A process restarts while the old worker still runs. | The new boot epoch fences the old token before any new claim or publication. |
| A6. A cancellation races publication. | Writer ordering produces either the committed publication or cancellation before publication. No cancelled predecessor can publish later effects. |
| A7. Synchronization fails while publishing results and an event. | The response does not acknowledge success. Recovery sees one complete transaction outcome, and retries resolve by publication ID. |
| A8. A receiver accepts an event and the sender stops before acknowledgement. | Recovery may resend the same event UUID. The test receiver demonstrates deduplication and the system reports possible duplicate effects. |
| A9. A source or output grant is revoked. | The next claim, publication and delivery refuse that authority. Inspection and derived counts do not disclose hidden records. |
| A10. A backup with a pending delivery is restored or cloned. | A restored delivery stays paused until explicit recovery. A clone holds no ledger, or with `jobs=copy` a paused copy under new identities. Old lease tokens fail and no unsolicited send occurs. |
| A11. A queue profile is newer than the reader understands. | Mutation and dispatch refuse cleanly, leaving authoritative records unchanged. |
| A12. A worker outputs an oversized or invalid batch. | Validation refuses business effects, checkpoint and outbox together. The run records a bounded diagnostic. |
| A13. A scheduler misses many occurrences during downtime. | Coalescing creates one pending occurrence and records skipped slots within its bounds. |
| A14. A ready index is deleted or stale. | Rebuild and reconciliation find every eligible committed run without creating new run identities. |
| A15. Control-only and control-carrying transactions interleave with ordinary commits. | History, diffs, the change log, commit numbers and counts, statistics, listings, export, the indexes, a compaction, a branch's base and a restored backup's quads are the same as on a store given only the business writes. |
| A16. The control logs are inconsistent at open. | A gap, a repeated sequence number, a frame that follows a lost commit, a damaged record before a complete one or an unknown version is an integrity error, and the open changes no file. |
| A17. A crash interrupts enablement, a checkpoint or a generation switch. | The next open recovers the same control state, and an interrupted enablement can be resumed. Enablement with a live direct log shorter than one block leaves a header of version 3. |
| A18. A process crash is followed by a reopen that writes, then a power loss. | Frames recovered from the page cache were synchronized before the reopen wrote, so the two logs still form one prefix. |
| A19. A publication makes no net change to the quads. | It creates no commit, its record names the head it follows, and a retry returns the same receipt. |
| A20. A reader loads the control state and a snapshot while a publication commits. | The snapshot holds every commit the control state names. An ordinary commit that unwinds before its snapshot publishes poisons the writer, so no control-only frame follows it. |
| A21. A restore is interrupted, retried and recovered while workers and the operator act. | Nothing is claimed, sent or published before the restored set is paused, the recovery continues after a restart, and the recovery route refuses while pausing. |
| A22. A backup keeps the control feature or settings without its checkpoint. | The restore refuses it before reidentification, also without an integrity check. |
| A23. A bulk commit or a compaction unwinds after `CURRENT` switched. | The writer is poisoned, so no control-only frame follows a generation that is not published. |
| A24. `control.log` is lost after a control-only submission that follows a generation switch, or after a restored dataset's recovery has consumed its origin and acknowledged a cancellation or a submission. | The open refuses with an integrity error. |
| A25. A restored run is cancelled and retried, or a terminal restored run is retried, before a decision. | The new run is paused and belongs to the restored set until the recovery route resumes it. |
| A26. A backup is captured before enablement and written after it, also incrementally. | The backup holds the old header, has no control files and restores as a dataset without jobs. |

Fault injection covers before and after vocabulary append, WAL append, control log
append, synchronization, snapshot and control state publication, each step of a
checkpoint and response rendering. Each test reopens the store and checks
business quads and ledger invariants together. Power-loss tests use the existing durable
write harness and preserve the acknowledgement boundary. In-memory tests alone do not
establish crash safety.

Authorization tests cover all public read and write surfaces, including backups,
history, diffs, aggregates, merges and delivery rendering. Property tests generate
claim, renew, publish, cancel, restart and retry interleavings against a small sequential
state-machine oracle. A fake clock exercises backward UTC jumps and lease exhaustion.

Measure submission, renewal and publication overhead with no jobs, idle jobs and active
workers, including durable single-write latency, retained history, ledger growth and
recovery time. Record the memory tradeoff of the ready index and the throughput impact
of checkpoint frequency. No benchmark threshold is weakened without a roadmap follow-up.

### Batch publication acceptance

A C23 iterator selects items without a completion timestamp at its pinned initial
commit. Batch one adds timestamps and advances its checkpoint atomically. Batch two
must apply the next pinned solutions to the current dataset successfully, although
batch one's writes changed the iterator query's source. A stale worker replaying batch
one must still be fenced or return the original publication receipt. This distinguishes
batch semantics from F22's changed-input refusal without weakening either contract.

## 9. Delivery phases

Phase 1 supplies the versioned profile, protected ledger, typed library and HTTP
submission, worker leases, atomic publication, idempotency, restart fencing and crash
tests. It can run external collection and analysis workers on `main`. It depends on
no F13 graph view or general commit trigger.

Phase 2 adds the outbox, recurring definitions, C21 transport adapters, restore and
clone recovery workflows and destination authorization tests. Durable delivery is not
advertised until A7 through A10 pass with real restart and receiver fixtures.

Phase 3 integrates selected registered maintenance types, C23 trigger submission,
Python, Node and JVM handles, MCP inspection and the UI's job and delivery pages.
Existing task routes remain compatible and link to durable jobs where one exists.

## 10. Alternatives and sources

A separate queue database would require a second transactional protocol for application
publication. The design instead keeps the ledger in the store's own control keyspace and
writes a publication's records in its commit's log record.

Control-only transitions could also be interleaved with the commits of the write-ahead
log as transactions of their own, so that the store keeps one log file. Every reader of
that log, which includes replay, the commit index, forward and backward history readers,
the torn-tail rule, the change log, diffs, branch bases, backups and the integrity check,
would then have to frame and skip transactions that are not commits, and the business
log would grow with lease renewals and trigger compactions of the index. The separate
control log keeps the business log's commit framing as it is, and §7.1 orders the two
logs by one writer lock and one sequence of frames.
An in-memory queue with periodic snapshots cannot preserve accepted work across a crash.
Exactly-once remote delivery cannot be guaranteed without receiver cooperation. A general
server command runner would create an unrelated execution and credential boundary.

The design was written from the Sparkles transaction and task code, the existing specs
linked above, [RFC 9110](https://www.rfc-editor.org/rfc/rfc9110.html),
[Standard Webhooks](https://www.standardwebhooks.com/) and
[CloudEvents 1.0.2](https://github.com/cloudevents/spec/blob/v1.0.2/cloudevents/spec.md).
Those external references inform HTTP retry handling, event identity and transport
authentication. They do not supply the dataset transaction or lease implementation.
No new runtime dependency is selected by this specification.

## Provenance

This design shares the [evidence and analysis provenance record](shared/PROVENANCE.md#evidence-durable-work-and-maintained-analysis)
with C25, C26, C27, F22 and C22b. The record preserves their common standards
and each profile's adopted and rejected decisions. It does not imply shared
implementation status. This spec's status and Outcome describe its delivery.

## Outcome

Main owns the control checkpoint. A standalone branch backup carries no active
job settings or pending external effects. The [catalog recovery check](../benchmarks/recovery/README.md#catalog-recovery)
restores the notification configuration while a retry remains paused.
Only explicit release sends the retry after its deadline.

Dataset administrators can page through jobs and deliveries, inspect status,
cancel work and retry a job or delivery. The UI derives the retry key from the
failed or cancelled run ID. Retrying that run after a lost response or page reload
uses the same key. A new run has its own retry key.

Embedded Python, Node.js and JVM handles submit and cancel jobs, inspect runs and deliveries and manage recurring definitions. MCP routes the corresponding operations through the authenticated caller. The same handles claim, renew, publish, fail and resume runs and resolve deliveries, as the end of this section records.

Item 339 delivered the generic durable ledger, transactional delivery outbox
and recurring definitions. [Ontology classification](../API.md#automatic-classification)
and [Git sync](F25-git-sync-and-remotes/SPEC.md#outcome) are built-in consumers.
Specialized analysis and batch publication, current-grant fencing, retention
and restore retain the acceptance described below.

Phase 1 shipped for the `quads` kind, with the ledger in the control keyspace of §2.3 and
§7 that roadmap item 933 added. The jobs owner `OwnerKind::Jobs` of the managed-graph
registry owns no graph. Its entry records `jobs.json`, which keeps the definitions at
format 1 and profile 1, and the registry's `hidden` visibility stays reserved and refused.
Enabling jobs raises the dataset reader to 9 through `require_reader`, enables the control
keyspace and then writes `jobs.json` and `managed.json`. `Dataset::jobs()` submits with an
idempotency key scoped to the dataset, the branch, the principal, the definition's name and
revision and the operation kind, over a digest of the canonical payload, the checkpoint,
the sorted input references and the retried run, as §3 says. It claims with a lease
generation, a boot epoch and a bearer token whose SHA-256 verifier is the only durable
trace, renews, publishes the business quads with the publication record, the checkpoint
and the completion state in one transaction, fails with bounded exponential backoff and
jitter within the remaining horizon, cancels, retries and inspects. Every leased transition
rechecks under the writer that the definition exists, is enabled, keeps the run's revision
and admits the worker, and an expired lease enters the retry policy before another worker
takes the run over, as §4.2 requires. A run records the attempts and retry horizon it was
accepted with and keeps that policy when its definition is edited or removed. A lease
operation by a caller with no part in the run answers as for an unknown run. A submission
revalidates its definition against the settings admitted under the writer, pins at most
4096 inputs, and takes its source hold for publication inside the commit. `maxQueued` and
definition concurrency are tracked by the rebuildable dispatch index without the earlier
4096-run scan cap. Claims take the eligible run with the lowest submission sequence. A run's
definition revision is the digest of the definition's canonical JSON, and a run whose
definition changed is not claimed. Input commits are pinned by a source hold under the
run's id and released at the terminal state, and kept while the run waits to retry. A
restart records a new epoch in the ledger before the process admits its first claim,
renewal or publication, and interrupts attempts of earlier epochs into the retry policy.
The HTTP routes of §6 except `deliveries` are served, and the OpenAPI description, the auth
route table and the API reference describe them.

The control keyspace is the core's `control` module and the store's control path. The
store keeps the control state in memory as a persistent ordered map, recovers it at open
from `control.bin` and the frames of both logs, and publishes it with each commit and each
control-only frame under the writer lock. A transaction stages control records through the
owner's capability and reads its own staged records. When it also changes quads, its frame
goes into the same write-ahead log record as the quads, in a log of version 3. When it
changes no quad, the frame is a record of `control.log` and no commit is created, so a
publication whose quads make no net change records the head it follows and
`committed: false`. One writer lock and one frame sequence order the two logs. The writer
is armed while a commit or a frame is between its write and its publication, and an
unwind in that window poisons it, so no control-only frame can follow a commit whose
snapshot was never published. A generation switch checkpoints the control state first and
arms the writer until the new generation is published, and a compaction whose log was
created before enablement is abandoned at the switch and runs again. `control.bin` is
replaced once `control.log` passes 64 MiB. The open replays the frames that follow the
checkpoint, truncates a torn tail of `control.log`, and refuses a gap, a repeated sequence
number, a frame that follows a commit the log does not hold, a lost checkpoint or a lost
log as an integrity error without changing a file. `sparkles check` verifies the same
ordering in its `control` check. A dry run and a bulk commit refuse control records, and
an in-memory store keeps the state without files.

Since the ledger is not in the RDF dataset, query, the Graph Store, listings, statistics,
history, the change feed, commit counts, export, dumps, the text, spatial and vector
indexes, validation, reasoning, merges, live queries and kept views neither read it nor
count it, and none of them subtracts anything. The earlier per-surface exclusion of a
hidden ledger graph is gone. The memory of the control state is the price of that
exclusion. Each record is resident once in the map, the jobs settings' `maxControlBytes`
bounds the state at 256 MiB by default and at most 16 GiB, and a submission that would
pass the bound is refused as `jobs-overloaded` while transitions of admitted runs never
are. Terminal records are collected after 30 days once no recovery record or unresolved
delivery still depends on them.

A backup capture records the control state and the log header under the writer lock. It
renders `control.bin` with an origin that names the captured dataset and commit, copies
the log with the header it had at the capture, leaves `control.log` out and requires the
backup feature `control/1`. A capture taken before enablement holds the old header and no
control file, and restores as a dataset without jobs. The manifest check refuses a backup
whose feature, settings and checkpoint do not go together, and the restore checks them
before it reidentifies the dataset. The first jobs operation of a restored dataset
consumes the origin and pauses every restored run that is not terminal, 256 runs per
frame, before it installs a boot epoch. Until the pausing ends, every transition answers
`jobs-recovering`, and a restart continues the recovery. The pausing also takes runs
that an earlier recovery paused, when the backup was taken of a restored dataset, with a
cursor in the recovery record. It and the epoch recovery add no run to a frame that
already holds 4 MiB of records, which keeps every frame under the 16 MiB limit whatever
the principals' IRIs. `Jobs::resume`
and `POST /$/jobs/{ds}/recover` resume named paused runs for an administrator of the
dataset, and a request that finds the pausing unfinished is refused with
`jobs-recovering` after the pausing ends. The recovery record stays after its last
paused run leaves, so a retry of a restored run joins the paused set whenever it comes. A clone starts with an empty ledger and
the source's settings.

`jobs=copy` copies the job records into a clone, as [§7.3](#73-backup-restore-and-clone)
describes. `Store::clone_to` and `Store::clone_to_memory` capture the control state with
the snapshot and hand it to a rewrite in `crates/sparkles/src/jobs/copy.rs` after the
writer lock is released. The rewrite shares unchanged payloads with the source. It checks
the clone's cancellation and deadline every 256 records or 4 MiB, as the encoding of the
checkpoint does, and once more before `CURRENT` is written. The records count toward the
memory limit of an in-memory clone together with its data and configuration history, and
the checkpoint of a persistent one keeps the free-space reserve. The option is on the
HTTP route, `sparkles clone`, `sparkles dataset clone`, the OpenAPI description and its
generated clients, and the Python binding. The library tests cover A10 for persistent and
in-memory clones, deliveries, recurring jobs, pinned inputs, refusals and cancellation,
and an HTTP test covers the route and the recovery of its clone. Backups of a clone
restored under both identities cover the pins.

The Node.js and JVM bindings take a boolean `jobs` option, which is off by default, on the
clone calls of a dataset and of a catalog. A clone into a directory returns the counts of
the copied records, and a clone returned as a dataset carries them. The web UI's clone
dialog offers the option to administrators of the source on its main branch, explains that
unfinished work waits paused, and shows the counts with the finished clone. It disables the
choice for a partial clone and for one without the inferences. Tests of both bindings cover
the default, the counts, the paused work of the clone and the refused selections.

The core tests cover each crash row of §7.2 that the store owns. They stop at failpoints
before and after the control log append, its synchronization, the publication of a
control-only frame, a commit that carries a frame, each step of enablement, a checkpoint
and a generation switch with a compaction or a bulk commit, copy the dataset as a process
crash leaves it, and reopen it. They also cover a torn tail, an unwind that poisons the
writer, a lost checkpoint or log and frames that contradict the ordering, which are A16,
A17, A23, A24 and A26 for a full capture. The library tests cover A1 to A7, A9, A12 and
A19 in one process, A15 against a store given only the business writes, and A10, A21, A24
and A25 through a backup and its restore. The crash tests rest on the store's write-ahead
log for what happens at a synchronization error or a power loss, which they do not inject,
so A18 is argued by §7.2 and not tested. A20's concurrent reader is argued by the order in
which the control state is published after the snapshot.

Several parts of the design wait for later items. The idle overhead of the control log
and its checkpoints is verified under item 935. Current task records and the C21
operator notification queue remain process-local. The `analysis` kind shipped under
item 899 (`ec06c4577`), while the batch kind is item 900. The bindings shipped under item 901.

Items 902, 903 and 934 landed in `2da17d795` (`2f53c723f`, `07b2e5b6d`).
`crates/sparkles/src/jobs/index.rs` maintains a rebuildable in-memory dispatch index
derived strictly from committed run headers (with periodic 60-second reconciliation),
supporting ready-time dispatch, per-principal queued and retained bounds, cursor-paged
listing across runs and deliveries, server shutdown claim fencing and writer-side
authority publication fencing. Each submitted run records the submitter's effective
graph grants, and claims and publications intersect the worker's current grants with the
submitter's effective grants so a wider-granted worker cannot publish past a narrowed
submitter. `crates/sparkles/src/jobs/retention.rs` collects terminal run families after
the 30-day retention window (`RETENTION_MS`) in bounded control-only frames (at most
128 runs and one quarter of `MAX_FRAME` per batch), rotating past pinned prefixes and
retaining every record still required by active recovery, predecessor chains or
unresolved deliveries while reporting `horizonMs` and `removed`. Item 935 remains open
for the quiet Intel idle-overhead confirmation.

The shared managed-write boundary of §2.3 and §7 is available from C25 Phase 2. Dataset
reader 6 marks `managed.json`, a registry of owners whose graphs ordinary writes cannot
change, and a `ManagedWrite` capability admits an owner's typed transaction. Jobs register
as a second owner kind with its own settings file in the same registry. No commit kind
code is allocated by that boundary.

Phase 2 adds application deliveries to the publication frame. Event UUIDs derive from
dataset, branch, publication operation and event ordinal. Each event's immutable
payload has a digest and a separate record, so scans for work read the compact delivery
headers. The operation digest includes the deliveries when present and preserves its
Phase 1 encoding when absent. The outbox admits up to 16 events per publication and
4096 active or unresolved ordered entries per dataset. Admission overload leaves the
run's lease and its publication eligible for retry. A stream orders events by control
sequence and ordinal, and a dead letter holds that stream until an administrator retries
or discards it. Control-only frames record the lease, retries and acknowledgement.
Delivered and discarded events keep their header and digest and release their payload.
The dispatcher runs bounded batches per dataset outside the scheduler. It sends through
the C21 signed webhook transport under the current grants of the recorded principals.
A pre-send interruption releases the claim without consuming the retry budget. An
authorization refusal under the current policy pauses the event.

A delivery copied from a capture remains fenced by its control sequence and the current
recovery ID until explicit release. This also applies to a subsequent restore of that
dataset. The recovery pass persists the paused states in bounded frames before dispatch.
An interrupted lease consumes an attempt and a retry uses the original event UUID.

The registered execution definitions stay in `jobs.json`. A recurring invocation and its
cursor share a version 1 control record. A future slot, run and operation index are
written in one frame, so a replay or restart cannot enqueue the slot again. UTC cron
and interval schedules support coalescing, bounded catch-up and skip or allow overlap.
The scheduler checks the effective principal at dispatch, starts edits at future slots
and holds restored schedules until an administrator resumes them. The record identifies
the administrator who last changed the schedule.

Profile 2 adds destination references to the existing settings format. Profile 1 remains
readable with its original definition digests. Reader 12 gates profile 2 settings and
new records and is declared by captures that contain them. Reader 12 stores the
configuration history requirement separately in `dataset.json`, so raising the
reader preserves the proofs an activated or imported dataset requires. A clone with profile 2
keeps the destination settings and starts with an empty outbox and schedule ledger
unless it copies the job records.
Item 339 covers Phase 2. Wave D12 (`ec06c4577`) closed item 899 by registering the
`analysis` kind (`KIND_ANALYSIS`) over C26 with F22 unchanged-input and freshness checks
under the writer, dataset reader 13 (`ANALYSIS_READER`), privacy-preserving redacted
cancellation receipts for administrators lacking inspection rights and the background
analysis reconciler. Item 900 remains for batch publication.

Item 901 (`07614bb34`) added the worker operations to the Python, Node.js and JVM jobs
handles and to the generic dataset operation of the C library. The operations are
`claim`, `renew`, `publish`, `fail`, `resume` and `resolveDelivery`, and all of them go
through `crates/sparkles-binding-support/src/services.rs`. They act as the embedded
principal, map a lost lease, a stale version and a publication conflict to the bindings'
conflict error, and return the original receipt for a repeated publication UUID. An
embedded worker claims only `quads` runs, so `analysis`, `classify` and Git sync runs
stay with their own workers. `publish` checks its caller's cancellation and deadline
while it parses, while it waits for the writer and right before the commit. A commit that
published returns its receipt whatever the caller does afterwards. The Rust HTTP client
`sparkles-client` has typed [job methods](P02-rust-client.md#typed-jobs-reports-requests-and-event-streams),
including the worker leases.

Phase 3's first registered maintenance kind is `classify`, which roadmap item 589 adds as
[F24's durable and automatic classification](F24-owl-classification/SPEC.md#durable-and-automatic-classification)
describes. A built-in kind is claimed only by the server's own worker through
`Jobs::claim_builtin`, and `Jobs::claim` skips it, so no external worker can publish its
result. The kind registry refuses a `jobs.json` that defines a kind the release does not
know, which keeps the settings format at 1.

### Roadmap follow-ups

#### Operations and streaming workstream

These phases belong to [ROADMAP](../ROADMAP.md) item 467, the operations and streaming workstream. Each phase gets its own numbered item when it is ready to start.

**Scheduled stored queries and updates.** Run stored queries, updates and notebook runs on a schedule and deliver their results. Recurring reports and maintenance updates need an external scheduler today.

**Kafka and MQTT ingestion connectors.** Ingest streams with offsets and exactly-once commits. No streaming source exists. It depends on item 339.

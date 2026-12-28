# F30: Lease-based automatic primary failover

> **Status:** specified (0.2.0).
>
> **Roadmap:** [item 1821](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation)
> tracks delivery for `0.2.0` as a scoped profile of [F10 §13](../F10-replication.md#13-replication-and-high-availability-design)
> alongside [item 66](../../ROADMAP-DETAILS.md#tier-6-later-operational-completion).
>
> **Landing page:** [README.md](README.md) · **User docs:** [Backup and replication](../../deploy/backup-and-replication.md#replication)

A standby can take over a failed primary only after the old writer has lost the
ability to commit and the standby has proved which history survives. This proposal
bounds the asynchronous loss in commits and offers zero loss of acknowledged writes
when the primary waits for durable follower receipts.

## Scope and guarantees

### Deployment unit

One external lease selects one server to write one persistent dataset's `main`
branch. Each member has its own disk and durable node identity. A second process
opening the same root still needs the existing local exclusion. One server cannot
hold separate leases for different managed datasets in this release. Independent
datasets requiring independent failover use separate groups. This keeps the writer
route unambiguous and leaves room for one cluster lease over a larger catalog.

The minimum installation comprises two Sparkles nodes and an independent lease
service. The service arbitrates ownership and remembers hashes. It holds no RDF
data and never counts as a data voter. Three promotable nodes in separate failure
domains are the recommended topology for continued writes after one loss.

This is an adopted `0.2.0` profile of
[F10 §13](../F10-replication.md#13-replication-and-high-availability-design) under
[item 1821](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation),
with its own four implementation phases. F10 specifies a three-node production topology,
replicated cluster authority and Kubernetes, etcd or Consul.
[F10 §13.10](../F10-replication.md#1310-scoped-020-automatic-failover-profile-amendment-f30)
records the explicit profile amendment for two nodes, immutable pinned configuration in
place of mutable cluster state, conditional object storage, a commit decision per group
and the bounded asynchronous mode. It does not complete F10 Phase 3.

### Recovery objectives

The recovery point objective (RPO) counts successful data commits missing from
the successor. The recovery time objective (RTO) measures time from fault
injection to the first successful write on that successor. A client success
includes a response authorized for delivery before a pause, even if it arrives
after failover. One data commit can contain an arbitrary number of quads.

| Mode | Condition for success | After primary failure |
|---|---|---|
| Existing manual replication | Local durable publication suffices. | Promotion stays manual. The unshipped suffix has no configured loss bound. |
| Automatic asynchronous | A local durable group fits the configured loss budget and wins the conditional commit decision. | At most B acknowledged commits can be lost per automatic transition. A survivor without the required prefix cannot promote. |
| Semi-sync with one follower | The primary and one distinct voter durably hold the exact prefix before the commit decision. | RPO is zero. With only two nodes the survivor must wait for a second durable copy before reopening writes. |
| Semi-sync with quorum | A majority of the fixed data voters, including the primary, durably hold the exact prefix before the decision. | RPO is zero. A three-node group can resume after one loss if both survivors reconcile. |

Automatic operation is opt-in. The proposed `[ha]` table in the existing replication
TOML names the installation UUID, durable node ID, managed dataset, static roster
and policy digests, one backend and its record identity. Each member pins the same
manifest independently. The manifest includes the mode, budget, clock profile,
fence policy, peer addresses, voter identities and bootstrap cut. Local credentials
and the local node ID stay outside the common digest.

The proposed acknowledgement policy uses `--replication-sync=async` by default.
Strict operation accepts `--replication-sync=1` or the quorum setting.

For compatibility the parser accepts `--replication-sync=1-follower` as an alias.
The majority spelling is `--replication-sync=quorum`. The TOML field is
`ha.sync`.

One follower corresponds to F10's proposed ANY 1. If the F10 numeric
option `--sync-replicas` is present, both settings must resolve to the same
count. Unknown or conflicting settings fail validation. A managed root opened
without matching HA configuration stays fenced.

Async requires an explicit `ha.max_loss_commits` in 1 through 128. Strict modes
use zero and reject a positive budget. Changing the roster, mode, dataset,
authority, timing or budget by reload is refused. The first implementation
requires a drained, fully replicated offline transition with a new pinned
configuration and a proven common cut. A restart never resets the budget.
There is no automatic downgrade after a timeout.

### Failure model and exclusions

Processes may crash between any two writes or suspend indefinitely. Messages
can be lost, delayed, duplicated or reordered. A partition can separate a node
from clients, peers and the lease service independently. Storage can refuse a
write, tear an unsynchronized tail or lose a disk. Successful durability barriers
preserve bytes on surviving disks. Replacements start without votes. Safety
requires cooperating members, authenticated peers, a non-rollback linearizable
authority, honest durable storage and independent custody of the installation
identity. Progress requires reachable evidence, capacity and a period of stable
communication.

A backend rollback invisible to every survivor, forged receipts, simultaneous
loss of every required data copy and compromised administrators are outside the
guarantee. Detectable violations enter quarantine. Offline disaster recovery can
report unknown loss. It cannot inherit a zero-loss claim from a new epoch.

The profile excludes distributed multi-master writes, sharded SPARQL joins,
online membership changes, automatic failback, cascading candidates and
cross-dataset transactions. It rejects non-main families, mutable catalog or
access-policy state, mutable followed settings, unsupported encrypted captures,
external job dispatch and writes outside the ordered path. The HA manifest pins
the complete initial settings and authorization state. A mismatch closes serving.
A change requiring replicated authority must first implement F10's authority
quorum, revocation and recovery rules. The two-node profile cannot substitute one
survivor for that quorum.

### Existing implementation boundaries

The baseline is `origin/main` at `6ae612c8015ba74e5de5c79dec9c92a3e9313a04`.
The [replication guide](../../deploy/backup-and-replication.md#replication) describes the shipped
asynchronous path. Its manual controls remain available for unmanaged datasets.

| Component | Existing behavior | Required change |
|---|---|---|
| Runtime replication manager and admin handlers | A dataset role lock serializes transitions. Detached work drains followers even if the caller disconnects. | One HA coordinator owns the transition and reuses the role lock and drain. |
| Core replication | Manual promotion records a pending operation, syncs files, mints a UUID and persists lineage before exposing the role. | Separate staged identity preparation from installation of a selected decision. |
| Primary and follower | The primary supplies captures, canonical hashes and long polls. Followers verify pieces, apply batches and recover missing history with a capture. | Transfer ordered records and prove the exact durable cut. A poll cursor or retention hold proves no durability. |
| Store history epoch | A local generation token detects stale work across adoption and identity changes. | Retain that token for local races. Carry the external fencing epoch independently. |
| Backup repository | Shared and exclusive locks use per-holder objects, listing, refresh and stale-lock handling. | Reuse conditional update and cancellation patterns. Leadership has one permanent record and never uses a list or stale deletion. |

The backup implementation is in `crates/sparkles-backup/src/lock.rs`. There is
no `lease.rs` at this revision. Its fallback to an overwrite on a single-writer
store and its retry with a freshly read version are unsafe for contested ownership.
The [BackupGC model](../../../formal/BackupGC.tla) demonstrates why an admitted
request can complete after its lease has gone away.

## Protocol

### Persistent authority

A compare-and-swap (CAS) replaces a record only if the exact version read by the
caller still exists. A single coordinator serializes all local attempts, including
renewals, commit decisions, releases and recovery. It performs no network work
while holding a store writer, publication or role-state mutex needed by completion.
The following proposed interface belongs under runtime replication. The core
accepts a revocable permit and a decision result without depending on a cloud SDK.

```rust
trait LeaseBackend {
    async fn read_current(&self) -> Result<Observed, ReadError>;
    async fn create_genesis(&self, initial: Record) -> Result<Observed, CasError>;
    async fn compare_exchange(
        &self, expected: &Observed, next: Record,
    ) -> Result<Observed, CasError>;
}

struct Observed {
    creation: CreationId,
    version: OpaqueVersion,
    record: Record,
}

enum CasError { Conflict, UnknownOutcome, Unavailable, InvalidRecord }
```

Only the provisioning principal can create genesis. A serving process never
creates or deletes the record. Backend versions are opaque equality tokens.
Every successful mutation changes a nonce and increments a checked revision.
A repeated value must never restore an old precondition. The version 1 record
has the following logical fields.

```text
format, creationId, clusterIncarnation, manifestDigest, streamId
revision, operationId, fencingEpoch, holderNodeId, holderBootId
promotionPhase, renewalSeq, transferTarget, lastActiveWriter, fenceProofDigest
committedRoster, cohortBarrier, clusterStateRoot, lastCommittedDecision
protectedCut, decidedHead, suffixHashes[], receiptDigest
```

The installation pins a random creation identity and a non-nil incarnation.
The wire field `fencingEpoch` maps to `epoch: u64`. Zero means no HA term.
Each acquisition uses checked addition, including after a failed activation.
Counter exhaustion stops acquisition. A new process uses a fresh boot UUID and
cannot resume its former permit. The record retains the last active writer
through any number of unsuccessful contenders.

The immutable roster, cohort barrier and cluster state root bind versioned
digests of the provisioned membership, authorization and initial data cut. Each
node persists the expected incarnation, creation identity, highest revision and
F10's six floors for epoch, cohort, membership, decision, cluster state and
authority. The holder and boot identity are paired with the epoch. A different
holder in the same epoch, an older field, a missing record or a changed identity
forces quarantine. A delayed local reply superseded by a known newer operation
is discarded and reread. It cannot renew a permit.

A cut identifies the stream, public dataset UUID, lineage digest, term, stream
position, main commit sequence and record hash. The decision names its previous
decision digest, predecessor head, selected fork cut, new identity, winner,
term and proof digests. The compact decision and the data needed to reconstruct
its term marker travel together in the activation CAS. Larger evidence is
content-addressed, durably staged and pinned before selection. Recovery must
verify the chain back to its installed ancestor or use a verified seed.

Use a bounded canonical encoding with exact unsigned integers, fixed-length
digests and rejection of duplicate fields or unknown versions. Limit the encoded
record to 64 KiB, including the suffix hash window. Validate its largest possible
shape at provisioning. Every update preserves unrelated fields. A missing
extension required by a newer reader is a version refusal.

### Backend contracts

| Backend | Read and conditional update | Installation constraint |
|---|---|---|
| S3 | Read the current key and ETag together. Create with `If-None-Match: *` and replace with `If-Match` on that ETag. | Require a strongly consistent endpoint, a unique creation nonce and non-repeating update tokens. Deny deletion, lifecycle expiry, restores and unconditional replacement. |
| Kubernetes | Use a named most-recent GET and an update carrying the observed UID and opaque resource version. | Pin the Lease UID. Store the bounded record in the `sparkles.io/fencing-state` annotation. |
| Google Cloud Storage | Use generation zero for creation and the observed generation as the replacement precondition. | Admit the adapter only after the same conformance suite passes. |
| Azure Blob Storage | Create only if absent and replace against the current blob ETag. | Apply the same record identity, retention and conformance requirements. |

Phase 1 delivers S3 and Kubernetes. The other two rows specify adapter contracts.
An S3 ETag alone does not identify a key's lifetime. A version ID kept for
diagnostics does not add a second condition to an ETag write. If a provider
permits token reuse, cannot prevent deletion and restoration, or loses successful
writes on endpoint failover, it is ineligible. A new nonce in the body and a
no-rewind storage policy are both required. Neither a replicated bucket mirror
nor a cache may answer authority reads.

#### Option B consensus backend compatibility (`0.3.0+`)

The `LeaseBackend` interface requires only linearizable `read_current`,
`create_genesis` and exact-precondition `compare_exchange` over one bounded record.
It does not assume object storage or Kubernetes API semantics inside the failover
state machine, WAL header, fencing permit or `PrimaryFailover.tla` safety model.
A future `0.3.0+` deployment profile (Option B) can therefore supply an embedded
Raft consensus group or an external `etcd` backend implementing `LeaseBackend`
through linearizable quorum reads and compare-and-swap transactions (`mod_revision`
or Raft log index as the opaque version) without changing on-disk formats,
fencing epochs, bounded-RPO windows or semi-synchronous receipt proofs.

For Kubernetes, use `coordination.k8s.io/v1` and omit `resourceVersion=0`.
The standard holder, renewal time and transition count are diagnostic mirrors.
A wall timestamp or a small transition counter cannot encode the authority.
Watches only wake a reader. A recreated UID is fatal even under the same name.

Provisioning tests an isolated key with two conditional writers, a rejected
stale version, a lost response and read-after-write. It also checks the actual
record's identity and access policy. A probe cannot establish a provider's
durability contract. An unqualified endpoint fails closed.

On conflict discard the permit for the attempted operation and reread. A timeout
after sending is ambiguous. Stop dependent operations and resolve by reading the
exact operation ID and selected digest or by observing a superseding decision
with verified ancestry. If the old version remains, race a conditional barrier
against that version to invalidate the in-flight request. Reading the old value
alone never cancels a request. A barrier preserves the old decision and cannot
revive an expired term. Unknown outcomes keep admission closed. Replaying a
mutation against a newer version requires a new validated transition.

### Lease timing and hard fencing

The clock is suspend-aware elapsed time, such as Linux `CLOCK_BOOTTIME`.
A holder renews every three local seconds during activation and service.
Only a confirmed matching acquisition, activation or renewal advances its
deadline, measured from the request start. Increment the renewal sequence even
if wall time goes backwards. Commit decisions alone do not extend service.
A renewal must finish before the previous deadline and its own new deadline.
An expired process can never resume the same epoch.

A contender starts a ten-second timer on receipt of a current read and restarts
it on any version change, renewal or process restart. It rereads the same
version at expiry and uses that version for takeover. A drained transfer to a
named target is the only early handoff. The proposed F10 defaults reserve one
second for drift and two for publication, leaving seven seconds for the holder.

```text
holder horizon H = 10 - 1 - 2 = 7 local seconds
required inequality H / slowest_rate < observation / fastest_rate
7 / 0.9 = 7.78 real seconds < 10 / 1.1 = 9.09 real seconds
```

Reject timing combinations that fail the strict inequality. The inequality
bounds admission under the assumed rates. A stopped clock, a pause after a
check or an outstanding storage request defeats a check followed by an
unconditional side effect. Neither a timeout nor a Pod label fences a writer.

Every group therefore needs an exact-version CAS against the active term to
commit. The successful takeover CAS invalidates all old commit preconditions.
A stale worker can at most append private bytes to its isolated disk. Neither
the replacement nor a follower treats those bytes as a selected commit.
This is the hard fence for the logical history. The new holder must verify the
takeover and the prior writer's exclusion before it opens admission.

The exclusion proof has three permitted forms. A planned transfer records a
durable drain and relinquishment. A deployment with certified clock bounds,
private disks and every public mutation mediated by the decision CAS can use
the expired observation plus the winning CAS. A deployment that cannot establish
those premises requires an independent fence controller to confirm power-off
or durable isolation of the old process from clients, storage and peer traffic.
Clock rollback or known suspension outside the bounds disables timed exclusion.
A deployment subject to undetectable clock stops must select external fencing
from the start.

The controller receives the installation, last active node and boot ID, old
epoch and takeover epoch. It returns a durable authenticated proof bound to
that request, with isolation maintained until fenced re-enrollment. Repeated
requests are idempotent and cannot target a later boot. The winner verifies
the proof before activation. A failed request, a missing proof, a Pod deletion
request or a failed ping gives no permission. If another contender fails while
activating, its successor must still exclude the last active writer.

### Disk formats and crash recovery

The core currently accepts WAL versions 1 through 3 and reader 21. The ordered
family library already defines reader 22, WAL version 4, format 2 replication
records and a version 1 family journal. The store refuses those ordered datasets
today. Connecting the `main` sequencer, recovery, compaction, capture, adoption,
HTTP format 2 stream and record-hash retention beyond the 4,096-entry cache in
[F10 §13.9](../F10-replication.md#139-the-ordered-family-stream) is scheduled in
`0.2.0` as the explicit prerequisite to item `1821` (while broader F10 Phases 2b
and 3 remain in Wave G under item `66`). No implementation may infer a term from
the current manual role or a format 1 commit number.

| File | Proposed HA representation | Recovery rule |
|---|---|---|
| `dataset.json` | Require the next dedicated HA reader after the ordered reader, proposed 23, with family ordering and HA format 1 explicitly enabled. | Check the central format registry and minimum reader before opening for mutation, including the lock file. |
| `replication.json` | Extend the planned ordered format 3 with HA format 4. Store pinned identities, floors, selected decision, installation intent and durable and visible cursors. | Preserve the highest observed floor across swaps. A role string never grants service. |
| `control.bin` | Add a version 2 checkpoint with a checksummed HA section holding the incarnation, installed epoch, holder, decision digest and term cut. | The section materializes the selected term. It grants no permit and consumes no jobs sequence. |
| `wal.log` | Add HA header version 5 over the ordered version 4 transaction encoding. Each generation records its opening epoch and every transaction carries the existing position and hash stamps. | Verify the generation's base term and each transaction against the selected term history. Never patch a live header in place. |
| `family.log` | Reuse the version 1 checkpoint and format 2 term event. | A marker takes one stream position and changes no RDF commit number. Its decision must be selected. |

The 33-byte HA WAL header retains magic and little-endian version in bytes
0 through 11. Bytes 12 through 19 hold the opening epoch, 20 through 27 the
base stream position, 28 through 31 the CRC-32 of the first 28 bytes, and
byte 32 is zero. Bind the full incarnation and base hash through the verified
generation metadata. An empty pre-HA base can have epoch zero only in its
migration intent. Create a fresh HA generation at each selected term boundary. Require its
opening epoch to match every transaction in that generation. Sealed history
retains its original versions.

The transaction stamp in `store/family_log/stamp.rs` already places position,
epoch and incarnation in tag 6 and the record hash in tag 7 under the transaction
checksum. Reject missing, duplicate or misplaced stamps. Extend every forward,
reverse, cold, probe, direct I/O and recovery reader together. The control
checkpoint uses a length-delimited versioned section before the final checksum.
The installed term derives from the selected journal event. A checkpoint may
lag only under an identified installation intent. The observed fencing floor
can exceed the installed term during a failed takeover.

The existing control owner is Jobs. Keep HA metadata outside that owner's
mutable keyspace. Do not append an independent control transaction for a term.
Rebuild a lagging checkpoint from verified selected history. Preserve local
floors outside incoming capture data and compare them before every replacement.
A checkpoint from another member cannot confer its local boot identity.

Enable the profile only on quiescent, verified roots with a recoverable backup.
Persist the migration intent and reader floor before any incompatible bytes.
Stage and sync each replacement, rename it atomically and sync its parent
directory. Finish with the complete root marker. Recovery completes a provable
intent or quarantines the root. Unknown versions, unexplained missing headers,
gaps before a proven durable cut and conflicting digests refuse open. Downgrade
requires a separate verified export and import. Ordinary opens never upgrade
unmanaged data.

A restart begins with a closed gate and zero deadline. Reconstruct the local
durable prefix using the ordered recovery rules. Reconcile pending replication
batches, generation adoption and promotion intents before exposing a snapshot.
A complete WAL tail may have survived without a decision. Hold it privately
until the authority resolves it. If the authority selected a longer prefix,
retrieve and verify the missing bytes or stay unavailable. Never publish on
the strength of a successful local replay alone.

### Commit admission and publication

The existing group leader writes and syncs a sealed prefix, then publishes
without reacquiring the writer mutex. A solo persistent write also uses that
coordinator. Integrate the permit with the existing family gate, the store's
role checks, group tickets and shared publication tail. HTTP middleware provides
early refusal. Offline tools, bindings, background tasks and direct store opens
must encounter the same engine gate.

A permit binds the opening, installation, holder, boot, epoch, mode, local gate
generation and deadline. At each check the gate must still be open under the
same active decision, the term must match the observed floor, and elapsed time
must be strictly below the deadline. A cancellation or an expired permit cannot
be refreshed by another process. The coordinator can extend the matching live
term only through a confirmed renewal.

1. At admission validate the permit, covered operation and available budget.
   Reserve the whole group's capacity across queued and in-flight requests.
   Reject overflow before allocation. Cap a sealed group to available credit.
2. Before writing any WAL bytes recheck every ticket and stamp the contiguous
   range. Drain or reject a mixed term. Sync data, vocabulary, annotations and
   required side files through the existing buffered or direct durability path.
3. After the local fence recheck the permit. Keep the range private. Release
   locks needed by renewal, peer completion or freeze. Wait for earlier ranges
   and, in strict mode, the required receipts. A bounded coordinator owns the
   range even if the client cancels.
4. Recheck the permit and CAS the active record from the exact predecessor to
   the new head. Preserve the renewal deadline. Only a matching successful CAS
   selects those bytes. A renewal that changed the version requires revalidation
   of the whole predecessor, epoch and holder before another attempt.
5. After confirmation recheck before publication, including each resumed
   group prefix. Advance the snapshot, control state, indexes, feeds, callbacks
   and tickets in order. Recheck immediately before success handoff. A late
   failure after selection leaves an uncertain client outcome and a recoverable
   decision. It cannot roll back that decision.

A later group may sync while its predecessor publishes. It cannot overtake an
undecided group. A sync failure poisons the affected range and later tickets.
A lost permit closes the gate atomically before draining. No lock held by a
drainer may be required by the publication it awaits. A solo path that retains
the writer mutex must hand its private range to the same coordinator before
waiting on peers. A generation switch can compact only a pinned public cut.
Until supported, reject bulk replacement, patch paths bypassing the gate,
control-only writes and administrative mutation before any side effect.

Direct primary reads, streams and each output chunk recheck the active grant.
A pause after final authorization can delay a packet. It cannot authorize a
new operation. A stale local snapshot after a pause stays unreachable through
a closed serving gate. A stale request arriving at a former primary receives
`503 primary-fenced`. A healthy read replica retains `403 read-replica`.

### Bounded asynchronous loss

Let P be the protected cut, D the authority's decided head, and B the configured
loss budget. The record carries the hash of each data position after P through
D. Only main data events occur between term boundaries in this profile. Every
activation starts a new window at its term marker. The following rule applies
to a group of k prospective data commits, including outstanding reservations.

```text
P is a verified prefix of D
0 <= D.commit_seq - P.commit_seq <= B
admit only if D.commit_seq - P.commit_seq + reserved + k <= B
candidate C must satisfy P <= C <= D on that exact hash chain
```

The primary need not wait for a follower on each data commit. As followers
catch up, authenticated durable receipts for a contiguous selected prefix allow
the coordinator to advance P by CAS and trim the window. One other eligible
durable identity suffices for this mode. A stale progress report, applied
counter or age estimate cannot release credit. A new decision atomically
appends all of its hashes. Never trim a hash before its floor advances.

When credit runs out, new writes return `503 replication-lag-limit`. Renewal
and replication continue. A single survivor can use up to B new credits after
activation, then needs another durable member. The activation cut itself is
mandatory on all future transitions even when only one copy survives. If that
copy is lost, promotion waits for recovery. The bound limits loss per transition,
without promising an elapsed-time bound or continued availability.

For example, with P at commit 100, D at 104 and B equal to four, a standby
with the verified hash at 102 can replace the primary. The decision records
103 through 104 as excluded and protects the new term at 102. A standby at 99
cannot promote. An old receipt for 103 paired with its dataset UUID resolves
to a lineage conflict even if a new commit later receives number 103.

### Optional semi-synchronous receipts

For M fixed voters, let N count required followers. One-follower mode uses
N equal to one. Quorum uses `N = floor(M / 2)`. A decision requires
N plus one distinct durable copies including the primary. A recovery set has
at least M minus N distinct frozen members of the prior cohort, including the
candidate. Every such set intersects every successful write set because their
sizes sum to M plus one. It still takes N plus one durable installations of
the selected baseline to reopen writes. Recovery intersection alone cannot
satisfy this second condition.

For M equal to two, both spellings require both disks for success. The survivor
can fence the old term and identify the complete cut but waits in activation
for another eligible copy. For M equal to three, both modes need two voters
to recover and two to serve. For M equal to five, one-follower mode needs
four to recover and two to serve. Quorum needs three for each. This profile
permits even sizes with reduced availability and makes no F10 three-node
availability claim for a pair. A returning voter can join the restricted
recovery channel while the winner is still activating. It verifies the
activating term, installs the selected predecessor and stages the proposed new
baseline without needing a client-ready writer. An empty replacement cannot
assume the identity of a lost disk. Permanent loss of one disk in a strict pair
requires a verified offline replacement before write service resumes.

Stream the private durable prefix over a bounded, mutually authenticated peer
channel independent of public long polls. A follower verifies the current
holder, epoch, cohort, previous hash, canonical payload and all dependencies.
It synchronizes the WAL, side files and recoverable cursor before returning
a receipt. It pins prepared bytes across restarts until the decision resolves.
A receiver freeze and receipt issuance share serialization with apply and
durability completion. Neither a TCP acknowledgement nor in-memory apply counts.

A receipt binds one durable voter to the following F10 tuple, with the stream
ID, holder boot ID and configuration digest in the authenticated envelope.

```text
(clusterIncarnation, fencingEpoch, cohortVersion, holderNodeId,
 datasetId, lineage, streamPos, recordHash)
```

Deduplicate by pinned durable identity. Reject replay across terms or cohorts,
partial coverage and non-voters. A receipt for the end of a group covers the
whole verified contiguous prefix. Before the decision CAS retain the matching
evidence with the staged range on the required copies. A strict CAS sets P
and D to the same cut and binds the evidence digest. Followers publish only
through a verified decision. Reads, captures, change feeds and success
responses cannot cross that cut, including after restart.

The proposed sync timeout is five seconds by default and configurable through
`ha.sync_timeout_ms`. Expiry after local durability returns `504` with an
uncertain outcome, term, dataset ID, position and hash. Stall later writes with
`503 replication-sync-stalled` until the whole prefix is selected or a new
term conclusively excludes it. Never convert uncertainty into an async success.
An authenticated lookup by the complete receipt returns selected, pending,
excluded or unknown. A timeout alone gives no safe basis to resubmit a
non-idempotent update.

### Election and promotion

The coordinator distinguishes acquiring a term from opening the writer. The
following transitions show where service can resume.

```mermaid
stateDiagram-v2
    [*] --> Fenced
    Fenced --> Following: Verified common prefix
    Following --> Candidate: Unchanged lease observed
    Candidate --> Following: Lost CAS
    Candidate --> Activating: Won next epoch
    Activating --> Installing: Selected one decision
    Installing --> Primary: Verified installation and permit
    Primary --> Fenced: Loss, expiry or drain
    Activating --> Fenced: Lost authority
    Installing --> Fenced: Crash or expiry
    Fenced --> Diverged: Unresolved suffix
    Diverged --> Following: Verified repair
```

Only the final local transition enables writes. A remote active record may
therefore coexist with zero serving primaries during recovery.

1. Provision a verified identical seed and immutable authority on every initial
   voter. The installer seals the roster, manifest, cut and creation identity
   in one genesis-ready CAS. An empty disk or absent object cannot elect itself.
   The first acquisition uses the normal activation path.
2. On suspect contact loss, keep observing the authority. After the required
   unchanged interval, gather signed durable cuts from reachable eligible
   voters for a bounded selection interval, proposed one second. Reject
   paused, divergent, partial, unseeded, stale beyond the configured limit,
   incompatible or explicitly ineligible members. An unknown live head cannot
   be replaced by zero lag. Compare to the frozen authority revision.
3. Verify the last selected decision, ancestry, covered data, complete settings
   and policy. Ignore unselected private tails. Rank the highest comparable
   `(epoch, commit_seq)`, then stream position, then smallest stable node ID.
   The epoch here is the installed selected term of the data. Observing a high
   fencing floor confers no preference. A tie with different hashes requires
   proof of the selected branch or quarantine.
4. Prefer the highest reachable eligible follower and apply bounded jitter
   before contention. Record unreachable peers. Disjoint partitions cannot
   prove a global maximum. A contender with a known better eligible peer
   defers to it or catches up first. Only an exact-version CAS can win.
   It increments the epoch, sets the new holder and boot, sets renewal sequence
   one and enters `activating`, preserving D, P and the prior decision.
5. Verify hard exclusion and renew while reconciling. Each contacted peer
   independently reads the winning record. Close old admission, drain or
   reject earlier append, sync, publication and receipt work, persist the new
   floor, then return one immutable pinned cut. Never acknowledge a freeze
   before that barrier. Recovery reads remain possible while client service
   is closed.
6. Reconcile the pinned authority and roster first. Recheck the best eligible
   data cut after freeze and pull any missing verified prefix. Async selects
   the greatest available cut within the recorded window. Strict recovery
   freezes the required set and reconstructs exactly D, including evidence.
   If the winner cannot reach the best proven cut or a required ancestor,
   withhold activation. Freeze never makes an unselected suffix authoritative.
7. Stage a fresh public UUID and lineage map, fork sequence, fork position and
   hash, previous decision link and exclusion interval. Compute the decision
   digest before encoding its term event to avoid a circular hash. Stage the
   decision, term marker and data on the winner for async or on N plus one
   voters for strict. Sync all staged evidence without changing live identities.
8. One CAS selects the decision, new active writer and initial P and D at the
   new term marker. Increment the renewal sequence. A lost reply recovers the
   exact selected map. A loser discards only unselected staging after proof.
   The term start follows the fork by one stream position. The next RDF
   commit follows the fork by one commit number.
9. Under the detached role transition, stop and drain the old follower, install
   the selected marker, identity map, checkpoint and generation, persist the
   catalog and role, then clear the intent. Revalidate the active permit and
   open the gate last. A failed catalog save blocks service. Repoint followers
   only to the roster endpoint of the verified holder.

A crash before selection leaves the last decision intact. A later contender
uses a higher epoch even if the interrupted term never served. A crash after
selection requires idempotent installation of that decision before any later
fork. A restarted winner also needs a fresh term. Incomplete local work is
never evidence of selection. Long catch-up renews the activating term without
advertising a writer.

### Demotion and rejoin

At expiry, a higher epoch, an identity conflict or an unresolved authority
failure, revoke permits and remove writer readiness first. Cancel pending
work, drain, persist the floor and the demoted role, and close primary streams.
An unreachable backend grants no peer-based extension. A failed local role
write poisons the opening and preserves the closed gate. On startup a persisted
primary role has no effect on that gate.

A returning member obtains the decision chain and walks from its last verified
common ancestor. Clip at the first missed fork, even if a later term reached
a larger sequence. Verify hashes beyond the existing 4,096-entry cache from
retained records, checkpoints or a verified capture. A missing hash is unknown.
Compare identity, position, lineage and hash before reusing a local prefix.

| Local history | Action | Evidence retained |
|---|---|---|
| Exact prefix of the winner | Adopt the selected lineage and resume verified follow. Use a verified capture if history has expired. | Keep local fencing floors and the installed decision. |
| Strict suffix conclusively excluded by the selected decision | Automatically rewind from an exact retained checkpoint and replay, or use a verified staged reseed. | Require F10's strict prefix proof and retain the old directory. |
| Possibly acknowledged async suffix or ambiguous divergence | Latch `diverged`, keep the member read-only and out of elections, and prepare a comparison for salvage. | Preserve the original data until explicit reconciliation and reseed authorization. |
| Conflicting protected prefix or missing decision | Quarantine without attempting a destructive repair. | Retain both histories, the last good decision and the failure report. |

A strict prefix proof binds the previous cohort and decision, the frozen
identities and cuts, the reconstructed D, the staged copies and the selected
activation digest. Check each proof against the authority chain. Since every
strict success required a prior data CAS and every strict transition retained
all of D, a suffix outside that chain could not have been acknowledged in
strict mode. A gap in that argument, including any intervening async term,
requires salvage review.

Automatic rewind builds a separate root. It reconstructs the WAL, vocabulary,
catalog, annotations, blank-node counter, history, control state, derived
indexes and cursors at the same cut. Never truncate a live WAL in isolation.
Use the follower's verified staging and retained replacement path with an
intent covering both directory names, the old floor and the target decision.
Revalidate the decision after download and drain. Sync both rename boundaries
and recover either complete root on restart. Disk exhaustion leaves the source
intact. Validate the replacement before enabling follow and restore any
intentional pause.

For managed roots the existing online and offline promote commands cannot
bypass election. Demote becomes a coordinated drain. Follow is restricted to
the selected upstream. Reseed requires a verified replacement and explicit
salvage approval for exposed suffixes. Arbitrary role setters, restoring an
old snapshot in place and disabling HA by removing its config are refused.
Existing `minCommit` reads should carry `Sparkles-Dataset-Id`. A request beyond
a known fork returns `409 commit-not-in-lineage`. A bare sequence number cannot
distinguish two payloads at a reused position.

### Deployment and operations

The current Helm chart has a single replica, ordered Pod startup, a general
Service and a headless Service publishing unready addresses. Its startup and
liveness probes use `/$/ping`. The HTTP router has no `/$/live` route at the
baseline. Add that route as a compatibility alias of the process probe with
the same authentication and drain behavior. Preserve existing clients and
single-node defaults.

| Probe | Success in HA | Failure |
|---|---|---|
| `/$/live` and `/$/ping` | The process can answer, even during election, catch-up or lease outage. | An unresponsive process fails liveness. Loss of ownership alone never restarts it. |
| `/$/ready` | The server passes existing startup, opening and drain checks and can serve its configured traffic role. | Return 503 during boot, transition, quarantine or drain. This endpoint alone never selects a writer. |
| `/$/ready/member` | An installed healthy primary or caught-up voting standby satisfies membership, authority and health checks. | Return 503 during activation, loss of authority, divergence or maintenance. |
| `/$/health/primary` | The managed writer gate is open, the permit is live and a write can be admitted under the configured durability policy. | Return 503 on expiry, stall, exhausted credit or insufficient voters. |
| `/$/ready/{ds}` and replica health | Existing lag, pause and contact checks pass, with a verified public cut and applicable read authority. | Unknown freshness fails closed. A voter may be healthy while client reads are disabled. |

Keep protected client reads on the primary in this profile. A standby can
contribute to disruption safety without serving protected results. A failed
write probe under backpressure never starts a competing election while a lease
is renewing.

#### Kubernetes packaging

Add opt-in HA fields to the chart values and schema, with separate static
manifest, credential and peer TLS mounts. Require distinct persistent claims
per ordinal, parallel Pod management, topology spread and stable peer DNS
through the existing headless Service. Reject a shared existing data claim,
ephemeral data, mixed format support and a missing installation ID. An ordinal
is an address, never evidence of prior voting rights.

An installation job or an external provisioning step creates the persistent
Lease once. Keep it outside release deletion and rollback. The runtime Role
grants only get and update on the named Lease. Optional list and watch use
the same resource name with a matching name field selector. No runtime
create, delete or Pod patch permission is required. Use a projected API token
only where needed. Keep installation credentials and fencing credentials
separate. For object storage grant only current reads and conditional writes
on the authority key to members.

Use the process probe for startup and liveness and the member probe for Pod
readiness. Configure a disruption budget of two healthy members for three
voters. A strict pair needs both for uninterrupted writes. Voluntary maintenance
of a pair therefore requires a planned outage or a qualified additional voter.
Roll one standby at a time and transfer leadership before draining the writer.

Offer a primary-only Service with the release selector and
`sparkles.io/role=primary`. A dedicated controller reads the current decision,
compares the member and Pod UID and checks the primary probe before applying
that label. It removes stale labels first and retries conflicts from fresh
reads. Give the controller narrowly scoped Pod get and patch permissions for
the managed names. With the controller disabled require a proxy or Gateway
checking primary health. The general Service must never send writes to every
member. The headless Service remains for peer discovery. Test stale endpoints,
cached DNS and open connections directly against the old writer.

Add a new Kustomize base and HA overlay under `deploy/kustomize`. Keep the Lease
outside routine apply or prune. Render the same role, probes, projected
identity, stable addresses and per-Pod storage as Helm. Compare both rendered
plans against the server configuration and reject drift in selector or policy.

#### NixOS and recovery procedures

Extend `services.sparkles.replication` in `nix/module.nix` with HA enablement,
a pinned manifest path, node identity, sync mode, budget and backend reference.
Continue passing the replication config and peer roster files. Keep keys and
tokens in runtime credentials outside the Nix store. Validate conflicting
static upstream options and writable paths at evaluation and startup. Keep
the readiness oneshot independent of restart policy. A local proxy routes
writes by the primary probe. A fence controller must remain reachable outside
the failure domain it isolates.

The operating guide must include the following procedures and their stop
conditions.

1. For initial enrollment, quiesce the source, verify backup and seed hashes,
   provision identities, validate backend semantics and confirm one active
   decision and one writable endpoint. Keep original data until a recovery
   drill succeeds.
2. For planned switchover, close admission and drain tickets, receipts and
   ambiguous operations. Verify the target holds all of D, persist a local
   irrevocable drain and CAS a named transfer. Require the target to select
   the full cut through normal activation. Refuse a lagging target.
3. During an outage, compare authority revision, clock budget, gate reason,
   selected cut and frozen members. Restore backend access or missing evidence.
   Never delete the Lease to force an election. A live process with a closed
   gate is a valid outcome.
4. On rejoin, compare the first missed fork and inspect excluded receipts.
   Preserve a potentially acknowledged suffix, compare it with the successor
   using the existing diff workflow, reconcile required changes explicitly
   and authorize retained reseed. Verify the reopened cursor before routing.
5. After authority loss or rollback, isolate the old service and all old
   writer credentials. Verify the surviving cut independently. Provision a
   fresh incarnation through quarantined recovery and report any unprovable
   loss as unknown. Never restore an old authority snapshot into live service.

Expose the holder, epoch, phase, renewal time remaining, last confirmed
revision, decision digest, P, D, local durable and visible cuts, outstanding
credit, required and available voters, exclusion proof status and transition
reason through authenticated replication status. Count conditional conflicts,
ambiguous results, refusals, receipt timeouts, excluded commits and reseeds.
Measure time in detection, fencing, reconciliation, installation and routing.
Keep operation IDs and hashes in audit records, outside metric labels. Alert on
zero writers beyond the target, contradictory writer reports, repeated
fencing, lost authority, exhausted credit and unresolved divergence.

## Verification and delivery

### Mandatory X20 model

Add `formal/PrimaryFailover.tla` and its configurations to the
[X20 gate](../X20-formal-verification/SPEC.md#acceptance-gates) before enabling
any automatic transition. Model actual operation attempts separately from
backend execution and reply delivery. A single variable containing the current
owner would make an exclusivity check tautological. Track independently usable
permits, pending operations and observable results on each node.

Use separate finite configurations for two and three nodes, async budgets
one and two, and strict mode with one required follower. Add a five-voter
quorum projection covering distinct receipts and recovery intersection.
Bound the main runs to three acquisitions, two distinct payloads per term,
one outstanding CAS per sender, a delayed duplicate, one pause and one crash.
Use a separate two-crash run for consecutive interrupted activations. Use
fixed scenario schedules where needed to bound the product and declare every
restriction. A payload ID is unique to an attempt even when its sequence
number is reused. A symbolic hash is the full parent-linked payload identity.

Use the following variable tuple. Node-indexed variables are total maps.
An absent value is `None`. A cut is a sequence of data and term identities.
The operator `Data` projects just the ordered data identities and `Prefix`
compares actual contents. The history variables are independent test oracles.

```text
VARIABLES
  lease, now, rate, local, up, paused, links, boot, role, permit, floor,
  seen, pending, replies, stage, disk, visible, installed, frozen, receipts,
  excluded, decisions, accepts, successes, protected, losses, faults

lease      = [creation, incarnation, rev, epoch, owner, ownerBoot, phase,
              renewal, lastActive, manifest, decision, P, D, window, op]
now        = bounded real tick index
rate[n]    = 9, 10 or 11 local units per real tick
local[n]   = elapsed local units, independent of wall time
up[n], paused[n] = process state
links      = allowed directed node, client and backend deliveries
boot[n], role[n] = boot generation and local transition state
permit[n]  = [boot, epoch, holder, validUntil, open, revoked]
floor[n]   = [incarnation, epoch, holder, revision, decisionEpoch]
seen[n]    = [rev, renewal, localReceiptTime]
pending[n] = [kind, op, expectedRev, boot, epoch, start, parent, cut, evidence]
replies    = bounded bag of delayed outcomes tagged by sender, boot and op
stage[n]   = [ticket, payload, term, phase, preparedDecision]
disk[n]    = [durableCut, privateTail, installationIntent, proof]
visible[n] = public cut installed locally
installed[n] = [decision, identityMap, term]
frozen[n]  = [epoch, pinnedCut, voter]
receipts   = set of [voter, boot, term, cohort, lineage, position, hash]
excluded   = set of [oldBoot, oldTerm, newTerm, proofKind]
decisions  = ordered selected forks with predecessor, winner and term marker
accepts    = ordered successful data CAS events with actual issuer and parent
successes  = set of authorized client results, including delayed handoffs
protected  = oracle sequence of irrevocable data payloads
losses     = per-transition pairs of predecessor data and surviving data
faults     = remaining bounded fault budgets and queued duplicate requests
```

Initialize all voters at the same empty durable genesis, with closed permits,
no pending work, no successes and a sealed genesis-ready record. Model the
static roster as a constant. Seed an established primary only by executing
the normal acquisition and installation actions. A strict receipt represents
a complete verified durable prefix. Model torn bytes and group ordering through
the existing CommitRecovery and GroupCommit checks, then connect their
successful durability events to this model's sync boundary.

Each real tick advances even paused nodes' suspend-aware clocks. Use ten
units per nominal second, 70 for the holder and 100 for the contender.
A separate external-fence run allows a stopped guest clock. Cap elapsed values
only after relevant deadlines have expired. Model wall steps independently of
elapsed time. A stopped process cannot issue a new action, but its queued CAS
can still execute. A restarted node loses volatile permits and retains disk,
floor and installed evidence.

Split the transition relation into these action families. Within a family each
named action is separately schedulable. Model request issue, conditional
execution and reply delivery at distinct steps for every CAS.

```text
Tick, WallJump, Partition, Heal, Pause, Resume, Crash, Restart
Observe, Expire, Revoke, Drain, ConfirmFence, Freeze, Pull, StageDecision
SendAcquire, SendRenew, SendActivate, SendRelease, SendBarrier
Admit, Append, Sync, SendPrepare, PeerSync, IssueReceipt, SendCommit
ApplyCAS, Conflict, DelayReply, LoseReply, Deliver, Resolve, Install
Publish, AuthorizeSuccess, DeliverSuccess, Reject, Rewind, Reseed
```

At backend execution compare the captured creation identity and version with
the current record. A successful takeover revokes the previous ability to
decide. Activation consumes a verified exclusion and a staged prefix. A delayed
reply cannot change an expired permit. Retain the original request start
in the reply and test the deadline against that value independently of the
permit stored by the implementation. Freeze serializes with peer sync and
receipt emission. The oracle records each accepted issuer, fork and response
at its actual transition. It never reconstructs past successes from the
current lease.

### Safety and progress checks

Derive the enabled writer set from each local role, permit, installation,
boot, clock and physical isolation. Do not filter that set by equality with
the global owner. In the stopped-clock profile a proven external
isolation removes the old writer from service. Check actual CAS behavior in
addition to this set.

| Invariant | Observation point | Required predicate |
|---|---|---|
| `SingleActiveWriter` | Gate changes and decisions | At most one node has a usable local write gate. Every accepted data decision was issued by the then active owner and boot at the then current epoch. |
| `MonotonicCommittedHistory` | Commit and activation | The protected data sequence only extends. Within a term each accepted parent equals the previous head. Each fork preserves the prior protected sequence and advances the selected epoch. |
| `BoundedRPO` | Async activation | At every async fork the surviving data is a prefix of the predecessor, with at most B removed payloads. No removed payload reappears as an inherited commit. |
| `DurableCommitSurvival` | Success and recovery | In strict mode each authorized success has the required distinct durable evidence and its entire data prefix survives every later selection, installation and public recovery. |
| `NoSplitBrainDivergence` | Decision and publication | A term and position select at most one payload. Every public cut follows the selected ancestor chain, subject only to an explicit async exclusion. An excluded suffix cannot become a new parent. |
| `InstalledBeforeServing` | Local admission | A usable gate requires an installed decision, matching durable identity and floor, an unexpired request-based deadline and completed exclusion. A restarted node starts closed. |
| `FrozenCutStable` | Freeze and receipt emission | Once a peer pins its cut, no old-term append can advance that cut or generate a new durable receipt. |

The following predicates specify the core comparisons. Here `Before` and
`After` project the two cuts captured at a fork, `Prefix` includes equality
and `Active` uses the local checks above.

The set `Authorized` contains data prefixes at success handoff. A strict
decision keeps its entire prior data history, including a selected group
whose caller saw a timeout.

```text
Cardinality({n in Nodes : Active(n)}) <= 1
Prefix(protected, Data(lease.D))
forall f in losses:
    Prefix(Data(After(f)), Data(Before(f)))
    Len(Data(Before(f))) - Len(Data(After(f))) <= B
strict => forall a in Authorized: Prefix(a, Data(lease.D))
forall x,y in accepts:
    sameTermAndPosition(x,y) => sameParentAndPayload(x,y)
```

Check monotonicity with previous values retained in the decision and acceptance
histories. Advance the independent protected oracle on verified floor advances
and selected forks, and on every strict success. Check the oracle against
each selected cut. Do not assert preservation of every async acknowledgement.
A disconnected stale disk may contain a different private suffix. Check
authorized public transitions separately from raw disk equality. Count a late
response at authorization and verify its payload at delivery.

Require reachable witnesses for successful writes, competing contenders, a
nonzero permitted async loss, strict survival after a primary crash, withheld
promotion, a completed reseed and a second promotion. Under stable delivery,
available authority, a valid exclusion path and enough durable members, require
a bounded recovery witness through first success. No unconditional liveness
claim follows from a bounded safety search.

### Fault seeds and parity

Run each scenario with the correct protocol and again with exactly one seeded
defect enabled. Pin the shortest deterministic action sequence and terminal
observation after the first reviewed run. The following are required failure
classes.

| Scenario | Seeded defect | Expected failure |
|---|---|---|
| Partition isolates the primary from authority while clients still reach it. | Accept a local publication as a decision after lost contact. | `SingleActiveWriter` |
| Pause the holder beyond expiry, win takeover and resume before publication. | Reopen the obsolete local permit from a delayed renewal. | `InstalledBeforeServing` |
| Run a slow holder and fast challenger, then repeat with a stopped guest clock. | Let the holder serve to the full observation horizon or omit required external exclusion. | `SingleActiveWriter` |
| Two followers read one revision and send concurrent takeovers. | Accept a stale CAS and let both install different decisions at one epoch. | `NoSplitBrainDivergence` |
| Crash between activation and local identity installation. | Serve directly from a persisted role before installing the decision. | `InstalledBeforeServing` |
| Crash a successor again after a second fork. | Clip only at the newest fork and restore an excluded payload. | `NoSplitBrainDivergence` |
| Stop the follower at the credit boundary. | Permit one extra commit and select the oldest surviving cut. | `BoundedRPO` |
| Lose a strict primary during follower sync. | Count an unsynced or duplicate receipt as a second durable voter. | `DurableCommitSurvival` |
| Delay a prior-term receiver append past freeze. | Issue a receipt after the pinned cut has been returned. | `FrozenCutStable` |

For each bad configuration isolate the intended invariant and require the
corresponding good configuration to exercise the same schedule. Include a
lost successful activation reply, a CAS still in flight after an old-value
read, a changed Lease UID, a stale ETag, a primary isolated only from followers
and a crash on either side of each directory rename in implementation tests.

Extend [the checker](../../../scripts/check-tla.py) to run multiple good
configurations of the same module. Keep the pinned Everystate 0.4.13 and TLC
2.19 jar digest from the [formal guide](../../../formal/README.md). Both
checkers must exit zero on good models, exhaust the search and match reviewed
generated states, distinct states and depth exactly. Record measured counts
only after a complete run. Both must exit 12 on every mutant with the same
named invariant and pinned action trace. An unexpected error or a timeout fails.

Extend [the trace gate](../../../scripts/check-tla-traces.py) with fresh Rust
JSONL observations of gate state, request version, sync, frozen cut, selected
hash, installation and result. Require the complete action sequence and final
state before Everystate conformance replay. Reject every proper prefix and a
mutated terminal observation. Store checker logs, reproducible fault seeds,
packet schedules and reopened disk evidence in `.artifacts`. Run the existing
mise task as a blocking CI gate whenever a covered protocol or format changes.

```sh
mise run test:tla
```

### Implementation phases for 0.2.0

#### Phase 1. Authority, formats and fencing

Implement the backend contract, S3 and Kubernetes adapters, deterministic clock
and conditional store simulator under runtime replication. Add HA configuration
validation and a closed-by-default permit to the core family gate. Build directly
on the `0.2.0` [F10 §13.9](../F10-replication.md#139-the-ordered-family-stream)
`main` ordered-family integration prerequisite (scheduled in `0.2.0` ahead of
item `1821`). Update the central format registry, WAL stamp readers, checkpoint
codec, replication metadata, group coordinator, publication and recovery together.

Deliver the full X20 model including strict receipts before enabling a writer.
Require checker parity, seeded counterexamples and live traces for the
implemented boundaries. Exercise stale conditional requests against real
backend fixtures, torn writes, unknown-version refusal before mutation,
direct and buffered paths, old binaries, startup without configuration and
every group pause boundary. Preserve unmanaged format and behavior tests.
A simulated election cannot enable production failover in this phase.

#### Phase 2. Automatic transitions and fault injection

Extend the replication manager, admin and CLI paths, follower drain and
staging, primary stream and core role transitions. Add a bounded candidate
exchange, freeze and recovery RPCs, the hard-fence proof interface, automatic
demotion, decision installation, async credit enforcement and retained repair.
Implement status and error schemas, probe handlers and receipt lookup.

Drive two and three real stores through a deterministic transport and clock
harness. Extend the core replication simulation, model checks and HTTP runtime
tests. Run NixOS VM faults corresponding to the applicable F10 V3 cases.
Interrupt each promotion and replacement step, pause inside sync, race
cancellation with role transitions, lose two consecutive candidates and
exercise history beyond 4,096 records. Compare recovered quads, metadata,
lineage and every acknowledged payload with the external decision history.
Require successful takeover where eligible and explicit refusal elsewhere.

#### Phase 3. Deployment and operational qualification

Update Helm templates, schema and example values, add the Kustomize deployment
and extend the NixOS module and VM tests. Update deployment rendering and
parity checks. Test installation, accidental recreation, least-privilege
updates, unready peer discovery, label drift, stale connections, volume loss,
planned drain and restart with a reused ordinal. Run the operator procedures
on both backends. A partitioned writer must refuse direct requests even with
the old label still present.

Document setup, health, salvage, rollback limits and incident response in the
replication guide. Update API and usage references, feature matrix, roadmap
and benchmark reports with measured evidence. Keep automatic operation
disabled until phases 1 through 3 pass for the selected deployment.

#### Phase 4. Semi-synchronous acknowledgement

Enable receipt collection and strict recovery on the same ordered stream,
permit, CAS and promotion code. Add the proposed CLI spellings, timeout and
status fields with API compatibility tests. Verify missing, repeated, stale
and cross-dataset receipts, cancellation after sync, partial groups, follower
freeze races, evidence retention through compaction and unresolved timeout
recovery. Extend live X20 conformance through every strict action.

Require zero lost authorized results across every admitted failover and zero
public observations beyond the selected prefix. Prove by test that a strict
pair blocks when alone, a qualified three-node group survives one loss, and
a stale replacement gains no vote. Run the five-voter intersection cases for
both modes. No release may advertise zero RPO for manual or async replication.

### Release evidence

Keep existing F10 differential and conformance tests, recovery tests and
X20 gates. Run targeted Boxington tests, the changed-package fast gate,
deployment checks and independent review before the batch gate. Include
the outstanding F10 Phase 2a VM and benchmark evidence in the dependency
review. A scoped pass here cannot close unimplemented F10 gates.

For each backend and mode record fault time, final successful old response
authorization, takeover revision, proof time, activation, first successful
new write and every excluded receipt. Test direct traffic and routed traffic.
Use F10's target of at most 20 seconds when catch-up takes at most one second,
otherwise 20 seconds plus measured catch-up. Planned transfer targets five
seconds with zero loss. Include fencing latency. A test lacking required
evidence must assert refusal and contributes no successful RTO sample.

Measure local-only, existing async, bounded HA async and strict modes on
the same isolated hardware, compiler and workload. Report write throughput,
group size, decision round trips, backend throttling, sync wait and p50,
p95 and p99 latency. Include registry memory, pinned history, staging disk
and recovery transfer size. A conditional write per group adds backend load
and latency even in async mode. Kubernetes API rate limits and object-store
cost are explicit qualification risks. Any optimization that removes this
decision requires a replacement fencing proof and updated X20 checks.

## Provenance

The design derives from [F10](../F10-replication.md), [X20](../X20-formal-verification/SPEC.md)
and the following Sparkles sources at the baseline revision. Paths are relative
to the proposed spec bundle.

| Area | Source |
|---|---|
| Roles and follower lifecycle | [Runtime manager](../../../crates/sparkles-runtime/src/replication/mod.rs), [admin](../../../crates/sparkles-runtime/src/replication/admin.rs), [CLI](../../../crates/sparkles-runtime/src/replication/cli.rs) and [configuration](../../../crates/sparkles-runtime/src/replication/config.rs) |
| Transfer and recovery | [Primary](../../../crates/sparkles-runtime/src/replication/primary.rs), [follower](../../../crates/sparkles-runtime/src/replication/follower.rs), [role transitions](../../../crates/sparkles-core/src/store/replication.rs) and [replication metadata](../../../crates/sparkles-core/src/replication.rs) |
| Durability | [WAL](../../../crates/sparkles-core/src/store/wal.rs), [group commit](../../../crates/sparkles-core/src/store/group.rs), [publication](../../../crates/sparkles-core/src/store/publish.rs), [control checkpoint](../../../crates/sparkles-core/src/control.rs) and [format registry](../../../crates/sparkles-core/src/formats.rs) |
| Ordered records | [Format 2](../../../crates/sparkles-core/src/replication/v2.rs), [family journal](../../../crates/sparkles-core/src/store/family_log.rs) and [transaction stamp](../../../crates/sparkles-core/src/store/family_log/stamp.rs) |
| Leases and deployment | [Backup locks](../../../crates/sparkles-backup/src/lock.rs), [StatefulSet](../../../deploy/helm/sparkles/templates/statefulset.yaml), [Services](../../../deploy/helm/sparkles/templates/service.yaml) and [NixOS module](../../../nix/module.nix) |

The adapter preconditions follow the public descriptions of
[S3 conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html),
[Kubernetes API consistency and updates](https://kubernetes.io/docs/reference/using-api/api-concepts/),
[Lease fields](https://kubernetes.io/docs/reference/kubernetes-api/cluster-resources/lease-v1/),
[Cloud Storage generations](https://docs.cloud.google.com/storage/docs/request-preconditions)
and [Azure Blob concurrency](https://learn.microsoft.com/en-us/azure/storage/blobs/concurrency-manage).
These references describe provider operations. They do not certify an endpoint
for this protocol. The proposal adopts no third-party implementation code.

## Outcome

This specification is adopted as [F30](README.md) for `0.2.0` (`specified`) under
the [F10 §13.10 profile amendment](../F10-replication.md#1310-scoped-020-automatic-failover-profile-amendment-f30)
and tracked under [roadmap item 1821](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation),
with the [F10 §13.9](../F10-replication.md#139-the-ordered-family-stream) `main`
ordered-family integration subset scheduled as its explicit `0.2.0` prerequisite.
No automatic failover, format migration, new lease backend, model result or
recovery measurement has been implemented. Broader F10 Phases 2b and 3
[replication work](../../ROADMAP-DETAILS.md#tier-6-later-operational-completion)
and [formal verification work](../X20-formal-verification/README.md) remain open in
Wave G.

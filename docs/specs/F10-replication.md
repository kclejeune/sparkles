# F10: Applying RDF Patch, replication and read replicas

> **Status:** implemented in part (Phases 1 and 2a). Phases 2b and 3 are specified in
> [§13](#13-replication-and-high-availability-design) and remain under roadmap item 66 in
> Wave G, except for the `main` ordered-family integration subset of
> [§13.9](#139-the-ordered-family-stream) assigned to `0.2.0` as the explicit prerequisite
> to [F30](F30-lease-based-automatic-failover/README.md) (item 1821). The codecs and the
> recovery of the ordered stream that Phase 2b builds on exist as library parts, and no
> store selects them yet. [§13.10](#1310-scoped-020-automatic-failover-profile-amendment-f30)
> records the profile amendment adopted for `0.2.0` automatic failover under F30.
>
> **Phases:** Phase 1 applies RDF Patch to a dataset, as Fuseki's `patch` operation does,
> in the text and binary forms, with `H prev` as an optimistic concurrency check. It is
> built. Phase 2a adds single-dataset asynchronous read replicas on `main`, verified
> capture and backup bootstrap, static mutual TLS or bearer authentication and manual
> promotion. It is built. Phase 2b adds branch and multi-dataset replication, managed metadata and
> paused durable job replication, encrypted-capture re-encryption and single-use peer
> enrollment. Phase 3 adds continuous archiving to a backup repository, replicated
> cluster authority state, strict synchronous quorum acknowledgement, dual-fenced lease
> failover, optional write forwarding and Kubernetes high availability.
>
> **User docs:** [Applying RDF Patch](../API.md#applying-rdf-patch) and
> [Replication](../API.md#replication) in the API reference,
> [Replication](../USAGE.md#replication) and `sparkles patch`, `sparkles rdfpatch` and
> `sparkles replication` in [the usage guide](../USAGE.md#command-line-tools).
>
> Sections 1 through 10 preserve the original design as written before Phase 1. Section 13
> completes the replication and high-availability design and resolves open questions 15
> through 23. The [Outcome](#outcome) section at the end records how Phase 1 landed and
> what remains for implementation.

This spec was written from the RDF Patch and RDF Delta documentation,
the Apache Jena sources of the patch reader and of Fuseki's patch service, the PostgreSQL
documentation of streaming replication and hot standby, the LiteFS and Litestream
documentation, Oxigraph's API documentation, the Raft paper and the Sparkles code and
specs. §12 lists the sources.

It builds on durable commit identity ([CI](CI-commit-identity.md)), retained history and
the change feed ([F06](F06-snapshots-and-point-in-time.md)), background compaction
([C13](C13-automatic-compaction.md)), backup repositories and their capture
([F05](F05-snapshot-repositories/README.md)), and access control
([C09](C09-dataset-access-control.md), [C12](C12-graph-access-control.md)).

## 1. Summary, goals, non-goals

Sparkles writes RDF Patch. `GET /{ds}/diff` and the change feed `GET /{ds}/changes` emit
one patch per commit, in Jena's text form and in its RDF Thrift form, with `H id` and
`H prev` headers that name commits. Nothing in Sparkles reads a patch back. A Jena or
RDF Delta user cannot push a patch into Sparkles, and a second Sparkles server cannot
follow the first.

Every dataset is also a single node. Read load cannot be spread over several servers,
and when the server's disk or host fails, the newest state is the newest backup.

This spec adds two things.

* **Applying RDF Patch** (Phase 1, the item called J6 in the project's planning). A
  `patch` endpoint on each dataset takes a patch in either form and applies it as one
  commit. The rows `A`, `D`, `PA` and `PD` change quads and prefixes. `TX`, `TC` and
  `TA` delimit transactions, and `TA` aborts the request. A `H prev` header that names a
  commit of the dataset makes the patch apply only when that commit is the head, which
  is the check RDF Delta's patch logs make. A library API and a CLI command apply patches
  offline.
* **Replication** (Phase 2). A server can follow a dataset of another server. The
  follower, a *read replica*, pulls the primary's commits over HTTP as RDF Patches with
  extra headers, and applies each one as the same commit: the same number, timestamp,
  kind, message, blank-node ids and digest. It bootstraps from a copy of the primary's
  current generation, or from a backup in a repository, and copies a generation again
  when it falls too far behind. It serves reads at every commit it holds, refuses
  writes, and reports its lag. A client that wrote to the primary can read its own write
  from a replica by naming the commit it got back. An operator can promote a replica to
  a primary by hand.

**Goals.**

* A patch applied to a dataset gives the same data as the same changes made by SPARQL
  Update. A patch that Sparkles wrote for one commit, applied to the parent state of
  that commit in another dataset, gives the commit's state.
* A replica's state is always the state of some commit of the primary, and a replica
  never moves backwards. Commit `n` on a replica holds exactly the quads of commit `n`
  on the primary, and the replica checks that as it applies each commit.
* The primary's write path does not change. A replica costs the primary one long-poll
  request at a time and the reads of its logs.
* Replicas compact on their own schedule. A compaction on the primary sends nothing to
  replicas.
* A crash of either side at any point loses nothing that was acknowledged and leaves a
  replica that resumes where it stopped.
* The configuration is a few flags, a TOML file and NixOS options.

**Non-goals.**

* Consensus, quorum writes and automatic leader election. Phase 2 has one writable
  primary per dataset, asynchronous replication and manual promotion. §10 explains why.
* Writes on a replica, including writes forwarded to the primary (Phase 3).
* Multi-primary replication and merging of divergent histories.
* Replicating the server's registry, users, tokens and other server-level state. Each
  server is configured on its own.
* Replicating a filtered part of a dataset, such as some graphs.

## 2. User-visible behaviour

### 2.1 Roles

A role belongs to a dataset on a server, not to the server. One server can be the
primary of one dataset and a replica of another.

| Role | Writes | Reads | Follows |
|---|---|---|---|
| `primary` | Accepted | Served | Nothing. This is the role of every dataset today. |
| `replica` | Refused with `403 read-replica` | Served at every commit the replica holds | One primary, or another replica |
| `demoted` | Refused with `403 demoted` | Served | Nothing. A former primary that an operator took out of service after a promotion elsewhere. |

A *standby* is not a separate role. It is a replica that an operator means to promote if
the primary fails. A replica can serve as the primary of another replica, so replicas can
cascade.

### 2.2 Applying RDF Patch (Phase 1)

#### Requests

```
POST  /{ds}/patch      Content-Type: application/rdf-patch | application/rdf-patch+thrift
PATCH /{ds}/patch      (the same)
POST  /{ds}            Content-Type: application/rdf-patch | application/rdf-patch+thrift
```

These follow Fuseki's `PatchApply` service. Fuseki registers `patch` as a standard
endpoint of a writable dataset, takes `POST` and `PATCH`, and dispatches a `POST` to the
dataset's own URL by its content type. A missing content type, or
`application/x-www-form-urlencoded`, which `curl --data` sends, means the text form. A
charset other than UTF-8 is `415`. Fuseki answers `415` to the binary form, and Sparkles
accepts it, because it already writes it. `GET`, `PUT`, `DELETE` and `HEAD` are `405`,
and `OPTIONS` lists `OPTIONS,POST,PATCH`.

The request needs `write` on the dataset. C12 gains the endpoint name `patch`, which
covers these requests. A caller whose grants cover some graphs can write only quads in
graphs it writes, as with `INSERT DATA`, and cannot send `PA` or `PD` rows, as it cannot
change `/{ds}/prefixes`.

The body limit is `--max-upload-mb`, because a patch is a bulk transfer more often than
an edit. `dryRun=true` previews the patch as it previews other writes
([C15](C15-write-previews.md)). `Sparkles-Commit-Message` gives the commit a message.
Without that header, a `H message` row with a string literal does.

#### Rows

| Row | Meaning in Sparkles |
|---|---|
| `H name value .` | A header. `prev` is checked as below and `message` is used as above. Other headers are read and ignored, as Fuseki ignores all of them. |
| `TX .` (also `TB .`) | Ignored as a marker. The request is one transaction, as in Fuseki. |
| `TC .` | Ignored as a marker. |
| `TA .` | Aborts the whole request. Nothing is applied, and the answer is `200` with `"committed": false, "aborted": true`. Fuseki also answers success to a patch that aborts. |
| `Z .` | A segment marker. Ignored. |
| `A s p o [g] .` | Add a quad. Adding a quad that is present changes nothing. |
| `D s p o [g] .` | Delete a quad. Deleting an absent quad changes nothing. |
| `PA prefix iri [g] .` | Set a prefix of the dataset. |
| `PD prefix [g] .` | Remove a prefix of the dataset. |

Rows apply in order, so `A x` followed by `D x` leaves `x` absent. A row with no graph
term is in the default graph. Terms use N-Triples syntax, including triple terms written
`<<( s p o )>>` and directional language-tagged literals. A literal is checked as the
N-Quads loader checks it.

Fuseki wraps the patch in one transaction of its own and turns `TX` and `TC` into
counters, so a patch with several transactions commits once, and a `TA` anywhere aborts
everything. Sparkles does the same. A patch therefore makes at most one commit, of the
new kind `patch` (the next free code, 12, after the `embed` kind of [F08](F08-embeddings-on-write.md)). Open question 3 asks
whether to offer one commit per transaction.

Prefixes are not data in Sparkles, and a prefix change makes no commit
([CI §2.2](CI-commit-identity.md)). A patch with only `PA` and `PD` rows changes the
prefix map and answers `"committed": false`. A graph term on `PA` or `PD` is accepted
and does not narrow the change. Sparkles has one prefix map per dataset, and so does
Jena: a graph view of a Jena dataset adapts the dataset's prefixes (`GraphView` in
`jena-arq`), so Fuseki's `RDFChangesApply` changes the same map whichever graph a row
names.

#### Blank nodes

RDF Patch writes blank nodes with a "system identifier", so that a change can name a
blank node that already exists in the data. Jena keeps the label as the node's identity.
Sparkles stores blank nodes as numbers and labels them `_:b<hex>`
([API: Blank nodes](../API.md#blank-nodes)), so it applies this rule:

* When the patch's `prev` names a commit of this dataset's lineage (§4.7), a label
  exactly in the stored form `b<hex>` names the stored node with that number, if the
  dataset has allocated it. This is the case of a patch read from this dataset's own
  diff or change feed.
* Every other label is local to the request. Its first use makes a new stored node, and
  later uses in the same request name that node. This is what `INSERT DATA` does with a
  label.

A patch from another dataset, or from Jena, therefore adds new blank nodes and cannot
delete existing ones by label. Open question 13 asks for a parameter that chooses the
rule. Replication uses a third rule of its own (§4.2).

#### `H prev`

A `prev` header whose value is a commit IRI, `<urn:uuid:<dataset id>#commit:<n>>`, is a
precondition when the dataset id is this dataset's or an earlier id in its lineage
(§4.7). The patch applies only if commit `n` is the head, checked after the writer lock
is taken, as `If-Match` is checked for Graph Store writes. Otherwise the answer is `412`:

```json
{ "error": "patch expects commit 41 as the head of ds; the head is 43",
  "code": "prev-mismatch", "prev": "urn:uuid:3f1c…#commit:41", "head": 43 }
```

This is the check that an RDF Delta patch log makes when a patch is appended: the patch
names the log's latest entry in `prev`, and a mismatch rejects it. A patch that Sparkles
wrote for commit `n` has `prev` naming `n − 1`, so a chain of them applies in order and
fails at the first gap or repeat.

A `prev` that names another dataset, or is not a commit IRI, is ignored, and the receipt
says `"prevChecked": false`. That keeps a diff from one dataset applicable to another.
A patch without `prev` always applies.

#### Responses

The default body follows the SPARQL Update response of Sparkles, `200` with JSON:

```json
{ "inserted": 2, "deleted": 1, "prefixesSet": 0, "prefixesRemoved": 0,
  "rows": 5, "aborted": false, "prevChecked": true, "timing": { "totalMs": 0.8 } }
```

`inserted` and `deleted` count the rows that took effect. Receipt negotiation adds the
CI receipt members, and `Sparkles-Commit` and `Sparkles-Dataset-Id` are sent as on every
write.

| Condition | Status | `code` |
|---|---|---|
| Syntax error, with line and column | 400 | `patch-syntax` |
| A row with a term the store cannot hold, such as an ill-typed literal | 400 | `patch-term` |
| Unsupported content type or charset | 415 | |
| `prev` names this lineage and is not the head | 412 | `prev-mismatch` |
| Body over `--max-upload-mb` | 413 | |
| Write-time validation rejects the result | 422 | as for other writes |
| A replica or demoted dataset | 403 | `read-replica`, `demoted` |

A failed patch applies nothing.

#### CLI and library

```
sparkles patch --loc DB FILE…                   # apply, one commit per file
sparkles patch --server URL --dataset ds FILE…  # the same through the HTTP endpoint
sparkles tools rdfpatch FILE…                   # parse, print the rows and a summary
```

`sparkles patch` reads `-` as standard input and picks the form by the file's extension,
`.rdfp` for text and `.trp` for binary, as Jena names them, or by `--format`. It prints
the commit as `sparkles update` does. `sparkles tools rdfpatch` is Jena's `rdfpatch`
command, which parses patches, writes them back as text and prints the counts of data,
prefix and transaction rows to standard error. [G05](G05-command-line-tools.md) left it
out until Sparkles could read patches.

```rust
// sparkles::patch
pub struct PatchReader<R: Read> { /* text or binary */ }
pub enum PatchRow { Header(String, Term), Begin, Commit, Abort, Segment,
                    Add(Quad), Delete(Quad), PrefixSet(String, String), PrefixRemove(String) }
impl<R: Read> Iterator for PatchReader<R> { type Item = Result<PatchRow>; }

// Store and Dataset
pub struct PatchOptions { pub write: WriteOptions, pub binary: bool }
pub struct PatchOutcome { pub receipt: Receipt, pub rows: u64, pub aborted: bool,
                          pub prev_checked: bool, pub prefixes_set: u64, pub prefixes_removed: u64 }
impl Store { pub fn apply_patch(&self, r: impl Read, o: &PatchOptions) -> Result<PatchOutcome>; }
```

The Python package gains `Dataset.apply_patch(data, binary=False)`.

### 2.3 Replication endpoints on the primary (Phase 2)

Every dataset serves these routes. They work on a primary and on a replica, which is
what lets replicas cascade.

| Method | Path | Result |
|---|---|---|
| GET | `/$/replication/{ds}` | The dataset's replication status (§2.6). |
| GET | `/$/replication/{ds}/commits` | The commits after a commit, as RDF Patches (§2.3.1). |
| POST | `/$/replication/{ds}/captures` | Captures the current generation for a copy (§2.3.2). |
| GET | `/$/replication/{ds}/captures/{id}` | The capture's manifest. |
| GET | `/$/replication/{ds}/captures/{id}/files/{path}` | A file of the capture, in pieces. |
| DELETE | `/$/replication/{ds}/captures/{id}` | Releases the capture. |
| GET | `/$/replication/{ds}/settings` | The dataset's settings that replicas follow (§4.6). |

#### 2.3.1 The commit stream

```
GET /$/replication/{ds}/commits?after=N&wait=30&maxBytes=16777216&replica=NAME&applied=M
Accept: application/rdf-patch+thrift
Sparkles-Dataset-Id: 3f1c9a2e-…
```

The body is one RDF Patch per commit after `N`, oldest first, in the binary form or, with
`Accept: application/rdf-patch`, in the text form. Each patch leads from its parent's
state to its commit's state. It lists the commit's net changes, deletions first, as the
change feed does, and carries the commit's metadata as header rows:

```
H id <urn:uuid:3f1c9a2e-…#commit:42> .
H prev <urn:uuid:3f1c9a2e-…#commit:41> .
H timestamp "2026-10-02T14:03:11.482Z"^^<http://www.w3.org/2001/XMLSchema#dateTime> .
H kind "update" .
H inserted "2"^^<http://www.w3.org/2001/XMLSchema#integer> .
H deleted "1"^^<http://www.w3.org/2001/XMLSchema#integer> .
H quads "1204"^^<http://www.w3.org/2001/XMLSchema#integer> .
H flags "exact" .
H nextBnode "4711"^^<http://www.w3.org/2001/XMLSchema#integer> .
H message "fix labels" .
H digest "9f2c…" .
TX .
D <urn:a> <urn:p> "1"^^<http://www.w3.org/2001/XMLSchema#integer> .
A <_:b1f> <urn:p> "two"@en <urn:g1> .
A <urn:b> <urn:p> <urn:c> .
TC .
```

`flags` lists `exact`, `bulk` and `unvalidated` as they apply, separated by spaces.
`message` and `digest` appear when the commit has them. Every patch is valid RDF Patch,
so Jena's `rdfpatch` reads the stream, and an RDF Delta tool can store it as a log.

A bulk commit is sent as a patch with header rows and no transaction, plus
`H transfer "copy"`. It tells the replica to copy a generation (§4.3) instead of
applying changes. With `bulkChanges=true` the primary sends the bulk commit's changes
instead, computed by comparing the two states as the change feed does. The replica asks
for that only under `bulk = "stream"` (§2.8).

The page ends after `maxBytes` of patches, which defaults to 16 MiB, or after 10,000
commits. It always holds at least one whole commit, however large, because a commit is
never split. Unlike the change feed, the stream has no row budget, does not refuse large
commits with `507`, and never leaves changes out. The response streams, so a large
commit costs the primary the memory of one walk of its log, not of the whole body.

With `wait=S`, at most 60 seconds, a request that finds no commit after `N` waits for one,
as the change feed's long poll does. The response headers are:

```
Sparkles-Dataset-Id: 3f1c9a2e-…
Sparkles-Head: 57
Sparkles-Replication-Next: 49          (the last commit in the body, or N)
Sparkles-Settings-Tag: "a41c…"         (changes when the followed settings change)
```

`replica` names the follower and `applied` reports the commit it has made durable. The
primary records both, as PostgreSQL's standbys report their replay position, and they
drive the follower list and holds of §2.3.3.

The request's `Sparkles-Dataset-Id` is the follower's dataset id. If it is not the
primary's, the answer is `409 lineage-mismatch` with the primary's id and lineage (§4.7).
A commit after `N` that the primary can no longer read is `410 history-gone`, as for the
change feed. Both tell the replica what to do next (§4.3, §2.7).

#### 2.3.2 Captures

A capture is the consistent copy of one generation that a backup uploads
([F05 §5.3](F05-snapshot-repositories/README.md)), served over HTTP instead. `POST` takes the
writer lock for about a millisecond, leases the current generation, records the WAL,
delta-vocabulary and catalog lengths at the head, and answers `201` with a manifest:

```json
{ "id": "c-6f0e…", "expires": "2026-10-02T15:03:11.482Z",
  "dataset": { "name": "ds", "id": "3f1c9a2e-…", "type": "persistent" },
  "commit": { "seq": 57, … }, "generation": "gen-0009", "indexFormat": 2,
  "pieceBytes": 33554432,
  "files": [ { "path": "gen-0009/spo.dat", "kind": "immutable", "size": 41234567 }, … ] }
```

The files are those of an F05 backup, with the same exclusions, plus `annotations.bin`
and without the validation record of [U07](U07-data-quality-and-schema-diagram.md).
`GET …/files/{path}?piece=K` returns piece `K` of a file, 32 MiB at most, with
`Content-Digest: sha-256=:…:` (RFC 9530). The replica checks each piece's digest and
retries a piece, not a file. An in-memory primary builds its capture as its F05 backups
do, in a temporary generation on disk.

A capture lives until it is deleted, or for `--replication-capture-ttl` (one hour) after
its last request. At most `--replication-max-captures` (4) are open per dataset, and a
fifth `POST` is `429` with `Retry-After`. A capture holds its generation as a backup
lease does, shown as `capture:<id>` in `/$/history/{ds}`.

#### 2.3.3 Followers and holds

The primary keeps a record of each follower that named itself with `replica=`: its
applied commit, its address and when it was last seen. `GET /$/replication/{ds}` lists
them.

A follower's record also *holds* history, in the way a PostgreSQL replication slot keeps
WAL. The generations that own the commits after the follower's applied commit are kept
([F06 §4.2](F06-snapshots-and-point-in-time.md)), so a follower that was away can catch
up from the logs instead of copying a generation. A hold shows as `replica:<name>` in
`heldBy`. Holds are bounded the way the retention window is. They share
`--history-max-generations` with it, pins always win, and a hold ends after
`--replication-hold-ttl` (one hour) without a request from its follower. PostgreSQL's
documentation warns that slots can fill the disk, and `max_slot_wal_keep_size` exists for
that reason. A hold with a time limit and a generation limit cannot grow without bound.
The records and holds are stored in the dataset's `replication.json`, so they survive a
restart of the primary.

### 2.4 A replica

A replica is a persistent dataset whose `replication.json` says `"role": "replica"` and
names its primary. It has the primary's dataset id. It runs a *follower*, one task per
replicated dataset, which loops:

1. Read the settings tag. When it changed since the last round, fetch
   `/$/replication/{ds}/settings` and apply it (§4.6).
2. Request the commits after the replica's head, with `wait=30`.
3. Apply each commit as the same commit (§4.2). Apply a `transfer "copy"` commit by
   copying a generation (§4.3).
4. On `410`, copy a generation. On `409 lineage-mismatch`, follow the lineage or stop
   (§2.7). On an error of the network or the primary, retry with a backoff from one
   second to 30 seconds.

Writes to a replica are refused before anything is read:

```json
{ "error": "ds is a read replica of https://primary.example.org/ds; send writes to the primary",
  "code": "read-replica", "primary": "https://primary.example.org/ds" }
```

The status is `403`, as for a `--read-only` server. `primary` is included only when the
operator set `advertise` (§2.8), because the address the replica uses can be private.
The engine refuses the write too, so the reasoning loop, the MCP write tool and library
callers cannot write either. These operations stay allowed on a replica, because they
change nothing that the primary's commits define: compaction, named snapshots and
retention, backups to repositories, clones into new datasets, cache clearing, and index
rebuilds. Reasoning runs, restores in place and changes to followed settings are refused.

Every response from a replica dataset carries one more header, an RFC 9651 dictionary:

```
Sparkles-Replication: role=replica, primary-head=1005, lag-ms=120
```

### 2.5 Consistency and reading your writes

A replica guarantees three things:

* **Consistent prefix.** Every state a replica publishes is the state of a commit of the
  primary, and commit `n` on the replica has the data of commit `n` on the primary.
* **Monotonic reads.** A replica's head never decreases, including across a restart and a
  copied generation (§4.3). A client that keeps talking to one replica never sees time go
  backwards.
* **Bounded lag that is reported.** The lag is in the status, the metrics and the
  `Sparkles-Replication` header (§2.6).

Reads on a replica never conflict with the commits it applies. A PostgreSQL hot standby
can cancel a query whose rows replay is about to remove, after
`max_standby_streaming_delay`. A Sparkles reader holds an immutable snapshot, and a newer
commit only publishes a newer snapshot.

A client that wrote to the primary and reads from a replica can wait for its write:

```
GET /ds/sparql?query=…&minCommit=1001
Sparkles-Min-Commit: 1001                 (the same, as a header)
Sparkles-Dataset-Id: 3f1c9a2e-…           (optional: the id from the write's response)
```

`minCommit` works on every read route of a dataset, on a primary and on a replica. The
request waits until the dataset's head is at least the commit, then reads the head as
usual. It waits at most `minCommitWait` seconds, which defaults to
`--min-commit-wait` (10) and is capped at 60. When the wait ends first, the answer is
`503` with `code: "commit-not-visible"`, `Retry-After: 1` and `Sparkles-Head`. A request
with `at` reads that commit and needs no `minCommit`. On a replica, an `at` naming a
commit after the replica's head waits the same way.

When the request names a dataset id, the server checks it against its lineage (§4.7). An
id of an earlier lineage with a commit at or before the point where that lineage ended
is satisfied at once, because the states are the same. An id of an earlier lineage with
a later commit is `409 commit-not-in-lineage`, which means the commit was lost in a
failover. Any other id is `409 dataset-id-mismatch`.

The web UI sends `minCommit` after an update it made, so its next query sees the update
even behind a load balancer.

### 2.6 Lag, health and readiness

`GET /$/replication/{ds}` on a replica returns:

```ts
type ReplicaStatus = {
  dataset: string; datasetId: string; role: "replica";
  primary: { url: string; dataset: string };
  state: "bootstrapping" | "streaming" | "copying" | "disconnected" | "stalled"
       | "diverged" | "paused";
  applied: number;              // the replica's head
  primaryHead: number | null;   // the primary's head when last seen
  lagCommits: number | null;    // primaryHead − applied
  lagMs: number;                // how long the oldest commit not applied has been known
  lastContact: string | null;   // RFC 3339, the last answer from the primary
  lastError: { at: string; message: string; code?: string } | null;
  copies: number;               // generation copies since the server started
  appliedSinceStart: number; bytesReceived: number;
  settingsTag: string;
};
```

On a primary it returns `role: "primary"`, the head, the followers with their applied
commits and lag, the open captures and the holds.

`lagMs` is measured on the replica's clock alone. It is the time since the replica first
saw the newest primary head it has not reached, and 0 when it has caught up. That keeps
it free of clock skew between the servers. The primary's commit timestamps are still
available in each commit for those who want the age of the data.

`/$/ready/{ds}` gains `replication: { role, state, applied, primaryHead, lagCommits,
lagMs }`. A replica dataset is not ready while it bootstraps, and is not ready in state
`diverged`. It stays ready while it is disconnected, because its data is consistent and
only stale, as a PostgreSQL standby keeps serving when its primary goes away. An
operator who would rather drain a lagging replica sets `max_lag_commits` or
`max_lag_seconds` (§2.8), and the dataset is not ready while the lag passes them.

The metrics gain:

| Metric | Type | Labels |
|---|---|---|
| `sparkles_replication_applied_commit` | gauge | `dataset` |
| `sparkles_replication_primary_head` | gauge | `dataset` |
| `sparkles_replication_lag_commits` | gauge | `dataset` |
| `sparkles_replication_lag_seconds` | gauge | `dataset` |
| `sparkles_replication_last_contact_seconds` | gauge | `dataset` |
| `sparkles_replication_state` | gauge, 1 for the current state | `dataset`, `state` |
| `sparkles_replication_commits_applied_total` | counter | `dataset` |
| `sparkles_replication_bytes_received_total` | counter | `dataset`, `kind="commits\|copy\|settings"` |
| `sparkles_replication_copies_total` | counter | `dataset`, `reason="bootstrap\|bulk\|gap\|lineage"` |
| `sparkles_replication_errors_total` | counter | `dataset`, `code` |
| `sparkles_replication_followers` | gauge, on a primary | `dataset` |
| `sparkles_replication_follower_lag_commits` | gauge, on a primary | `dataset`, `replica` |

### 2.7 Promotion and failover

Phase 2 has manual failover only. When the primary is lost, an operator picks the
replica with the highest applied commit and promotes it:

```
POST /$/replication/{ds}/promote        { "catchUp": 30 }
sparkles replication promote --server URL --dataset ds [--catch-up 30s]
sparkles replication promote --loc DB                     # a database no server holds
```

With `catchUp`, the replica first tries for up to that many seconds to apply the commits
the primary still has. That is useful when the primary is reachable and is being retired.
Then promotion:

1. stops the follower and takes the writer lock;
2. records the old dataset id and the head in `lineage` and gives the dataset a new id,
   with `forkedFrom: { id, seq }` and the origin `promote`, through
   `commit::reidentify`;
3. sets the role to `primary`, and turns on what a replica keeps dormant: the write-time
   validation guard, the reasoning schedule and automatic writes;
4. publishes, so that the next write gets the head plus one, under the new id.

The answer gives the new id, the old id and the fork commit. Commits the old primary made
after that commit and never sent are lost. That loss is the price of asynchronous
replication, and §4.7 makes it visible instead of silent.

Promotion needs `server-admin`, because it changes which server takes writes. Clients,
load balancers and DNS are pointed at the new primary by the operator.

The old primary must stop taking writes. If it is still running, the operator demotes it:

```
POST /$/replication/{ds}/demote
sparkles replication demote --server URL --dataset ds
```

A demoted dataset refuses writes with `403 demoted` and keeps serving reads, and the role
survives a restart. Sparkles has no means of its own to stop a primary it cannot reach.
The operator fences it at the load balancer, the firewall or the host, as PostgreSQL's
documentation leaves fencing to the operator.

Other replicas are pointed at the new primary through their configuration or with
`POST /$/replication/{ds}/follow { "primary": URL, "dataset": NAME }`. Their next request
gets `409 lineage-mismatch`, because their id is the old one, and they compare their head
with the new primary's lineage (§4.7):

* A replica whose head is at or before the fork commit takes the new id with
  `reidentify` and goes on streaming. This is how a PostgreSQL standby follows a timeline
  change with `recovery_target_timeline = 'latest'`.
* A replica whose head is after the fork commit holds commits the new primary does not
  have. It stops in state `diverged`. `POST /$/replication/{ds}/reseed` replaces it with a
  copy of the new primary, and keeps the old directory as
  `databases/.replaced-<ds>-<time>` for salvage. `sparkles diff --loc OLD FORK HEAD
  --format patch` writes the lost commits as one RDF Patch, which an operator can review
  and apply to the new primary with Phase 1's `patch` endpoint.

A former primary rejoins the same way, as a replica of the new primary, and is usually in
the second case.

### 2.8 Configuration

Short flags cover one primary:

| Flag | Default | Meaning |
|---|---|---|
| `--replica-of URL` | | The base URL of the primary server. |
| `--replicate DS[=REMOTE]` | | Replicate the primary's dataset `REMOTE` as the local `DS`. Repeatable. |
| `--replication-token-file PATH` | | A file with the bearer token for the primary, read at each request. |
| `--replication-config FILE` | | The TOML file below, re-read on SIGHUP. |
| `--min-commit-wait SECS` | 10 | The default wait of `minCommit`. |
| `--replication-hold-ttl DUR` | `1h` | How long a silent follower's hold lasts on this server. `0` turns holds off. |
| `--replication-capture-ttl DUR` | `1h` | How long an idle capture lasts. |
| `--replication-max-captures N` | 4 | Open captures per dataset. |

The TOML file covers several primaries and per-dataset settings. Like the backup
configuration, it holds no secrets.

```toml
[defaults]
primary = "https://primary.example.org"
token_file = "/run/secrets/sparkles-replication"
ca_file = "/etc/ssl/internal-ca.pem"     # optional, for a private CA
wait_seconds = 30
apply_batch = 256                        # commits per fsync (§4.2)
bulk = "copy"                            # or "stream"
advertise = false                        # name the primary in write refusals

[[replica]]
dataset = "wiki"
remote = "wiki"                          # the dataset's name on the primary
name = "replica-eu-1"                    # how the primary lists this follower
bootstrap = "primary"                    # or { repository = "s3-main", backup = "latest" }
max_lag_commits = 1000                   # readiness thresholds, off when absent
max_lag_seconds = 30

[[replica]]
dataset = "catalog"
primary = "https://other.example.org"
allow_http = true                        # plain HTTP, for a loopback or test primary
```

A dataset named in the configuration that does not exist is created by its bootstrap. A
dataset whose `replication.json` says it is a replica, but which the configuration no
longer names, stays a read-only replica in state `paused` and is logged, so a restart
with a missing flag cannot turn a replica into a second primary. `promote` is the only
way out of the role.

The NixOS module gains:

```nix
services.sparkles.replication = {
  primary = "https://primary.example.org";
  tokenFile = "/run/secrets/sparkles-replication";
  datasets = { wiki = { }; catalog = { remote = "catalog-v2"; maxLagSeconds = 30; }; };
  configFile = null;            # or a TOML file outside the Nix store
  minCommitWait = 10;
};
```

The module renders the TOML file from these options unless `configFile` is set, and
asserts that `tokenFile` and `configFile` are absolute paths outside the Nix store.

### 2.9 CLI

```
sparkles replication status  --server URL --dataset ds [--format text|json]
sparkles replication status  --loc DB                 # role, lineage, offline
sparkles replication promote --server URL --dataset ds [--catch-up DUR]
sparkles replication promote --loc DB
sparkles replication demote  --server URL --dataset ds
sparkles replication pause|resume|reseed --server URL --dataset ds
sparkles replication follow  --server URL --dataset ds --primary URL [--remote NAME]
```

The text status of a replica reads:

```
wiki  replica of https://primary.example.org/wiki  streaming
  applied 1005 · primary head 1007 · lag 2 commits, 120 ms · last contact 0.4 s ago
  generation gen-0012 (local) · copies 1 · dataset 3f1c9a2e-…
```

### 2.10 Rust library API

```rust
// sparkles::replication (new)
pub struct ReplicatedCommit {
    pub commit: CommitInfo,          // seq, timestamp, kind, counts, flags as on the primary
    pub next_bnode: u64,
    pub message: Option<Arc<str>>,
    pub digest: Option<[u8; 32]>,
    pub changes: Vec<(DiffOp, Quad)>,
}
pub enum Role { Primary, Replica { primary: PrimaryRef }, Demoted }
pub struct LineageEntry { pub id: Uuid, pub end: u64, pub promoted_ms: i64 }

impl Store {
    pub fn role(&self) -> Role;
    pub fn set_role(&self, r: Role) -> Result<()>;
    /// Apply commits that follow the head, in order, with one fsync; fails on a gap,
    /// a count or digest mismatch, or an add of a present quad (Error::Diverged).
    pub fn apply_replicated(&self, commits: &[ReplicatedCommit]) -> Result<u64>;
    /// Switch to a copied generation whose base is at or after the head (§4.3).
    pub fn adopt_generation(&self, staged: &Path) -> Result<CommitInfo>;
    pub fn lineage(&self) -> Vec<LineageEntry>;
    pub fn promote(&self) -> Result<(Uuid, LineageEntry)>;
}
```

## 3. Prior art and standards basis

* **RDF Patch** (Andy Seaborne). Rows of `H`, `TX`, `TC`, `TA`, `PA`, `PD`, `A` and `D`,
  with header keys and RDF terms. Blank nodes carry a system identifier so that a change
  can name an existing node. The `id` and `prev` headers chain patches into a log, and
  `TA` exists so that changes can be streamed without buffering. A binary form uses RDF
  Thrift. Sparkles writes both forms already
  ([F06 Outcome](F06-snapshots-and-point-in-time.md#outcome)).
* **RDF Delta patch logs.** A patch log is an append-only sequence of patches. Appending
  requires `prev` to name the log's latest patch, and a mismatch rejects the patch, which
  serializes writers. With an initial state and the log, any later version can be
  rebuilt. Phase 1's `prev` check and Phase 2's stream follow this model, with the commit
  number in the IRI so that the order is also arithmetic.
* **Apache Jena and Fuseki.** `PatchApply` takes `POST` and `PATCH`, defaults to the text
  form, answers `415` to other content types and to the binary form, and applies the
  patch inside one write transaction, with `RDFChangesExternalTxn` turning `TA` into an
  abort of the whole request. `RDFChangesApply` ignores headers and segments and puts
  prefix rows on the graph's prefix mapping, which a graph view shares with its dataset.
  `RDFPatchReaderText` accepts `TB` as a synonym of `TX`, reads `<_:label>` as a blank
  node, and reads triple terms. Fuseki registers `patch` among the standard endpoints of a
  writable dataset and dispatches `application/rdf-patch` bodies sent to the dataset URL.
* **PostgreSQL streaming replication and hot standby.** A standby connects to the primary
  and pulls WAL as it is written, asynchronously by default and usually under a second
  behind. Replication slots keep WAL for standbys, with `max_slot_wal_keep_size` as the
  bound. If WAL a standby needs is gone, it needs a new base backup. A hot standby
  serves read-only queries and refuses writes. Cascading standbys relay WAL. Promotion is
  manual (`pg_promote`) and starts a new timeline, which other standbys follow, and a
  standby whose history went past the fork needs rebuilding. `pg_stat_replication`
  reports each standby's positions for lag. `synchronous_commit = remote_apply` makes a
  commit wait until standbys have applied it. Sparkles takes pull, base copies, slots
  with a bound, the hot-standby rules, timeline following, cascading and position
  reports. It replaces physical WAL with a logical stream (§10).
* **LiteFS and Litestream.** LiteFS replicates SQLite page sets as LTX files and keeps a
  replication position made of a transaction id and a rolling checksum of the whole
  database. A node whose position shows a split takes a fresh snapshot from the primary.
  One node is primary at a time, chosen by a lease. Litestream ships WAL to object
  storage and restores from a snapshot plus WAL. Sparkles' position is the commit number
  with the optional chained digest, its re-seed is LiteFS's snapshot, and Phase 3's
  archive follows Litestream.
* **Oxigraph.** `Store::open_secondary` in Oxigraph 0.3 opened "a read-only clone of a
  running read-write Store", which follows the primary's files on the same file system
  after a lag. Sparkles rejects that shape of follower (§10).
* **Raft and etcd.** Raft (Ongaro and Ousterhout, 2014) replicates a log by majority, with
  leader election by terms, log matching and membership changes. etcd uses it and
  recommends odd cluster sizes of three or five. §10 explains why Phase 2 does without it.
* **HTTP.** RFC 9110 for the status codes (`403`, `409`, `410`, `412`, `415`, `429`,
  `503`), RFC 9530 for `Content-Digest`, RFC 9651 for the `Sparkles-Replication`
  dictionary and the integer headers, and RFC 6648 for header names without `X-`.

## 4. Semantics

### 4.1 Commit identity on replicas

CI requires that the pair (dataset id, seq) names exactly one state. A replica keeps the
primary's id and applies each commit with the primary's seq, so the pair names the same
state on both. Nothing else may write to a replica, which is what keeps the pair unique.

The commit record a replica stores copies the primary's timestamp, kind, counts, flags,
message and digest. The one field it does not copy is `generation`. Generation numbers
are local to a server, because each server compacts on its own, and F06 derives a
generation's range from the catalog's `generation` field. A replica's catalog record
names the local generation that holds the commit, or none (generation 0, shown as
`null`) for a commit the replica received in a copied catalog but never held. `GET
/$/commits/{ds}` on the two servers therefore differs in `generation` only.

### 4.2 Applying a replicated commit

`Store::apply_replicated` applies commits that follow the head, in order, and takes these
steps for each one.

1. It checks that the commit's seq is the head plus one. A commit at or before the head
   is skipped, because a retried page repeats commits. A gap fails.
2. It applies the changes in a write transaction without the validation guard and
   without the quota's refusal. The primary validated the commit, and a replica that
   refused it would diverge. A replica out of disk stops in state `stalled` and retries.
3. It expects each `D` row's quad to be present and each `A` row's quad to be absent. The
   rows are net changes against the parent, so anything else means the replica's state is
   not the parent's, and the commit fails with `Error::Diverged`.
4. It checks the net counts against `inserted` and `deleted` when the commit is `exact`,
   and the resulting quad count against `quads` always.
5. It maps blank-node labels by number. In this mode every label is the primary's stored
   form, `_:b<hex>`, and names the node with that number, whether or not the replica has
   seen it. The replica's blank-node counter becomes the larger of its own and the
   commit's `nextBnode`. Blank nodes therefore have the same ids, and the same labels in
   every output, on both servers, and a promoted replica never reuses an id.
6. It writes the WAL commit record with the primary's seq, timestamp, kind and flags
   ([CI §5.3](CI-commit-identity.md)), and the annotation with the message.
7. When digests are on, which a replica inherits from the primary's `annotations.bin`, it
   computes the digest and fails with `Error::Diverged` if it differs from the commit's.

The digest chains each commit to its parent's, so a match checks the whole history the
replica holds, not only the last commit, as LiteFS's rolling checksum does.

The follower applies up to `apply_batch` commits (256) or 64 MiB of changes with one WAL
fsync, then publishes the last of them. No client waits on a replica's commit, so there
is nothing to acknowledge per commit. A crash before the fsync loses commits that were
never published, and the follower fetches them again. A replica therefore applies a
stream of small commits faster than the primary made them, because the primary paid one
fsync for each.

The term ids of a replica differ from the primary's, because each interns terms into its
own delta vocabulary and builds its own generations. The term-to-id mapping is a
bijection on both servers ([API: Blank nodes](../API.md#blank-nodes) and the inline
values of `id.rs`), so equal terms give equal quads.

### 4.3 Bootstrap, copies and re-seeding

A replica gets its first state, and later catches up past what the logs can give it, by
copying a generation. A copy is the same operation in all of these cases:

| Case | Cause |
|---|---|
| Bootstrap | The dataset does not exist on the replica. |
| Bulk | The next commit is a bulk commit and `bulk = "copy"`. A bulk commit rebuilds the primary's generation, and its changes would cost a full comparison of two states. |
| Gap | The primary answered `410`, because no retained generation covers the next commit. |
| Lineage | An operator asked for `reseed` after a divergence or a promotion elsewhere. |

The follower opens a capture, downloads every piece into a staging directory under the
dataset, checks each piece's `Content-Digest`, runs `sparkles::check` in quick mode, opens
the staged store and checks that its head and quad count equal the manifest's commit, as
an F05 restore does. Downloads resume by piece after a network error, while the capture
lives. The capture is released at the end.

A bootstrap with `bootstrap = { repository, backup }` restores a backup instead, with
identity `keep` ([F05 §2.3](F05-snapshot-repositories/README.md)), and then streams the commits
after the backup's commit from the primary. `backup = "latest"` picks the newest backup
of the primary's dataset id in that repository. That moves the bulk of the bytes from
object storage instead of from the primary. If the primary cannot read the commit after
the backup's, the follower falls back to a capture.

Installing the copy depends on the case.

* **Bootstrap.** The staged directory is renamed into `databases/<ds>` and opened, as an
  F05 restore into a new dataset is.
* **Bulk and gap.** The replica already serves reads, and the copy's commit is after its
  head. `Store::adopt_generation` makes the staged generation a new generation of the
  running store, under the writer lock, the way a bulk commit switches generations. It
  appends the catalog records and annotations after the old head from the copy, writes
  `commit.json`, syncs, and switches `CURRENT`. Readers keep their snapshots of the old
  generation, which F06's collection removes or keeps. The dataset never goes out of
  service, and the head only moves forward.
* **Lineage.** The replica's commits after the fork are not the new primary's. Adopting
  a copy in place would let the head move backwards and reuse commit numbers with
  different data, so the dataset is replaced as an F05 in-place restore replaces it. New
  requests get `503` with `Retry-After` for the few seconds of the swap, and the old
  directory is kept as `.replaced-<ds>-<time>`.

Copied generations keep their files byte for byte, except two. `commit.json` and the
catalog records name generations, which get local numbers as §4.1 requires. A copy also
excludes what F05 excludes, so the replica builds its full-text index again (§4.5).

A capture needs the same index format on both servers, as a restore does, and fails with
`422 incompatible-format` otherwise. The commit stream does not depend on the index
format. A replica can therefore run a newer version than its primary, which allows a
rolling upgrade: upgrade the replicas, promote one, then upgrade the old primary and
rejoin it.

### 4.4 Generations and compaction

Replicas compact independently. The stream carries commits as terms, so it does not care
which generations either side has. A compaction on the primary sends nothing. A replica
runs C13's scheduler with its own policy, `compaction.json` and thresholds, which can
differ from the primary's, for example to compact more often on a replica that serves
heavy query load.

The cost of independence is CPU on each replica for its own compactions. The alternative,
copying each compacted generation from the primary, would send a full index over the
network for every compaction instead of the commits since the last one (§10).

History follows the same rule. A replica's retention window, pins and their generations
are its own, and `?at=` reads on a replica answer for the commits it holds. A replica that
was bootstrapped at commit 500 cannot read commit 400, even if the primary can.

### 4.5 Full-text, vector and spatial indexes

Replicated commits go through the same commit path as local writes, so the derived
indexes follow them as they follow local commits. The full-text index records the
commit it reflects, the spatial index takes each commit's delta, and the vector indexes
see each snapshot's delta and are rebuilt in the background after a compaction.

Their configuration follows the primary through the settings (§4.6). When the primary
turns a full-text index on, each replica builds its own. After a bootstrap or a copy, a
replica builds its full-text index from scratch, as a restored dataset does, and its
status is `stale` until it catches up. Queries behave as they do on any dataset whose
text index is stale. Phase 3 can ship the Tantivy segments in a capture.

### 4.6 Settings that follow the primary

Some of a dataset's state is not in its commits but changes what a query answers or what
a promoted replica must enforce. The settings endpoint returns these files, and the tag
is the SHA-256 of their canonical contents:

| File | Followed because |
|---|---|
| `prefixes.json` | Prefix changes make no commit, and they shape results and serializations. |
| `text.json`, `geo.json`, the vector configuration | They decide which indexes exist and how they analyse terms. |
| `queries.json` | Stored queries are run by name on any server. |
| `reasoning.json` and the RDFS-on-read setting | They change answers with `reasoning=true` and the `Sparkles-Inferences` header. |
| `validation.json` and its shapes or schema copy | A replica does not validate, but a promoted replica must enforce the same guard. |

These stay local: `compaction.json`, `quota.json`, `history.json`, the server's
authentication and the replication configuration itself. The replica applies a new
settings document by writing each file with `write_atomic` and reconfiguring what it
changed, such as building a full-text index. A replica refuses changes to followed
settings through its own API with `403 read-replica`. Open question 11 asks whether a
replica may keep indexes of its own.

### 4.7 Lineages

`dataset.json` gains `lineage`, the ids a dataset had before its promotions, each with
the commit where it ended:

```json
{ "format": 1, "id": "9b1e…", "origin": "promote",
  "forkedFrom": { "id": "3f1c…", "seq": 1003 },
  "lineage": [ { "id": "3f1c…", "end": 1003, "promoted": "2026-10-02T15:10:00.000Z" } ] }
```

A promotion appends the old id and copies any older entries, so the list is the chain of
promotions. The rule everywhere is the same. A pair (id, n) of an earlier lineage names
the same state as (current id, n) when `n ≤ end` of that entry, and names a lost state
otherwise. That rule decides `H prev` in a patch (§2.2), `minCommit` with a dataset id
(§2.5), and whether a replica can follow a promoted primary (§2.7).

PostgreSQL gives the same role to timeline ids and history files. Here the dataset id is
the timeline. A promotion could instead keep the id, but then the old primary, if it took
one more write, and the new one would both have a commit `n + 1` with different data under
one name, and a client holding (id, n + 1) could not tell. A new id makes that loss
detectable.

### 4.8 Access control

The commit stream, the captures and the settings expose every graph of a dataset, the
commit messages, the stored queries and the validation shapes. They need `read` on the
dataset with no graph limits, and a caller whose grants cover some graphs gets the `403`
of other whole-dataset routes. C12 gains the endpoint name `replication` for these routes,
so a token can be limited to replication and refused queries:

```toml
[[tokens]]
name = "replica-eu-1"
hash = "…"
[[tokens.grants]]
dataset = "wiki"
level = "read"
endpoints = ["replication"]
```

A grant without `endpoints` covers replication, as it covers every other endpoint. That
grants nothing new, since such a caller can already read the whole dataset through the
Graph Store. Captures and holds consume disk on the primary, and their limits (§2.3.2,
§2.3.3) bound what a reader can hold.

On a replica, the replica's own authentication applies to its readers. It does not
replicate users or tokens, so an operator must give a replica the same grants as the
primary if its readers should see the same data. `promote`, `demote`, `follow`, `pause`,
`resume` and `reseed` need `server-admin`.

## 5. Design

### 5.1 Engine (`crates/sparkles`)

* **`patch.rs`** gains `PatchReader`, a streaming reader of the text form, written from
  the row grammar of §2.2 with the N-Triples term parser of `oxttl`, and of the binary
  form, a Thrift compact-protocol decoder of `RDF_Patch_Row` that mirrors the encoder the
  module already has. The decoder bounds string and container lengths by the remaining
  body.
* **`store.rs`** gains `apply_patch`, which runs a `WriteTxn` of kind `patch` over the
  rows, and the `prev` precondition as a `guard::Precondition`. It also gains `Role`,
  checked at the start of every write path, and `Error::ReadReplica`, `Error::Demoted`
  and `Error::Diverged`.
* **`store/replication.rs`** is new. It holds `apply_replicated`, which reuses
  `publish_log` with the seq, timestamp, kind and flags given instead of computed, and a
  batch mode with one `sync_commit`. It also holds `adopt_generation`, which reuses the
  generation switch of `rebuild_locked`, and `promote`.
* **`commit.rs`.** `CommitKind::Patch`, `lineage` in `DatasetFile`, the origin `promote`,
  and a `reidentify` that also rewrites the header of `annotations.bin`.
* **`history.rs`.** `Hold::Replica(name)` and `Hold::Capture(id)`, with the follower
  records and their expiry in `replication.json`.
* **`store/backup.rs`.** The capture of F05 becomes usable without a repository, with a
  piece reader for HTTP.

### 5.2 Server (`crates/sparkles-server`)

* **`http/patch.rs`.** The patch endpoint and the dispatch by content type on `/{ds}`.
* **`replication/primary.rs`.** The routes of §2.3, the follower registry and the
  captures, with their limits and expiry.
* **`replication/follower.rs`.** One tokio task per replicated dataset that runs the
  loop of §2.4. HTTP goes through the server's existing `reqwest` client with the
  configured CA, a timeout of `wait + 30` seconds, and the bearer token read from its
  file at each request, so that rotation needs no restart.
* **`replication/config.rs`.** The flags, the TOML file and SIGHUP reloading.
* **`replication/admin.rs`.** Promote, demote, follow, pause, resume and reseed, and the
  CLI subcommands.
* **`http.rs`.** Read routes take `minCommit` and wait on `Store::subscribe_commits`.
  Responses of a replica dataset carry `Sparkles-Replication`, writes to it are refused,
  and CORS exposes the new headers.
* **`obs.rs`.** The metrics of §2.6, and `replication` in `ReadyInfo`.
* **`nix/module.nix`.** The options of §2.8, and a two-node VM test.

### 5.3 Files

| File | Where | Written by | Contents |
|---|---|---|---|
| `<db>/replication.json` | both roles | `write_atomic` | `format`, `role`, the primary on a replica, the followers and holds on a primary, and `promoting` while a promotion runs |
| `<db>/dataset.json` | both | `reidentify` | gains `lineage` |
| `<db>/.seed-<id>/` | replica | the follower | a copy being downloaded, removed at open |
| `databases/.replaced-<ds>-<time>/` | replica | a lineage re-seed | the replaced directory, kept for salvage |

Backups and clones leave `replication.json` out, like `compaction.json`. A restore or a
clone of a replica is a primary.

## 6. Failure modes and crash safety

| Failure | What happens |
|---|---|
| The primary is unreachable or answers `5xx` | The follower retries with a backoff from 1 to 30 seconds. The state is `disconnected` and reads go on at the last applied commit. |
| The primary crashes | It never sent an unacknowledged commit, because the stream reads only published commits and a commit is published after it is durable ([CI §4.1](CI-commit-identity.md)). After its restart the stream resumes. |
| The replica crashes while applying | Only fsynced commits were published. WAL replay at open truncates a torn tail, and the follower asks for the commits after the replayed head. |
| The replica crashes during a download | The staging directory is removed at open, and the next round starts a new capture. |
| The replica crashes during `adopt_generation` | The same as a crash during a bulk commit ([C13 §4.9](C13-automatic-compaction.md)). Before the `CURRENT` switch, the old generation is current and the new directory is removed at open. After it, the new generation is current, with its catalog records synced before the switch. |
| The replica crashes during a promotion | `replication.json` records `promoting` with the new id before `reidentify` starts. The open finishes the promotion, which is idempotent. |
| The replica crashes during a lineage swap | F05's recovery of an in-place restore applies. A `.replaced-X` with no `X` is renamed back. |
| A retried page repeats commits | Commits at or before the head are skipped. |
| A commit fails a check of §4.2 | The state becomes `diverged`, the error is logged and counted, nothing more is applied, and reads go on. An operator decides whether to `reseed`. |
| The next commit is no longer readable on the primary | `410`, then a copy (§4.3). |
| The primary's dataset was deleted and created again | A new id with no lineage entry for the replica's id: `409 lineage-mismatch` that the replica cannot follow. It stops as `diverged`. |
| The primary was restored in place under a new id | The restore records `forkedFrom`. If the replica's head is at or before it, the replica follows as after a promotion. Otherwise it stops. |
| The replica's disk or quota is full | `stalled`, retried every 30 seconds. Nothing is skipped. |
| The primary's clock jumps | Timestamps come from the primary and are already clamped there. `lagMs` uses only the replica's clock. |
| A capture expires during a slow download | The next piece is `404`, and the follower starts a new capture. |
| Two servers both believe they are the primary | Their ids differ after a promotion, so their commits never share a name, and replicas follow only the lineage they were configured for. Writes to both are lost on one side. Fencing is the operator's job (§2.7). |

## 7. Security

* **Transport.** The primary's URL must be `https`, unless it is a loopback address, a
  Unix socket or `allow_http` is set. `ca_file` adds a trust root for a private CA. The
  replica sends its token only to the configured primary's origin and never follows a
  redirect to another origin.
* **Credentials.** The token comes from a file, never from the TOML file or a flag value,
  is read at each request, and is never logged. A WARN is logged when the file is group-
  or world-readable, as for F05's credential files.
* **Untrusted input.** A replica trusts its primary for data, but not for format. Patch
  rows are parsed with bounded lengths. A capture's manifest is validated as an F05
  manifest is: paths are relative, inside the dataset, without `..`, and sizes are
  bounded by the free space. Every piece is checked against its digest and the result
  against `sparkles::check`.
* **Server-side request forgery.** The primary's URL comes from the configuration file or
  flags. `follow` over HTTP takes a URL, needs `server-admin`, and is checked against the
  outbound policy ([Usage: Outbound requests](../USAGE.md#outbound-requests-service-and-load)).
* **Exposure.** Replication exposes the whole dataset to its token (§4.8). The endpoint
  name `replication` keeps such a token from querying.
* **Resource use.** Long polls count against the rate limiter's concurrency like other
  requests. Captures and holds have counts, lifetimes and generation limits. A page has a
  byte limit.
* **Split brain.** A replica refuses writes in the engine as well as over HTTP, and keeps
  its role across restarts, so a configuration mistake cannot make it a second primary.

## 8. Phasing

**Phase 1, applying RDF Patch (about 2 days).** The text and binary readers, the patch
endpoint with Fuseki's methods, content types and dispatch, the `patch` commit kind,
`prev` as a precondition, `TA`, prefix rows, the blank-node rule, dry runs, the C12
endpoint name, `sparkles patch`, `sparkles tools rdfpatch`, `Dataset.apply_patch` in
Python, the API documentation, and tests P1–P15.

**Phase 2, read replicas (about 2 weeks).**

* Engine: `Role`, `apply_replicated` with its checks and batched fsync,
  `adopt_generation`, `lineage`, `promote`, holds.
* Primary: the commit stream with its headers, captures, settings, the follower registry
  and holds.
* Replica: the follower, bootstrap from a capture or a backup, copies for bulk commits,
  gaps and lineages, settings, write refusals.
* `minCommit`, the `Sparkles-Replication` header, the status, readiness and metrics.
* Promotion, demotion, `follow`, `pause`, `resume`, `reseed`, and following lineages.
* Flags, the TOML file, the NixOS options and VM test, the CLI, the UI's replica badge
  and its `minCommit` after updates, documentation, and tests R1–R18.

**Phase 3.**

* Continuous archiving. A primary uploads each new WAL segment to an F05 repository
  between backups, as Litestream does. A replica can then bootstrap and catch up from the
  repository without the primary, and a restore can reach any archived commit.
* Synchronous replication, as `synchronous_commit = remote_apply`: a commit waits until
  N named replicas have applied it.
* `minCommit=latest`: a replica asks the primary for its head and waits for it, which
  gives linearizable reads at the cost of one round trip, as Raft's read index does.
* Write forwarding from a replica to its primary.
* Automated failover through an external lease (Consul, etcd or a Kubernetes Lease), as
  LiteFS chooses its primary.
* Following every dataset of a server, including creation and deletion.
* Shipping the full-text index in captures, and indexes local to a replica.
* Streaming bulk commits from a logged change set instead of a copy.

## 9. Acceptance examples

Setup for Phase 1: `sparkles serve --data /tmp/s` with an empty persistent dataset `ds`
whose id is `D`.

**P1. Text patch.**
```
POST /ds/patch   Content-Type: application/rdf-patch
TX .
A <urn:a> <urn:p> "1" .
A <urn:b> <urn:p> <urn:c> <urn:g> .
TC .
```
→ `200`, `"inserted": 2, "deleted": 0, "rows": 4`, `Sparkles-Commit: 1`.
`GET /$/commits/ds/1` has `"kind": "patch"`.

**P2. No net change.** `A <urn:a> <urn:p> "1" .` and
`D <urn:x> <urn:p> <urn:y> .` → `200`, `"committed": false` with a receipt, head 1.

**P3. Row order.** `A <urn:z> <urn:p> "1" . D <urn:z> <urn:p> "1" .` → no commit, and
`<urn:z>` is absent.

**P4. `prev`.** A patch with `H prev <urn:uuid:D#commit:1> .` and one new `A` → commit 2.
The same patch again → `412 prev-mismatch` with `"head": 2`, and nothing changes. With
`H prev <urn:uuid:00000000-0000-4000-8000-000000000000#commit:1> .` → applied, and
`"prevChecked": false`.

**P5. Abort.** `TX . A <urn:q> <urn:p> "1" . TA .` → `200`, `"aborted": true,
"committed": false`, and `<urn:q>` is absent. A `TA` after a `TC` aborts the whole patch
too.

**P6. Prefixes.** `PA "ex" <http://example.org/> .` → `"prefixesSet": 1`,
`"committed": false`, and `GET /ds/prefixes?prefix=ex` returns the IRI.
`PD "ex" <urn:g> .` removes it.

**P7. Round trip between datasets.** For random histories of updates with blank nodes,
named graphs and triple terms on dataset `a`, `GET /a/diff?from=0&to=head&format=patch`
applied to an empty dataset `b` gives a dump of `b` isomorphic to `a`'s. The same with
`format=patch-binary`.

**P8. Blank nodes of the same lineage.** `INSERT DATA { _:x <urn:p> 1 }` makes commit 3
with node `_:b1f`, say. `GET /ds/diff?from=2&to=3&format=patch` is applied with each `A`
turned into `D` and with its `prev` set to commit 3 → the quad is deleted. The same rows
with a foreign `prev` delete nothing.

**P9. Binary from Jena.** A patch written by Jena's `RDFChangesWriterBinary` with adds,
deletes and prefixes applies with the same result as its text form.

**P10. Media types.** `Content-Type: text/turtle` → `415`. `charset=ISO-8859-1` → `415`.
No content type → read as text. `GET /ds/patch` → `405`. `OPTIONS` → `Allow:
OPTIONS,POST,PATCH`.

**P11. Syntax.** `A <urn:a> <urn:p> .` → `400 patch-syntax` naming line 1 and a column,
and nothing changes. A patch whose third row is malformed applies none of its rows.

**P12. Dispatch.** `POST /ds` with `Content-Type: application/rdf-patch` applies the
patch.

**P13. Access.** A `read` token → `403`. A `write` grant on graph `urn:g` only: a row in
`urn:h` → `403`, a `PA` row → `403`. A token with `endpoints = ["update"]` → `403` on
`/ds/patch`.

**P14. Validation and dry run.** With a SHACL guard that rejects the patch's result →
`422` and no commit. `dryRun=true` with a valid patch → the preview, and no commit.

**P15. CLI.** `sparkles patch --loc db p.rdfp` prints `inserted 2 · deleted 0 · commit 1`.
`sparkles tools rdfpatch p.rdfp` prints the rows and `# Data: Adds=2 Deletes=0` on
standard error.

Setup for Phase 2: server `P` on port 3030 is the primary of `ds`, and server `R` on port
3031 replicates it with `--replica-of http://127.0.0.1:3030 --replicate ds`. Both are
persistent.

**R1. Bootstrap.** `P` has 1,000 commits, compacted once. Start `R`. Within seconds
`GET R/$/ready/ds` is `200` with `"state": "streaming"`. `R`'s dump equals `P`'s, and
`GET /$/commits/ds?limit=50` on both is equal except for `generation`.
`Sparkles-Dataset-Id` is the same on both.

**R2. Read your write.** An update on `P` returns `Sparkles-Commit: 1001`. A query on `R`
with `minCommit=1001` returns the new data with `Sparkles-Commit: 1001` or later.

**R3. Waiting ends.** Pause `R`'s follower. A query with `minCommit=1002&minCommitWait=1`
after a write on `P` → `503 commit-not-visible` with `Retry-After` and `Sparkles-Head`.

**R4. Writes refused.** `POST R/ds/update`, a Graph Store `PUT`, `R/ds/patch` and
`POST R/$/reason/ds` → `403 read-replica`. A library `Store::write` on `R`'s store fails
with `Error::ReadReplica`.

**R5. Crash and resume.** While a client writes 5,000 single-quad commits to `P`,
`kill -9` `R` twice. After restarts, `R`'s commits equal `P`'s with no gap and no repeat,
and with digests on, every digest matches.

**R6. Independent compaction.** Compact `P` and `R` at different times, with different
policies. Dumps match at every head, and `at=commit:N` reads match for every N that both
hold.

**R7. Gap.** Stop `R`. On `P`, with `--replication-hold-ttl 0`, make commits and compact
twice. When `R` starts again, it gets `410`, copies a generation and adopts it. Readers running
queries in a loop against `R` throughout see no error and never a smaller
`Sparkles-Commit`.

**R8. Bulk commit.** Load 300,000 triples on `P` (a bulk commit). `R` copies a generation,
its head equals `P`'s, and its catalog record has `"bulk": true` with `P`'s counts. With
`bulk = "stream"` the commit is applied from its changes instead and the dumps match.

**R9. Bootstrap from a backup.** `P` backs up at commit 500 to an `fs` repository. A
fresh `R` with `bootstrap = { repository = "r", backup = "latest" }` restores it,
streams 501 to the head, and receives from `P` far fewer bytes than the index's size.

**R10. Divergence.** A test hook inserts a quad into `R`'s store behind the follower. The
next commit that touches it, or the next quad-count check, stops `R` in state
`diverged`, increments `sparkles_replication_errors_total{code="diverged"}`, makes
`/$/ready/ds` answer `503`, and reads keep working.

**R11. Promotion.** Stop `P` at head 1,105, with `R` at 1,103. `POST
R/$/replication/ds/promote` → a new id `D2`, `forkedFrom { id: D, seq: 1103 }` and
`lineage` with `{ id: D, end: 1103 }`. The next write on `R` is commit 1,104 under `D2`.
A second replica `S` at 1,100 that is pointed at `R` takes `D2` and streams on. `P`,
started again as a replica of `R`, stops as `diverged`, and `reseed` replaces it and keeps
`.replaced-ds-…`, from which `sparkles diff` exports commits 1,104 and 1,105 as a patch.

**R12. `minCommit` across a failover.** On `R` after R11, `minCommit=1100` with
`Sparkles-Dataset-Id: D` → served at once. `minCommit=1105` with `D` →
`409 commit-not-in-lineage`. Any id never seen → `409 dataset-id-mismatch`.

**R13. Access.** `R`'s token with `endpoints = ["replication"]` replicates and gets `403`
on `P/ds/sparql`. A graph-limited token → `403` on `/$/replication/ds/commits`. No token
→ `401`. Replacing the token file's contents is picked up by the next request.

**R14a. Settings (Phase 2a).** On `P`, add a prefix and store a named query on `main`.
After one round, `R` has the prefix and runs the stored query by name; `PUT R/$/prefixes/ds`
and other replica settings mutations answer `403 read-replica`.

**R14b. Auxiliary index lifecycle (Phase 2b).** On `P`, turn the full-text index on
(`text.json`). `R` adopts the setting, reports `degraded` (`text-index-rebuilding`) under
C01 honouring `require_aux_indexes_ready` while building locally, then
answers indexed `text:query` lookups identically to `P`; `PUT R/$/text/ds` answers
`403 read-replica`.

**R15. Cascade.** Server `T` follows `R`. Its dump and commits equal `P`'s.

**R16. Lag.** With `P` taking 200 commits per second and `R` paused for 10 seconds,
`lagCommits` reaches about 2,000 and `lagMs` about 10,000. After resuming, both return to
0, and `sparkles_replication_lag_commits` shows the same.

**R17. NixOS.** A two-node VM test configures `services.sparkles.replication`, writes on
the primary, and reads the write on the replica with `minCommit`.

**R18. Performance (bench, not CI).** On one machine with the 10.5M-triple dataset,
a bootstrap by capture takes under 10 seconds. A replica keeps up with the update-heavy
benchmark with a p99 `lagMs` under 1 second. Applying 50,000 single-quad commits takes
less time on the replica than making them took on the primary. The numbers go to
`docs/BENCHMARKS.md`.

## 10. Rejected alternatives

* **Physical replication of WAL bytes and generation files**, as PostgreSQL streams WAL.
  A Sparkles WAL holds generation-local ids, so a replica could apply it only to a
  byte-identical generation. Every compaction on the primary would then have to be sent
  to every replica as a full index, and both sides would have to run the same index
  format. The logical stream costs a re-intern of terms per change, and lets replicas
  compact on their own and run a newer version.
* **The public change feed as the replication protocol.** It has a row budget, refuses
  large commits with `507`, filters graphs by the caller's grants, and carries none of
  the metadata a replica must keep. A separate stream keeps the feed simple for its
  readers.
* **Shipping SPARQL Update text** (statement-based replication). `NOW()`, `RAND()`,
  `UUID()`, `STRUUID()`, `BNODE()`, `SERVICE` and `LOAD` give different results on each
  server. Net changes are deterministic.
* **Push from the primary.** The primary would need credentials for every replica,
  a queue and retries for each, and a way through the replica's firewall. Pull needs
  nothing on the primary beyond a read endpoint, and a replica resumes by naming its
  head.
* **Followers that read the primary's files**, as Oxigraph's `open_secondary` follows a
  RocksDB primary. That needs a shared file system, and Sparkles' collection of
  generations and its memory maps assume one process owns the directory.
* **Consensus (Raft) in Phases 1 and 2.** Raft acknowledges a commit after a majority has
  written it, so every write pays a network round trip and a remote fsync. It needs three
  or more voting servers, leader election with terms, log matching that can truncate a
  follower's log, and membership changes. In Sparkles, durability is a local WAL fsync
  under a single writer lock, and commit numbers are assigned by that writer. Putting
  Raft under it would rewrite the commit path, the WAL format and the recovery rules for
  a guarantee that most deployments of a read-heavy RDF store do not need. Manual
  promotion with lineages detects lost writes, and Phase 3's synchronous replication and
  external leases cover more of the need without a consensus log in the store.
* **Keeping the dataset id on promotion.** Two servers could then hold different data
  under one (id, seq) pair, which CI forbids and no client could detect (§4.7).
* **Replicating every compaction as a generation copy.** The network cost of a full index
  per compaction, against the CPU of a local compaction (§4.4).
* **Applying bulk commits from their changes by default.** The primary would compare two
  full states for each one, and the change set can be as large as the dataset. A copy of
  the generation is sequential reads on the primary. `bulk = "stream"` remains for links
  where bandwidth costs more than the primary's CPU.
* **A 307 redirect of writes from a replica to the primary.** A client would resend its
  credentials and body to another origin, which a browser and many HTTP clients do not do
  safely. The refusal names the primary when the operator allows it.
* **Jena's blank-node labels as identities.** Sparkles stores blank nodes as numbers, and
  keeping arbitrary labels would add a label table to every store. The rule of §2.2
  covers patches from Sparkles exactly and treats other labels as `INSERT DATA` does.
* **One commit per `TX … TC` block** as the default. Fuseki applies a patch in one
  transaction, and clients written against it expect that. It stays open question 3.

## 11. Open questions

1. **Spec ids.** This spec takes F10. Branches, encryption at rest and other storage specs
   are being written at the same time and may collide. A branch is a second lineage of
   one dataset, and whether a replica follows branches waits for that spec.
2. **Bulk commits.** `copy` is the default. Should `auto` choose by the change count
   against the dataset's size? Logging bulk change sets, F06's alternative B, would make
   streaming cheap and remove the question.
3. **One commit per transaction** with `?txn=each` for patches with several `TX` blocks,
   as RDF Delta logs them.
4. **Idempotent patches by `H id`.** Recording each patch's id with its commit would let a
   retried patch answer with its earlier commit instead of `412`. That needs an index of
   ids in the annotations.
5. **Readiness defaults.** Lag thresholds are off by default, so a disconnected replica
   stays ready. Should a default `max_lag_seconds` drain it after a few minutes?
6. **Hold lifetime.** One hour, sharing the generation limit with the retention window.
   Should holds have a byte limit of their own, as `max_slot_wal_keep_size` is?
7. **Automatic re-seed after a divergence.** Default: stop and wait for an operator,
   because it discards commits.
8. **Promotion permission.** `server-admin`, or `admin` on the dataset?
9. **`minCommit` on writes.** A primary could take it as a precondition of a write, so a
   client's writes stay ordered across sessions.
10. **Replicating users, tokens and grants** for a fleet of identical replicas, or leaving
    that to the configuration management that already writes the auth file.
11. **Indexes local to a replica.** A replica dedicated to vector search could keep its
    own vector indexes instead of following the primary's settings.
12. **In-memory replicas.** A replica must be persistent in Phase 2. An in-memory
    replica would bootstrap into memory at each start.
13. **Blank-node rule for patches.** A parameter `bnodes=stored|local` would let a client
    choose the rule of §2.2 instead of inferring it from `prev`.
14. **Graph terms on prefix rows.** Accepted and not narrowing, as in Jena. Should Sparkles
    refuse them instead, since it cannot honour them?

The questions below were added after the original spec as later features introduced
derived state and deployment requirements outside §§1–10. Section 13
([§13](#13-replication-and-high-availability-design)) resolves every question from 15
through 23 along with the choices on cluster state, synchronous defaults and single-source
consensus-store leadership (deferring opt-in writes during lease-store outage as a
separate future design item), closing roadmap item 280. The original questions and early
proposals stay below as historical context.

15. **Derived state on a replica.** For each kind of derived state, does a replica follow
    the primary's result or rebuild it locally? This covers incremental views
    ([F13](F13-incremental-views-and-provenance.md)), projections, algorithm views
    ([F14](F14-graph-algorithms.md)), materialized inference
    ([F16](F16-materialization-at-scale.md)), query-time reasoning settings
    ([F17](F17-query-time-reasoning.md)), mappings and virtual graphs
    ([F19](F19-mappings-and-virtual-graphs/README.md)), and full-text analyzer dictionaries.
    §4.5 and §4.6 answer this only for the full-text, vector and spatial indexes.
16. **Branches.** Open question 1 waited for the branches spec, which is now
    [F09](F09-branches-and-merges.md). Does a replica follow every branch, a chosen set,
    or only the main lineage, and how do branch commits appear in the commit stream?
17. **Encryption at rest.** How do captures, the commit stream and archive segments carry
    data from an encrypted dataset ([F11](F11-encryption-at-rest.md)), and which keys does
    a replica need?
18. **Fencing and data-loss guarantees of automated failover.** Phase 3 elects the primary
    through an external lease, as Patroni does for PostgreSQL. The old primary refuses
    writes before its lease expires, which assumes bounded clock drift. With
    `--sync-replicas`, a commit is acknowledged as degraded after a timeout, so no lost
    writes holds only in strict mode. The spec should give a table of failure modes, such
    as a partition, a paused process, clock drift and a lost lease store, with the
    guarantee in each.
19. **Kubernetes deployment.** The Helm chart runs a single-replica StatefulSet. How do
    roles, readiness, promotion and the lease map onto the chart?
20. **Scope.** Replication gives read scaling and high availability. Writes and data size
    still scale only with one node. Should the spec state sharding as a non-goal, or name
    where it would go?
21. **Estimate.** Phase 2 was estimated at about two weeks before the features in
    question 15 existed. What is the estimate now?
22. **Joining a peer and its credentials.** A replica joins today by static
    configuration: an operator writes the primary's URL, a CA file and a bearer token
    from a replication-only grant (§4.8), and the primary learns of the follower from its
    first request. There is no enrollment step, no discovery of peers and no way to
    rotate a token without editing both servers. With lease-based failover any replica
    can become the primary, so every peer needs a token that the others accept and
    credentials for the lease store. Should peers enroll with a one-time join token,
    authenticate each other with mutual TLS (item 63), or use the identity of the
    platform, such as a Kubernetes service account? How are tokens rotated, how are
    users and grants kept in step across peers (open question 10), and how does a
    joining replica get the keys of an encrypted dataset (question 17)?

23. **High availability as a whole.** Questions 18 and 22 cover fencing and identity, but
    the spec has no single account of how a cluster survives a node failure. It should
    state recovery time and data-loss targets for the default and strict settings,
    how many nodes a deployment needs (the lease store's quorum, such as three etcd
    members, separate from the Sparkles nodes), whether the lease and the primary are
    per server or per dataset, and how clients reach the new primary, through a
    Kubernetes Service that selects the leader, a load balancer health check, or write
    forwarding from replicas. It should also say how a dead node is replaced, by joining
    a new one and bootstrapping it from a backup, and what happens when the lease store
    itself is lost, where writes should stop rather than risk two primaries.

### Recommended direction for question 22

The maintainer accepted this direction on 2026-10-24. Item 280 turns it into the design of
§2 and §7 and settles the points left open below.

* **Identity.** Peers authenticate each other with mutual TLS. Each node generates its own
  key pair, and its private key never leaves it. A cluster CA issues each node a
  certificate that names the node and the cluster, and that certificate replaces the
  replication bearer token between peers. Certificates last about a day, and a node renews
  its own with its current certificate, so rotation needs no operator. Removing a node
  stops its renewals, and a short revocation list covers the hours its last certificate
  has left.
* **Three ways to provision a node.** All three end with the same certificate and the
  same mutual TLS.
  * Static files stay supported. An operator, the NixOS module or cert-manager writes the
    CA certificate, the node's certificate and its key, and the node reloads them when
    they change. This suits deployments managed from Git.
  * A join token is the default for clusters that run their own CA, as kubeadm, k3s,
    Consul and CockroachDB do it. `sparkles cluster token create --ttl 1h --role replica`
    prints a single-use token that holds a secret and the SHA-256 hash of the cluster CA
    certificate. The joining node runs `sparkles serve --join URL --join-token TOKEN`
    against any member, and the bootstrap exchange below gives it a certificate. The
    server stores only a hash of the secret, spends the token on first use and records an
    audit event. An optional manual approval mode holds each join until an admin accepts
    it.
  * Platform identity fits Kubernetes. A node proves who it is with a projected service
    account token that the cluster checks through the TokenReview API, or cert-manager,
    Vault or SPIFFE issues its certificate directly. This replaces the join token and
    keeps mutual TLS.
* **Bootstrap exchange.** The first node creates the cluster CA locally with
  `sparkles cluster init`, so nothing crosses the network. A joining node has no
  certificate yet, so its first connection is TLS that authenticates only the server. The
  node accepts the server's chain only if it ends at a CA certificate whose hash matches
  the hash in the token, which is how kubeadm's `discovery-token-ca-cert-hash` stops a
  node from joining an impostor. The node then generates its key pair and sends a
  certificate signing request with a proof of the token secret. The proof is an HMAC over
  the request and the TLS exporter value of RFC 9266, so a proof taken from one
  connection cannot be replayed on another. The server checks the proof, spends the
  token, and returns the signed certificate with the CA chain. Every later connection is
  mutual TLS. With platform identity the service account token takes the place of the
  proof, and the CA bundle comes from the platform, such as a ConfigMap.
* **Cluster state.** The member list, roles, users, tokens, grants, shared settings, the
  CA certificate and wrapped dataset keys need one store that every peer reads. It can be
  a small system dataset that replicates through the commit stream like any other, which
  also answers open question 10, or a dedicated store such as etcd, which the lease may
  already use. Item 280 chooses between them. Discovery comes from this state, so a joining
  node needs only one seed address and no gossip protocol is required. The leader lease
  stays in the external store of §8 Phase 3.
* **The CA key across failover.** With the built-in CA, the CA key is encrypted to each
  peer that can be promoted and reaches only those peers. Read replicas that are never
  promoted do not receive it. Production deployments can use an external CA, such as
  cert-manager or Vault, so that no Sparkles node holds a signing key.
* **Keys of encrypted datasets.** Encryption follows the envelope model of
  [F11](F11-encryption-at-rest.md). With a KMS or Vault (item 65), each node authenticates
  to the KMS with its own identity and Sparkles moves no key material. With the built-in
  setup, each dataset key is wrapped with HPKE (RFC 9180) to the public key of every
  authorized node and kept in the cluster state. The primary wraps the key for a node
  when its join is approved, and removing a node deletes its wrapped copy, with an
  optional key rotation so the node cannot read later data. A replica must decrypt to
  answer queries, so membership for a dataset and holding its key are the same thing.
* **Libraries.** rustls provides TLS and the exporter, rcgen generates certificates and
  signing requests, and an HPKE crate wraps keys. No new cryptography is written.
* **Phasing.** Phase 2 ships static configuration with mutual TLS from files. A Phase 2b
  adds join tokens and the built-in CA with automatic renewal. Phase 3 adds the cluster
  state store, key wrapping and Kubernetes identity next to lease failover.

### Proposed direction for questions 18 and 23

This is a proposal for item 280 to confirm or change. It follows Patroni's design for
PostgreSQL where the problems are the same, and adds fencing tokens so that a stale
primary cannot have a write acknowledged.

* **Leadership scope.** One lease per cluster names the primary server, which takes the
  writes of every dataset. The maintainer chose this on 2026-10-24. Per-dataset leases
  would spread write load across servers, but they multiply leases, fencing and client
  routing, so they wait for a measured need.
* **Topology.** The recommended cluster is three Sparkles nodes: the primary, one
  synchronous replica and one asynchronous replica. The lease lives in a store that has
  its own quorum, which is the Kubernetes API, a three-member etcd or a Consul cluster.
  Two Sparkles nodes work with an external lease store but cannot keep both no data loss
  and write availability through a failure.
* **Synchronous quorum.** `--sync-replicas 1` with two replicas acknowledges a commit when
  either replica has applied it, as PostgreSQL's `ANY 1` does. One node can then fail
  without losing an acknowledged commit and without blocking writes.
* **Fencing tokens.** Each lease acquisition has an epoch that only grows, taken from the
  lease store's revision. The primary writes its epoch into every commit's WAL record and
  stream page. A replica refuses commits from an epoch older than the newest it has seen,
  and acknowledges only commits of the current epoch. A primary that paused and woke
  after losing its lease therefore cannot get a strict synchronous commit acknowledged,
  whatever its clock says. The primary also fences itself. It stops taking writes when
  its renewal deadline passes on its monotonic clock, before the lease's TTL can expire
  in the store, which assumes only that clock rates drift by a bounded amount.
* **Timing and targets.** The defaults are a 10-second lease, renewal every 3 seconds and
  self-fencing at 7 seconds. Writes return 10 to 20 seconds after the primary fails,
  which is detection plus a bounded catch-up. In strict synchronous mode no acknowledged
  commit is lost. In asynchronous mode the loss is at most the lag of the promoted
  replica.
* **Choosing the new primary.** A replica can take the lease only when it is healthy,
  its lag is under `failover_max_lag`, and it is not marked `nofailover`, as Patroni's
  `maximum_lag_on_failover` and tags work. A synchronous replica is preferred, then the
  highest applied commit, then a configured priority. It takes the lease, applies the
  rest of what it received and then accepts writes under the new epoch.
* **Client routing.** Health endpoints serve load balancers. `GET /$/health/primary`
  answers 200 only on the primary that holds the lease, and `GET /$/health/replica`
  answers 200 on a replica within its lag limits, as Patroni's REST API does for HAProxy.
  On Kubernetes the leader labels its pod with `sparkles.io/role=primary`, one Service
  selects that label for writes and another selects every ready pod for reads. Write
  forwarding from a replica stays optional, because the replica must forward the
  caller's identity over mutual TLS. `minCommit` keeps reading your own writes across the
  switch.
* **Planned switchover.** `sparkles cluster switchover --to NODE` stops writes on the
  primary, waits until the target has applied the head, and hands it the lease. It loses
  nothing and pauses writes for a few seconds. Rolling upgrades use it after upgrading
  the replicas first, which the logical stream allows because replicas may run a newer
  version.
* **A former primary.** When it starts and sees a newer epoch in the lease store, it
  becomes a replica. If it holds commits after the fork, they were never acknowledged in
  strict synchronous mode, so it re-seeds automatically and keeps the old directory for
  salvage, as `pg_rewind` does for PostgreSQL. In asynchronous mode those commits may
  have been acknowledged, so it stops in `diverged` and waits for an operator, as §2.7
  describes.
* **Replacing a node.** A new node joins with a join token or as a recreated StatefulSet
  pod, bootstraps from the newest backup and catches up from the archive of §8 Phase 3 or
  from the primary's holds.
* **Losing the lease store.** No primary can renew, so the primary fences itself and
  writes stop, while every node keeps serving reads. A failsafe mode could keep writes
  going through such an outage. It is an open choice, described under the options below.
* **Observability.** The epoch, lease holder, renewal age and failover count are metrics,
  and every promotion, demotion, switchover and fence is an audit event.
* **Testing.** NixOS VM tests inject faults in the manner of Jepsen. They partition the
  network, pause the primary with SIGSTOP, skew clocks, and stop the lease store, while a
  client records its writes. A checker then proves that no acknowledged write was lost
  in strict mode, and that no two primaries accepted writes in the same epoch.

The maintainer has not settled the following choices. Item 280 lays out the tradeoffs of
each and asks before Phase 3 is designed in full.

* **The default synchronous mode.** The maintainer leans toward strict, and the decision
  waits until Phase 3.
  * Strict by default never acknowledges a commit that no replica has applied, so a
    failover loses nothing that a client was told succeeded. Writes block, and fail at
    the timeout, when no synchronous replica is reachable, so a three-node cluster stops
    writing if both replicas are down.
  * Degrading by default acknowledges a commit after the timeout with
    `Sparkles-Replication: degraded`, so writes continue with one node, but a failover
    during the degraded period can lose those commits. This matches PostgreSQL with
    `synchronous_standby_names` cleared by hand, and Patroni's
    `synchronous_mode` without `synchronous_mode_strict`.
  * Asynchronous by default has the lowest write latency and the largest loss window, and
    leaves synchronous replication to deployments that ask for it.
* **Failsafe mode when the lease store is lost.**
  * Without it, losing the lease store stops writes cluster-wide until the store returns,
    even though every Sparkles node is healthy. The store is then as critical as the
    primary, which pushes operators toward a highly available store such as the
    Kubernetes API or a three-member etcd.
  * With it, a primary that cannot renew asks every member it knows of, over mutual TLS,
    to confirm it as primary, and keeps writing while all of them answer within the
    renewal interval. A member that confirms promises not to take the lease, or follow
    anyone else, until the store returns. If any member does not answer, the primary
    fences itself as it would without the mode. Patroni's `failsafe_mode` works this way.
    It is safe only when the member list is complete and current, which ties it to
    the cluster state of question 22, and it adds a second path to leadership that the
    fault-injection tests must cover.
  * A middle option keeps the mode off by default and enables it only where the lease
    store is known to be less available than the Sparkles nodes, such as a single etcd
    member.
  * The maintainer prefers the middle option, and the decision is confirmed when Phase 3
    is implemented.

## 12. Sources

* **Sparkles repository, read for this spec:**
  * `crates/sparkles-core/src/patch.rs`, the RDF Patch writer and its Thrift encoding;
  * `crates/sparkles-core/src/store.rs`, the `WriteTxn` commit path (`commit_inner`,
    `publish_log`, the WAL record, `sync_commit`, the compaction tap), blank-node labels
    (`bnode_for`, `parse_bnode_label`), `StoreOptions::bulk_threshold`,
    `index_config_files`;
  * `crates/sparkles-core/src/store/wal.rs`, `store/changes.rs`, `store/backup.rs` by name;
  * `crates/sparkles-core/src/guard.rs`, `WriteOptions`;
  * `crates/sparkles-core/src/commit.rs`, the commit kinds, `reidentify`, `ForkedFrom`, the
    WAL flags;
  * `crates/sparkles-http/src/changes.rs`, the change feed;
  * `docs/API.md`, the change feed, blank nodes, permissions, graph-level access control,
    tokens, readiness and write previews;
  * `nix/module.nix`, the options of the backup configuration;
  * the specs [CI](CI-commit-identity.md), [F06](F06-snapshots-and-point-in-time.md) and
    [C13](C13-automatic-compaction.md) in full, [F05](F05-snapshot-repositories/README.md) §§1,
    2.1–2.3, 4, 5.1–5.5, 11, 12 and the Outcome, and the index and format of
    [PROVENANCE.md](PROVENANCE.md).
  * The project's private planning notes, for this item's place in the order of work
    only. `docs/COMPARISON.md` has a row that describes another product's deployment.
    This spec does not use it.
* **Apache Jena sources (Apache-2.0), read for behaviour.** No code was copied.
  * `jena-fuseki2/jena-fuseki-core`: `servlets/PatchApply.java` for the methods, the
    content types, the `415` answers, the single transaction and `TA`.
    `build/FusekiConfig.java` and `server/OperationRegistry.java` for the `patch`
    endpoint and the dispatch by content type. `servlets/ServletOps.java` for the `200`
    on success.
  * `jena-rdfpatch`: `text/RDFPatchReaderText.java` for the rows, `TB`, `<_:label>` and
    triple terms. `changes/PatchCodes.java` for the row codes and `Z`.
    `changes/RDFChangesApply.java`, which ignores headers and puts prefixes on the graph's
    mapping. `changes/RDFChangesExternalTxn.java`, where `TA` aborts.
    `RDFPatchConst.java` for `id`, `prev`, `.rdfp` and `.trp`.
  * `jena-cmds`: `rdfpatch/rdfpatch.java`, the `rdfpatch` command.
  * `jena-arq`: `sparql/core/GraphView.java`, where a graph's prefixes are the dataset's,
    and `riot/WebContent.java` for the media types.
* **Fetched:**
  * Apache Jena, "RDF Patch", https://jena.apache.org/documentation/rdf-patch/;
  * RDF Delta, https://afs.github.io/rdf-delta/, "RDF Patch Logs",
    https://afs.github.io/rdf-delta/rdf-patch-logs.html, and "Delta",
    https://afs.github.io/rdf-delta/delta.html;
  * PostgreSQL documentation, "Log-Shipping Standby Servers",
    https://www.postgresql.org/docs/current/warm-standby.html, and "Hot Standby",
    https://www.postgresql.org/docs/current/hot-standby.html;
  * LiteFS, "How LiteFS works", https://docs.fly.io/litefs/how-it-works;
  * Oxigraph 0.3.22 `Store` documentation,
    https://docs.rs/oxigraph/0.3.22/oxigraph/store/struct.Store.html.
* **Cited from general knowledge, not fetched:** Litestream's design (WAL shipping to
  object storage, restore from snapshot and WAL); D. Ongaro and J. Ousterhout, "In Search
  of an Understandable Consensus Algorithm" (USENIX ATC 2014) and the etcd documentation
  on cluster sizes; PostgreSQL's `pg_promote`, timelines and `pg_rewind`; RFC 9110,
  RFC 9530, RFC 9651 and RFC 6648.

## 13. Replication and high availability design

This section settles open questions 15 through 23 of §11 and defines the complete
replication and high-availability contract for Phases 2a, 2b and 3 before implementation
begins under roadmap item 66. It integrates branch history ([F09](F09-branches-and-merges.md)),
snapshot repositories ([F05](F05-snapshot-repositories/README.md)), encryption at rest
([F11](F11-encryption-at-rest.md)), managed evidence history
([C25](C25-evidence-and-assessments.md)), durable jobs
([C26](C26-durable-jobs-and-delivery.md)), bounded view preparation
([C29](C29-bounded-view-preparation/README.md)), access control and revocation
([C09](C09-dataset-access-control.md), [C12](C12-graph-access-control.md),
[C12b](C12b-triple-access-control.md)) and degraded startup readiness
([C01](C01-observability-and-budgets.md)).

### 13.1 Topology, roles, scope and peer enrollment

Sparkles replication provides read scaling and single-writer high availability for datasets
whose writes and storage fit on one primary server. Horizontal write sharding and
multi-primary active-active writes are out of scope for F10. Partitioning one dataset
across independent writers would require a separate distributed storage and query design.

#### Leadership scope and cluster sizing

In Phases 2a and 2b, roles are configured statically per dataset as `primary`, `replica`
or `demoted`, allowing one server to follow datasets from one or more primaries and
allowing cascading replicas. In Phase 3, high availability uses one cluster-wide leader
lease so that one primary server accepts writes for every cluster-managed dataset.
Cluster-wide leadership avoids multiplying leases, fencing tokens and client routing rules
across datasets.

A production high-availability cluster consists of three promotable Sparkles nodes paired
with an external consensus lease store that holds its own quorum. The external lease store
is the Kubernetes API, a three-member etcd cluster or a three-member Consul cluster, kept
separate from the Sparkles nodes. Under `--sync-replicas 1`, the three-node synchronous
cohort tolerates one Sparkles node failure while preserving both zero acknowledged data
loss and write availability. Two Sparkles nodes with an external lease store cannot keep
both zero acknowledged data loss and write availability across a single node failure.

#### Peer identity, genesis, enrollment and custody

Peer-to-peer replication and cluster-control connections use mutual TLS built on the
client-certificate support of [C09](C09-dataset-access-control.md) (roadmap item 63).
Static Phase 2a deployments that do not configure peer certificates may continue using
`--replication-token-file` bearer authentication over TLS (authorized by the token's
`endpoints = ["replication"]` grant), and `allow_http` remains limited to loopback and
test environments. Each node generates its own TLS private key (`peer.key`) and its
separate X25519 HPKE key pair (`hpke.key`, §13.5) locally and never exports private keys
across the network.

Phase 2a deployments using static file mutual TLS configure an explicit static peer
allowlist (`--peer-roster-file` or `[[replication.peers]]`, mapping each `nodeId` to its
`role` and `leafSpkiSha256`), reloaded without restart alongside certificate files.

In Phase 2b, first-node initialization runs `sparkles cluster init` before starting peers,
minting a stable `clusterIncarnation` UUIDv4 (or accepting a required persistent install
UUID), generating the initial node's `nodeId`, `peer.key` and `hpke.key`, initializing a
built-in cluster CA (`CA_v1`) or loading an operator `--external-ca` bundle, signing the
initial node's certificate, and creating one versioned authoritative local enrollment and
membership file (`cluster-enrollment-state.json`, alongside `dataset-keys.json` for
built-in F11 wrapping).

In Phase 3, initial cluster genesis supports two deterministic, non-circular paths that
never rely on an already-formed `authority_cohort` to enroll the initial voters:

* Static and GitOps deployments may pre-provision distinct initial voter identities
  (`nodeId`, locally held `peer.key` and `hpke.key`, and signed certificates via static
  mTLS or platform PKI) together with an immutable genesis roster and a deterministic
  initial cluster-state snapshot at `clusterStatePos = 0` (encoding that genesis roster,
  initial empty dataset catalog `catalogVersion = 0`, initial key manifest
  `keyVersion = 0`, and initial authority baseline `authorityEpoch = 0`,
  `authorityDigest`). The static installer stages those exact identical initial
  cluster-state bytes durably on at least `N_auth + 1` (by default all `M_auth`) initial
  voters—each verifying `SHA-256(initialClusterStateBytes) == clusterStateDigest`—and
  pre-creates the consensus-store cluster record in `promotionPhase = "genesis-ready"`
  already carrying `clusterIncarnation`, CA trust identity, `committedRoster = {
  committedRosterVersion: 1, committedRosterDigest }`, matching `cohortBarrier = {
  cohortVersion: 1, sync_cohort, authority_cohort, barrierPositions: { clusterStatePos:
  0 } }`, and `clusterStateRoot = { clusterStatePos: 0, clusterStateDigest,
  catalogVersion: 0, keyVersion: 0, authorityEpoch: 0, authorityDigest }`. Initial voters
  verify their staged `clusterStatePos = 0` bytes against `clusterStateRoot` and
  `committedRosterDigest` before contending for first lease acquisition (`fencingEpoch =
  1`), transitioning `genesis-ready -> activating -> active` with client writes closed
  until activated.
* Single-`StatefulSet` Kubernetes Helm installs (§13.6) and `sparkles cluster init` +
  join-token day-0 clusters use a minimal **Lease-backed `genesis` registration phase**.
  The installer or `sparkles cluster init` pre-creates the single persistent
  consensus-store cluster record in `promotionPhase = "genesis"`, storing
  `clusterIncarnation`, `targetVoters = M_auth` (default 3), `bootstrapCaSha256`, the
  designated `bootstrapSeedNodeId`, and an empty `genesisSlots` table while holding all
  client data writes strictly closed and forbidding first lease acquisition until genesis
  finalizes. The designated **bootstrap seed** (the `sparkles cluster init` host or
  Kubernetes ordinal `0`, holding the initialized built-in CA signing key locally with
  mode `0600` and authenticating to the consensus store with its platform or cluster write
  credential) registers itself in slot `0` and verifies each remaining initial voter's CSR
  and authentication (via a single-use `sparkles cluster init` join token with Ed25519 +
  RFC 9266 `tls-exporter` proof, or Kubernetes `TokenReview` plus live Pod owner-UID
  verification bound to the CSR in §13.6). Before returning HTTP `200`, the bootstrap seed
  mints the leaf certificate and commits `(slotIndex, tokenHashOrPodUid, csrSha256,
  issuedCertPem, nodeTuple = { nodeId, role, leafSpkiSha256, hpke_pub })` directly into
  the persistent consensus record's `genesisSlots` in **one atomic CAS**—using the
  external consensus store itself as the pre-quorum durable commit log instead of
  requiring an `N_auth = 1` peer receipt. (When external platform PKI such as
  cert-manager, Vault or SPIFFE supplies each pod's leaf certificate, the verifier/seed
  commits `(slotIndex, podUid, csrSha256 = certSha256, nodeTuple)` into `genesisSlots` via
  the same atomic CAS.) If the bootstrap seed crashes after the CAS and before returning
  HTTP `200`, restarting the bootstrap seed recovers `genesisSlots` directly from the
  consensus record, returning the cached `issuedCertPem` idempotently on an exact
  `(tokenId, csrSha256)` retry and rejecting any differing `csrSha256` with `409
  token-already-used`. Once all `M_auth` distinct slots are filled, the bootstrap seed
  (`bootstrapSeedNodeId`, `slotIndex = 0`) deterministically constructs the initial
  cluster-state snapshot at `clusterStatePos = 0` (carrying the frozen genesis roster,
  initial empty catalog `catalogVersion = 0`, initial key manifest `keyVersion = 0`, and
  initial authority baseline `authorityEpoch = 0`, `authorityDigest`), fsyncs it locally,
  and stages it onto the remaining initial voters listed in `genesisSlots` via a dedicated
  genesis-only mutual-TLS RPC **`StageGenesisClusterState`** (never through ordinary peer
  streams or the post-acquisition recovery path). Each receiving voter authenticates the
  caller's peer certificate against `genesisSlots` and verifies directly against a fresh
  linearizable read of the consensus record that `promotionPhase == "genesis"`,
  `clusterIncarnation` matches, all `M_auth` slots in `genesisSlots` are filled, the
  caller is `bootstrapSeedNodeId` (`slotIndex = 0`) with its committed `leafSpkiSha256`,
  the receiver itself is listed in `genesisSlots`, and the payload matches byte-for-byte
  the deterministic `clusterStatePos = 0` snapshot and `clusterStateDigest` derived from
  the committed `genesisSlots` (rejecting any wrong caller, wrong phase or mismatched
  position-0 payload). On success, the receiver durably writes and `fsync`s
  `clusterStatePos = 0` and returns a signed durable acknowledgment bound to
  `(clusterIncarnation, clusterStatePos = 0, clusterStateDigest, committedRosterDigest,
  voterNodeId)`, while keeping all ordinary peer streams, captures and client traffic
  strictly closed (`503 genesis-incomplete`). Once the bootstrap seed holds durable
  `StageGenesisClusterState` acknowledgments from at least `N_auth` distinct peer voters
  alongside its own fsynced copy (`N_auth + 1` total, by default all `M_auth`), it
  executes **one atomic genesis finalization CAS** on the consensus record transitioning
  `promotionPhase` from `"genesis"` to `"genesis-ready"` while committing
  `committedRoster = { committedRosterVersion: 1, committedRosterDigest }`, matching
  `cohortBarrier = { cohortVersion: 1, sync_cohort, authority_cohort, barrierPositions: {
  clusterStatePos: 0 } }`, and `clusterStateRoot = { clusterStatePos: 0,
  clusterStateDigest, catalogVersion: 0, keyVersion: 0, authorityEpoch: 0,
  authorityDigest }`. No contender may enter `activating` while `promotionPhase ==
  "genesis"`. If the finalization CAS reply is lost or the bootstrap seed restarts before
  first acquisition, recovery reads the consensus record: if `promotionPhase ==
  "genesis-ready"`, eligible voters immediately contend for `fencingEpoch = 1` and run
  `genesis-ready -> activating -> active` against that exact committed `clusterStateRoot`
  and `cohortBarrier`; if `promotionPhase == "genesis"` still stands, the restarted
  bootstrap seed idempotently re-runs `StageGenesisClusterState` with the identical
  deterministic `clusterStatePos = 0` snapshot derived from the committed `genesisSlots`
  and retries the finalization CAS.

In both genesis paths, every subsequent *dynamic* enrollment (`POST /$/cluster/enroll` or
Kubernetes `TokenReview`) executes as an ordinary authority-quorum-committed transaction
after activation. The installation `clusterIncarnation` persists across retries and
upgrades; a blank PVC, missing signer or absent cluster record never authorizes a second
genesis.

Three provisioning paths produce the same peer certificate and mutual TLS identity.

* Operators managing configuration from Git or NixOS supply static CA, node certificate,
  private key and peer roster files that the server reloads without a restart when they
  change. This path ships in Phase 2a and also serves Phase 3 pre-provisioned genesis.
* Clusters using the built-in cluster CA enroll dynamic peers (and day-0 initial voters
  during Lease-backed `genesis` registration in Phase 3) through `POST /$/cluster/enroll`,
  which is the single peer endpoint admitted over server-authenticated TLS without a
  client certificate.
  `sparkles cluster token create --ttl 1h --role replica|promotable` generates a
  single-use join token encoding `(tokenId, seed, caCertSha256)`. Both token creation and
  the joining node deterministically derive an Ed25519 enrollment key pair
  `(ek_priv, ek_pub)` from `HKDF-SHA256(seed, info="sparkles/enroll-v1/" || tokenId)`.
  The primary stores only `(tokenId, ek_pub, role, expiresAt, state)` in its authoritative
  enrollment store and never stores `seed` or `ek_priv`. The joining node verifies the
  seed's TLS identity and CA bundle against an independently authenticated roster (§13.1)
  or the pre-created consensus-store `bootstrapCaSha256` during `genesis`, generates
  local `peer.key` and `hpke.key`, constructs a CSR carrying its TLS public key and
  `hpke_pub`, and signs `("sparkles/enroll-v1" || tokenId || SHA-256(CSR) ||
  tlsExporter)` with `ek_priv`, where `tlsExporter` is the 32-byte RFC 9266 `tls-exporter`
  channel binding (`EXPORTER-Channel-Binding`, empty context, RFC 9266 §§2, 4.1). Each
  enrollment attempt uses a fresh TLS connection and exporter, permits **exactly one
  enrollment authentication per TLS connection**, and closes the connection immediately on
  completion so no exporter value can ever be reused.
  Token spend, CSR hash, role, active roster update and cached certificate issuance
  (`issued(nodeId, csrSha256, certPem)`) commit in **one atomic durable decision**: in
  Phase 2b by serializing writers to `cluster-enrollment-state.json`, fsyncing the
  replacement file, atomically renaming and fsyncing its parent directory before returning
  success (rebuilding any in-memory or derived projection from that single authoritative
  file on startup before admitting peers); during Phase 3 `genesis` by the bootstrap seed
  committing `(slotIndex, tokenHashOrPodUid, csrSha256, issuedCertPem, nodeTuple)` into
  `genesisSlots` via one consensus-store CAS before returning HTTP `200`; and after Phase
  3 activation by committing synchronously across `authority_cohort` and updating
  `committedRoster` and `clusterStateRoot` in the consensus store before returning HTTP
  `200`. Retaining `issued(nodeId, csrSha256, certPem)` for 5 minutes (or in
  `genesisSlots` until genesis completes) makes exact retries with the same `tokenId` and
  `csrSha256` on a new TLS connection idempotent across dropped replies or bootstrap-seed
  and leader restarts, while any differing `csrSha256` fails with `409 token-already-used`,
  and expiring the 5-minute response cache never unspends the token. Issued leaf
  certificates last 24 hours, renew automatically over mutual TLS before half their
  validity elapses, and support an optional manual approval queue. This path ships in
  Phase 2b (and operates in both Lease-backed `genesis` and post-activation
  authority-quorum modes in Phase 3).
* Kubernetes deployments keep a single-`StatefulSet` chart using Lease-backed `genesis`
  registration (or pre-provisioned platform PKI via cert-manager, Vault or SPIFFE) and
  authenticate initial or replacement pods with projected ServiceAccount tokens verified
  through `TokenReview` plus live Pod owner-UID verification (§13.6). This path ships in
  Phase 3.

#### Independent roster authentication, narrow recovery path and CA-key removal

Validating a TLS certificate chain against the cluster CA authenticates the transport
channel only and never authorizes replication, captures, recovery, certificate renewal or
election participation on its own.

In Phase 3, the persistent cluster record in the external consensus store holds
`committedRosterVersion` and `committedRosterDigest` (the SHA-256 of the canonical public
non-secret roster containing every active `nodeId`, `role`, `leafSpkiSha256`, `hpke_pub`,
cohort membership and active cluster CA bundle). Every node—including bootstrapping and
joining nodes—is provisioned with an independent consensus-store trust anchor and read
credential (or an out-of-band independently verified current roster). Before committing
any roster digest CAS, the primary replicates and fsyncs the public non-secret roster
bytes to the `authority_cohort` write quorum and makes those public bytes fetchable by
digest without requiring an active-leader proof. Any node can therefore fetch public
roster bytes from any peer or mirror and verify `SHA-256(rosterBytes) ==
committedRosterDigest` independently of the seed and its prior CA before trusting any
registered SPKI or CA bundle. Consensus-store write credentials come from platform
identity independent of peer CA keys (Kubernetes ServiceAccount RBAC, platform-PKI etcd
client certificates or Consul ACL tokens), and removing a voter fences its backend write
access before declaring removal complete. A Byzantine consensus-store writer is outside
the crash-failure model.

Peer RPC authorization separates **ordinary peer streams** from the **narrow recovery
path** so failover succeeds cleanly even after all cached ordinary proofs have expired.

| Peer RPC class | Authorization and freshness contract |
|---|---|
| Genesis-only staging (`StageGenesisClusterState`) | Admitted strictly while consensus-store `promotionPhase == "genesis"` with all `M_auth` `genesisSlots` filled (requiring no active holder or ordinary membership proof). Verifies directly against a linearizable consensus-store read that the mutual-TLS caller is `bootstrapSeedNodeId` (`slotIndex = 0`) with its committed `leafSpkiSha256`, the receiver is listed in `genesisSlots`, and the payload equals the exact deterministic `clusterStatePos = 0` snapshot derived from `genesisSlots`; returns a signed durable `fsync` acknowledgment. Never admits ordinary peer streams, captures, post-genesis positions or client traffic. |
| Narrow recovery path (`FreezeAndReconcile(E)`, digest-verified pinned `ReconcilePull(E)`, staging `PromotionDecision(E)`) | Verifies the **current** activating `holderNodeId`, `clusterIncarnation`, `fencingEpoch = E`, and `committedRosterDigest` directly against the consensus store. Admits **only eligible voters** in that roster. Never admits ordinary streams, client requests or dynamic enrollment. |
| Ordinary peer streams (commit stream, captures, settings, cascading downstream streams, own certificate renewal) | Requires exact applied `(committedRosterVersion, committedRosterDigest)`, matching `nodeId`, `leafSpkiSha256` and `role` (`replica` or `promotable`), and an unexpired **`membershipValidUntil`** deadline anchored to the authoritative check's request-start `CLOCK_BOOTTIME` (`checkRequestStart`, using `max_membership_staleness`, default 5 s, which stays positive even when user-read `max_auth_staleness = 0`). |
| Synchronous acks and lease contention | Requires active `promotable` voter in the exact committed `sync_cohort` or `authority_cohort` matching `(committedRosterVersion, committedRosterDigest)` and `leafSpkiSha256`. |
| `AuthorityProof`, `membershipProof` and leader broadcasts | Requires active `promotable` `nodeId` matching the consensus-store `holderNodeId` for `(clusterIncarnation, fencingEpoch)`. |

Every peer computes its cached `membershipValidUntil` conservatively from the
`CLOCK_BOOTTIME` instant the authoritative consensus-store or leader check started
(`checkRequestStart`), scaling the leader's remaining serving duration by the full
permitted `[0.9, 1.1]` clock-rate ratio and subtracting elapsed round-trip time:

```
effectiveMembershipWindow = max(0, floor(leaderServingRemainingMs * 0.9 / 1.1) - rtt)
membershipValidUntil = checkRequestStart + min(max_membership_staleness, effectiveMembershipWindow)
```

Because `membershipValidUntil` is anchored strictly to `checkRequestStart` (never to reply
receipt), a delayed pre-removal proof cannot acquire a fresh full window on arrival.
**Before dispatching** any member-removal or roster-narrowing CAS, the primary pauses all
leader-issued `membershipProof` renewals (mirroring the `AuthorityProof` pause rule in
§13.4) and keeps them closed across CAS dispatch, any unresolved CAS reply, and local
installation of the updated roster so the holder can never issue a fresh proof certifying
the superseded roster after starting a removal; peers polling the consensus store directly
perform a linearizable read and observe `committedRosterVersion + 1` as soon as the CAS
commits. Removing a member commits `committedRosterVersion + 1`, the matching
`cohortBarrier` (when a voter is removed), `clusterStateRoot` and—under the default
`peer_removal_drain_plaintext = true`—a durable `pendingPlaintextDrain = { drainEpoch,
rosterVersion, durationMs }` (where `durationMs` records the maximum
`max_membership_staleness` bound covering all proofs issued under the superseded roster)
in **one atomic consensus-store CAS** before returning `2xx`, immediately closing all
active connections for that `nodeId`, installing the updated roster locally, and disabling
TLS session resumption. Every peer checks exact applied roster match and
`now_boottime <= membershipValidUntil` before emitting every payload or stream chunk
(including on cascading streams), refuses renewal of stale membership, revokes immediately
on observing a roster change, and expires cached proofs locally (`503 membership-stale`).
The primary starts its conservative local drain wait (`ceil(pendingPlaintextDrain.durationMs
* 1.1 / 0.9)`) strictly **after** the last possible stale proof issuance (after the
removal CAS succeeds and the updated roster is installed locally) and clears
`pendingPlaintextDrain` via CAS only once that full duration elapses. If the primary
crashes before clearing `pendingPlaintextDrain`, the activating successor inherits the
pending drain from the consensus record and enforces a full conservative
`ceil(pendingPlaintextDrain.durationMs * 1.1 / 0.9)` wait on its own `CLOCK_BOOTTIME`—always
using the **persisted `pendingPlaintextDrain.durationMs`** rather than recomputing from
its own locally configured `max_membership_staleness`—before clearing
`pendingPlaintextDrain` and reopening affected writes and streams (§13.3, §13.5).
Already-admitted TLS plaintext and previously learned keys cannot be recalled
retroactively.

When the built-in cluster CA is used, its signing key is wrapped only to active
`promotable` peers and never reaches read-only replicas. Removing a `promotable` peer or
responding to a suspected CA compromise performs mandatory CA signer rotation: the primary
mints `CA_v+1`, publishes the updated trust bundle containing `CA_v` and `CA_v+1` in the
roster at `committedRosterVersion + 1`, wraps `CA_v+1` only to remaining active
`promotable` peers, renews every active peer's leaf certificate under `CA_v+1` with
updated `leafSpkiSha256` entries, and retires `CA_v` once cutover completes. Because
bootstrapping peers verify the roster digest against the consensus store independently of
the seed, an evicted former `promotable` seed retaining `CA_v` and its old leaf key cannot
attest to a stale roster during CA overlap. Production clusters that want no Sparkles node
to hold a signing key use an external CA such as cert-manager or Vault.

Node private keys (`peer.key`, `hpke.key`) and local wrapped CA keys live strictly in the
node's private data directory with mode `0600`, outside Git and outside the Nix store,
using locked memory pages on Linux and macOS as in [F11](F11-encryption-at-rest.md).
Dataset backups, F05 whole-server backups, replication captures and
continuous archives never copy node private keys or built-in CA private keys.

#### Cluster state store and consensus-store contract

In Phase 3, the external consensus store holds **one persistent cluster record** and is
the **sole authority** to select the writer and commit changes to cluster configuration,
while Sparkles replicas hold durable data and cluster-state content.

* The consensus store must provide authenticated, linearizable reads and conditional
  writes (CAS) on that single persistent cluster record, where a successful CAS survives
  supported backend failures. Every CAS preserves unrelated fields, including
  `clusterIncarnation`, `fencingEpoch`, `renewalSeq`, `holderNodeId`, `promotionPhase`,
  `lastCommittedDecision` (`decisionEpoch`, `decisionDigest`, `manifestVersion`),
  `cohortBarrier` (`cohortVersion`, `sync_cohort`, `authority_cohort`,
  `barrierPositions`), `committedRoster` (`committedRosterVersion`,
  `committedRosterDigest`), **`clusterStateRoot`** (`clusterStatePos`,
  `clusterStateDigest`, `catalogVersion`, `keyVersion`, `authorityEpoch`,
  `authorityDigest`), `pendingPlaintextDrain`, `pendingArchiveForks`, and (during initial
  `genesis`) `genesisSlots`.
* All referenced bulk metadata—the full public roster, enrollment spend records,
  `promotionManifest` inventory, wrapped dataset DEK envelopes (`datasetKeyEnvelopes`),
  shared dataset catalog (including dataset `create`, `rename`, `delete` and deletion
  tombstones), pending archive fork records and authentication authority state—lives in
  the dedicated internal cluster-state system dataset replicated over mutual TLS. Before
  any CAS advances `clusterStateRoot` or publishes a digest into the cluster record, the
  referenced content is replicated and fsynced to the applicable write quorum; prepared
  grants, DDL, key rotations, enrollments and configuration changes acquire no authority
  until the CAS commits. A successful CAS commits its reference even if the caller dies
  before receiving the reply, and readers fetch and verify the exact selected
  `clusterStateRoot` and named digests rather than trusting an unselected longer suffix.
* When a CAS reply is lost, the caller resolves it by performing a linearizable read of
  the cluster record and, if the old precondition still stands, winning a competing CAS
  against that exact precondition or observing that precondition superseded; reading the
  old value alone never cancels an in-flight request.
* Every node durably persists its expected `clusterIncarnation` (an installation identity
  checked strictly for equality, since a random UUID carries no monotonic order) together
  with local high-water marks in `replication.json` for all **six ordered monotonic
  cluster-record fields**: `(highestFencingEpoch, highestCohortVersion,
  highestMembershipVersion, highestDecisionEpoch, highestClusterStatePos,
  highestAuthorityWatermark)`, storing `highestHolderNodeId` separately as the
  non-monotonic identity paired with `highestFencingEpoch`. Any node observing a
  mismatched `clusterIncarnation` or a cluster record whose ordered monotonic fields
  regress below its persisted floors refuses lease acceptance and self-fences. A
  transparent same-incarnation rewind of the consensus store violates this contract: peers
  that never observed a committed update cannot always distinguish an unseen silent rewind
  from a history in which the update never occurred, whereas persisting
  `clusterIncarnation` and all six ordered monotonic floors guarantees that any *observed*
  same-term rewind of any protected field—including catalog, key version, roster, cohort
  barrier, decision or authority watermark—is caught locally even if disaster-recovery
  isolation is misconfigured. Disaster recovery from a restored consensus-store snapshot
  therefore requires operators to isolate the old store and fence all old writers and
  credentials **before exposing** the restored store, pin a **fresh `clusterIncarnation`**
  independently of the restored snapshot, and boot into quarantined recovery (§13.4).
  Cluster service reopens only with verified data cuts, configuration and authority
  baseline; if committed history cannot be established, operators run explicit loss
  recovery and restrictive authority reset, invalidate old credentials and report
  `unknown` RPO. An offline restore never inherits a strict zero-loss claim merely by
  incrementing a counter.

### 13.2 Bootstrap, continuous archiving and shared replay contract

Replicas establish their initial state through verified transfers and stay current through
a versioned logical stream anchored on Sparkles' retained-history and change-log
contracts.

#### Verified bootstrap and identity-preserving family captures

A follower bootstraps either from a live primary capture
(`POST /$/replication/{ds}/captures`) or from an [F05](F05-snapshot-repositories/README.md)
backup repository configured with `bootstrap = { repository, backup }`. F09's existing
standalone `?branch=NAME` backup continues to restore a single-branch `main` dataset with
a fresh dataset UUID and refuses identity preservation. To bootstrap multi-branch replicas
while preserving dataset and branch identities, F10 defines a versioned **family capture**
variant (`manifest.captureKind = "family"`, `requires: ["family-branches"]`) shared by
replication captures and whole-dataset/whole-server backups, with the backup side
delivered in F10 Phase 2b.

Every bootstrap obeys five verification and publication rules.

1. Before writing any staged file, the follower validates `indexFormat`, `captureKind`,
   `requires`, definition kinds and `minimumReader` against its local format registry
   ([X12](X12-release-engineering.md)). Unknown required features or newer reader versions
   fail immediately with `422 incompatible-format`.
2. For encrypted datasets, the follower resolves and unwraps its dataset DEK before
   staging any byte so no plaintext touches disk (§13.5).
3. Every piece is checked against its `Content-Digest` SHA-256 header or repository blob
   hash, and every file against its manifest digest. Downloads resume piece by piece while
   the capture or repository lease holds.
4. Family captures snapshot `main`, `branches.json`, `managed.json`, `evidence-history`,
   the rendered consistent C26 `control.bin` checkpoint (never `control.log`) and every
   selected persistent branch under the family writer gate, preserving `datasetId`,
   branch UUIDs, ordinals, `forkedFrom` metadata, optional F05 retained generations
   with identity `keep`, and the exact family cut
   `(cutStreamPos, cutRecordHash)` alongside every captured branch head and `controlSeq`.
   If a Phase 2b read-only follower selects a subset of branches and an included branch
   links to an excluded intermediate upstream branch, the capture materializes that
   included branch's independent base generation so the follower never depends on missing
   upstream files.
5. Before publication, the follower runs `sparkles::check` in quick mode on the staged
   directory, opens the staged store, verifies that every captured branch head, control
   checkpoint sequence and quad count matches the manifest, and verifies complete C25
   `evidence-history` closures. Bootstrap publishes atomically into `databases/<ds>` while
   durably recording `(canonicalFilterDigest, appliedStreamPos = cutStreamPos,
   lastRecordHash = cutRecordHash)` in `replication.json`; bulk or gap catch-up installs
   through `Store::adopt_generation` without moving `Sparkles-Commit` backwards.
   Incomplete `.seed-<id>` staging directories are removed on reopen and never served.

#### Continuous archiving, fork takeover, gap recovery and remote RPO

In Phase 3, a primary configured with an F05 archive repository writes every committed
replication envelope (§13.2) across all four typed variants (`DataCommit`, `ControlOnly`,
`BranchLifecycle` and `SettingsUpdate`) into immutable per-family archive segments stored
under `archive/<dataset-id>/<lineage>/<firstPos>-<lastPos>.rdfp`. When the repository is
encrypted under [F11](F11-encryption-at-rest.md), each segment and its manifest header are
sealed and authenticated under the repository master key using the same envelope rules as
F05 backups.

Archive recoverability follows durable remote state in the family `streamPos` domain
with fenced remote manifest ownership across failovers and gaps.

* Phase 3 HA continuous archiving requires an F05 repository backend supporting atomic
  conditional manifest updates (S3 `If-Match`, GCS `ifGenerationMatch`, Azure `If-Match`,
  or POSIX atomic lock-and-rename) and fails closed at startup if the configured backend
  lacks conditional writes. Each family's remote archive manifest tracks a mutable head
  fenced by an owner term `ownerTerm = (clusterIncarnation, fencingEpoch)` within one
  incarnation; because `clusterIncarnation` is a random UUID carrying no cross-incarnation
  order, disaster recovery that pins a fresh `clusterIncarnation` (§13.1) requires either
  an explicit operator-fenced manifest rebind recording the predecessor incarnation or a
  fresh archive namespace so old writers from the retired incarnation cannot race the
  restored manifest. Every manifest update is a repository conditional update comparing
  `(ownerTerm, priorManifestHead)`. Because segments are immutable and all head advances
  check `(ownerTerm, priorManifestHead)`, late uploads from a former holder cannot advance
  or corrupt the manifest head. The primary advances its durable local archive cursor
  `(archivedStreamPos, archivedRecordHash)` in `replication.json` only after the segment
  object and its authenticated conditional manifest entry—binding `(repositoryId,
  ownerTerm, datasetId, lineage, firstPos, lastPos, parentRecordHash, endRecordHash,
  contentSha256, endBranchHeads, endControlSeq, endSettingsTag)`—are durably committed in
  the F05 repository.
* Segments close and begin upload at 64 MiB or 60 seconds after the first unarchived
  envelope of any variant (including `ControlOnly` or `SettingsUpdate` records committed
  after the last RDF data commit), whichever comes first. Sixty seconds is strictly the
  segment flush interval; queueing, upload latency and repository outages can exceed it.
  Archive lag metrics (`sparkles_replication_archive_lag_seconds`,
  `sparkles_replication_archive_errors_total`) report the measured age of the first
  missing or unarchived envelope plus any declared missing intervals after a checkpoint;
  if a restart lacks a comparable clock origin or the prior head is unknown, the metric
  explicitly reports `unknown` age.
* `Hold::Archive` retains local WAL generations, control logs, settings transitions and
  envelope metadata from `archivedStreamPos + 1` until remote publication confirms,
  bounded by `--archive-hold-max-bytes` and `--history-max-generations`. If a prolonged
  repository outage exhausts the hold cap, an explicit operator policy
  (`archive_outage_policy = "pause-writes" | "degrade-gap"`) either stops writes until
  archiving resumes or drops the hold with a critical audit event and alert. After
  `degrade-gap`, once the repository returns, the primary pins a snapshot cut, uploads an
  incremental post-gap F05 family checkpoint asynchronously under that pin, commits an
  explicit gap declaration plus the authenticated checkpoint manifest entry, and advances
  the new restorable coverage interval only after that checkpoint is durable; older
  complete intervals remain restorable and interior gap targets refuse with `archive-gap`.
* A bulk commit never relies on an unreplayable `H transfer "copy"` marker in object
  storage. When a bulk commit's exact net changes fit within
  `archive_bulk_stream_max_quads`, the archiver writes the full net-change envelope into
  the segment. Otherwise, before releasing the family writer gate to later commits, the
  primary acquires an immutable snapshot hold (`Hold::ArchiveBulk(bulkStreamPos)`) pinning
  that exact family cut, exports an incremental F05 family checkpoint backup from that
  pinned snapshot, commits an authenticated conditional checkpoint manifest entry binding
  `(backupId, cutStreamPos, endRecordHash, endBranchHeads, endControlSeq,
  endSettingsTag)`, and only then advances `archivedStreamPos` past `bulkStreamPos` and
  releases `Hold::ArchiveBulk`.
* When a failover or promotion mints fresh dataset and branch UUIDs, the activation
  decision durably records a **`pendingArchiveForks`** entry in the persistent cluster
  record and cluster-state metadata naming `(oldDatasetId, newDatasetId, forkCutStreamPos,
  forkCutRecordHash, decisionEpoch)` so archive takeover survives successive promotions.
  The active successor reads and verifies the remote manifest, fences the manifest head
  via conditional update to its strictly higher `ownerTerm`, finishes archiving the old
  lineage chain through the verified fork cut under a hold if the exact records are
  available (treating any unpromoted old-lineage suffix beyond the fork as a separate
  historical target), and pins the exact decision fork cut (`Hold::ArchiveFork`) to upload
  an F05 family checkpoint backup for the **new** dataset and branch IDs asynchronously in
  the background (matching `Hold::ArchiveBulk`, so large datasets do not stall promotion
  RTO). Because promotion changes dataset and branch IDs, F05's same-dataset parent append
  optimization does not automatically apply across the ID change; instead, F05's
  content-addressed chunk deduplication avoids re-uploading identical generation blobs
  already present in the repository while writing a fresh family manifest bound to the new
  IDs and parent fork cut. Once that fork checkpoint and its authenticated parent cut link
  commit conditionally to the remote manifest, the successor clears that entry from
  `pendingArchiveForks`, releases `Hold::ArchiveFork`, and resumes segment archiving at the
  next new-family `streamPos`. If a second failover occurs before the fork checkpoint
  finishes uploading, the new successor inherits the unresolved `pendingArchiveForks`
  entry and its required fork pin from committed cluster state and completes the upload
  from its own pinned copy (or, if neither the old prefix nor the pinned fork cut remains
  available after compaction or outage, records an explicit unavailable interval in the
  manifest and pins a fresh post-gap checkpoint). If a prefix before the fork was never
  archived and is unavailable, the manifest explicitly records that unavailable interval
  and begins restorable coverage at the new fork checkpoint.
* `sparkles backup restore --at COMMIT` (resolving a branch `seq` to that `DataCommit`'s
  exact `streamPos`, or taking `--at-pos STREAM_POS` directly to include trailing
  `ControlOnly` or `SettingsUpdate` envelopes) and replica archive bootstrap verify
  contiguous `streamPos` and `recordHash` chain continuity from the selected base family
  backup's `cutStreamPos` through the target cut across all segments and checkpoints. Any
  missing segment, unauthenticated header, hash mismatch or declared gap interior refuses
  restore before publication with `archive-gap` or `archive-corrupt`.
* Before reading a backup and archive chain, a restore or archive bootstrap acquires a
  short-lived F05 restore lease pinning that base backup and its dependent segments and
  checkpoints across publication and GC. F05 two-phase garbage collection treats every
  retained backup, every archive segment and checkpoint bridging a retained backup to an
  active coverage interval, and every active restore lease as live GC roots, deleting
  segments only after every dependent backup ages past retention and honouring F05 S3
  Object Lock and WORM boundaries.

#### Complete replication envelope and shared replay cursor

Replication, retained history (roadmap item 52), extended RDF Patch logs (roadmap item 74)
and external change-delivery connectors (roadmap item 467) anchor on one logical commit
position `(datasetId, lineage, branchId, seq)`. Because F06's existing `ChangeCommit`
stores only RDF diff fields and omits `fencingEpoch`, `clusterIncarnation`, `nextBnode`,
`quads`, `flags`, `digest`, `mergedFrom` and non-RDF transitions, F10 defines a versioned
replication envelope (`replication-record` format 1) ordered by a per-family monotonic
`streamPos` cursor (`(datasetId, lineage, streamPos)`). The internal family `streamPos`
cursor and `SkippedRange` markers remain private to F10. Every envelope carries an
immutable `recordHash` (the SHA-256 of its canonical encoded fields plus its parent
`recordHash`), computed unconditionally even when optional F06 commit digest chaining is
disabled.

Each record in `/$/replication/{ds}/commits` and archive segments has one of four typed
variants (plus authenticated `SkippedRange` markers on filtered branch streams).

| Envelope variant | Carried fields | Causal ordering rule |
|---|---|---|
| `DataCommit` | `streamPos`, `recordHash`, `branchId`, `seq`, `parentSeq`, `timestampMs`, `kind`, `flags`, `inserted`, `deleted`, `quads`, `nextBnode`, `fencingEpoch`, `clusterIncarnation`, `digest?`, `message?`, `mergedFrom?`, `mappedBnodesDelta?`, `configGeneration?`, `controlFrame?`, `netQuads` | Advances `seq` on `branchId` by 1, preserves `mergedFrom` verbatim, and applies any coupled C26 `controlFrame` and C25 `configGeneration` atomically in one WAL record. |
| `ControlOnly` | `streamPos`, `recordHash`, `controlSeq`, `afterCommit?: (datasetId, lineage, branchId, seq)`, `fencingEpoch`, `clusterIncarnation`, `controlFrame` | Advances `controlSeq` by 1 without advancing RDF `seq`. Whenever a business commit dependency is present, `afterCommit` carries the full F25-compatible tuple and requires that exact branch's applied prefix to cover `seq` (a filtered replica lacking that branch dependency must reseed with required dependencies or refuse that projection). |
| `BranchLifecycle` | `streamPos`, `recordHash`, `branchId`, `branchName`, `ordinal`, `op` (`create`, `rename`, `delete`, `relink`), `forkedFrom?`, `upstream?`, `protected?` | Emitted before any `DataCommit` targeting `branchId`. |
| `SettingsUpdate` | `streamPos`, `recordHash`, `settingsTag`, `changedFiles`, `managedRegistry?`, `evidenceConfigGeneration?` | Applies followed settings and C25 configuration-only changes at their exact causal point. |

When serving `GET /$/replication/{ds}/commits?afterPos=P`, the primary verifies that every
position from `P + 1` to head is backed by either pinned generation WAL, control and
settings logs (`Hold::Replica(name)`) or the versioned F10 envelope metadata log
coordinated with roadmap item 52 (carrying all four typed variants and their `recordHash`
chain). Any gap—including an older RDF-only `ChangeCommit` lacking the F10 envelope
extension or a compacted `ControlOnly`, `SettingsUpdate` or `BranchLifecycle` record—causes
the primary to return `410 history-gone` so the follower performs a verified capture or
`adopt_generation` rather than synthesizing missing records. On retried pages, duplicate
records with `streamPos <= appliedStreamPos` are verified against the persisted immutable
`recordHash` for that `streamPos` before skipping; any mismatch halts the follower in
state `diverged`.

`mappedBnodesDelta` (`patch-bnodes/<sender>.map`) and `H id` patch-log metadata remain
conditional optional fields populated only after roadmap item 74 ships and a dataset
enables those features. Streaming connectors under roadmap item 467 consume a
caller-authorized projection of `(datasetId, lineage, branchId, seq)` without exposing
internal C26 control frames, protection nonces or restricted graphs. Two-way server
remotes under [F25](F25-git-sync-and-remotes/README.md) (roadmap item 460) remain
distinct from F10's single-primary cluster stream: F25 remotes exchange caller-authorized
branch RDF Patch streams (handling divergent histories and merges) over the authorized
branch change feed and item 74 patch logs rather than the unfiltered internal F10 stream.

#### Branch replication and promotion identity

In Phase 2b, read-only followers replicate `main` by default (`branches = ["main"]`), or
all persistent branches (`branches = "all"`), or an allowlist of glob patterns such as
`branches = ["main", "release/*"]` with `main` always included. In-memory branches and
ephemeral scratch branches (such as C17 scratchpads) are excluded unless matched by an
explicit pattern. In Phase 3, every `promotable` cluster node must replicate
`branches = "all"` (§13.3).

* On a filtered branch stream, the primary never silently skips `streamPos` numbers for
  excluded branches. Instead, it emits authenticated `SkippedRange` attestations bound to
  `(senderNodeId, datasetId, lineage, canonicalFilterDigest, firstPos, lastPos,
  prevRecordHash, endRecordHash)`. The follower advances `(canonicalFilterDigest,
  appliedStreamPos, lastRecordHash)` in one durable atomic operation, rejecting any gap,
  mismatched `prevRecordHash`, mismatched `canonicalFilterDigest` or `lineage`, or partial
  overlap, and accepting an identical retried marker only against retained matching
  evidence. Changing a follower's branch filter requires a fresh pinned capture.
* A merge commit on a followed branch whose `mergedFrom` names an unfollowed source branch
  applies its net quad changes and preserves `mergedFrom: { branch, branchId, seq }`
  metadata verbatim without requiring the source branch's history.
* When a `BranchLifecycle(rename)` at `streamPos = P` moves an unfollowed branch into a
  matched allowlist pattern, the follower requests a branch seed pinned to exact
  `cutStreamPos = P` (or, if `P` is no longer pinned, performs a full family capture at a
  newer `cutStreamPos = P'` and advances `appliedStreamPos` atomically to `P'`) before
  streaming `P + 1`, preserving exact causal ordering across all followed branches.
  Renaming a followed branch out of the pattern retires its local replica state cleanly.
  Deleting and recreating a branch under the same name emits `BranchLifecycle` events with
  a fresh `branchId` and higher monotonic `ordinal`. A crash during branch creation leaves
  no published entry in `branches.json` and cleans up on reopen.
* When a dataset family is promoted, both `main` (the dataset UUID) and every followed
  persistent branch mint a new UUID via `reidentify`, appending `{ id: oldBranchId,
  end: forkSeq, promoted }` to each branch's `lineage` while keeping its `ordinal` so
  existing blank-node labels stay intact. Minting fresh branch UUIDs guarantees that an
  isolated former primary and the promoted primary can never emit two different commits
  under the same `urn:uuid:<branchId>#commit:<seq>` IRI.

### 13.3 Durability, acknowledgement, lag and fencing semantics

Replication begins with asynchronous delivery in Phases 2a and 2b and adds strict
synchronous quorum acknowledgement, cohort prefix proof and dual-sided epoch fencing in
Phase 3.

#### Asynchronous acknowledgement, lag and contact freshness

In Phases 2a and 2b, and whenever `--sync-replicas` is unset in Phase 3, replication is
asynchronous for user datasets. The primary acknowledges each write once its local WAL
fsync completes, adding no network round trip to the primary commit path. A follower
batches up to `apply_batch` commits (default 256) or 64 MiB per local WAL fsync, checks
sequence continuity, `recordHash` chain integrity, net-change invariants (`D` present, `A`
absent) and quad counts, and reports its durable `(appliedStreamPos, lastRecordHash,
appliedByBranch, appliedControlSeq)` on its next stream request.

All replication timers—lease observation windows, holder horizons, `AuthorityProof` and
`membershipProof` validity, `lagMs` and `lastContactAgeMs`—use a **suspend-aware
monotonic clock** (`CLOCK_BOOTTIME` on Linux, `mach_continuous_time` on macOS) rather
than `CLOCK_MONOTONIC` alone, because `CLOCK_MONOTONIC` pauses during host suspend.
`lagMs` is the elapsed `CLOCK_BOOTTIME` duration since the follower first observed a
primary head ahead of its durable applied head, returning `0` once caught up. Because
`lagMs` stays `0` if a caught-up follower loses network contact before learning that the
primary moved, followers also track `lastContactAgeMs` (elapsed `CLOCK_BOOTTIME` since
the last verified primary response for the active term). `max_contact_age` defaults to
**15 seconds** when `max_lag_seconds` is unset, and defaults to **`max(max_lag_seconds,
15 s)`** when `max_lag_seconds` is configured (unless explicitly overridden). Once
`lastContactAgeMs > max_contact_age`, the follower marks the primary head unknown
(`state: "disconnected"`, `primaryHead: null`) and drains `/$/health/replica` and
`/$/ready/{ds}` (§13.5).

#### Strict synchronous acknowledgement, voter eligibility and cohort reconfiguration

In Phase 3, `--sync-replicas N` enables synchronous quorum acknowledgement across an
explicitly committed **`sync_cohort`** of `M` distinct durable voters recorded with a
monotonic `cohortVersion` in the persistent cluster record (`2N + 1 <= M`; recommended
`M = 3, N = 1`, i.e., `ANY 1` of the two promotable replicas alongside the primary).

Voter and holder eligibility obey three strict quorum premises.

* Every voter represents one distinct durable identity. A replacement node with an empty
  disk earns a vote in `authority_cohort` or `sync_cohort` **only after verified catch-up
  to the committed cohort barrier**, even if it reuses a StatefulSet ordinal.
* The active lease holder **must belong to `authority_cohort`** in every Phase 3 mode,
  and **must belong to `sync_cohort` whenever synchronous data receipts are offered**
  (`--sync-replicas >= 1`). Eligibility is checked both at lease acquisition and after
  every cohort change; a replacement that would remove the current holder requires a
  prior planned switchover.
* In each applicable cohort, because the primary plus `N` distinct cohort peers (`N + 1`
  members) hold every quorum-acknowledged write, freezing any `M - N` distinct members of
  that cohort intersects every acknowledged write quorum (`(N + 1) + (M - N) = M + 1 > M`).

When `--sync-replicas >= 1`, strict mode (`sync_mode = "strict"`) is the default. For
every write on any cluster-managed dataset, branch, C26 control stream or cluster-state
stream, the primary writes and fsyncs locally, streams the envelope carrying
`(clusterIncarnation, fencingEpoch, cohortVersion, datasetId, lineage, streamPos,
recordHash)` (alongside its `holderNodeId`), and withholds HTTP `2xx` until at least `N`
distinct replicas in `sync_cohort` return authenticated durable receipts bound to that
exact eight-field identity `(clusterIncarnation, fencingEpoch, cohortVersion,
holderNodeId, datasetId, lineage, streamPos, recordHash)`. Binding receipts to
`(datasetId, lineage, streamPos, recordHash)` prevents cross-family position collisions
and verifies exact record content even when optional F06 commit digests are disabled. If
fewer than `N` cohort replicas confirm before `--sync-timeout`, the primary never returns
HTTP `2xx`; it answers `504` (or `503 replication-sync-timeout`) with an explicit
uncertain-commit body, keeps the local record inspectable for receipt lookup, and emits
an audit event. Clients resolve uncertain outcomes via idempotency keys (C25, C26 or item
74 `H id`) or receipt checks. Opt-in `sync_mode = "degraded"` returns success after
`--sync-timeout` with `Sparkles-Replication: degraded`, explicitly trading zero-loss
durability for write availability during a multi-replica outage; only records missing
quorum protection have loss exposure, and any later quorum-backed receipt on the same
stream protects its prefix.

Under `M = 3, N = 1`, the failure budget is one simultaneous cohort member loss: if one
replica crashes while the primary remains healthy, the surviving cohort replica satisfies
`ANY 1` once eligible and caught up; if the primary crashes while both replicas survive
(`M - N = 2`), the two survivors contain every acknowledged commit across every dataset,
branch, control stream and authority stream even when replica A and replica B
acknowledged disjoint streams (one survivor promotes and the other serves as its `N = 1`
synchronous replica); and if two cohort members are simultaneously unavailable, automatic
strict promotion is withheld.

Automatic cohort narrowing is omitted so cohort membership never races in-flight
acknowledgements or violates `2N + 1 <= M`. Reconfiguring `sync_cohort` or
`authority_cohort` (for example, replacing a failed node via
`sparkles cluster cohort update`) executes only with write admission completely drained
(including dataset and branch DDL, pending receipts and any unresolved CASes): every
member of `cohortVersion + 1` must durably cover the full barrier and its dependencies
before the primary atomically CASes `(cohortVersion + 1, newCohorts, barrierPositions)`
together with the matching `committedRoster` (`committedRosterVersion + 1`,
`committedRosterDigest`) and `clusterStateRoot`—and `pendingPlaintextDrain` whenever a
member is removed under default `peer_removal_drain_plaintext = true`—in **one atomic
consensus-store CAS** (never splitting roster and cohort barrier across two CASes). On
crash, recovery follows whichever combined cohort and roster configuration was actually
committed by the consensus store.

#### Uniform persistent CAS expiry, serving boundaries and pause outcomes

Every leadership term is identified by `(clusterIncarnation, fencingEpoch, holderNodeId)`.
Enabling Phase 3 fenced replication raises `minimumReader` through the central format
registry so earlier builds refuse to open a fenced dataset. Every WAL commit header,
control-only frame and replication stream header records `(clusterIncarnation,
fencingEpoch)`. On process restart or after irrevocable fencing, every node boots fenced
with `servingValidUntil = 0` and requires a fresh term before serving any write or
primary read.

All three supported consensus backends implement the **exact same persistent CAS expiry
and takeover contract**.

* All three backends check **both object-creation identity and version** on every read and
  CAS to catch delete-and-recreate uniformly: Kubernetes (`coordination.k8s.io/v1` Lease,
  Kubernetes 1.28+) uses a named-object `GET` with Most Recent linearizable read semantics
  omitting `resourceVersion=0` (which the API server may serve from a validated watch
  cache, never a stale cached `LIST` or `resourceVersion=0` read) and `PUT` comparing
  `metadata.uid` and opaque `metadata.resourceVersion` inside the Lease JSON body (never
  HTTP `If-Match`); etcd uses a linearizable `Range` and `Txn` comparing `create_revision`
  and `mod_revision`; Consul uses a consistent KV read verifying `CreateIndex` alongside
  `ModifyIndex` and issues the atomic KV CAS predicated on that exact `ModifyIndex`
  (because deleting and recreating a Consul KV key strictly advances `ModifyIndex`, any
  delete-and-recreate invalidates the CAS precondition and is caught by the `CreateIndex`
  check on read). Every renewal within a term increments an explicit per-term monotonic
  integer **`renewalSeq`** inside the cluster record (reset to `1` on new term
  acquisition, and never relying on wall-clock `renewTime`, so backward wall-clock jumps
  cannot produce a no-op update that leaves the version unchanged). Neither etcd TTL-key
  deletion nor Consul session invalidation is ever used as permission for early takeover;
  a watch or health check only wakes a contender to perform a fresh linearizable read.
* On first observing a held cluster record—or whenever its version or `renewalSeq`
  changes, or after contender restart—a contender starts a local `CLOCK_BOOTTIME`
  observation timer at **receipt**. Only after observing the exact same version unchanged
  for **10 local seconds** may the contender attempt a CAS against that exact version.
  The holder extends `servingValidUntil` only on confirmed success of its own matching
  acquisition, activation or renewal CAS, measuring its **7-second** horizon
  (`casRequestStart + 7 s`, i.e., `10 s - 1 s clockDriftMargin - 2 s
  publishSafetyMargin`) strictly from **CAS request start** (default `renewInterval =
  3 s`), and discards late replies. While in `promotionPhase = "activating"`, the winner
  renews its `activating` record every `renewInterval` (3 s) by incrementing `renewalSeq`
  so catch-ups longer than 10 seconds under V7 (`20 s + measuredCatchUpTime`) are not
  preempted by another contender's 10-second observation timer. With permitted
  suspend-aware clock rates in `[0.9, 1.1]` of real time, the longest holder interval is
  `7 / 0.9 ≈ 7.78 s` and the shortest contender wait is `10 / 1.1 ≈ 9.09 s`, guaranteeing
  strict non-overlap across every valid configuration. An unbounded VM clock pause or
  clock rollback outside `[0.9, 1.1]` requires external fencing. Only an explicitly
  drained, durably relinquished holder can authorize immediate planned transfer.
* Under the dataset writer lock, every write transaction checks `(holder == self,
  clusterIncarnation == txnIncarnation, fencingEpoch == txnEpoch, now_boottime <
  servingValidUntil, !fenced)` at four serialized boundaries across strict, degraded and
  async modes: at admission, before WAL append (aborting with `503 primary-fenced` and
  zero WAL bytes), **after WAL `fsync` and before advancing the visible in-memory head**
  (aborting publication if `fsync` or a pause crossed `servingValidUntil`), and
  immediately before final response handoff (after verifying all `N` strict eight-field
  receipts). Direct primary reads and stream chunk admissions similarly require a fresh
  active serving check (`now_boottime < servingValidUntil && !fenced`) even if stale
  routing still points at a fenced former primary. A process paused *before* any check
  refuses with `503 primary-fenced` on resume. A process paused *after* a final
  publication or response-handoff check may still allow private work or an
  already-authorized response or chunk to finish late: in **strict synchronous mode**,
  every HTTP `2xx` (including late responses) already holds `N` cohort receipts and is
  guaranteed preserved on the successor; in **asynchronous and degraded modes**, any
  superseded late local publication or response is exposed after failover via
  `409 commit-not-in-lineage`.
* Every replica durably persists its expected `clusterIncarnation` (checked strictly for
  equality) together with local high-water marks in `replication.json` for all six
  ordered monotonic cluster-record fields: `(highestFencingEpoch, highestCohortVersion,
  highestMembershipVersion, highestDecisionEpoch, highestClusterStatePos,
  highestAuthorityWatermark)`, storing `highestHolderNodeId` separately as the
  non-monotonic identity paired with `highestFencingEpoch`. On each peer, advancing
  `highestFencingEpoch` and capturing a frozen cut for `FreezeAndReconcile(E)` execute
  under the **exact same serialization lock** as WAL append, `fsync`, head publication
  and receipt issuance: prior-term work already admitted is drained or rejected before
  the new floor persists and one immutable pinned cut is returned, so a reboot cannot
  finish old work past that cut.

#### Catalog-first reconciliation, mode-specific activation and single-CAS decision

In Phase 3, the replicated cluster-state dataset maintains the authoritative dataset
catalog (where dataset `create`, `rename`, `delete` and deletion tombstones commit under
`authority_cohort` quorum durability in **every** data mode—strict, degraded and async—and
publish by advancing `clusterStateRoot` in one consensus-store CAS) and the committed
**`promotionManifest`** naming every cluster-managed dataset, all persistent branches
(`branches = "all"`), the C26 control keyspace, the replicated cluster authority state,
required dataset DEKs and followed settings. A committed dataset `create` makes its
initial empty family cut (`seq = 0`) durable on **`N_auth + 1` authority voters** (plus
**`N + 1` data voters** in strict and degraded modes) **before** the catalog commit
returns (dependent writes are admitted only after catalog publication), so an immediate
primary crash after `create` never leaves an unrecoverable cut. A committed dataset
`delete` drains family admission and handles its terminal cut according to data mode: in
**strict and degraded modes**, the primary ensures the selected terminal data cut (which
explicitly excludes any unacknowledged uncertain tail that lacked quorum) is durable on
**`N + 1` data voters** before committing the deletion tombstone on `N_auth + 1` authority
voters and advancing `clusterStateRoot`, so surviving voters always hold a recoverable
acknowledged pre-delete history; in **asynchronous mode**, the verified authority-quorum
tombstone suffices for activation without blocking on user-data replication, and if the
failed primary's final local pre-delete writes never replicated before deletion, the
successor activates the deletion cleanly while reporting that unshipped pre-delete tail as
an unavailable historical interval. Branch DDL stays in family `streamPos` order. Only
nodes following 100% of `promotionManifest` with valid access to all dataset DEKs and
eligible membership in the required cohorts may contend for leadership; partial followers
are automatically marked `nofailover`.

When the contender observation timer expires (10 local seconds unchanged), an eligible
candidate contends for `(clusterIncarnation, fencingEpoch = E)` and executes a
fail-closed activation with **one atomic recovery decision** (the activation CAS from
`activating` to `active`).

1. First, only after genesis has finalized (`promotionPhase != "genesis"`, so
   `committedRoster`, `cohortBarrier` and `clusterStateRoot` are already committed in the
   cluster record; §13.1), the winner CASes `holderNodeId = self`, `fencingEpoch = E`,
   `renewalSeq = 1` and `promotionPhase = "activating"` in the persistent cluster record
   (measuring its initial 7-second activation horizon from this CAS request start and
   renewing every 3 seconds via `renewalSeq + 1` if catch-up continues) while preserving
   `lastCommittedDecision`, `cohortBarrier`, `committedRoster`, `clusterStateRoot`,
   `pendingPlaintextDrain` and `pendingArchiveForks`. While
   `promotionPhase == "activating"`, `/$/health/primary` answers `503` and no client write
   or local family reidentification runs.
2. Next, using the narrow recovery path (§13.1), the winner freezes the **cluster-state
   stream first** across at least `M_auth - N_auth` distinct members of the prior
   `authority_cohort` (including itself). Each contacted voter verifies `E`, `holderNodeId`,
   `clusterIncarnation` and `committedRosterDigest` directly at the consensus store,
   fences prior-term ingestion under its WAL/receipt serialization lock, persists
   `highestFencingEpoch = E`, and returns an immutable pinned cut with comparable
   `recordHash` chain prefixes (a numeric maximum alone proves nothing). The winner
   reconciles the cluster-state stream strictly to the exact committed
   **`clusterStateRoot`** (`clusterStatePos`, `clusterStateDigest`, `catalogVersion`,
   `keyVersion`, `authorityEpoch`, `authorityDigest`)—discarding any prepared-but-unselected
   tail beyond `clusterStateRoot` and recovering the exact committed catalog, key
   versions, membership roster, authority watermark (`authorityEpoch`, `authorityDigest`)
   ancestry, `pendingPlaintextDrain`, `pendingArchiveForks`, and any prior
   `lastCommittedDecision` whose local lineage installation was interrupted by a predecessor's crash—before
   enumerating dataset families.
3. Next, the winner reconciles every dataset family referenced by the recovered catalog
   according to the cluster's data durability mode:
   * In **strict synchronous mode** (`--sync-replicas N`, `sync_mode = "strict"`), it
     freezes `M - N` distinct members of the prior `sync_cohort`, pulls missing
     prior-epoch records via digest-verified read-only `ReconcilePull(E)` against pinned
     cuts (accounting for every referenced create cut and recoverable acknowledged
     terminal delete cut), verifies comparable hash-chain prefixes, and stages the
     selected cuts, required contents and fresh lineage mapping durably on `N + 1` data
     voters and `N_auth + 1` authority voters to form a verified `StrictPrefixProof`.
   * In **degraded synchronous mode** (`--sync-replicas N`, `sync_mode = "degraded"`), it
     uses the same `M - N` data recovery quorum and `N + 1` durable baseline to preserve
     all previously quorum-backed receipts and recoverable pre-delete cuts (while records
     that timed out without quorum remain explicitly loss-exposed unless covered by a
     later quorum-backed receipt on the same stream).
   * In **asynchronous mode** (`--sync-replicas` unset), it selects the eligible
     candidate's complete, catalog-consistent cut with verified authority and stages only
     the bounded activation baseline—cluster-state, authority, catalog,
     `PromotionDecision(E)` and initial empty dataset cuts—durably on `N_auth + 1`
     authority voters, while verifying and pinning the candidate's own selected user-data
     cuts locally without mirroring bulk user-data deltas to a lagging or mid-bootstrap
     second survivor (adding bounded failover cost outside the async per-write path). If a
     referenced dataset's predecessor cut or fork ancestor recorded by a prior
     `lastCommittedDecision` is missing on the candidate (for example, if a newly promoted
     async primary crashed immediately before a lagging survivor pulled post-fork user
     data), automatic promotion is withheld cleanly until that primary returns or an
     operator intervenes.
   In **every** mode, promotion is withheld if any required quorum is unreachable, any
   referenced `clusterStateRoot` or authority watermark digest is missing, any required
   predecessor cut is missing, or unresolved divergence exists.
4. Finally, once `PromotionDecision(E)` and the mode's required quorum baseline from step
   3 are durably staged (full selected cuts on `N + 1` data voters and `N_auth + 1`
   authority voters in strict and degraded modes; the bounded cluster-state, authority,
   catalog, `PromotionDecision(E)` and initial-cut baseline on `N_auth + 1` authority
   voters with the candidate's selected user-data cuts verified and pinned locally in
   asynchronous mode), the winner executes **one activation CAS** on the cluster record
   switching `promotionPhase = "active"`, incrementing `renewalSeq` (anchoring its active
   7-second `servingValidUntil` horizon from this CAS request start), and updating
   `lastCommittedDecision` to `(decisionEpoch = E, decisionDigest =
   SHA-256(PromotionDecision(E)))` while preserving `pendingPlaintextDrain` and
   `pendingArchiveForks` (adding any new fork entries minted by this promotion). If the
   winner crashes before this CAS succeeds, `E` never became active and
   `lastCommittedDecision` stays intact with zero mutated local families. Once this CAS
   succeeds, `decisionDigest` is permanently selected: a timeout never authorizes minting
   a second lineage mapping for that fork, and either the winner or any subsequent
   contender (`E + 1`, `E + 2`, …) idempotently installs `lineageMap` and fresh C26 boot
   epochs (§13.5) behind a closed serving gate. If `pendingPlaintextDrain` is still set in
   the consensus record from an incomplete prior peer removal, the activating successor
   enforces a full conservative `ceil(pendingPlaintextDrain.durationMs * 1.1 / 0.9)` wait
   on its own `CLOCK_BOOTTIME`—always honoring the persisted
   `pendingPlaintextDrain.durationMs` bound even if the successor's locally configured
   `max_membership_staleness` differs—and clears `pendingPlaintextDrain` via CAS before
   reopening affected writes and replication streams; otherwise it opens writes and
   `/$/health/primary` immediately after installation completes.

Planned switchover (`sparkles cluster switchover --to NODE`) drains both data writes and
dataset/branch DDL on the primary, confirms the target holds the full cut across every
stream in `promotionManifest`, durably relinquishes the lease to authorize immediate
transfer, and completes activation with zero lost commits.

When a former primary restarts or reconnects and observes a higher active `fencingEpoch`,
it demotes to `replica`. Automatic reseed (saving the old directory to
`databases/.replaced-<ds>-<time>` through crash-safe atomic rename recovery before
seeding) is permitted **only** when the winning lineage carries a verified
`StrictPrefixProof` proving every post-fork commit was unacknowledged; a possibly
acknowledged tail in asynchronous mode, degraded mode, or operator-forced recovery is
never automatically discarded and stops in state `diverged` for manual salvage with
`sparkles diff` and `reseed`.

#### Lease-store outage behavior (no second leadership path)

Phase 3 keeps the external consensus store as the **single source of leadership** with no
peer-driven lease extensions, no failsafe promise grants, and no release handshakes. If
the external consensus store loses quorum or becomes unreachable, the holder's last
confirmed `servingValidUntil` (at most 7 seconds from its last confirmed renewal request
start) bounds all write and primary-read service. No renewal, cohort reconfiguration,
membership change or leader takeover proceeds until the consensus store recovers.

Requesting `failsafe_mode = true` is explicitly **rejected** at startup and configuration
validation in initial Phase 3 as unsupported. Opt-in continued writes during consensus
store outage (noted as an open preference in §11) is deferred as a separate future design
item requiring its own standalone safety proof before implementation.

#### Failure-mode, RPO and RTO matrix

Automatic failover pass rule (measured from fault injection to first appropriately labeled
HTTP `2xx` on the new primary, including detection, baseline replication, activation and
response): **RTO ≤ 20 seconds** when missing prefix catch-up is ≤ 1 second, or
**`20 s + measuredCatchUpTime`** when catch-up exceeds 1 second, on a healthy benchmark
fixture with bounded backend and transfer latency and all mode-specific prerequisites met
(healthy consensus backend, eligible holder, `M_auth - N_auth` old authority voters, exact
committed control state, `N_auth + 1` durable copies of the activation baseline, plus
`M - N` frozen data voters, `N + 1` preserved data cuts and `N` live post-promotion
replicas in strict mode, or matching degraded timeout within budget in degraded mode).
Planned switchover pass rule: **RTO ≤ 5 seconds** from write-admission closure to first
successful write. Scenarios that deliberately withhold promotion have no RTO sample and
assert safe refusal.

| Failure scenario | Strict sync (`--sync-replicas 1`, default) | Asynchronous mode | Fencing and recovery invariant |
|---|---|---|---|
| Primary crash (`kill -9` or host loss) | RPO = 0 when `M - N` data voters and `M_auth - N_auth` authority voters reconcile `StrictPrefixProof`; RTO ≤ 20 s (or `20 s + measuredCatchUpTime`). Promotion withheld if a second cohort member is also lost. | RPO equals measured unshipped gap at failure (or `unknown` if the lost primary head is unrecoverable); RTO ≤ 20 s (or `20 s + measuredCatchUpTime`, auto with `authority_cohort` quorum) or operator time (manual). | Winning candidate freezes cluster state first, reconciles catalog and families via pinned cuts, stages `PromotionDecision(E)` and the mode's required quorum baseline, and commits via one activation CAS. |
| Primary partitioned from lease store and replicas | RPO = 0. Old primary self-fences before `servingValidUntil` (≤ 7 s). Surviving cohort reconciles and promotes (RTO ≤ 20 s) only when required data and authority quorums are reachable. | Old primary self-fences within 7 s; unshipped commits acknowledged before partition (or handed off past final check before pause) may be lost. | Uniform 7 s holder horizon versus 10 s contender observation timer prevents overlap; surviving lease store alone never promotes without required replica quorums. |
| Primary partitioned from replicas only (reaches lease store) | RPO = 0. Writes time out at `--sync-timeout` as uncertain; local records stay inspectable for receipt lookup; no split-brain. | Primary keeps writing; disconnected replicas mark head unknown and drain via `max_contact_age` (and `max_auth_staleness`). | Primary holds valid lease so no failover occurs; strict mode refuses to acknowledge unconfirmed writes. |
| Primary process paused (`SIGSTOP` or VM freeze) past lease TTL | RPO = 0. Checks after resume refuse with `503 primary-fenced`. Any late HTTP `2xx` already authorized before pause holds `N` cohort receipts and survives on the successor. | Checks after resume refuse with `503 primary-fenced`; any private publication or response already handed off past its final check is surfaced via `409 commit-not-in-lineage`. | `CLOCK_BOOTTIME` advances across host suspend; peer freeze serializes with WAL/fsync/receipts so stale writes cannot gather new strict receipts. |
| Wall clock jump or bounded clock rate drift | RPO = 0. Wall clocks never govern leases, self-fencing or `lagMs`. | Same; commit timestamps are clamped on primary and `lagMs`/`lastContactAgeMs` use `CLOCK_BOOTTIME`. | Clock rates in `[0.9, 1.1]` keep `7 / 0.9 < 10 / 1.1`; unbounded VM clock pause or rollback requires external fencing. |
| Single replica crash in 3-node cluster | RPO = 0. Strict writes stay available with RTO = 0 s once the surviving replica is eligible and caught up to satisfy `ANY 1` (writes wait only for catch-up if lagging). Automatic failover on a second simultaneous crash is withheld until replacement joins. | RPO and writes unaffected. | Fixed cohorts preserve `2N + 1 <= M`; empty-disk replacement earns a vote only after verified catch-up to the committed barrier and drained reconfiguration CAS. |
| Both replicas down in 3-node cluster | RPO = 0. Writes fail at `--sync-timeout` as uncertain (keeping local state inspectable); `sync_mode = "degraded"` opts into labeled degraded writes while pausing automatic C26 external dispatch. | Primary keeps writing with no replica redundancy (with C26 external dispatch paused). | Strict mode withholds success without quorum confirmation; if the primary also fails before a replica catches up, recovery waits for the primary's disk or operator disaster recovery. |
| Consensus store quorum loss (no second leadership path) | RPO = 0. Primary stops admitting writes and primary reads once `servingValidUntil` expires (≤ 7 s); follower reads obey `max_auth_staleness` (`503` when `max_auth_staleness = 0`). | Primary self-fences within 7 s; follower reads obey `max_auth_staleness`. | Single leadership source; no renewal, reconfiguration or takeover without the consensus store. `failsafe_mode = true` is explicitly rejected in initial Phase 3. |
| Former primary restarts with unshipped post-fork commits | Auto-demotes to replica; auto-reseed (with crash-safe `.replaced-*` salvage) runs only if winning lineage holds a verified `StrictPrefixProof`. | Auto-demotes to replica and stops in `diverged` for operator salvage and manual `reseed`. | Fresh dataset and branch UUIDs make superseded commits detectable (`409 commit-not-in-lineage`); possibly acknowledged tails are never auto-discarded. |

### 13.4 Authorized read routing, authority freshness and commit-pinned reads

Scaling reads onto followers must never weaken [C09](C09-dataset-access-control.md),
[C12](C12-graph-access-control.md), [C12b](C12b-triple-access-control.md),
[C25](C25-evidence-and-assessments.md) or [C29](C29-bounded-view-preparation/README.md).
Followers must enforce applied current grants, keep revocations durable across failover
and restore, stop output when freshness expires, and separate historical data semantics
from current caller authorization.

#### Non-rollback authority durability, catalog DDL and quarantined disaster recovery

In Phase 3, the internal cluster-state dataset replicates authentication policy rules,
role and grant mappings, stored user group memberships, API token hashes, session
verifiers, credential revocation tombstones (explicit token revocations, user logouts,
OIDC back-channel and front-channel logout `sid` entries, session evictions and disabled
accounts), the public peer roster, enrollment records, dataset DEK envelopes, and the
shared dataset catalog. Plaintext passwords, raw API tokens and session cookie secrets
are never stored in or replicated through cluster state. Every change that can alter
grants or revoke credentials advances a cluster-wide strictly monotonic `authorityEpoch`
and chained `authorityDigest`, generalizing C09's local `AuthorityRegistry` generation
across all peers and waking follower authority streams immediately.

Every Phase 3 cluster maintains an explicit **`authority_cohort`** of `M_auth` distinct
durable voters with synchronous quorum `N_auth` (`2 * N_auth + 1 <= M_auth`; default
`M_auth = 3, N_auth = 1`, active **independently of `--sync-replicas`** even when user
datasets run asynchronously). Security-sensitive authority, membership, key and catalog
mutations—token revocation, session logout, OIDC back-channel or front-channel logout,
user disablement, policy reload or grant narrowing, dynamic peer enrollment or removal,
CA or DEK rotation, and dataset `create`, `rename`, `delete` or tombstones—always
replicate and fsync synchronously to `N_auth` replicas in `authority_cohort` and
atomically CAS the persistent cluster record (advancing `clusterStateRoot`—covering
`clusterStatePos`, `clusterStateDigest`, `catalogVersion`, `keyVersion`, `authorityEpoch`
and `authorityDigest`—together with `committedRoster`, `cohortBarrier` or
`pendingPlaintextDrain` whenever changed, while preserving all unrelated fields) before
returning HTTP `2xx`. While an authority CAS is in-flight or its reply is unresolved, the
primary closes output admission and pauses emitting `AuthorityProof` heartbeats (never
certifying the prior authority generation after starting a revocation or grant narrowing).
If replication fails *before* dispatching a consensus-store CAS (for example,
`authority_cohort` is unreachable), the primary enforces revocations locally, returns
`503` to the caller, and reopens primary read admission with that local revocation
enforced rather than stalling as an uncertain CAS. Only when a consensus-store CAS has
been dispatched and its reply is lost does the primary keep output admission and
`AuthorityProof` heartbeats closed until that CAS resolves (§13.1).

Every promotion and follower readiness check (in strict, degraded and async data modes)
verifies that the applied cluster-state chain contains the **exact** `clusterStateRoot`
and `(authorityEpoch, authorityDigest)` recorded in the cluster record (equal at the same
epoch, or a verified descendant if ahead). Any digest mismatch halts promotion and
authenticated serving (`503 authority-diverged`).

Restoring cluster state from a backup—or recovering from an isolated consensus-store
snapshot pinned to a fresh `clusterIncarnation` (§13.1)—boots the cluster strictly in
**`authority-quarantined`** state, refusing **all** data and API access across every
caller path (Basic, mTLS client certificates, trusted proxy headers, anonymous/public,
API tokens and OIDC sessions) with `503 authority-recovery-required` until an operator
either replays verified continuous-archive authority segments to the verified cut, or
runs an explicit audited recovery command (`sparkles cluster authority recover --policy
<file>`) that installs a verified restrictive policy and membership baseline, mints a
fresh `clusterAuthorityGeneration` (invalidating all pre-backup sessions and dynamic
tokens), advances `authorityEpoch`, and reports `unknown` RPO if committed history could
not be established.

#### Zero-staleness primary-only reads and bounded positive-staleness follower proofs

Cluster deployments choose between cluster-wide zero staleness (served exclusively by the
active primary), bounded positive staleness on followers, or mixed-staleness routing
combining both.

* When `max_auth_staleness = 0` is configured cluster-wide, followers act strictly as
  non-read-serving HA standbys and all protected reads route **only to the active
  primary**. A follower receiving a direct request returns `503 authority-primary-required`
  **before preparing or emitting any protected data**, covering one-shot, streaming,
  historical `at=`, C25 (`recall`, `ask`, `claims/resolve`) and anonymous or public reads
  whenever authentication is enabled. Follower read-serving probes (`GET /$/health/replica`
  and `GET /$/health/read` on followers) return `503` while replication and `/$/ping`
  liveness continue. Enabling or switching to `max_auth_staleness = 0` immediately closes
  any previously authorized follower stream to further chunk admissions.
* Mixed-staleness deployments keep a positive `max_auth_staleness` (default 5 seconds)
  for scalable follower reads and achieve zero staleness on sensitive C25 or
  audit-critical routes by routing those requests to the active primary
  (`GET /$/health/primary`), optionally tagging them with the per-request header
  `Sparkles-Max-Auth-Staleness: 0` so any follower that receives one by mistake refuses
  it directly with `503 authority-primary-required` before preparing data.
* On the active primary (and any former primary receiving direct traffic), every new read
  and every emitted stream chunk requires current lease authority
  (`now_boottime < servingValidUntil && !fenced`). Output admission closes across any
  dispatched authority CAS and local `AuthorityRegistry` installation—including while an
  actually dispatched authority CAS reply is uncertain—and serializes with the current
  `AuthorityRegistry`, validating the exact prepared protection generation and active
  term `(clusterIncarnation, fencingEpoch)` before emitting each result or chunk
  (repreparing or stopping if either changed). If a revocation fails locally before any
  CAS is dispatched, output admission reopens immediately with that local revocation
  enforced. That admission check is the exact linearization point for the result or
  chunk; bytes already admitted to the socket may arrive later.
* Under positive staleness (`max_auth_staleness > 0`, default 5 seconds), every authority
  stream reply and heartbeat from the lease-verified active leader—when no authority CAS
  is in-flight or unresolved—carries an **`AuthorityProof = { clusterIncarnation,
  fencingEpoch, authorityHeadEpoch, authorityHeadDigest, leaderServingRemainingMs }`**,
  where `leaderServingRemainingMs = max(0, servingValidUntil - leaderReplyAssembleTime)`.
  On receiving a proof started at follower `CLOCK_BOOTTIME` instant `proofRequestStart`,
  the follower computes `rtt = now_boottime - proofRequestStart` and scales the leader's
  remaining duration conservatively across the full permitted `[0.9, 1.1]` clock-rate
  envelope (covering a leader clock at `1.1` times real time paired with a follower clock
  at `0.9` times real time):

```
effectiveLeaderRemaining = max(0, floor(leaderServingRemainingMs * 0.9 / 1.1) - rtt)
```

  The follower updates `authorityValidUntil = proofRequestStart + min(max_auth_staleness,
  effectiveLeaderRemaining)` **only after** `appliedAuthorityEpoch >=
  proof.authorityHeadEpoch` and the follower's applied authority chain verifies
  `proof.authorityHeadDigest` with every C12, C12b and C25 protection input durably
  installed in `AuthorityRegistry`. On startup, and immediately upon observing any
  `(clusterIncarnation, fencingEpoch)` term change **even when `authorityHeadEpoch` is
  equal**, `authorityValidUntil` resets to expired (no proof) until the follower applies
  a fresh `AuthorityProof` from the new term's active leader.
* Whenever authentication is enabled cluster-wide under positive staleness, **every**
  caller path on a follower—API tokens, browser sessions, OIDC sessions, Basic, mTLS
  client certificates, trusted proxy headers, and anonymous or public reads—fails closed
  with `503 authority-stale` and `Retry-After: 1` once `now_boottime >
  authorityValidUntil`. One-shot queries and C25 reads (`recall`, `ask`,
  `claims/resolve`) re-check `now_boottime <= authorityValidUntil`, unchanged term, and
  unchanged caller protections immediately before publishing results, withholding or
  repreparing if access narrowed during preparation. Long-lived follower streams (change
  feeds, SSE and WebSocket live queries, long polls and streamed result bodies) check
  local `AuthorityRegistry` changes, unchanged term, and `now_boottime <=
  authorityValidUntil` every 1 second and before emitting each chunk or event,
  terminating permanently partitioned streams locally with `authority-stale` or
  `access-changed` within `max_auth_staleness + 1 s` without waiting for reconnect.
* Auth-mutating routes and primary write responses may emit `Sparkles-Authority-Epoch`.
  Sending `Sparkles-Min-Authority-Epoch: E` enforces a read-your-own-authority-writes
  lower bound on positive-staleness followers (waiting up to `minCommitWait` for
  `appliedAuthorityEpoch >= E` within `authorityValidUntil`); it does not guarantee zero
  cross-node staleness against revocations committed by other callers at `E + 1`.

In Phases 2a and 2b, before replicated cluster authority state ships, each replica
authenticates callers against its local `--auth-config` and local `AuthorityRegistry`.
Primary and replica status responses expose a canonical `authPolicyDigest` (the SHA-256 of
normalized policy grants, excluding secrets) so monitoring detects drift, and deployments
needing immediate cross-node revocation route those reads to the primary until Phase 3.

#### Commit-pinned read contracts and bounded preparation

A follower serving a read with `minCommit=N` or `at=commit:N` waits up to `minCommitWait`
for its durable `applied` head on the target branch to reach `N`, answering
`503 commit-not-visible` on timeout. If the caller also sends `Sparkles-Dataset-Id` or
`Sparkles-Branch-Id`, the follower checks it against the target's `lineage`: an earlier
lineage at or below its fork commit is served immediately, an earlier lineage past its
fork commit answers `409 commit-not-in-lineage`, and an unknown id answers
`409 dataset-id-mismatch`.

Once commit `N` is visible, the follower prepares the read view under C29 and C25 (or
refuses immediately with `503 authority-primary-required` before preparation when
`max_auth_staleness = 0`).

* Historical snapshots resolve through C29's `snapshot_at_limited` and
  `snapshot_at_with_branch_limited`, and caller graph and triple protections prepare
  through `GraphAccess::masked_controlled` under one shared `Preparation` allowance.
* Followers replicate `managed.json` (including per-graph `protections` nonces),
  `evidence.json` and immutable `evidence-history` generations atomically with the commits
  that reference them, so pinned evidence reads (`POST /{ds}/claims/resolve`, `recall`,
  `ask` and GraphRAG disclosure guards) authenticate receipts, digests and historical
  configurations identically to the primary.
* Historical configuration supplies record semantics only, never historical access rights.
  A follower reading a past commit `N` evaluates the caller's current grants and
  protections at the follower's applied fresh `authorityEpoch`, keeps the `PreparedView`
  alive through the final emitted byte, and rechecks `authorityValidUntil`, active term,
  and `preparedAuthEpoch` before publication and during streaming.

#### Client routing and optional write forwarding

Cluster health routes provide explicit load-balancer signals (and are routing hints only,
never a fencing barrier).

| Route | Returns `200` when | Typical consumer |
|---|---|---|
| `GET /$/health/primary` | Node holds the active `promotionPhase = "active"` cluster lease (or static `primary` role in Phase 2) and is not fenced or draining. | Write pool load balancer (HAProxy, Envoy, NGINX) and zero-staleness read pools. |
| `GET /$/health/replica` | Node is a healthy `replica` within `max_lag_commits`, `max_lag_seconds`, `max_contact_age` and positive `max_auth_staleness` (returns `503` whenever `max_auth_staleness = 0`). | Read-only replica pool load balancer. |
| `GET /$/health/read` | Node is either an active primary, or (when `max_auth_staleness > 0`) an eligible healthy replica within lag, contact and authority freshness bounds. | Combined read pool load balancer. |
| `GET /$/ready/member` | Node is either an active primary, or a healthy caught-up voting standby within lag, contact and cluster-state authority bounds (returning `200` even when `max_auth_staleness = 0`, while still returning `503` during opening, bootstrap, disconnect or divergence). | Kubernetes Pod `readinessProbe` and `PodDisruptionBudget` member-availability tracking (never client read pools). |

Optional write forwarding from a replica to the primary (Phase 3, disabled by default)
relays the client request over peer mutual TLS together with the caller's presented
credential and headers. The primary always re-authenticates the caller, checks current
grants and C25's `AuthorityRegistry` fence, and checks its serialized lease serving
authority under its own writer lock rather than trusting any follower decision.

### 13.5 Multi-dataset replication, auxiliary indexes and degraded readiness

Later Sparkles capabilities add per-dataset derived indexes, incremental views, kept
classifications, durable job ledgers and encryption at rest. Followers handle each
subsystem according to whether its state is authoritative dataset content or node-local
derived state.

#### Multi-dataset coordination

Phase 2 replicates explicitly listed datasets via `--replicate` or `[[replica]]`. Phase 3
adds cluster-wide dataset following (`follow_all = true` or `datasets = ["prod-*"]`)
driven by the replicated cluster-state catalog, propagating dataset creation, rename and
deletion in causal order. When a follower deletes or replaces a dataset during lineage
re-seed or catalog sync, it acquires C25's reversible runtime close proof before touching
filesystem directories so active queries never race directory replacement.

#### Derived state and auxiliary index behavior on followers

The table below settles open question 15 for every derived artifact and background writer
in Sparkles.

| Subsystem | What replicates from primary | Follower runtime behavior | Behavior on promotion |
|---|---|---|---|
| Base quads, prefixes, catalog, annotations, `managed.json`, `evidence-history` | Replicated authoritatively via commit stream and captures. | Applied through `apply_replicated` and followed settings; writes refused with `403 read-replica`. | New lineage UUID minted across family; writes open under new epoch. |
| Full-text index ([F03](F03-full-text-search/README.md)) and custom analyzer dictionaries | `text.json` and custom dictionary references follow primary settings. | Updated locally on each replicated commit; rebuilt locally in background after bootstrap or copy (Phase 3 captures may optionally copy matching Tantivy segments). Reports `stale` while rebuilding. | Continues from current local index state without interruption. |
| Vector indexes ([F04](F04-vector-search.md)) and embeddings on write ([F08](F08-embeddings-on-write.md), [F12](F12-local-embeddings.md)) | `vector.json` follows primary; computed `spk:vector` quads arrive via the commit stream. | Local HNSW indexes update from replicated `spk:vector` quads and rebuild after compaction or copy. Background and write-path embedding writers stay strictly dormant so followers never spend quota writing quads. Query-time text embedding runs read-only if a provider is configured. | Background embedding writers activate from the promoted head. |
| Spatial index ([G01](G01-geosparql/README.md)) | `geo.json` follows primary settings. | Updated locally from replicated commit deltas; rebuilt locally after bootstrap or copy. | Continues from current local index state. |
| Kept OWL classification slots ([F24](F24-owl-classification/README.md)) | Never replicated as raw internal saturation contexts. | Populated lazily on read (or pre-warmed asynchronously when configured), keyed by `(branchId, commitSeq, options)` and maintained incrementally when replicated commits edit ontology axioms. Taxonomy write-back is refused (`403 read-replica`). Cold or over-budget slots use F24's exact fallback without failing base queries. | Kept slots remain valid for unchanged commits; write-back operations open. |
| Materialized inference ([C08](C08-inference-freshness.md), [F16](F16-materialization-at-scale.md), [F23](F23-reasoner-core/README.md)) | `reasoning.json` follows primary. Under `storage = "graph"`, `urn:x-sparkles:inferred` quads replicate via the commit stream. | Auto-reasoning loops stay dormant on followers. Under F16 Phase 2 `storage = "layer"`, followers maintain or rebuild their local derived tier from replicated commits (or adopt matching capture snapshots) and refuse `POST /$/reason/{ds}`. | Auto-reasoning and manual reasoning endpoints activate. |
| Query-time reasoning ([F17](F17-query-time-reasoning.md)) | Query-time reasoning settings follow primary. | Demand derivation and OWL 2 QL rewriting run locally within each follower's `--derived-table-cache-mb` budget, reusing tables across replicated commits that do not touch rule inputs. | Unchanged; local cache continues serving. |
| Incremental views and live queries ([F13](F13-incremental-views-and-provenance.md)) | View definitions (`views/{name}/view.json`) follow primary at the F05 capture boundary and settings sync; graph-view output quads and declassification marks replicate via the commit stream. The commit stream does not carry the marks yet, so a primary refuses with `409 declassify-required` to replicate a dataset that has a marked graph. | Table views maintain locally against replicated commits (or remain paused under `replica_views = "paused"`, answering `503 view-suspended`). Live queries (SSE and WebSocket) run natively on followers under local authority checks. Graph views remain dormant (`paused` with reason `replica-dormant`) so followers never write output graphs locally. | Table views continue; dormant graph views verify principal and declassification marks before resuming. |
| Graph algorithms and projections ([F14](F14-graph-algorithms.md), [U11](U11-linked-views.md)) | Algorithm write-back graphs replicate as ordinary quads. | Write-back algorithm tasks are refused (`403 read-replica`). Read-only `SERVICE algo:...` queries and view-only lenses execute locally within follower budgets. | Write-back tasks activate. |
| Mappings and virtual graphs ([F19](F19-mappings-and-virtual-graphs/README.md)) | Stored mapping and virtual-graph definitions follow primary settings. | Materialized mapping import runs are refused (`403 read-replica`). Phase 2 read-only virtual graphs execute locally using the follower's outbound policy and local credential references. | Import runs activate. |
| Durable jobs and outbox ([C26](C26-durable-jobs-and-delivery.md)) | Consistent rendered `control.bin` checkpoints replicate in captures and F05 backups (never `control.log`). Live replication streams coupled `DataCommit.controlFrame` and standalone `ControlOnly` envelopes on `streamPos`. | All job dispatch, worker claims, renewals, publications and outbox deliveries stay strictly paused on followers. Authorized read-only inspection is allowed; mutations answer `403 read-replica`. | Promotion installs a fresh C26 boot epoch before admitting claims, invalidating prior worker tokens. Restored backups stay `awaiting-decision`, and live failover auto-resumes only qualified idempotent jobs under verified prefix and authority proofs. |

#### Durable jobs and outbox safety across failover (C26)

Replicating [C26](C26-durable-jobs-and-delivery.md) preserves both ledger consistency and
external-delivery safety across backups, captures and live failover.

* Captures and F05 backups render a consistent `control.bin` checkpoint alongside the
  dataset head under the family writer gate, including C26's restore-origin marker, and
  never copy `control.log`.
* Live replication carries coupled data-and-control commits inside `DataCommit.controlFrame`
  and control-only ledger transitions inside `ControlOnly` envelopes on the per-family
  `streamPos`, checking contiguous `controlSeq` numbers, optional typed `afterCommit`
  branch dependencies and `recordHash` chains on every apply. Under `sync_mode = "strict"`,
  the primary waits for `sync_cohort` eight-field receipts on both `DataCommit` and
  `ControlOnly` envelopes before acknowledging the transition.
* In Phase 3 HA clusters with automatic failover, automatic external C26 outbox dispatch
  is gated by default on **actual recoverable strict quorum durability**: an outbox event
  at `eventStreamPos` and its delivery lease claim at `claimStreamPos` (`claimStreamPos >=
  eventStreamPos` on the same family stream) satisfy this requirement whenever either both
  records individually hold strict eight-field receipts on `sync_cohort`, **or** a
  subsequent strict eight-field receipt on that exact family stream at `receiptStreamPos
  >= claimStreamPos` (including the strict eight-field receipt of the delivery claim
  commit itself, or any later strict receipt on the same stream covering `eventStreamPos`)
  durably protects their entire `recordHash` prefix on `sync_cohort` (§13.3). This gate
  works identically whether the cluster is configured with `sync_mode = "strict"` or
  `sync_mode = "degraded"` while `sync_cohort` quorum is healthy. Whenever a `sync_mode =
  "degraded"` cluster loses quorum and falls back to labeled `degraded` writes without
  strict receipts, outbox entries continue enqueueing durably locally while automatic
  external dispatch pauses with status reason `dispatch-paused-non-strict-durability`. As
  soon as `sync_cohort` quorum returns (even while configured `sync_mode` stays
  `"degraded"`), dispatch **auto-resumes** for both newly enqueued events and events
  enqueued during the fallback outage: committing the outage-enqueued event's delivery
  claim with a strict eight-field receipt on the same family stream proves recoverability
  of the event's prefix and requalifies that exact event UUID for dispatch without
  rewriting or re-enqueueing it. Phase 3 pure asynchronous clusters (`--sync-replicas`
  unset) pause automatic external dispatch by default with the same reason (because
  committing only a local claim could let a successor lose the event UUID of an outbound
  request that already reached an external receiver), while allowing an explicit operator
  opt-in (`delivery_allow_async = true`) for deployments that accept phantom-event and
  lost-UUID risk on uncoordinated failover. Phase 2b static primaries with manual-failover
  asynchronous read replicas are unaffected by this Phase 3 HA pause.
* Attempt authorization is explicitly distinguished from transport transmission. In
  **Phase 2b** (static primary without HA leases), the primary's C26 dispatcher authorizes
  **one single outbound attempt** after persisting the durable local delivery claim and
  passing its final C26 boot-epoch, caller grant and outbound destination checks. In
  **Phase 3** (HA clusters), that same single-attempt admission checks two conditions
  together: (1) the **durability predicate**, satisfied either in synchronous modes
  (`--sync-replicas >= 1`, configured `sync_mode = "strict"` or `"degraded"`) when both
  the event and its claim are covered by a recoverable strict eight-field receipt on
  `sync_cohort` and the stream is not currently in `degraded` fallback, **or** in pure
  asynchronous mode (`--sync-replicas` unset) when explicit opt-in `delivery_allow_async
  = true` is enabled (requiring no quorum receipts); and (2) the **common mandatory final
  checks**—durable local delivery claim committed, `now_boottime < servingValidUntil &&
  !fenced`, current C26 boot epoch, caller grants and outbound destination checks. In both
  stages, a worker paused *before* that authorization check sends zero bytes on resumption
  under a new boot epoch, degraded fallback or term. Once that check admits the single
  transport attempt, it can reach the external receiver after failover even if the process
  paused before the socket call. Implicit transport retries are disabled (or every retry
  runs through fresh authorization checks). The successor treats any claim without a
  proven completion frame as `awaiting-decision`, and any explicitly permitted retry
  reuses the exact original stable C26 event UUID; external deduplication is the
  receiver's responsibility.
* Any dataset bootstrapped from an F05 backup or continuous archive retains C26's
  restore-origin pause (`awaiting-decision`) on every pending job and external delivery
  until an operator explicitly resumes or cancels it.
* On live failover, the promoted leader runs C26 recovery and installs a fresh C26 boot
  epoch before opening writes or worker claims, invalidating all prior primary worker
  lease tokens. Automatic resume is permitted only for jobs explicitly declared idempotent
  with `failoverPolicy = "auto-resume"` and only when promotion holds a verified
  `StrictPrefixProof` covering `controlSeq` together with the exact verified
  `clusterStateRoot` authority watermark. All non-idempotent jobs, asynchronous or manual
  promotions, and
  any leased delivery whose completion frame may not have reached the successor remain
  `awaiting-decision`.

#### Degraded readiness and unknown-head states under C01

Follower readiness integrates directly with [C01](C01-observability-and-budgets.md)'s
delivered per-dataset state machine (`opening`, `open`, `degraded`, `failed`).
As defined in §13.3, `lagMs` measures the elapsed `CLOCK_BOOTTIME` duration since the
follower first observed a primary head ahead of its durable applied head, returning `0`
once caught up. Because a caught-up follower that loses network contact before learning
that the primary moved still reports `lagMs = 0`, followers enforce `lastContactAgeMs <=
max_contact_age` (defaulting to **15 seconds** when `max_lag_seconds` is unset, or
**`max(max_lag_seconds, 15 s)`** when `max_lag_seconds` is configured) and transition to
replication state `disconnected` (with head status `unknown-head`) once `max_contact_age`
expires. When `max_auth_staleness = 0` (§13.4), read-serving probes on followers always
return `503` while replication and `/$/ping` liveness continue.

| Follower replication state | Auxiliary index state | C01 `dataset.state` | `GET /$/ready/{ds}` | `GET /$/health/replica` | Read behavior |
|---|---|---|---|---|---|
| `opening` (WAL replay) | Any | `opening` | `503` with replay progress | `503` | Reads refused while opening. |
| `bootstrapping` (initial capture or backup) | Any | `opening` | `503` with bootstrap byte progress | `503` | Reads refused until atomic publish. |
| `copying` (online `adopt_generation` gap or bulk catch-up) | Any | `open` or `degraded` | `200` within lag, contact and positive authority bounds; `503` once bounds expire or `max_auth_staleness = 0` | Matches `/$/ready/{ds}` | Existing snapshot serves reads without decreasing `Sparkles-Commit` until atomic swap (refused when `max_auth_staleness = 0`). |
| `streaming` within lag, contact and positive authority bounds | All ready | `open` | `200` (`ready: true`); `503` if `max_auth_staleness = 0` | `200`; `503` if `max_auth_staleness = 0` | Full SPARQL and search reads served under positive staleness; refused directly with `503` when `max_auth_staleness = 0`. |
| `streaming` within lag, contact and positive authority bounds | One or more rebuilding or unavailable | `degraded` with `degradedReasons` | `200` when `require_aux_indexes_ready = false` (and `max_auth_staleness > 0`); `503` otherwise | Matches `require_aux_indexes_ready` and positive authority | Base SPARQL reads stay open while affected search routes report stale or unavailable status. |
| `disconnected` (`unknown-head`), `stalled` (lag or authority bound exceeded), `diverged` or `paused` | Any | `degraded` (or `failed` on unrecoverable store error) | `503` (`ready: false`) | `503` | Load balancers drain the follower; reads hitting it directly still enforce `authorityValidUntil` and fail closed when stale. |

Deployments dedicated to full-text, vector or spatial search set
`require_aux_indexes_ready = true` so load balancers drain a follower until every
configured auxiliary index finishes catching up.

#### Encryption at rest on replicas

All replication connections default to peer mutual TLS, with Phase 2a deployments
optionally using a static replication bearer token over TLS and `allow_http` restricted to
loopback tests (§13.1). Both the commit stream and captures of
[F11](F11-encryption-at-rest.md) encrypted datasets transmit logical plaintext over the
authenticated TLS transport rather than raw ciphertext disk blocks. A follower writing an
encrypted dataset re-encrypts every file locally using the dataset's data key with a fresh
random 32-byte per-file salt in each `SPKE` file header (deriving a distinct per-file key
for F11's deterministic unit nonce counter) and a fresh random 16-byte append-session salt
for every WAL and log session. Re-encrypting on ingest preserves F11's unique
`(fileKey, nonce)` invariant across every replica and keeps logical rolling upgrades
independent of on-disk encryption layout.

Dataset key custody, zero-plaintext staging and peer-removal rotation follow four rules.

* In clusters backed by an external KMS or Vault Transit (roadmap item 65), `keys.json` in
  the dataset capture and replicated settings is the authoritative wrapped-DEK record.
  Each node authenticates to the KMS with its own workload identity and unwraps the DEKs
  directly without moving raw key material between nodes.
* In clusters using built-in key management without an external KMS, every node generates
  a dedicated X25519 HPKE key pair separate from its TLS signing key (`hpke_priv` stored
  `0600` locally outside Git, the Nix store, backups and captures; `hpke_pub` registered
  and authenticated in cluster membership). The primary wraps each dataset DEK using
  RFC 9180 HPKE (`DHKEM(X25519, HKDF-SHA256)`, `HKDF-SHA256`, `AES-256-GCM`) with AAD
  bound to `(clusterIncarnation, datasetId, keyringId, recipientNodeId, dekVersion,
  keyEpoch)`. In Phase 2b, the authoritative wrapped-DEK store is the primary's signed
  `dataset-keys.json` synced to enrolled peers over mutual TLS; in Phase 3, it upgrades
  into `datasetKeyEnvelopes` inside the replicated cluster-state dataset so key updates
  and peer removals commit synchronously across `authority_cohort`.
* Before an empty follower stages a single byte of an encrypted dataset during capture or
  F05 bootstrap, it resolves its DEK from KMS (`keys.json`) or the built-in HPKE store
  (`dataset-keys.json` in Phase 2b, `datasetKeyEnvelopes` in Phase 3), verifies the AAD
  and `keyEpoch`, and unwraps the key into locked memory. If KMS access is denied or the
  node's envelope is missing or stale, bootstrap aborts with `403 key-unavailable` before
  creating any staged data file so zero plaintext ever touches disk.
* Removing a peer in Phase 3 activates a fresh write key (`dekVersion + 1`,
  `keyEpoch + 1`) with exclusion effective **from creation** rather than relying on
  eventual consistency of a mutated key policy or alias. Under KMS or Vault Transit,
  operators or an external KMS control plane may supply a pre-created **distinct new
  wrapping key** referenced by its **immutable key ID** (avoiding any requirement for
  database pods to hold `kms:CreateKey` or `kms:PutKeyPolicy` permissions, while still
  permitting automated creation where granted). Its effective policy must never have
  allowed the removed workload identity to unwrap or grant access—explicitly accounting
  for AWS root-delegation combined with wildcard IAM (`Resource: "*"`) and GCP
  keyring-level or project-level IAM inheritance hazards. Under built-in HPKE, the
  primary wraps the new DEK exclusively to the remaining roster in `datasetKeyEnvelopes`.
  Peer removal and DEK rotation serialize with affected writes blocked, committing the
  updated roster, matching `cohortBarrier` (when removing a voter), `clusterStateRoot`
  (covering the new `keyVersion`) and—under the default
  `peer_removal_drain_plaintext = true`—`pendingPlaintextDrain` in **one atomic
  consensus-store CAS** (so a crash resumes cleanly from that committed reference; where
  provider isolation cannot be established, activation stays closed). The cryptographic
  guarantee covers new ciphertext; to enforce exclusion from new logical plaintext over
  live replication as well, peer removal by default (`peer_removal_drain_plaintext =
  true`) pauses leader-issued membership proof renewals before dispatching the removal
  CAS, persists `pendingPlaintextDrain` (recording `durationMs` covering all outstanding
  proofs under the superseded roster) in the consensus record, and waits a conservative
  `ceil(pendingPlaintextDrain.durationMs * 1.1 / 0.9)` starting after CAS success and
  local roster installation (§13.1, §13.3) before clearing `pendingPlaintextDrain` and
  reopening affected streams and writes (an activating successor inherits an uncleared
  `pendingPlaintextDrain` and completes the full conservative wait against the persisted
  `pendingPlaintextDrain.durationMs` on its own `CLOCK_BOOTTIME` if the primary crashes
  mid-drain). An explicit opt-out (`peer_removal_drain_plaintext = false`) serves
  deployments that accept up to `max_membership_staleness` of cached plaintext exposure to
  avoid that drain pause while still enforcing immediate ciphertext exclusion. Background compaction subsequently
  re-encrypts older immutable generations under the new version online. Continuous
  archive segments uploaded to an encrypted F05 repository are sealed under the
  repository master key using the same authenticated blob format as backups.

### 13.6 Kubernetes deployment

The Helm chart in `deploy/helm/sparkles` extends from a single-replica `StatefulSet` to a
replicated cluster without changing single-node defaults.

* When `replicaCount > 1`, the `StatefulSet` sets `podManagementPolicy: Parallel` (in
  place of the single-replica `OrderedReady` default) with one `PersistentVolumeClaim` per
  pod and a `<release>-headless` Service setting `publishNotReadyAddresses: true`. Unready
  and replacement pods can therefore resolve `<pod>.<release>-headless` DNS names without
  deadlocking rollout.
* Leadership and cluster configuration use a single persistent Kubernetes
  `coordination.k8s.io/v1` `Lease` object (`<release>-leader`) in the release namespace,
  storing `clusterIncarnation`, `fencingEpoch`, `renewalSeq`, `holderNodeId`,
  `promotionPhase`, `lastCommittedDecision`, `cohortBarrier`, `committedRoster`
  (`committedRosterVersion`, `committedRosterDigest`), `clusterStateRoot`
  (`clusterStatePos`, `clusterStateDigest`, `catalogVersion`, `keyVersion`,
  `authorityEpoch`, `authorityDigest`), `pendingPlaintextDrain`, `pendingArchiveForks`,
  and (during day-0 registration) `genesisSlots` in structured annotations
  (`sparkles.io/fencing-state`) paired with `spec.leaseTransitions`. Lease reads use a
  named-object `GET` with Most Recent linearizable read semantics omitting
  `resourceVersion=0` (which the API server may serve from a validated watch cache, never
  a stale cached `LIST` or `resourceVersion=0` read), and Lease `PUT` requests compare
  both `metadata.uid` (object creation identity) and opaque `metadata.resourceVersion`
  inside the JSON body (never HTTP `If-Match`), following the uniform 10-second contender
  observation / 7-second holder horizon rule with per-term monotonic 3-second `renewalSeq`
  increments during both `activating` and `active` phases (§13.3). The Helm install Job
  (holding narrow `leases/create`) pre-creates `<release>-leader` so runtime pods require
  only `get`, `list`, `watch` and `update` on `resourceNames: ["<release>-leader"]`—with
  all `list` and `watch` calls setting `fieldSelector=metadata.name=<release>-leader`—and
  never hold `leases/create`.
* Cold startup from empty PVCs preserves the clean single-`StatefulSet` /
  shared-`ServiceAccount` Helm chart using a **required persistent install UUID**
  (`cluster.id`, persisted across retries and upgrades) and the **Lease-backed `genesis`
  registration phase** (§13.1). Helm renders that exact literal `cluster.id` UUID into
  both the immutable identity ConfigMap (`<release>-cluster-identity`) and the
  `StatefulSet` pod template's projected enrollment `serviceAccountToken` volume
  `audience: sparkles-cluster:<clusterId>` (10-minute TTL), refusing any upgrade that
  attempts to change `cluster.id`. The install Job pre-creates `<release>-leader` in
  `promotionPhase = "genesis"` with `targetVoters = M_auth` and `bootstrapCaSha256` (from
  cert-manager, Vault, SPIFFE or install-time built-in CA init). In external-PKI clusters,
  each initial pod generates its own local `peer.key` and `hpke.key`, authenticates via
  `TokenReview` plus live Pod owner-UID verification below, and commits its
  `(slotIndex, podUid, certSha256, nodeId, leafSpkiSha256, hpke_pub)` directly into
  `<release>-leader`'s `genesisSlots` via atomic CAS while client writes stay closed. In
  built-in CA clusters, the install Job places the initial CA private key (`0600`) on the
  designated bootstrap seed pod (`<release>-0`, which holds the Lease write credential and
  enrollment verifier); `<release>-0` verifies each voter's enrollment token, live Pod
  owner UID and RFC 9266 `tls-exporter` channel-bound CSR, signs the leaf certificate, and
  commits `(slotIndex, podUid, csrSha256, issuedCertPem, nodeId, leafSpkiSha256,
  hpke_pub)` into `<release>-leader`'s `genesisSlots` via **one atomic CAS before
  returning HTTP `200`**, so an exact-CSR retry returns the cached `issuedCertPem` and a
  different-CSR retry returns `409 token-already-used` even if `<release>-0` restarts
  before any peer quorum exists. Once all `M_auth` distinct slots are filled, the
  bootstrap seed (`<release>-0`) stages the deterministic initial cluster-state snapshot
  at `clusterStatePos = 0` onto the other initial voters listed in `genesisSlots` via the
  dedicated genesis-only mutual-TLS RPC **`StageGenesisClusterState`** (§13.1, requiring
  no active holder or ordinary membership proof while keeping ordinary peer streams and
  client traffic closed). Once at least `N_auth + 1` (by default all `M_auth`) initial
  voters hold signed durable `fsync` acknowledgments for `clusterStatePos = 0`,
  `<release>-0` executes **one atomic genesis finalization CAS** on `<release>-leader`
  transitioning `promotionPhase` from `"genesis"` to `"genesis-ready"` while committing
  `committedRoster` (`committedRosterVersion = 1`, `committedRosterDigest`), matching
  `cohortBarrier` (`cohortVersion = 1`, `sync_cohort`, `authority_cohort`,
  `barrierPositions: { clusterStatePos: 0 }`) and `clusterStateRoot` (`clusterStatePos =
  0`, `clusterStateDigest`, `catalogVersion = 0`, `keyVersion = 0`, `authorityEpoch = 0`,
  `authorityDigest`). No pod may contend for first acquisition while `promotionPhase ==
  "genesis"`; once `"genesis-ready"` commits (including after recovering from a dropped
  finalization CAS reply or seed restart), the first holder transitions `genesis-ready ->
  activating -> active` through the normal single activation CAS against that committed
  `clusterStateRoot`. Static/GitOps charts may alternatively pre-provision voter
  certificates, stage identical deterministic `clusterStatePos = 0` bytes on the initial
  voters, and pre-create `<release>-leader` directly in `promotionPhase = "genesis-ready"`
  with the frozen `committedRoster`, `cohortBarrier` and `clusterStateRoot`. A blank PVC,
  missing signer or absent cluster record never authorizes a second genesis.
* Because Kubernetes RBAC `resourceNames` on a shared StatefulSet `ServiceAccount` cannot
  restrict `pods/patch` to only the caller's own pod, the default HA chart grants zero
  `pods` write permissions to runtime pods. Client write traffic (and zero-staleness read
  traffic) routes through an HTTP health-checked Ingress, Gateway API backend or proxy
  probing `GET /$/health/primary`, while positive-staleness read pools probe
  `GET /$/health/read` or `GET /$/health/replica`. Clusters that require Kubernetes
  `Service` selector routing (`sparkles.io/role=primary`) opt into either a dedicated
  label-sync controller or per-replica `ServiceAccount`s scoped by `resourceNames` to
  their individual pod name. In all topologies, Services and pod labels are routing hints
  only and never act as a fence: a stale `sparkles.io/role=primary` label on a fenced or
  demoted pod still answers `503 primary-fenced` or `403 read-replica` under the engine's
  epoch and lease barriers. The pod's **Kubernetes API `ServiceAccount` credential** (used
  by the pod to call the Kubernetes Lease API) is strictly separate from the
  **cluster-audience projected enrollment token** (`audience:
  sparkles-cluster:<clusterId>`, accepted only by Sparkles' enrollment verifier via
  `TokenReview`). In both the default single-`StatefulSet` / shared-`ServiceAccount` chart
  (via non-forced Pod deletion) and the per-member `ServiceAccount` option (via
  `RoleBinding` or `ServiceAccount` revocation), observing the revoking deletion via a
  Most Recent `GET` (`404 NotFound` or the evicted `metadata.uid` gone—never merely
  `metadata.deletionTimestamp` set, and never a `--force --grace-period=0` deletion as
  termination proof because the node process may still run) is only the **start** of final
  Kubernetes API Lease-credential fencing. Each serving API server validates bound
  `ServiceAccount` tokens and RBAC through its own **informer lister** and caches
  successful bearer-token authentications (default 10 seconds TTL in Kubernetes 1.34): a
  second API server whose informer lags behind the Most Recent `GET` can still accept the
  old credential and freshly populate its bearer-token cache *after* Pod `404 NotFound`, a
  `401`/`403` from one load-balanced API server does not verify the remaining servers, and
  already-authorized Lease `PUT` requests may still be in flight. Removal workflows
  therefore declare Kubernetes backend Lease-credential fencing complete only when
  **both**: (1) **every serving API server has converged on control-plane revocation and
  stopped accepting new Lease writes under the old credential**, established either by
  waiting a conservative upper bound covering informer propagation, the last in-flight
  authentication completing from a stale informer entry before inserting its success-cache
  record, and the full cache TTL after that last possible insertion
  (`ceil((k8s_max_informer_sync_lag + k8s_max_auth_inflight + k8s_auth_token_cache_ttl) *
  1.1 / 0.9)`) or by confirming durable `401`/`403` rejection of the old credential
  directly on **every** serving API server after informer convergence and cache expiry
  (keeping the fence pending whenever neither can be established); and (2) **every
  already-authorized in-flight Lease write from the evicted credential has either
  independently drained or lost its CAS precondition through a successful Lease
  `metadata.resourceVersion` advance performed *after* revocation convergence completes**
  (because a write authorized during convergence may already carry the post-removal
  version produced by the earlier removal CAS, only a post-convergence Lease CAS or an
  independently verified drain closes that window). Deployments requiring independent Lease-write revocation
  while a pod may still be running (or under forced deletion) opt into per-member
  `ServiceAccount`s, revoking that member's `RoleBinding` or `ServiceAccount` and
  satisfying the same multi-API-server convergence and in-flight CAS precondition checks.
  Cluster-side removal already revokes the member from `committedRoster` and
  `cohortBarrier` and enforces `pendingPlaintextDrain` independently of Kubernetes
  control-plane caching.
* Initial `genesis` registration and post-activation dynamic or replacement pod
  enrollment are verified by a dedicated enrollment verifier (never granted to read-only
  replicas). That verifier holds `authentication.k8s.io/v1` `tokenreviews` (`create`),
  narrow named Pod `get` access in the release namespace, and the independently installed
  `StatefulSet` UID (pinned by a post-install hook or read once via narrow named `GET` on
  `apps/v1 StatefulSet <release>` and persisted in cluster state). On enrollment, it
  submits a `TokenReview` setting `spec.audiences: ["sparkles-cluster:<clusterId>"]`,
  verifies `status.authenticated == true`, exact audience match, allowed namespace and
  `ServiceAccount`, and `status.user.extra["authentication.kubernetes.io/pod-name"]` and
  `status.user.extra["authentication.kubernetes.io/pod-uid"]`, and performs a live named
  Pod `GET` confirming the Pod is non-terminating with matching `metadata.uid`, allowed
  StatefulSet ordinal `<release>-<0..replicaCount-1>`, and a controlling
  `metadata.ownerReferences` UID equal to the installed `StatefulSet` UID. Cluster
  admission and RBAC restrict untrusted users from manufacturing that owner reference,
  using the workload `ServiceAccount` or minting its bound token. Post-genesis
  replacement updates membership through the normal authority-committed removal and
  issuance transaction; an empty-disk replacement earns a cohort vote only after catching
  up to the committed barrier (§13.3).
* Probe assignments follow C01 while keeping cluster member availability
  separate from client read-pool routing: `startupProbe` and `livenessProbe` hit
  `/$/ping`, and the StatefulSet Pod `readinessProbe` hits **`/$/ready/member`** (which
  returns `200` for an active primary or a caught-up voting standby within lag, contact
  and cluster-state authority bounds **even when `max_auth_staleness = 0`**, while client
  read-pool Services, Ingresses and Gateways continue probing `/$/health/primary`,
  `/$/health/read` or `/$/health/replica` as in §13.4). That separation ensures a
  three-node strict synchronous cluster's `PodDisruptionBudget` (`minAvailable: 2`) stays
  satisfied during voluntary drains and rolling upgrades under both positive and zero
  `max_auth_staleness` without ever routing client reads to zero-staleness standbys.
  Replacement pods bootstrap from an S3 F05 backup repository and continuous archive
  segments so node replacement does not load the primary.

### 13.7 Revised phasing and effort estimate

Because replication now covers persistent branches (F09), managed evidence configuration
history (C25), paused durable job ledgers (C26), encryption at rest (F11), degraded
readiness (C01), mutual TLS peer enrollment and fault-injection verification,
the original two-week Phase 2 estimate in §8 is superseded by three concrete delivery
stages under roadmap item 66. Opt-in writes during external consensus-store outage
(`failsafe_mode = true`) are explicitly excluded from Phase 3 and deferred as a separate
future design item pending an independent safety proof.

| Stage | Estimated effort | Delivered scope |
|---|---|---|
| Phase 2a | 3 to 4 weeks | Single-dataset asynchronous read replicas on `main`, `Role`, `apply_replicated`, versioned `replication-record` envelope with `recordHash`, verified primary capture and F05 backup bootstrap, `adopt_generation`, `lineage`, `minCommit`, static file mutual TLS with `--peer-roster-file` and TLS bearer auth, manual promotion, demotion and reseed, `CLOCK_BOOTTIME` `lagMs` and `lastContactAgeMs` metrics, and acceptance cases R1 through R13, R14a and R15 through R18. |
| Phase 2b | 3 to 4 weeks | Persistent branch replication (F09) with authenticated `SkippedRange` filtered continuation and `captureKind = "family"` (including its backup side), multi-dataset replication, C25 `managed.json` and `evidence-history`, C26 `ControlOnly` frames with typed `afterCommit` references and paused control-keyspace replication, F11 logical-plaintext capture re-encryption (KMS `keys.json` and primary-hosted `dataset-keys.json` HPKE) with zero-plaintext staging, derived index, view and classification follower lifecycle rules with C01 degraded readiness (completing R14b), `sparkles cluster init`, single-file `cluster-enrollment-state.json` built-in CA with Ed25519 and RFC 9266 `tls-exporter` single-use join tokens (one auth per TLS connection) and auto-renewal, and acceptance cases R19 through R24 (Phase 2b subsets). |
| Phase 3 | 4 to 6 weeks | Continuous archiving in the family `streamPos` domain to conditional-CAS F05 repositories with owner-term manifest fencing, fresh-incarnation manifest rebind, durable `pendingArchiveForks` takeover with async background fork checkpoints, pinned bulk and post-gap checkpoints and restore-lease GC protection; replicated cluster state under `authority_cohort` advancing `clusterStateRoot` (including `StageGenesisClusterState` genesis staging and `genesis-ready` finalization selecting initial `clusterStateRoot`/`cohortBarrier`, durable initial cuts on catalog `create`, recoverable acknowledged pre-delete cuts, non-rollback authority mutations, independent consensus-store roster authentication, membership-proof renewal pause across removal CASes and persisted `pendingPlaintextDrain.durationMs` crash-safe removal drain, narrow recovery path, CA signer rotation and operator- or control-plane-supplied immutable-key DEK removal rotation); primary-only zero-staleness reads, mixed-staleness routing and bounded positive-staleness `AuthorityProof` (`0.9 / 1.1` clock-rate scaling and paused heartbeats during unresolved authority CASes); strict synchronous `sync_cohort` quorum (`--sync-replicas`) with eight-field receipts, serialized peer freeze, single-CAS combined roster-and-cohort updates, catalog-first reconciliation and single-CAS `PromotionDecision`; uniform persistent-CAS external lease fencing (Kubernetes Most Recent linearizable `GET` omitting `resourceVersion=0`, etcd `Txn` and Consul `ModifyIndex` CAS + `CreateIndex` check, with per-term `renewalSeq` activating renewals), planned switchover and explicit rejection of `failsafe_mode = true`; Phase 3 strict-receipt-gated default C26 external dispatch with degraded-backlog prefix requalification and `delivery_allow_async = true` opt-in; optional write forwarding; single-`StatefulSet` HA Helm chart with Lease-backed `genesisSlots`, `StageGenesisClusterState` and `genesis-ready` finalization, persistent literal `cluster.id`, `/$/ready/member` PDB readiness separation, multi-API-server control-plane revocation convergence plus in-flight CAS-precondition fencing and Pod owner-UID enrollment verification; acceptance cases R22–R24 (Phase 3 parts) and R25 through R28; and fault-injection gates F1 through F8. |

### 13.8 Verification and failure-injection gates

Each delivery stage of roadmap item 66 must pass the acceptance cases and verification
gates assigned to that stage below, in addition to the repository's standard CI,
conformance and performance gates.

#### Stage-to-gate assignment

| Stage | Required acceptance cases | Required verification gates | Stage prerequisites |
|---|---|---|---|
| Phase 2a | R1 through R13, R14a, R15 through R18 (§9) | V1 (one dataset on `main`, async writes, manual promotion, lineage and canonical dump/hash comparison), V2 (`main` lag, holds, `adopt_generation`, `minCommit`, 15 s and 60 s disconnected-with-zero-lag cases), V4 (primary capture and F05 backup integrity on `main`), V7 (primary async commit-path benchmark and instruction-count check). | Existing F05, F06 and C01 contracts; roadmap item 63 (C09 client-certificate mTLS) for static file mTLS. |
| Phase 2b | R1 through R18 (including R14b), R19 through R21, R22–R24 (Phase 2b subsets) | V1 (adds persistent branches, multiple datasets, C25/C26 traffic and filtered branch streams), V2 (adds multi-branch and bulk load lag when prerequisites ship), V4 (adds family captures with `cutStreamPos`, F11 distinct file/session salts, zero-plaintext staging, stale HPKE and missing KMS), V5 (Phase 2b subset covering C25 and C29 commit-pinned historical reads under local grants), V6 (multi-dataset, auxiliary indexes under C01, F08 background vs query-time embedding, F13 views, F24 slots, C26 pause and manual promotion boot epoch). | Phase 2a, F05 retained-history and catalog backup support, item 52 (F10 envelope metadata log), C01 degraded readiness, F11 and item 65 (KMS/Vault Transit for KMS tests). |
| Phase 3 | R1 through R28 (full, including Phase 3 parts of R22, R23 and R24) | V1 (full: automatic promotion, eight-field crash receipts, outside-holder and incumbent-removal refusal, in-flight receiver `fsync` freeze race, catalog `create` durable initial cut and `delete` reconciliation across strict/degraded and async modes, single-CAS combined roster-and-cohort updates), V2 (full), V3 (F1 through F8 full NixOS VM fault-injection suite), V4 (full: adding conditional-CAS backend startup check, post-data envelopes, `pendingArchiveForks` handover across successive promotions or compaction, fresh-incarnation manifest rebind, stale manifest race, `degrade-gap` checkpoint recovery and restore-lease GC protection), V5 (full: adding primary-only `max_auth_staleness = 0`, mixed-staleness `Sparkles-Max-Auth-Staleness: 0`, local-only revocation admission reopening, primary per-chunk linearization, paused heartbeats during unresolved authority CASes, `0.9 / 1.1` clock-rate `AuthorityProof` bounds, equal-epoch leader change proof invalidation, consensus-store disaster recovery quarantine and mid-flight forwarded writes), V6 (full: adding Phase 3 strict-receipt-gated C26 dispatch under both `strict` and `degraded` config with degraded-backlog prefix requalification, opted-in pure async `delivery_allow_async = true` single-attempt admission without quorum receipts, pre/post-admission pauses, operator-supplied immutable KMS key isolation with paused membership renewals and persisted `pendingPlaintextDrain.durationMs`, Kubernetes Lease-backed `genesisSlots`, `StageGenesisClusterState` and `genesis-ready` finalization, `/$/ready/member` PDB health under zero staleness, multi-API-server revocation convergence plus in-flight Lease CAS-precondition fencing and Pod owner-UID enrollment), V7 (full RPO and RTO reports across strict, degraded and async modes—including lagging authority voter and second-loss async withholding—plus planned switchover and refusal cases). | Phase 2b, external consensus store (Kubernetes, etcd or Consul), conditional-CAS F05 archive repository. |

#### Extended acceptance cases R19 through R28

Cases R1 through R18 (including R14a and R14b) are defined in §9. Ten additional cases
cover the subsystems introduced in Phases 2b and 3.

| Case | Stage | Scenario and required assertion |
|---|---|---|
| R19 | Phase 2b | Replicate persistent branches under both `branches = "all"` and a named allowlist. Verify authenticated `SkippedRange` markers bound to `(senderNodeId, datasetId, lineage, canonicalFilterDigest, firstPos, lastPos, prevRecordHash, endRecordHash)` (rejecting wrong filter/lineage markers and crashing before and after installing a valid marker), family bootstrap during excluded-branch writes followed by renaming that branch into the allowlist at exact `cutStreamPos` and reconnect, delete/recreate, crash during branch creation, preserved `mergedFrom` for unfollowed merge sources, and fresh branch UUID plus lineage on promotion. |
| R20 | Phase 2b | Replicate multiple datasets and bootstrap via `captureKind = "family"` (`requires: ["family-branches"]`) persisting `(canonicalFilterDigest, cutStreamPos, cutRecordHash)`. Verify that an included branch linked to an excluded upstream branch materializes an independent base generation and that dataset replacement acquires C25's reversible runtime close proof without disrupting readers. |
| R21 | Phase 2b / 3 | Replicate C25 `managed.json` and `evidence-history` and run historical `at=` and `claims/resolve` queries on a follower under C29's bounded `Preparation` budget. Verify current caller grants are enforced alongside commit-pinned historical configuration with zero disclosure of hidden graphs or triples, and (Phase 3) direct `503 authority-primary-required` refusal before preparation when `max_auth_staleness = 0` or `Sparkles-Max-Auth-Staleness: 0` is sent. |
| R22 | Phase 2b / 3 | Stream coupled `DataCommit.controlFrame` and standalone `ControlOnly` envelopes carrying typed `afterCommit?: (datasetId, lineage, branchId, seq)` (rejecting wrong-branch sequence dependencies). Verify zero follower job claims/deliveries, restore-origin `awaiting-decision` pause, fresh C26 boot epoch on promotion, and Phase 2b static-primary single-attempt admission (durable local claim plus boot-epoch, grant and destination checks without HA leases). In Phase 3, verify strict-receipt-gated automatic external dispatch: hold configured `sync_mode = "degraded"` across healthy quorum, quorum loss (dispatch pauses while enqueuing a specific named event UUID locally during fallback) and quorum recovery (verifying that exact outage-enqueued event UUID obtains a strict claim receipt covering its stream prefix and becomes dispatchable automatically without changing config, and confirming that re-entering fallback before final attempt authorization blocks admission); verify default pause in pure async mode (`delivery_allow_async = false`) and assert that opted-in pure async (`--sync-replicas` unset, `delivery_allow_async = true`) admits and dispatches one single attempt without quorum receipts while still enforcing the durable local claim, boot-epoch, grant, destination and lease checks; test pause immediately before single-attempt admission (zero bytes sent), pause immediately after admission before socket acceptance (possible late delivery held `awaiting-decision` on successor), crash after receiver acceptance before completion commits, no automatic replay, and identical stable event UUID on explicitly permitted retry. |
| R23 | Phase 2b / 3 | In Phase 2b, bootstrap and stream F11 encrypted datasets (including replacement bootstrap) under both KMS (`keys.json`) and built-in X25519 HPKE (`dataset-keys.json`), verifying zero plaintext staged before DEK unwrap, distinct derived 32-byte file salts and 16-byte session salts, and `403 key-unavailable` on stale envelopes or denied KMS access. In Phase 3, serialize peer removal and DEK rotation with `committedRoster`, `cohortBarrier`, `clusterStateRoot` and `pendingPlaintextDrain` in one consensus-store CAS using an operator-supplied or created distinct immutable KMS wrapping key ID that never granted access to the removed workload (keeping old-key access active at a stale endpoint) or HPKE wrapped only to the new roster; attempt leader-issued membership-proof renewal during a lost removal CAS reply (confirming renewals stay paused until resolution and local installation); crash before/after activation and mid-drain with `pendingPlaintextDrain.durationMs` exceeding failover time and a smaller locally configured `max_membership_staleness` on the successor (verifying the activating successor still enforces the full conservative `ceil(pendingPlaintextDrain.durationMs * 1.1 / 0.9)` drain from the persisted record before reopening writes); retry rotation, verify opt-out behavior, and confirm every removed identity lacks unwrap access for new writes. |
| R24 | Phase 2b / 3 | In Phase 2b, initialize with `sparkles cluster init`, commit enrollment atomically via single-file `cluster-enrollment-state.json` (`fsync` + atomic rename + dir `fsync`), crash before/after replacement and during projection rebuild, enforce one RFC 9266 `tls-exporter` authentication per fresh TLS connection (refusing reuse on the same connection), and verify 5-minute same-CSR retry idempotency, different-CSR `409`, concurrent requests and cache-expiry non-unspend. In Phase 3, verify day-0 `sparkles cluster init` Lease-backed `genesisSlots` registration, `StageGenesisClusterState` staging, and `genesis -> genesis-ready` finalization: drop the first genesis issuance reply before any peer quorum exists, restart the bootstrap seed actor, and confirm exact-CSR retry returns cached `issuedCertPem` while different-CSR retry returns `409 token-already-used`; verify `StageGenesisClusterState` succeeds without an active holder or ordinary membership proof, rejects a wrong seed or mismatched `clusterStatePos = 0` payload, and keeps ordinary peer streams and client traffic closed until `genesis-ready` and activation; drop the genesis finalization CAS reply (selecting initial `clusterStateRoot`, `committedRoster` and `cohortBarrier`) and restart before first acquisition (confirming refusal to acquire while `promotionPhase == "genesis"` and clean first activation against the committed initial root whether the CAS landed or retried); also crash after post-activation authority-quorum issuance before HTTP response; verify recovery after all ordinary proofs expire using only backend authority and registered keys; verify refusal of ordinary reads through the recovery path, bootstrap from an evicted old-CA seed, and refusing to serve from a lagging roster despite a fresh proof; attempt leader-issued membership-proof renewal during a lost removal CAS reply; and test delayed pre-removal membership proofs (anchored to `checkRequestStart` with `0.9 / 1.1` scaling) plus holder crash mid-drain across a local `max_membership_staleness` config change verifying enforcement of persisted `pendingPlaintextDrain.durationMs`. |
| R25 | Phase 3 | Verify startup fail-closed refusal if the configured F05 backend lacks atomic conditional manifest updates. Exercise family `streamPos` archiving across post-data `ControlOnly` and `SettingsUpdate` envelopes, crash with one unarchived strict write, race a stale former-holder manifest upload against successor conditional owner-term takeover, verify async background fork checkpoint (using F05 content-addressed chunk deduplication across changed dataset IDs) does not block promotion RTO, inject a second promotion and a compaction before the first fork checkpoint finishes uploading (confirming `pendingArchiveForks` and `Hold::ArchiveFork` handover or explicit unavailable-interval recording), verify explicit fenced manifest rebind or fresh archive namespace after a `clusterIncarnation` reset, restore before and at the fork under both old and new IDs, exhaust `Hold::Archive` under both `pause-writes` and `degrade-gap`, and verify restore of the final old covered position, refusal on a gap interior, restore at the first post-gap checkpoint and its next envelope, bulk checkpoint under `Hold::ArchiveBulk`, and active restore leases held across concurrent F05 rotation and GC honoring Object Lock or WORM boundaries. |
| R26 | Phase 3 | Verify `max_auth_staleness = 0` primary-only reads and mixed-staleness `Sparkles-Max-Auth-Staleness: 0` refusal on followers (`503`, zero protected output, `503` on zero-mode follower read probes, fresh primary linearization per result/chunk across uncertain authority CASes, paused `AuthorityProof` heartbeats during in-flight or unresolved authority CASes, and clean reopening after a local-only revocation failure before any CAS) plus positive-staleness `AuthorityProof` invalidation on equal-epoch term change and delayed proofs. Inject prepared-but-unselected DDL, a lost catalog CAS reply, a cohort-only replacement with immediate holder loss, and holder crashes after each same-epoch CAS (combined roster-and-cohort barrier, `clusterStateRoot` catalog/key/authority, decision) before peer notification, verifying exact `clusterStateRoot` successor recovery from a healthy store; test wrong-digest refusal, `clusterIncarnation` equality verification plus all six ordered local monotonic high-water floors catching observed rewinds (with `highestHolderNodeId` tracked alongside `highestFencingEpoch`), and all-caller (`Basic`, `mTLS`, anonymous, tokens, sessions) `authority-quarantined` recovery on backup restore and isolated consensus-store disaster recovery. |
| R27 | Phase 3 | With write forwarding enabled, revoke the caller's token mid-flight and confirm the primary's authority and lease fence rejects the commit; verify direct reads to a fenced former primary require fresh active serving authority. Isolate a caught-up follower past `max_contact_age` (`lagMs = 0`) under both default cases (`max_lag_seconds` unset at 15 s, and `max_lag_seconds = 60 s` at 60 s) and confirm `/$/health/replica` and `/$/ready/{ds}` drain it as `disconnected`. Confirm zero background embedding calls on followers while testing configured query-time text embedding queries separately. |
| R28 | Phase 3 | Render single-`StatefulSet` HA Helm install with persistent literal `cluster.id` into immutable `<release>-cluster-identity` and projected enrollment token audience (strictly separate from the pod's Kubernetes API `ServiceAccount` credential, refusing mismatching upgrade), boot three empty PVCs with pre-created `<release>-leader` Lease (`promotionPhase = "genesis"`, Most Recent named `GET` omitting `resourceVersion=0`, `PUT` UID + `metadata.resourceVersion`, `fieldSelector=metadata.name=<release>-leader`, zero runtime `leases/create` or pod writes), drop the first built-in CA genesis issuance reply before any peer quorum exists and restart `<release>-0` (verifying `genesisSlots` exact-CSR cached retry and different-CSR `409`), verify `StageGenesisClusterState` succeeds without an active holder or ordinary membership proof, rejects a wrong seed or mismatched `clusterStatePos = 0` payload, and keeps ordinary peer streams and client traffic closed until `genesis-ready` and activation, drop the `genesis -> genesis-ready` finalization CAS reply (selecting initial `clusterStateRoot`, `committedRoster` and `cohortBarrier`) and restart before first acquisition (confirming refusal to acquire while `"genesis"` and clean first activation against the committed initial root), stop the would-be holder before first activation and recover with the same genesis roster/CA (refusing insufficient initial voters), then crash after first post-activation dynamic issuance before reply. Exercise wrong audience, rogue controller with matching pod-name pattern (rejected by installed StatefulSet owner UID), recreated Pod with old token (rejected by live Pod UID), valid replacement, `PodDisruptionBudget` (`minAvailable: 2`) voluntary drain under cluster-wide `max_auth_staleness = 0` confirming `/$/ready/member` returns `200` on caught-up standbys while `/$/health/read` and `/$/health/replica` return `503`, evicted voter removal with delayed informer propagation and late success-cache insertion from an in-flight authentication on a second serving API server plus an already-authorized in-flight Lease `PUT` carrying the post-removal `metadata.resourceVersion` (verifying that Pod `404 NotFound` or `401`/`403` from one API server alone does not complete fencing while the second API server still caches or accepts the old credential, that fencing stays pending until every serving API server durably rejects new Lease writes under the old credential—covering both default non-forced Pod deletion and per-member RBAC revocation—and that any already-authorized in-flight Lease `PUT` based on the post-removal version either drains or loses its CAS precondition against a post-convergence Lease `metadata.resourceVersion` advance, while rejecting `--force --grace-period=0` as termination proof), stale `sparkles.io/role=primary` label refusal, and Kubernetes API outage. |

#### Acknowledged-write durability and prefix equivalence

Gate V1 runs in stage-appropriate scope: Phase 2a tests one dataset on `main` with
asynchronous writes, manual promotion, lineage checks and canonical dump/hash comparison;
Phase 2b adds persistent branches, multiple datasets, C25 and C26 typed writes and
filtered branch streams; Phase 3 adds automatic failover, crash receipts and cluster
reconfiguration. In Phase 3, V1 must test: concurrent same-`streamPos` writes across two
distinct families (verifying eight-field receipt disambiguation), both acknowledgement
targets (`A` and `B`), refusal of an outside holder and refusal of removing the incumbent
without prior switchover, racing `FreezeAndReconcile(E)` against a peer blocked in
`fsync` on both sides of the freeze, reconciling disjoint family receipts plus a dataset
`create` (verifying its initial empty cut survives immediate crash in both strict and
async modes), a dataset `delete` whose final data exists only on the failed holder while
its deletion tombstone committed on `authority_cohort` (verifying strict/degraded makes
the recoverable acknowledged terminal cut durable on `N + 1` data voters excluding any
unacknowledged uncertain tail before tombstone publication, while async activates cleanly
on the authority-quorum tombstone and reports any unshipped pre-delete tail as an
unavailable historical interval), an operator cohort reconfiguration drained against
in-flight acknowledgements committing roster and cohort barrier in one CAS followed
immediately by primary loss, and simultaneous second-node failure withholding promotion.
An independent checker verifies that every strict acknowledged write (including late
responses authorized before a pause) survives failover with zero lost commits, that any
lost async or degraded commit is surfaced via `409 commit-not-in-lineage`, and that
canonical dumps, commit catalogs, `nextBnode` counters, `controlSeq` positions,
`recordHash` chains and optional chained SHA-256 digests match identically across all
nodes for every `(datasetId, lineage, branchId, seq)`.

#### Lag bounds, backpressure and monotonic reads

Gate V2 exercises sustained write load across update-heavy transactions (adding
multi-branch edits and bulk loads crossing `bulk_threshold` once their prerequisites
ship). A follower must keep p99 `lagMs` under 1 second on matched local hardware and
apply 50,000 single-quad commits faster than the primary committed them. Pausing a
follower must confirm that primary history holds stay bounded by `--replication-hold-ttl`
and `--history-max-generations` without exhausting disk, that catching up across a
`410 history-gone` gap or bulk copy through `adopt_generation` never causes concurrent
readers to observe an error or a decreasing `Sparkles-Commit`, that `minCommit` queries
past `minCommitWait` fail cleanly with `503 commit-not-visible`, and that disconnecting a
caught-up follower past `max_contact_age` (tested both with `max_lag_seconds` unset at
15 s and with `max_lag_seconds = 60 s` at 60 s) drains `/$/health/replica` even while
`lagMs` reads zero.

#### Stale primary and stale promotion refusal

Gate V3 runs eight adversarial NixOS VM fault-injection scenarios in Phase 3 covering
fencing, clock skew, failover eligibility, consensus-store outage, activation crashes and
authority partitions.

| Fault | Injected scenario | Required invariant |
|---|---|---|
| F1 | Partition the primary from both the consensus store and replicas while clients submit writes and direct primary reads. | The primary stops admitting new writes and primary reads before `servingValidUntil` (≤ 7 s), returning `503 primary-fenced`, with admissions after expiry counted separately from late already-authorized packets. |
| F2 | Test first contender observation, contender restart resetting observation, delayed renewal winning and losing CAS, per-term `renewalSeq` activating-phase renewal during a catch-up > 10 s, early etcd/Consul session invalidation ignored, and primary `SIGSTOP` pauses before append, within `fsync`, before head publication, before final response check, and *after* each final publication or handoff check across strict, degraded and async modes. | Contenders wait 10 local seconds unchanged; activating renewal via per-term monotonic `renewalSeq` prevents preemption during long catch-up; expired checks refuse with `503 primary-fenced`; private work or already-authorized responses paused *after* final checks may finish late, with every strict `2xx` (including late responses) surviving on the successor and async/degraded loss surfaced via `409 commit-not-in-lineage`. |
| F3 | Test extreme permitted clock rates (`0.9` and `1.1`), backward and forward wall-clock jumps, host/VM suspend advancing `CLOCK_BOOTTIME` past `CLOCK_MONOTONIC`, separate same-epoch CASes (combined roster-and-cohort barrier, `clusterStateRoot` catalog/key/authority, decision, `pendingPlaintextDrain`) plus prepared-but-unselected DDL and lost catalog CAS reply with holder crash before peer notification, deleted/recreated object creation identity (Kubernetes `metadata.uid` + Most Recent linearizable `GET` omitting `resourceVersion=0`, etcd `create_revision`, Consul `CreateIndex` consistent read + `ModifyIndex` CAS), `clusterIncarnation` equality check plus local six-field ordered monotonic floor detection on observed rewind, and isolated consensus-store disaster recovery from an older snapshot. | `7 / 0.9 < 10 / 1.1` preserves separation; backward wall-clock jumps never break per-term `renewalSeq` version advancement; host suspend trips immediate self-fence; healthy-store successor recovers the exact committed `clusterStateRoot` and every committed CAS while discarding prepared-but-unselected DDL; recreated creation identity and isolated snapshot restore stay quarantined until re-provisioned with a fresh `clusterIncarnation`. |
| F4 | Partition the primary from replicas while keeping its consensus-store connection alive. | Strict synchronous writes time out without acknowledging while keeping local uncertain receipts inspectable, disconnected followers drain past `max_contact_age`, and reconnecting restores progress without split-brain. |
| F5 | Trigger failover while one replica is marked `nofailover`, one follows only a partial dataset or branch subset, one is an outside non-cohort node, and another lags past `failover_max_lag`. | All ineligible replicas refuse to acquire the lease rather than promoting stale or incomplete state. |
| F6 | Reject `failsafe_mode = true` at config validation; then drop a successful membership CAS reply, isolate the holder from the consensus store, restore store access to one peer first, restart peers and holder, and finally restore store quorum. | `failsafe_mode = true` is explicitly refused; during outage, service stops at `servingValidUntil`, restarted peers and holder boot fenced (`servingValidUntil = 0`), positive-staleness follower reads expire locally, and after quorum returns the cluster recovers the exact committed roster with a single successful reacquisition. |
| F7 | Restart a former primary with unshipped post-fork commits in strict and async modes; restart all survivors after all ordinary membership proofs expire; race freeze against receiver `fsync`; reconcile a dataset create and a dataset delete whose final data exists only on the failed holder while its tombstone committed on authority quorum (strict/degraded vs async); crash two *successive* contenders around the activation CAS and midway through installing two families; and submit DDL during planned switchover drain. | Strict former primary auto-reseeds only with verified `StrictPrefixProof` (async stops `diverged`); recovery succeeds using only backend authority and registered keys; strict/degraded delete preserves its recoverable acknowledged terminal cut on `N + 1` data voters while async activates the verified authority-quorum tombstone and reports any unshipped pre-delete tail as unavailable; successive contender crashes install the exact single selected `decisionDigest` and IDs idempotently; switchover drains writes and DDL cleanly. |
| F8 | Test direct reads on a `max_auth_staleness = 0` follower (and mixed-staleness `Sparkles-Max-Auth-Staleness: 0`, plus switching an open stream into zero mode); test primary per-chunk linearization across an uncertain authority CAS, paused `AuthorityProof` heartbeats while an authority CAS is in-flight or unresolved, and reopening after a pre-CAS local-only revocation failure; test `AuthorityProof` under extreme `1.1` leader / `0.9` follower clock rates (`0.9 / 1.1` scaling); delay an old `AuthorityProof` across an equal-epoch leader change; stall local apply; narrow grants during preparation; and permanently partition a positive-staleness follower with open streams while revoking a token and crashing the primary. | Zero-mode and zero-header followers emit zero protected data (`503`) and close prior streams; primary linearizes every result/chunk, emits no stale `AuthorityProof` heartbeats during an unresolved authority CAS, and reopens cleanly after pre-CAS local revocation failures; `0.9 / 1.1` scaling bounds follower freshness across extreme clock rates; equal-epoch leader change invalidates old proofs; stalled, delayed and permanently partitioned positive-mode followers fail closed and terminate streams locally within `max_auth_staleness + 1 s` without reconnecting; revocation survives failover. |

#### Bootstrap and continuous-archive integrity

Gate V4 injects corrupted piece `Content-Digest` values, truncated files, incompatible
`indexFormat`, `captureKind` and `minimumReader` headers, missing C25 `evidence-history`
or C26 `control.bin` dependencies, and mid-download crashes during primary captures,
family captures and F05 repository bootstraps. Every fault must leave no published dataset
and remove staging directories on reopen. In Phase 2b and Phase 3, V4 verifies F11 zero
plaintext staged before DEK unwrap, refusal on stale HPKE envelopes or denied KMS access
(and in Phase 3, operator-supplied or created immutable wrapping-key isolation keeping
old-key access active at a stale endpoint plus crash before/after rotation activation and
mid-drain `pendingPlaintextDrain` handover), and distinct derived `(fileKey, nonce)` pairs
via distinct 32-byte `SPKE` file salts and 16-byte append-session salts. In Phase 3, V4
also exercises R25: startup refusal on non-CAS F05 backends, post-data
`ControlOnly`/`SettingsUpdate` envelopes, crash with one unarchived strict write, stale
manifest upload racing successor owner-term takeover, async background fork checkpoint
under `Hold::ArchiveFork` (verifying F05 content-addressed chunk deduplication across
changed dataset IDs), a second promotion or compaction before the first fork upload
finishes (verifying `pendingArchiveForks` handover or explicit unavailable-interval
declaration), explicit fenced manifest rebind or fresh archive namespace after
`clusterIncarnation` reset, restore before and at the fork under both old and new IDs,
`degrade-gap` interior refusal and post-gap checkpoint recovery, `Hold::ArchiveBulk`
checkpoints, and active restore leases through concurrent F05 rotation and GC honoring
Object Lock or WORM boundaries.

#### Authorized read routing and authority freshness

Gate V5 covers R21 in Phase 2b and expands to R24, R26 and R27 in Phase 3. Historical
`at=` reads and C25 `claims/resolve` calls on followers must enforce current caller grants
alongside commit-pinned historical configuration under C29's bounded `Preparation` budget
without disclosing hidden graphs or triples. In Phase 3, V5 verifies primary-only
`max_auth_staleness = 0` and mixed-staleness `Sparkles-Max-Auth-Staleness: 0` enforcement
(zero protected output on direct followers, `503` on zero-mode follower read probes,
primary per-chunk linearization across uncertain authority CASes, paused `AuthorityProof`
heartbeats while an authority CAS is in-flight or unresolved, and clean reopening after
pre-CAS local-only revocation failures), bounded positive-staleness `AuthorityProof`
enforcement (`0.9 / 1.1` clock-rate scaling, invalidation on equal-epoch term change,
delayed proofs, mid-preparation grant narrowing, stalled local apply and local termination
of permanently partitioned streams within `max_auth_staleness + 1 s`), non-rollback
revocations across primary crash, wrong-digest refusal, all-caller `authority-quarantined`
backup and isolated consensus-store disaster recovery, and mid-flight forwarded write
fencing.

#### Multi-dataset, auxiliary index and paused-work safety

Gate V6 covers R19, R20, R22 (Phase 2b) and R23 (Phase 2b) across multiple replicated
datasets and persistent branches with full-text, vector, spatial, F08 embeddings, F13
table and graph views, F24 kept classification slots and C26 durable jobs active, and
adds R22 (Phase 3), R23 (Phase 3), R27 and R28 in Phase 3. Followers must report
`degraded` under C01 while rebuilding auxiliary indexes after bootstrap and
honour `require_aux_indexes_ready` without blocking base SPARQL reads under its default.
Followers must make zero background or write-path embedding calls while configured
query-time text embedding queries are exercised separately as read-only requests.
Followers must execute zero C26 job claims or outbox deliveries, F24 kept classification
slots must invalidate cleanly on replicated ontology edits, and promoting a follower must
install a new C26 boot epoch rejecting all prior primary worker lease tokens while
keeping restored external deliveries `awaiting-decision`. In Phase 3, V6 additionally
verifies Phase 3 strict-receipt-gated default C26 dispatch (holding configured
`sync_mode = "degraded"` across healthy quorum, fallback pause enqueuing a named outage
event UUID, and strict-receipt prefix requalification auto-resuming that exact UUID, plus
opted-in pure async `delivery_allow_async = true` admitting one single attempt without
quorum receipts and Phase 2b static-primary single-attempt admission), pre-admission vs
post-admission dispatcher pause outcomes and identical event UUID reuse on explicitly
permitted retries, immutable-key KMS and HPKE rotation isolation with paused
membership-proof renewals across removal CASes and persisted
`pendingPlaintextDrain.durationMs` handover across config changes, and Kubernetes
Lease-backed `genesisSlots`, `StageGenesisClusterState` staging and `genesis-ready`
finalization (including pre-quorum `<release>-0` restart and dropped finalization CAS
reply), literal install UUID upgrades, `/$/ready/member` PDB health under zero staleness,
multi-API-server control-plane revocation convergence (including late success-cache
insertion from an in-flight authentication) plus post-convergence Lease CAS-precondition
fencing or verified drain for pending post-removal Lease writes, live Pod owner-UID enrollment verification, stale pod-label
fencing and API-server outage behavior.

#### Recovery targets and primary write-path reporting

Gate V7 starts in Phase 2a with the primary async commit-path benchmark and
instruction-count check (confirming asynchronous replication adds no synchronous I/O to
primary commits and the query path meets the repository's standard performance regression
rules) and expands in Phase 3 to require a structured RPO and RTO report alongside every
fault-injection run's VM receipts across strict synchronous, degraded synchronous and
asynchronous modes.

* Every Phase 3 automatic recovery requires a healthy consensus backend, eligible holder,
  `M_auth - N_auth` frozen old authority voters, exact committed `clusterStateRoot`
  (control, catalog, key version and authority state), and `N_auth + 1` durable copies of
  the selected activation decision and its referenced baseline before the activation CAS.
  Strict mode additionally requires `M - N` frozen old data voters, `N + 1` durable copies
  of the selected data cuts, and `N` live remote receipts for the first acknowledged
  write. Degraded mode (`N` configured) retains that recovery quorum and baseline for
  previously quorum-backed receipts, allowing the first data write to time out into
  labeled `degraded` success. Asynchronous mode scopes its `N_auth + 1` pre-activation
  baseline strictly to cluster-state, authority, catalog, `PromotionDecision` and initial
  empty dataset cuts—verifying and pinning the candidate's selected user-data cuts locally
  (so a lagging or mid-bootstrap second survivor does not stall async failover) while
  keeping subsequent data writes local-`fsync` only. V7 explicitly tests both an initial
  async promotion with a lagging authority voter (verifying conditional RTO) and a second
  primary loss before the survivor pulls post-fork user data (verifying safe refusal with
  no RTO sample when referenced predecessor cuts are missing). Any mode with missing
  referenced state, unresolved divergence or unmet required quorums withholds promotion
  cleanly and has no RTO sample.
* Strict synchronous failover must report RPO = 0; asynchronous and degraded failover
  must report the measured unshipped gap at failure (or `unknown` if the lost primary head
  cannot be inspected).
* Automatic failover RTO is measured from fault injection to the first appropriately
  labeled HTTP `2xx` write on the new primary (including detection, baseline replication,
  activation and response). On a healthy benchmark fixture with bounded backend and
  transfer latency (and degraded timeout fitting the budget), the pass rule is **≤ 20
  seconds** when missing prefix catch-up is ≤ 1 second (faster recoveries pass), or
  **`20 s + measuredCatchUpTime`** when catch-up exceeds 1 second (with per-term
  `renewalSeq` activating renewals preventing preemption during catch-up > 10 s);
  exceeding a qualifying target fails the gate.
* Planned switchover drains data writes and DDL, confirms the full target cut, and has a
  pass rule of **≤ 5 seconds** measured from write-admission closure on the old primary to
  the first successful write on the new primary.

### 13.9 The ordered family stream

Phase 2b-0 gives every durable event of a family one order. This section specifies that
order, the records that carry it and the decisions that later phases build on. The
[Outcome](#outcome-of-phase-2b-0) says which parts exist.

#### One sequence over distributed records

Main and each branch keep their own log, writer and group commit, so independent members
synchronize at the same time. The family's sequencer gives a sealed batch consecutive
stream positions just before the batch is written, and it chains the batch's record hashes
from the last allocated hash. The stamped transaction in the member's log is the durable
allocation of its position. An ordinary commit therefore needs no second synchronous write
and no counter on disk.

A position is visible only when every position before it is durable and visible. A member
that finishes its sync first waits for the earlier range, outside every lock that the
earlier publisher needs. A capture, a stream, a callback, a read snapshot and a success
response all stop at the visible prefix. A failure after the allocation stops the family's
order at the failed range until the dataset is opened again. Earlier ranges still finish,
and the process never uses the failed positions again.

A writer that keeps its locks from the append to the publication takes an exclusive turn
before those locks. It backs out when another range is in flight, and a write that must not
wait reports a busy writer.

Settings, lifecycle, control and term events have no member log. Each is one frame of
`family.log`, appended and synchronized before its effect is applied. A bulk commit has no
log either, and its generation's `commit.json` carries its position and hash. No position
is ever committed by two independent writes.

#### Recovery of the order

An open merges the stamped transactions and the journal by position after the last pinned
checkpoint. Each record must pass the checks of a follower at that position, so a term start
that does not advance the term is refused here as well. The open keeps the longest prefix
without a hole, removes the rest of each file and synchronizes the removals before it
allocates a new position.

Only bytes that no sync covered can disappear in a crash. A hole is therefore legitimate
only when no evidence shows that its position was durable. A published catalog entry, an
applied cut, a selected base and a record written after a completed fence are such
evidence. A hole at or below a proven position, two records at one position before or after
the hole, and a record that does not follow its parent are corruption, and the open refuses
them without a repair. The merge can be cancelled. It works on one cut in place, and it
admits the memory of that cut and of each event's identities before it takes it.

#### Format 2 records

A format 2 record hash is `SHA256("sparkles-replication-record-v2\0" || u32(2) || streamId ||
datasetId || lineage || streamPos || parentRecordHash || clusterIncarnation ||
fencingEpoch || tag || payloadDigest)`. Integers are little-endian and UUIDs are their 16
raw bytes. `payloadDigest` is the SHA-256 of the event's canonical payload, whose byte
strings and lists carry `u64` lengths, whose maps are sorted by key, and whose booleans and
option markers are one byte that is 0 or 1. A payload is at most 32 MiB, because its
hexadecimal form is one term of the wire and a patch reader accepts terms of up to 64 MiB. A
list has at most 1,048,576 entries. The writer and the reader both enforce the limits. The
payload covers no generation number, local
identifier, transfer mode or JSON serialization order.

| Tag | Event | Payload |
|---|---|---|
| 1 | `data-commit` | The branch, the parent sequence, the format 1 commit metadata in its order, the default-graph flag, the optional merge source, blank-node map, configuration reference and control payload, and the digest of the net changes. |
| 2 | `settings-update` | The previous and new tags, the exact bytes or deletion of each changed file, the changed prefixes, and the optional managed and evidence references. |
| 3 | `branch-lifecycle` | The branch, ordinal, name, operation, fork, upstream and complete logical policy. |
| 4 | `control-only` | The control sequence, the commit it follows, and the control frame. |
| 5 | `term-start` | The previous dataset, the fork position and hash, the decision digest, and the new identity map with its digest. |

The configuration reference is a kind byte and a digest, and the record hash covers both.
A follower therefore verifies how to interpret the data as well as the data. Kind 0 names a
generation of the configuration history. Another commit-bound meaning takes another kind in
the same slot, and a reader refuses a kind that it does not know.

The digest of the net changes is required in every data commit, bulk commits included, so
the chain has no hole at a bulk commit. A record without quads cannot prove its digest, so a
follower that copies a bulk commit computes the digest from the copy before it installs it.
The digest covers every quad that the commit inserts or
deletes, whatever wrote it. The inferred quads of a `reason` commit are covered while
inference is stored in a graph of the dataset. Derived facts stored outside the commit's
quads, such as [F16](F16-materialization-at-scale.md)'s derived layer, are not covered.
Moving inference out of the graph changes the content of later commits and no earlier hash.
A later format that binds derived facts to a commit uses an explicit reference.

`streamId` never changes. `datasetId` and `branchId` are the public IDs at the record's
position. `lineage` is the digest of the public identity map, which holds the predecessor
map's digest and each member's ordinal, ID and former IDs with their fork bounds. The first
map holds main alone and has the zero predecessor. A record without a term has epoch zero
and the nil incarnation, and a record with a term has neither.

The wire form is an RDF Patch, text or binary. Its headers are `replicationFormat`,
`streamId`, `datasetId`, `lineage`, `streamPos`, `parentRecordHash`, `clusterIncarnation`,
`fencingEpoch`, `recordHash`, `variant` and `payload`, the canonical payload in lowercase
hexadecimal. Each appears exactly once. A data commit frames its net changes in `TX` and
`TC`. A bulk commit that the follower copies has the header `transfer` with the value `copy`
and ends with `Z`, and so do the other events without that header. Both transfers of a bulk
commit are the same record. A reader refuses unknown headers, variants, formats, payload
bytes and spellings, and it validates a whole page before it applies any part of it.

A record's position is the applied position plus one, its commit sequence is its parent's
plus one, and its parent hash, lineage and term match the applied cut. Only `term-start`
changes the lineage or the term. It takes the position after the fork, and on a stream with
a term it must advance the epoch within the same incarnation. Its identity map must equal
the previous map with the fork added, so it cannot rewrite an earlier identity. A manual
promotion uses a decision digest over the stream, the previous dataset, the fork and the new
lineage, and every reader verifies it. The authority that selects a fenced term proves that
term's decision.

A cut encodes the record header with its own hash in the parent's place, followed by the
last term position, the anchor kind, each member's head, the control sequence, the settings
tag and the evidence of the last term.

#### Files

| File | Version | Content |
|---|---|---|
| `dataset.json` | Reader 22 | An ordered root also has the marker `familyOrdering: 1`, because a reader level alone enables nothing. |
| `wal.log` | 4 | A version 3 transaction with two more records before the commit record. The first has tag 6, `streamPos`, `fencingEpoch` and `clusterIncarnation`. The second has tag 7 and the record hash. Commit flag `0x10` keeps the default-graph hint, and flags `0x60` hold the kind of the configuration reference. Tags 8 and 9 are reserved for a signature and a derived-tier reference and must be absent. The two records add 66 bytes to each transaction. |
| `family.log` | 1 | A 32-byte header with the magic `89 53 50 4b 46 41 4d 0a`, the version, the stream ID and a checksum. Each frame is a `u32` body length, a frame version, a kind, a payload and a CRC-32 over all of them. The first frame is a checkpoint and the others are format 2 events. A checkpoint's body is at most 64 MiB, and an event's frame is at most 32 MiB and 183 bytes. |
| `gen-*/commit.json` | 3 | The family base: the stream, the originating IDs, the lineage, the position and hash, the anchor kind and the last term. |
| `replication.json` | 3 | The ordered cursor and lineage beside the existing role, holds and intents. |

An append to `family.log` is synchronized before the next one starts, so only its last frame
can be torn. A damaged frame before a complete one is corruption. So is a damaged frame when
it and the bytes after it are longer than the largest event frame, because no single append
leaves such a tail. An installation replaces the file atomically, so a damaged checkpoint is
corruption as well. The file is at most 1 GiB, which the writer enforces when it installs the
file and when it appends. A data commit is never journaled, and recovery refuses one among
the journal's events before it checks any event. A reader holds one frame at a
time and decodes it in place. It admits every allocation against its memory limit before it
makes it, and it can be cancelled.

Ordering is enabled by an explicit operation on a quiescent primary, and it cannot be
undone. A legacy chain must be verified up to its head first, and its last hash becomes the
parent of the first format 2 record. An unverifiable chain is refused.

#### Stable storage identities

`branches.json` format 10 gives main and each live, retired and deleted member a `storageId`
that never changes, the current public `id`, and an ordered `lineage` of former IDs with
their last sequence and stream position. Storage IDs key directories, physical links, holds,
merge-log sources and merge frontiers. Public IDs in commit references translate through the
member map within their fork bounds. A legacy member's storage ID is its original UUID.

A promotion stages one complete map with fresh public IDs before it computes the decision
digest, and every retry uses that map. An ID derived from the digest would be circular. One
synchronized replacement of the table is the point of visibility. Branch directories are
never renamed. The acceptance test compares a merge, a promotion and a second merge with an
unpromoted control.

#### Terms and stale suffixes

A node that raises its fencing floor closes admission first. It then drains or rejects the
work in flight across its families in a stable order, pins one cut for each, persists the
floor with its watermarks and returns the cuts. A floor that is persisted before the
admission closes would let an admitted append of the old term pass it.

A returning node walks the committed decisions in order and clips its stream at the first
fork that it has not installed. Clipping only at the newest fork can restore records that an
earlier decision excluded. Lengths compare only between extensions of the selected chain. A
term start alone does not prove that its decision was selected, so a stream without the
decision's proof is refused. Removing a suffix needs a proof that the suffix was excluded
and a rewind of everything that depends on it, and otherwise the node seeds again. This
rewind is never part of crash recovery.

The choice of an asynchronous successor prefers the furthest reachable cut that is verified
and comparable within the activation budget, and it records the peers that it could not
read.

#### Visibility under strict acknowledgement

Strict mode has separate durable, visible and quorum positions. The public cut never passes
the last contiguous position that the local disk and `N` matching receipts of one cohort,
term and lineage cover. Every read, feed, capture, archive, external effect and success
response stops at that cut. The first timeout answers `504` with the uncertain position and
hash, and new writes answer `503 replication-sync-stalled` until the whole tail is covered.
A restart does not advance the public cut.

#### Placement of files

`crates/sparkles-core/src/replication/registry.rs` gives each registered file one placement:
the stream, the followed settings, the inherited settings, an unreplicated definition,
cluster state, node-local state, derived state, a secret, or no part of a dataset. A test
fails for a registered file without a placement, and another keeps the settings endpoint's
allowlist equal to the followed files.

The settings endpoint sends a followed setting again after every change. An inherited
setting reaches a replica only with the capture or backup that it starts from, and later
changes on the primary do not reach it until it is seeded again. The Cypher and GraphQL
settings, the index settings and the managed-graph registry with its owners' files are
inherited, the graphs that `view-graphs.json` reserves for views among them. A test keeps
the inherited settings equal to what a capture carries beyond the followed ones.

The validation record is node-local, because a replica validates nothing. A capture leaves
it out, while backups keep it. A replica removes it from the staged directory when it starts
from a backup or from the capture of an older primary that sends it.

#### Outcome of Phase 2b-0

The format 2 codec, the page validation, the family sequencer, the `family.log` reader and
writer, the version 4 transaction codec, the order's recovery and the file placements exist
as library parts with tests. An exhaustive model covers two members and one journal event, and
then three members, through every schedule and crash. A simulation runs 32 seeds over three real stores that
exchange format 1 records and mirrors them as format 2 records.

No store selects the ordered formats. This release refuses reader 22 and `wal.log` version 4
before it changes a file, the lock file included. It refuses version 0 in a `wal.log`
header or a generation's `commit.json`, and a `wal.log` without a header, in the same way.
The `main` ordered-family integration subset, connecting the store's commit, recovery,
compaction, capture, adoption, enabling operation, HTTP format 2 stream/captures and
record-hash retention beyond the 4,096-entry cache, is assigned to `0.2.0` as the explicit
prerequisite to [F30](F30-lease-based-automatic-failover/README.md) (item 1821), while
broader branch-family and Phase 2b/3 integration stays in Wave G under
[item 66](../ROADMAP-DETAILS.md#tier-6-later-operational-completion).

Format 1 is stricter than before. A replica refuses a data or bulk record whose position is
not the applied position plus one, and a record that names another branch than main.

### 13.10 Scoped 0.2.0 automatic failover profile amendment (F30)

[F30](F30-lease-based-automatic-failover/SPEC.md) (roadmap item 1821) is adopted as a
scoped `0.2.0` failover profile of [§13](#13-replication-and-high-availability-design)
over a single persistent dataset's `main` branch. Adopting this profile amends §13 solely
within the opt-in `[ha]` deployment profile defined by F30 without altering or completing
full F10 Phase 3:

- **Two-node minimum topology:** permits a two-node Sparkles deployment paired with an
  independent external lease service alongside the recommended three-node topology, with
  no F10 three-node write-availability claim for a two-node strict pair.
- **Immutable pinned configuration:** replaces Phase 3's mutable replicated cluster
  authority state with an immutable manifest pinned independently on each member; online
  roster, policy or authorization changes remain outside F30 and still require F10
  Phase 3's authority quorum and revocation rules.
- **Conditional object-storage lease backends:** admits qualified linearizable
  compare-and-swap object-storage backends (S3 in Phase 1, with GCS and Azure adapter
  contracts) alongside Kubernetes `coordination.k8s.io/v1` Leases through F30's
  `LeaseBackend` contract, keeping embedded Raft and external `etcd` compatibility open
  for `0.3.0+`.
- **Per-group commit decisions:** requires an exact-version lease CAS per sealed commit
  group to hard-fence the logical history of the active term.
- **Bounded asynchronous loss mode:** adds an opt-in bounded asynchronous failover mode
  (`ha.max_loss_commits` in 1 through 128) alongside strict zero-RPO semi-synchronous
  receipts (`--replication-sync=1` / `quorum`), explicitly refusing any zero-RPO claim
  for asynchronous or manual replication.

The `main` ordered-family integration subset of [§13.9](#139-the-ordered-family-stream)
(sequencer, recovery, compaction, capture, adoption, HTTP format 2 stream and
record-hash retention beyond the 4,096-entry cache) is assigned to `0.2.0` as the
explicit prerequisite to F30 Phase 1. Full F10 Phases 2b and 3, including branch-family
replication, encrypted captures, continuous archiving, mutable replicated cluster
authority, cluster-wide multi-dataset leadership and general quorum/failover, remain in
Wave G under [item 66](../ROADMAP-DETAILS.md#tier-6-later-operational-completion).

## Provenance

This record preserves design sources, licensing and adoption decisions at the
stages recorded below. Delivery statements in the record are historical. Current
capabilities and remaining work are described by the spec status and Outcome.

- **Spec:** [`F10-replication.md`](F10-replication.md), written on 2026-10-02
  independently from:
  - the Sparkles code and the [CI](CI-commit-identity.md),
    [F06](F06-snapshots-and-point-in-time.md), [C13](C13-automatic-compaction.md),
    [F05](F05-snapshot-repositories/README.md), [C09](C09-dataset-access-control.md) and
    [C12](C12-graph-access-control.md) specs;
  - Apache Jena's `jena-rdfpatch`, `jena-cmds` (`rdfpatch`) and Fuseki (`PatchApply`,
    `FusekiConfig`, `OperationRegistry`) sources and `GraphView` (Apache-2.0), read for
    behaviour. No code was copied;
  - the RDF Patch documentation of Apache Jena and the RDF Delta documentation (patch
    logs, `id` and `prev`), fetched;
  - the PostgreSQL documentation of log-shipping standby servers and hot standby, the
    LiteFS documentation and Oxigraph 0.3's `Store` documentation, fetched for
    behaviour;
  - Litestream's design, the Raft paper and the etcd documentation, PostgreSQL timelines
    and RFCs 9110, 9530, 9651 and 6648, cited from general knowledge.
- **Replication and HA design refresh (§13, item 280):** Completed from the Sparkles
  specifications ([C01](C01-observability-and-budgets.md),
  [C09](C09-dataset-access-control.md), [C12](C12-graph-access-control.md),
  [C12b](C12b-triple-access-control.md), [C25](C25-evidence-and-assessments.md),
  [C26](C26-durable-jobs-and-delivery.md), [C29](C29-bounded-view-preparation/README.md),
  [F03](F03-full-text-search/README.md), [F04](F04-vector-search.md),
  [F05](F05-snapshot-repositories/README.md), [F06](F06-snapshots-and-point-in-time.md),
  [F08](F08-embeddings-on-write.md), [F09](F09-branches-and-merges.md),
  [F11](F11-encryption-at-rest.md), [F13](F13-incremental-views-and-provenance.md),
  [F14](F14-graph-algorithms.md), [F16](F16-materialization-at-scale.md),
  [F17](F17-query-time-reasoning.md), [F19](F19-mappings-and-virtual-graphs/README.md),
  [F24](F24-owl-classification/README.md), [G01](G01-geosparql/README.md) and
  [X12](X12-release-engineering.md)) and published protocol standards (RFC 9180 HPKE,
  RFC 9266 TLS channel bindings and exporter values, PostgreSQL synchronous quorum
  semantics, Kubernetes `coordination.k8s.io/v1` Lease and `TokenReview` APIs, etcd
  linearizable transactions and Consul consistent KV CAS). No external code was copied.
- **Implementation:** Phase 1 from the spec plus Sparkles code only (2026-10-02), with no
  new dependency. The patch reader was written from the row grammar and the RDF Thrift
  schema (`BinaryRDF.thrift`), not from Jena's reader. The tests port the patches of
  `jena-rdfpatch`'s `TestPatchIO_Text`, `AbstractTestPatchIO` and
  `testing/files/syntax-1.rdfp` (Apache-2.0), and the fixtures in
  `crates/sparkles-core/tests/patch` were written by Jena 6.2.0's patch writers. Phases 2 and 3
  are deferred.
- **Rejected** (spec §10):
  - physical replication of WAL bytes and generation files;
  - the public change feed as the replication protocol;
  - shipping SPARQL Update text;
  - push from the primary;
  - followers that read the primary's files;
  - consensus (Raft) in Phases 1 and 2;
  - keeping the dataset id on promotion;
  - replicating every compaction as a generation copy;
  - applying bulk commits from their changes by default;
  - redirecting writes from a replica to the primary;
  - Jena's blank-node labels as identities;
  - one commit per `TX … TC` block as the default.

## Outcome

Authoring clients can opt into `expect=urn:uuid:UUID#commit:N` on patch requests.
It checks the resolved source UUID and head under the writer lock, for previews and
commits, and refuses either mismatch with 412. This preserves the default replication
contract that ignores a foreign body `prev`, while preventing an authoring draft from
writing into a replacement dataset or branch with the same name and commit number.


**Phase 2a implementation** delivers single-dataset asynchronous read replicas on `main`.
The two-node NixOS VM acceptance test (R17) and the quiet Intel write-path benchmark and
instruction-count measurement (R18 and V7) remain open before Phase 2a release sign-off,
and Phases 2b and 3 remain open under roadmap item 66.

* **Core engine and versioned formats (`sparkles-core`, `sparkles`).** Durable dataset
  roles (`Primary`, `Replica`, `Demoted`) persist in format-1 `replication.json`, and
  unknown format versions are refused before any disk mutation. Engine mutation paths fence
  writes on replicas and demoted datasets with `Error::ReadReplica` and `Error::Demoted`.
  Versioned format-1 `replication-record` envelopes carry an unconditional canonical SHA-256
  `recordHash` chain across text and binary RDF Patch streams, with strict wire grammar
  enforcement and deterministic per-commit `next_bnode` and bulk hashing. Batched
  `Store::apply_replicated_envelopes` persists a crash-recovery `pending_batch` before
  annotations and WAL commit, preserves primary commit numbers, timestamps, kinds, flags,
  blank-node identities, annotations and optional F06 digests, and detects divergence with
  `Error::Diverged`. Online `Store::adopt_generation_with_cut` fsyncs staged files, persists
  a `pending_adoption` cut intent, and preserves staged catalog flags across bulk commits
  and history gaps without reducing visible commit numbers. Crash-safe `Store::promote` and
  `Store::adopt_lineage` record durable intents in `replication.json` before rewriting
  identity files and updating `dataset.json` lineage. Bounded `Hold::Replica` and
  `Hold::Capture` leases restore on open before history garbage collection runs.
* **Server endpoints, follower runtime, authentication and operations (`sparkles-server`,
  `nix/module.nix`, `docs/openapi.json`).** Primary endpoints cover `GET /$/replication/{ds}`,
  long-poll streaming `GET /$/replication/{ds}/commits` with `409 lineage-mismatch` and
  `410 history-gone`, bounded `POST/GET/DELETE /$/replication/{ds}/captures` with RFC 9530
  `Content-Digest` piece streaming, and `GET /$/replication/{ds}/settings` for followed
  settings on `main`. The follower runtime bootstraps from verified primary captures or
  identity-verified F05 backups, follows promoted lineages, reloads live followed settings
  (prefixes, stored queries, reasoning and validation), tracks lag and primary contact age
  on `CLOCK_BOOTTIME` alone, and exposes admin routes for `promote` (returning
  `forkedFrom: { id, seq }`), `demote`, `follow`, `pause`, `resume` and `reseed`. Dataset
  read routes accept `minCommit`, `Sparkles-Min-Commit` and replica `at=commit:N` waits with
  lineage verification and `Sparkles-Head` on `503 commit-not-visible`. Replication data
  routes enforce whole-dataset C12 `replication` grants or static mutual TLS peer allowlists
  even when no general auth policy is configured, reject anonymous grants, and reload inline
  and file peer rosters on `SIGHUP`. All 15 replication and `/$/health/primary|replica|read`
  routes are published in OpenAPI alongside Prometheus `sparkles_replication_*` metrics,
  read-only offline `sparkles replication status --loc`, duration-parsed TTL and catch-up
  flags, and `services.sparkles.replication` NixOS options.
* **Remaining verification and later phases.** Completing R17 two-node NixOS VM acceptance
  and R18 / V7 quiet Intel benchmark verification closes Phase 2a release validation. Branch
  and multi-dataset family replication, managed metadata and paused C26 durable job
  replication, F11 encrypted-capture re-encryption, built-in CA join tokens, continuous
  archiving to backup repositories, replicated cluster authority state, strict synchronous
  quorum acknowledgement, dual-fenced lease failover, write forwarding and Kubernetes HA
  remain open in Phases 2b and 3.

**Phase 1 (historical record, 2026-10-02)** delivered RDF Patch application for Jena and
Fuseki compatibility; Phases 2 and 3 were originally deferred at that milestone before
Phase 2a implementation above began. The Phase 1 work landed in six commits after the spec.
`44dc19e` added the reader, `e0366f4` the engine's apply path and the commit kind, `8121894`
the endpoint, `7d170ba` the commands, `d7f135c` the Python method, and `496ca00` the
documentation, the UI's commit kind and the Jena client checks.

* **Reader.** `sparkles::patch` gained `PatchReader`, `PatchRow`, `PatchError` and
  `binary_for_path`, in `patch/read.rs` and `patch/thrift.rs`. The text reader has its own
  streaming tokenizer for the row grammar of Jena's `RDFPatchReaderText`. It reads IRIs,
  `_:label` and `<_:label>` blank nodes, literals in single, double and long quotes with
  language tags, base directions and datatypes, Turtle numbers, `true` and `false`, triple
  terms, comments and `TB`. It reports line and column. The binary reader decodes
  `RDF_Patch_Row` structs in the Thrift compact protocol, skips unknown fields by their
  wire type, reads strings in pieces so that a length the body cannot hold fails at its
  end, and bounds nesting. It accepts the value forms `valInteger`, `valDouble` and
  `valDecimal`. Prefixed names and variables are term errors. `PatchWriter` gained
  `header_term`, `prefix`, `row` and `flush`, so every row the reader returns writes back
  in either form.
* **Engine.** `Store::apply_patch` and `Dataset::apply_patch` are in
  `store/patch_apply.rs`, apart from the WAL code. The patch runs in one `WriteTxn` of the
  new `CommitKind::Patch`, code 12, so write-time validation, quotas, free-disk checks,
  graph-limited writes, protections of triples, dry runs, cancellation and deadlines apply
  as they do to any write. `Error::Patch` carries the kind (`Syntax`, `Term` or
  `PrevMismatch`), the row, the line and column or the byte offset, and for a mismatch the
  commit IRI, the expected commit and the head. `WriteTxn::lookup_key` finds a term
  without adding it, so a `D` row of unknown terms adds nothing to the vocabulary.
* **Server.** `http/patch.rs` serves `POST` and `PATCH /{ds}/patch` and the dispatch of a
  `POST /{ds}` by its content type. The endpoint name `patch` joined C12's list, the
  access log and metrics gained the operation `patch`, Fuseki's metric names gained the
  `patch` endpoint, dataset descriptions list the `patch` service at the dataset URL and
  `patch`, and the assembler accepts `fuseki:patch`. The route counts as an update for the
  rate limiter. CORS allows `PATCH`. The OpenAPI description has `patchPost` and `patch`
  and the `PatchResult` schema.
* **Commands and Python.** `sparkles patch` applies files to `--loc` or sends them to
  `--server`, one commit per file. `sparkles rdfpatch` prints rows and Jena's counts.
  `Dataset.apply_patch(data, binary=False, *, message=None)` returns a `PatchStats`.

**Deviations from the design.**

- The command is `sparkles rdfpatch`, since the file tools of G05 are flattened into the
  top-level commands. It also takes `--format` for the input and `--binary-out`.
- The CORS layer answers `OPTIONS` on every route, so `OPTIONS /{ds}/patch` lists the
  CORS methods, `PATCH` among them, and not Fuseki's `Allow`. The `405` answers to the
  other methods carry `Allow: OPTIONS,POST,PATCH`.
- `prev` in the headers at the start of the patch becomes the write's precondition, which
  is checked under the writer lock and reported by a dry run. A `prev` after the first
  other row is checked against the head when it is read. The blank-node rule is decided by
  the leading headers alone. A lineage is only the dataset's own id, because the lineages
  of §4.7 belong to Phase 2.
- Prefix rows are checked as `PUT /{ds}/prefixes` checks a prefix before the data
  commits, including whether the map would pass `--max-prefixes`, and are applied once it
  has committed. A new prefix that another request's change has left no room for in
  between is skipped with a warning instead of failing a committed patch.
- A patch of `A` rows alone, with at least `bulk_threshold` rows, takes the bulk path and
  rebuilds the index. Its `inserted` is then the commit's net count.
- `If-Match` is not read on patch requests. `prev` is the patch's own precondition.
- `PatchOutcome` also has `inserted` and `deleted`, which the response needs. The rows of
  `PatchRow::PrefixSet` and `PrefixRemove` drop a graph term, as the design's signature
  has them.
- Python maps syntax errors to `RdfSyntaxError`, term errors to `InvalidInputError` and a
  `prev` mismatch to `ConflictError`, and `apply_patch` takes `message`.

**Tests at landing.**

- `patch/tests_read.rs` ports the patches of Jena's `TestPatchIO_Text`,
  `AbstractTestPatchIO` and `testing/files/syntax-1.rdfp` (Apache-2.0), round-trips every
  row kind through the writer in both forms, and checks syntax and term errors with their
  positions and the binary decoder's bounds. `tests/patch/` holds a patch that Jena 6.2's
  text and binary writers wrote, with the program that wrote it, and both forms read to
  the same rows.
- `tests/patch.rs` covers P1 to P9, P11 and P14 on the engine: P7 applies the diff of a
  history with blank nodes, named graphs, triple terms and directional literals to an
  empty dataset in both forms and compares canonical dumps. It also covers the bulk path
  and crash safety. A patch commit replays with its kind and blank-node counter after a
  restart, and a torn tail of one is dropped, after which the next commit takes its
  number.
- `http/patch_tests.rs` covers P1, P2, P4, P5, P6, P9 to P12 and P14 over HTTP, with
  a SHACL guard that rejects a patch. `router_tests::auth::graphs` covers P13: a write
  outside the caller's graphs, prefix rows from a limited caller, a reader, a grant limited
  to `update`, and the dispatch on `/{ds}`. `tests/cli_patch.rs` covers P15, the binary
  form, several files, messages, errors, and `--server`. The Python suite applies text and
  binary patches.
- `mise run test:jena-clients` writes a patch with Jena's `RDFChangesCollector`, sends it
  through Jena's text and binary writers to `/{ds}/patch` and `/{ds}`, and compares the
  datasets with the one `RDFPatchOps.applyChange` makes. All 144 checks pass.
- Crate and server tests, Clippy over all targets, `mise run lint:features`, the Python
  and UI suites, the W3C suites (SPARQL 1.0 482/482, 1.1 query 328/328, 1.1 update
  157/157, 1.2 269/269) and `mise run ci` pass. Two tests unrelated to patches timed out
  once on a machine with a load average above 60 and passed when run again.

**Not built in Phase 1.** Phases 2 and 3 were left out of Phase 1; Phase 2a single-dataset
asynchronous read replicas were later added above while Phases 2b and 3 remain open.
Open questions 3 (a commit per transaction), 4 (idempotent patches by `H id`), 13 (a
parameter for the blank-node rule) and 14 (refusing graph terms on prefix rows) keep the
designed defaults.

### Roadmap follow-ups (2026-10-12)

**Read replicas, preserved primary commit ids, bootstrap and promotion, failover,
synchronous replication, and rotation of a patch log or continuous archive** (item 66,
Tier 6, [ROADMAP](../ROADMAP.md)). Sections [§2.3 to §4.8](#23-replication-endpoints-on-the-primary-phase-2)
and the finalized design in [§13](#13-replication-and-high-availability-design) hold the
contract, and [§13.8](#138-verification-and-failure-injection-gates) defines the mandatory
verification and fault-injection gates. Section 13 supersedes the earlier Phase 2 and
Phase 3 summary below where they differ, notably making `sync_mode = "strict"` the default
whenever `--sync-replicas` is enabled, keeping the external consensus store as the sole
source of leadership and rejecting `failsafe_mode = true` in initial Phase 3 (deferring
opt-in writes during lease-store outage to a separate future design item), routing
`max_auth_staleness = 0` reads exclusively to the active primary (with mixed-staleness
routing on positive-staleness clusters), supporting both pre-provisioned initial voters
and Lease-backed `genesis` registration for Phase 3 genesis, placing cluster authority
and catalog state in a dedicated replicated system dataset under `authority_cohort`, and
splitting delivery into Phases 2a, 2b and 3 ([§13.7](#137-revised-phasing-and-effort-estimate)).

* **What was missing after Phase 1 (historical note).** Before Phase 2a landed above, only
  Phase 1 existed and `Store::apply_patch` (`store/patch_apply.rs`) committed patches as
  local `Patch` commits. Continuous archiving to F05 repositories, branch and multi-dataset
  family replication, synchronous quorum replication and lease-based failover remain open in
  Phases 2b and 3.
* **Preserved commit ids.** `apply_replicated` is a separate engine entry point from
  `apply_patch`: it takes the commit's `H id`, `H prev`, timestamp, kind, counts and
  `nextBnode` from the stream (§2.3.1), checks that `prev` is the local head, and writes
  the WAL commit record with the primary's sequence number instead of allocating one.
  It never runs write-time validation, quotas or protections, which the primary
  already applied. The local `apply_patch` stays as it is for clients.
* **Order.**
  1. Phase 2 as §8 lists it: the commit stream, captures, bootstrap from a capture or
     a backup, `minCommit`, status and readiness, manual promotion. Promotion writes a
     new lineage (§4.7) so a demoted primary that comes back cannot be followed by
     mistake.
  2. **A patch log or continuous archive** (§8 Phase 3's continuous archiving). The
     primary appends each commit's patch, as the stream renders it, to segment files in
     an F05 repository: `archive/<dataset id>/<lineage>/<first>-<last>.rdfp`, sealed as
     blobs are when the repository is encrypted. A segment is closed and uploaded at
     64 MiB or 60 seconds, whichever comes first, which bounds the loss window of an
     archive-only setup. **Rotation:** a segment is deleted when every backup it would
     replay onto is older than the archive's retention (default: the oldest backup a
     policy keeps), so the archive plus the backups always reach any commit in the
     window; GC treats segments like blobs with the same grace period. A replica can
     bootstrap from the newest backup and catch up from the segments without the
     primary, and `backup restore --at COMMIT` restores any archived commit.
  3. **Synchronous replication.** `--sync-replicas N` and named replicas: a commit is
     acknowledged after N replicas report it applied through the `applied` parameter of
     their stream requests, with a timeout after which the commit is acknowledged
     with `Sparkles-Replication: degraded`. PostgreSQL instead keeps the commit
     waiting until a standby confirms; `--sync-replicas-strict` never acknowledges an
     unconfirmed commit and fails the write at the timeout.
  4. **Failover** through an external lease (§8 Phase 3): a `--lease k8s:NAME` or
     `consul:KEY` holder is the primary; a replica that acquires the lease promotes
     itself after it has applied everything the stream sent, and the old primary
     demotes itself when it loses the lease, refusing writes before the lease
     expires.

**RDF Patch: several transactions as several commits, blank-node identity across
datasets, and patch logs** (item 74, Tier 5, [ROADMAP](../ROADMAP.md)). These are open
questions 3, 13 and 4, which the Outcome above left at their designed defaults.

* **What is missing today.** `Store::apply_patch` (`store/patch_apply.rs`) runs the
  whole patch in one `WriteTxn` and one commit of kind `Patch`; its module comment says
  `TX`, `TC` and `Z` are markers and a `TA` anywhere aborts the whole patch. A blank node
  label names a stored node only when the leading headers' `prev` names a commit of this
  dataset and the label has the stored form `b<hex>` (`Labels::get`); every other label
  is local to the request, so a second patch from another dataset or from Jena cannot
  delete or extend a blank node that its first patch created.
  [storage limitations](../architecture-limitations.md#versioning-and-branches) lists both, and "no patch logs". The `id`
  header is read and ignored, so no record ties a commit to the patch that made it.
* **One commit per transaction.** `POST /{ds}/patch?transactions=each` (and
  `sparkles patch --each`, `Dataset::apply_patch_with` with
  `PatchOptions::transactions`) applies each `TX … TC` block as its own `WriteTxn` and
  commit. Rows before the first `TX` and between a `TC` and the next `TX` form a block
  of their own. The default stays `one`, Fuseki's behaviour. In `each` mode:
  * `H prev` is the precondition of the first block, and each later block's
    precondition is the commit the previous block made, so no other writer's commit can
    land between two blocks unnoticed: a block that finds another head fails with
    `prev-mismatch`.
  * `TA` aborts only its block, as RDF Patch defines it for a transaction.
  * A block that fails (validation, quota, protections, a syntax error in its rows)
    stops the patch. The answer is `409` or the error of that block, with `committed`,
    the receipts of the blocks before it, and `failedBlock`, its index and row. The
    patch can be resent from that block with `prev` set to the last committed commit.
  * The commit message from the `message` header goes on every commit, with
    `(n/m)` appended.
  * A dry run evaluates the blocks in order inside one transaction that is rolled back,
    and reports per-block counts and the validation of the final state; it says that
    blocks would be validated one by one when applied.
* **Blank-node identity across datasets.** `bnodes=stored|local|mapped|skolem`, which
  open question 13 asked for:
  * `stored` and `local` are the two halves of today's rule, chosen explicitly.
  * `mapped` keeps a persistent map from the sender's labels to local nodes, per
    sender. The sender is the dataset id in the patch's `prev` or `id` header, or the
    `source` parameter for patches that carry neither. The first use of a label makes a
    node and records it; later patches from the same sender that use the label name
    that node, so a Jena producer's `_:label` or `<_:label>` keeps its identity across
    patches. The map lives in `patch-bnodes/<sender>.map` in the dataset directory,
    written in the commit's WAL record so that it is as durable as the data, and
    compaction drops entries whose node no longer occurs in any quad. Clones copy it;
    backups include it.
  * `skolem` replaces each label with an IRI under
    `<base>/.well-known/genid/<sender>/<label>`, as RDF 1.1 Concepts §3.5 describes for
    Skolem IRIs, for users who prefer IRIs that any system can name.
  The default stays today's rule, so no existing client changes behaviour.
* **Patch logs.** A patch log, in RDF Delta's sense, is the ordered sequence of patches
  with `id` and `prev` headers that chain them. Sparkles already serves each commit as a
  patch with `H id` and `H prev` through the change feed
  ([F06](F06-snapshots-and-point-in-time.md)), so the log needs no second copy of the
  data:
  * `apply_patch` records the patch's `id` header, when it has one, in the commit's
    annotations, with an index from patch id to commit in the change log. A patch whose
    `id` is already recorded answers `200` with the earlier commit and
    `"duplicate": true` instead of applying again (open question 4).
  * `GET /{ds}/patch/log?after=ID|commit:N&limit=` lists the commits made by patches,
    each with its patch id, `prev`, commit and counts, and `GET /{ds}/patch/log/{id}`
    returns that commit's changes as an RDF Patch whose `H id` is the original patch id
    and whose `H prev` is the previous logged patch's id, so a Delta-style follower can
    replay the log in order. Commits not made by patches appear in the change feed and
    not in the log.
  * The log reaches back as far as the change log's retention. Keeping it longer,
    shipping it elsewhere and rotating it is the archive of item 66 above.
* **Tests.** A patch of three `TX … TC` blocks with `each` makes three commits; with a
  validation failure in the second, one commit and a `409` naming block 2; with `TA` in
  the second, two commits. Two patches from a Jena `RDFChangesCollector` that create
  then delete a blank node with `bnodes=mapped` leave no node behind, and with `local`
  leave one, as today. `mise run test:jena-clients` gains these cases. Resending a patch
  with a recorded `id` makes no commit. Replaying `/{ds}/patch/log` from the start into
  an empty dataset with `bnodes=mapped` gives an isomorphic dataset.

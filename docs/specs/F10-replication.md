# F10: Applying RDF Patch, replication and read replicas

> **Status:** implemented in part (Phase 1). Phases 2 and 3 are fully specified in
> [§13](#13-replication-and-high-availability-design) and remain unimplemented under
> roadmap item 66.
>
> **Phases:** Phase 1 applies RDF Patch to a dataset, as Fuseki's `patch` operation does,
> in the text and binary forms, with `H prev` as an optimistic concurrency check. It is
> built. Phase 2 adds asynchronous read replicas that follow a primary over mutual TLS,
> keep its commit ids, replicate branches and managed metadata, bootstrap from a verified
> capture or backup, and are promoted by hand. Phase 3 adds continuous archiving to a
> backup repository, replicated cluster authority state, strict synchronous quorum
> acknowledgement, lease-fenced failover, optional write forwarding and Kubernetes high
> availability.
>
> **User docs:** [Applying RDF Patch](../API.md#applying-rdf-patch) in the API reference,
> and `sparkles patch` and `sparkles rdfpatch` in
> [the usage guide](../USAGE.md#command-line-tools).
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

The files are those of an F05 backup, with the same exclusions, plus `annotations.bin`.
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

**R14. Settings.** On `P`, add a prefix, turn the full-text index on and store a query.
After one round, `R` has the prefix, builds its index, and runs the stored query by name.
`PUT R/$/text/ds` → `403 read-replica`.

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

The questions below came after the original spec, as later features added derived state
and deployment options that §§1–10 did not cover. All of questions 15 through 23,
together with the open choices on cluster state, synchronous defaults and failsafe mode,
are resolved in [§13](#13-replication-and-high-availability-design) (completing roadmap
item 280). The original question list and preliminary directions are preserved below as
historical context.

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
  * `crates/sparkles-server/src/http/changes.rs`, the change feed;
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
replication and high-availability contract for Phases 2, 2b and 3 before implementation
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
multi-primary active-active writes are explicitly out of scope for F10. Partitioning one
dataset across independent writers would require a separate distributed storage and query
design.

#### Leadership scope and cluster sizing

In Phase 2, roles are configured statically per dataset as `primary`, `replica` or
`demoted`, allowing one server to follow datasets from one or more primaries and allowing
cascading replicas. In Phase 3, high availability uses one cluster-wide leader lease so
that one primary server accepts writes for every replicated dataset in the cluster.
Cluster-wide leadership avoids multiplying leases, fencing tokens and client routing rules
across datasets.

A production high-availability cluster consists of three Sparkles nodes paired with an
external consensus lease store that holds its own quorum. The three Sparkles nodes run as
one primary, one synchronous replica and one asynchronous replica. The external lease store
is the Kubernetes API, a three-member etcd cluster or a three-member Consul cluster, kept
separate from the Sparkles nodes. Two Sparkles nodes with an external lease store cannot
keep both zero acknowledged data loss and write availability across a single node failure.

#### Peer identity and enrollment

Peers authenticate every replication and cluster-control connection with mutual TLS built
on the client-certificate support of [C09](C09-dataset-access-control.md) (roadmap item
63). Mutual TLS replaces static replication bearer tokens between cluster peers, though
bearer tokens remain supported for static Phase 2 deployments that have not enabled peer
certificates. Each node generates its own private key locally and never exports that key
across the network.

Three provisioning methods produce the same peer certificate and mutual TLS identity.

* Operators who manage configuration from Git or NixOS supply static CA, node certificate
  and private key files that the server reloads without a restart when they change. This
  method ships in Phase 2.
* Clusters using the built-in cluster CA enroll peers with single-use join tokens created
  by `sparkles cluster token create --ttl 1h --role replica|promotable`. The token carries
  a random secret and the SHA-256 hash of the cluster CA certificate. A joining node
  verifies that the seed server's TLS chain terminates at the pinned CA hash, generates
  its key pair locally, and submits a certificate signing request authenticated by an HMAC
  over the request and the RFC 9266 TLS exporter value of that connection. The server
  stores only a hash of the token secret, spends the token on first use, emits an audit
  event, and returns a short-lived certificate valid for 24 hours. Nodes renew their own
  certificates automatically over mutual TLS before half their validity elapses, and a
  short revocation list covers removed peers for the hours their last certificate remains
  valid. Optional manual approval holds joins until an administrator accepts them. This
  method ships in Phase 2b.
* Kubernetes deployments authenticate joining pods with projected ServiceAccount tokens
  verified through the Kubernetes `TokenReview` API against a platform CA bundle, or mount
  certificates issued directly by cert-manager, Vault or SPIFFE. This method ships in
  Phase 3.

When the built-in cluster CA is used, its signing key is wrapped only to peers with the
`promotable` role and never reaches read-only replicas that cannot become primary.
Deployments that prefer no Sparkles node to hold a CA signing key use an external CA such
as cert-manager or Vault.

#### Cluster state store

Cluster metadata consists of the member list, node roles and promotability flags, node
public keys, peer revocation entries, wrapped dataset encryption keys, shared dataset
catalog records and replicated authentication authority state. This state lives in a
dedicated internal system dataset replicated over the same mutual TLS logical commit
stream rather than in the external lease store.

Keeping cluster state in a replicated system dataset separates high-frequency leadership
leases from authentication, membership and key metadata. The external lease store holds
only the leader lease and its monotonic fencing epoch, so token revocations, user grants
and wrapped keys never contend with etcd or Kubernetes API object-size limits. A joining
node discovers all cluster members from this replicated state after contacting one seed
address, so no gossip protocol is required.

### 13.2 Bootstrap, continuous archiving and shared replay contract

Replicas establish their initial state through verified generation transfers and stay
current through a deterministic logical commit stream anchored on Sparkles' retained
history and change-log contracts.

#### Verified bootstrap from captures and backup archives

A follower bootstraps either from a live primary capture
(`POST /$/replication/{ds}/captures`) or from an [F05](F05-snapshot-repositories/README.md)
backup repository configured with `bootstrap = { repository, backup }`, including
multi-dataset and whole-server backup runs completed under roadmap item 61. Both paths
obey the same verification and atomic publication rules.

1. Before writing any file, the follower validates the manifest's `indexFormat`,
   `requires` features, definition kinds and `minimumReader` against its local format
   registry ([X12](X12-release-engineering.md)). Unknown required features or newer reader
   versions fail immediately with `422 incompatible-format`.
2. Every transferred piece is verified against its `Content-Digest` SHA-256 header or
   repository blob hash, and every staged file is verified against its manifest digest.
   Downloads resume piece by piece on transient network errors while the capture or
   repository lease holds.
3. For a repository bootstrap, the follower restores with identity `keep` so that the
   primary's dataset UUID, branch UUIDs, managed-graph nonces and retained configuration
   history remain intact. When the backup includes optional retained generations and pins
   from roadmap item 61, the follower restores those generations and pins consistently
   with the backup's head.
4. Before publishing, the follower runs `sparkles::check` in quick mode over the staged
   directory, opens the staged store, verifies that the recovered head commit, branch
   heads and quad counts match the manifest, and verifies that required C25
   `evidence-history` closures and C26 `control.bin` checkpoints are complete.
5. Bootstrap publishes atomically into `databases/<ds>`, while in-place catch-up for bulk
   commits or history gaps installs through `Store::adopt_generation` without moving
   `Sparkles-Commit` backwards. Any incomplete `.seed-<id>` staging directory left by a
   crash is removed at open and never served.

#### Continuous archiving and rotation

In Phase 3, a primary configured with an F05 archive repository appends each committed
logical patch, rendered identically to the replication commit stream, into archive
segments stored at `archive/<dataset-id>/<lineage>/<branch-id>/<first>-<last>.rdfp`. When
the repository is encrypted under [F11](F11-encryption-at-rest.md), each segment is sealed
under the repository master key like a backup blob. A segment closes and uploads once it
reaches 64 MiB or 60 seconds after its first unuploaded commit, whichever comes first,
bounding archive-only recovery point loss to 60 seconds.

Segment rotation deletes a segment only after every retained backup onto which that
segment could replay has aged past the archive retention window, using F05's two-phase
garbage-collection grace period and honouring S3 Object Lock and WORM boundaries from
roadmap item 61. A new or replacement replica can bootstrap from the newest repository
backup and replay subsequent archive segments directly from object storage before
connecting to the primary for the live tail, and `sparkles backup restore --at COMMIT`
recovers any commit covered by a backup plus continuous archive segments.

#### Shared retained-position and replay contract

Replication streams, retained history queries (roadmap item 52), extended RDF Patch logs
(roadmap item 74) and external change-delivery connectors (roadmap item 467) share one
logical position contract identified by `(datasetId, lineage, branchId, seq)` with an
optional chained SHA-256 change digest.

When a primary serves `GET /$/replication/{ds}/commits?after=N`, it resolves the requested
range from two local sources in order.

1. Retained generation write-ahead logs serve commits that still belong to a kept
   generation, held by `Hold::Replica(name)` within `--replication-hold-ttl` and
   `--history-max-generations`.
2. When compaction has retired the generation holding `N + 1`, the primary falls back to
   complete commit records stored in [F06](F06-snapshots-and-point-in-time.md)'s change
   log (`ChangeLog::commits` and the replay rules of roadmap item 52). A page ends at the
   boundary between sources without skipping or splitting a commit.
3. Only when neither retained WALs nor complete change-log records cover `N + 1`, or when
   `N + 1` is a bulk commit whose change log holds a counts-only summary under
   `bulk = "copy"`, does the primary return `410 history-gone` or `H transfer "copy"` to
   trigger a verified generation copy.

When a dataset uses `bnodes=mapped` from roadmap item 74, its persistent per-sender
blank-node maps (`patch-bnodes/<sender>.map`) are captured in replication captures and
replicated through commit metadata so a promoted replica continues resolving cross-dataset
blank-node labels identically. Operational streaming connectors under roadmap item 467
read from the same durable commit-position cursors without mutating replica state or
introducing a second wire representation.

#### Branch replication

Because [F09](F09-branches-and-merges.md) gives each branch its own UUID, ordinal and
commit line, replication follows branches explicitly rather than collapsing them onto
`main`.

* By default a replica follows `main` only (`branches = ["main"]`). Operators may
  configure `branches = "all"` to follow every persistent branch, or an allowlist of glob
  patterns such as `branches = ["main", "release/*"]`, with `main` always included.
* In-memory branches and ephemeral scratch branches (such as C17 agent scratchpads) are
  excluded unless explicitly matched by a pattern, preventing short-lived scratch edits
  from amplifying cluster replication traffic.
* The replication stream and capture manifests include branch metadata records carrying
  `branchId`, `branchName`, `ordinal`, `forkedFrom`, `upstream`, `protected` and
  `mergedFrom`, as well as branch lifecycle events (`branch-create`, `branch-rename`,
  `branch-delete`, `branch-relink`) emitted in causal order before any commit referencing
  that branch.
* Each branch commit carries its branch commit IRI `urn:uuid:<branchId>#commit:<seq>` in
  `H id` and `H prev`, preserving identical blank-node ordinals, entity tags and merge
  provenance across all replicas.
* Promotion operates on the dataset family atomically. Promoting a replica writes a new
  dataset UUID and a lineage entry for `main` and each followed branch so that a stale
  primary cannot append commits under an earlier branch UUID.

### 13.3 Durability, acknowledgement, lag and fencing semantics

Replication starts with asynchronous delivery in Phase 2 and adds strict synchronous
acknowledgement and dual-sided epoch fencing in Phase 3. Every mode defines exact
preconditions so durability guarantees never depend on informal operator assumptions.

#### Asynchronous acknowledgement and lag reporting

In Phase 2, and whenever `--sync-replicas` is unset in Phase 3, replication is
asynchronous. The primary acknowledges each write once its local WAL fsync completes, so
followers add no network round trip to the primary commit path. A follower batches up to
`apply_batch` commits (default 256) or 64 MiB of changes per local WAL fsync, verifies
sequence continuity, net-change preconditions (`D` present, `A` absent), quad counts and
chained digests, and reports its newest durable `applied` sequence on its next stream
request.

Lag is reported on both sides. Replicas report `applied`, `primaryHead`, `lagCommits`,
`lagMs`, `lastContact` and `Sparkles-Replication` response headers. `lagMs` is computed
exclusively on the replica's monotonic clock as the elapsed time since the replica first
observed a primary head greater than its durable `applied` sequence, returning `0` once
caught up. Using the local monotonic clock keeps lag reporting immune to cross-host wall
clock skew.

#### Synchronous acknowledgement and strict default

In Phase 3, `--sync-replicas N` enables synchronous quorum acknowledgement over eligible
healthy replicas. In the recommended three-node cluster, `--sync-replicas 1` requires
`ANY 1` of the two replicas to confirm durable application, allowing one replica to fail
or restart without blocking writes and without risking acknowledged data loss.

When `--sync-replicas` is at least 1, strict mode (`sync_mode = "strict"`) is the default.
In strict mode, the primary writes and fsyncs the commit locally, streams it under the
current fencing epoch, and withholds the HTTP success response until at least `N` eligible
replicas report `applied >= seq` for that exact epoch. If fewer than `N` replicas confirm
before `--sync-timeout` expires, the primary does not acknowledge the write as committed;
it answers `504` (or `503 replication-sync-timeout`) with a structured body stating that
the write outcome is uncertain on the primary and emits an audit event. Clients resolve
uncertain writes through idempotency keys (C25, C26 or item 74 `H id`) or by inspecting
commit receipts.

An operator who chooses write availability over zero data loss during a multi-replica
outage may opt into `sync_mode = "degraded"`. In degraded mode, a commit whose sync wait
exceeds `--sync-timeout` returns success with `Sparkles-Replication: degraded`, warning
the client that a failover before replica catch-up can lose that commit.

#### Fencing epochs and dual-sided fencing

Automated failover relies on a strictly monotonic `fencingEpoch` assigned by the external
lease store whenever leadership changes (such as the etcd Raft revision, Kubernetes Lease
transition revision or Consul `ModifyIndex`). The primary persists its active epoch in
`replication.json`, writes the epoch into every WAL commit header, and transmits it in the
`Sparkles-Replication-Epoch` stream header. Enabling epoch-fenced replication raises
`minimumReader` through the central format registry so builds that do not understand
fenced WAL headers refuse to open the dataset.

Two independent fencing barriers prevent a stale primary from ever producing an
acknowledged split-brain write.

* Replicas enforce receiver-side epoch fencing. Every replica persists the highest
  `fencingEpoch` it has ever observed in `replication.json`. It immediately rejects any
  stream page or commit carrying a lower epoch and reports `applied` acknowledgements only
  for commits carrying its highest observed epoch. Once a new primary acquires a higher
  epoch and notifies replicas, a paused or partitioned former primary cannot gather
  synchronous acknowledgements regardless of wall clock skew or process freezes.
* The primary enforces local monotonic self-fencing. Under the default 10-second lease TTL,
  the primary renews every 3 seconds and arms a monotonic-clock watchdog at 7 seconds. If
  a renewal does not succeed before the 7-second deadline, the primary takes its writer
  gate, refuses all new writes with `503 primary-fenced`, switches `/$/health/primary` to
  `503`, and transitions to read-only before the lease TTL can expire in the lease store.
  Self-fencing relies only on bounded clock rate drift between hosts, never on synchronized
  wall clocks.

#### Candidate eligibility, planned switchover and rejoin

When the cluster lease expires, a replica may contend for leadership only if it is
healthy, marked `promotable`, not tagged `nofailover`, and within `failover_max_lag`
commits and bytes of the last recorded primary position. Candidate priority prefers a
synchronous replica first, then the highest durable `applied` commit, and then an explicit
configured priority weight. After acquiring the lease at the new `fencingEpoch`, the
winner applies any remaining buffered commits from the prior epoch, atomically promotes
every followed dataset family to a new lineage, runs C26 boot-epoch fencing, and only then
opens write admission and `/$/health/primary`.

Planned switchover (`sparkles cluster switchover --to NODE`) stops new writes on the
current primary, waits until the target replica confirms `applied == head` across every
replicated dataset, and hands off the lease under the next epoch. Planned switchover loses
zero commits and pauses writes for under 5 seconds, which also enables zero-downtime
rolling upgrades because the logical stream allows replicas to run a newer Sparkles
version than the primary before switchover.

When a former primary restarts or reconnects and observes a higher `fencingEpoch`, it
immediately becomes a replica and stops accepting writes. If its local head sits after the
new primary's fork commit, recovery depends on the mode that produced those commits. In
strict synchronous mode, commits after the fork were never acknowledged to clients, so the
former primary re-seeds automatically from the new primary while preserving its old
directory under `databases/.replaced-<ds>-<time>` for operator inspection. In asynchronous
or degraded mode, those commits may have been acknowledged, so the node stops in state
`diverged` and waits for an operator to salvage diffs with `sparkles diff` and run
`reseed`.

#### Failsafe mode when the lease store is lost

`failsafe_mode` is off by default. If the external lease store loses quorum or becomes
unreachable, the primary fails to renew before its 7-second self-fence deadline, stops
accepting writes, and marks `/$/health/primary` unhealthy while every node continues
serving reads. Stopping writes rather than guessing leadership prevents split-brain when
the consensus store is unavailable.

Operators running an external lease store known to be less available than the Sparkles
nodes may explicitly enable `failsafe_mode = true`. Under failsafe mode, a primary whose
lease renewal fails queries every other cluster member recorded in the current cluster
state over mutual TLS. Writes continue only while every known member responds within the
renewal interval and records a local promise not to acquire the lease or follow another
primary until lease-store connectivity returns. If any known member fails to answer, the
primary immediately self-fences as if failsafe mode were off.

#### Failure-mode, RPO and RTO matrix

Under the default 10-second lease TTL, 3-second renewal interval and 7-second self-fence
deadline, automatic failover targets an RTO of 10 to 20 seconds and planned switchover
targets an RTO under 5 seconds. The table below defines the exact guarantees across
failure scenarios.

| Failure scenario | Strict sync (`--sync-replicas 1`, default) | Asynchronous mode | Fencing and recovery rule |
|---|---|---|---|
| Primary crash (`kill -9` or host loss) | RPO = 0. RTO 10–20 s. Reads stay available on replicas. | RPO ≤ promoted replica lag. RTO 10–20 s (auto) or operator time (manual). | Lease expires at 10 s; eligible replica acquires higher epoch, applies buffered commits and opens writes. |
| Primary partitioned from lease store and replicas | RPO = 0. Old primary self-fences within 7 s. RTO 10–20 s on surviving majority. | Old primary self-fences within 7 s; unshipped commits in window may be lost. | Monotonic self-fence stops writes before lease expiry; replicas reject lower epoch. |
| Primary partitioned from replicas only (reaches lease store) | RPO = 0. Writes block and fail at `--sync-timeout` with uncertain status; no split-brain. | Primary keeps writing; replicas serve stale reads until `max_lag_*` drains them. | Primary holds lease so no failover occurs; strict mode refuses to acknowledge unconfirmed writes. |
| Primary process paused (`SIGSTOP` or VM freeze) past lease TTL | RPO = 0. RTO 10–20 s. Woken primary cannot get any write acknowledged. | Woken primary may attempt local write before fence check; rejected on rejoin as `diverged`. | Replica-side epoch rejection blocks strict sync acknowledgement even if local clock froze during pause. |
| Wall clock jump or bounded clock rate drift | RPO = 0. Wall clocks do not govern leases or lag. | Same; commit timestamps are clamped on primary and `lagMs` uses replica monotonic clock. | Monotonic clocks govern self-fencing; extreme rate drift past 30% safety margin is still caught by replica epoch fencing. |
| Single replica crash in 3-node cluster | RPO = 0. RTO = 0 s (no write pause). Second replica satisfies `ANY 1`. | RPO and writes unaffected. | Surviving replica maintains quorum; replacement node bootstraps from backup plus archive or capture. |
| Both replicas down in 3-node cluster | RPO = 0. Writes fail at `--sync-timeout` until one replica returns (`sync_mode = "degraded"` opts into writes). | Primary keeps writing; no replica redundancy. | Strict mode prioritizes zero data loss over single-node write availability. |
| Lease store quorum loss (`failsafe_mode = false`, default) | RPO = 0. Primary self-fences within 7 s; writes stop until lease store returns; reads continue. | Primary self-fences within 7 s; reads continue. | Fail-closed against split-brain. Opt-in `failsafe_mode = true` keeps writes only while all known peers confirm over mTLS. |
| Former primary restarts with unshipped post-fork commits | Auto-demotes to replica, saves old dir to `.replaced-*`, and re-seeds automatically. | Auto-demotes to replica and stops in `diverged` for operator salvage and `reseed`. | New lineage UUID distinguishes superseded commits so clients receive `409 commit-not-in-lineage`. |

### 13.4 Authorized read routing, authority freshness and commit-pinned reads

Scaling reads onto followers must never weaken [C09](C09-dataset-access-control.md),
[C12](C12-graph-access-control.md), [C12b](C12b-triple-access-control.md),
[C25](C25-evidence-and-assessments.md) or [C29](C29-bounded-view-preparation/README.md).
A follower must enforce current grants, reject revoked credentials promptly, and separate
historical data semantics from current caller authorization.

#### Authority epoch and revocation replication

In Phase 3, the internal cluster-state dataset replicates authentication policy rules,
role and grant mappings, stored user group memberships, API token hashes, session
verifiers and credential revocation tombstones (explicit token revocations, user logouts,
OIDC back-channel and front-channel logout `sid` entries, session evictions and disabled
accounts). Plaintext passwords, raw API tokens and session cookie secrets are never stored
in or replicated through the cluster state.

Every policy reload, grant change, stored group update or credential revocation advances
a cluster-wide strictly monotonic `authorityEpoch`, generalizing C09's local
`AuthorityRegistry` generation across all peers. Revocation commits wake follower
long-poll streams immediately instead of waiting for normal batch delays.

#### Enforcing authority freshness on followers

Each follower maintains its local `AuthorityRegistry` from the cluster-state stream and
tracks both its `appliedAuthorityEpoch` and the monotonic elapsed time since its last
verified authority contact (`authorityAgeMs`). Before serving any authenticated read, a
follower enforces two freshness rules.

1. If `authorityAgeMs` exceeds `max_auth_staleness` (default 5 seconds, configurable down
   to `0` for deployments that require synchronous primary confirmation on every
   authenticated read), the follower fails closed for revocable credentials (API tokens,
   browser sessions and OIDC sessions) with `503 authority-stale` and `Retry-After: 1`.
   A partitioned follower therefore refuses to honour credentials that may have been revoked
   on the primary while disconnected.
2. Authentication-mutating routes (login, logout, token creation, token revocation and
   policy reload) and primary write responses may return `Sparkles-Authority-Epoch`. When
   a client or routing proxy passes `Sparkles-Min-Authority-Epoch: E` on a follower read,
   the follower waits up to `minCommitWait` for `appliedAuthorityEpoch >= E` and answers
   `503 authority-stale` if the wait expires.

Long-lived reads on a follower (change feeds, SSE and WebSocket live queries, and long
polls) enforce C09's 1-second revocation and expiry check against the follower's
`AuthorityRegistry`. Revoking a token or session on the primary terminates affected open
streams on every follower with `access-changed` within `max_auth_staleness` plus one
second.

In Phase 2, before the replicated cluster-state store exists, each replica authenticates
callers against its own `--auth-config` file and local `AuthorityRegistry`. Primary and
replica status responses expose a canonical `authPolicyDigest` (the SHA-256 of normalized
policy grants, excluding secret hashes) so operators and monitoring detect configuration
drift between nodes. Phase 2 deployments requiring immediate cross-node session or token
revocation route those authenticated reads to the primary until Phase 3 cluster authority
replication is enabled.

#### Commit-pinned read contracts and bounded preparation

A follower serving a read with `minCommit=N` or `at=commit:N` waits up to `minCommitWait`
for its durable `applied` head on the target branch to reach `N`, answering
`503 commit-not-visible` on timeout. When the caller also sends `Sparkles-Dataset-Id` (or
`Sparkles-Branch-Id`), the follower checks it against the dataset's `lineage`; an earlier
lineage at or below its fork commit is served immediately, an earlier lineage past its
fork commit answers `409 commit-not-in-lineage`, and any unknown id answers
`409 dataset-id-mismatch`.

Once commit `N` is visible, the follower prepares the read view under the exact contracts
of C29 and C25.

* Historical snapshots are resolved through C29's bounded `snapshot_at_limited` and
  `snapshot_at_with_branch_limited`, and caller graph and triple protections are prepared
  through `GraphAccess::masked_controlled` under one shared `Preparation` allowance.
* Followers replicate `managed.json` (including per-graph `protections` nonces),
  `evidence.json` and immutable `evidence-history` generations atomically with the commits
  that reference them. Pinned evidence reads (`POST /{ds}/claims/resolve`, `recall`,
  `ask` and GraphRAG disclosure guards) therefore authenticate record receipts, digests
  and historical evidence configurations on followers identically to the primary.
* Historical configuration supplies record semantics only, never historical access rights.
  A follower reading a past commit `N` always evaluates the caller's current grants and
  protections at the follower's fresh `authorityEpoch` and keeps the returned
  `PreparedView` alive through the final emitted response byte. If the caller's credential
  is revoked or expires while a streamed follower response runs, the follower stops the
  stream with `access-changed`.

#### Client routing and optional write forwarding

Cluster health routes give load balancers and service meshes unambiguous routing signals.

| Route | Returns `200` when | Typical consumer |
|---|---|---|
| `GET /$/health/primary` | Node holds the active cluster lease (or static `primary` role in Phase 2) and is not fenced or draining. | Write pool load balancer (HAProxy, Envoy, NGINX). |
| `GET /$/health/replica` | Node is a healthy `replica` within `max_lag_commits`, `max_lag_seconds` and `max_auth_staleness`. | Read-only replica pool load balancer. |
| `GET /$/health/read` | Node is either an active primary or an eligible healthy replica within lag and authority freshness bounds. | Combined read pool load balancer. |

Optional write forwarding from a replica to the primary (Phase 3, disabled by default)
relays the client's request over peer mutual TLS together with the caller's presented
credential and request headers. The primary always re-authenticates the caller, checks
current grants and C25's `AuthorityRegistry` fence, and validates preconditions under its
own writer lock. A primary never trusts a follower's cached authorization decision when
committing a write.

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
| Vector indexes ([F04](F04-vector-search.md)) and embeddings on write ([F08](F08-embeddings-on-write.md), [F12](F12-local-embeddings.md)) | `vector.json` follows primary; computed `spk:vector` quads arrive via the commit stream. | Local HNSW indexes update from replicated `spk:vector` quads and rebuild after compaction or copy. Background embedding writers stay strictly dormant so followers never spend external API quota or write quads. Query-time text embedding runs read-only if a provider is configured. | Background embedding writers activate from the promoted head. |
| Spatial index ([G01](G01-geosparql/README.md)) | `geo.json` follows primary settings. | Updated locally from replicated commit deltas; rebuilt locally after bootstrap or copy. | Continues from current local index state. |
| Kept OWL classification slots ([F24](F24-owl-classification/README.md)) | Never replicated as raw internal saturation contexts. | Populated lazily on read (or pre-warmed asynchronously when configured), keyed by `(branchId, commitSeq, options)` and maintained incrementally when replicated commits edit ontology axioms. Taxonomy write-back is refused (`403 read-replica`). Cold or over-budget slots use F24's exact fallback without failing base queries. | Kept slots remain valid for unchanged commits; write-back operations open. |
| Materialized inference ([C08](C08-inference-freshness.md), [F16](F16-materialization-at-scale.md), [F23](F23-reasoner-core/README.md)) | `reasoning.json` follows primary. Under `storage = "graph"`, `urn:x-sparkles:inferred` quads replicate via the commit stream. | Auto-reasoning loops stay dormant on followers. Under F16 Phase 2 `storage = "layer"`, followers maintain or rebuild their local derived tier from replicated commits (or adopt matching capture snapshots) and refuse `POST /$/reason/{ds}`. | Auto-reasoning and manual reasoning endpoints activate. |
| Query-time reasoning ([F17](F17-query-time-reasoning.md)) | Query-time reasoning settings follow primary. | Demand derivation and OWL 2 QL rewriting run locally within each follower's `--derived-table-cache-mb` budget, reusing tables across replicated commits that do not touch rule inputs. | Unchanged; local cache continues serving. |
| Incremental views and live queries ([F13](F13-incremental-views-and-provenance.md)) | View definitions (`views/{name}/view.json`) follow primary at the F05 capture boundary and settings sync; graph-view output quads and declassification marks replicate via the commit stream. | Table views maintain locally against replicated commits (or remain paused under `replica_views = "paused"`, answering `503 view-suspended`). Live queries (SSE and WebSocket) run natively on followers under local authority checks. Graph views remain dormant (`paused` with reason `replica-dormant`) so followers never write output graphs locally. | Table views continue; dormant graph views verify principal and declassification marks before resuming. |
| Graph algorithms and projections ([F14](F14-graph-algorithms.md), [U11](U11-linked-views.md)) | Algorithm write-back graphs replicate as ordinary quads. | Write-back algorithm tasks are refused (`403 read-replica`). Read-only `SERVICE algo:...` queries and view-only lenses execute locally within follower budgets. | Write-back tasks activate. |
| Mappings and virtual graphs ([F19](F19-mappings-and-virtual-graphs/README.md)) | Stored mapping and virtual-graph definitions follow primary settings. | Materialized mapping import runs are refused (`403 read-replica`). Phase 2 read-only virtual graphs execute locally using the follower's outbound policy and local credential references. | Import runs activate. |
| Durable jobs and outbox ([C26](C26-durable-jobs-and-delivery.md)) | The control keyspace (`control.bin`, WAL control frames and `control.log`) replicates in captures, backups and commit/control frames. | All job dispatch, worker claims, renewals, publications and outbox deliveries stay strictly paused on followers. Authorized read-only inspection is allowed; mutations answer `403 read-replica`. | Promotion runs C26 recovery before admitting claims, installing a fresh boot epoch that invalidates prior worker lease tokens. Manual promotion leaves replicated external deliveries `awaiting-decision`; automated failover resumes only jobs marked failover-safe idempotent under operator policy. |

#### Degraded readiness under C01 and item 402

Follower readiness integrates directly with [C01](C01-observability-and-budgets.md) and
roadmap item 402's per-dataset state machine (`opening`, `open`, `degraded`, `failed`).

* While a follower dataset is replaying its WAL (`opening`) or downloading and verifying
  a capture or backup (`bootstrapping`), `/$/ready/{ds}` answers `503` (`ready: false`)
  and reports structured progress (`replayedCommits`, `totalWalBytes`,
  `bootstrapBytesCopied`, `bootstrapTotalBytes`).
* A follower dataset in replication state `diverged`, or exceeding `max_lag_commits`,
  `max_lag_seconds` or `max_auth_staleness`, answers `503` (`ready: false`) on
  `/$/ready/{ds}` and `/$/health/replica`.
* When the base store is open and streaming within lag and authority bounds, but an
  auxiliary derived index (full-text, vector or spatial) is still rebuilding after
  bootstrap or copy or is unavailable locally, `/$/ready/{ds}` reports dataset state
  `degraded` together with structured `degradedReasons` (such as `text-index-rebuilding`,
  `vector-index-unavailable` or `spatial-index-rebuilding`).
* By default (`require_aux_indexes_ready = false`), a `degraded` follower dataset keeps
  `ready: true` so base SPARQL reads continue immediately while affected search routes
  report their existing stale or unavailable status, matching item 402's degraded-open
  contract. Deployments dedicated to full-text, vector or spatial search set
  `require_aux_indexes_ready = true` so load balancers drain a follower until every
  configured auxiliary index finishes catching up.

#### Encryption at rest on replicas

All replication connections require mutual TLS (or explicit `allow_http` only for local
tests). Both the commit stream and captures of [F11](F11-encryption-at-rest.md) encrypted
datasets transmit logical plaintext over mutual TLS rather than raw ciphertext disk
blocks. A follower writing an encrypted dataset re-encrypts every file locally using the
dataset's data key with fresh random per-file salts and fresh append-session keys.
Re-encrypting on ingest preserves F11's AES-256-GCM nonce-uniqueness invariant across
every replica and keeps logical rolling upgrades independent of on-disk encryption layout.

Dataset key distribution follows F11's envelope model.

* When an external KMS or Vault Transit backend (roadmap item 65) wraps data keys, each
  cluster node authenticates to the KMS with its own workload identity and unwraps the
  DEKs recorded in replicated `keys.json`. Sparkles moves no raw key material between
  nodes.
* In clusters using the built-in key management without an external KMS, the primary wraps
  each dataset DEK with HPKE (RFC 9180) to the public key of every authorized cluster node
  and stores the wrapped copies in the replicated cluster state. Approving a node's join
  adds its wrapped copies, and removing a node deletes them and supports online DEK
  rotation through background compaction so the removed node cannot decrypt future
  generations.
* Continuous archive segments uploaded to an encrypted F05 repository are sealed under the
  repository master key using the same authenticated blob format as backups.

### 13.6 Kubernetes deployment

The Helm chart in `deploy/helm/sparkles` extends from a single-replica `StatefulSet` to a
replicated cluster without changing single-node defaults.

* A high-availability release sets `replicaCount: 3`, one `PersistentVolumeClaim` per pod
  and a headless `Service` providing stable DNS names (`<pod>.<release>-headless`) for
  peer mutual TLS.
* Leadership uses a Kubernetes `coordination.k8s.io/v1` `Lease` object in the release
  namespace, with the lease transition counter or `resourceVersion` serving as the
  monotonic `fencingEpoch`. The pod's `ServiceAccount` receives narrow RBAC limited to
  `get`, `list`, `watch` and `update` on that single `Lease` and `patch` on its own pod
  labels.
* The active primary labels its pod `sparkles.io/role=primary` and removes the label on
  self-fence or demotion; followers set `sparkles.io/role=replica`. Two client Services
  route traffic cleanly: `<release>-primary` selects `sparkles.io/role=primary` for
  writes, and `<release>-read` selects all ready pods (or `sparkles.io/role=replica` for
  dedicated read pools).
* Probe assignments follow C01 and item 402: `startupProbe` and `livenessProbe` hit
  `/$/ping`, `readinessProbe` hits `/$/ready` (or `/$/health/read`), and a
  `PodDisruptionBudget` enforces `minAvailable: 2` on three-node strict synchronous
  clusters.
* Peer certificates are issued via cert-manager, SPIFFE or projected ServiceAccount tokens
  verified through `TokenReview`. Replacement pods bootstrap from an S3 F05 backup
  repository and continuous archive segments so node replacement does not load the primary.

### 13.7 Revised phasing and effort estimate

Because replication now covers branches (F09), managed evidence configuration history
(C25), paused durable job ledgers (C26), encryption at rest (F11), degraded readiness
(C01/402), mutual TLS peer enrollment and Jepsen-style fault injection, the original
two-week Phase 2 estimate in §8 is superseded by three concrete delivery stages under
roadmap item 66.

| Stage | Estimated effort | Delivered scope |
|---|---|---|
| Phase 2a | 3 to 4 weeks | Single-dataset asynchronous read replicas on `main`, `Role`, `apply_replicated`, verified primary capture and F05 backup bootstrap, `adopt_generation`, `lineage`, `minCommit`, static file mutual TLS, manual promotion/demotion/reseed, lag metrics, C01/402 degraded readiness and acceptance suite R1–R18. |
| Phase 2b | 3 to 4 weeks | Branch replication (F09), multi-dataset replication, C25 `managed.json`/`evidence-history` and C26 paused control-keyspace replication, F11 logical-plaintext capture re-encryption, derived index/view/classification follower lifecycle rules, built-in CA with single-use join tokens and auto-renewal, and acceptance cases R19–R24. |
| Phase 3 | 4 to 6 weeks | Continuous archiving to F05 repositories with rotation, replicated cluster state and `authorityEpoch` freshness enforcement, strict synchronous quorum (`--sync-replicas`), external lease fencing (Kubernetes/etcd/Consul) with planned switchover and optional failsafe mode, optional write forwarding, HA Helm chart, and fault-injection gates F1–F8. |

### 13.8 Verification and failure-injection gates

No stage of roadmap item 66 may land until it passes the verification gates below in
addition to the repository's standard CI, conformance and performance gates.

#### Acknowledged-write durability and prefix equivalence

Gate V1 requires a multi-node client harness that executes concurrent SPARQL updates,
Graph Store writes, RDF Patches, branch merges and C25 and C26 typed writes while
injecting primary crashes (`kill -9`), replica crashes and restarts, recording every
submitted and acknowledged receipt. An independent checker verifies that every
acknowledged write survives failover in strict synchronous mode with zero lost commits,
that any unacknowledged commit lost in asynchronous mode is surfaced by lineage checks
with `409 commit-not-in-lineage`, and that canonical dumps, commit catalogs, blank-node
ids and chained SHA-256 digests match identically across all nodes for every
`(datasetId, branchId, seq)`.

#### Lag bounds, backpressure and monotonic reads

Gate V2 exercises sustained write load across update-heavy transactions, multi-branch
edits and bulk loads crossing `bulk_threshold`. A follower must keep p99 `lagMs` under 1
second on matched local hardware and apply 50,000 single-quad commits faster than the
primary committed them. Pausing a follower must confirm that primary history holds stay
bounded by `--replication-hold-ttl` and `--history-max-generations` without exhausting
disk, that catching up across a `410 history-gone` gap or bulk copy through
`adopt_generation` never causes concurrent readers to observe an error or a decreasing
`Sparkles-Commit`, and that `minCommit` queries past `minCommitWait` fail cleanly with
`503 commit-not-visible`.

#### Stale primary and stale promotion refusal

Gate V3 runs eight adversarial NixOS VM fault-injection scenarios covering fencing,
clock skew, failover eligibility, rejoin and authority partitions.

| Fault | Injected scenario | Required invariant |
|---|---|---|
| F1 | Partition the primary from both the lease store and replicas. | The primary self-fences with `503 primary-fenced` within 7 seconds, before the 10-second lease expires, and zero writes succeed on the isolated primary after failover. |
| F2 | Pause the primary with `SIGSTOP` past the lease TTL while clients write, promote a replica at a higher `fencingEpoch`, then resume the old primary with `SIGCONT`. | Every replica rejects lower-epoch stream pages, and the woken primary cannot obtain a strict synchronous write acknowledgement. |
| F3 | Skew wall clocks across nodes by several minutes and inject bounded monotonic delay. | Replica `lagMs` remains accurate on the local monotonic clock, and no two primaries accept acknowledged writes in the same epoch. |
| F4 | Partition the primary from replicas while keeping its lease-store connection alive. | Strict synchronous writes time out without acknowledging, and reconnecting restores progress without split-brain. |
| F5 | Trigger failover while one replica is marked `nofailover` and another lags past `failover_max_lag`. | Both replicas refuse to acquire the lease rather than promoting stale state. |
| F6 | Stop the external lease store quorum with `failsafe_mode = false`, then repeat with `failsafe_mode = true`. | With failsafe off, the primary self-fences and refuses writes while reads continue. With failsafe on, writes continue only while every known member confirms over mutual TLS and halt immediately once one member becomes unreachable. |
| F7 | Restart a former primary holding unshipped post-fork commits after a failover in strict synchronous mode and again in asynchronous mode. | In strict synchronous mode, the former primary auto-demotes, preserves `.replaced-*` for salvage and re-seeds automatically. In asynchronous mode, it stops in `diverged` until an operator runs `reseed`. |
| F8 | Partition a follower from the replicated cluster authority stream past `max_auth_staleness` while revoking a token on the primary. | The partitioned follower fails closed with `503 authority-stale` on revocable credentials and terminates affected streams with `access-changed` once reconnected. |

#### Bootstrap and continuous-archive integrity

Gate V4 injects corrupted piece `Content-Digest` values, truncated files, incompatible
`indexFormat` and `minimumReader` headers, missing C25 `evidence-history` or C26
`control.bin` dependencies, and mid-download crashes during both primary captures and F05
repository bootstraps. Every fault must leave no published dataset and remove staging
directories on reopen. Additional tests verify that bootstrapping from an F05 backup plus
continuous archive segments yields the exact state and digests of a live capture, that
archive rotation honours F05 retention and WORM locks, and that bootstrapping an F11
encrypted dataset produces distinct per-file salts and nonces on primary and replica.

#### Authorized read routing and authority freshness

Gate V5 covers extended acceptance cases R19 through R22. Revoking an API token, ending an
OIDC session or narrowing a C12 or C12b grant on the primary must refuse subsequent
follower reads and terminate open change feeds and live queries with `access-changed`
within `max_auth_staleness` plus 1 second. Historical `at=` reads and C25 `claims/resolve`
calls on followers must enforce current caller grants alongside commit-pinned historical
configuration under C29's bounded `Preparation` budget without disclosing hidden graphs or
triples. When write forwarding is enabled, revoking the caller's token mid-flight must be
caught by the primary's authority fence before commit.

#### Multi-dataset, auxiliary index and paused-work safety

Gate V6 covers extended acceptance cases R23 through R28 across multiple replicated
datasets and persistent branches with full-text, vector, spatial, F08 embeddings, F13
table and graph views, F24 kept classification slots and C26 durable jobs active.
Followers must report `degraded` under C01 and item 402 while rebuilding auxiliary indexes
after bootstrap and honour `require_aux_indexes_ready`. Followers must make zero outbound
embedding calls and execute zero C26 job claims or outbox deliveries. F24 kept
classification slots must invalidate cleanly on replicated ontology edits, and promoting a
follower must install a new C26 boot epoch rejecting all prior primary worker lease tokens
while holding restored external deliveries paused until authorized.

#### Recovery targets and primary write-path reporting

Gate V7 requires every Phase 3 fault-injection run to emit a structured RPO and RTO report
alongside its VM receipts. Strict synchronous failover must report RPO = 0, asynchronous
failover must report RPO bounded by measured replica lag, automatic failover RTO must stay
between 10 and 20 seconds under default lease settings, and planned switchover RTO must
stay under 5 seconds. Benchmark and instruction-count gates on the primary must confirm
that asynchronous replication adds no synchronous I/O to primary commits and that the
query path meets the repository's standard performance regression rules.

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
  RFC 9266 TLS channel bindings and exporter values, Patroni and PostgreSQL synchronous
  quorum and failsafe semantics, Kubernetes `coordination.k8s.io/v1` Lease and
  `TokenReview` APIs). No external code was copied.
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


**Phase 1 delivered on 2026-10-02** as applying RDF Patch, a Jena and Fuseki compatibility
feature. Phases 2 and 3 are deferred. The maintainer decided during Phase 1 that
replication waits until all other planned work is done, so the apply path was built for
patches from clients and was not shaped for replicas that keep a primary's commit ids.
The work landed in six commits after the spec. `44dc19e` added the reader, `e0366f4` the
engine's apply path and the commit kind, `8121894` the endpoint, `7d170ba` the commands,
`d7f135c` the Python method, and `496ca00` the documentation, the UI's commit kind
and the Jena client checks.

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

**Not built.** Phases 2 and 3 were not built. They cover roles, replicas, the commit
stream, captures, holds, `minCommit`, promotion and lineages, archiving, synchronous
replication and failover.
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
whenever `--sync-replicas` is enabled, placing cluster authority state in a dedicated
replicated system dataset, keeping `failsafe_mode` off by default, and splitting delivery
into Phases 2a, 2b and 3 ([§13.7](#137-revised-phasing-and-effort-estimate)).

* **What is missing today.** Only Phase 1 exists. No `/$/replication` route is in
  `docs/openapi.json`, and the engine has no role, no `apply_replicated` and no lineage.
  `Store::apply_patch` (`store/patch_apply.rs`) commits a patch as a new local commit of
  kind `Patch`, with the local sequence number, so a commit applied from another server
  does not keep that server's commit id; the Outcome records that the apply path was not
  shaped for replicas. There is no patch log to rotate: each generation's `wal.log`
  records the commits since the last compaction, and the change log
  ([F06](F06-snapshots-and-point-in-time.md)) keeps per-commit changes for the
  retention window. Neither is shipped anywhere between backups.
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
  [FEATURES](../FEATURES.md#known-gaps) lists both, and "no patch logs". The `id`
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

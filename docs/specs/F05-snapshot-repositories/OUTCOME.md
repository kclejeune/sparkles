# F05 — Backup repositories: incremental backup and restore, policies, GC — Delivery record

Current delivery status is summarized in the [landing page](README.md).
The [design Outcome overview](SPEC.md#outcome) links the supported scope to this record.
The recorded dates and measurements below describe their original delivery stages.

## Historical opening status

> **Status:** implemented in part (Phase 1, most of Phase 2)
>
> **Phases:** Phase 1 shipped: repositories, incremental backups, restore, verify, the
> CLI, the server and the Backups panel. Most of Phase 2 shipped with it: lifecycle
> policies, garbage collection, locks and the full Backups page, with `gcs` and `azure` as
> experimental build features. Full backups of in-memory datasets followed. These were not
> built: "back up all datasets" as one request, the CLI's `--server` mode,
> content-defined chunking, repository copy and server backups. An optional local-key
> encrypted repository engine is now built under [F11](../F11-encryption-at-rest.md);
> local key providers, offline operator commands and trusted TOML server integration
> are also built. API-managed encrypted configuration and later encrypted phases remain open.
>
> **User docs:** [API: Backup repositories](../../API.md#backup-repositories) ·
> [Usage: Backup repositories](../../USAGE.md#backup-repositories) ·
> [Features](../../operations/README.md#operations) ·
> [Benchmarks: Backup repositories](../../benchmarks/writes/RESULTS.md#backup-repositories-105m-triples)
>
> This is the design as written before implementation. The [Outcome](SPEC.md#outcome) section at
> the end records how it landed.

## Outcome

**Delivered.** Backup repositories landed on 2026-09-30:
* the `sparkles-backup` crate, behind the `backup` cargo feature of `sparkles-server`
  (on by default), using `object_store` 0.14.2, `croner` 4 and `chrono-tz`;
* the server's `/$/repositories`, `/$/backups/{ds}` and `/$/backup-policies` routes;
* `sparkles repo` and `sparkles backup create|list|show|restore|verify|delete|policy`;
* a Backups page with Backups, Repositories, Policies and Activity tabs, plus a panel on
  the dataset page.

The repository management commands are also available under `sparkles backup repo`.
Both CLI paths use the same parser and operations.

Offline `backup policy run P --data DIR --backup-config FILE` also uses the shared
catalog policy engine. It requires an existing stopped catalog, holds its directory
lock and retains the TOML repository configuration. It resolves credentials and
optional encryption providers only for the selected repository, then passes that
opened repository to the shared engine without registering it in the catalog.
Configured repository names and persisted location/UUID identities are validated
before execution. Manual execution permits scheduler-disabled policies. A plain
worker thread runs the blocking facade while the CLI runtime services Ctrl-C;
Tokio blocking workers still carry an async runtime handle and cannot call this
facade. Results include selected datasets, unchanged skips and retention. Backup
or retention errors produce a nonzero exit status. Process-level tests cover
two selected datasets, shared run identity, unchanged skips, a held catalog lock,
missing catalogs, read-only failure reports and released repository locks.

The offline `--replace` swap holds the target's `sparkles.lock` through the store's
lock guard since roadmap item 95 (2026-10-24). It took the lock as a plain file
before, so a child forked before exec could keep the lock after the swap released it,
and a rolled-back swap could leave the original database locked. The guard unlocks the
file explicitly when the process that took it drops it, and the busy probe of
`backup restore --to` unlocks the same way.

The maintainer decided that the whole UI of §6 belongs in the first delivery, which
pulled lifecycle policies, garbage collection and lock management forward from Phase 2.
`gcs` and `azure` repositories exist as build features, untested in CI.

**Deviations from the spec.**
* **Leases hold a generation, not a commit** (decided by the maintainer). A lease keyed
  by commit number does not keep the old generation after a compaction, because the new
  generation's base covers that commit. The lease now names the generation, and
  `GET /$/history/{ds}` shows it as a `backup:<name>` hold.
* **The validation files** (`validation.json`, `validation-shapes.ttl`) are backed up
  with the other metadata files, although §2.2 had left them out. The maintainer decided
  this.
* The blob header gives the codec (raw or LZ4) and the encryption (none) a byte each,
  and the format is still 1. During an in-place restore, every route that names the
  dataset answers `503` + `Retry-After`. Verification, GC and policy runs are
  server-wide tasks, and tasks gained `queued`, `cancelled` and `DELETE /$/tasks/{id}`.
  The data-directory lock of open question 9 shipped in this delivery.
* Backups are matched to `/{ds}` by dataset id, not by name. Repositories registered
  through the API are held to operator limits in the config file: named credential
  sources, the outbound policy for S3 endpoints, and `[api] fs_roots`, which the
  maintainer decided stays optional. `--read-only` servers refuse restores and policy
  runs.

**Open questions** kept the spec's defaults. S3 tests are opt-in through
`SPARKLES_TEST_S3_ENDPOINT`, and history collection runs when a lease is released and on
an hourly scheduler tick.

**Tests.** Library and server tests use `memory://` and temporary `fs` repositories. The
UI has Playwright tests against the mock and the real server. The W3C and SHACL suites
were unchanged. A follow-up added NixOS module options with a VM round-trip test.

**Performance.** [Benchmarks: Backup repositories](../../benchmarks/writes/RESULTS.md#backup-repositories-105m-triples)
measured 10.5M quads with an `fs` repository on the same disk. A full backup took 0.56 s
(534 MB/s, against a target of < 5 s). An incremental backup after 1,000 single-quad
commits took 0.34 s and added 55.3 KB (targets < 1 s and < 200 KB). A restore with a
quick check took 0.79 s (target < 10 s), and a `data`-level verify 0.08 s. S3, cold
caches and databases larger than memory were not measured.

**Backups of in-memory datasets** were added later. An in-memory dataset is backed up
through a temporary database that `Store::memory_backup_capture` builds in
`<data>/tmp/memory-backup-*`. Under the writer lock it takes the head snapshot, then
writes it as `gen-0001` with the bulk builder, as a compaction does. The upload goes
through the normal path, and the lease of the capture removes the directory. A server
removes leftovers at start. These choices differ from the sketch in §1:
* **The dataset keeps its identity.** `clone_to` gives a copy a new id with `forkedFrom`,
  so the capture does not use it. The temporary database has the dataset's id and its
  head commit, which `gen-0001/commit.json` records with origin `memory`. Its
  `commits.bin` holds only that commit, because the commit records an in-memory dataset
  keeps are not tied to a generation on disk. The restored dataset's history therefore
  starts at the backup's commit.
* **The manifest's `dataset.type` is `mem`**, and backup summaries gained
  `dataset.type`.
* **Metadata.** The capture renders `prefixes.json`, `text.json` and `geo.json` from the
  running store. The server adds `validation.json` with the shapes or schema copy that a
  persistent dataset would keep. The ShEx guard of an in-memory dataset now keeps its
  schema text for this. `reasoning.json` follows the same rule as for a persistent
  dataset.
* **Restore** works as for any backup and creates or replaces a persistent dataset. An
  in-memory dataset cannot be replaced (`409 not-managed`).
* **Policies back up matching in-memory datasets** instead of skipping them. Each server
  start gives an in-memory dataset a new id, so retention counts the backups of each
  server run separately. The API docs advise `expireAfter` with `minCount: 0` for such
  policies.
* **Cost.** The writer lock is held only for the snapshot. The snapshot keeps the
  captured state in memory until the build ends. The temporary copy needs about as much
  disk as a compacted generation. Its build checks `--min-free-disk-mb` as it writes and
  fails with `507 insufficient-storage`. Every backup rebuilds the generation. An
  unchanged dataset gives the same index files, so the repository deduplicates them, but
  after a write most pieces differ.
* `501 backup-unsupported` is no longer returned. `POST /$/backup/{ds}` already wrote
  N-Quads dumps of in-memory datasets and is unchanged.

Tests cover the capture (content, head, id, prefixes, the text index setting, cleanup,
cancellation), a round trip through an `fs` repository with a `restore`-level verify, the
server's create, verify and restore with SHACL validation, the validation files of both
languages, and policy runs.

**Not built.** The items listed under Phases at the top were not built.

**Follow-up: Phase 3 encryption and chunking are specified in F11.** Client-side
encryption and content-defined chunking now have their own design in
[F11](../F11-encryption-at-rest.md), which replaces the sketch in §7 Phase 3. Its Phase 1
is the encrypted repository of [F11 §5](../F11-encryption-at-rest.md#5-encrypted-backup-repositories-phase-1).
Blob ids become HMAC-SHA256 under a repository key, blobs and manifests are sealed with
AES-256-GCM, and key slots wrap a repository master key. That answers open question 11.
Its Phase 2 adds FastCDC for `vocab.dat` behind the 30% gate of §5.4, which answers open
question 3, and write-only repositories with age recipients. A backup of a dataset that
is encrypted at rest carries the logical plaintext of each file, so the byte-identical
restore of §1 becomes a logically identical one for such datasets.

**Follow-up: Fuseki's `/$/backups` alias.** Fuseki routes `POST /$/backups/{ds}` to the
same action as `POST /$/backup/{ds}`, an N-Quads dump, and its clients send no body. Such a
request reached the repository API and failed with `404 no-such-repository`. Now
`POST /$/backups/{ds}` is a repository backup only when its body is JSON, by its
`application/json` content type or because it is a JSON object, and is Fuseki's dump
otherwise. Every repository backup names its `repository` in a JSON body, and the UI sends
`application/json`, so no existing request changed meaning. The other `/$/backups/{ds}…`
routes are unchanged. Moving the repository routes was rejected because the UI, the docs
and running scripts already use them, and because Fuseki has no other route under
`/$/backups/` that they would collide with.

### Roadmap follow-ups (2026-10-12)

Item 61 delivered repository controls, whole-server and multi-dataset backups, and
optional retained dataset history; item 1755 tracks the remaining FastCDC default-on
and reserved repository-zstd decisions.

`Repository::copy_to` copies backups selected by name, dataset and completion time.
The copy verifies source blobs by their content IDs and checks each complete file digest
before publishing its destination manifest. Retries compare published manifests and
check the referenced objects' presence and stored size. Copy also checks archived
destination blobs by presence and size when it reuses them for a new manifest.
Encrypted copies derive destination blob IDs from the active destination key and seal
the blobs and manifests with that key. A retry can reuse uploaded blobs and published
backups. A different backup using the same destination name fails. Copy
replans vocabulary boundaries using the destination settings. Copying from an
encrypted source to a plaintext destination requires explicit opt-in. The copy keeps
the source policy and run names. A policy with the same name in the destination can
select the copied backup for expiry. Each manifest becomes visible independently
after its own transfer completes. When the selection omits names, an unreadable
source manifest stops the scan because its dataset and completion time are unknown.

New repositories can opt in to [F11 FastCDC](../F11-encryption-at-rest.md#6-content-defined-chunking-and-write-only-repositories-phase-2)
for immutable `vocab.dat` files. The format 2 repository marker records the 1 MiB
minimum, 4 MiB target, 16 MiB maximum and NC-2 settings. The repository UUID seeds
plaintext chunking, and encrypted repositories derive the table with the active key epoch.
The manifest records `fastcdc-2016/1` on each chunked file and in its required feature
list. Older readers refuse format 2 repositories and backups requiring an unknown
chunker. Default repositories keep 32 MiB fixed pieces. Enabling FastCDC by default still
requires the measured 30% upload reduction in F11 §6.4, tracked under item 1755.

The format 2 marker can select an S3 storage class for blobs and configure Object Lock
for blobs and manifests. Before publishing a protected manifest, the repository uses
the current S3 clock to set the deadline and extends the retention of any referenced
blob that expires sooner. Metadata remains in the backend's default storage class.
Restore and copy report `archive-restore-required` when reading a blob requires a thaw.
Logical policy expiry identifies backups to delete. A protected manifest remains visible
until its storage retention or legal hold allows deletion. Garbage collection keeps referenced blobs and only
deletes specific unreferenced object versions, without governance bypass. It reports
retained blobs and records partial deletion failures so a later run can retry them.

Held leases renew every five minutes. Object stores with conditional writes update
the held version and check the lease again if the version changed. Filesystem
repositories update the original open inode, so renewal after unlink leaves the
lease path absent. Single-writer object stores check that the key exists, then
overwrite it. That check and overwrite can race with a manual lock break.
Restore and verification check the lease between batches of blob requests. They
return `repository-locked` if the lease disappears or expires, as do create and
copy before admission and GC during a sweep. Time spent suspended counts toward the
30-minute expiry.

A sweep now retires each physical blob address before its last lease check.
The [collection protocol](SPEC.md) keeps one empty marker per retired address.
A writer can store the same content under a new address while an earlier
delete or retry is still in flight. The [regressions](../../../crates/sparkles-backup/tests/gc_lease.rs)
cover lease loss during retirement, before the storage mutation and between
keys in a lazy stream. They also check copy and restore through two generations
after reopening the repository.

An admitted manifest PUT used to outlive the shared lease and publish a
reference to a collected blob. Writers now claim their addresses durably
before the final lease check. The collector reads claims before re-listing
visible manifests. The tests suspend a PUT through a full sweep and also
complete it between the claim listing and the claim read.

A gateway timeout also exposed a retry that released the claim while the
first PUT was pending. The repository now sends the manifest once. The
[S3 test](../../../crates/sparkles-backup/tests/integration/s3_controls.rs) counts
requests after a 504 response. The collection regression completes the
original PUT after another backup takes the name and is pruned.

Repository zstd remains reserved, and fixed 32 MiB chunking remains the repository
default with FastCDC vocabulary chunking opt-in. Wave D4 (`8def2b1d9`) added
reproducible measurement harnesses for both decisions (`compaction_upload_gate` in
`crates/sparkles-backup/src/chunking/gate.rs` and `repository_codec_probe` in
`crates/sparkles-backup/tests/codec_probe.rs`), while raw and LZ4 remain the active
repository codecs, readers continue to refuse the reserved zstd tag as an incompatible
format and treat invalid plaintext header bytes as corruption. Item 1755 remains open
until the F11 §6.4 / A11 10.5M-quad (1% and 10% new terms across compactions)
upload-byte measurement and comparative zstd evidence are executed and recorded. See
[X01](../X01-compression-codecs.md#remaining-codec-decisions) and
[F11 §6.4](../F11-encryption-at-rest.md#64-the-gate).

### Whole-server runs, remote CLI, repository controls and retained history (item 61)

Roadmap item 61 completed the remaining server, repository-management and retained-history
work in `4966529a1` (`3a86e00a5`, `fea5b3bce`, `4b7cbe728`, `ac36330d8`, `fea43c5a1`,
`f2d4e3b09`, `be9642618`, `79be301ee`).

* **Multi-dataset and whole-server runs.** `POST /$/repositories/{repo}/backups` accepts
  a nonempty list of distinct dataset names or `"*"`, and `POST /$/server/backups`
  defaults to all datasets while allowing an empty `datasets` list to capture server state
  alone. Both routes accept optional `name`, `includeHistory` and `note` (or `message`),
  reject unknown request fields and publish one atomic format 3 `sparkles-backup-run`
  manifest (`kind: "sparkles-backup-run"`, `format: 3`, registered as `BACKUP_RUN`) with
  each member's dataset manifest embedded inside `members`. Each dataset is captured at
  its own writer cut, sharing the journal, reasoning, validation and linked/memory
  materialization path of single-dataset backups. The outer summary reports
  `dataset.type: "persistent"`, `dataset.runKind` (`"multi"` or `"server"`),
  `dataset.name` equal to that kind and outer commit sequence `0`. Encrypted runs seal
  server files and member manifests under the same active repository key epoch.
* **Server files and the `auth.toml` boundary.** A server run captures `config.json`
  (rewritten to the captured datasets as `persistent`), `models.json`,
  `notifications.json`, `watches.json`, `resources.json`, `governance.json`,
  `connections.json`, `auth/tokens.json`, `backup/repositories.json`,
  `backup/repositories.json.<repo>.storage.json` sidecars, `backup/policies.json` and
  sealed files under `secrets/`. Legacy runs may also contain `auth/users.json` and
  `settings.json`.
  It re-reads server settings to reject a changing set and excludes sessions, device
  grants, plaintext secrets, `secrets.key` and temporary files. By default, Sparkles
  generates `<data>/secrets.key` inside `<data>` and excludes it from backups, so
  operators must keep an independent copy of `secrets.key` (or supply `--secrets-key`)
  to recover sealed secrets. Sparkles stores user definitions and access policy in the
  operator-managed `auth.toml` file passed to `sparkles serve --auth-config FILE` rather
  than in `<data>/auth/users.json`. Operators keep `auth.toml`, `--backup-config` TOML
  files, `--settings` files and repository encryption keys outside `<data>` and supply
  them separately on restore.
* Dataset manifests at formats 1 and 2 require `dataset-config/1` exactly when
  they carry additional settings from the placement registry. Four settings return
  only to the dataset quarantine. Format 3 server runs carry a checked
  `config-provenance.json` under `config-provenance/1`. Restore consumes it for
  the checklist before publication. Older runs without the feature remain readable.
  The online projection includes a digest of selected policy flags, limits and
  index defaults. Both samples must agree on the sealing keys and every archived
  sealed value must resolve to a key. Offline runs can report unknown fingerprints.
  The [recovery guide](../../deploy/backup-and-replication.md#dataset-configuration-and-recovery)
  lists the settings and the procedure for mounted volumes.
* **Offline catalog restore and `restore-paused/` quarantine.**
  `sparkles backup restore-server RUN --repo REPO --data DIR` (alias `restore-run`)
  restores a server or multi-dataset run offline into an absent or empty directory. It
  stages every file, checks each dataset and opens every restored member before
  installing the catalog. For server runs, restore moves `backup/policies.json`,
  `backup/repositories.json`, `backup/repositories.json.*.storage.json`,
  `notifications.json`, `watches.json`, `connections.json` and `models.json` under
  `restore-paused/` in the target directory so startup starts no outbound workers,
  probes or scheduled jobs. For both server and multi-dataset runs, restore also moves
  each dataset `vector.json` that configures an embedding provider to
  `restore-paused/databases/<name>/vector.json` and writes an active `vector.json` with
  embedding settings stripped before the first open. Standalone restore performs
  the same check and stores the original in the dataset's `restore-paused/vector.json`.
  Existing vector indexes remain
  searchable while startup sends no text to an embedding provider. To resume external
  work, stop the server, review destinations and credentials and move selected files
  back to their active relative paths, reinstating `models.json` before dataset
  embedding settings and each repository registration together with its storage sidecar
  before enabling policies that use it.
* **Format-3 compatibility with older releases.** Older releases accept only
  `sparkles-backup` manifests at format 1 or 2 (`422 invalid-backup`). When an older
  release opens a repository containing a format 3 run, its garbage collection stops
  safely at the first format 3 run without sweeping or deleting any member blobs,
  unfiltered repository copy stops safely because dataset and completion metadata are
  unknown, repository listing skips the unreadable run with a warning rather than
  exposing a partial view, and direct `show`, `verify` and `restore` reject it cleanly.
* **Remote backup CLI and repository management.** `--server URL` (with saved
  credentials, `--no-wait` and `--insecure`) wires `backup create`, `list`, `show`,
  `restore`, `verify` and `delete`, as well as `repo list`, `show`, `test`, `verify`,
  `copy`, `gc` and `locks`, to the server routes through the shared HTTP client.
  `sparkles repo copy SRC DST` and `POST /$/repositories/{repo}/copy` transfer verified
  backups with `names`, `dataset` and inclusive RFC 3339 `since` filters, selecting an
  entire run whenever any member matches and requiring `allowPlaintextDestination: true`
  when copying from an encrypted repository to a plaintext one. `RegisterRepositoryRequest`
  accepts `contentDefinedChunking: true` and `s3Policy` (and CLI `repo add` accepts
  `--fastcdc`, `--storage-class`, `--object-lock`, `--retention-days` and `--legal-hold`).
  Because the encrypted descriptor MAC authenticates only the descriptor and repository ID
  while the marker's storage policy and chunking fields lie outside it, these operator
  requirements persist in format 1 `backup-storage` companion sidecars (`*.storage.json`)
  outside the repository, cannot be changed by `PUT`, are removed on unregister and are
  checked against the repository marker on both fresh and cached opens. Lifecycle policy
  retention reports Object Lock-protected expiry as deferred.
* **Optional retained generations and pins (`retained-history/1`).** Setting
  `includeHistory: true` (`--include-history` / `--history`) on persistent `main`
  datasets includes `history.json` (synthesizing default format 1 metadata when absent),
  retained generation directories and generation ranges in `retained`, with
  `requires: ["retained-history/1"]`. Capture opens descriptors for all retained
  generations under the same writer cut as `CURRENT` and resamples on retries so
  concurrent collection cannot remove files during upload. Restore verifies indexes and
  replays sealed WALs one generation at a time before publication, confirms that
  restored generation ranges match the manifest and every named snapshot pin is
  reconstructable, and resumes retention expiry at the first normal open. The default
  remains a current-state backup. Because the manifest stays format 1, older releases'
  GC parses it and preserves its blobs while their validation refuses
  `retained-history/1` before extracting any files.

### Catalog recovery check

The [F8 replay](../../benchmarks/recovery/README.md#catalog-recovery) verifies
both main histories, the evidence pins, changed access and paused delivery.
It restores two standalone branch copies and replays the archived changes on
new branches at the retained forks. Standalone captures omit the jobs owner
and its settings from the active registry. Authenticated configuration history
retains its source records. Only main captures the control checkpoint.
Creation validates the complete manifest before publication. Restore-level
verification assigns standalone branches fresh identities just as automatic
restore does. Operators should run `backup verify --level restore` on each copy.

### Object Lock version visibility

Object Lock protects specific versions. A principal allowed to write a key
unconditionally can make a new version current while the protected version remains
recoverable in S3. Sparkles writes immutable keys with a create condition. Wave D4
(`8def2b1d9`) delivered the `sparkles-backup` library recovery API in
`crates/sparkles-backup/src/storage/recovery.rs` (`ProtectedVersions`,
`Repository::protected_versions`, `Repository::shadowed_objects` and
`Repository::restore_protected`), verified by `crates/sparkles-backup/tests/integration/s3_controls.rs`.
Item 1336 exposes [offline commands](../../USAGE.md#recover-protected-s3-versions)
and [server-admin routes](../../API.md#protected-s3-versions). A check validates
the pinned manifest and retained blob versions before comparing current keys.
A restore never selects data through the current manifest. The server publishes
a new dataset with a fresh identity. Offline recovery also accepts complete runs. Deployments should restrict writes to
the repository prefix and enforce the create condition on its blob and manifest keys.

### Recovery of managed definitions

In-memory clones also seed the view registry with the captured definitions.
Their paused state uses the same `cloned` reason as a persistent clone.

Roadmap item 220 landed on 2026-10-30. Backups and persistent clones carry the nested
definitions of the views of [F13](../F13-incremental-views-and-provenance.md). The
mechanism is generic over the definition kinds that `formats::DEFINITIONS` registers.
The definitions of [F22](../F22-analysis-lifecycle.md) and the settings and states of
[C22b](../C22b-report-configurations.md) do not exist yet. Each of them needs only a
registry entry, a live source and its own pause semantics when it is built.

#### Manifest entries

A definition is an entry of the manifest's `files` with the path
`views/{name}/view.json`, the kind `meta`, one blob, its size and its SHA-256. Its
`definition` member names the kind, such as `view`, and the version of the definition
file in `format`. An entry may set `required: false`. A reader that does not know such a
kind skips the entry after checking that its path is a plain relative one. A manifest
with definition entries lists `definitions` in its `requires`. The format registry lists
the entry as `backup-definition`, the features in `BACKUP_MANIFEST_FEATURES` and the
kinds in `DEFINITIONS`. An entry always holds a definition as it runs, which is format 1
for a view.

The manifest keeps `format` 1 on purpose, so a backup without views has the layout that
older releases wrote. Older releases ignore unknown members, so their garbage
collection parses such a manifest and keeps its blobs. Their validation refuses it,
because the definition path is not one of the paths they allow. Their restore therefore
refuses it before writing anything, and their verification reports the backup as
invalid. A whole-repository verification by an older release then also counts the blobs
that only such a backup references as orphans. Raising the manifest format would instead
make an older server's garbage collection stop at the first new manifest. A reader of
this release answers `422 incompatible-format` for a manifest that requires an unknown
feature, for a required definition of an unknown kind and for a definition file newer
than it reads.

#### Capture boundary

The capture reads the definitions while it holds the store's writer lock, at the same
point as the commit, the WAL length and the prefixes. The lock order is the store's
writer lock, then the store's registry of definition sources, then the view runtime's
definition snapshot. The runtime replaces that snapshot while it holds its own registry
lock after each definition change, and it never waits for the writer lock while holding
either. The snapshot is a leaf lock that is held only to clone a reference, so a capture
holds the writer lock for no longer than before. Definitions are uploaded after the lock
is released, as the data files are. A definition changed during or after the capture is
not the captured one.

A store without a live source reads the definitions from its directory under the writer
lock, while its process lock keeps other writers out. A stopped database that
`backup create --loc` opens is such a store. It records a paused definition as it would
run. Definitions that cannot be read refuse the capture rather than being left out.

After the lock is released, and before anything is uploaded or a clone writes anything,
every captured definition is checked as a restore would check it. A captured definition
must hold its running format, so a paused definition that a library caller supplies
through `Source.definitions` or its own definition source is refused as well. Under
item 442 (`8def2b1d9`), a stored `view.json` that fails validation no longer fails the
backup with `400 invalid-request`; instead, capture preserves the bytes verbatim as a
failed entry bound by its versioned SHA-256 reference so it restores paused without
blocking dataset backups or persistent clones, while unreadable files, oversized
definitions (above 1 MiB) and symlinked view directories remain refused. Defining a
view refuses a definition larger than 1 MiB, which is the limit that a restore
enforces. Backups of in-memory datasets carry their views, which their runtime keeps in
memory.

#### Restore

The manifest is validated before anything is written. Restore refuses a definition path
that is not exactly the kind's `DIR/NAME/FILE` with a valid name. It also refuses
duplicate paths, an entry that `requires` does not announce, a definition larger than
1 MiB and a definition that is not a meta file. Definition files are staged beneath the
unpublished restore directory. Each directory is created there, an existing path that
is not a plain directory is refused, and files are created with `create_new`, so nothing
is written through a link. Every blob is checked against its id and length, and every
file against its SHA-256. Each definition must then parse, carry a version that this
release reads and match the version its entry names. It must also deserialize as its
kind's schema with options that this release supports. A view's principal and stored
query are resolved when the view resumes, not at restore. A missing or corrupt blob or a
failed check removes the directory, so the dataset is never published.

#### Paused views

Each restored definition is rewritten as a paused `view.json` of format 2. That format
is format 1 with a `paused` member, which holds the reason `restored` and the time. A
clone writes the reason `cloned`. Releases from before item 220 read `view.json` only at
format 1, so they refuse a paused one. The dataset's views then do not attach there,
while its data is served, which is how an older reader refuses a newer `view.json`. An
older binary therefore never runs a view that waits for its checks, whether it opens a
restored directory, a cloned one or the original.

A paused view keeps its definition but has no circuit, runs no passes and answers reads
with `503 view-suspended`. The pause survives restarts.
`POST /$/views/{ds}/{name}/rebuild` resumes the view. The resume rewrites its
`view.json` at format 1 atomically and syncs its directory before the suspension is
lifted. A `--read-only` server refuses rebuilds with `403`, as it refuses view changes.
The view then attaches on the next round, which resolves its principal under the
server's current policy and resolves its stored query. A principal that does not exist
or a query that does not resolve leaves the view `failed`. Replacing the view's
definition also lifts the pause. Derived view checkpoints are not backed up, and a
resumed view is built from the data.

#### Clones

A persistent clone captures the definitions under the same writer lock as its snapshot.
It reads them before it takes the history lease of a shared generation, so a capture
that fails leaves no lease behind. It writes them paused and syncs the files and their
directories before it publishes `CURRENT`. `BackupCapture::write_to` syncs them the same
way. A clone of a past state carries the current definitions. In-memory clones carry the
view definitions paused, together with the stored queries that they name.

#### Remaining scope and tests

C26 jobs and outbox entries are backed up under `control/1`, while credential references
and remapping references for a clone's new identity remain with
[C26](../C26-durable-jobs-and-delivery.md).

Wave D4 (`8def2b1d9`) closed items 442, 1335 and 1737 and delivered the measurement
harnesses for item 1755:

* **Failed view preservation (item 442).** A stored `view.json` that fails validation is
  preserved byte for byte as a failed entry bound by its versioned SHA-256 reference and
  restores paused without blocking dataset backups or persistent clones. Newer definitions
  stay write-fenced through restore and clone, and unreadable files, oversized definitions
  and symlinked view directories remain refused.
* **Dataset index policy backup and restore (item 1335).** Physical backups capture the
  versioned `index-settings.json` runtime layer, verify it during restore, preserve the
  policy for future index builds and refuse unsupported policy versions before publication.
* **Create-only conformance probe, metrics and fault injection (item 1737).**
  `probe_create_only` and `Repository::check_replica_bootstrap` verify strict
  `If-None-Match: *` create-only `PUT` semantics on writable remote snapshot and
  replication stores while keeping the cached publication mode on inconclusive errors and
  reconciling ambiguous first creates by random body before cleanup. `RepoStore` records
  per-operation object-store metrics, and a backdating fault-injection store exercises
  deterministic lease and lock expiry tests in `crates/sparkles-backup/tests/integration/faults.rs`.
* **Chunking and codec measurement harnesses (item 1755, open).** Added the ignored
  `compaction_upload_gate` and `repository_codec_probe` harnesses while keeping fixed
  32 MiB chunking as the default (FastCDC opt-in) and repository zstd as a reserved
  clean refusal. Item 1755 remains open until the F11 §6.4 / A11 10.5M-quad (1% and
  10% new terms across compactions) upload-byte run and comparative zstd measurements
  are executed and recorded.

The acceptance tests cover a round trip of two views with identical rows after
resumption, the pause across a restart, a clone, an in-memory dataset and a backup
without views that keeps the older layout. They cover every refusal: traversal,
duplicates, a newer version, an unknown kind, an unknown feature, a missing blob, a
corrupt blob, a wrong digest, links during staging, schema mismatches, paused
definitions from a caller and oversized definitions at definition and backup time. They
also cover the paused format and its rewrite on resume, a read-only server's refused
rebuild and the lease after a failed clone capture. A concurrency test races a
definition change against many captures and checks that each capture holds the
definition current at its commit or the one that followed it. A failpoint test changes a
definition while the capture holds the writer lock and again after it releases the lock,
and the capture keeps the earlier definition in both cases.

### Roadmap follow-ups

#### Operations and streaming workstream

These phases belong to [ROADMAP](../../ROADMAP.md) item 467, the operations and streaming workstream. Each phase gets its own numbered item when it is ready to start.

**Restore of derived indexes.** Report time to searchable after a large restore and optionally capture or rebuild derived indexes with progress. Backups exclude them by design and the rebuild cost is unmeasured. It depends on item 61.

**GCS and Azure repositories in CI.** Test both against emulators and run S3 against MinIO on a schedule. Two advertised backends have never been tested.

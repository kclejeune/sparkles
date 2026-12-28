# A02: Self-hosted Nix binary cache (`nimbus`) all-Sparkles backend

> **Status:** specified (post-0.1.0, Wave G).
>
> **Roadmap:** [item 1826](../../ROADMAP-DETAILS.md#tier-3-big-bets) tracks post-`0.1.0`
> Wave G delivery.
>
> **Landing page:** [README.md](README.md) · **Related specs:**
> [A01](../A01-shared-entity-representation/README.md),
> [C09](../C09-dataset-access-control.md),
> [C10](../C10-write-time-validation.md),
> [C12](../C12-graph-access-control.md),
> [C16](../C16-stored-queries.md),
> [C37](../C37-otel-threat-correlation-graph/README.md),
> [F06](../F06-snapshots-and-point-in-time.md),
> [F07](../F07-path-search.md),
> [F11](../F11-encryption-at-rest.md),
> [P04](../P04-jvm-bindings/README.md),
> [P05](../P05-node-bindings.md),
> [P06](../P06-library-admin-api.md),
> [X09](../X09-group-commit-by-default.md)

## 1. Context and scope

### Problem and operational context

`nimbus` is an Attic-compatible Nix binary cache whose Cloudflare Workers deployment
stores metadata in Cloudflare D1 (SQLite) and NAR or FastCDC chunk payloads in R2.
That serverless stack fits edge deployments, while self-hosted caches hit structural
limits inherited from D1 and SQLite:

- **Relational closure maintenance overhead:** `nimbus` maintains a denormalized
  `object_ref` junction table plus a nightly `ref_sync` reconciliation pass so recursive
  SQLite CTEs can traverse closure reachability during garbage collection.
- **Batched statement constraints:** D1 caps bound parameters at 100 per statement
  (windowed by `nimbus` at `PARAM_BATCH = 99` to leave room for non-list binds, with
  `json_each` 2,000-hash windows on `get-missing-paths`) and batch size at 100
  statements (`STMT_BATCH`), forcing wide lookups, chunk staging and GC sweeps into
  multi-roundtrip SQL loops.
- **Siloed build provenance:** Nix store paths, reference closures and Ed25519 cache
  signatures (covering path, NAR hash, NAR size and direct references), together with
  optional deriver, system and principal metadata, already carry rich build provenance,
  yet storing them in relational JSON columns prevents direct graph joins against
  runtime deployments and vulnerability feeds.

Splitting metadata between SQLite for authentication and Sparkles for Nix store graphs
would introduce dual-write split-brain on cross-domain invariants that `nimbus` enforces
atomically today, including cache creation with creator grants, cache rename rewriting
exact-name grants, user deletion with `revoked_token` tombstoning and unified-endpoint
cache visibility checks. This specification defines an all-Sparkles storage backend for
self-hosted `nimbus` deployments that keeps all metadata in one Sparkles dataset while
leaving Cloudflare D1 untouched for Cloudflare Workers and R2 or S3 untouched for blob
storage.

### Goals

- **Single unified metadata database:** store every nimbus metadata entity (auth,
  groups, grants, tokens, sessions, upload leases, signing private keys, upstreams,
  caches, store paths, narinfos, FastCDC chunks, reference edges, named pins and purge
  receipts) in one Sparkles dataset partitioned into named graphs (`urn:nimbus:auth`,
  `urn:nimbus:secrets`, `urn:nimbus:store` and `urn:nimbus:cache:<name>`) with zero
  SQLite split.
- **Hot-path serving targets:** target sub-millisecond `narinfo` lookups and
  low-latency partitioned `get-missing-paths` checks (to be qualified on quiet Intel
  hardware) using parameterized stored queries ([C16](../C16-stored-queries.md)) and
  `VALUES` probes over HTTP or embedded Node and FFI bindings
  ([P05](../P05-node-bindings.md)).
- **Graph-native closure GC and inspection:** replace recursive SQLite CTEs and
  `object_ref` synchronization with direct SPARQL `nimbus:references*` reachability,
  reverse-dependency queries, per-cache unique and shared physical byte accounting, and
  named pin revision pruning.
- **Protocol and blob parity:** preserve stock Attic wire compatibility on `/_api/v1`,
  bit-identical FastCDC chunk boundaries, R2/S3 blob keys and the existing bounded
  authorization freshness and download-touch coalescing contracts.
- **Build-time SBOM bridge:** project verified Nix store closures and signed narinfo
  metadata (qualified for optional fields and canonical package identity) into build
  provenance joinable with [C37](../C37-otel-threat-correlation-graph/README.md)
  runtime deployments and CVE advisories.

### Out of scope

- **Replacing Cloudflare D1 on Cloudflare Workers:** Cloudflare Workers deployments
  continue to use D1 and the `PurgeCoordinator` Durable Object; Sparkles targets
  self-hosted Node.js or native server deployments.
- **Storing NAR or FastCDC chunk byte payloads in RDF:** object storage (S3, MinIO,
  Ceph RGW or R2) remains authoritative for compressed chunk and NAR binary payloads.
- **New native Sparkles storage or SPARQL engine features:** A02 is an application
  profile and adapter specification built strictly on existing Sparkles RDF 1.2, SHACL,
  SPARQL 1.2, MVCC and binding contracts.
- **Changing Attic or Nix client wire protocols:** stock `attic`, `nix` and `nimbus`
  CLI clients work without modification.

### Alternatives considered

- **Split SQLite (auth) and Sparkles (store graph):** keeping Better Auth tables and
  `permission_grant` rows in SQLite while moving `object`, `nar` and `chunk` into
  Sparkles avoids writing a Better Auth RDF adapter. It fails atomicity on cache rename
  (updating cache metadata and exact-name grants together), cache creation (inserting
  cache and creator full-control grant), cache destruction (removing grants and cache)
  and unified-endpoint authorization checks. All-Sparkles preserves single-commit ACID
  transactions across both domains.
- **PostgreSQL self-hosted adapter without RDF:** PostgreSQL removes D1's single-primary
  queue limit and parameter caps, and remains a viable relational option, but still
  requires recursive CTEs for closure GC, separate `object_ref` sync bookkeeping and an
  external ETL pipeline to join Nix closures with SBOM and runtime threat graphs.
- **Mirroring D1 into Sparkles asynchronously via CDC:** an async replica solves SBOM
  analytics for Workers deployments, yet leaves self-hosted deployments maintaining two
  databases and does not simplify closure GC or high-throughput writes. Phase 4's SBOM
  mapping still supports optional export from Workers deployments, while self-hosted
  deployments run directly on Sparkles.

## 2. Architecture and data model

### Unified named-graph topology

How does a self-hosted `nimbus` server coordinate authentication, cache administration,
closure GC and binary chunk storage without a second metadata database? One Sparkles
dataset owns all structured metadata across domain-scoped named graphs, while S3 or R2
owns opaque chunk payloads.

```mermaid
flowchart LR
    Clients["nix, attic, nimbus CLI & Admin UI"] --> NimbusSrv["Self-Hosted nimbus Server"]
    NimbusSrv --> Adapter["nimbus Storage Adapter"]
    NimbusSrv --> Blobs["S3 / R2 Chunk & NAR Blob Store"]

    Adapter -->|"/{ds}/sparql, /{ds}/update, /api/v1/datasets/{ds}/... or embedded sparkles-ffi/node"| Sparkles["Sparkles Dataset (Single Writer MVCC)"]

    Sparkles --> GAuth["urn:nimbus:auth (users, groups, grants, tokens, leases)"]
    Sparkles --> GSecrets["urn:nimbus:secrets (Ed25519 cache private keys)"]
    Sparkles --> GStore["urn:nimbus:store (NARs, FastCDC chunks, upstreams)"]
    Sparkles --> GCache["urn:nimbus:cache:<name> (objects, public keys, references, pins)"]

    GCache -.->|"Phase 4: Build-time SBOM join"| C37["C37 Threat Correlation Graph"]
```

Keeping auth, signing secrets and cache graphs inside one Sparkles dataset allows a
single SPARQL Update transaction to mutate `urn:nimbus:auth`, `urn:nimbus:secrets` and
`urn:nimbus:cache:<name>` atomically, while [C12](../C12-graph-access-control.md) graph
grants keep `urn:nimbus:auth` and `urn:nimbus:secrets` strictly service-only and
unreadable to cache-read tokens or SBOM and C37 analysts.

### Nix store, closure and auth RDF schema

The profile uses the `nimbus:` namespace (`urn:nimbus:schema:`). Every table from the
existing nimbus SQLite and Drizzle schemas (`web/schema/schema.sql` and
`web/src/lib/server/db/schema.ts`) maps deterministically to typed RDF resources across
four named-graph zones.

| Named graph | Owned entities | Key invariants |
|---|---|---|
| `urn:nimbus:auth` | Users, sessions, OAuth accounts, verification records, bootstrap latch, groups, grants, API tokens, revoked tombstones, device auth, audit log, server config | Singleton bootstrap latch; revocation tombstones written atomically on user delete; hashed tokens only; service-only C12 access |
| `urn:nimbus:secrets` | Ed25519 cache signing private keys (envelope-encrypted when configured), keyed by cache IRI | Strict service-only C12 access; never granted to analysts or cache-read tokens; mutated atomically with cache lifecycle |
| `urn:nimbus:store` | Content-addressed NARs, FastCDC chunks, ordered chunk references, chunk repair receipts, upstream registry, cached upstream verdicts, daily ingest rollups | Unique `(chunk_hash, compression)` identity; explicit upload leases, `D` deletion claims and `heldAt` timestamps; unique upstream URL trust |
| `urn:nimbus:cache:<name>` | Cache configuration, Ed25519 public verification key, store-path objects, direct reference edges, named pins, GC roots, per-cache upstream overrides, broken-reference tracking, purge receipts | Direct `nimbus:references` edges; public verification key only (no private keys); priority, visibility, retention and detached markers |

The TriG fragment below illustrates how a cache object, its content-addressed NAR,
FastCDC chunk reference, isolated signing private key and auth grant align across the
four zones:

```trig
PREFIX nimbus: <urn:nimbus:schema:>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>

GRAPH <urn:nimbus:auth> {
  <urn:nimbus:grant:g1> a nimbus:PermissionGrant ;
      nimbus:subject <urn:nimbus:group:ci-builders> ;
      nimbus:cachePattern "main" ;
      nimbus:actions "r,w,d" .
}

GRAPH <urn:nimbus:secrets> {
  <urn:nimbus:cache:main> nimbus:signingPrivateKey "enc:v1:..." .
}

GRAPH <urn:nimbus:store> {
  <urn:nimbus:nar:sha256:aa12...> a nimbus:Nar ;
      nimbus:state "V" ;
      nimbus:narSize 4194304 ;
      nimbus:fileSize 1258291 ;
      nimbus:compression "zstd" ;
      nimbus:hasChunkRef [
          nimbus:seq 0 ;
          nimbus:chunk <urn:nimbus:chunk:zstd:bb34...>
      ] .
}

GRAPH <urn:nimbus:cache:main> {
  <urn:nimbus:cache:main> a nimbus:Cache ;
      nimbus:publicKey "main:AbCdEf..." .

  <urn:nimbus:path:0abc1234...> a nimbus:StoreObject ;
      nimbus:storePath "/nix/store/0abc1234...-openssl-3.3.2" ;
      nimbus:nar <urn:nimbus:nar:sha256:aa12...> ;
      nimbus:deriver "1def5678...-openssl-3.3.2.drv" ;
      nimbus:references <urn:nimbus:path:9xyz9876...> ;
      nimbus:source "push" ;
      nimbus:createdAt "2026-12-28T15:00:00Z"^^xsd:dateTime .
}
```

- **Direct reference edges:** each store-path object asserts `nimbus:references` triples
  pointing directly to target store-path IRIs. Dangling references to upstream or
  absent paths require no separate `object_ref` sync pass or nullable child key because
  local presence is decided by whether the target path has an object node in that cache
  graph.
- **Upload leases, chunk staging and deletion claims:** chunk staging preserves
  `nimbus`'s two-phase state machine (`P` pending, `V` valid, `D` claimed for deletion)
  and explicit lease tracking (`nimbus:heldAt` and per-upload holder tokens) in
  `urn:nimbus:store` before any S3 or R2 PUT. Identical valid (`V`) chunks or pending
  (`P`) chunks with matching `(fileHash, fileSize)` share holds across concurrent
  uploads, whereas a live `P` chunk with different compressed bytes (conflicting
  encoder) or a freshly claimed `D` chunk (`heldAt` younger than one hour) is rejected
  until published or aged out. Taking over an unheld or stale `P` chunk or an aged `D`
  chunk (`heldAt` older than one hour) rewrites the chunk metadata to a fresh `P` lease
  and journals the displaced `oldKey` in `nimbus:ChunkRepair` in the same SPARQL Update
  commit for deferred blob retirement.
- **SHACL write constraints:** Phase 1 delivers a versioned SHACL shapes graph enforced
  through [C10](../C10-write-time-validation.md) for admin and schema mutations and in
  adapter tests. Shapes enforce valid NAR and chunk state codes, non-negative byte
  counts, broken-purge day bounds (1 to 3,650), non-empty public and private signing
  key bindings across `urn:nimbus:cache:<name>` and `urn:nimbus:secrets`, reserved
  cache name exclusion (`nar`, `nix-cache-info`, `gc`) and the singleton bootstrap
  latch.

### Storage adapter and hot-path query contracts

The nimbus server modules (`cache/db.ts`, `cache/upload.ts`, `cache/missing-paths.ts`,
`cache/gc.ts`, `cache/proxy.ts` and `db/queries.ts`) sit behind a backend-agnostic
storage interface with two implementations: the existing D1 adapter for Cloudflare
Workers and the Sparkles adapter for self-hosted deployments.

- **Transport modes:** the Sparkles adapter supports an in-process embedded transport
  via `sparkles-node` ([P05](../P05-node-bindings.md)) or `sparkles-ffi` for
  single-node servers with zero HTTP serialization overhead, plus an HTTP transport
  using dataset-qualified Sparkles routes (`/{ds}/sparql`, `/{ds}/update`,
  `/api/v1/datasets/{ds}/stored-queries/{name}/run` and `/api/v1/datasets/{ds}/...`
  admin routes) for stateless multi-frontend deployments backed by one Sparkles primary
  and optional [F10](../F10-replication.md) read replicas.
- **Hot-path `get-missing-paths`, upstream verdicts and `narinfo` serving:** the
  external `POST /_api/v1/get-missing-paths` handler preserves `nimbus`'s
  `MAX_MISSING_PATHS = 50,000` input limit (`413` above 50,000, deduplicating valid
  32-character nixbase32 hashes) and internally partitions large requests into bounded
  [C16](../C16-stored-queries.md) stored-query `VALUES` batches (up to 4,096 hashes per
  call, well within C16's 10,000-value list parameter ceiling) without D1's
  100-parameter statement cap (`PARAM_BATCH = 99`) or `json_each` workarounds.
  Preflight filtering preserves `ignore_upstream_cache_filter`, per-cache upstream
  modes (`off`, `redirect`, `persist`) and the three-state cached verdict model in
  `urn:nimbus:store` (`PRESENT`, `ABSENT`, `UNPERSISTABLE`): `PRESENT` filters paths
  for both `redirect` and `persist` upstreams within the upstream's TTL (default 7
  days); `UNPERSISTABLE` filters paths for `redirect` upstreams only and reports them
  missing for `persist` upstreams so pushes store them natively; `ABSENT` rechecks
  after 24 hours; and probe failures, timeouts, rate-limit refusals or cooldowns never
  cache false `ABSENT` verdicts. Single-path `narinfo` lookups fetch the object, NAR
  metadata, signatures and direct references in one indexed query targeting
  sub-millisecond server execution time.
- **Atomic cross-graph mutations:** cache creation (including private key insertion in
  `urn:nimbus:secrets`), cache rename (rewriting exact-name grant patterns and secret
  bindings alongside the cache graph), cache destruction and user deletion (inserting
  `revoked_token` tombstones while removing API tokens and user nodes) each execute in
  one SPARQL Update commit.
- **Download-touch coalescing:** the existing `TOUCH_GRANULARITY_MS` coalescing window
  stays in force so repeated NAR downloads update `nimbus:lastAccessedAt` at most once
  per window under [X09](../X09-group-commit-by-default.md) group commit.

### Closure-aware GC, unified proxy and SBOM bridge

Graph storage expresses nimbus closure maintenance and reverse-dependency inspection as
declarative SPARQL queries without `ref_sync` watermarks or recursive SQLite CTEs.
The retention cutoff is computed identically to `nimbus` (`now - retentionDays * 86400s
- 2 * TOUCH_GRANULARITY_MS`) and passed as an optional [C16](../C16-stored-queries.md)
`dateTime` scalar parameter (`retentionCutoff`, `required: false`, no default). C16
substitutes supplied bindings across the query algebra via
`QueryOptions::initial_bindings` and leaves `?retentionCutoff` unbound when expiry is
disabled (`retentionDays` is `0` or `null`):

```sparql
PREFIX nimbus: <urn:nimbus:schema:>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>

# Reachable closure retained by pins and fresh non-detached objects in one cache.
# C16 binds ?retentionCutoff as an optional dateTime parameter (required: false),
# leaving it unbound when retentionDays is 0 or null.
SELECT DISTINCT ?reachable
WHERE {
  GRAPH <urn:nimbus:cache:main> {
    {
      ?root a nimbus:GcRoot ;
            nimbus:pinsPath ?start .
    }
    UNION
    {
      ?start a nimbus:StoreObject ;
             nimbus:createdAt ?createdAt .
      OPTIONAL { ?start nimbus:lastAccessedAt ?lastAccessedAt . }
      FILTER NOT EXISTS { ?start nimbus:detachedAt ?d }
      FILTER (
        !BOUND(?retentionCutoff)
        || ?createdAt >= ?retentionCutoff
        || (BOUND(?lastAccessedAt) && ?lastAccessedAt >= ?retentionCutoff)
      )
    }
    ?start nimbus:references* ?reachable .
  }
}
```

- **Graph-native closure reachability GC and concurrent protection rechecks:** when
  `retentionDays` is `0` or `null`, `!BOUND(?retentionCutoff)` treats every
  non-detached object as fresh so only unreachable detached objects (and optional
  size-budget victims) are eligible. For large caches, the adapter restricts traversal
  to the candidate subgraph of detached and expired-attached objects (mirroring
  `gc.ts`'s `UNREACHABLE_SQL`) rather than scanning the entire live graph. Because
  reachability scans run against an MVCC read snapshot while uploads, download touches,
  re-pushes, pin creations and cache retention-policy edits continue, each bounded
  deletion commit rechecks every candidate page against live graph state before
  deleting. The recheck verifies that the cache's live retention policy still matches
  the sweep's policy so increasing or disabling retention during a paginated sweep
  invalidates the previous cutoff and saved progress (matching `gc.ts`'s
  policy-guarded sweep resumption), that `createdAt`, `lastAccessedAt` and `detachedAt`
  still match the snapshot, and that neither the candidate nor any transitive ancestor
  acquired a `nimbus:GcRoot` pin, fresh access timestamp, re-attachment or new live
  referrer (and for size eviction, rechecking the full selected closure). Any
  concurrently protected object and its transitive descendants are excluded, multi-page
  sweeps and eviction stop to discard saved progress and recompute on retention-policy
  or protection changes, and a replay-safe `nimbus:PathPurge` receipt is journaled in
  the same commit before orphan NAR reclamation, orphan chunk claims and S3 or R2
  deletion.
- **Named pin revision pruning and reverse dependencies:** named pins prune revisions
  past their revision-count and age limits before closure evaluation. Reverse-dependency
  inspection runs a single property-path query (`?dependent nimbus:references+ ?target`)
  identifying every pin or top-level derivation keeping a store path alive, while
  per-cache storage accounting separates unique physical chunk bytes from bytes shared
  across sibling caches.
- **Unified proxy endpoint resolution:** root-level proxy requests resolve candidate
  caches across all cache graphs in one query filtered by public visibility or caller
  pull grants, ordered deterministically by ascending priority and cache name to match
  `pickReadableWinner`.
- **Build-time SBOM and C37 threat-graph bridge (Phase 4):** every valid cached store
  object records `storePath`, `narHash`, `narSize` and direct `references`, whereas
  `deriver`, `system`, `ca` (content-addressed digest) and `createdBy` (pushing
  principal, absent on pull-through ingests) are optional nullable fields in `nimbus`'s
  schema (`web/schema/schema.sql`) and `sigs` may be empty or outside the trusted key
  set. Furthermore, Nix's Ed25519 signature fingerprint
  (`1;<storePath>;<narHash-base32>;<narSize>;<references>`) authenticates only store
  path, NAR hash, NAR size and direct references; it does not attest `deriver`,
  `system`, `ca`, `createdBy` or backported package patches. Phase 4 therefore omits
  absent optional fields without synthesizing placeholders, tags every projected
  `sec:Artifact` with signature verification and attribution status (`verified-signature`,
  `unverified-signature`, `unsigned`, `pullthrough-unattributed`) using RDF 1.2
  annotations and [C25](../C25-evidence-and-assessments.md) evidence records, and
  requires verified Ed25519 signatures against trusted cache keys plus explicit
  CycloneDX/SPDX or verified derivation package identity bindings (`pkg:nix/...` PURL
  and patch metadata) before emitting high-confidence OSV/NVD advisory matches in
  [C37](../C37-otel-threat-correlation-graph/README.md). Heuristic matches derived only
  from store-path basenames are segregated as unverified low-confidence C25 claims.

## 3. Operations, security and rollout

### Security, authorization and concurrency invariants

- **Strict graph isolation and verification:** in HTTP mode, `nimbus` uses a dedicated
  internal service principal granted read/write access to `urn:nimbus:auth` and
  `urn:nimbus:secrets`, while read-only SBOM and C37 consumers receive
  [C12](../C12-graph-access-control.md) read grants restricted strictly to
  `urn:nimbus:cache:<name>` graphs and non-secret `urn:nimbus:store` metadata. Ed25519
  cache signing private keys live exclusively in `urn:nimbus:secrets` (never in
  `urn:nimbus:cache:<name>`), and user sessions, OAuth tokens and password hashes stay
  in `urn:nimbus:auth`. Automated integration tests and startup policy self-checks
  verify isolation by confirming that direct reads of `urn:nimbus:secrets` and
  `urn:nimbus:auth` by analyst and C37 principals return HTTP 403 or zero triples
  (404 on Graph Store Protocol graph reads), and that dataset-wide
  `SELECT * WHERE { GRAPH ?g { ?s ?p ?o } }` queries return triples from authorized
  `urn:nimbus:cache:<name>` and `urn:nimbus:store` graphs while omitting
  `urn:nimbus:secrets` and `urn:nimbus:auth` per [C12](../C12-graph-access-control.md).
- **Encryption at rest:** self-hosted deployments storing Ed25519 signing private keys
  in `urn:nimbus:secrets` and OAuth tokens in `urn:nimbus:auth` can enable
  [F11](../F11-encryption-at-rest.md) encrypted backups (and live-dataset encryption in
  `0.2.0`) alongside application-level envelope encryption for secret literals.
- **Token revocation and bootstrap safety:** deleting a user writes revocation
  tombstones in the same Sparkles commit that deletes API tokens and the user node,
  preventing deleted users' stateless Attic JWTs from reverting to untracked valid
  tokens. The bootstrap singleton latch remains atomic and irreversible through normal
  API paths.
- **Concurrent uploads, held NARs and external blob-deletion coordination:** Sparkles
  MVCC snapshots let concurrent `narinfo` reads, `get-missing-paths` probes and GC
  reachability scans run without blocking upload commits, but conditional RDF updates
  (`FILTER NOT EXISTS`) alone cannot serialize external S3 or R2 object-store
  operations. The adapter therefore preserves `nimbus`'s GC mutex and two-phase
  deletion claim and takeover protocol (`web/src/lib/server/cache/db.ts` and `gc.ts`):
  1. Before reaping unreferenced rows, orphan cleanup recovers leaked upload holds
     whose `nimbus:heldAt` is missing or older than one day on unreferenced NARs and
     chunks so crashed requests cannot strand garbage indefinitely. Orphan reaping
     then skips any NAR or chunk with active upload holds (`nimbus:holder`) or
     referencing objects/`chunkref`s, and enforces the one-hour creation grace period
     on both orphan NARs (deleting `chunkref` links and NAR nodes only when
     `createdAt` is older than one hour) and orphan chunks so in-flight uploads and
     staged CDC chunks remain protected until completion.
  2. Before issuing S3 or R2 `DELETE` calls, GC atomically claims eligible orphan
     chunks in `urn:nimbus:store` by setting `nimbus:state "D"` and stamping
     `nimbus:heldAt`, and deletes chunk metadata only after object-store deletion
     succeeds.
  3. Concurrent `stageChunk` calls refuse to share or overwrite a freshly claimed `"D"`
     chunk (`heldAt` younger than one hour) or a live `"P"` chunk with conflicting
     compressed bytes, while sharing `"V"` chunks and byte-identical `"P"` chunks via
     per-upload lease tokens.
  4. If an S3 or R2 delete fails or a reaper crashes, `"D"` chunks whose `heldAt` ages
     past one hour (like unheld or stale `"P"` chunks) can be taken over atomically by
     a subsequent upload, rewriting chunk metadata to `"P"` and journaling the
     displaced `oldKey` in `nimbus:ChunkRepair` in the same transaction for deferred
     blob retirement.

### Phased rollout and scope commitment

All four phases are post-`0.1.0` Wave G work under
[roadmap item 1826](../../ROADMAP-DETAILS.md#tier-3-big-bets).

| Component | Target phase | Scope commitment |
|---|---|---|
| `urn:nimbus:*` RDF vocabulary, named-graph schema (`auth`, `secrets`, `store`, `cache`) and SHACL shapes | Phase 1 | Post-0.1.0 (Wave G) |
| `nimbus` storage interface extraction and Sparkles adapter (HTTP + embedded `sparkles-node`/`sparkles-ffi`) | Phase 2 | Post-0.1.0 (Wave G) |
| Graph-native `references*` closure GC, unified proxy queries, reverse-dependency and byte-accounting routes | Phase 3 | Post-0.1.0 (Wave G) |
| Nix derivation to `sec:` SBOM projection and [C37](../C37-otel-threat-correlation-graph/README.md) threat-graph join | Phase 4 | Post-0.1.0 (Wave G) |
| Optional one-way D1-to-Sparkles SBOM export for Cloudflare Workers deployments | Deferred | Wave G follow-up after Phase 4 |

Rollout keeps `nimbus`'s D1 adapter untouched for Cloudflare Workers. Self-hosted
deployments select the backend via `STORAGE_BACKEND=sparkles` under an explicit
cutover and rollback contract:

- **Pre-cutover import and read-only boundary:** quiesce SQLite writes during a brief
  maintenance window, export a consistent SQLite snapshot, import it into
  `urn:nimbus:*` graphs, and pass automated parity checks (object counts, store-path
  hashes, grants, signing keys, pins and sampled closures) before enabling writes on
  Sparkles. Reverting directly to the untouched pre-migration SQLite snapshot is valid
  only while Sparkles has accepted zero live writes (read-only shadow or canary mode).
- **Blob-retention grace window (deferred blob GC):** during a configured post-cutover
  soak period (default 7 days), physical S3 or R2 blob deletion is suspended (GC runs
  in dry-run or defers blob retirement into a hold queue without calling object-store
  `DELETE`). Every blob referenced by the pre-migration SQLite snapshot therefore stays
  intact throughout the rollback window.
- **Post-cutover rollback reconciliation:** once Sparkles has accepted live writes,
  reverting directly to the pre-migration SQLite snapshot is prohibited because it
  would discard new store paths, pins, cache mutations and `revoked_token` tombstones.
  Rolling back within the blob-retention grace window requires placing Sparkles-backed
  `nimbus` in read-only mode, running the reverse Sparkles-to-SQLite export and
  post-cutover metadata reconciliation tool (verifying parity on objects, NARs, chunks,
  pins, grants and revocation tombstones), and switching traffic back to the reconciled
  SQLite database. Unreferenced post-cutover blobs left in S3 or R2 are reclaimed
  normally after physical blob GC resumes following stabilization.

### Acceptance examples

- **A1 (SHACL schema integrity):** Attempting to commit a NAR with an invalid state
  code, a reserved cache name (`gc` or `nar`), a duplicate chunk key with conflicting
  size, or a broken-purge day count outside 1 to 3,650 is rejected before commit with a
  structured SHACL report.
- **A2 (Hot-path query latency and large `get-missing-paths` parity):** On a seeded
  100,000-store-path cache with 500,000 `nimbus:references` edges on one quiet Intel
  host, embedded `sparkles-node` meets the design target of p95 `narinfo` lookups under
  1 ms and 500-hash `get-missing-paths` batches under 5 ms, while a 50,000-hash
  `get-missing-paths` request succeeds via internal partitioning and 50,001 hashes
  returns HTTP 413.
- **A3 (Atomic cache rename and grant consistency):** Renaming a cache while concurrent
  clients query and push updates the cache metadata graph, `urn:nimbus:secrets` key
  binding and exact-name `permission_grant` records in one commit, leaving zero
  orphaned grants or intermediate split-brain states.
- **A4 (User deletion and token tombstoning):** Deleting a user with active Attic JWTs
  removes the `user`, `session` and `api_token` records and inserts `revoked_token`
  tombstones in one atomic commit; subsequent requests presenting those JWTs fail
  authorization immediately after the bounded memo window.
- **A5 (Graph-native closure GC, freshness, concurrent recheck and claim parity):**
  Marking a root object detached while a pinned object or a recently downloaded
  (`lastAccessedAt >= ?retentionCutoff`) ancestor reaches it through a 12-hop
  `nimbus:references*` chain preserves the entire transitive closure during GC; setting
  `retentionDays` to `0` or `null` expires no non-detached object; concurrently pinning,
  touching, re-pushing a candidate or increasing/disabling cache retention during a
  paginated GC sweep protects affected objects and invalidates the previous cutoff in
  the deletion recheck commit; and orphan cleanup preserves the one-hour orphan NAR and
  chunk creation grace periods, recovers leaked holds older than one day, and claims
  `state = "D"` before S3/R2 deletion while respecting active leases and one-hour stale
  takeover.
- **A6 (Reverse-dependency and byte accounting):** Querying a shared library store path
  returns every transitive dependent and protecting `gc_root` across the cache, and
  per-cache storage accounting separates unique physical chunk bytes from bytes shared
  with sibling caches with exact parity against raw `chunk.fileSize` sums.
- **A7 (Unified proxy resolution and ACL filtering):** A root-proxy request for a hash
  present in one private high-priority cache (priority 20) and one public lower-priority
  cache (priority 40) serves the public cache to an anonymous client and the private
  cache to a client whose token holds pull permission on it.
- **A8 (Verified SBOM correlation and secret-graph isolation):** Projecting a signed
  Nix closure whose Ed25519 signature verifies against a trusted cache key and whose
  SBOM metadata maps an OpenSSL store path to a canonical `sec:Component` joins with an
  OSV advisory and a runtime deployment in
  [C37](../C37-otel-threat-correlation-graph/README.md) within one SPARQL query; an
  unsigned or pull-through object with null `deriver`/`createdBy` omits missing fields
  and emits only an unverified C25 claim; and the analyst principal receives HTTP 403
  or zero triples on targeted reads of `urn:nimbus:auth` and `urn:nimbus:secrets`, while
  dataset-wide `GRAPH ?g` queries return authorized `urn:nimbus:cache:<name>` and
  `urn:nimbus:store` triples with `urn:nimbus:auth` and `urn:nimbus:secrets` absent.

### Open questions

- **Embedded `sparkles-node` vs. HTTP sidecar default:** benchmark single-process
  embedded `sparkles-node` against loopback HTTP sidecar deployment in self-hosted
  nimbus under concurrent chunked uploads to pick the default self-hosted topology
  (owner: nimbus and Node bindings maintainer).
- **Download-touch write rate under group commit:** verify whether the existing
  `TOUCH_GRANULARITY_MS` window stays optimal for Sparkles delta compaction or benefits
  from batching `lastAccessedAt` updates in 5 s intervals (owner: storage and nimbus
  maintainer).
- **Optional `.drv` graph ingestion depth:** decide in Phase 4 whether build-time SBOM
  correlation indexes only runtime `narinfo` references and deriver names or optionally
  parses full `.drv` build-input graphs for build-tool supply-chain audits (owner: A02
  and C37 maintainers).

## Provenance

This design builds on [A01](../A01-shared-entity-representation/SPEC.md),
[C09](../C09-dataset-access-control.md), [C10](../C10-write-time-validation.md),
[C12](../C12-graph-access-control.md), [C16](../C16-stored-queries.md),
[C37](../C37-otel-threat-correlation-graph/SPEC.md),
[F06](../F06-snapshots-and-point-in-time.md), [F10](../F10-replication.md),
[F11](../F11-encryption-at-rest.md), [P05](../P05-node-bindings.md),
[P06](../P06-library-admin-api.md) and [X09](../X09-group-commit-by-default.md),
together with the following Sparkles and `nimbus` sources:

| Component | Source reference | Role in design |
|---|---|---|
| Sparkles Node.js embedded binding | `crates/sparkles-node/src/lib.rs`, `crates/sparkles-node/src/txn.rs` | In-process embedded storage transport |
| Sparkles FFI and C API | `crates/sparkles-ffi/src/lib.rs`, `crates/sparkles-ffi/src/query.rs` | Native library transport option |
| Sparkles HTTP SPARQL and SHACL guard | `crates/sparkles-http/src/sparql.rs`, `crates/sparkles-shacl/src/guard.rs` | Remote transport and write-time constraints |
| `nimbus` Attic metadata schema | `nimbus` repository: `web/schema/schema.sql` | Cache, NAR, chunk, pin, upstream and purge entities |
| `nimbus` admin and auth schema | `nimbus` repository: `web/src/lib/server/db/schema.ts` | User, session, group, grant, token and audit entities |
| `nimbus` serving, GC and proxy logic | `nimbus` repository: `web/src/lib/server/cache/db.ts`, `gc.ts`, `proxy.ts`, `missing-paths.ts`, `upload.ts` | Query, upload-lease, closure-GC and proxy parity contracts |

External protocol references are the Nix binary cache (`nix-cache-info`, `.narinfo`,
NAR and Ed25519 signing) specification, the Attic v1 binary-cache API, FastCDC
content-defined chunking, Better Auth adapter contracts, Package URL (`pkg:nix`),
CycloneDX 1.5+ and SPDX 2.3/3.0. No external implementation code is copied into this
design.

## Outcome

This specification is adopted as [A02](README.md) for post-`0.1.0` Wave G (`specified`)
and tracked under [roadmap item 1826](../../ROADMAP-DETAILS.md#tier-3-big-bets). No
`nimbus` RDF ontology resource, SHACL shapes graph, storage adapter or SBOM bridge has
been implemented.

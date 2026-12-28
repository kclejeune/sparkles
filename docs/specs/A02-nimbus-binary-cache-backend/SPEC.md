# A02: Self-hosted Nix binary cache (`nimbus`) all-Sparkles backend

> **Status:** specified (post-0.1.0, Wave G).
>
> **Roadmap:** [item 1826](../../ROADMAP-DETAILS.md#tier-3-big-bets) tracks post-`0.1.0`
> Wave G delivery so this work does not expand or delay `v0.1.0-rc.1`.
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
- **Batched statement constraints:** D1 caps bound parameters at 99 (`PARAM_BATCH`) and
  batch size at 100 statements (`STMT_BATCH`), forcing wide `get-missing-paths` checks,
  chunk staging and GC sweeps into multi-roundtrip SQL loops.
- **Siloed build provenance:** Nix store paths, reference closures, deriver links and
  Ed25519 cache signatures already form a cryptographically verified build-time SBOM
  graph, yet storing them in relational JSON columns prevents direct graph joins against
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
  groups, grants, tokens, sessions, upload leases, upstreams, caches, store paths,
  narinfos, FastCDC chunks, reference edges, named pins and purge receipts) in one
  Sparkles dataset partitioned into named graphs (`urn:nimbus:auth`, `urn:nimbus:store`
  and `urn:nimbus:cache:<name>`) with zero SQLite split.
- **Sub-millisecond hot-path serving:** sustain sub-millisecond `narinfo` lookups and
  batched `get-missing-paths` checks using parameterized stored queries
  ([C16](../C16-stored-queries.md)) and `VALUES` probes over HTTP or embedded Node and
  FFI bindings ([P05](../P05-node-bindings.md)).
- **Graph-native closure GC and inspection:** replace recursive SQLite CTEs and
  `object_ref` synchronization with direct SPARQL `nimbus:references*` reachability,
  reverse-dependency queries, per-cache unique and shared physical byte accounting, and
  named pin revision pruning.
- **Protocol and blob parity:** preserve stock Attic wire compatibility on `/_api/v1`,
  bit-identical FastCDC chunk boundaries, R2/S3 blob keys and the existing bounded
  authorization freshness and download-touch coalescing contracts.
- **Build-time SBOM bridge:** expose stored Nix closures, derivers, content-addressed
  hashes and Ed25519 cache signatures as build provenance directly joinable with
  [C37](../C37-otel-threat-correlation-graph/README.md) runtime deployments and CVE
  advisories.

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
- **Release `0.1.0` blocking scope:** all phases of A02 are scoped to post-`0.1.0` Wave
  G and add zero prerequisites to `v0.1.0-rc.1`.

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

    Adapter -->|"HTTP /api/v1 & SPARQL or embedded sparkles-ffi/node"| Sparkles["Sparkles Dataset (Single Writer MVCC)"]

    Sparkles --> GAuth["urn:nimbus:auth (users, groups, grants, tokens, leases)"]
    Sparkles --> GStore["urn:nimbus:store (NARs, FastCDC chunks, upstreams)"]
    Sparkles --> GCache["urn:nimbus:cache:<name> (objects, references, pins, roots)"]

    GCache -.->|"Phase 4: Build-time SBOM join"| C37["C37 Threat Correlation Graph"]
```

Keeping auth and cache graphs inside one Sparkles dataset allows a single SPARQL Update
transaction to mutate `urn:nimbus:auth` and `urn:nimbus:cache:<name>` atomically, while
[C12](../C12-graph-access-control.md) graph grants prevent cache-read service tokens or
SBOM analysts from reading secrets or sessions in `urn:nimbus:auth`.

### Nix store, closure and auth RDF schema

The profile uses the `nimbus:` namespace (`urn:nimbus:schema:`). Every table from the
existing nimbus SQLite and Drizzle schemas (`web/schema/schema.sql` and
`web/src/lib/server/db/schema.ts`) maps deterministically to typed RDF resources across
three named-graph zones.

| Named graph | Owned entities | Key invariants |
|---|---|---|
| `urn:nimbus:auth` | Users, sessions, OAuth accounts, verification records, bootstrap latch, groups, grants, API tokens, revoked tombstones, device auth, audit log, server config | Singleton bootstrap latch; revocation tombstones written atomically on user delete; hashed tokens only |
| `urn:nimbus:store` | Content-addressed NARs, FastCDC chunks, ordered chunk references, chunk repair receipts, upstream registry, cached upstream verdicts, daily ingest rollups | Unique `(chunk_hash, compression)` identity; explicit upload leases and timestamps; unique upstream URL trust |
| `urn:nimbus:cache:<name>` | Cache configuration, store-path objects, direct reference edges, named pins, GC roots, per-cache upstream overrides, broken-reference tracking, purge receipts | Direct `nimbus:references` edges; cache Ed25519 keypair, priority, visibility, retention and detached markers |

The TriG fragment below illustrates how a cache object, its content-addressed NAR,
FastCDC chunk reference and auth grant align across the three zones:

```turtle
PREFIX nimbus: <urn:nimbus:schema:>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>

GRAPH <urn:nimbus:auth> {
  <urn:nimbus:grant:g1> a nimbus:PermissionGrant ;
      nimbus:subject <urn:nimbus:group:ci-builders> ;
      nimbus:cachePattern "main" ;
      nimbus:actions "r,w,d" .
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
- **Upload leases and chunk staging:** chunk staging writes a pending chunk node with
  an explicit lease timestamp (`nimbus:heldAt`) and holder set in `urn:nimbus:store`
  before the S3 or R2 upload. One SPARQL Update commit publishes the valid chunk, NAR,
  ordered chunk references and cache object together, preserving the stale-hold
  takeover rule (reclaiming unheld pending chunks or holds older than one hour) without
  race-prone integer decrement retries.
- **SHACL write constraints:** Phase 1 delivers a versioned SHACL shapes graph enforced
  through [C10](../C10-write-time-validation.md) for admin and schema mutations and in
  adapter tests. Shapes enforce valid NAR and chunk state codes, non-negative byte
  counts, broken-purge day bounds (1 to 3,650), non-empty signing keys, reserved cache
  name exclusion (`nar`, `nix-cache-info`, `gc`) and the singleton bootstrap latch.

### Storage adapter and hot-path query contracts

The nimbus server modules (`cache/db.ts`, `cache/upload.ts`, `cache/missing-paths.ts`,
`cache/gc.ts`, `cache/proxy.ts` and `db/queries.ts`) sit behind a backend-agnostic
storage interface with two implementations: the existing D1 adapter for Cloudflare
Workers and the Sparkles adapter for self-hosted deployments.

- **Transport modes:** the Sparkles adapter supports an in-process embedded transport
  via `sparkles-node` ([P05](../P05-node-bindings.md)) or `sparkles-ffi` for
  single-node servers with zero HTTP serialization overhead, plus an HTTP transport
  over `/sparql`, `/update` and stored queries for stateless multi-frontend deployments
  backed by one Sparkles primary and optional [F10](../F10-replication.md) read
  replicas.
- **Hot-path `get-missing-paths` and `narinfo` serving:** registered parameterized
  queries ([C16](../C16-stored-queries.md)) accept a `VALUES` list of up to 4,096
  store-path hashes in one roundtrip, joining cache membership and cached upstream
  verdicts without D1's 99-parameter windowing. Single-path `narinfo` lookups fetch the
  object, NAR metadata, signatures and direct references in one indexed query targeting
  sub-millisecond server execution time.
- **Atomic cross-graph mutations:** cache creation, cache rename (rewriting exact-name
  grant patterns alongside the cache graph), cache destruction and user deletion
  (inserting `revoked_token` tombstones while removing API tokens and user nodes) each
  execute in one SPARQL Update commit.
- **Download-touch coalescing:** the existing `TOUCH_GRANULARITY_MS` coalescing window
  stays in force so repeated NAR downloads update `nimbus:lastAccessedAt` at most once
  per window under [X09](../X09-group-commit-by-default.md) group commit.

### Closure-aware GC, unified proxy and SBOM bridge

Graph storage expresses nimbus closure maintenance and reverse-dependency inspection as
declarative SPARQL queries without `ref_sync` watermarks or recursive SQLite CTEs:

```sparql
PREFIX nimbus: <urn:nimbus:schema:>

# Reachable closure retained by pins and fresh non-detached objects in one cache
SELECT DISTINCT ?reachable
WHERE {
  GRAPH <urn:nimbus:cache:main> {
    { ?root a nimbus:GcRoot ; nimbus:pinsPath ?start . }
    UNION
    { ?start a nimbus:StoreObject ; nimbus:createdAt ?ts .
      FILTER NOT EXISTS { ?start nimbus:detachedAt ?d }
      FILTER (?ts >= ?retentionCutoff) }
    ?start nimbus:references* ?reachable .
  }
}
```

- **Graph-native closure reachability GC:** detached or expired objects outside the
  reachable set returned above are removed in bounded batches, followed by orphan NAR
  reclamation, unheld orphan chunk reclamation and S3 or R2 object deletion.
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
- **Build-time SBOM and C37 threat-graph bridge (Phase 4):** every cached store path
  already records its path, deriver, system, references, NAR hash, content-addressed
  digest, pushing principal and Ed25519 signatures. Phase 4 adds an opt-in mapping
  projecting Nix closures into `sec:Artifact`, `sec:Component` (`pkg:nix/...` PURLs)
  and `sec:dependsOn` triples consumable by
  [C37](../C37-otel-threat-correlation-graph/README.md). Standing F13 views can then
  trace an OSV advisory through a signed Nix closure directly to running deployments.

## 3. Operations, security and rollout

### Security, authorization and concurrency invariants

- **Strict graph isolation:** in HTTP mode, nimbus uses a dedicated internal principal
  for `urn:nimbus:auth` mutations while read-only SBOM and C37 consumers receive
  [C12](../C12-graph-access-control.md) read grants restricted strictly to cache graphs
  and non-secret store predicates. Cache signing private keys, user sessions, OAuth
  tokens and password hashes remain unreadable to external SPARQL or C37 callers.
- **Encryption at rest:** self-hosted deployments storing Ed25519 signing keys and
  OAuth tokens in Sparkles can enable [F11](../F11-encryption-at-rest.md) encrypted
  backups (and live-dataset encryption in `0.2.0`) alongside application-level envelope
  encryption for secret literals.
- **Token revocation and bootstrap safety:** deleting a user writes revocation
  tombstones in the same Sparkles commit that deletes API tokens and the user node,
  preventing deleted users' stateless Attic JWTs from reverting to untracked valid
  tokens. The bootstrap singleton latch remains atomic and irreversible through normal
  API paths.
- **Concurrent uploads and GC:** Sparkles MVCC snapshots let concurrent `narinfo` reads,
  `get-missing-paths` probes and GC reachability scans run without blocking upload
  commits. Racing uploads of identical chunks converge via idempotent conditional
  updates (`FILTER NOT EXISTS`) keyed on canonical chunk IRI, preventing duplicate S3
  or R2 deletes.

### Phased rollout and scope commitment

All four phases are post-`0.1.0` Wave G work under
[roadmap item 1826](../../ROADMAP-DETAILS.md#tier-3-big-bets). None of these phases
is required for `v0.1.0-rc.1` or `0.1.0`.

| Component | Target phase | Scope commitment |
|---|---|---|
| `urn:nimbus:*` RDF vocabulary, named-graph schema and SHACL shapes | Phase 1 | Post-0.1.0 (Wave G) |
| `nimbus` storage interface extraction and Sparkles adapter (HTTP + embedded `sparkles-node`/`sparkles-ffi`) | Phase 2 | Post-0.1.0 (Wave G) |
| Graph-native `references*` closure GC, unified proxy queries, reverse-dependency and byte-accounting routes | Phase 3 | Post-0.1.0 (Wave G) |
| Nix derivation to `sec:` SBOM projection and [C37](../C37-otel-threat-correlation-graph/README.md) threat-graph join | Phase 4 | Post-0.1.0 (Wave G) |
| Optional one-way D1-to-Sparkles SBOM export for Cloudflare Workers deployments | Deferred | Wave G follow-up after Phase 4 |

Rollout keeps `nimbus`'s D1 adapter untouched for Cloudflare Workers. Self-hosted
deployments select the backend via configuration (`STORAGE_BACKEND=sparkles`), and
migration tooling imports existing SQLite/D1 snapshots into `urn:nimbus:*` graphs
offline with post-import parity verification before switching traffic. Rolling back a
deployment reverts to the pre-migration SQLite snapshot without altering R2 or S3 chunk
objects.

### Acceptance examples

- **A1 (SHACL schema integrity):** Attempting to commit a NAR with an invalid state
  code, a reserved cache name (`gc` or `nar`), a duplicate chunk key with conflicting
  size, or a broken-purge day count outside 1 to 3,650 is rejected before commit with a
  structured SHACL report.
- **A2 (Sub-millisecond hot-path queries):** On a seeded 100,000-store-path cache with
  500,000 `nimbus:references` edges on one quiet Intel host, embedded `sparkles-node`
  serves p95 `narinfo` lookups under 1 ms and 500-hash `get-missing-paths` batches
  under 5 ms without parameter-window splitting.
- **A3 (Atomic cache rename and grant consistency):** Renaming a cache while concurrent
  clients query and push updates the cache metadata graph and exact-name
  `permission_grant` records in one commit, leaving zero orphaned grants or
  intermediate split-brain states.
- **A4 (User deletion and token tombstoning):** Deleting a user with active Attic JWTs
  removes the `user`, `session` and `api_token` records and inserts `revoked_token`
  tombstones in one atomic commit; subsequent requests presenting those JWTs fail
  authorization immediately after the bounded memo window.
- **A5 (Graph-native closure GC parity):** Marking a root object detached while a
  pinned object reaches it through a 12-hop `nimbus:references*` chain preserves the
  entire transitive closure during GC; removing the pin reaps the detached closure,
  orphaned `nar` nodes and unheld orphaned `chunk` nodes on the next sweep while
  leaving chunks shared with another cache intact.
- **A6 (Reverse-dependency and byte accounting):** Querying a shared library store path
  returns every transitive dependent and protecting `gc_root` across the cache, and
  per-cache storage accounting separates unique physical chunk bytes from bytes shared
  with sibling caches with exact parity against raw `chunk.fileSize` sums.
- **A7 (Unified proxy resolution and ACL filtering):** A root-proxy request for a hash
  present in one private high-priority cache (priority 20) and one public lower-priority
  cache (priority 40) serves the public cache to an anonymous client and the private
  cache to a client whose token holds pull permission on it.
- **A8 (Build-to-runtime SBOM correlation with C37):** Projecting a signed Nix closure
  containing a vulnerable OpenSSL store path into the [C37](../C37-otel-threat-correlation-graph/README.md)
  threat graph joins directly with an OSV advisory and a runtime deployment manifest,
  reporting every affected host and trace within one SPARQL query while keeping
  `urn:nimbus:auth` unreadable to the security analyst principal.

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

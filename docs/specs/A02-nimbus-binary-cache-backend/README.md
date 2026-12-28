# A02: Self-hosted Nix binary cache (`nimbus`) all-Sparkles backend

> **Status:** specified (post-0.1.0, Wave G)

This specification defines an all-Sparkles metadata storage backend and RDF application
profile for `nimbus`, an Attic-compatible Nix binary cache. In self-hosted deployments,
Sparkles replaces Cloudflare D1 as the single unified metadata database while R2 or S3
continues to store NAR and FastCDC chunk blobs, and Cloudflare D1 remains the database
target for Cloudflare Workers deployments.

[Roadmap item 1826](../../ROADMAP-DETAILS.md#tier-3-big-bets) tracks post-`0.1.0`
Wave G delivery. This work adds no new native engine semantics to Sparkles and does not
block `v0.1.0-rc.1`.

| Phase | Scope | Commitment | Status |
|---|---|---|---|
| 1 | Nix store, closure, cache and auth RDF schema (`urn:nimbus:*` named graphs) with SHACL integrity constraints | Post-0.1.0 (Wave G) | specified |
| 2 | Sparkles storage adapter behind `nimbus`'s database interface over HTTP or embedded `sparkles-ffi`/`sparkles-node` | Post-0.1.0 (Wave G) | specified |
| 3 | Graph-native `references*` closure GC, unified proxy resolution, reverse-dependency queries and shared byte accounting | Post-0.1.0 (Wave G) | specified |
| 4 | Build-time SBOM and provenance bridge linking Nix derivations and store closures to [C37](../C37-otel-threat-correlation-graph/README.md) threat graphs | Post-0.1.0 (Wave G) | specified |

Keeping auth, grants, caches, store paths, NARs, chunks and pins in one Sparkles dataset
eliminates dual-write split-brain across cache renames, permission grant updates, user
token tombstoning and unified-endpoint resolution.

Read the [design specification](SPEC.md), the
[unified named-graph topology](SPEC.md#unified-named-graph-topology), the
[phased rollout](SPEC.md#phased-rollout-and-scope-commitment) and the
[acceptance examples](SPEC.md#acceptance-examples). Its
[Provenance](SPEC.md#provenance) records the design sources, and
[C37](../C37-otel-threat-correlation-graph/README.md) owns the downstream runtime
threat correlation graph.

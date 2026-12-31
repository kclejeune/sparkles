# Roadmap

A platform catalog and a live telemetry feed record two names for the same
service. If an operator links them, which downstream services inherit a policy
requirement? What changes in deployment checks? If a team later reverts an
alias, can someone still explain why yesterday's check gave a different answer?

Graphs and ontologies make those questions expressible, yet answering them
often means copying data between an ontology editor, a database and application
code, then reconstructing which version each tool saw. Sparkles brings modeling,
reasoning and querying onto one versioned graph.

Fast reasoning and query execution keep consequence checks inside the editing
loop. A team can see what an edit implies before accepting it, even as a graph
grows.

The [feature guide](FEATURES.md) explains what works today. Looking for a
numbered item or an older bookmark? The [engineering index](ROADMAP-DETAILS.md#contents)
lists the active sections. Active section links work with `ROADMAP-DETAILS.md`
in place of `ROADMAP.md`, while archived delivery-step sections live in the
[changelog](../CHANGELOG.md#pre-wave-d-delivery-checks).

[What comes first](#delivery-checks) · [What follows](#delivery-priorities) · [Engineering reference](#engineering-reference)

## Delivery checks

Remaining v1 checks cover quiet Intel measurement gates across Waves D and E,
the expanded pre-0.1.0 release queue, and release verification on hosted
runners. Archived delivery history lives in the [changelog](../CHANGELOG.md)
and in the affected [specification outcomes](specs/README.md), while extension
evaluations live in the [extension decision records](specs/EXTENSION-DECISIONS.md).
Verified improvements ship as they are ready.

### Scale limits

Scale measurement guidance for join planning (`454`) and bounded exchange
(`857`) remains in [Test the limits](ROADMAP-DETAILS.md#test-the-limits), with
completed scale measurements recorded in the [benchmark reports](BENCHMARKS.md).

## Delivery priorities

Remaining pre-0.1.0 release work covers quiet Intel timing confirmations across
Waves D, E and F, hosted package and server publication (58, 59),
post-publication API compatibility checks (60), installed-artifact recovery and
full Demo 2.4 (452), narrow F1 and F2 follow-ups, and the expanded pre-0.1.0
queue below. Earlier checks carry their evidence forward so release
verification tests only open gaps.

### Wave D. Core database and standards completeness

Twenty-four quiet Intel and write-screen measurement gates remain open across
D2 through D4 and D6 through D11, covering control-log idle overhead, adaptive
compaction and cold-open checks, FastCDC backup upload measurements, reasoner
maintenance and derivation-record parity, incremental view write screens,
ontology scale and off-writer classification hold times, backup lock-hold
confirmations, unified executor timing and demand reasoning latency.
[Wave D workstreams](ROADMAP-DETAILS.md#wave-d-core-database-and-standards-completeness)

### Wave E. Competitive benchmarks and scale optimization

Storage and query scale work includes memory-mapped binary planner statistics
(`stats.bin`, Reader 17), default partitioned vocabularies (Reader 15),
BP128 columns (Reader 18), virtual GSPO (`default-gspo-v1`, Reader 19),
Unix-only opt-in LSM runs and single-copy delta (`delta-runs-v1`, Reader 20),
and tiered hot/cold segments on S3 (Reader 16) with lazy open and idle unload.

Remaining Wave E exit work consists of quiet Intel timing confirmations across
E1 (items 700, 996, 40, 88, 91, 1246, 600, 448, 170, and core benchmark cells),
E5 (1472), E9 (1605, 1690, 1621, 736), E11 (1490, 847, 1097, and 1772 timing
gates), and E12 (X15 query screens including large predicates and short WatDiv
F and C queries).
[Wave E workstreams and targets](ROADMAP-DETAILS.md#wave-e-competitive-benchmarks-and-scale-optimization)

### Wave F. Bindings parity, web UI and operational completion

Remaining Wave F work closes narrow F1 and F2 follow-ups (MCP and web UI
analysis workflows, sorted batch probe timing, writers that wait behind
`DESCRIBE` callbacks and parallel `LATERAL` measurements),
verifies hosted package and server publications including the `windows-storage` CI job
(58, 59), completes post-publication compatibility
checks (60), reruns multi-dataset recovery and Demos 2.1 and 2.4 against
installed releases (F8), runs quiet Intel startup and ontology preview checks
(657, 707, 736, Cell 12) and refreshes published benchmark tables after final
quiet Intel runs finish. The
[Workbench](features/ui-ontology-workbench.md) covers
single-branch ontology review alongside ranked entity search, branch write
grants and paged thesaurus trees.
[Wave F workstreams and release checks](ROADMAP-DETAILS.md#wave-f-bindings-parity-web-ui-and-operational-completion)

### Pre-0.1.0 expanded release queue

Before tagging 0.1.0, Sparkles completes five additional release streams
combining newly scoped operational work with items promoted from later tiers.

- **Named storage formats and default switch:** confirm the `partitioned` default
  of new datasets against `flat` on quiet Intel hardware under item 1772, together
  with items 14, 1490, 847 and 1097, before the release. Items 1780 and 1781 track
  the `lsm` promotion blockers and the remaining `partitioned` build paths.
- **Benchmark gap closures:** close the OWL 2 RL reasoning RAM gap against Nemo
  0.10.1 (845, 862, 864) and reduce 16-reader resident memory below QLever (40,
  88). Close the Node.js 500k export gap against N3.js with Comunica and tiny
  embedded binding lookup overhead across Node, Python and the JVM (33, 329).
  Speed up large OWL 2 EL removals and exact self-restriction invalidation
  against ELK (1365, 1259), keep `count-all` metadata resident across idle
  pauses against Fluree and prefetch cold 1.24B DBpedia outlink blocks against
  QLever (572, 1776), and ship executor fast paths for filter-only hash join
  key sets, ID-decided `FILTER` comparisons, first-rows inner hash joins and
  parallel partitioned grouping (852, 855, 947, 1066).
- **Operational completeness and polish:** confirm quiet Intel timing for shared
  view worker-pool concurrency and key-probe filtered target preflight (1760,
  1765), add browser E2E CI coverage (1158), complete remaining multi-threaded
  RDF/XML loading (669), finish typed `sparkles-client` admin routes with opt-in
  proactive rate-limit pacing (47), and close remaining JSON-LD 1.1 processing
  and framing gaps (1782).
- **Product, AI, ontology and web workbench:** measure the overhead of live query
  profiling and ship verified rewrites (27), compiled agent memory briefs (1332)
  and locality modules for grounding (1731).
- **Security, authentication and tiered operations:** record PKCS#11 acceptance
  on CAC, PIV and YubiKey hardware (63). Finish remaining encrypted backup
  repository key workflows (API, UI, NixOS, recovery export, Vault/cloud KMS and
  scheme-2 measurements) with CNSA 2.0-aligned defaults (65 Phases 1–2).

[Pre-0.1.0 expanded release queue](ROADMAP-DETAILS.md#pre-010-expanded-release-queue)

### Release 0.2.0

The 0.2.0 release extends Sparkles with automatic primary failover, cross-language
SPARQL UDFs, first-class CDC connectors and encryption at rest for live datasets
and derived indexes.

| Item | Capability | Scope | Spec |
|---|---|---|---|
| `66` *(§13.9 prerequisite)* | **Ordered-family stream integration for `main`** | Connect F10 §13.9 reader 22, WAL v4, format 2 records, `family.log` and hash retention past 4,096 entries for `main` ahead of item `1821`. | [F10 §13.9](specs/F10-replication.md#139-the-ordered-family-stream) |
| `1821` | **Lease-based automatic primary failover** | Opt-in automatic failover for `main` over the §13.9 prerequisite using CAS leases, fencing epochs, `PrimaryFailover.tla`, bounded-RPO backpressure and optional semi-sync receipts. | [F30](specs/F30-lease-based-automatic-failover/README.md) |
| `1824` | **Durable bulk commit authors** | Retain the author in a bulk WAL record so recovery can restore it if a crash interrupts the change-log append. | [F10 §13.9](specs/F10-replication.md#139-the-ordered-family-stream) |
| `1822` | **Custom SPARQL scalar and property functions** | Cross-language UDF and batched ARQ-style property function hooks across Rust, Python, Node.js and JVM preserving C29 budgets, cancellation and ACL isolation. | [P07](specs/P07-custom-sparql-udfs-and-property-functions/README.md) |
| `1823` | **CDC and external index sync connectors** | Durable cursor-checkpointed RDF delta streams with asynchronous webhook, Kafka, NATS, Elasticsearch/OpenSearch and Qdrant sinks preserving MVCC and ACL isolation. | [C36](specs/C36-cdc-and-external-index-sync/README.md) |
| `65` (Phases 3–4) | **Encryption at rest for live datasets and indexes** | Sealed dataset generations, WAL frames and decrypted-page caches (Phase 3), followed by encrypted Tantivy, vector and spatial indexes (Phase 4). | [F11](specs/F11-encryption-at-rest.md#7-encryption-at-rest-phases-3-and-4) |

[Release 0.2.0 details](ROADMAP-DETAILS.md#release-020)

### Wave G. Evidence-gated breadth and distributed operation

High-effort breadth, multi-quarter engine rewrites and long-tail optimizations
stay deferred until post-0.1.0 workloads demonstrate demand. Wave G retains
deferred work across replication and two-way Git remotes, virtual graphs,
fragment composition, commit-time views, full native OWL 2 DL tableau search
and outlier tuning, desktop and heavy UI expansion, multimodal and local model
runtimes, additional query languages, extra comparators and demos, and
post-merge optimization backlogs, alongside the remaining deferred tail phases
of narrowed v1 umbrellas.

[Named instances](specs/U14-unified-connections/README.md) connect the CLI,
web workbench and Desktop under item 1827. The
[web switcher](deploy/configure.md#published-workbenches) uses distinct
hostnames. Private Desktop
routes can ship in v0.1.0. Desktop switching, keychain logins and local recovery
follow in v0.1.1 or later.

[Opt-in prefix packs and dataset-scoped prefix resolution](ROADMAP-DETAILS.md#graph-interaction-ui)
follow in item 1828 on top of [C20](specs/C20-declared-prefixes.md) and
[C30](specs/C30-resource-catalog/SPEC.md#vocabulary-header-and-prefix-bundles).
Dataset-scoped discovery matches stored-IRI namespaces against a bundled offline
catalog covering Bioregistry, LOV, prefix.cc and OBO for SPARQL, Turtle, LSP
completion and CURIE shortening without adding unused namespaces or overriding
`defaults.prefixes`, dataset prefixes or reserved Sparkles prefixes. UI Settings
and the CLI import named offline packs into `defaults.prefixes` or a dataset's
prefixes, with optional explicit registry refresh, while respecting
`server.locked` and `pinned`.

[Model catalog and billing reconciliation](specs/C38-model-catalog-and-billing/README.md)
adds an offline-first bundled catalog and lock-aware settings picker in v0.1.1
under item 536, followed by explicit `models.dev` sync, provider discovery,
per-attempt tiered pricing and billing reconciliation in later releases.

[Desktop auto-update checking and installation](ROADMAP-DETAILS.md#graph-interaction-ui)
follow in item 1829 under [U13](specs/U13-desktop-application/SPEC.md) with
signed `latest.json` self-updates via `tauri-plugin-updater` for standalone
`.dmg`, `.AppImage`, `.msi` and `.exe` builds on user-confirmed restart,
paired with macOS Developer signing and notarization in `v0.1.1+`. Homebrew
Cask and system `.deb` installs receive quiet non-blocking upgrade command
notices without in-place overwrites, while Nix store installs disable
auto-update checks and all builds respect explicit opt-in and air-gapped
settings.

[Disjoint-key map merging for unified configuration](ROADMAP-DETAILS.md#tier-5-backlog)
follows in item 1830 for `v0.1.1+` so repeated `--config` and `include` files
can contribute distinct named entries to configuration maps such as instances,
datasets, providers, registries, connections and default prefixes. Duplicate keys
and silent overrides remain rejected.

Application and security platforms in Wave G also include the OpenTelemetry,
eBPF, audit and SBOM threat correlation graph (`1825`,
[C37](specs/C37-otel-threat-correlation-graph/README.md)) and the self-hosted
`nimbus` Nix binary-cache backend with build-time SBOM integration (`1826`,
[A02](specs/A02-nimbus-binary-cache-backend/README.md)).

[User-defined live dashboards](specs/U15-live-dashboards/README.md) follow in
item 1831 after `0.1.0` and `0.2.0` across web workbenches, Desktop and
Kubernetes. Dashboards combine interactive grid authoring and versioned
directory provisioning over stored queries, F13 live views, GeoSPARQL maps,
OpenTelemetry streams, GraphRAG communities and HNSW clusters with global time
controls, thresholds, event annotations, repeating rows, cross-filtering,
viewer-scoped ACLs and subscription coalescing.
[Wave G deferred scope](ROADMAP-DETAILS.md#wave-g-evidence-gated-breadth-and-distributed-operation)

## Engineering reference

The [engineering appendix](ROADMAP-DETAILS.md) lists the acceptance criteria,
dependencies and numbered work items behind this roadmap. The delivery order
above takes precedence over the priority tiers in the appendix.

### Completion paths for partially complete specs

The [remaining requirements by capability](ROADMAP-DETAILS.md#completion-paths-for-partially-complete-specs)
distinguish what’s usable now from what still needs implementation or testing.

### Production readiness

The [release checklist](ROADMAP-DETAILS.md#production-readiness) connects
installation, compatibility, startup and restore tests.

### Performance follow-ups

The [performance backlog](ROADMAP-DETAILS.md#performance-follow-ups) records
which workloads need another measurement and what would count as a recovery.
